use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL_VERSION: u32 = 1;
pub const CLIENT_NAME: &str = "rim";
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL_ERROR: i64 = -32603;
pub const ERR_AUTH_REQUIRED: i64 = -32000;
pub const ERR_RESOURCE_NOT_FOUND: i64 = -32002;
pub const ERR_REQUEST_CANCELLED: i64 = -32800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    Ask,
    AutoRead,
    AllowAll,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Int(i64),
    Str(String),
}

impl RequestId {
    pub fn to_json_value(&self) -> Value {
        match self {
            Self::Int(n) => Value::from(*n),
            Self::Str(s) => Value::from(s.as_str()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
}

impl ToolKind {
    pub fn from_wire(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "read" => Self::Read,
            "edit" | "write" => Self::Edit,
            "delete" | "remove" => Self::Delete,
            "move" | "rename" => Self::Move,
            "search" | "grep" | "find" => Self::Search,
            "execute" | "exec" | "command" | "shell" | "terminal" => Self::Execute,
            "think" => Self::Think,
            "fetch" | "web" => Self::Fetch,
            "switch_mode" => Self::SwitchMode,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Edit => "edit",
            Self::Delete => "del",
            Self::Move => "move",
            Self::Search => "search",
            Self::Execute => "exec",
            Self::Think => "think",
            Self::Fetch => "fetch",
            Self::SwitchMode => "mode",
            Self::Other => "tool",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

impl ToolCallStatus {
    pub fn from_wire(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "in_progress" | "running" => Self::InProgress,
            "completed" | "done" | "success" => Self::Completed,
            "failed" | "error" | "cancelled" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

impl PlanStatus {
    pub fn from_wire(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "in_progress" | "active" => Self::InProgress,
            "completed" | "done" => Self::Completed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Unknown(String),
}

impl StopReason {
    pub fn from_wire(s: &str) -> Self {
        match s {
            "" | "end_turn" => Self::EndTurn,
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurnRequests,
            "refusal" => Self::Refusal,
            "cancelled" => Self::Cancelled,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::EndTurn => "end_turn",
            Self::MaxTokens => "max_tokens",
            Self::MaxTurnRequests => "max_turn_requests",
            Self::Refusal => "refusal",
            Self::Cancelled => "cancelled",
            Self::Unknown(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedResource {
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    Audio {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    Resource {
        resource: EmbeddedResource,
    },
    ResourceLink {
        uri: String,
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
    },
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvVariable {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalExitStatus {
    pub exit_code: Option<u64>,
    pub signal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDiff {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallLocation {
    pub path: String,
    pub line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallUpdate {
    pub tool_call_id: String,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolCallStatus>,
    pub has_content: bool,
    pub content_text: String,
    pub diffs: Vec<ToolDiff>,
    pub terminal_id: Option<String>,
    pub has_locations: bool,
    pub locations: Vec<ToolCallLocation>,
    pub raw_input: String,
    pub raw_output: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    pub content: String,
    pub priority: String,
    pub status: PlanStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    pub input_hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub category: String,
    pub current_value: String,
    pub options: Vec<ConfigChoice>,
    pub synthesized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub rpc_id: RequestId,
    pub session_id: String,
    pub tool_call_id: String,
    pub title: String,
    pub kind: ToolKind,
    pub detail: String,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageInfo {
    pub used: u64,
    pub size: u64,
    pub cost_amount: Option<String>,
    pub cost_currency: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitializeResult {
    pub protocol_version: u64,
    pub agent_name: String,
    pub agent_version: String,
    pub supports_load_session: bool,
    pub supports_image: bool,
    pub supports_embedded_context: bool,
    pub auth_methods: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionResult {
    pub remote_session_id: String,
    pub config_options: Vec<ConfigOption>,
    pub current_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionUpdate {
    AgentMessageChunk {
        text: String,
    },
    AgentThoughtChunk {
        text: String,
    },
    UserMessageChunk {
        text: String,
    },
    ToolCall(ToolCallUpdate),
    ToolCallUpdate(ToolCallUpdate),
    Plan {
        entries: Vec<PlanEntry>,
    },
    AvailableCommands {
        commands: Vec<SlashCommand>,
    },
    ConfigOptions {
        options: Vec<ConfigOption>,
    },
    CurrentMode {
        mode_id: String,
    },
    CurrentModel {
        model_id: String,
    },
    SessionInfo {
        title: Option<String>,
        has_title: bool,
        updated_at: Option<String>,
        has_updated_at: bool,
    },
    Usage(UsageInfo),
    Unknown {
        kind: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum InboundMessage {
    ResponseOk {
        id: RequestId,
        result: Value,
    },
    ResponseErr {
        id: RequestId,
        code: i64,
        message: String,
        data: Option<Value>,
    },
    SessionUpdate {
        remote_session_id: String,
        update: SessionUpdate,
    },
    RequestPermission(PermissionRequest),
    FsReadTextFile {
        id: RequestId,
        session_id: String,
        path: String,
        line: Option<u64>,
        limit: Option<u64>,
    },
    FsWriteTextFile {
        id: RequestId,
        session_id: String,
        path: String,
        content: String,
    },
    TerminalCreate {
        id: RequestId,
        session_id: String,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<EnvVariable>,
        output_byte_limit: Option<u64>,
    },
    TerminalOutput {
        id: RequestId,
        session_id: String,
        terminal_id: String,
    },
    TerminalWaitForExit {
        id: RequestId,
        session_id: String,
        terminal_id: String,
    },
    TerminalKill {
        id: RequestId,
        session_id: String,
        terminal_id: String,
    },
    TerminalRelease {
        id: RequestId,
        session_id: String,
        terminal_id: String,
    },
    InvalidParams {
        id: RequestId,
        message: String,
    },
    UnsupportedRequest {
        id: RequestId,
        method: String,
    },
    Ignored,
}

pub fn encode_initialize_request(id: u64) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": true,
                    "writeTextFile": true
                },
                "terminal": true
            },
            "clientInfo": {
                "name": CLIENT_NAME,
                "version": CLIENT_VERSION
            }
        }
    })
    .to_string()
}

pub fn encode_authenticate_request(id: u64, method_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "authenticate",
        "params": {
            "methodId": method_id
        }
    })
    .to_string()
}

pub fn encode_session_new_request(id: u64, cwd: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": []
        }
    })
    .to_string()
}

pub fn encode_session_prompt_request(
    id: u64,
    remote_session_id: &str,
    prompt: &[ContentBlock],
) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": remote_session_id,
            "prompt": prompt
        }
    })
    .to_string()
}

pub fn encode_session_prompt_text_request(
    id: u64,
    remote_session_id: &str,
    text: &str,
) -> String {
    let blocks = [ContentBlock::text(text)];
    encode_session_prompt_request(id, remote_session_id, &blocks)
}

pub fn encode_session_cancel_notification(remote_session_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {
            "sessionId": remote_session_id
        }
    })
    .to_string()
}

pub fn encode_set_config_option_request(
    id: u64,
    remote_session_id: &str,
    config_id: &str,
    value: &str,
) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_config_option",
        "params": {
            "sessionId": remote_session_id,
            "configId": config_id,
            "value": value
        }
    })
    .to_string()
}

pub fn encode_set_mode_request(id: u64, remote_session_id: &str, mode_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_mode",
        "params": {
            "sessionId": remote_session_id,
            "modeId": mode_id
        }
    })
    .to_string()
}

pub fn encode_set_model_request(id: u64, remote_session_id: &str, model_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_model",
        "params": {
            "sessionId": remote_session_id,
            "modelId": model_id
        }
    })
    .to_string()
}

