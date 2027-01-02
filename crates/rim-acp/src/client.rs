use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::protocol::{
    ConfigOption, ContentBlock, ERR_AUTH_REQUIRED, ERR_INTERNAL_ERROR, ERR_INVALID_PARAMS,
    ERR_METHOD_NOT_FOUND, ERR_RESOURCE_NOT_FOUND, EnvVariable, InboundMessage, InitializeResult,
    NewSessionResult, PROTOCOL_VERSION, PermissionMode, PermissionOption, PermissionRequest,
    RequestId, SessionId, SessionUpdate, StopReason, TerminalExitStatus, ToolKind,
    encode_authenticate_request, encode_empty_ok_response, encode_error_response,
    encode_fs_read_response, encode_initialize_request, encode_permission_cancelled_response,
    encode_permission_selected_response, encode_session_cancel_notification,
    encode_session_new_request, encode_session_prompt_request, encode_set_config_option_request,
    encode_set_mode_request, encode_set_model_request, encode_terminal_create_response,
    encode_terminal_output_response, encode_terminal_wait_response, format_init_summary,
    parse_config_options_array, parse_inbound_line, parse_init_result, parse_session_new_result,
    slice_text_lines,
};
use crate::terminal::{
    TerminalError, TerminalManager, TerminalOutputChunk, TerminalSpawnSpec, WaitHandle,
};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Error)]
pub enum FsHostError {
    #[error("{0}")]
    InvalidPath(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Io(String),
}

impl FsHostError {
    pub fn rpc_code(&self) -> i64 {
        match self {
            Self::InvalidPath(_) => ERR_INVALID_PARAMS,
            Self::NotFound(_) => ERR_RESOURCE_NOT_FOUND,
            Self::Io(_) => ERR_INTERNAL_ERROR,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsWriteOutcome {
    pub baseline: Option<String>,
    pub created_file: bool,
}

pub trait AcpFsHost: Send + Sync + 'static {
    fn read_text_file(
        &self,
        path: &Path,
        line: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, FsHostError>;

    fn write_text_file(&self, path: &Path, content: &str) -> Result<FsWriteOutcome, FsHostError>;
}

#[derive(Debug, Default)]
pub struct DiskFsHost;

impl AcpFsHost for DiskFsHost {
    fn read_text_file(
        &self,
        path: &Path,
        line: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, FsHostError> {
        if !path.is_absolute() {
            return Err(FsHostError::InvalidPath(
                "path must be an absolute path".to_owned(),
            ));
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|e| FsHostError::NotFound(format!("Failed reading {}: {e}", path.display())))?;
        Ok(slice_text_lines(&raw, line, limit))
    }

    fn write_text_file(&self, path: &Path, content: &str) -> Result<FsWriteOutcome, FsHostError> {
        write_text_file_atomic(path, content)
    }
}

pub fn write_text_file_atomic(path: &Path, content: &str) -> Result<FsWriteOutcome, FsHostError> {
    if !path.is_absolute() {
        return Err(FsHostError::InvalidPath(
            "path must be an absolute path".to_owned(),
        ));
    }
    let baseline = match std::fs::read_to_string(path) {
        Ok(existing) => Some(existing),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => None,
    };
    let created_file = baseline.is_none();

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            FsHostError::Io(format!("Failed creating directory {}: {e}", parent.display()))
        })?;
    }

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rim_acp");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.rim-acp-{}-{seq}.tmp", std::process::id()));

    if let Err(e) = std::fs::write(&tmp_path, content.as_bytes()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(FsHostError::Io(format!(
            "Failed writing {}: {e}",
            path.display()
        )));
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(FsHostError::Io(format!(
            "Failed replacing {}: {e}",
            path.display()
        )));
    }

    Ok(FsWriteOutcome {
        baseline,
        created_file,
    })
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub session_id: SessionId,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<EnvVariable>,
    pub cwd: PathBuf,
    pub permission_mode: PermissionMode,
    pub initial_prompt: Option<Vec<ContentBlock>>,
}

#[derive(Debug, Clone)]
pub enum WorkerCommand {
    SendPrompt {
        prompt: Vec<ContentBlock>,
    },
    CancelTurn,
    SetConfigOption {
        config_id: String,
        value: String,
    },
    SetPermissionMode {
        mode: PermissionMode,
    },
    RespondPermission {
        rpc_id: RequestId,
        option_id: Option<String>,
    },
    RespondFsRead {
        rpc_id: RequestId,
        result: Result<String, String>,
    },
    RespondFsWrite {
        rpc_id: RequestId,
        result: Result<(), String>,
    },
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    Ready {
        session_id: SessionId,
        init: InitializeResult,
        session: NewSessionResult,
    },
    Update {
        session_id: SessionId,
        update: SessionUpdate,
    },
    TurnDone {
        session_id: SessionId,
        stop_reason: StopReason,
    },
    TurnError {
        session_id: SessionId,
        code: i64,
        message: String,
    },
    ConfigOptionsUpdated {
        session_id: SessionId,
        options: Vec<ConfigOption>,
    },
    PermissionReq {
        session_id: SessionId,
        req: PermissionRequest,
    },
    FsReadReq {
        session_id: SessionId,
        rpc_id: RequestId,
        path: String,
        line: Option<u64>,
        limit: Option<u64>,
    },
    FsWriteReq {
        session_id: SessionId,
        rpc_id: RequestId,
        path: String,
        content: String,
    },
    TerminalOutputChunk(TerminalOutputChunk),
    SessionError {
        session_id: SessionId,
        message: String,
    },
    SessionClosed {
        session_id: SessionId,
        reason: String,
    },
}

