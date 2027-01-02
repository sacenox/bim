use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{Child, ChildKiller, CommandBuilder, PtySize, native_pty_system};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::protocol::{EnvVariable, SessionId, TerminalExitStatus};

pub const DEFAULT_OUTPUT_BYTE_LIMIT: usize = 262_144;

#[derive(Debug, Error)]
pub enum TerminalError {
    #[error("Unknown terminalId")]
    NotFound,
    #[error("Failed to spawn terminal command: {0}")]
    Spawn(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOutput {
    pub output: String,
    pub truncated: bool,
    pub exit_status: Option<TerminalExitStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOutputChunk {
    pub session_id: SessionId,
    pub terminal_id: String,
    pub tail: String,
    pub exited: bool,
    pub exit_code: Option<u64>,
}

pub enum WaitHandle {
    Ready(TerminalExitStatus),
    Pending(oneshot::Receiver<TerminalExitStatus>),
}

struct TerminalInner {
    output: Vec<u8>,
    byte_limit: usize,
    truncated: bool,
    exit_status: Option<TerminalExitStatus>,
    waiters: Vec<oneshot::Sender<TerminalExitStatus>>,
}

struct ManagedTerminal {
    owner: SessionId,
    remote_session_id: String,
    pid: Option<u32>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    inner: Arc<Mutex<TerminalInner>>,
}

#[derive(Debug, Clone)]
pub struct TerminalSpawnSpec<'a> {
    pub owner: SessionId,
    pub remote_session_id: &'a str,
    pub command: &'a str,
    pub args: &'a [String],
    pub cwd: &'a str,
    pub env: &'a [EnvVariable],
    pub output_byte_limit: Option<u64>,
}

pub struct TerminalManager {
    terminals: HashMap<String, ManagedTerminal>,
    next_id: u64,
    chunk_tx: Option<mpsc::UnboundedSender<TerminalOutputChunk>>,
}

impl TerminalManager {
    pub fn new(chunk_tx: Option<mpsc::UnboundedSender<TerminalOutputChunk>>) -> Self {
        Self {
            terminals: HashMap::new(),
            next_id: 1,
            chunk_tx,
        }
    }

    pub fn create(&mut self, spec: TerminalSpawnSpec<'_>) -> Result<String, TerminalError> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| TerminalError::Spawn(e.to_string()))?;

        #[cfg(unix)]
        if let Some(fd) = pair.master.as_raw_fd() {
            disable_pty_onlcr(fd);
        }

        let cmd = build_pty_command(spec.command, spec.args, spec.cwd, spec.env);
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| TerminalError::Spawn(e.to_string()))?;
        drop(pair.slave);

        let pid = child.process_id();
        let killer = child.clone_killer();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| TerminalError::Spawn(e.to_string()))?;
        let master = pair.master;

        let terminal_id = format!("term-{}", self.next_id);
        self.next_id += 1;

        let byte_limit = spec
            .output_byte_limit
            .map(|v| usize::try_from(v).unwrap_or(usize::MAX))
            .unwrap_or(DEFAULT_OUTPUT_BYTE_LIMIT);

        let inner = Arc::new(Mutex::new(TerminalInner {
            output: Vec::new(),
            byte_limit,
            truncated: false,
            exit_status: None,
            waiters: Vec::new(),
        }));

        let owner = spec.owner;
        let reader_inner = Arc::clone(&inner);
        let reader_tid = terminal_id.clone();
        let reader_chunk_tx = self.chunk_tx.clone();

        tokio::task::spawn_blocking(move || {
            run_terminal_reader_and_reaper(
                owner,
                reader_tid,
                reader,
                master,
                child,
                reader_inner,
                reader_chunk_tx,
            );
        });

        self.terminals.insert(
            terminal_id.clone(),
            ManagedTerminal {
                owner,
                remote_session_id: spec.remote_session_id.to_owned(),
                pid,
                killer,
                inner,
            },
        );

        Ok(terminal_id)
    }