pub fn encode_permission_selected_response(id: &RequestId, option_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": {
            "outcome": {
                "outcome": "selected",
                "optionId": option_id
            }
        }
    })
    .to_string()
}

pub fn encode_permission_cancelled_response(id: &RequestId) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": {
            "outcome": {
                "outcome": "cancelled"
            }
        }
    })
    .to_string()
}

pub fn encode_fs_read_response(id: &RequestId, content: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": {
            "content": content
        }
    })
    .to_string()
}

pub fn encode_empty_ok_response(id: &RequestId) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": {}
    })
    .to_string()
}

pub fn encode_terminal_create_response(id: &RequestId, terminal_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": {
            "terminalId": terminal_id
        }
    })
    .to_string()
}

pub fn encode_terminal_output_response(
    id: &RequestId,
    output: &str,
    truncated: bool,
    exit_status: Option<&TerminalExitStatus>,
) -> String {
    let mut result = serde_json::Map::new();
    result.insert("output".to_owned(), Value::from(output));
    result.insert("truncated".to_owned(), Value::from(truncated));
    if let Some(status) = exit_status {
        result.insert(
            "exitStatus".to_owned(),
            json!({
                "exitCode": status.exit_code,
                "signal": status.signal
            }),
        );
    }
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": Value::Object(result)
    })
    .to_string()
}

pub fn encode_terminal_wait_response(id: &RequestId, exit_status: &TerminalExitStatus) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "result": {
            "exitCode": exit_status.exit_code,
            "signal": exit_status.signal
        }
    })
    .to_string()
}

