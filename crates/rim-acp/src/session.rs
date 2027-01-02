use std::collections::VecDeque;

use crate::client::WorkerEvent;
use crate::protocol::{
    ConfigOption, InitializeResult, NewSessionResult, PermissionRequest, PlanEntry, RequestId,
    SessionId, SessionUpdate, SlashCommand, ToolCallLocation, ToolCallStatus, ToolDiff, ToolKind,
    UsageInfo,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    Connecting,
    Idle,
    Running,
    WaitingPermission,
    Error { message: String },
    Closed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamItem {
    UserMsg {
        text: String,
        refs: Vec<String>,
    },
    Thought {
        text: String,
        expanded: bool,
        start_ms: u64,
        elapsed_ms: u64,
    },
    AgentText {
        text: String,
    },
    ToolCall {
        id: String,
        title: String,
        kind: ToolKind,
        status: ToolCallStatus,
        expanded: bool,
        content_text: String,
        diffs: Vec<ToolDiff>,
        terminal_id: Option<String>,
        terminal_tail: String,
        added_lines: u64,
        deleted_lines: u64,
        locations: Vec<ToolCallLocation>,
    },
    SystemNote {
        text: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditedFileEntry {
    pub path: String,
    pub baseline: Option<String>,
    pub created_file: bool,
    pub latest_content: String,
    pub added_lines: u64,
    pub deleted_lines: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSessionState {
    pub id: SessionId,
    pub agent_name: String,
    pub agent_version: String,
    pub remote_session_id: String,
    pub title: Option<String>,
    pub updated_at: Option<String>,
    pub status: SessionStatus,
    pub items: Vec<StreamItem>,
    pub plan: Vec<PlanEntry>,
    pub pending_permissions: VecDeque<PermissionRequest>,
    pub edited_files: Vec<EditedFileEntry>,
    pub config_options: Vec<ConfigOption>,
    pub available_commands: Vec<SlashCommand>,
    pub usage: Option<UsageInfo>,
}

impl AcpSessionState {
    pub fn new(id: SessionId) -> Self {
        Self {
            id,
            agent_name: String::new(),
            agent_version: String::new(),
            remote_session_id: String::new(),
            title: None,
            updated_at: None,
            status: SessionStatus::Connecting,
            items: Vec::new(),
            plan: Vec::new(),
            pending_permissions: VecDeque::new(),
            edited_files: Vec::new(),
            config_options: Vec::new(),
            available_commands: Vec::new(),
            usage: None,
        }
    }

    pub fn push_user_message(&mut self, text: impl Into<String>, refs: Vec<String>) {
        self.items.push(StreamItem::UserMsg {
            text: text.into(),
            refs,
        });
        self.status = SessionStatus::Running;
    }

    pub fn apply_ready(&mut self, init: &InitializeResult, session: &NewSessionResult) {
        self.agent_name = init.agent_name.clone();
        self.agent_version = init.agent_version.clone();
        self.remote_session_id = session.remote_session_id.clone();
        self.config_options = session.config_options.clone();
        self.status = SessionStatus::Idle;
    }

    pub fn apply_config_options(&mut self, options: Vec<ConfigOption>) {
        self.config_options = merge_config_options(&self.config_options, options);
    }

    pub fn apply_update(&mut self, update: SessionUpdate, now_ms: u64) {
        match update {
            SessionUpdate::AgentMessageChunk { text } => {
                if text.is_empty() {
                    return;
                }
                if let Some(StreamItem::AgentText { text: existing }) = self.items.last_mut() {
                    existing.push_str(&text);
                } else {
                    self.items.push(StreamItem::AgentText { text });
                }
            }
            SessionUpdate::AgentThoughtChunk { text } => {
                if text.is_empty() {
                    return;
                }
                if let Some(StreamItem::Thought {
                    text: existing,
                    start_ms,
                    elapsed_ms,
                    ..
                }) = self.items.last_mut()
                {
                    existing.push_str(&text);
                    *elapsed_ms = now_ms.saturating_sub(*start_ms);
                } else {
                    self.items.push(StreamItem::Thought {
                        text,
                        expanded: false,
                        start_ms: now_ms,
                        elapsed_ms: 100,
                    });
                }
            }
            SessionUpdate::UserMessageChunk { text } => {
                if text.is_empty() {
                    return;
                }
                if let Some(StreamItem::UserMsg {
                    text: existing,
                    refs,
                }) = self.items.last_mut()
                    && refs.is_empty()
                {
                    existing.push_str(&text);
                } else {
                    self.items.push(StreamItem::UserMsg {
                        text,
                        refs: Vec::new(),
                    });
                }
            }
            SessionUpdate::ToolCall(upd) | SessionUpdate::ToolCallUpdate(upd) => {
                let record_diffs = upd.diffs.clone();
                let found = self
                    .items
                    .iter()
                    .position(|item| matches!(item, StreamItem::ToolCall { id, .. } if *id == upd.tool_call_id));

                match found {
                    Some(idx) => {
                        if let StreamItem::ToolCall {
                            title,
                            kind,
                            status,
                            expanded,
                            content_text,
                            diffs,
                            terminal_id,
                            added_lines,
                            deleted_lines,
                            locations,
                            ..
                        } = &mut self.items[idx]
                        {
                            if let Some(next_title) = upd.title
                                && !next_title.is_empty()
                            {
                                *title = next_title;
                            }
                            if let Some(next_kind) = upd.kind {
                                *kind = next_kind;
                            }
                            if let Some(next_status) = upd.status {
                                *status = next_status;
                            }
                            let replace_content = upd.has_content
                                || !upd.content_text.is_empty()
                                || !upd.diffs.is_empty()
                                || upd.terminal_id.is_some();
                            if replace_content {
                                *content_text = upd.content_text;
                                *diffs = upd.diffs;
                                *terminal_id = upd.terminal_id;
                                if diffs.is_empty() {
                                    *added_lines = 0;
                                    *deleted_lines = 0;
                                } else {
                                    let (a, d) = count_diffs_lines(diffs);
                                    *added_lines = a;
                                    *deleted_lines = d;
                                }
                                if !diffs.is_empty() || terminal_id.is_some() {
                                    *expanded = true;
                                }
                            }
                            if upd.has_locations || !upd.locations.is_empty() {
                                *locations = upd.locations;
                            }
                        }
                    }
                    None => {
                        let kind = upd.kind.unwrap_or(ToolKind::Other);
                        let status = upd.status.unwrap_or(ToolCallStatus::Pending);
                        let (added_lines, deleted_lines) = if upd.diffs.is_empty() {
                            (0, 0)
                        } else {
                            count_diffs_lines(&upd.diffs)
                        };
                        let title = match upd.title {
                            Some(t) if !t.is_empty() => t,
                            _ => upd
                                .locations
                                .first()
                                .map(|loc| loc.path.clone())
                                .unwrap_or_else(|| kind.label().to_owned()),
                        };
                        let expanded = !upd.diffs.is_empty() || upd.terminal_id.is_some();
                        self.items.push(StreamItem::ToolCall {
                            id: upd.tool_call_id,
                            title,
                            kind,
                            status,
                            expanded,
                            content_text: upd.content_text,
                            diffs: upd.diffs,
                            terminal_id: upd.terminal_id,
                            terminal_tail: String::new(),
                            added_lines,
                            deleted_lines,
                            locations: upd.locations,
                        });
                    }
                }

                for diff in &record_diffs {
                    if !diff.path.is_empty() {
                        self.record_diff_edit(diff);
                    }
                }
            }
            SessionUpdate::Plan { entries } => {
                self.plan = entries;
            }
            SessionUpdate::AvailableCommands { commands } => {
                self.available_commands = commands;
            }
            SessionUpdate::ConfigOptions { options } => {
                self.config_options = merge_config_options(&self.config_options, options);
            }
            SessionUpdate::CurrentMode { mode_id } => {
                for opt in &mut self.config_options {
                    if opt.id == "mode" || opt.category == "mode" {
                        opt.current_value = mode_id.clone();
                    }
                }
            }
            SessionUpdate::CurrentModel { model_id } => {
                for opt in &mut self.config_options {
                    if opt.id == "model" || opt.category == "model" {
                        opt.current_value = model_id.clone();
                    }
                }
            }
            SessionUpdate::SessionInfo {
                title,
                has_title,
                updated_at,
                has_updated_at,
            } => {
                if has_title {
                    self.title = title;
                }
                if has_updated_at {
                    self.updated_at = updated_at;
                }
            }
            SessionUpdate::Usage(usage) => {
                self.usage = Some(usage);
            }
            SessionUpdate::Unknown { .. } => {}
        }
    }

    pub fn apply_terminal_chunk(&mut self, terminal_id: &str, tail: &str) {
        for item in self.items.iter_mut().rev() {
            if let StreamItem::ToolCall {
                terminal_id: Some(tid),
                terminal_tail,
                expanded,
                ..
            } = item
                && tid == terminal_id
            {
                *terminal_tail = tail.to_owned();
                *expanded = true;
                return;
            }
        }
    }

    pub fn push_permission(&mut self, req: PermissionRequest) {
        self.pending_permissions.push_back(req);
        self.status = SessionStatus::WaitingPermission;
    }

    pub fn resolve_permission(&mut self, rpc_id: &RequestId) {
        self.pending_permissions.retain(|p| &p.rpc_id != rpc_id);
        if self.pending_permissions.is_empty() && self.status == SessionStatus::WaitingPermission {
            self.status = SessionStatus::Running;
        }
    }

    pub fn clear_permissions(&mut self) {
        self.pending_permissions.clear();
        if self.status == SessionStatus::WaitingPermission {
            self.status = SessionStatus::Running;
        }
    }

    pub fn record_fs_write(&mut self, path: &str, baseline: Option<String>, new_content: &str) {
        let created_file = baseline.is_none();
        self.upsert_edited_file(path, baseline, created_file, new_content);
    }

    pub fn record_diff_edit(&mut self, diff: &ToolDiff) {
        let created_file = diff.old_text.is_none();
        self.upsert_edited_file(&diff.path, diff.old_text.clone(), created_file, &diff.new_text);
    }

    pub fn apply_event(&mut self, event: &WorkerEvent, now_ms: u64) {
        match event {
            WorkerEvent::Ready { init, session, .. } => self.apply_ready(init, session),
            WorkerEvent::Update { update, .. } => self.apply_update(update.clone(), now_ms),
            WorkerEvent::TurnDone { .. } => {
                self.pending_permissions.clear();
                self.status = SessionStatus::Idle;
            }
            WorkerEvent::TurnError { message, .. } => {
                self.pending_permissions.clear();
                self.status = SessionStatus::Idle;
                self.items.push(StreamItem::SystemNote {
                    text: message.clone(),
                    is_error: true,
                });
            }
            WorkerEvent::ConfigOptionsUpdated { options, .. } => {
                self.apply_config_options(options.clone());
            }
            WorkerEvent::PermissionReq { req, .. } => self.push_permission(req.clone()),
            WorkerEvent::TerminalOutputChunk(chunk) => {
                self.apply_terminal_chunk(&chunk.terminal_id, &chunk.tail);
            }
            WorkerEvent::SessionError { message, .. } => {
                self.pending_permissions.clear();
                self.status = SessionStatus::Error {
                    message: message.clone(),
                };
            }
            WorkerEvent::SessionClosed { reason, .. } => {
                self.pending_permissions.clear();
                self.status = SessionStatus::Closed {
                    reason: reason.clone(),
                };
            }
            WorkerEvent::FsReadReq { .. } | WorkerEvent::FsWriteReq { .. } => {}
        }
    }

    fn upsert_edited_file(
        &mut self,
        path: &str,
        baseline: Option<String>,
        created_file: bool,
        new_content: &str,
    ) {
        if let Some(existing) = self.edited_files.iter_mut().find(|e| e.path == path) {
            existing.latest_content = new_content.to_owned();
            let base = existing.baseline.as_deref().unwrap_or("");
            let (a, d) = count_line_diff(base, new_content);
            existing.added_lines = a;
            existing.deleted_lines = d;
        } else {
            let base = baseline.as_deref().unwrap_or("");
            let (added_lines, deleted_lines) = count_line_diff(base, new_content);
            self.edited_files.push(EditedFileEntry {
                path: path.to_owned(),
                baseline,
                created_file,
                latest_content: new_content.to_owned(),
                added_lines,
                deleted_lines,
            });
        }
    }
}

pub fn merge_config_options(
    existing: &[ConfigOption],
    incoming: Vec<ConfigOption>,
) -> Vec<ConfigOption> {
    let mut merged = incoming;
    for prev in existing {
        if !prev.synthesized {
            continue;
        }
        let has_match = merged.iter().any(|opt| {
            opt.id == prev.id || (!prev.category.is_empty() && opt.category == prev.category)
        });
        if !has_match {
            merged.push(prev.clone());
        }
    }
    merged
}

pub fn humanize_count(n: u64) -> String {
    if n >= 1_000_000 {
        let whole = n / 1_000_000;
        let tenths = (n % 1_000_000) / 100_000;
        if tenths > 0 {
            format!("{whole}.{tenths}M")
        } else {
            format!("{whole}M")
        }
    } else if n >= 1_000 {
        let whole = n / 1_000;
        let tenths = (n % 1_000) / 100;
        if n < 10_000 && tenths > 0 {
            format!("{whole}.{tenths}k")
        } else {
            format!("{whole}k")
        }
    } else {
        n.to_string()
    }
}

pub fn format_elapsed(ms: u64) -> String {
    if ms < 100 {
        return "0.1s".to_owned();
    }
    if ms < 60_000 {
        let secs = ms / 1_000;
        let tenths = (ms % 1_000) / 100;
        return format!("{secs}.{tenths}s");
    }
    let mins = ms / 60_000;
    let secs = (ms % 60_000) / 1_000;
    format!("{mins}m {secs}s")
}

fn count_diffs_lines(diffs: &[ToolDiff]) -> (u64, u64) {
    let mut added = 0;
    let mut deleted = 0;
    for diff in diffs {
        let old = diff.old_text.as_deref().unwrap_or("");
        let (a, d) = count_line_diff(old, &diff.new_text);
        added += a;
        deleted += d;
    }
    (added, deleted)
}

fn count_line_diff(old_text: &str, new_text: &str) -> (u64, u64) {
    let old_lines: Vec<&str> = split_lines_for_diff(old_text);
    let new_lines: Vec<&str> = split_lines_for_diff(new_text);

    let mut prefix = 0;
    let min_len = old_lines.len().min(new_lines.len());
    while prefix < min_len && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }

    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let old_mid = &old_lines[prefix..old_end];
    let new_mid = &new_lines[prefix..new_end];

    if old_mid.is_empty() || new_mid.is_empty() {
        return (new_mid.len() as u64, old_mid.len() as u64);
    }

    if old_mid.len().saturating_mul(new_mid.len()) > 262_144 {
        return (new_mid.len() as u64, old_mid.len() as u64);
    }

    let cols = new_mid.len() + 1;
    let mut prev = vec![0usize; cols];
    let mut curr = vec![0usize; cols];
    for o in old_mid {
        for (j, n) in new_mid.iter().enumerate() {
            curr[j + 1] = if o == n {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
        curr.fill(0);
    }
    let lcs = prev[new_mid.len()];
    ((new_mid.len() - lcs) as u64, (old_mid.len() - lcs) as u64)
}

fn split_lines_for_diff(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().collect()
}