    pub fn output(
        &self,
        owner: SessionId,
        remote_session_id: &str,
        terminal_id: &str,
    ) -> Result<TerminalOutput, TerminalError> {
        let term = self.lookup(owner, remote_session_id, terminal_id)?;
        let guard = term.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(TerminalOutput {
            output: String::from_utf8_lossy(&guard.output).into_owned(),
            truncated: guard.truncated,
            exit_status: guard.exit_status.clone(),
        })
    }

    pub fn wait_for_exit(
        &self,
        owner: SessionId,
        remote_session_id: &str,
        terminal_id: &str,
    ) -> Result<WaitHandle, TerminalError> {
        let term = self.lookup(owner, remote_session_id, terminal_id)?;
        let mut guard = term.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(status) = guard.exit_status.clone() {
            return Ok(WaitHandle::Ready(status));
        }
        let (tx, rx) = oneshot::channel();
        guard.waiters.push(tx);
        Ok(WaitHandle::Pending(rx))
    }

    pub async fn kill(
        &mut self,
        owner: SessionId,
        remote_session_id: &str,
        terminal_id: &str,
    ) -> Result<(), TerminalError> {
        let (pid, inner, rx) = {
            let term = self.lookup_mut(owner, remote_session_id, terminal_id)?;
            let mut guard = term.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.exit_status.is_some() {
                return Ok(());
            }
            let (tx, rx) = oneshot::channel();
            guard.waiters.push(tx);
            drop(guard);

            terminate_process(term.pid, &mut *term.killer);
            (term.pid, Arc::clone(&term.inner), rx)
        };

        let _ = pid;
        if tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .is_err()
        {
            finalize_killed_inner(&inner);
        }
        Ok(())
    }

    pub fn release(
        &mut self,
        owner: SessionId,
        remote_session_id: &str,
        terminal_id: &str,
    ) -> Result<(), TerminalError> {
        let matches = self
            .terminals
            .get(terminal_id)
            .is_some_and(|t| t.matches_session(owner, remote_session_id));
        if !matches {
            return Err(TerminalError::NotFound);
        }
        if let Some(mut term) = self.terminals.remove(terminal_id) {
            dispose_terminal(&mut term);
        }
        Ok(())
    }

    pub fn close_session(&mut self, owner: SessionId) {
        let to_remove: Vec<String> = self
            .terminals
            .iter()
            .filter(|(_, t)| t.owner == owner)
            .map(|(k, _)| k.clone())
            .collect();
        for tid in to_remove {
            if let Some(mut term) = self.terminals.remove(&tid) {
                dispose_terminal(&mut term);
            }
        }
    }

    pub fn close_all(&mut self) {
        for (_, mut term) in self.terminals.drain() {
            dispose_terminal(&mut term);
        }
    }

    fn lookup(
        &self,
        owner: SessionId,
        remote_session_id: &str,
        terminal_id: &str,
    ) -> Result<&ManagedTerminal, TerminalError> {
        self.terminals
            .get(terminal_id)
            .filter(|t| t.matches_session(owner, remote_session_id))
            .ok_or(TerminalError::NotFound)
    }