pub fn encode_error_response(id: &RequestId, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id.to_json_value(),
        "error": {
            "code": code,
            "message": message
        }
    })
    .to_string()
}

pub fn parse_rpc_id(val: &Value) -> Option<RequestId> {
    let id_val = val.get("id")?;
    if let Some(n) = id_val.as_i64() {
        return Some(RequestId::Int(n));
    }
    if let Some(s) = id_val.as_str() {
        return Some(RequestId::Str(s.to_owned()));
    }
    None
}

pub fn parse_init_result(result: &Value) -> InitializeResult {
    let protocol_version = match result.get("protocolVersion") {
        Some(v) => v
            .as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            .unwrap_or(0),
        None => 0,
    };

    let (agent_name, agent_version) = match result.get("agentInfo").and_then(Value::as_object) {
        Some(info) => (
            obj_str(info, "name").to_owned(),
            obj_str(info, "version").to_owned(),
        ),
        None => (String::new(), String::new()),
    };

    let mut supports_load_session = false;
    let mut supports_image = false;
    let mut supports_embedded_context = false;
    if let Some(caps) = result.get("agentCapabilities").and_then(Value::as_object) {
        supports_load_session =
            obj_bool(caps, "loadSession") || obj_bool(caps, "load_session");
        if let Some(pc) = caps.get("promptCapabilities").and_then(Value::as_object) {
            supports_image = obj_bool(pc, "image");
            supports_embedded_context =
                obj_bool(pc, "embeddedContext") || obj_bool(pc, "embedded_context");
        }
    }

    let mut auth_methods = Vec::new();
    if let Some(arr) = result.get("authMethods").and_then(Value::as_array) {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let auth_type = obj_str(obj, "type");
            if !auth_type.is_empty() && auth_type != "agent" {
                continue;
            }
            let id = obj_str(obj, "id");
            if !id.is_empty() {
                auth_methods.push(id.to_owned());
            }
        }
    }

    InitializeResult {
        protocol_version,
        agent_name,
        agent_version,
        supports_load_session,
        supports_image,
        supports_embedded_context,
        auth_methods,
    }
}

pub fn parse_config_options_array(arr: &[Value]) -> Vec<ConfigOption> {
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let opt_type = obj_str(obj, "type");
        if !opt_type.is_empty() && opt_type != "select" {
            continue;
        }
        let id = obj_str(obj, "id");
        if id.is_empty() {
            continue;
        }
        let name = obj_str(obj, "name");
        let category = obj_str(obj, "category").to_owned();
        let current_value = obj_str(obj, "currentValue").to_owned();
        let mut choices = Vec::new();
        if let Some(opt_arr) = obj.get("options").and_then(Value::as_array) {
            for entry in opt_arr {
                let Some(eo) = entry.as_object() else {
                    continue;
                };
                let val = obj_str(eo, "value");
                if !val.is_empty() {
                    let choice_name = obj_str(eo, "name");
                    choices.push(ConfigChoice {
                        value: val.to_owned(),
                        name: if choice_name.is_empty() {
                            val.to_owned()
                        } else {
                            choice_name.to_owned()
                        },
                        description: obj_str(eo, "description").to_owned(),
                    });
                } else if let Some(group_arr) = eo.get("options").and_then(Value::as_array) {
                    for g_entry in group_arr {
                        let Some(go) = g_entry.as_object() else {
                            continue;
                        };
                        let gval = obj_str(go, "value");
                        if !gval.is_empty() {
                            let gname = obj_str(go, "name");
                            choices.push(ConfigChoice {
                                value: gval.to_owned(),
                                name: if gname.is_empty() {
                                    gval.to_owned()
                                } else {
                                    gname.to_owned()
                                },
                                description: obj_str(go, "description").to_owned(),
                            });
                        }
                    }
                }
            }
        }
        out.push(ConfigOption {
            id: id.to_owned(),
            name: if name.is_empty() {
                id.to_owned()
            } else {
                name.to_owned()
            },
            category,
            current_value,
            options: choices,
            synthesized: false,
        });
    }
    out
}