pub struct SessionHandle {
    session_id: SessionId,
    cmd_tx: mpsc::UnboundedSender<WorkerCommand>,
    task: JoinHandle<()>,
}

impl SessionHandle {
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn send(&self, cmd: WorkerCommand) -> bool {
        self.cmd_tx.send(cmd).is_ok()
    }

    pub fn send_prompt(&self, prompt: Vec<ContentBlock>) -> bool {
        self.send(WorkerCommand::SendPrompt { prompt })
    }

    pub fn send_prompt_text(&self, text: impl Into<String>) -> bool {
        self.send_prompt(vec![ContentBlock::text(text)])
    }

    pub fn cancel_turn(&self) -> bool {
        self.send(WorkerCommand::CancelTurn)
    }

    pub fn set_config_option(
        &self,
        config_id: impl Into<String>,
        value: impl Into<String>,
    ) -> bool {
        self.send(WorkerCommand::SetConfigOption {
            config_id: config_id.into(),
            value: value.into(),
        })
    }

    pub fn set_permission_mode(&self, mode: PermissionMode) -> bool {
        self.send(WorkerCommand::SetPermissionMode { mode })
    }

    pub fn respond_permission(&self, rpc_id: RequestId, option_id: Option<String>) -> bool {
        self.send(WorkerCommand::RespondPermission { rpc_id, option_id })
    }

    pub fn respond_fs_read(&self, rpc_id: RequestId, result: Result<String, String>) -> bool {
        self.send(WorkerCommand::RespondFsRead { rpc_id, result })
    }

    pub fn respond_fs_write(&self, rpc_id: RequestId, result: Result<(), String>) -> bool {
        self.send(WorkerCommand::RespondFsWrite { rpc_id, result })
    }

    pub fn close(&self) -> bool {
        self.send(WorkerCommand::Close)
    }

    pub async fn shutdown(self) {
        let _ = self.cmd_tx.send(WorkerCommand::Close);
        let _ = self.task.await;
    }
}

