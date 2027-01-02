pub mod completion;
pub mod config;
pub mod editor;
pub mod ex;
pub mod git;
pub mod picker;
pub mod settings;
pub mod theme;
pub mod tree;
pub mod vim;
pub mod workspace;

use std::path::PathBuf;

pub use rim_text;
use rim_text::{BufferId, Pos};

pub use completion::{
    CMD_COMPLETION_MAX, CmdCompletionItem, CmdCompletionState, cmdline_collect_path_completions,
};
pub use config::{
    AcpAgentConfig, AcpPermissionMode, Config, FONT_SIZE_MAX, FONT_SIZE_MIN, LeaderKey,
    SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN, TAB_WIDTH_MAX, TAB_WIDTH_MIN, acp_agent_command_preview,
    acp_format_args, acp_parse_args, config_path, config_path_with_env, default_acp_agents,
    load_config, load_config_from, parse_config, save_config, save_config_to, serialize_config,
    write_atomic,
};
pub use editor::{Editor, OpenOptions, expand_tilde, format_display_dir, resolve_user_path};
pub use ex::exec_ex_command;
pub use git::{
    CachedHeadBlob, DiffHunk, FileGitStatus, GIT_DIFF_MAX_BYTES, GitCache, GitCounts,
    GitDiffResult, GitMark, GitMetaStamp, GitRefreshState, compute_diff_hunks,
    compute_git_marks_from_blobs, git_worktree_statuses,
};
pub use picker::{
    PICKER_COLLECT_CAP, PICKER_GREP_FILE_MAX_BYTES, PICKER_GREP_PREVIEW_MAX_BYTES,
    PICKER_HEAVY_DIRS, PICKER_MAX_FILES, PICKER_MAX_GREP, PICKER_MAX_VISITED, PickerCollectOpts,
    PickerFile, PickerFilesCache, PickerItem, PickerJobState, PickerKind, PickerState,
    buffer_display_name, picker_collect_files, picker_filter_files, picker_live_grep,
};
pub use settings::{
    AcpConfigRow, AcpEditField, AcpProbeState, ConfigMode, ConfigRow, ConfigTab,
    FONT_PICKER_VISIBLE_ROWS, FontFamilyInfo, FontPickerItem, FontPickerState, SettingsState,
    acp_config_row_step, config_row_step, config_rows_for_theme, step_font_size,
};
pub use theme::{
    APP_DEFAULT_CHROME_FONT, APP_DEFAULT_CODE_FONT, AccentPref, AccentPreset, FontPref, FontTarget,
    Rgba, SMUI_DARK_ACCENTS, SMUI_LIGHT_ACCENTS, SyntaxRole, THEME_COUNT, Theme, ThemeId,
    hex_color_str, theme_active_accent_index, theme_active_accent_label,
};
pub use tree::{
    TREE_MAX_DEPTH, TREE_REVEAL_MAX_DEPTH, TreeClipOp, TreeEntry, TreePromptKind, TreeState,
    fs_is_dir_follow,
};
pub use vim::{handle_key, key_needs_clipboard_read};
pub use workspace::{
    MAX_WATCH_PREFLIGHT_VISITED, MAX_WORKSPACE_WATCH_DIRS, Split, SplitContent, Tab,
    WATCH_EXCLUDED_DIRS, WATCH_PREFLIGHT_MAX_DEPTH, WatchPreflight, compute_tab_titles,
    dir_subtree_within_watch_budget, is_unwatchable_workspace_root,
    is_unwatchable_workspace_root_checked, is_watch_excluded_dir_name, normalize_path,
    normalize_trim_slash, preflight_workspace_watch, tab_is_dirty,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SplitId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VideoId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AcpSessionId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Space,
    Enter,
    Escape,
    Backspace,
    Delete,
    Tab,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub cmd: bool,
}