pub fn parse_session_new_result(result: &Value) -> NewSessionResult {
    let remote_session_id = result
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    let mut config_options = match result.get("configOptions").and_then(Value::as_array) {
        Some(arr) => parse_config_options_array(arr),
        None => Vec::new(),
    };

    let mut current_mode = String::new();
    if let Some(modes) = result.get("modes").and_then(Value::as_object) {
        current_mode = obj_str(modes, "currentModeId").to_owned();
        let has_mode_opt = config_options
            .iter()
            .any(|o| o.category == "mode" || o.id == "mode");
        if !has_mode_opt
            && let Some(available) = modes.get("availableModes").and_then(Value::as_array)
        {
            let mut choices = Vec::new();
            for m in available {
                let Some(mo) = m.as_object() else {
                    continue;
                };
                let mid = obj_str(mo, "id");
                if !mid.is_empty() {
                    let mn = obj_str(mo, "name");
                    choices.push(ConfigChoice {
                        value: mid.to_owned(),
                        name: if mn.is_empty() {
                            mid.to_owned()
                        } else {
                            mn.to_owned()
                        },
                        description: obj_str(mo, "description").to_owned(),
                    });
                }
            }
            if !choices.is_empty() {
                config_options.push(ConfigOption {
                    id: "mode".to_owned(),
                    name: "Mode".to_owned(),
                    category: "mode".to_owned(),
                    current_value: current_mode.clone(),
                    options: choices,
                    synthesized: true,
                });
            }
        }
    }

    if let Some(models) = result.get("models").and_then(Value::as_object) {
        let has_model_opt = config_options
            .iter()
            .any(|o| o.category == "model" || o.id == "model");
        if !has_model_opt {
            let cur_model = obj_str(models, "currentModelId").to_owned();
            if let Some(available) = models.get("availableModels").and_then(Value::as_array) {
                let mut choices = Vec::new();
                for m in available {
                    let Some(mo) = m.as_object() else {
                        continue;
                    };
                    let mid = obj_str(mo, "modelId");
                    if !mid.is_empty() {
                        let mn = obj_str(mo, "name");
                        choices.push(ConfigChoice {
                            value: mid.to_owned(),
                            name: if mn.is_empty() {
                                mid.to_owned()
                            } else {
                                mn.to_owned()
                            },
                            description: String::new(),
                        });
                    }
                }
                if !choices.is_empty() {
                    config_options.push(ConfigOption {
                        id: "model".to_owned(),
                        name: "Model".to_owned(),
                        category: "model".to_owned(),
                        current_value: cur_model,
                        options: choices,
                        synthesized: true,
                    });
                }
            }
        }
    }

    NewSessionResult {
        remote_session_id,
        config_options,
        current_mode,
    }
}

pub fn parse_inbound_line(line: &str) -> InboundMessage {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return InboundMessage::Ignored;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return InboundMessage::Ignored;
    };
    let Some(obj) = val.as_object() else {
        return InboundMessage::Ignored;
    };
    if let Some(ver) = obj.get("jsonrpc")
        && ver.as_str() != Some("2.0")
    {
        return InboundMessage::Ignored;
    }

    let method_val = obj.get("method");
    let id_opt = parse_rpc_id(&val);

    if method_val.is_none() {
        let Some(id) = id_opt else {
            return InboundMessage::Ignored;
        };
        if let Some(err_obj) = obj.get("error").and_then(Value::as_object) {
            let code = err_obj
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(ERR_INTERNAL_ERROR);
            let message = obj_str(err_obj, "message").to_owned();
            let data = err_obj.get("data").cloned();
            return InboundMessage::ResponseErr {
                id,
                code,
                message,
                data,
            };
        }
        if let Some(result) = obj.get("result") {
            return InboundMessage::ResponseOk {
                id,
                result: result.clone(),
            };
        }
        return InboundMessage::Ignored;
    }

    let method = match method_val.and_then(Value::as_str) {
        Some(m) => m,
        None => {
            if let Some(id) = id_opt {
                return InboundMessage::InvalidParams {
                    id,
                    message: "Invalid method type".to_owned(),
                };
            }
            return InboundMessage::Ignored;
        }
    };

    let params_obj = obj.get("params").and_then(Value::as_object);

    if method == "session/update" {
        let Some(params) = params_obj else {
            return InboundMessage::Ignored;
        };
        let remote_session_id = obj_str(params, "sessionId").to_owned();
        if let Some(upd_obj) = params.get("update").and_then(Value::as_object) {
            return InboundMessage::SessionUpdate {
                remote_session_id,
                update: parse_session_update_obj(upd_obj),
            };
        }
        return InboundMessage::Ignored;
    }

    let Some(rpc_id) = id_opt else {
        return InboundMessage::Ignored;
    };

    match method {
        "session/request_permission" => parse_permission_request(rpc_id, params_obj),
        "fs/read_text_file" => parse_fs_read_request(rpc_id, params_obj),
        "fs/write_text_file" => parse_fs_write_request(rpc_id, params_obj),
        "terminal/create" => parse_terminal_create_request(rpc_id, params_obj),
        "terminal/output" => parse_terminal_id_request(rpc_id, params_obj, |id, session_id, terminal_id| {
            InboundMessage::TerminalOutput {
                id,
                session_id,
                terminal_id,
            }
        }),
        "terminal/wait_for_exit" => {
            parse_terminal_id_request(rpc_id, params_obj, |id, session_id, terminal_id| {
                InboundMessage::TerminalWaitForExit {
                    id,
                    session_id,
                    terminal_id,
                }
            })
        }
        "terminal/kill" => parse_terminal_id_request(rpc_id, params_obj, |id, session_id, terminal_id| {
            InboundMessage::TerminalKill {
                id,
                session_id,
                terminal_id,
            }
        }),
        "terminal/release" => {
            parse_terminal_id_request(rpc_id, params_obj, |id, session_id, terminal_id| {
                InboundMessage::TerminalRelease {
                    id,
                    session_id,
                    terminal_id,
                }
            })
        }
        _ => InboundMessage::UnsupportedRequest {
            id: rpc_id,
            method: method.to_owned(),
        },
    }
}