pub fn spawn_session(
    config: SessionConfig,
    fs_host: Option<Arc<dyn AcpFsHost>>,
) -> (SessionHandle, mpsc::UnboundedReceiver<WorkerEvent>) {
    let session_id = config.session_id;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(run_session_worker(config, fs_host, cmd_rx, event_tx));
    (
        SessionHandle {
            session_id,
            cmd_tx,
            task,
        },
        event_rx,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub init: InitializeResult,
    pub elapsed_ms: u64,
    pub summary: String,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProbeError {
    #[error("Command is empty")]
    EmptyCommand,
    #[error("Failed to spawn \"{command}\": {reason}")]
    Spawn { command: String, reason: String },
    #[error("Failed writing initialize request: {0}")]
    Write(String),
    #[error("Timed out waiting for initialize response")]
    Timeout,
    #[error("Agent returned JSON-RPC error ({code}): {message}")]
    Rpc { code: i64, message: String },
    #[error("Unsupported ACP protocol version: {0} (expected {PROTOCOL_VERSION})")]
    UnsupportedProtocol(u64),
    #[error("{0}")]
    ExitedEarly(String),
    #[error("Read error from agent stdout: {0}")]
    Read(String),
}

pub async fn probe_agent(
    command: &str,
    args: &[String],
    env: &[EnvVariable],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<ProbeResult, ProbeError> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err(ProbeError::EmptyCommand);
    }

    let start = Instant::now();
    let mut cmd = Command::new(trimmed);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        cmd.current_dir(canonicalize_cwd(dir));
    }
    for var in env {
        cmd.env(&var.name, &var.value);
    }

    let mut child = cmd.spawn().map_err(|e| ProbeError::Spawn {
        command: trimmed.to_owned(),
        reason: e.to_string(),
    })?;

    let mut stdin = child.stdin.take().ok_or_else(|| ProbeError::Spawn {
        command: trimmed.to_owned(),
        reason: "missing stdin pipe".to_owned(),
    })?;
    let stdout = child.stdout.take().ok_or_else(|| ProbeError::Spawn {
        command: trimmed.to_owned(),
        reason: "missing stdout pipe".to_owned(),
    })?;
    let stderr = child.stderr.take();

    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_task = stderr.map(|s| spawn_stderr_drain(s, Arc::clone(&stderr_buf)));

    let init_line = encode_initialize_request(1);
    if let Err(e) = write_json_line(&mut stdin, &init_line).await {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err(ProbeError::Write(e.to_string()));
    }

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let probe_res = tokio::time::timeout(timeout, async {
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => {
                    let _ = child.wait().await;
                    if let Some(t) = stderr_task {
                        let _ = t.await;
                    }
                    let reason = first_stderr_line(&stderr_buf)
                        .unwrap_or_else(|| "Process exited before responding to initialize".to_owned());
                    return Err(ProbeError::ExitedEarly(reason));
                }
                Ok(_) => match parse_inbound_line(&line) {
                    InboundMessage::ResponseOk {
                        id: RequestId::Int(1),
                        result,
                    } => {
                        let parsed = parse_init_result(&result);
                        if parsed.protocol_version != u64::from(PROTOCOL_VERSION) {
                            return Err(ProbeError::UnsupportedProtocol(parsed.protocol_version));
                        }
                        let elapsed_ms = start.elapsed().as_millis() as u64;
                        let summary = format_init_summary(trimmed, &parsed, elapsed_ms);
                        return Ok(ProbeResult {
                            init: parsed,
                            elapsed_ms,
                            summary,
                        });
                    }
                    InboundMessage::ResponseErr {
                        id: RequestId::Int(1),
                        code,
                        message,
                        ..
                    } => {
                        let msg = if message.is_empty() {
                            "Agent returned JSON-RPC error".to_owned()
                        } else {
                            message
                        };
                        return Err(ProbeError::Rpc { code, message: msg });
                    }
                    _ => continue,
                },
                Err(e) => return Err(ProbeError::Read(e.to_string())),
            }
        }
    })
    .await;

    let _ = child.kill().await;
    let _ = child.wait().await;

    match probe_res {
        Ok(res) => res,
        Err(_) => Err(ProbeError::Timeout),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionPhase {
    InitPending,
    AuthPending,
    SessionNewPending,
    Ready,
}

#[derive(Debug, Clone)]
struct PendingConfigChange {
    fallback_mode: Option<String>,
    fallback_model: Option<String>,
    pending_mode_id: Option<String>,
    pending_model_id: Option<String>,
}

struct SessionState {
    session_id: SessionId,
    cwd: String,
    permission_mode: PermissionMode,
    phase: SessionPhase,
    next_rpc_id: u64,
    init_rpc_id: u64,
    auth_rpc_id: Option<u64>,
    auth_attempted: bool,
    session_new_rpc_id: Option<u64>,
    prompt_rpc_id: Option<u64>,
    pending_configs: HashMap<u64, PendingConfigChange>,
    init_info: Option<InitializeResult>,
    remote_session_id: String,
    queued_prompt: Option<Vec<ContentBlock>>,
    cancelling_turn: bool,
    fatal: bool,
    pending_perm_rpc_ids: Vec<RequestId>,
}

impl SessionState {
    fn new(
        session_id: SessionId,
        cwd: String,
        permission_mode: PermissionMode,
        initial_prompt: Option<Vec<ContentBlock>>,
    ) -> Self {
        Self {
            session_id,
            cwd,
            permission_mode,
            phase: SessionPhase::InitPending,
            next_rpc_id: 2,
            init_rpc_id: 1,
            auth_rpc_id: None,
            auth_attempted: false,
            session_new_rpc_id: None,
            prompt_rpc_id: None,
            pending_configs: HashMap::new(),
            init_info: None,
            remote_session_id: String::new(),
            queued_prompt: initial_prompt,
            cancelling_turn: false,
            fatal: false,
            pending_perm_rpc_ids: Vec::new(),
        }
    }

    fn alloc_rpc_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id += 1;
        id
    }
}