    fn lookup_mut(
        &mut self,
        owner: SessionId,
        remote_session_id: &str,
        terminal_id: &str,
    ) -> Result<&mut ManagedTerminal, TerminalError> {
        self.terminals
            .get_mut(terminal_id)
            .filter(|t| t.matches_session(owner, remote_session_id))
            .ok_or(TerminalError::NotFound)
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

impl ManagedTerminal {
    fn matches_session(&self, owner: SessionId, remote_session_id: &str) -> bool {
        self.owner == owner
            && (self.remote_session_id.is_empty()
                || remote_session_id.is_empty()
                || self.remote_session_id == remote_session_id)
    }
}

pub fn append_ring_output(buf: &mut Vec<u8>, chunk: &[u8], limit: usize, truncated: &mut bool) {
    if chunk.is_empty() {
        return;
    }
    buf.extend_from_slice(chunk);
    if buf.len() > limit {
        let mut drop_len = buf.len() - limit;
        while drop_len < buf.len() && (buf[drop_len] & 0xC0) == 0x80 {
            drop_len += 1;
        }
        buf.drain(..drop_len);
        *truncated = true;
    }
}

pub fn tail_lines(raw: &[u8], max_lines: usize) -> String {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim_end_matches(['\n', '\r']);
    if trimmed.is_empty() || max_lines == 0 {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    let mut lines_seen = 0;
    let mut start = bytes.len();
    while start > 0 {
        start -= 1;
        if bytes[start] == b'\n' {
            lines_seen += 1;
            if lines_seen >= max_lines {
                start += 1;
                break;
            }
        }
    }
    trimmed[start..].to_owned()
}

pub fn signal_name(number: i32) -> String {
    match number {
        1 => "SIGHUP".to_owned(),
        2 => "SIGINT".to_owned(),
        3 => "SIGQUIT".to_owned(),
        6 => "SIGABRT".to_owned(),
        9 => "SIGKILL".to_owned(),
        11 => "SIGSEGV".to_owned(),
        13 => "SIGPIPE".to_owned(),
        14 => "SIGALRM".to_owned(),
        15 => "SIGTERM".to_owned(),
        n => format!("SIG{n}"),
    }
}

pub fn normalize_signal_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("SIG") {
        return trimmed.to_owned();
    }
    match trimmed {
        "Hangup" => "SIGHUP".to_owned(),
        "Interrupt" => "SIGINT".to_owned(),
        "Quit" => "SIGQUIT".to_owned(),
        "Aborted" => "SIGABRT".to_owned(),
        "Killed" => "SIGKILL".to_owned(),
        "Segmentation fault" => "SIGSEGV".to_owned(),
        "Broken pipe" => "SIGPIPE".to_owned(),
        "Alarm clock" => "SIGALRM".to_owned(),
        "Terminated" => "SIGTERM".to_owned(),
        other => {
            if let Some(rest) = other.strip_prefix("Signal ")
                && let Ok(num) = rest.trim().parse::<i32>()
            {
                return signal_name(num);
            }
            other.to_owned()
        }
    }
}

fn command_needs_shell(cmd: &str) -> bool {
    cmd.contains(' ')
        || cmd.contains('\t')
        || cmd.contains("&&")
        || cmd.contains("||")
        || cmd.contains('|')
        || cmd.contains(';')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains('$')
}

fn build_pty_command(
    command: &str,
    args: &[String],
    cwd: &str,
    env: &[EnvVariable],
) -> CommandBuilder {
    let use_shell = args.is_empty() && command_needs_shell(command);
    let mut cmd = if use_shell {
        #[cfg(windows)]
        {
            let mut c = CommandBuilder::new("cmd");
            c.args(["/C", command]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = CommandBuilder::new("/bin/sh");
            c.args(["-c", command]);
            c
        }
    } else {
        let mut c = CommandBuilder::new(command);
        for arg in args {
            c.arg(arg);
        }
        c
    };

    if !cwd.is_empty() {
        cmd.cwd(cwd);
    }
    for var in env {
        cmd.env(&var.name, &var.value);
    }
    cmd
}

#[cfg(unix)]
fn disable_pty_onlcr(fd: std::os::unix::io::RawFd) {
    unsafe {
        let mut termios: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut termios) == 0 {
            termios.c_oflag &= !libc::ONLCR;
            let _ = libc::tcsetattr(fd, libc::TCSANOW, &termios);
        }
    }
}

fn terminate_process(pid: Option<u32>, killer: &mut dyn ChildKiller) {
    #[cfg(unix)]
    if let Some(p) = pid
        && let Ok(pgid) = i32::try_from(p)
        && pgid > 0
    {
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
        }
    }
    let _ = pid;
    let _ = killer.kill();
}

fn finalize_killed_inner(inner: &Arc<Mutex<TerminalInner>>) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    let status = guard.exit_status.get_or_insert(TerminalExitStatus {
        exit_code: None,
        signal: Some("SIGKILL".to_owned()),
    });
    let final_status = status.clone();
    let waiters = std::mem::take(&mut guard.waiters);
    drop(guard);
    for waiter in waiters {
        let _ = waiter.send(final_status.clone());
    }
}