pub fn format_init_summary(command: &str, res: &InitializeResult, elapsed_ms: u64) -> String {
    let label = if !res.agent_name.is_empty() {
        if !res.agent_version.is_empty() {
            format!("{} {}", res.agent_name, res.agent_version)
        } else {
            res.agent_name.clone()
        }
    } else {
        command.to_owned()
    };
    let mut out = format!("OK · {label} · ACP v{}", res.protocol_version);
    if res.supports_load_session {
        out.push_str(" · sessions");
    }
    if res.supports_embedded_context {
        out.push_str(" · context");
    }
    if elapsed_ms > 0 {
        out.push_str(&format!(" ({elapsed_ms} ms)"));
    }
    out
}

pub fn slice_text_lines(text: &str, line: Option<u64>, limit: Option<u64>) -> String {
    if limit == Some(0) {
        return String::new();
    }
    if line.is_none() && limit.is_none() {
        return text.to_owned();
    }
    let start_line = line.map(|l| l.saturating_sub(1)).unwrap_or(0);
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut cur_line: u64 = 0;
    let mut start_byte = if start_line == 0 { 0 } else { n };
    let mut end_byte = n;
    let mut found_start = start_line == 0;

    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            cur_line += 1;
            if !found_start && cur_line == start_line {
                start_byte = i + 1;
                found_start = true;
            } else if found_start
                && let Some(lim) = limit
                && cur_line - start_line >= lim
            {
                end_byte = i + 1;
                break;
            }
        }
    }

    if !found_start || start_byte >= end_byte {
        return String::new();
    }
    text[start_byte..end_byte].to_owned()
}

pub fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/') || Path::new(path).is_absolute()
}

fn obj_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    obj.get(key).and_then(Value::as_str).unwrap_or("")
}

fn obj_bool(obj: &serde_json::Map<String, Value>, key: &str) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn req_str_nonempty(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<String, String> {
    match obj.get(key).and_then(Value::as_str) {
        Some(s) if !s.is_empty() => Ok(s.to_owned()),
        Some(_) => Err(format!("Missing or empty required field: {key}")),
        None => Err(format!("Missing or invalid required string field: {key}")),
    }
}

fn req_str_any(obj: &serde_json::Map<String, Value>, key: &str) -> Result<String, String> {
    match obj.get(key).and_then(Value::as_str) {
        Some(s) => Ok(s.to_owned()),
        None => Err(format!("Missing or invalid required string field: {key}")),
    }
}

fn opt_u64_strict(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    min_val: u64,
) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if n >= min_val => Ok(Some(n)),
            Some(_) => Err(format!("Invalid {key}: must be >= {min_val}")),
            None => Err(format!("Invalid {key}: expected integer or null")),
        },
    }
}

fn extract_content_block_text(block: &serde_json::Map<String, Value>) -> String {
    let ty = obj_str(block, "type");
    if ty == "text" || ty.is_empty() {
        return obj_str(block, "text").to_owned();
    }
    if ty == "resource"
        && let Some(res) = block.get("resource").and_then(Value::as_object)
    {
        let t = obj_str(res, "text");
        if !t.is_empty() {
            return t.to_owned();
        }
        return obj_str(res, "uri").to_owned();
    }
    if ty == "resource_link" {
        let title = obj_str(block, "title");
        if !title.is_empty() {
            return title.to_owned();
        }
        let name = obj_str(block, "name");
        if !name.is_empty() {
            return name.to_owned();
        }
        return obj_str(block, "uri").to_owned();
    }
    obj_str(block, "text").to_owned()
}

fn extract_chunk_text(upd: &serde_json::Map<String, Value>) -> String {
    if let Some(content) = upd.get("content").and_then(Value::as_object) {
        let t = extract_content_block_text(content);
        if !t.is_empty() {
            return t;
        }
    }
    obj_str(upd, "text").to_owned()
}