async fn run_session_worker(
    config: SessionConfig,
    fs_host: Option<Arc<dyn AcpFsHost>>,
    mut cmd_rx: mpsc::UnboundedReceiver<WorkerCommand>,
    event_tx: mpsc::UnboundedSender<WorkerEvent>,
) {
    let sid = config.session_id;
    let trimmed = config.command.trim();
    if trimmed.is_empty() {
        let _ = event_tx.send(WorkerEvent::SessionError {
            session_id: sid,
            message: "No ACP agent command configured".to_owned(),
        });
        return;
    }

    let abs_cwd_path = canonicalize_cwd(&config.cwd);
    let abs_cwd = abs_cwd_path.to_string_lossy().into_owned();

    let mut cmd = Command::new(trimmed);
    cmd.args(&config.args)
        .current_dir(&abs_cwd_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for var in &config.env {
        cmd.env(&var.name, &var.value);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = event_tx.send(WorkerEvent::SessionError {
                session_id: sid,
                message: format!("Failed to spawn \"{trimmed}\": {e}"),
            });
            return;
        }
    };

    let mut stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = event_tx.send(WorkerEvent::SessionError {
                session_id: sid,
                message: format!("Failed opening stdin for \"{trimmed}\""),
            });
            return;
        }
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = event_tx.send(WorkerEvent::SessionError {
                session_id: sid,
                message: format!("Failed opening stdout for \"{trimmed}\""),
            });
            return;
        }
    };
    let stderr = child.stderr.take();
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr_task = stderr.map(|s| spawn_stderr_drain(s, Arc::clone(&stderr_buf)));

    let init_req = encode_initialize_request(1);
    if let Err(e) = write_json_line(&mut stdin, &init_req).await {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = event_tx.send(WorkerEvent::SessionError {
            session_id: sid,
            message: format!("Failed writing initialize request to \"{trimmed}\": {e}"),
        });
        return;
    }

    let (term_chunk_tx, mut term_chunk_rx) = mpsc::unbounded_channel::<TerminalOutputChunk>();
    let (term_wait_tx, mut term_wait_rx) = mpsc::unbounded_channel::<(RequestId, TerminalExitStatus)>();
    let (fs_reply_tx, mut fs_reply_rx) = mpsc::unbounded_channel::<String>();

    let mut worker = WorkerRuntime {
        state: SessionState::new(
            sid,
            abs_cwd,
            config.permission_mode,
            config.initial_prompt,
        ),
        stdin,
        terminals: TerminalManager::new(Some(term_chunk_tx)),
        fs_host,
        fs_reply_tx,
        term_wait_tx,
        event_tx,
    };
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = String::new();
    let mut closed_reason: Option<String> = None;

    loop {
        tokio::select! {
            cmd_opt = cmd_rx.recv() => {
                match cmd_opt {
                    Some(WorkerCommand::Close) | None => {
                        if cmd_opt.is_some() {
                            closed_reason = Some("closed".to_owned());
                        }
                        break;
                    }
                    Some(cmd) => {
                        handle_worker_command(
                            cmd,
                            &mut worker.state,
                            &mut worker.stdin,
                            &worker.event_tx,
                        )
                        .await;
                    }
                }
            }
            read_res = stdout_reader.read_line(&mut line_buf) => {
                match read_res {
                    Ok(0) => {
                        let _ = child.wait().await;
                        if let Some(t) = stderr_task {
                            let _ = t.await;
                        }
                        let reason = first_stderr_line(&stderr_buf)
                            .unwrap_or_else(|| "Agent process exited".to_owned());
                        closed_reason = Some(reason);
                        break;
                    }
                    Ok(_) => {
                        let msg = parse_inbound_line(&line_buf);
                        line_buf.clear();
                        worker.handle_inbound(msg).await;
                        while let Ok((rpc_id, status)) = term_wait_rx.try_recv() {
                            let resp = encode_terminal_wait_response(&rpc_id, &status);
                            let _ = write_json_line(&mut worker.stdin, &resp).await;
                        }
                        if worker.state.fatal {
                            break;
                        }
                    }
                    Err(e) => {
                        closed_reason = Some(format!("Read error: {e}"));
                        break;
                    }
                }
            }
            Some((rpc_id, status)) = term_wait_rx.recv() => {
                let resp = encode_terminal_wait_response(&rpc_id, &status);
                let _ = write_json_line(&mut worker.stdin, &resp).await;
            }
            Some(chunk) = term_chunk_rx.recv() => {
                let _ = worker.event_tx.send(WorkerEvent::TerminalOutputChunk(chunk));
            }
            Some(wire_line) = fs_reply_rx.recv() => {
                let _ = write_json_line(&mut worker.stdin, &wire_line).await;
            }
        }
    }

    worker.terminals.close_all();
    drop(worker.stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;

    if let Some(reason) = closed_reason {
        let _ = worker.event_tx.send(WorkerEvent::SessionClosed {
            session_id: sid,
            reason,
        });
    }
}

struct WorkerRuntime {
    state: SessionState,
    stdin: ChildStdin,
    terminals: TerminalManager,
    fs_host: Option<Arc<dyn AcpFsHost>>,
    fs_reply_tx: mpsc::UnboundedSender<String>,
    term_wait_tx: mpsc::UnboundedSender<(RequestId, TerminalExitStatus)>,
    event_tx: mpsc::UnboundedSender<WorkerEvent>,
}

