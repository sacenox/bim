pub mod client;
pub mod protocol;
pub mod session;
pub mod terminal;

pub use client::{
    AcpFsHost, DiskFsHost, FsHostError, FsWriteOutcome, ProbeError, ProbeResult, SessionConfig,
    SessionHandle, WorkerCommand, WorkerEvent, canonicalize_cwd, probe_agent, spawn_session,
    write_text_file_atomic,
};
pub use protocol::{
    CLIENT_NAME, CLIENT_VERSION, ConfigChoice, ConfigOption, ContentBlock, ERR_AUTH_REQUIRED,
    ERR_INTERNAL_ERROR, ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_REQUEST_CANCELLED,
    ERR_RESOURCE_NOT_FOUND, EmbeddedResource, EnvVariable, InboundMessage, InitializeResult,
    NewSessionResult, PROTOCOL_VERSION, PermissionMode, PermissionOption, PermissionRequest,
    PlanEntry, PlanStatus, RequestId, SessionId, SessionUpdate, SlashCommand, StopReason,
    TerminalExitStatus, ToolCallLocation, ToolCallStatus, ToolCallUpdate, ToolDiff, ToolKind,
    UsageInfo,
};
pub use session::{
    AcpSessionState, EditedFileEntry, SessionStatus, StreamItem, format_elapsed, humanize_count,
    merge_config_options,
};
pub use terminal::{
    DEFAULT_OUTPUT_BYTE_LIMIT, TerminalError, TerminalManager, TerminalOutput, TerminalOutputChunk,
    TerminalSpawnSpec, WaitHandle, append_ring_output, normalize_signal_name, signal_name,
    tail_lines,
};