fn parse_tool_call_update(upd: &serde_json::Map<String, Value>) -> ToolCallUpdate {
    let tool_call_id = obj_str(upd, "toolCallId").to_owned();
    let title = upd.get("title").and_then(Value::as_str).map(str::to_owned);
    let kind = upd
        .get("kind")
        .and_then(Value::as_str)
        .map(ToolKind::from_wire);
    let status = upd
        .get("status")
        .and_then(Value::as_str)
        .map(ToolCallStatus::from_wire);

    let mut has_content = false;
    let mut content_text = String::new();
    let mut diffs = Vec::new();
    let mut terminal_id = None;
    if let Some(arr) = upd.get("content").and_then(Value::as_array) {
        has_content = true;
        for item in arr {
            let Some(io) = item.as_object() else {
                continue;
            };
            let ty = obj_str(io, "type");
            if ty == "diff" {
                let old_text = io.get("oldText").and_then(Value::as_str).map(str::to_owned);
                diffs.push(ToolDiff {
                    path: obj_str(io, "path").to_owned(),
                    old_text,
                    new_text: obj_str(io, "newText").to_owned(),
                });
            } else if ty == "terminal" {
                let tid = obj_str(io, "terminalId");
                if !tid.is_empty() {
                    terminal_id = Some(tid.to_owned());
                }
            } else if ty == "content" {
                if let Some(inner) = io.get("content").and_then(Value::as_object) {
                    let txt = extract_content_block_text(inner);
                    if !txt.is_empty() {
                        if !content_text.is_empty() {
                            content_text.push('\n');
                        }
                        content_text.push_str(&txt);
                    }
                }
            } else {
                let txt = obj_str(io, "text");
                if !txt.is_empty() {
                    if !content_text.is_empty() {
                        content_text.push('\n');
                    }
                    content_text.push_str(txt);
                }
            }
        }
    }

    let mut has_locations = false;
    let mut locations = Vec::new();
    if let Some(loc_arr) = upd.get("locations").and_then(Value::as_array) {
        has_locations = true;
        for loc in loc_arr {
            let Some(lo) = loc.as_object() else {
                continue;
            };
            let p = obj_str(lo, "path");
            if !p.is_empty() {
                locations.push(ToolCallLocation {
                    path: p.to_owned(),
                    line: lo.get("line").and_then(Value::as_u64),
                });
            }
        }
    }

    let raw_input = value_to_compact_string(upd.get("rawInput"));
    let raw_output = value_to_compact_string(upd.get("rawOutput"));

    ToolCallUpdate {
        tool_call_id,
        title,
        kind,
        status,
        has_content,
        content_text,
        diffs,
        terminal_id,
        has_locations,
        locations,
        raw_input,
        raw_output,
    }
}