async fn handle_worker_command(
    cmd: WorkerCommand,
    state: &mut SessionState,
    stdin: &mut ChildStdin,
    event_tx: &mpsc::UnboundedSender<WorkerEvent>,
) {
    let sid = state.session_id;
    match cmd {
        WorkerCommand::SendPrompt { prompt } => {
            if state.phase != SessionPhase::Ready {
                state.queued_prompt = Some(prompt);
            } else {
                let pid = state.alloc_rpc_id();
                state.prompt_rpc_id = Some(pid);
                state.cancelling_turn = false;
                let req = encode_session_prompt_request(pid, &state.remote_session_id, &prompt);
                if write_json_line(stdin, &req).await.is_err() {
                    state.prompt_rpc_id = None;
                    let _ = event_tx.send(WorkerEvent::TurnError {
                        session_id: sid,
                        code: ERR_INTERNAL_ERROR,
                        message: "Failed sending prompt to agent".to_owned(),
                    });
                }
            }
        }
        WorkerCommand::CancelTurn => {
            state.queued_prompt = None;
            if state.prompt_rpc_id.is_some() {
                state.cancelling_turn = true;
            }
            let pending = std::mem::take(&mut state.pending_perm_rpc_ids);
            for rpc_id in pending {
                let resp = encode_permission_cancelled_response(&rpc_id);
                let _ = write_json_line(stdin, &resp).await;
            }
            if !state.remote_session_id.is_empty() {
                let notif = encode_session_cancel_notification(&state.remote_session_id);
                let _ = write_json_line(stdin, &notif).await;
            }
        }
        WorkerCommand::SetConfigOption { config_id, value } => {
            if state.phase == SessionPhase::Ready {
                let cid = state.alloc_rpc_id();
                let change = PendingConfigChange {
                    fallback_mode: (config_id == "mode").then(|| value.clone()),
                    fallback_model: (config_id == "model").then(|| value.clone()),
                    pending_mode_id: (config_id == "mode").then(|| value.clone()),
                    pending_model_id: (config_id == "model").then(|| value.clone()),
                };
                state.pending_configs.insert(cid, change);
                let req = encode_set_config_option_request(
                    cid,
                    &state.remote_session_id,
                    &config_id,
                    &value,
                );
                let _ = write_json_line(stdin, &req).await;
            }
        }
        WorkerCommand::SetPermissionMode { mode } => {
            state.permission_mode = mode;
        }
        WorkerCommand::RespondPermission { rpc_id, option_id } => {
            state.pending_perm_rpc_ids.retain(|id| id != &rpc_id);
            let resp = match option_id {
                Some(oid) => encode_permission_selected_response(&rpc_id, &oid),
                None => encode_permission_cancelled_response(&rpc_id),
            };
            let _ = write_json_line(stdin, &resp).await;
        }
        WorkerCommand::RespondFsRead { rpc_id, result } => {
            let resp = match result {
                Ok(content) => encode_fs_read_response(&rpc_id, &content),
                Err(err) => encode_error_response(&rpc_id, ERR_RESOURCE_NOT_FOUND, &err),
            };
            let _ = write_json_line(stdin, &resp).await;
        }
        WorkerCommand::RespondFsWrite { rpc_id, result } => {
            let resp = match result {
                Ok(()) => encode_empty_ok_response(&rpc_id),
                Err(err) => encode_error_response(&rpc_id, ERR_INTERNAL_ERROR, &err),
            };
            let _ = write_json_line(stdin, &resp).await;
        }
        WorkerCommand::Close => {}
    }
}

