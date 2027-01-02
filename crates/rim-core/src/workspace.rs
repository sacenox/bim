use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use ignore::WalkBuilder;
use rim_text::{Buffer, BufferId, Pos, ScrollAnchor, WrapCache};

use crate::{AcpSessionId, SplitId, TabId, VideoId};

pub const MAX_WORKSPACE_WATCH_DIRS: usize = 4096;
pub const MAX_WATCH_PREFLIGHT_VISITED: usize = 32768;
pub const WATCH_PREFLIGHT_MAX_DEPTH: usize = 32;

pub const WATCH_EXCLUDED_DIRS: [&str; 14] = [
    ".git",
    "node_modules",
    "target",
    ".cache",
    ".local",
    ".cargo",
    ".npm",
    ".gradle",
    ".venv",
    "venv",
    "__pycache__",
    ".direnv",
    ".meh",
    ".rustup",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitContent {
    Text { buffer_id: BufferId },
    Image { path: PathBuf },
    Video { video_id: VideoId, path: PathBuf },
    MarkdownPreview { source_buffer_id: BufferId },
    Agent { session_id: AcpSessionId },
    Settings,
}

impl SplitContent {
    pub const fn buffer_id(&self) -> Option<BufferId> {
        match self {
            Self::Text { buffer_id } | Self::MarkdownPreview { source_buffer_id: buffer_id } => {
                Some(*buffer_id)
            }
            _ => None,
        }
    }

    pub const fn text_buffer_id(&self) -> Option<BufferId> {
        match self {
            Self::Text { buffer_id } => Some(*buffer_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Split {
    pub id: SplitId,
    pub content: SplitContent,
    pub cursor: Pos,
    pub desired_vcol: usize,
    pub scroll: ScrollAnchor,
    pub weight: f32,
    pub local_cwd: Option<PathBuf>,
    pub prev_local_cwd: Option<PathBuf>,
    pub wrap_cache: WrapCache,
    pub last_rows: usize,
    pub last_cols: usize,
    pub preview_scroll_y: f32,
    pub settings_scroll_y: f32,
    pub settings_content_h: f32,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

impl Split {
    pub fn new(id: SplitId, content: SplitContent, weight: f32) -> Self {
        Self {
            id,
            content,
            cursor: Pos::default(),
            desired_vcol: 0,
            scroll: ScrollAnchor::default(),
            weight,
            local_cwd: None,
            prev_local_cwd: None,
            wrap_cache: WrapCache::new(),
            last_rows: 24,
            last_cols: 80,
            preview_scroll_y: 0.0,
            settings_scroll_y: 0.0,
            settings_content_h: 0.0,
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Tab {
    pub id: TabId,
    pub splits: Vec<Split>,
    pub active_split: usize,
    pub cwd: Option<PathBuf>,
    pub prev_cwd: Option<PathBuf>,
}

impl Tab {
    pub fn new(id: TabId, splits: Vec<Split>, cwd: Option<PathBuf>) -> Self {
        Self {
            id,
            splits,
            active_split: 0,
            cwd,
            prev_cwd: None,
        }
    }

    pub fn active_split_ref(&self) -> Option<&Split> {
        self.splits.get(self.active_split)
    }

    pub fn active_split_mut(&mut self) -> Option<&mut Split> {
        self.splits.get_mut(self.active_split)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchPreflight {
    Watchable,
    SkippedTooLarge,
}

pub fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                out.push(Component::RootDir.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !has_root {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        if has_root {
            return PathBuf::from("/");
        }
        return PathBuf::from(".");
    }
    out
}

pub fn normalize_trim_slash(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let s = normalize_path(path).to_string_lossy().into_owned();
    if s.len() > 1 && s.ends_with('/') {
        s.trim_end_matches('/').to_owned()
    } else {
        s
    }
}

pub fn is_unwatchable_workspace_root(cwd: &Path, home: Option<&Path>) -> bool {
    let norm = normalize_trim_slash(cwd);
    if matches!(
        norm.as_str(),
        "" | "/"
            | "/home"
            | "/Users"
            | "/tmp"
            | "/var"
            | "/usr"
            | "/etc"
            | "/opt"
            | "/proc"
            | "/sys"
            | "/dev"
    ) {
        return true;
    }
    if let Some(raw_home) = home
        && !raw_home.as_os_str().is_empty()
    {
        let h = normalize_trim_slash(raw_home);
        if norm == h {
            return true;
        }
        if let Some(rest) = h.strip_prefix(&norm)
            && rest.starts_with('/')
        {
            return true;
        }
    }
    false
}

pub fn is_unwatchable_workspace_root_checked(cwd: &Path, home: Option<&Path>) -> bool {
    if is_unwatchable_workspace_root(cwd, home) {
        return true;
    }
    let resolved_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let resolved_home = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    is_unwatchable_workspace_root(&resolved_cwd, resolved_home.as_deref())
}

pub fn is_watch_excluded_dir_name(name: &str) -> bool {
    WATCH_EXCLUDED_DIRS.contains(&name)
}

pub fn dir_subtree_within_watch_budget(
    cwd: &Path,
    respect_gitignore: bool,
    max_dirs: usize,
) -> bool {
    let mut builder = WalkBuilder::new(cwd);
    builder
        .hidden(false)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .max_depth(Some(WATCH_PREFLIGHT_MAX_DEPTH))
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if let Some(name) = entry.file_name().to_str()
                && is_watch_excluded_dir_name(name)
            {
                return false;
            }
            true
        });

    let mut dirs = 0usize;
    let mut visited = 0usize;
    for res in builder.build() {
        let Ok(entry) = res else {
            continue;
        };
        visited += 1;
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            dirs += 1;
            if dirs > max_dirs {
                return false;
            }
        }
        if visited > MAX_WATCH_PREFLIGHT_VISITED {
            return false;
        }
    }
    true
}

pub fn preflight_workspace_watch(
    cwd: &Path,
    respect_gitignore: bool,
    home: Option<&Path>,
) -> WatchPreflight {
    if is_unwatchable_workspace_root_checked(cwd, home) {
        return WatchPreflight::SkippedTooLarge;
    }
    if !dir_subtree_within_watch_budget(cwd, respect_gitignore, MAX_WORKSPACE_WATCH_DIRS) {
        return WatchPreflight::SkippedTooLarge;
    }
    WatchPreflight::Watchable
}

fn path_basename(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| path.to_string_lossy().into_owned(), str::to_owned)
}

fn path_parent_and_name(path: &Path) -> String {
    let base = path_basename(path);
    if let Some(parent) = path.parent()
        && let Some(pname) = parent.file_name().and_then(|n| n.to_str())
        && !pname.is_empty()
    {
        return format!("{pname}/{base}");
    }
    base
}

pub fn compute_tab_titles(
    tabs: &[Tab],
    buffers: &[Buffer],
    agent_labels: &HashMap<AcpSessionId, String>,
) -> Vec<String> {
    let infos: Vec<(String, Option<PathBuf>)> = tabs
        .iter()
        .map(|tab| {
            let Some(sp) = tab.active_split_ref() else {
                return ("[No Name]".to_owned(), None);
            };
            match &sp.content {
                SplitContent::Text { buffer_id } => {
                    match buffers.iter().find(|b| b.id == *buffer_id) {
                        Some(buf) => match &buf.path {
                            Some(p) => (path_basename(p), Some(normalize_path(p))),
                            None => ("[No Name]".to_owned(), None),
                        },
                        None => ("[No Name]".to_owned(), None),
                    }
                }
                SplitContent::MarkdownPreview { source_buffer_id } => {
                    let base = buffers
                        .iter()
                        .find(|b| b.id == *source_buffer_id)
                        .and_then(|b| b.path.as_deref())
                        .map_or_else(|| "[No Name]".to_owned(), path_basename);
                    (format!("{base} · Preview"), None)
                }
                SplitContent::Image { path } | SplitContent::Video { path, .. } => {
                    (path_basename(path), Some(normalize_path(path)))
                }
                SplitContent::Agent { session_id } => {
                    let label = agent_labels
                        .get(session_id)
                        .map_or("agent", String::as_str);
                    (format!("ACP · {label}"), None)
                }
                SplitContent::Settings => ("Settings".to_owned(), None),
            }
        })
        .collect();

    let mut out = Vec::with_capacity(infos.len());
    for (i, (base, path_opt)) in infos.iter().enumerate() {
        let Some(path) = path_opt else {
            out.push(base.clone());
            continue;
        };
        let collides = infos.iter().enumerate().any(|(j, (ob, op))| {
            j != i && ob == base && op.as_ref().is_some_and(|other_p| other_p != path)
        });
        if collides {
            out.push(path_parent_and_name(path));
        } else {
            out.push(base.clone());
        }
    }
    out
}

pub fn tab_is_dirty(tab: &Tab, buffers: &[Buffer]) -> bool {
    tab.splits.iter().any(|sp| {
        sp.content
            .buffer_id()
            .and_then(|bid| buffers.iter().find(|b| b.id == bid))
            .is_some_and(Buffer::modified)
    })
}