fn value_to_compact_string(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn parse_session_update_obj(upd: &serde_json::Map<String, Value>) -> SessionUpdate {
    let kind = obj_str(upd, "sessionUpdate");
    match kind {
        "agent_message_chunk" => SessionUpdate::AgentMessageChunk {
            text: extract_chunk_text(upd),
        },
        "agent_thought_chunk" => SessionUpdate::AgentThoughtChunk {
            text: extract_chunk_text(upd),
        },
        "user_message_chunk" => SessionUpdate::UserMessageChunk {
            text: extract_chunk_text(upd),
        },
        "tool_call" => SessionUpdate::ToolCall(parse_tool_call_update(upd)),
        "tool_call_update" => SessionUpdate::ToolCallUpdate(parse_tool_call_update(upd)),
        "plan" => {
            let mut entries = Vec::new();
            if let Some(arr) = upd.get("entries").and_then(Value::as_array) {
                for entry in arr {
                    let Some(eo) = entry.as_object() else {
                        continue;
                    };
                    let content = obj_str(eo, "content");
                    if !content.is_empty() {
                        let prio = obj_str(eo, "priority");
                        entries.push(PlanEntry {
                            content: content.to_owned(),
                            priority: if prio.is_empty() {
                                "medium".to_owned()
                            } else {
                                prio.to_owned()
                            },
                            status: PlanStatus::from_wire(obj_str(eo, "status")),
                        });
                    }
                }
            }
            SessionUpdate::Plan { entries }
        }
        "available_commands_update" => {
            let mut commands = Vec::new();
            if let Some(arr) = upd.get("availableCommands").and_then(Value::as_array) {
                for item in arr {
                    let Some(co) = item.as_object() else {
                        continue;
                    };
                    let name = obj_str(co, "name");
                    if !name.is_empty() {
                        let input_hint = co
                            .get("input")
                            .and_then(Value::as_object)
                            .map(|inp| obj_str(inp, "hint").to_owned())
                            .unwrap_or_default();
                        commands.push(SlashCommand {
                            name: name.to_owned(),
                            description: obj_str(co, "description").to_owned(),
                            input_hint,
                        });
                    }
                }
            }
            SessionUpdate::AvailableCommands { commands }
        }
        "config_option_update" => {
            let options = upd
                .get("configOptions")
                .and_then(Value::as_array)
                .map(|arr| parse_config_options_array(arr))
                .unwrap_or_default();
            SessionUpdate::ConfigOptions { options }
        }
        "current_mode_update" => SessionUpdate::CurrentMode {
            mode_id: obj_str(upd, "currentModeId").to_owned(),
        },
        "current_model_update" => {
            let mid = obj_str(upd, "currentModelId");
            let eff = if !mid.is_empty() {
                mid
            } else {
                obj_str(upd, "modelId")
            };
            SessionUpdate::CurrentModel {
                model_id: eff.to_owned(),
            }
        }
        "session_info_update" => {
            let has_title = upd.contains_key("title");
            let title = upd.get("title").and_then(Value::as_str).map(str::to_owned);
            let has_updated_at = upd.contains_key("updatedAt");
            let updated_at = upd
                .get("updatedAt")
                .and_then(Value::as_str)
                .map(str::to_owned);
            SessionUpdate::SessionInfo {
                title,
                has_title,
                updated_at,
                has_updated_at,
            }
        }
        "usage_update" => {
            let used = upd.get("used").and_then(Value::as_u64).unwrap_or(0);
            let size = upd.get("size").and_then(Value::as_u64).unwrap_or(0);
            let (cost_amount, cost_currency) = match upd.get("cost").and_then(Value::as_object) {
                Some(cost) => {
                    let amt = cost.get("amount").map(Value::to_string);
                    let cur = cost
                        .get("currency")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    (amt, cur)
                }
                None => (None, None),
            };
            SessionUpdate::Usage(UsageInfo {
                used,
                size,
                cost_amount,
                cost_currency,
            })
        }
        _ => SessionUpdate::Unknown {
            kind: kind.to_owned(),
        },
    }
}

fn parse_permission_request(
    rpc_id: RequestId,
    params_obj: Option<&serde_json::Map<String, Value>>,
) -> InboundMessage {
    let Some(params) = params_obj else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "params must be an object".to_owned(),
        };
    };
    let session_id = match req_str_nonempty(params, "sessionId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let Some(tc) = params.get("toolCall").and_then(Value::as_object) else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "Missing or invalid toolCall object".to_owned(),
        };
    };
    let tool_call_id = match req_str_nonempty(tc, "toolCallId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let Some(opt_arr) = params.get("options").and_then(Value::as_array) else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "Missing or invalid options array".to_owned(),
        };
    };

    let title_raw = obj_str(tc, "title");
    let title = if title_raw.is_empty() {
        "Permission requested".to_owned()
    } else {
        title_raw.to_owned()
    };
    let kind_raw = obj_str(tc, "kind");
    let kind = if kind_raw.is_empty() {
        ToolKind::Other
    } else {
        ToolKind::from_wire(kind_raw)
    };

    let mut detail = String::new();
    if let Some(ri) = tc.get("rawInput").and_then(Value::as_object) {
        let cmd = obj_str(ri, "command");
        let p = obj_str(ri, "path");
        if !cmd.is_empty() {
            detail = cmd.to_owned();
        } else if !p.is_empty() {
            detail = p.to_owned();
        } else {
            detail = Value::Object(ri.clone()).to_string();
        }
    } else if let Some(locs) = tc.get("locations").and_then(Value::as_array)
        && let Some(first) = locs.first().and_then(Value::as_object)
    {
        detail = obj_str(first, "path").to_owned();
    }

    let mut options = Vec::with_capacity(opt_arr.len());
    for entry in opt_arr {
        let Some(o) = entry.as_object() else {
            return InboundMessage::InvalidParams {
                id: rpc_id,
                message: "Invalid permission option entry".to_owned(),
            };
        };
        let option_id = match req_str_nonempty(o, "optionId") {
            Ok(s) => s,
            Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
        };
        let name = match req_str_nonempty(o, "name") {
            Ok(s) => s,
            Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
        };
        let okind = match req_str_nonempty(o, "kind") {
            Ok(s) => s,
            Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
        };
        options.push(PermissionOption {
            option_id,
            name,
            kind: okind,
        });
    }

    InboundMessage::RequestPermission(PermissionRequest {
        rpc_id,
        session_id,
        tool_call_id,
        title,
        kind,
        detail,
        options,
    })
}

