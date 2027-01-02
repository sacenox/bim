use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rim_text::{
    Buffer, BufferId, DiskSyncOutcome, FileType, OpenMode, Pos, ReloadOutcome, ScrollAnchor,
    WrapOptions, clamp_scroll_anchor, ensure_cursor_scroll_anchor, is_image_path, is_video_file,
    pos_vcol_in_buffer, reload_buffer_from_disk, sync_buffer_from_disk,
};

use crate::completion::CmdCompletionState;
use crate::config::{Config, LeaderKey, save_config, save_config_to};
use crate::git::{GitCache, GitDiffResult, GitRefreshState};
use crate::picker::{
    PickerCollectOpts, PickerFilesCache, PickerKind, PickerState, picker_collect_files,
    picker_live_grep,
};
use crate::settings::{AcpProbeState, ConfigMode, ConfigRow, ConfigTab, SettingsState, step_font_size};
use crate::theme::{AccentPref, FontPref, FontTarget, Theme, ThemeId};
use crate::tree::{TreeState, fs_is_dir_follow};
use crate::workspace::{
    Split, SplitContent, Tab, compute_tab_titles, is_unwatchable_workspace_root_checked,
    normalize_path, tab_is_dirty,
};
use crate::{
    AcpSessionId, EditorEffect, Focus, InlinePromptState, LastFind, Mode, Msg, PastePayload,
    PendingOp, RegisterKind, RepeatableEdit, SplitId, TabId, VideoId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OpenOptions {
    pub reveal_in_tree: bool,
    pub focus_editor: bool,
}

pub fn expand_tilde_with_home(raw: &str, home: Option<&Path>) -> String {
    if raw == "~" {
        if let Some(h) = home
            && !h.as_os_str().is_empty()
        {
            return h.to_string_lossy().into_owned();
        }
        return raw.to_owned();
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(h) = home
        && !h.as_os_str().is_empty()
    {
        let tail = rest.trim_start_matches('/');
        if tail.is_empty() {
            return h.to_string_lossy().into_owned();
        }
        return h.join(tail).to_string_lossy().into_owned();
    }
    raw.to_owned()
}

pub fn expand_tilde(raw: &str) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    expand_tilde_with_home(raw, home.as_deref())
}

pub fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        normalize_path(p)
    } else {
        normalize_path(&cwd.join(p))
    }
}

pub fn resolve_user_path_with_home(cwd: &Path, raw: &str, home: Option<&Path>) -> PathBuf {
    let expanded = expand_tilde_with_home(raw, home);
    resolve_path(cwd, &expanded)
}

pub fn resolve_user_path(cwd: &Path, raw: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_user_path_with_home(cwd, raw, home.as_deref())
}

pub fn format_display_dir_with_home(path: &Path, home: Option<&Path>) -> String {
    let norm = normalize_path(path);
    let norm_str = norm.to_string_lossy();
    if let Some(h) = home {
        let norm_h = normalize_path(h);
        let h_str = norm_h.to_string_lossy();
        if !h_str.is_empty() && h_str != "/" {
            if norm_str == h_str {
                return "~".to_owned();
            }
            if let Some(rest) = norm_str.strip_prefix(h_str.as_ref())
                && rest.starts_with('/')
            {
                return format!("~{rest}");
            }
        }
    }
    norm_str.into_owned()
}

pub fn format_display_dir(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    format_display_dir_with_home(path, home.as_deref())
}

fn validate_existing_dir(resolved: &Path, display_raw: &str) -> Result<PathBuf, String> {
    let meta = fs::metadata(resolved).map_err(|err| match err.kind() {
        ErrorKind::PermissionDenied => format!("Permission denied: {display_raw}"),
        ErrorKind::NotADirectory => format!("Not a directory: {display_raw}"),
        _ => format!("Directory not found: {display_raw}"),
    })?;
    if !meta.is_dir() {
        return Err(format!("Not a directory: {display_raw}"));
    }
    if let Err(perr) = fs::metadata(resolved.join("."))
        && perr.kind() == ErrorKind::PermissionDenied
    {
        return Err(format!("Permission denied: {display_raw}"));
    }
    let canon = fs::canonicalize(resolved).unwrap_or_else(|_| resolved.to_path_buf());
    Ok(normalize_path(&canon))
}

fn resolve_cd_target(
    base_cwd: &Path,
    prev_opt: Option<&Path>,
    raw_arg: &str,
    no_prev_msg: &str,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    let trimmed = raw_arg.trim();
    if trimmed.is_empty() {
        let Some(h) = home.filter(|p| !p.as_os_str().is_empty()) else {
            return Err("HOME is not set".to_owned());
        };
        return validate_existing_dir(&normalize_path(h), "~");
    }
    if trimmed == "-" {
        let Some(prev) = prev_opt else {
            return Err(no_prev_msg.to_owned());
        };
        return validate_existing_dir(prev, "-");
    }
    let resolved = resolve_user_path_with_home(base_cwd, trimmed, home);
    validate_existing_dir(&resolved, trimmed)
}

pub struct Editor {
    pub config: Config,
    pub theme: Theme,
    pub cwd: PathBuf,
    pub base_cwd: PathBuf,
    pub prev_cwd: Option<PathBuf>,
    pub buffers: Vec<Buffer>,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub mode: Mode,
    pub focus: Focus,
    pub pending: PendingOp,
    pub count_buf: usize,
    pub visual_return_insert: bool,
    pub last_find: Option<LastFind>,
    pub last_edit: Option<RepeatableEdit>,
    pub cmdline: String,
    pub cmd_comp: CmdCompletionState,
    pub search_query: String,
    pub search_forward: bool,
    pub search_highlight: bool,
    pub yank_text: String,
    pub yank_kind: RegisterKind,
    pub clipboard_text: Option<String>,
    pub status_msg: String,
    pub status_is_error: bool,
    pub should_quit: bool,
    pub fonts_dirty: bool,
    pub tree: TreeState,
    pub picker: PickerState,
    pub picker_cancel_gen: Arc<AtomicU64>,
    pub settings: SettingsState,
    pub git_cache: GitCache,
    pub git_branch: Option<String>,
    pub git_refresh: GitRefreshState,
    pub buffer_git_diffs: HashMap<BufferId, GitDiffResult>,
    pub agent_labels: HashMap<AcpSessionId, String>,
    pub agent_composer_focused: bool,
    pub agent_composer_text: String,
    pub inline_prompt: InlinePromptState,
    pub watcher_disabled: bool,
    pub effects: Vec<EditorEffect>,
    pub home_override: Option<PathBuf>,
    pub config_path_override: Option<PathBuf>,
    pub persist_config_enabled: bool,
    next_buffer_id: u64,
    next_split_id: u64,
    next_tab_id: u64,
    next_video_id: u64,
    next_agent_id: u64,
}

impl Editor {
    pub fn new(cwd: impl Into<PathBuf>, config: Config) -> Self {
        let cwd_norm = normalize_path(&cwd.into());
        let theme = Theme::for_config(config.theme, &config.accent);
        let respect = config.respect_gitignore;
        let first_buf = Buffer::empty(BufferId(1));
        let first_split = Split::new(
            SplitId(1),
            SplitContent::Text {
                buffer_id: BufferId(1),
            },
            1.0,
        );
        let first_tab = Tab::new(TabId(1), vec![first_split], None);
        Self {
            config,
            theme,
            cwd: cwd_norm.clone(),
            base_cwd: cwd_norm.clone(),
            prev_cwd: None,
            buffers: vec![first_buf],
            tabs: vec![first_tab],
            active_tab: 0,
            mode: Mode::Normal,
            focus: Focus::Editor,
            pending: PendingOp::None,
            count_buf: 0,
            visual_return_insert: false,
            last_find: None,
            last_edit: None,
            cmdline: String::new(),
            cmd_comp: CmdCompletionState::default(),
            search_query: String::new(),
            search_forward: true,
            search_highlight: false,
            yank_text: String::new(),
            yank_kind: RegisterKind::Charwise,
            clipboard_text: None,
            status_msg: String::new(),
            status_is_error: false,
            should_quit: false,
            fonts_dirty: false,
            tree: TreeState::new(cwd_norm, respect),
            picker: PickerState::new(),
            picker_cancel_gen: Arc::new(AtomicU64::new(0)),
            settings: SettingsState::new(),
            git_cache: GitCache::new(),
            git_branch: None,
            git_refresh: GitRefreshState::Dirty,
            buffer_git_diffs: HashMap::new(),
            agent_labels: HashMap::new(),
            agent_composer_focused: false,
            agent_composer_text: String::new(),
            inline_prompt: InlinePromptState::default(),
            watcher_disabled: false,
            effects: Vec::new(),
            home_override: None,
            config_path_override: None,
            persist_config_enabled: false,
            next_buffer_id: 2,
            next_split_id: 2,
            next_tab_id: 2,
            next_video_id: 1,
            next_agent_id: 1,
        }
    }