impl Mods {
    pub const NONE: Self = Self {
        ctrl: false,
        shift: false,
        alt: false,
        cmd: false,
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        shift: false,
        alt: false,
        cmd: false,
    };
    pub const SHIFT: Self = Self {
        ctrl: false,
        shift: true,
        alt: false,
        cmd: false,
    };
    pub const ALT: Self = Self {
        ctrl: false,
        shift: false,
        alt: true,
        cmd: false,
    };
    pub const CMD: Self = Self {
        ctrl: false,
        shift: false,
        alt: false,
        cmd: true,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Normal,
    Insert,
    Visual {
        anchor: Pos,
    },
    VisualLine {
        anchor_line: usize,
    },
    Command,
    Search {
        forward: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    #[default]
    Editor,
    Tree,
    Picker,
    InlinePrompt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Delete,
    Change,
    Yank,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PendingOp {
    #[default]
    None,
    Delete,
    Change,
    Yank,
    TextObj {
        op: OpKind,
        around: bool,
    },
    Register,
    Leader,
    Tab,
    Window,
    Go {
        had_count: bool,
    },
    FindChar {
        forward: bool,
        till: bool,
    },
    ReplaceChar,
    Indent,
    Dedent,
    BracketNext,
    BracketPrev,
    Z,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastFind {
    pub ch: char,
    pub forward: bool,
    pub till: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RegisterKind {
    #[default]
    Charwise,
    Linewise,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastePayload {
    pub text: String,
    pub kind: RegisterKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InlinePromptState {
    pub text: String,
    pub buffer_id: Option<BufferId>,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepeatableEdit {
    DeleteChar { count: usize },
    DeleteCharBefore { count: usize },
    ReplaceChar { ch: char, count: usize },
    JoinLine { count: usize },
    DeleteLines { count: usize },
    DeleteToEol,
    IndentLines { count: usize },
    DedentLines { count: usize },
    Paste { after: bool },
    DeleteMotion { motion: char, count: usize },
    DeleteTextObj { around: bool, obj: char },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorEffect {
    ClipboardWrite(String),
    RequestGitRefresh { force: bool },
    RequestPickerCollect,
    RequestPickerGrep(String),
    RequestAcpProbe { agent_id: String },
    RequestAgentOpen {
        session_id: AcpSessionId,
        attachment: Option<String>,
    },
    RequestAgentNewSession { session_id: AcpSessionId },
    RequestAgentClose { session_id: AcpSessionId },
    RequestInlineAiComplete { buffer_id: BufferId, cursor: Pos },
    RequestInlineAiEdit {
        buffer_id: BufferId,
        start_line: usize,
        end_line: usize,
        prompt: String,
    },
    PauseVideo(VideoId),
    CloseVideo(VideoId),
    WorkspaceRootChanged(PathBuf),
    ConfigSaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg {
    Noop,
    ClickTree { idx: usize },
    ClickPickerItem { idx: usize },
    ClickConfigOpen,
    CloseSettings,
    CloseOverlay,
    ConfigSelect { row: ConfigRow },
    ConfigAdjust { row: ConfigRow, delta: isize },
    ConfigSetTheme { theme: ThemeId },
    ConfigSetAccent { idx: usize },
    ConfigOpenFontPicker { target: FontTarget },
    ConfigResetFont { target: FontTarget },
    ConfigPickFontItem { idx: usize },
    ConfigToggleMonoOnly,
    ConfigCloseSubView,
    ConfigStartLeaderCapture,
    ConfigSetTab { tab: ConfigTab },
    ConfigAcpSelectProfile { idx: usize },
    ConfigAcpAddProfile,
    ConfigAcpRemoveProfile,
    ConfigAcpSelectRow { row: AcpConfigRow },
    ConfigAcpStartEdit { field: AcpEditField },
    ConfigAcpToggleDefault,
    ConfigAcpCycleInline { delta: isize },
    ConfigAcpSetPermission { mode: AcpPermissionMode },
    ConfigAcpTestConnection,
    AgentToggle,
    AgentNewSession { session_id: AcpSessionId },
    AgentClose { session_id: AcpSessionId },
    ToggleSidebar,
    TreeGoUp,
    ClickCmdComp { idx: usize },
}