impl WorkerRuntime {
    async fn handle_inbound(&mut self, msg: InboundMessage) {
        let state = &mut self.state;
        let stdin = &mut self.stdin;
        let terminals = &mut self.terminals;
        let fs_host = &self.fs_host;
        let fs_reply_tx = &self.fs_reply_tx;
        let term_wait_tx = &self.term_wait_tx;
        let event_tx = &self.event_tx;
        let sid = state.session_id;
    match msg {
        InboundMessage::Ignored => {}
        InboundMessage::ResponseOk { id, result } => {
            if matches_u64_id(&id, state.init_rpc_id) && state.phase == SessionPhase::InitPending {
                let init_res = parse_init_result(&result);
                if init_res.protocol_version != u64::from(PROTOCOL_VERSION) {
                    state.fatal = true;
                    let _ = event_tx.send(WorkerEvent::SessionError {
                        session_id: sid,
                        message: format!(
                            "Unsupported ACP protocol version: {} (expected {PROTOCOL_VERSION})",
                            init_res.protocol_version
                        ),
                    });
                    return;
                }
                state.init_info = Some(init_res);
                state.phase = SessionPhase::SessionNewPending;
                let new_id = state.alloc_rpc_id();
                state.session_new_rpc_id = Some(new_id);
                let req = encode_session_new_request(new_id, &state.cwd);
                if write_json_line(stdin, &req).await.is_err() {
                    state.fatal = true;
                    let _ = event_tx.send(WorkerEvent::SessionError {
                        session_id: sid,
                        message: "Failed sending session/new".to_owned(),
                    });
                }
                return;
            }

            if state
                .auth_rpc_id
                .is_some_and(|aid| matches_u64_id(&id, aid))
                && state.phase == SessionPhase::AuthPending
            {
                state.auth_rpc_id = None;
                state.phase = SessionPhase::SessionNewPending;
                let new_id = state.alloc_rpc_id();
                state.session_new_rpc_id = Some(new_id);
                let req = encode_session_new_request(new_id, &state.cwd);
                if write_json_line(stdin, &req).await.is_err() {
                    state.fatal = true;
                    let _ = event_tx.send(WorkerEvent::SessionError {
                        session_id: sid,
                        message: "Failed sending session/new after authenticate".to_owned(),
                    });
                }
                return;
            }

            if state
                .session_new_rpc_id
                .is_some_and(|snid| matches_u64_id(&id, snid))
                && state.phase == SessionPhase::SessionNewPending
            {
                let sess_res = parse_session_new_result(&result);
                if sess_res.remote_session_id.is_empty() {
                    state.fatal = true;
                    let _ = event_tx.send(WorkerEvent::SessionError {
                        session_id: sid,
                        message: "Agent returned empty sessionId from session/new".to_owned(),
                    });
                    return;
                }
                state.remote_session_id = sess_res.remote_session_id.clone();
                state.phase = SessionPhase::Ready;
                let init = state.init_info.clone().unwrap_or(InitializeResult {
                    protocol_version: u64::from(PROTOCOL_VERSION),
                    agent_name: String::new(),
                    agent_version: String::new(),
                    supports_load_session: false,
                    supports_image: false,
                    supports_embedded_context: false,
                    auth_methods: Vec::new(),
                });
                let _ = event_tx.send(WorkerEvent::Ready {
                    session_id: sid,
                    init,
                    session: sess_res,
                });
                if let Some(prompt) = state.queued_prompt.take() {
                    let pid = state.alloc_rpc_id();
                    state.prompt_rpc_id = Some(pid);
                    state.cancelling_turn = false;
                    let req = encode_session_prompt_request(pid, &state.remote_session_id, &prompt);
                    let _ = write_json_line(stdin, &req).await;
                }
                return;
            }

            if state
                .prompt_rpc_id
                .is_some_and(|pid| matches_u64_id(&id, pid))
            {
                state.prompt_rpc_id = None;
                state.cancelling_turn = false;
                state.pending_perm_rpc_ids.clear();
                let stop_raw = result
                    .get("stopReason")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let stop_reason = StopReason::from_wire(stop_raw);
                let _ = event_tx.send(WorkerEvent::TurnDone {
                    session_id: sid,
                    stop_reason,
                });
                return;
            }

            if let RequestId::Int(raw_id) = id
                && let Ok(uid) = u64::try_from(raw_id)
                && let Some(change) = state.pending_configs.remove(&uid)
            {
                if let Some(arr) = result
                    .get("configOptions")
                    .and_then(serde_json::Value::as_array)
                {
                    let options = parse_config_options_array(arr);
                    let _ = event_tx.send(WorkerEvent::ConfigOptionsUpdated {
                        session_id: sid,
                        options,
                    });
                } else if let Some(model_id) = change.pending_model_id {
                    let _ = event_tx.send(WorkerEvent::Update {
                        session_id: sid,
                        update: SessionUpdate::CurrentModel { model_id },
                    });
                } else if let Some(mode_id) = change.pending_mode_id {
                    let _ = event_tx.send(WorkerEvent::Update {
                        session_id: sid,
                        update: SessionUpdate::CurrentMode { mode_id },
                    });
                }
            }
        }
        InboundMessage::ResponseErr {
            id, code, message, ..
        } => {
            let err_text = if message.is_empty() {
                format!("ACP error ({code})")
            } else {
                message
            };

            if state
                .session_new_rpc_id
                .is_some_and(|snid| matches_u64_id(&id, snid))
                && state.phase == SessionPhase::SessionNewPending
                && code == ERR_AUTH_REQUIRED
                && !state.auth_attempted
            {
                let auth_method = state
                    .init_info
                    .as_ref()
                    .and_then(|info| info.auth_methods.first().cloned());
                if let Some(method_id) = auth_method {
                    state.auth_attempted = true;
                    state.phase = SessionPhase::AuthPending;
                    let aid = state.alloc_rpc_id();
                    state.auth_rpc_id = Some(aid);
                    let req = encode_authenticate_request(aid, &method_id);
                    if write_json_line(stdin, &req).await.is_err() {
                        state.fatal = true;
                        let _ = event_tx.send(WorkerEvent::SessionError {
                            session_id: sid,
                            message: "Failed sending authenticate request".to_owned(),
                        });
                    }
                    return;
                }
            }

            if matches_u64_id(&id, state.init_rpc_id)
                || state
                    .auth_rpc_id
                    .is_some_and(|aid| matches_u64_id(&id, aid))
                || state
                    .session_new_rpc_id
                    .is_some_and(|snid| matches_u64_id(&id, snid))
            {
                state.fatal = true;
                let _ = event_tx.send(WorkerEvent::SessionError {
                    session_id: sid,
                    message: err_text,
                });
                return;
            }

            if state
                .prompt_rpc_id
                .is_some_and(|pid| matches_u64_id(&id, pid))
            {
                state.prompt_rpc_id = None;
                state.cancelling_turn = false;
                state.pending_perm_rpc_ids.clear();
                let _ = event_tx.send(WorkerEvent::TurnError {
                    session_id: sid,
                    code,
                    message: err_text,
                });
                return;
            }

            if let RequestId::Int(raw_id) = id
                && let Ok(uid) = u64::try_from(raw_id)
                && let Some(mut change) = state.pending_configs.remove(&uid)
            {
                if let Some(mode_val) = change.fallback_mode.take() {
                    let fid = state.alloc_rpc_id();
                    state.pending_configs.insert(
                        fid,
                        PendingConfigChange {
                            fallback_mode: None,
                            fallback_model: None,
                            pending_mode_id: Some(mode_val.clone()),
                            pending_model_id: None,
                        },
                    );
                    let req = encode_set_mode_request(fid, &state.remote_session_id, &mode_val);
                    let _ = write_json_line(stdin, &req).await;
                } else if let Some(model_val) = change.fallback_model.take() {
                    let fid = state.alloc_rpc_id();
                    state.pending_configs.insert(
                        fid,
                        PendingConfigChange {
                            fallback_mode: None,
                            fallback_model: None,
                            pending_mode_id: None,
                            pending_model_id: Some(model_val.clone()),
                        },
                    );
                    let req = encode_set_model_request(fid, &state.remote_session_id, &model_val);
                    let _ = write_json_line(stdin, &req).await;
                }
            }
        }
        InboundMessage::SessionUpdate { update, .. } => {
            let _ = event_tx.send(WorkerEvent::Update {
                session_id: sid,
                update,
            });
        }
        InboundMessage::RequestPermission(req) => {
            if state.cancelling_turn {
                let resp = encode_permission_cancelled_response(&req.rpc_id);
                let _ = write_json_line(stdin, &resp).await;
            } else if should_auto_allow(state.permission_mode, req.kind) {
                let resp = match pick_auto_allow_option(&req.options) {
                    Some(oid) => encode_permission_selected_response(&req.rpc_id, oid),
                    None => encode_permission_cancelled_response(&req.rpc_id),
                };
                let _ = write_json_line(stdin, &resp).await;
            } else {
                state.pending_perm_rpc_ids.push(req.rpc_id.clone());
                let _ = event_tx.send(WorkerEvent::PermissionReq {
                    session_id: sid,
                    req,
                });
            }
        }
        InboundMessage::FsReadTextFile {
            id,
            path,
            line,
            limit,
            ..
        } => {
            if let Some(host) = fs_host {
                let host = Arc::clone(host);
                let reply_tx = fs_reply_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let wire = match host.read_text_file(Path::new(&path), line, limit) {
                        Ok(content) => encode_fs_read_response(&id, &content),
                        Err(e) => encode_error_response(&id, e.rpc_code(), &e.to_string()),
                    };
                    let _ = reply_tx.send(wire);
                });
            } else {
                let _ = event_tx.send(WorkerEvent::FsReadReq {
                    session_id: sid,
                    rpc_id: id,
                    path,
                    line,
                    limit,
                });
            }
        }
        InboundMessage::FsWriteTextFile {
            id, path, content, ..
        } => {
            if let Some(host) = fs_host {
                let host = Arc::clone(host);
                let reply_tx = fs_reply_tx.clone();
                tokio::task::spawn_blocking(move || {
                    let wire = match host.write_text_file(Path::new(&path), &content) {
                        Ok(_) => encode_empty_ok_response(&id),
                        Err(e) => encode_error_response(&id, e.rpc_code(), &e.to_string()),
                    };
                    let _ = reply_tx.send(wire);
                });
            } else {
                let _ = event_tx.send(WorkerEvent::FsWriteReq {
                    session_id: sid,
                    rpc_id: id,
                    path,
                    content,
                });
            }
        }
        InboundMessage::TerminalCreate {
            id,
            session_id,
            command,
            args,
            cwd,
            env,
            output_byte_limit,
        } => {
            let eff_cwd = cwd.as_deref().unwrap_or(&state.cwd);
            let resp = match terminals.create(TerminalSpawnSpec {
                owner: sid,
                remote_session_id: &session_id,
                command: &command,
                args: &args,
                cwd: eff_cwd,
                env: &env,
                output_byte_limit,
            }) {
                Ok(tid) => encode_terminal_create_response(&id, &tid),
                Err(e) => encode_error_response(&id, ERR_INTERNAL_ERROR, &e.to_string()),
            };
            let _ = write_json_line(stdin, &resp).await;
        }
        InboundMessage::TerminalOutput {
            id,
            session_id,
            terminal_id,
        } => {
            let resp = match terminals.output(sid, &session_id, &terminal_id) {
                Ok(out) => encode_terminal_output_response(
                    &id,
                    &out.output,
                    out.truncated,
                    out.exit_status.as_ref(),
                ),
                Err(TerminalError::NotFound) => {
                    encode_error_response(&id, ERR_RESOURCE_NOT_FOUND, "Unknown terminalId")
                }
                Err(e) => encode_error_response(&id, ERR_INTERNAL_ERROR, &e.to_string()),
            };
            let _ = write_json_line(stdin, &resp).await;
        }
        InboundMessage::TerminalWaitForExit {
            id,
            session_id,
            terminal_id,
        } => match terminals.wait_for_exit(sid, &session_id, &terminal_id) {
            Ok(WaitHandle::Ready(status)) => {
                let resp = encode_terminal_wait_response(&id, &status);
                let _ = write_json_line(stdin, &resp).await;
            }
            Ok(WaitHandle::Pending(rx)) => {
                let tx = term_wait_tx.clone();
                tokio::spawn(async move {
                    let status = rx.await.unwrap_or(TerminalExitStatus {
                        exit_code: None,
                        signal: Some("SIGKILL".to_owned()),
                    });
                    let _ = tx.send((id, status));
                });
            }
            Err(TerminalError::NotFound) => {
                let resp = encode_error_response(&id, ERR_RESOURCE_NOT_FOUND, "Unknown terminalId");
                let _ = write_json_line(stdin, &resp).await;
            }
            Err(e) => {
                let resp = encode_error_response(&id, ERR_INTERNAL_ERROR, &e.to_string());
                let _ = write_json_line(stdin, &resp).await;
            }
        },
        InboundMessage::TerminalKill {
            id,
            session_id,
            terminal_id,
        } => {
            let resp = match terminals.kill(sid, &session_id, &terminal_id).await {
                Ok(()) => encode_empty_ok_response(&id),
                Err(TerminalError::NotFound) => {
                    encode_error_response(&id, ERR_RESOURCE_NOT_FOUND, "Unknown terminalId")
                }
                Err(e) => encode_error_response(&id, ERR_INTERNAL_ERROR, &e.to_string()),
            };
            let _ = write_json_line(stdin, &resp).await;
        }
        InboundMessage::TerminalRelease {
            id,
            session_id,
            terminal_id,
        } => {
            let resp = match terminals.release(sid, &session_id, &terminal_id) {
                Ok(()) => encode_empty_ok_response(&id),
                Err(TerminalError::NotFound) => {
                    encode_error_response(&id, ERR_RESOURCE_NOT_FOUND, "Unknown terminalId")
                }
                Err(e) => encode_error_response(&id, ERR_INTERNAL_ERROR, &e.to_string()),
            };
            tokio::task::yield_now().await;
            let _ = write_json_line(stdin, &resp).await;
        }
        InboundMessage::InvalidParams { id, message } => {
            let resp = encode_error_response(&id, ERR_INVALID_PARAMS, &message);
            let _ = write_json_line(stdin, &resp).await;
        }
        InboundMessage::UnsupportedRequest { id, method } => {
            let resp = encode_error_response(
                &id,
                ERR_METHOD_NOT_FOUND,
                &format!("Method not supported: {method}"),
            );
            let _ = write_json_line(stdin, &resp).await;
        }
    }
    }
}