    pub fn home_dir(&self) -> Option<PathBuf> {
        if let Some(h) = &self.home_override {
            return Some(h.clone());
        }
        std::env::var_os("HOME").map(PathBuf::from)
    }

    pub fn take_effects(&mut self) -> Vec<EditorEffect> {
        std::mem::take(&mut self.effects)
    }

    fn alloc_buffer_id(&mut self) -> BufferId {
        let id = BufferId(self.next_buffer_id);
        self.next_buffer_id += 1;
        id
    }

    fn alloc_split_id(&mut self) -> SplitId {
        let id = SplitId(self.next_split_id);
        self.next_split_id += 1;
        id
    }

    fn alloc_tab_id(&mut self) -> TabId {
        let id = TabId(self.next_tab_id);
        self.next_tab_id += 1;
        id
    }

    fn alloc_video_id(&mut self) -> VideoId {
        let id = VideoId(self.next_video_id);
        self.next_video_id += 1;
        id
    }

    fn alloc_agent_id(&mut self) -> AcpSessionId {
        let id = AcpSessionId(self.next_agent_id);
        self.next_agent_id += 1;
        id
    }

    pub fn splits(&self) -> &[Split] {
        self.tabs
            .get(self.active_tab)
            .map_or(&[], |t| t.splits.as_slice())
    }

    pub fn splits_mut(&mut self) -> &mut Vec<Split> {
        &mut self.tabs[self.active_tab].splits
    }

    pub fn active_split_idx(&self) -> usize {
        self.tabs.get(self.active_tab).map_or(0, |t| t.active_split)
    }