fn parse_fs_read_request(
    rpc_id: RequestId,
    params_obj: Option<&serde_json::Map<String, Value>>,
) -> InboundMessage {
    let Some(params) = params_obj else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "params must be an object".to_owned(),
        };
    };
    let session_id = match req_str_nonempty(params, "sessionId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let path = match req_str_nonempty(params, "path") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    if !is_absolute_path(&path) {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "path must be an absolute path".to_owned(),
        };
    }
    let line = match opt_u64_strict(params, "line", 1) {
        Ok(v) => v,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let limit = match opt_u64_strict(params, "limit", 0) {
        Ok(v) => v,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    InboundMessage::FsReadTextFile {
        id: rpc_id,
        session_id,
        path,
        line,
        limit,
    }
}

fn parse_fs_write_request(
    rpc_id: RequestId,
    params_obj: Option<&serde_json::Map<String, Value>>,
) -> InboundMessage {
    let Some(params) = params_obj else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "params must be an object".to_owned(),
        };
    };
    let session_id = match req_str_nonempty(params, "sessionId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let path = match req_str_nonempty(params, "path") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    if !is_absolute_path(&path) {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "path must be an absolute path".to_owned(),
        };
    }
    let content = match req_str_any(params, "content") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    InboundMessage::FsWriteTextFile {
        id: rpc_id,
        session_id,
        path,
        content,
    }
}

fn parse_terminal_create_request(
    rpc_id: RequestId,
    params_obj: Option<&serde_json::Map<String, Value>>,
) -> InboundMessage {
    let Some(params) = params_obj else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "params must be an object".to_owned(),
        };
    };
    let session_id = match req_str_nonempty(params, "sessionId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let command = match req_str_nonempty(params, "command") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };

    let mut args = Vec::new();
    if let Some(raw_args) = params.get("args")
        && !raw_args.is_null()
    {
        let Some(arr) = raw_args.as_array() else {
            return InboundMessage::InvalidParams {
                id: rpc_id,
                message: "args must be an array of strings".to_owned(),
            };
        };
        for item in arr {
            let Some(s) = item.as_str() else {
                return InboundMessage::InvalidParams {
                    id: rpc_id,
                    message: "args entries must be strings".to_owned(),
                };
            };
            args.push(s.to_owned());
        }
    }

    let mut cwd = None;
    if let Some(raw_cwd) = params.get("cwd")
        && !raw_cwd.is_null()
    {
        let Some(cs) = raw_cwd.as_str() else {
            return InboundMessage::InvalidParams {
                id: rpc_id,
                message: "cwd must be an absolute path string or null".to_owned(),
            };
        };
        if !is_absolute_path(cs) {
            return InboundMessage::InvalidParams {
                id: rpc_id,
                message: "cwd must be an absolute path".to_owned(),
            };
        }
        cwd = Some(cs.to_owned());
    }

    let mut env = Vec::new();
    if let Some(raw_env) = params.get("env")
        && !raw_env.is_null()
    {
        let Some(arr) = raw_env.as_array() else {
            return InboundMessage::InvalidParams {
                id: rpc_id,
                message: "env must be an array of EnvVariable objects".to_owned(),
            };
        };
        for item in arr {
            let Some(eo) = item.as_object() else {
                return InboundMessage::InvalidParams {
                    id: rpc_id,
                    message: "env entries must be objects".to_owned(),
                };
            };
            let name = match req_str_nonempty(eo, "name") {
                Ok(s) => s,
                Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
            };
            let value = match req_str_any(eo, "value") {
                Ok(s) => s,
                Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
            };
            env.push(EnvVariable { name, value });
        }
    }

    let output_byte_limit = match opt_u64_strict(params, "outputByteLimit", 0) {
        Ok(v) => v,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };

    InboundMessage::TerminalCreate {
        id: rpc_id,
        session_id,
        command,
        args,
        cwd,
        env,
        output_byte_limit,
    }
}

fn parse_terminal_id_request<F>(
    rpc_id: RequestId,
    params_obj: Option<&serde_json::Map<String, Value>>,
    ctor: F,
) -> InboundMessage
where
    F: FnOnce(RequestId, String, String) -> InboundMessage,
{
    let Some(params) = params_obj else {
        return InboundMessage::InvalidParams {
            id: rpc_id,
            message: "params must be an object".to_owned(),
        };
    };
    let session_id = match req_str_nonempty(params, "sessionId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    let terminal_id = match req_str_nonempty(params, "terminalId") {
        Ok(s) => s,
        Err(message) => return InboundMessage::InvalidParams { id: rpc_id, message },
    };
    ctor(rpc_id, session_id, terminal_id)
}