pub fn canonicalize_cwd(cwd: &Path) -> PathBuf {
    let target = if cwd.as_os_str().is_empty() {
        Path::new(".")
    } else {
        cwd
    };
    if let Ok(canon) = std::fs::canonicalize(target) {
        return canon;
    }
    if target.is_absolute() {
        return target.to_path_buf();
    }
    if let Ok(cur) = std::env::current_dir() {
        return cur.join(target);
    }
    PathBuf::from("/tmp")
}

fn matches_u64_id(id: &RequestId, target: u64) -> bool {
    matches!(id, RequestId::Int(v) if *v >= 0 && (*v as u64) == target)
}

fn pick_auto_allow_option(options: &[PermissionOption]) -> Option<&str> {
    options
        .iter()
        .find(|o| o.kind == "allow_once")
        .or_else(|| options.iter().find(|o| o.kind == "allow_always"))
        .or_else(|| options.first())
        .map(|o| o.option_id.as_str())
}

fn should_auto_allow(mode: PermissionMode, kind: ToolKind) -> bool {
    match mode {
        PermissionMode::AllowAll => true,
        PermissionMode::AutoRead => {
            matches!(kind, ToolKind::Read | ToolKind::Search | ToolKind::Think)
        }
        PermissionMode::Ask => false,
    }
}

async fn write_json_line(stdin: &mut ChildStdin, json_line: &str) -> std::io::Result<()> {
    stdin.write_all(json_line.as_bytes()).await?;
    stdin.write_all(b"\n").await?;
    stdin.flush().await
}

fn spawn_stderr_drain(
    mut stderr: tokio::process::ChildStderr,
    buf: Arc<Mutex<Vec<u8>>>,
) -> JoinHandle<()> {
    const MAX_STDERR_BYTES: usize = 65_536;
    tokio::spawn(async move {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                    let rem = MAX_STDERR_BYTES.saturating_sub(guard.len());
                    if rem > 0 {
                        guard.extend_from_slice(&chunk[..n.min(rem)]);
                    }
                }
            }
        }
    })
}

fn first_stderr_line(buf: &Arc<Mutex<Vec<u8>>>) -> Option<String> {
    let guard = buf.lock().unwrap_or_else(|e| e.into_inner());
    let text = String::from_utf8_lossy(&guard);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        trimmed
            .lines()
            .next()
            .unwrap_or(trimmed)
            .to_owned(),
    )
}