fn dispose_terminal(term: &mut ManagedTerminal) {
    let already_exited = term
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .exit_status
        .is_some();
    if !already_exited {
        terminate_process(term.pid, &mut *term.killer);
        finalize_killed_inner(&term.inner);
    }
}

fn run_terminal_reader_and_reaper(
    owner: SessionId,
    terminal_id: String,
    mut reader: Box<dyn Read + Send>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    mut child: Box<dyn Child + Send + Sync>,
    inner: Arc<Mutex<TerminalInner>>,
    chunk_tx: Option<mpsc::UnboundedSender<TerminalOutputChunk>>,
) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let tail = {
                    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    let limit = guard.byte_limit;
                    let mut trunc = guard.truncated;
                    append_ring_output(&mut guard.output, &buf[..n], limit, &mut trunc);
                    guard.truncated = trunc;
                    chunk_tx.as_ref().map(|_| tail_lines(&guard.output, 8))
                };
                if let (Some(tx), Some(tail_str)) = (&chunk_tx, tail) {
                    let _ = tx.send(TerminalOutputChunk {
                        session_id: owner,
                        terminal_id: terminal_id.clone(),
                        tail: tail_str,
                        exited: false,
                        exit_code: None,
                    });
                }
            }
            Err(_) => break,
        }
    }

    drop(reader);
    drop(master);

    let reaped = wait_child_exit(&mut *child);

    let (final_status, waiters, tail) = {
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        let status = guard.exit_status.get_or_insert(reaped).clone();
        let waiters = std::mem::take(&mut guard.waiters);
        let tail = chunk_tx.as_ref().map(|_| tail_lines(&guard.output, 8));
        (status, waiters, tail)
    };

    for waiter in waiters {
        let _ = waiter.send(final_status.clone());
    }

    if let (Some(tx), Some(tail_str)) = (&chunk_tx, tail) {
        let _ = tx.send(TerminalOutputChunk {
            session_id: owner,
            terminal_id,
            tail: tail_str,
            exited: true,
            exit_code: final_status.exit_code,
        });
    }
}

fn wait_child_exit(child: &mut dyn Child) -> TerminalExitStatus {
    #[cfg(unix)]
    if let Some(std_child) = child.downcast_mut::<std::process::Child>() {
        use std::os::unix::process::ExitStatusExt;
        return match std_child.wait() {
            Ok(status) => {
                if let Some(sig) = status.signal() {
                    TerminalExitStatus {
                        exit_code: None,
                        signal: Some(signal_name(sig)),
                    }
                } else {
                    TerminalExitStatus {
                        exit_code: Some(status.code().unwrap_or(1) as u64),
                        signal: None,
                    }
                }
            }
            Err(_) => TerminalExitStatus {
                exit_code: Some(1),
                signal: None,
            },
        };
    }

    match child.wait() {
        Ok(status) => {
            if let Some(sig) = status.signal() {
                TerminalExitStatus {
                    exit_code: None,
                    signal: Some(normalize_signal_name(sig)),
                }
            } else {
                TerminalExitStatus {
                    exit_code: Some(u64::from(status.exit_code())),
                    signal: None,
                }
            }
        }
        Err(_) => TerminalExitStatus {
            exit_code: Some(1),
            signal: None,
        },
    }
}