    pub fn set_active_split_idx(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab)
            && !tab.splits.is_empty()
        {
            tab.active_split = idx.min(tab.splits.len() - 1);
        }
    }

    pub fn active_split(&self) -> Option<&Split> {
        self.tabs
            .get(self.active_tab)
            .and_then(Tab::active_split_ref)
    }

    pub fn active_split_mut(&mut self) -> Option<&mut Split> {
        self.tabs
            .get_mut(self.active_tab)
            .and_then(Tab::active_split_mut)
    }

    pub fn active_cwd(&self) -> PathBuf {
        if let Some(sp) = self.active_split()
            && let Some(local) = &sp.local_cwd
        {
            return local.clone();
        }
        self.cwd.clone()
    }

    pub fn tab_effective_cwd(&self, tab_idx: usize) -> PathBuf {
        if let Some(tab) = self.tabs.get(tab_idx)
            && let Some(dir) = &tab.cwd
        {
            return dir.clone();
        }
        self.base_cwd.clone()
    }

    pub fn mode_label(&self) -> &'static str {
        match self.focus {
            Focus::InlinePrompt => return "INLINE",
            Focus::Picker => return "PICKER",
            Focus::Tree => return "TREE",
            Focus::Editor => {}
        }
        if let Some(sp) = self.active_split() {
            match sp.content {
                SplitContent::Settings => return "SETTINGS",
                SplitContent::Agent { .. } => {
                    return if self.agent_composer_focused {
                        "AGENT · INPUT"
                    } else {
                        "AGENT"
                    };
                }
                SplitContent::MarkdownPreview { .. } => return "PREVIEW",
                SplitContent::Video { .. } => return "VIDEO",
                SplitContent::Image { .. } => return "IMAGE",
                SplitContent::Text { .. } => {}
            }
        }
        match self.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Visual { .. } => "VISUAL",
            Mode::VisualLine { .. } => "V-LINE",
            Mode::Command => "COMMAND",
            Mode::Search { .. } => "SEARCH",
        }
    }

    pub fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_msg = msg.into();
        self.status_is_error = is_error;
    }

    pub fn set_yank(&mut self, text: impl Into<String>, kind: RegisterKind) {
        let s = text.into();
        self.yank_text = s.clone();
        self.yank_kind = kind;
        self.clipboard_text = Some(s.clone());
        self.effects.push(EditorEffect::ClipboardWrite(s));
    }

    pub fn paste_payload(&self, force_charwise: bool) -> Option<PastePayload> {
        let raw = self
            .clipboard_text
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| (!self.yank_text.is_empty()).then_some(self.yank_text.as_str()))?;
        let kind = if !force_charwise
            && self.yank_kind == RegisterKind::Linewise
            && raw == self.yank_text
        {
            RegisterKind::Linewise
        } else {
            RegisterKind::Charwise
        };
        Some(PastePayload {
            text: raw.to_owned(),
            kind,
        })
    }

    pub fn find_buffer_idx(&self, id: BufferId) -> Option<usize> {
        self.buffers.iter().position(|b| b.id == id)
    }

    pub fn active_buffer_idx(&self) -> Option<usize> {
        let bid = self.active_split()?.content.text_buffer_id()?;
        self.find_buffer_idx(bid)
    }

    pub fn active_preview_buffer_idx(&self) -> Option<usize> {
        let SplitContent::MarkdownPreview { source_buffer_id } = self.active_split()?.content
        else {
            return None;
        };
        self.find_buffer_idx(source_buffer_id)
    }

    pub fn active_buffer(&self) -> Option<&Buffer> {
        let idx = self.active_buffer_idx()?;
        self.buffers.get(idx)
    }

    pub fn active_buffer_mut(&mut self) -> Option<&mut Buffer> {
        let idx = self.active_buffer_idx()?;
        self.buffers.get_mut(idx)
    }

    pub fn find_settings_split_idx(&self) -> Option<usize> {
        self.splits()
            .iter()
            .position(|sp| matches!(sp.content, SplitContent::Settings))
    }

    pub fn active_is_settings(&self) -> bool {
        self.active_split()
            .is_some_and(|sp| matches!(sp.content, SplitContent::Settings))
    }

    pub fn find_agent_split_idx(&self) -> Option<usize> {
        self.splits()
            .iter()
            .position(|sp| matches!(sp.content, SplitContent::Agent { .. }))
    }

    pub fn active_agent_session_id(&self) -> Option<AcpSessionId> {
        match self.active_split()?.content {
            SplitContent::Agent { session_id } => Some(session_id),
            _ => None,
        }
    }

    pub fn buffer_ref_count(&self, bid: BufferId) -> usize {
        self.tabs
            .iter()
            .flat_map(|t| t.splits.iter())
            .filter(|sp| sp.content.buffer_id() == Some(bid))
            .count()
    }

    pub fn agent_ref_count(&self, sid: AcpSessionId) -> usize {
        self.tabs
            .iter()
            .flat_map(|t| t.splits.iter())
            .filter(|sp| matches!(sp.content, SplitContent::Agent { session_id } if session_id == sid))
            .count()
    }

    pub fn video_ref_count(&self, vid: VideoId) -> usize {
        self.tabs
            .iter()
            .flat_map(|t| t.splits.iter())
            .filter(|sp| matches!(sp.content, SplitContent::Video { video_id, .. } if video_id == vid))
            .count()
    }

    fn buffer_referenced_in_tab(&self, tab_idx: usize, bid: BufferId) -> bool {
        self.tabs
            .get(tab_idx)
            .is_some_and(|t| t.splits.iter().any(|sp| sp.content.buffer_id() == Some(bid)))
    }

    fn buffer_referenced_outside_tab(&self, exclude_tab: usize, bid: BufferId) -> bool {
        self.tabs.iter().enumerate().any(|(ti, t)| {
            ti != exclude_tab && t.splits.iter().any(|sp| sp.content.buffer_id() == Some(bid))
        })
    }

    pub fn tab_has_exclusive_dirty_buffer(&self, target: usize) -> bool {
        self.buffers.iter().any(|b| {
            b.modified()
                && self.buffer_referenced_in_tab(target, b.id)
                && !self.buffer_referenced_outside_tab(target, b.id)
        })
    }

    pub fn has_dirty_buffers(&self) -> bool {
        self.buffers.iter().any(Buffer::modified)
    }

    pub fn tab_titles(&self) -> Vec<String> {
        compute_tab_titles(&self.tabs, &self.buffers, &self.agent_labels)
    }

    pub fn tab_is_dirty(&self, tab_idx: usize) -> bool {
        self.tabs
            .get(tab_idx)
            .is_some_and(|t| tab_is_dirty(t, &self.buffers))
    }

    pub fn wrap_options_for_split(&self, split_idx: usize) -> WrapOptions {
        let max_cols = self
            .splits()
            .get(split_idx)
            .map_or(80, |sp| sp.last_cols.max(8));
        WrapOptions {
            max_cols,
            soft_wrap: self.config.soft_wrap,
            tab_width: self.config.tab_width,
        }
    }

    pub fn invalidate_all_wrap_caches(&mut self) {
        for tab in &mut self.tabs {
            for sp in &mut tab.splits {
                sp.wrap_cache.clear();
            }
        }
    }

    pub fn ensure_cursor_visible(&mut self) {
        let sp_idx = self.active_split_idx();
        let Some(bi) = self.active_buffer_idx() else {
            return;
        };
        let opts = self.wrap_options_for_split(sp_idx);
        let (scroll, cursor, vis_rows) = {
            let sp = &self.tabs[self.active_tab].splits[sp_idx];
            (sp.scroll, sp.cursor, sp.last_rows.max(1))
        };
        if let Ok(next_scroll) =
            ensure_cursor_scroll_anchor(&mut self.buffers[bi], scroll, cursor, vis_rows, opts)
        {
            self.tabs[self.active_tab].splits[sp_idx].scroll = next_scroll;
        }
    }

    pub fn sync_desired_vcol(&mut self) {
        let sp_idx = self.active_split_idx();
        let Some(bi) = self.active_buffer_idx() else {
            return;
        };
        let opts = self.wrap_options_for_split(sp_idx);
        let cursor = self.tabs[self.active_tab].splits[sp_idx].cursor;
        if let Ok(vc) = pos_vcol_in_buffer(&mut self.buffers[bi], cursor, opts) {
            self.tabs[self.active_tab].splits[sp_idx].desired_vcol = vc;
        }
    }

    fn is_replaceable_scratch(&self, bid: BufferId) -> bool {
        self.buffer_ref_count(bid) == 1
            && self.find_buffer_idx(bid).is_some_and(|bi| {
                let b = &self.buffers[bi];
                b.path.is_none() && !b.modified() && b.byte_len() == 0
            })
    }

    fn remove_buffer_by_id(&mut self, bid: BufferId) {
        if let Some(bi) = self.find_buffer_idx(bid) {
            self.buffers.remove(bi);
            self.buffer_git_diffs.remove(&bid);
        }
    }

    fn cleanup_closed_splits(&mut self, closed: &[Split]) {
        for sp in closed {
            match sp.content {
                SplitContent::Text { buffer_id } => {
                    if self.buffer_ref_count(buffer_id) == 0
                        && self.find_buffer_idx(buffer_id).is_some_and(|bi| {
                            let b = &self.buffers[bi];
                            b.path.is_none() && !b.modified() && b.byte_len() == 0
                        })
                    {
                        self.remove_buffer_by_id(buffer_id);
                    }
                }
                SplitContent::Video { video_id, .. } => {
                    if self.video_ref_count(video_id) == 0 {
                        self.effects.push(EditorEffect::CloseVideo(video_id));
                    }
                }
                SplitContent::Agent { session_id } if self.agent_ref_count(session_id) == 0 => {
                    self.agent_labels.remove(&session_id);
                    self.effects
                        .push(EditorEffect::RequestAgentClose { session_id });
                }
                _ => {}
            }
        }
    }

    fn pause_inactive_tab_videos(&mut self) {
        let active = self.active_tab;
        let mut to_pause = Vec::new();
        for (ti, tab) in self.tabs.iter().enumerate() {
            if ti == active {
                continue;
            }
            for sp in &tab.splits {
                if let SplitContent::Video { video_id, .. } = sp.content {
                    to_pause.push(video_id);
                }
            }
        }
        for vid in to_pause {
            self.effects.push(EditorEffect::PauseVideo(vid));
        }
    }

    fn reset_transient_ui_for_tab_change(&mut self, keep_tree_focus: bool) {
        self.cmd_comp.clear();
        self.cmdline.clear();
        self.pending = PendingOp::None;
        self.count_buf = 0;
        self.visual_return_insert = false;
        self.agent_composer_focused = false;
        if matches!(
            self.mode,
            Mode::Command | Mode::Search { .. } | Mode::Visual { .. } | Mode::VisualLine { .. }
        ) {
            self.mode = Mode::Normal;
        }
        if !keep_tree_focus || self.focus != Focus::Tree {
            self.focus = Focus::Editor;
        }
    }

    fn apply_active_cwd(&mut self, canon: PathBuf, focus_tree: bool) {
        let home = self.home_dir();
        self.cwd = canon.clone();
        self.watcher_disabled = is_unwatchable_workspace_root_checked(&canon, home.as_deref());
        self.tree.set_root(canon.clone());
        if focus_tree {
            self.tree.visible = true;
            self.focus = Focus::Tree;
        }
        self.picker.files_cache = PickerFilesCache::Empty;
        self.picker.all_files.clear();
        self.picker_cancel_gen.fetch_add(1, Ordering::AcqRel);
        self.git_cache.recheck_repo();
        self.git_cache.ensure_repo(&canon);
        self.git_branch = self.git_cache.branch(&canon);
        if let Some(statuses) = self.git_cache.worktree_statuses(&canon) {
            self.tree.git_status = statuses;
        }
        self.git_refresh = GitRefreshState::Force;
        self.cmd_comp.clear();
        self.effects.push(EditorEffect::WorkspaceRootChanged(canon));
        self.effects
            .push(EditorEffect::RequestGitRefresh { force: true });
    }

    fn sync_tab_cwd(&mut self) {
        let want = self.tab_effective_cwd(self.active_tab);
        if normalize_path(&want) != normalize_path(&self.cwd) {
            self.apply_active_cwd(want, false);
        }
    }

    pub fn change_cwd(&mut self, target_dir: &Path, focus_tree: bool) -> Result<PathBuf, String> {
        let resolved = resolve_path(&self.active_cwd(), &target_dir.to_string_lossy());
        let canon = validate_existing_dir(&resolved, &target_dir.to_string_lossy())?;
        let old_cwd = normalize_path(
            &fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone()),
        );
        if let Some(sp) = self.active_split_mut() {
            sp.local_cwd = None;
            sp.prev_local_cwd = None;
        }
        self.base_cwd = canon.clone();
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.cwd = None;
        }
        if canon != old_cwd {
            self.prev_cwd = Some(old_cwd);
        }
        self.apply_active_cwd(canon.clone(), focus_tree);
        Ok(canon)
    }

    pub fn cd(&mut self, raw_arg: &str) {
        let home = self.home_dir();
        let active = self.active_cwd();
        let prev = self.prev_cwd.clone();
        let target = match resolve_cd_target(
            &active,
            prev.as_deref(),
            raw_arg,
            "No previous directory",
            home.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.set_status(e, true);
                return;
            }
        };
        match self.change_cwd(&target, false) {
            Ok(canon) => {
                let msg = format_display_dir_with_home(&canon, home.as_deref());
                self.set_status(msg, false);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    pub fn tcd(&mut self, raw_arg: &str) {
        if self.active_tab >= self.tabs.len() {
            self.cd(raw_arg);
            return;
        }
        let home = self.home_dir();
        let active = self.active_cwd();
        let prev_tab = self.tabs[self.active_tab]
            .prev_cwd
            .clone()
            .or_else(|| self.prev_cwd.clone());
        let target = match resolve_cd_target(
            &active,
            prev_tab.as_deref(),
            raw_arg,
            "No previous tab directory",
            home.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.set_status(e, true);
                return;
            }
        };
        let old_cwd = normalize_path(
            &fs::canonicalize(&self.cwd).unwrap_or_else(|_| self.cwd.clone()),
        );
        if let Some(sp) = self.active_split_mut() {
            sp.local_cwd = None;
            sp.prev_local_cwd = None;
        }
        if target != old_cwd {
            self.tabs[self.active_tab].prev_cwd = Some(old_cwd);
        }
        self.tabs[self.active_tab].cwd = Some(target.clone());
        self.apply_active_cwd(target.clone(), false);
        let msg = format_display_dir_with_home(&target, home.as_deref());
        self.set_status(msg, false);
    }

    pub fn lcd(&mut self, raw_arg: &str) {
        let sp_idx = self.active_split_idx();
        if sp_idx >= self.splits().len() {
            return;
        }
        let home = self.home_dir();
        let cur_active = self.active_cwd();
        let prev_local = {
            let sp = &self.tabs[self.active_tab].splits[sp_idx];
            sp.prev_local_cwd.clone().or_else(|| {
                if sp.local_cwd.is_some() {
                    Some(self.cwd.clone())
                } else {
                    None
                }
            })
        };
        let target = match resolve_cd_target(
            &cur_active,
            prev_local.as_deref(),
            raw_arg,
            "No previous local directory",
            home.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => {
                self.set_status(e, true);
                return;
            }
        };
        let norm_cur = normalize_path(
            &fs::canonicalize(&cur_active).unwrap_or_else(|_| cur_active.clone()),
        );
        let sp = &mut self.tabs[self.active_tab].splits[sp_idx];
        if target != norm_cur {
            sp.prev_local_cwd = Some(norm_cur);
        }
        sp.local_cwd = Some(target.clone());
        let disp = format_display_dir_with_home(&target, home.as_deref());
        self.set_status(format!("lcd {disp}"), false);
    }

    pub fn pwd(&mut self) {
        let dir = self.active_cwd().to_string_lossy().into_owned();
        self.set_status(dir, false);
    }

    pub fn explore_dir(&mut self, raw_arg: &str) {
        let home = self.home_dir();
        let trimmed = raw_arg.trim();
        let target = if trimmed.is_empty() {
            self.active_cwd()
        } else {
            let resolved = resolve_user_path_with_home(&self.active_cwd(), trimmed, home.as_deref());
            match validate_existing_dir(&resolved, trimmed) {
                Ok(c) => c,
                Err(e) => {
                    self.set_status(e, true);
                    return;
                }
            }
        };
        match self.change_cwd(&target, true) {
            Ok(canon) => {
                let disp = format_display_dir_with_home(&canon, home.as_deref());
                self.set_status(disp, false);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    pub fn cd_parent(&mut self, focus_tree: bool) {
        let home = self.home_dir();
        let cur = normalize_path(
            &fs::canonicalize(&self.tree.root).unwrap_or_else(|_| self.tree.root.clone()),
        );
        let Some(parent) = cur.parent() else {
            self.set_status("Already at filesystem root", false);
            return;
        };
        let norm_parent = normalize_path(parent);
        if norm_parent.as_os_str().is_empty() || norm_parent == cur {
            self.set_status("Already at filesystem root", false);
            return;
        }
        match self.change_cwd(&norm_parent, focus_tree) {
            Ok(canon) => {
                if let Some(idx) = self
                    .tree
                    .entries
                    .iter()
                    .position(|e| e.norm_path == cur)
                {
                    self.tree.selected = idx;
                    self.tree.ensure_selected_visible();
                }
                let disp = format_display_dir_with_home(&canon, home.as_deref());
                self.set_status(disp, false);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    pub fn cd_tree_selected(&mut self) {
        let home = self.home_dir();
        let target = self.tree.selected_dir();
        match self.change_cwd(&target, true) {
            Ok(canon) => {
                let disp = format_display_dir_with_home(&canon, home.as_deref());
                self.set_status(disp, false);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn load_or_find_buffer(&mut self, path: &Path) -> Result<BufferId, String> {
        let norm = normalize_path(path);
        if let Some(existing) = self
            .buffers
            .iter()
            .find(|b| b.path.as_deref().map(normalize_path) == Some(norm.clone()))
        {
            return Ok(existing.id);
        }
        let bid = self.alloc_buffer_id();
        let buf = if norm.exists() {
            Buffer::open_file(bid, &norm, OpenMode::Lazy)
                .map_err(|err| format!("Failed to open {}: {err}", norm.display()))?
        } else {
            Buffer::from_text(bid, Some(norm), "")
        };
        self.buffers.push(buf);
        Ok(bid)
    }

    fn content_for_path(&mut self, raw_path: &str) -> Result<SplitContent, String> {
        let home = self.home_dir();
        let resolved = resolve_user_path_with_home(&self.active_cwd(), raw_path, home.as_deref());
        if is_image_path(&resolved) {
            return Ok(SplitContent::Image { path: resolved });
        }
        if is_video_file(&resolved) {
            if let Some(existing_vid) = self
                .tabs
                .iter()
                .flat_map(|t| t.splits.iter())
                .find_map(|sp| match &sp.content {
                    SplitContent::Video { video_id, path } if normalize_path(path) == resolved => {
                        Some(*video_id)
                    }
                    _ => None,
                })
            {
                return Ok(SplitContent::Video {
                    video_id: existing_vid,
                    path: resolved,
                });
            }
            let vid = self.alloc_video_id();
            return Ok(SplitContent::Video {
                video_id: vid,
                path: resolved,
            });
        }
        let bid = self.load_or_find_buffer(&resolved)?;
        Ok(SplitContent::Text { buffer_id: bid })
    }

    pub fn open_path(&mut self, raw_path: &str) {
        self.open_path_with_opts(
            raw_path,
            OpenOptions {
                reveal_in_tree: false,
                focus_editor: true,
            },
        );
    }

    pub fn open_path_with_opts(&mut self, raw_path: &str, opts: OpenOptions) {
        let home = self.home_dir();
        let resolved = resolve_user_path_with_home(&self.active_cwd(), raw_path, home.as_deref());
        if fs_is_dir_follow(&resolved) {
            self.explore_dir(raw_path);
            return;
        }
        let content = match self.content_for_path(raw_path) {
            Ok(c) => c,
            Err(e) => {
                self.set_status(e, true);
                return;
            }
        };
        let old_bid = self.active_split().and_then(|s| s.content.text_buffer_id());
        let replace_scratch = old_bid.filter(|&bid| {
            self.is_replaceable_scratch(bid) && content.text_buffer_id() != Some(bid)
        });
        if let Some(sp) = self.active_split_mut() {
            sp.content = content;
            sp.cursor = Pos::default();
            sp.desired_vcol = 0;
            sp.scroll = ScrollAnchor::default();
            sp.wrap_cache.clear();
            sp.zoom = 1.0;
            sp.pan_x = 0.0;
            sp.pan_y = 0.0;
        }
        if let Some(scratch_id) = replace_scratch {
            self.remove_buffer_by_id(scratch_id);
        }
        if opts.focus_editor {
            self.focus = Focus::Editor;
        }
        if opts.reveal_in_tree {
            self.tree.reveal_path(&resolved);
        }
        self.refresh_active_git_diff();
    }

    pub fn vsplit(&mut self, opt_path: Option<&str>) {
        let cur_sp = match self.active_split() {
            Some(sp) => sp.clone(),
            None => return,
        };
        let content = match opt_path {
            Some(p) => match self.content_for_path(p) {
                Ok(c) => c,
                Err(e) => {
                    self.set_status(e, true);
                    return;
                }
            },
            None => cur_sp.content.clone(),
        };
        let sid = self.alloc_split_id();
        let mut next = Split::new(sid, content, cur_sp.weight);
        next.local_cwd = cur_sp.local_cwd.clone();
        next.prev_local_cwd = cur_sp.prev_local_cwd.clone();
        if opt_path.is_none() {
            next.cursor = cur_sp.cursor;
            next.scroll = cur_sp.scroll;
            next.desired_vcol = cur_sp.desired_vcol;
        }
        let insert_at = self.active_split_idx() + 1;
        self.tabs[self.active_tab].splits.insert(insert_at, next);
        self.tabs[self.active_tab].active_split = insert_at;
        self.focus = Focus::Editor;
    }

    pub fn equalize_splits(&mut self) {
        for sp in &mut self.tabs[self.active_tab].splits {
            sp.weight = 1.0;
        }
    }

    pub fn switch_tab(&mut self, target: usize) {
        if target >= self.tabs.len() || target == self.active_tab {
            return;
        }
        let keep_tree = self.focus == Focus::Tree;
        self.active_tab = target;
        self.reset_transient_ui_for_tab_change(keep_tree);
        self.pause_inactive_tab_videos();
        self.sync_tab_cwd();
    }

    pub fn step_tab(&mut self, delta: isize) {
        let len = self.tabs.len();
        if len <= 1 {
            return;
        }
        let n = len as isize;
        let next = ((self.active_tab as isize + delta) % n + n) % n;
        self.switch_tab(next as usize);
    }

    pub fn new_tab(&mut self, opt_path: Option<&str>) {
        let inherited_cwd = self.tabs.get(self.active_tab).and_then(|t| t.cwd.clone());
        let content = match opt_path {
            Some(p) => match self.content_for_path(p) {
                Ok(c) => c,
                Err(e) => {
                    self.set_status(e, true);
                    return;
                }
            },
            None => {
                let bid = self.alloc_buffer_id();
                self.buffers.push(Buffer::empty(bid));
                SplitContent::Text { buffer_id: bid }
            }
        };
        let sid = self.alloc_split_id();
        let tid = self.alloc_tab_id();
        let tab = Tab::new(tid, vec![Split::new(sid, content, 1.0)], inherited_cwd);
        let insert_at = self.active_tab + 1;
        self.tabs.insert(insert_at, tab);
        self.active_tab = insert_at;
        self.reset_transient_ui_for_tab_change(false);
        self.pause_inactive_tab_videos();
        self.sync_tab_cwd();
    }

    pub fn close_tab(&mut self, target: usize, force: bool) {
        if self.tabs.len() <= 1 {
            self.set_status("Cannot close last tab", true);
            return;
        }
        if target >= self.tabs.len() {
            return;
        }
        if !force && self.tab_has_exclusive_dirty_buffer(target) {
            self.set_status("Unsaved changes (use :tabclose! to force)", true);
            return;
        }
        let removed = self.tabs.remove(target);
        if self.active_tab > target {
            self.active_tab -= 1;
        } else if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.cleanup_closed_splits(&removed.splits);
        self.reset_transient_ui_for_tab_change(false);
        self.pause_inactive_tab_videos();
        self.sync_tab_cwd();
    }

    pub fn close_other_tabs(&mut self, force: bool) {
        if self.tabs.len() <= 1 {
            return;
        }
        if !force {
            for ti in 0..self.tabs.len() {
                if ti != self.active_tab && self.tab_has_exclusive_dirty_buffer(ti) {
                    self.set_status("Unsaved changes in other tabs (use :tabonly! to force)", true);
                    return;
                }
            }
        }
        let active_tab = self.tabs.remove(self.active_tab);
        let closed: Vec<Split> = self.tabs.drain(..).flat_map(|t| t.splits).collect();
        self.tabs.push(active_tab);
        self.active_tab = 0;
        self.cleanup_closed_splits(&closed);
        self.reset_transient_ui_for_tab_change(false);
        self.sync_tab_cwd();
    }

    pub fn close_split_or_buffer(&mut self, force: bool) {
        let sp_idx = self.active_split_idx();
        let tab_splits_len = self.splits().len();
        if tab_splits_len > 1 {
            let content = self.tabs[self.active_tab].splits[sp_idx].content.clone();
            if !force
                && let Some(bid) = content.text_buffer_id()
                && self.buffer_ref_count(bid) == 1
                && self.find_buffer_idx(bid).is_some_and(|bi| self.buffers[bi].modified())
            {
                self.set_status("Unsaved changes (use :q! to force)", true);
                return;
            }
            let removed = self.tabs[self.active_tab].splits.remove(sp_idx);
            let new_len = self.tabs[self.active_tab].splits.len();
            if self.tabs[self.active_tab].active_split >= new_len {
                self.tabs[self.active_tab].active_split = new_len - 1;
            }
            self.cleanup_closed_splits(&[removed]);
            self.agent_composer_focused = false;
            return;
        }

        if self.tabs.len() > 1 {
            let active = self.active_tab;
            self.close_tab(active, force);
            return;
        }

        if !force && self.has_dirty_buffers() {
            self.set_status("Unsaved changes (use :q! to force)", true);
            return;
        }
        self.should_quit = true;
    }

    pub fn quit_all(&mut self, force: bool) {
        if !force && self.has_dirty_buffers() {
            self.set_status("Unsaved changes (use :qa! to force)", true);
            return;
        }
        self.should_quit = true;
    }

    pub fn save_active(&mut self, opt_path: Option<&str>) {
        let Some(bi) = self.active_buffer_idx() else {
            self.set_status("No text buffer active", true);
            return;
        };
        let target_path = opt_path.map(|raw| {
            let home = self.home_dir();
            resolve_user_path_with_home(&self.active_cwd(), raw, home.as_deref())
        });
        let res = match target_path {
            Some(p) => self.buffers[bi].save_as(p),
            None => self.buffers[bi].save(),
        };
        match res {
            Ok(()) => {
                let name = self.buffers[bi]
                    .path
                    .as_deref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("[No Name]")
                    .to_owned();
                self.set_status(format!("Saved {name}"), false);
                self.refresh_active_git_diff();
                self.effects
                    .push(EditorEffect::RequestGitRefresh { force: false });
            }
            Err(err) => {
                self.set_status(format!("Save failed: {err}"), true);
            }
        }
    }

    pub fn save_all(&mut self) {
        let mut saved = 0usize;
        let mut errors = 0usize;
        for buf in &mut self.buffers {
            if !buf.modified() {
                continue;
            }
            if buf.path.is_none() {
                errors += 1;
                continue;
            }
            match buf.save() {
                Ok(()) => saved += 1,
                Err(_) => errors += 1,
            }
        }
        if errors > 0 {
            self.set_status(
                format!("Saved {saved} buffer(s); {errors} failed or unnamed"),
                true,
            );
        } else if saved > 0 {
            self.set_status(format!("Saved {saved} buffer(s)"), false);
        } else {
            self.set_status("No modified buffers", false);
        }
        self.refresh_active_git_diff();
    }

    pub fn reload_active(&mut self, force: bool) -> bool {
        let Some(bi) = self.active_buffer_idx() else {
            return false;
        };
        let cursor = self.active_split().map_or(Pos::default(), |s| s.cursor);
        let bid = self.buffers[bi].id;
        match reload_buffer_from_disk(&mut self.buffers[bi], cursor, force) {
            Ok(ReloadOutcome::Reloaded) => {
                self.clamp_splits_for_buffer(bid);
                self.refresh_active_git_diff();
                self.set_status("Reloaded from disk", false);
                true
            }
            Ok(ReloadOutcome::DirtyBlocked) => {
                self.set_status("Unsaved changes (use :e! to force reload)", true);
                false
            }
            Ok(ReloadOutcome::Missing) => {
                self.set_status("File missing on disk", true);
                false
            }
            Ok(ReloadOutcome::DecodeError) => {
                self.set_status("Invalid UTF-8 on disk", true);
                false
            }
            Err(err) => {
                self.set_status(format!("Reload failed: {err}"), true);
                false
            }
        }
    }

    pub fn sync_all_buffers_from_disk(&mut self, force_read: bool) {
        let active_bid = self.active_split().and_then(|s| s.content.text_buffer_id());
        let mut best_priority = 0u8;
        let mut best_msg = String::new();
        let mut best_err = false;
        let mut reloaded_count = 0usize;
        let mut reloaded_bids = Vec::new();

        for i in 0..self.buffers.len() {
            let bid = self.buffers[i].id;
            let is_active = Some(bid) == active_bid;
            let cursor = self
                .tabs
                .iter()
                .flat_map(|t| t.splits.iter())
                .find(|s| s.content.text_buffer_id() == Some(bid))
                .map_or(Pos::default(), |s| s.cursor);
            let outcome = sync_buffer_from_disk(&mut self.buffers[i], cursor, force_read);
            let fname = self.buffers[i]
                .path
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("[No Name]")
                .to_owned();
            match outcome {
                DiskSyncOutcome::Unchanged => {}
                DiskSyncOutcome::Reloaded => {
                    reloaded_count += 1;
                    reloaded_bids.push(bid);
                    let prio = if is_active { 2 } else { 1 };
                    if prio > best_priority {
                        best_priority = prio;
                        best_msg = format!("Reloaded {fname}");
                        best_err = false;
                    }
                }
                DiskSyncOutcome::Removed => {
                    let prio = if is_active { 4 } else { 3 };
                    if prio > best_priority {
                        best_priority = prio;
                        best_msg = format!("{fname} removed on disk");
                        best_err = true;
                    }
                }
                DiskSyncOutcome::Conflict => {
                    let prio = if is_active { 6 } else { 5 };
                    if prio > best_priority {
                        best_priority = prio;
                        best_msg = format!("{fname} changed on disk (use :e! to reload)");
                        best_err = true;
                    }
                }
                DiskSyncOutcome::DecodeError => {
                    let prio = if is_active { 6 } else { 5 };
                    if prio > best_priority {
                        best_priority = prio;
                        best_msg = format!("{fname} has invalid UTF-8 on disk");
                        best_err = true;
                    }
                }
            }
        }

        for bid in reloaded_bids {
            self.clamp_splits_for_buffer(bid);
        }
        if reloaded_count > 1 && best_priority <= 2 {
            best_msg = format!("Reloaded {reloaded_count} files");
            best_err = false;
        }
        if !best_msg.is_empty() {
            self.set_status(best_msg, best_err);
        }
    }

    pub fn clamp_splits_for_buffer(&mut self, bid: BufferId) {
        let Some(bi) = self.find_buffer_idx(bid) else {
            return;
        };
        let active_bid = self.active_split().and_then(|s| s.content.text_buffer_id());
        let insert_mode = matches!(self.mode, Mode::Insert);
        let soft_wrap = self.config.soft_wrap;
        let tab_width = self.config.tab_width;
        let buf = &mut self.buffers[bi];
        for tab in &mut self.tabs {
            for sp in &mut tab.splits {
                if sp.content.text_buffer_id() != Some(bid) {
                    continue;
                }
                if let Ok(clamped) = buf.clamp_pos_io(sp.cursor, insert_mode) {
                    sp.cursor = clamped;
                }
                let opts = WrapOptions {
                    max_cols: sp.last_cols.max(8),
                    soft_wrap,
                    tab_width,
                };
                if let Ok(scroll) = clamp_scroll_anchor(buf, sp.scroll, opts) {
                    sp.scroll = scroll;
                }
                if let Ok(vc) = pos_vcol_in_buffer(buf, sp.cursor, opts) {
                    sp.desired_vcol = vc;
                }
                sp.wrap_cache.clear();
            }
        }
        if Some(bid) == active_bid {
            let line_count = buf.line_count();
            match &mut self.mode {
                Mode::Visual { anchor } => {
                    if let Ok(c) = buf.clamp_pos_io(*anchor, false) {
                        *anchor = c;
                    }
                }
                Mode::VisualLine { anchor_line } => {
                    *anchor_line = (*anchor_line).min(line_count.saturating_sub(1));
                }
                _ => {}
            }
        }
    }

    pub fn refresh_git(&mut self) {
        let cwd = self.cwd.clone();
        self.git_cache.recheck_repo();
        self.git_cache.sync_meta(&cwd);
        self.git_branch = self.git_cache.branch(&cwd);
        if let Some(statuses) = self.git_cache.worktree_statuses(&cwd) {
            self.tree.git_status = statuses;
            self.git_refresh = GitRefreshState::Idle;
        } else {
            self.git_refresh = GitRefreshState::RetryWait;
        }
        self.refresh_active_git_diff();
    }

    pub fn refresh_active_git_diff(&mut self) {
        let Some(bi) = self.active_buffer_idx() else {
            return;
        };
        let bid = self.buffers[bi].id;
        let cwd = self.cwd.clone();
        let diff = self.git_cache.diff_buffer_cached(&cwd, &self.buffers[bi]);
        self.buffer_git_diffs.insert(bid, diff);
    }

    pub fn toggle_markdown_preview(&mut self) {
        if let Some(sp) = self.active_split()
            && matches!(sp.content, SplitContent::MarkdownPreview { .. })
        {
            self.close_split_or_buffer(true);
            return;
        }
        let Some(bi) = self.active_buffer_idx() else {
            return;
        };
        let buf = &self.buffers[bi];
        if buf.filetype != FileType::Markdown && buf.path.is_some() {
            self.set_status("Markdown preview works on Markdown or unnamed buffers", true);
            return;
        }
        let source_bid = buf.id;
        if let Some(existing) = self.splits().iter().position(|sp| {
            matches!(
                sp.content,
                SplitContent::MarkdownPreview { source_buffer_id } if source_buffer_id == source_bid
            )
        }) {
            let removed = self.tabs[self.active_tab].splits.remove(existing);
            let len = self.tabs[self.active_tab].splits.len();
            if self.tabs[self.active_tab].active_split >= len {
                self.tabs[self.active_tab].active_split = len.saturating_sub(1);
            }
            self.cleanup_closed_splits(&[removed]);
            return;
        }
        let sid = self.alloc_split_id();
        let insert_at = self.active_split_idx() + 1;
        self.tabs[self.active_tab].splits.insert(
            insert_at,
            Split::new(
                sid,
                SplitContent::MarkdownPreview {
                    source_buffer_id: source_bid,
                },
                1.0,
            ),
        );
        self.tabs[self.active_tab].active_split = insert_at;
        self.focus = Focus::Editor;
    }

    pub fn open_settings(&mut self, tab: Option<ConfigTab>) {
        if let Some(t) = tab {
            self.settings.tab = t;
        }
        self.settings.mode = ConfigMode::Browse;
        self.cmd_comp.clear();
        if let Some(idx) = self.find_settings_split_idx() {
            self.set_active_split_idx(idx);
            self.focus = Focus::Editor;
            self.mode = Mode::Normal;
            return;
        }
        let sid = self.alloc_split_id();
        let sp = Split::new(sid, SplitContent::Settings, 0.95);
        self.tabs[self.active_tab].splits.push(sp);
        let last = self.tabs[self.active_tab].splits.len() - 1;
        self.tabs[self.active_tab].active_split = last;
        self.focus = Focus::Editor;
        self.mode = Mode::Normal;
    }

    pub fn close_settings(&mut self) {
        let Some(idx) = self.find_settings_split_idx() else {
            return;
        };
        self.settings.mode = ConfigMode::Browse;
        self.settings.acp_edit_buf.clear();
        if self.splits().len() > 1 {
            self.tabs[self.active_tab].splits.remove(idx);
            let len = self.tabs[self.active_tab].splits.len();
            if self.tabs[self.active_tab].active_split >= len {
                self.tabs[self.active_tab].active_split = len - 1;
            }
        } else {
            let bid = self.alloc_buffer_id();
            self.buffers.push(Buffer::empty(bid));
            self.tabs[self.active_tab].splits[idx].content = SplitContent::Text { buffer_id: bid };
        }
        self.focus = Focus::Editor;
        self.mode = Mode::Normal;
    }

    pub fn toggle_settings(&mut self) {
        if self.find_settings_split_idx().is_some() {
            self.close_settings();
        } else {
            self.open_settings(None);
        }
    }

    pub fn open_or_toggle_agent(&mut self, attachment: Option<String>) {
        if let Some(idx) = self.find_agent_split_idx() {
            if attachment.is_none() && self.active_split_idx() == idx {
                if let SplitContent::Agent { session_id } = self.splits()[idx].content {
                    self.close_agent_session(session_id);
                }
                return;
            }
            self.set_active_split_idx(idx);
            self.focus = Focus::Editor;
            self.mode = Mode::Normal;
            if let SplitContent::Agent { session_id } = self.splits()[idx].content {
                if attachment.is_some() {
                    self.agent_composer_focused = true;
                }
                self.effects.push(EditorEffect::RequestAgentOpen {
                    session_id,
                    attachment,
                });
            }
            return;
        }
        let session_id = self.alloc_agent_id();
        let label = self
            .config
            .resolve_acp_agent("")
            .map_or_else(|| "agent".to_owned(), |a| a.id.clone());
        self.agent_labels.insert(session_id, label);
        let sid = self.alloc_split_id();
        self.tabs[self.active_tab]
            .splits
            .push(Split::new(sid, SplitContent::Agent { session_id }, 0.62));
        let last = self.tabs[self.active_tab].splits.len() - 1;
        self.tabs[self.active_tab].active_split = last;
        self.focus = Focus::Editor;
        self.mode = Mode::Normal;
        self.agent_composer_focused = attachment.is_some();
        self.effects.push(EditorEffect::RequestAgentOpen {
            session_id,
            attachment,
        });
    }

    pub fn new_agent_session(&mut self, session_id: AcpSessionId) {
        self.effects
            .push(EditorEffect::RequestAgentNewSession { session_id });
    }

    pub fn close_agent_session(&mut self, session_id: AcpSessionId) {
        if let Some(idx) = self.splits().iter().position(|sp| {
            matches!(sp.content, SplitContent::Agent { session_id: sid } if sid == session_id)
        }) {
            if self.splits().len() > 1 {
                let removed = self.tabs[self.active_tab].splits.remove(idx);
                let len = self.tabs[self.active_tab].splits.len();
                if self.tabs[self.active_tab].active_split >= len {
                    self.tabs[self.active_tab].active_split = len - 1;
                }
                self.cleanup_closed_splits(&[removed]);
            } else {
                let bid = self.alloc_buffer_id();
                self.buffers.push(Buffer::empty(bid));
                let old = std::mem::replace(
                    &mut self.tabs[self.active_tab].splits[idx].content,
                    SplitContent::Text { buffer_id: bid },
                );
                let dummy = Split::new(SplitId(0), old, 1.0);
                self.cleanup_closed_splits(&[dummy]);
            }
            self.agent_composer_focused = false;
        }
    }

    pub fn open_picker(&mut self, kind: PickerKind, initial_query: impl Into<String>) {
        self.picker.kind = kind;
        self.picker.query = initial_query.into();
        self.picker.selected = 0;
        self.picker.scroll = 0;
        self.focus = Focus::Picker;
        self.pending = PendingOp::None;
        self.count_buf = 0;
        match kind {
            PickerKind::OpenBuffers => {
                let splits = self.splits().to_vec();
                self.picker
                    .update_buffers(&self.buffers, &splits, &self.cwd);
            }
            PickerKind::FindFiles => {
                self.ensure_picker_files_sync();
                self.picker.update_files_items();
                self.effects.push(EditorEffect::RequestPickerCollect);
            }
            PickerKind::LiveGrep => {
                self.ensure_picker_files_sync();
                let my_gen = self.picker_cancel_gen.fetch_add(1, Ordering::AcqRel) + 1;
                self.picker.grep_gen = my_gen;
                if self.picker.query.is_empty() {
                    self.picker.items.clear();
                } else {
                    self.picker.items = picker_live_grep(
                        &self.picker.all_files,
                        &self.picker.query,
                        &self.picker_cancel_gen,
                        my_gen,
                    );
                }
                self.effects
                    .push(EditorEffect::RequestPickerGrep(self.picker.query.clone()));
            }
        }
    }

    pub fn ensure_picker_files_sync(&mut self) {
        let want = PickerFilesCache::Ready {
            root: self.cwd.clone(),
            respect_gitignore: self.config.respect_gitignore,
            skip_heavy_dirs: self.watcher_disabled,
        };
        if self.picker.files_cache == want {
            return;
        }
        let my_gen = self.picker_cancel_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.picker.files_gen = my_gen;
        let files = picker_collect_files(
            &self.cwd,
            PickerCollectOpts {
                respect_gitignore: self.config.respect_gitignore,
                skip_heavy_dirs: self.watcher_disabled,
            },
            &self.picker_cancel_gen,
            my_gen,
        );
        self.picker.all_files = files;
        self.picker.files_cache = want;
    }

    pub fn refresh_picker_query(&mut self) {
        match self.picker.kind {
            PickerKind::FindFiles => {
                self.picker.update_files_items();
            }
            PickerKind::OpenBuffers => {
                let splits = self.splits().to_vec();
                self.picker
                    .update_buffers(&self.buffers, &splits, &self.cwd);
            }
            PickerKind::LiveGrep => {
                let my_gen = self.picker_cancel_gen.fetch_add(1, Ordering::AcqRel) + 1;
                self.picker.grep_gen = my_gen;
                if self.picker.query.is_empty() {
                    self.picker.items.clear();
                } else {
                    self.picker.items = picker_live_grep(
                        &self.picker.all_files,
                        &self.picker.query,
                        &self.picker_cancel_gen,
                        my_gen,
                    );
                }
                self.picker.selected = 0;
                self.picker.scroll = 0;
                self.effects
                    .push(EditorEffect::RequestPickerGrep(self.picker.query.clone()));
            }
        }
    }

    pub fn close_picker(&mut self) {
        self.picker_cancel_gen.fetch_add(1, Ordering::AcqRel);
        self.focus = Focus::Editor;
    }

    pub fn open_picker_item(&mut self, idx: usize, in_vsplit: bool) {
        let Some(item) = self.picker.items.get(idx).cloned() else {
            return;
        };
        self.close_picker();
        if item.is_preview
            && let Some(bid) = item.buffer_id
        {
            if let Some(sp_i) = self.splits().iter().position(|sp| {
                matches!(
                    sp.content,
                    SplitContent::MarkdownPreview { source_buffer_id } if source_buffer_id == bid
                )
            }) {
                self.set_active_split_idx(sp_i);
                return;
            }
            if in_vsplit {
                let sid = self.alloc_split_id();
                let insert_at = self.active_split_idx() + 1;
                self.tabs[self.active_tab].splits.insert(
                    insert_at,
                    Split::new(
                        sid,
                        SplitContent::MarkdownPreview {
                            source_buffer_id: bid,
                        },
                        1.0,
                    ),
                );
                self.tabs[self.active_tab].active_split = insert_at;
            } else if let Some(sp) = self.active_split_mut() {
                sp.content = SplitContent::MarkdownPreview {
                    source_buffer_id: bid,
                };
            }
            return;
        }
        if let Some(bid) = item.buffer_id {
            if in_vsplit {
                let sid = self.alloc_split_id();
                let insert_at = self.active_split_idx() + 1;
                self.tabs[self.active_tab].splits.insert(
                    insert_at,
                    Split::new(sid, SplitContent::Text { buffer_id: bid }, 1.0),
                );
                self.tabs[self.active_tab].active_split = insert_at;
            } else if let Some(sp) = self.active_split_mut() {
                sp.content = SplitContent::Text { buffer_id: bid };
                sp.cursor = Pos::default();
                sp.scroll = ScrollAnchor::default();
                sp.wrap_cache.clear();
            }
            return;
        }
        let path_str = item.path.to_string_lossy().into_owned();
        if in_vsplit {
            self.vsplit(Some(&path_str));
        } else {
            self.open_path(&path_str);
        }
        if item.line > 0
            && let Some(bi) = self.active_buffer_idx()
        {
            let target = item.line.min(self.buffers[bi].line_count().saturating_sub(1));
            let _ = self.buffers[bi].ensure_lines(target, target);
            if let Some(sp) = self.active_split_mut() {
                sp.cursor = Pos::new(target, 0);
                sp.desired_vcol = 0;
            }
            self.ensure_cursor_visible();
        }
    }

    pub fn set_respect_gitignore(&mut self, respect: bool) {
        if self.config.respect_gitignore == respect {
            return;
        }
        self.config.respect_gitignore = respect;
        self.tree.respect_gitignore = respect;
        self.tree.refresh();
        self.picker.files_cache = PickerFilesCache::Empty;
        self.picker.all_files.clear();
        self.persist_config();
    }

    pub fn apply_theme(&mut self, next_theme: ThemeId) {
        self.config.theme = next_theme;
        if !next_theme.has_accent_presets() {
            self.config.accent = AccentPref::ThemeDefault;
        }
        self.theme = Theme::for_config(self.config.theme, &self.config.accent);
        if !next_theme.has_accent_presets() && self.settings.row == ConfigRow::Accent {
            self.settings.row = ConfigRow::Theme;
        }
        self.fonts_dirty = true;
    }

    pub fn apply_accent(&mut self, preset_idx: usize) {
        let presets = self.config.theme.accent_presets();
        if let Some(preset) = presets.get(preset_idx) {
            self.config.accent = AccentPref::Preset(preset.id.to_owned());
            self.theme = Theme::for_config(self.config.theme, &self.config.accent);
        }
    }

    pub fn apply_font(&mut self, target: FontTarget, pref: FontPref) {
        match target {
            FontTarget::Code => self.config.code_font = pref,
            FontTarget::Chrome => self.config.chrome_font = pref,
        }
        self.fonts_dirty = true;
    }

    pub fn apply_leader_key(&mut self, key: LeaderKey) {
        self.settings.apply_leader_key(&mut self.config, key);
        self.persist_config();
    }

    pub fn apply_config_adjust(&mut self, row: ConfigRow, delta: isize) {
        self.settings.row = row;
        match row {
            ConfigRow::Theme => {
                let next = self.config.theme.step(delta);
                self.apply_theme(next);
            }
            ConfigRow::Accent => {
                if self.settings.step_accent(&mut self.config, delta) {
                    self.theme = Theme::for_config(self.config.theme, &self.config.accent);
                }
            }
            ConfigRow::CodeFont => {
                self.settings.open_font_picker(&self.config, FontTarget::Code);
                return;
            }
            ConfigRow::ChromeFont => {
                self.settings
                    .open_font_picker(&self.config, FontTarget::Chrome);
                return;
            }
            ConfigRow::CodeFontSize => {
                let next = step_font_size(self.config.code_font_size, delta);
                if next != self.config.code_font_size {
                    self.config.code_font_size = next;
                    self.fonts_dirty = true;
                }
            }
            ConfigRow::ChromeFontSize => {
                let next = step_font_size(self.config.chrome_font_size, delta);
                if next != self.config.chrome_font_size {
                    self.config.chrome_font_size = next;
                    self.fonts_dirty = true;
                }
            }
            ConfigRow::LeaderKey => {
                self.settings.mode = ConfigMode::CaptureLeader;
                return;
            }
            ConfigRow::RespectGitignore => {
                self.set_respect_gitignore(!self.config.respect_gitignore);
                return;
            }
        }
        self.persist_config();
    }

    pub fn request_acp_probe(&mut self) {
        let Some(idx) = self.settings.selected_agent_idx(&self.config) else {
            return;
        };
        let agent_id = self.config.acp_agents[idx].id.clone();
        self.settings
            .acp_probe_status
            .insert(agent_id.clone(), AcpProbeState::Running);
        self.effects
            .push(EditorEffect::RequestAcpProbe { agent_id });
    }

    pub fn persist_config(&mut self) {
        if let Some(path) = self.config_path_override.as_deref() {
            match save_config_to(path, &self.config) {
                Ok(()) => self.effects.push(EditorEffect::ConfigSaved),
                Err(err) => self.set_status(format!("Failed to save config: {err}"), true),
            }
            return;
        }
        if !self.persist_config_enabled {
            return;
        }
        match save_config(&self.config) {
            Ok(()) => self.effects.push(EditorEffect::ConfigSaved),
            Err(err) => self.set_status(format!("Failed to save config: {err}"), true),
        }
    }

    pub fn apply_ui_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Noop => {}
            Msg::ClickTree { idx } => {
                if idx < self.tree.entries.len() {
                    self.focus = Focus::Tree;
                    self.tree.selected = idx;
                    let e = self.tree.entries[idx].clone();
                    if e.is_dir {
                        self.tree.toggle_expand(idx);
                    } else {
                        self.open_path(&e.path.to_string_lossy());
                    }
                }
            }
            Msg::ClickPickerItem { idx } => {
                self.open_picker_item(idx, false);
            }
            Msg::ClickConfigOpen => {
                self.toggle_settings();
            }
            Msg::CloseSettings => {
                self.close_settings();
            }
            Msg::CloseOverlay => {
                if self.focus == Focus::Picker {
                    self.close_picker();
                } else if self.focus == Focus::InlinePrompt {
                    self.focus = Focus::Editor;
                }
            }
            Msg::ConfigSelect { row } => {
                self.settings.row = row;
            }
            Msg::ConfigAdjust { row, delta } => {
                self.apply_config_adjust(row, delta);
            }
            Msg::ConfigSetTheme { theme } => {
                self.apply_theme(theme);
                self.persist_config();
            }
            Msg::ConfigSetAccent { idx } => {
                self.apply_accent(idx);
                self.persist_config();
            }
            Msg::ConfigOpenFontPicker { target } => {
                self.settings.open_font_picker(&self.config, target);
            }
            Msg::ConfigResetFont { target } => {
                self.settings.reset_font(&mut self.config, target);
                self.fonts_dirty = true;
                self.persist_config();
            }
            Msg::ConfigPickFontItem { idx } => {
                self.settings.font_picker.selected = idx;
                if self.settings.apply_selected_font(&mut self.config) {
                    self.fonts_dirty = true;
                    self.persist_config();
                }
            }
            Msg::ConfigToggleMonoOnly => {
                self.settings.font_picker.mono_only = !self.settings.font_picker.mono_only;
                self.settings.refresh_font_picker(&self.config, false);
            }
            Msg::ConfigCloseSubView => {
                self.settings.mode = ConfigMode::Browse;
                self.settings.acp_edit_buf.clear();
            }
            Msg::ConfigStartLeaderCapture => {
                self.settings.mode = ConfigMode::CaptureLeader;
            }
            Msg::ConfigSetTab { tab } => {
                self.settings.tab = tab;
                self.settings.mode = ConfigMode::Browse;
            }
            Msg::ConfigAcpSelectProfile { idx } => {
                self.settings.select_acp_profile(&self.config, idx);
            }
            Msg::ConfigAcpAddProfile => {
                self.settings.add_acp_profile(&mut self.config);
                self.persist_config();
            }
            Msg::ConfigAcpRemoveProfile => {
                if self.settings.remove_acp_profile(&mut self.config) {
                    self.persist_config();
                }
            }
            Msg::ConfigAcpSelectRow { row } => {
                self.settings.acp_row = row;
            }
            Msg::ConfigAcpStartEdit { field } => {
                let _ = self.settings.start_acp_edit(&self.config, field);
            }
            Msg::ConfigAcpToggleDefault => {
                if self.settings.toggle_acp_default(&mut self.config) {
                    self.persist_config();
                }
            }
            Msg::ConfigAcpCycleInline { delta } => {
                if self.settings.cycle_acp_inline(&mut self.config, delta) {
                    self.persist_config();
                }
            }
            Msg::ConfigAcpSetPermission { mode } => {
                self.settings.set_acp_permission(&mut self.config, mode);
                self.persist_config();
            }
            Msg::ConfigAcpTestConnection => {
                self.request_acp_probe();
            }
            Msg::AgentToggle => {
                self.open_or_toggle_agent(None);
            }
            Msg::AgentNewSession { session_id } => {
                self.new_agent_session(session_id);
            }
            Msg::AgentClose { session_id } => {
                self.close_agent_session(session_id);
            }
            Msg::ToggleSidebar => {
                if self.tree.visible && self.focus == Focus::Tree {
                    self.tree.visible = false;
                    self.focus = Focus::Editor;
                } else {
                    self.tree.visible = true;
                    self.tree.refresh();
                    self.focus = Focus::Tree;
                }
            }
            Msg::TreeGoUp => {
                self.cd_parent(true);
            }
            Msg::ClickCmdComp { idx } => {
                if self.mode == Mode::Command
                    && self.cmd_comp.active
                    && idx < self.cmd_comp.items.len()
                {
                    self.cmd_comp.selected = idx;
                    self.cmdline = self.cmd_comp.items[idx].cmdline.clone();
                }
            }
        }
    }
}
