use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rim_text::buffer::cmp_ascii_ci;
use rim_text::{is_image_path, is_video_path};

use crate::config::write_atomic;
use crate::git::FileGitStatus;
use crate::workspace::normalize_path;

pub const TREE_MAX_DEPTH: usize = 12;
pub const TREE_REVEAL_MAX_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub norm_path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub is_image: bool,
    pub is_video: bool,
    pub is_ignored: bool,
    pub depth: usize,
    pub expanded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TreePromptKind {
    #[default]
    None,
    Create,
    Rename,
    DeleteConfirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TreeClipOp {
    #[default]
    None,
    Copy,
    Cut,
}

#[derive(Debug, Clone)]
pub struct TreeState {
    pub root: PathBuf,
    pub visible: bool,
    pub respect_gitignore: bool,
    pub expanded: HashSet<PathBuf>,
    pub entries: Vec<TreeEntry>,
    pub git_status: HashMap<PathBuf, FileGitStatus>,
    pub selected: usize,
    pub scroll: usize,
    pub last_rows: usize,
    pub prompt_kind: TreePromptKind,
    pub prompt_input: String,
    pub clip_op: TreeClipOp,
    pub clip_path: PathBuf,
    pub dir_mtimes: HashMap<PathBuf, i128>,
}

pub fn fs_is_dir_follow(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_dir())
}

#[cfg(unix)]
fn read_dir_mtime_ns(dir: &Path) -> Option<i128> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    Some(i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()))
}

#[cfg(not(unix))]
fn read_dir_mtime_ns(dir: &Path) -> Option<i128> {
    use std::time::UNIX_EPOCH;
    let meta = fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
}

fn should_skip_always(name: &str) -> bool {
    name == ".git" || name == "node_modules"
}

fn list_dir_sorted(dir: &Path, respect_gitignore: bool) -> Vec<(PathBuf, String, bool)> {
    let mut builder = WalkBuilder::new(dir);
    builder
        .hidden(false)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .ignore(respect_gitignore)
        .parents(respect_gitignore)
        .require_git(false)
        .max_depth(Some(1))
        .follow_links(false);

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for res in builder.build() {
        let Ok(entry) = res else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if should_skip_always(&name) {
            continue;
        }
        let path = entry.into_path();
        let is_dir = fs_is_dir_follow(&path);
        if is_dir {
            dirs.push((path, name, true));
        } else {
            files.push((path, name, false));
        }
    }
    dirs.sort_by(|a, b| cmp_ascii_ci(&a.1, &b.1));
    files.sort_by(|a, b| cmp_ascii_ci(&a.1, &b.1));
    dirs.extend(files);
    dirs
}

fn build_dim_matcher(root: &Path, respect_gitignore: bool) -> Option<Gitignore> {
    if respect_gitignore {
        return None;
    }
    let mut builder = GitignoreBuilder::new(root);
    let gi = root.join(".gitignore");
    if gi.is_file() {
        let _ = builder.add(gi);
    }
    if let Ok(repo) = gix::discover(root) {
        let excl = repo.common_dir().join("info").join("exclude");
        if excl.is_file() {
            let _ = builder.add(excl);
        }
        if let Some(workdir) = repo.workdir() {
            let root_gi = workdir.join(".gitignore");
            if root_gi.is_file() && normalize_path(workdir) != normalize_path(root) {
                let _ = builder.add(root_gi);
            }
        }
    }
    builder.build().ok()
}

fn walk_tree_dir(
    t: &TreeState,
    dir: &Path,
    depth: usize,
    parent_ignored: bool,
    dim_matcher: Option<&Gitignore>,
    out: &mut Vec<TreeEntry>,
) {
    if depth > TREE_MAX_DEPTH {
        return;
    }
    let local_gi = if !t.respect_gitignore && !parent_ignored && depth > 0 {
        let p = dir.join(".gitignore");
        if p.is_file() {
            let mut b = GitignoreBuilder::new(dir);
            let _ = b.add(p);
            b.build().ok()
        } else {
            None
        }
    } else {
        None
    };

    for (path, name, is_dir) in list_dir_sorted(dir, t.respect_gitignore) {
        let norm_path = normalize_path(&path);
        let is_image = !is_dir && is_image_path(&path);
        let is_video = !is_dir && is_video_path(&path);
        let is_ignored = if t.respect_gitignore {
            false
        } else if parent_ignored {
            true
        } else {
            let m_root = dim_matcher.is_some_and(|m| m.matched(&path, is_dir).is_ignore());
            let m_local = local_gi
                .as_ref()
                .is_some_and(|m| m.matched(&path, is_dir).is_ignore());
            m_root || m_local
        };
        let expanded = is_dir && (t.expanded.contains(&path) || t.expanded.contains(&norm_path));
        let recurse = expanded.then(|| path.clone());
        out.push(TreeEntry {
            path,
            norm_path,
            name,
            is_dir,
            is_image,
            is_video,
            is_ignored,
            depth,
            expanded,
        });
        if let Some(child_dir) = recurse {
            walk_tree_dir(t, &child_dir, depth + 1, is_ignored, dim_matcher, out);
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_child = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_child)?;
        } else {
            fs::copy(entry.path(), dst_child)?;
        }
    }
    Ok(())
}

impl TreeState {
    pub fn new(root: impl Into<PathBuf>, respect_gitignore: bool) -> Self {
        Self {
            root: normalize_path(&root.into()),
            visible: true,
            respect_gitignore,
            expanded: HashSet::new(),
            entries: Vec::new(),
            git_status: HashMap::new(),
            selected: 0,
            scroll: 0,
            last_rows: 24,
            prompt_kind: TreePromptKind::None,
            prompt_input: String::new(),
            clip_op: TreeClipOp::None,
            clip_path: PathBuf::new(),
            dir_mtimes: HashMap::new(),
        }
    }

    pub fn ensure_selected_visible(&mut self) {
        let vis = self.last_rows.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected - vis + 1;
        }
        let max_scroll = self.entries.len().saturating_sub(vis);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    fn prune_missing_expanded(&mut self) {
        self.expanded.retain(|p| fs_is_dir_follow(p));
    }

    fn record_dir_mtimes(&mut self) {
        self.dir_mtimes.clear();
        if let Some(ns) = read_dir_mtime_ns(&self.root) {
            self.dir_mtimes.insert(self.root.clone(), ns);
        }
        for p in &self.expanded {
            if let Some(ns) = read_dir_mtime_ns(p) {
                self.dir_mtimes.insert(p.clone(), ns);
            }
        }
    }

    pub fn dirs_changed_on_disk(&self) -> bool {
        if self.dir_mtimes.is_empty() {
            return true;
        }
        let root_now = read_dir_mtime_ns(&self.root);
        if self.dir_mtimes.get(&self.root).copied() != root_now {
            return true;
        }
        let expected_len = if self.expanded.contains(&self.root) {
            self.expanded.len()
        } else {
            self.expanded.len() + 1
        };
        if self.dir_mtimes.len() != expected_len {
            return true;
        }
        for p in &self.expanded {
            if self.dir_mtimes.get(p).copied() != read_dir_mtime_ns(p) {
                return true;
            }
        }
        false
    }

    pub fn refresh(&mut self) {
        let prev_path = self.entries.get(self.selected).map(|e| e.path.clone());
        self.prune_missing_expanded();
        let dim_matcher = build_dim_matcher(&self.root, self.respect_gitignore);
        let mut out = Vec::new();
        walk_tree_dir(
            self,
            &self.root,
            0,
            false,
            dim_matcher.as_ref(),
            &mut out,
        );
        self.entries = out;
        self.record_dir_mtimes();
        if self.entries.is_empty() {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        let mut found = false;
        if let Some(prev) = prev_path
            && let Some(idx) = self.entries.iter().position(|e| e.path == prev)
        {
            self.selected = idx;
            found = true;
        }
        if !found && self.selected >= self.entries.len() {
            self.selected = self.entries.len() - 1;
        }
        let vis = self.last_rows.max(1);
        let max_scroll = self.entries.len().saturating_sub(vis);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    pub fn selected_dir(&self) -> PathBuf {
        let Some(e) = self.entries.get(self.selected) else {
            return self.root.clone();
        };
        if e.is_dir {
            return e.path.clone();
        }
        e.path
            .parent()
            .map_or_else(|| self.root.clone(), Path::to_path_buf)
    }

    pub fn reveal_path(&mut self, path: &Path) {
        let norm_root = normalize_path(&self.root);
        let norm_path = normalize_path(path);
        if norm_path.strip_prefix(&norm_root).is_err() || norm_path == norm_root {
            return;
        }
        let mut cur = norm_path.clone();
        let mut expanded_any = false;
        for _ in 0..TREE_REVEAL_MAX_DEPTH {
            let Some(parent) = cur.parent() else {
                break;
            };
            let norm_p = normalize_path(parent);
            if norm_p == norm_root || norm_p == cur || norm_p.as_os_str().is_empty() {
                break;
            }
            if self.expanded.insert(norm_p.clone()) {
                expanded_any = true;
            }
            cur = norm_p;
        }
        if expanded_any {
            self.refresh();
        }
        if let Some(idx) = self.entries.iter().position(|e| e.norm_path == norm_path) {
            self.selected = idx;
            self.ensure_selected_visible();
        }
    }

    pub fn toggle_expand(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx).cloned() else {
            return;
        };
        if !entry.is_dir {
            return;
        }
        if self.expanded.contains(&entry.path) || self.expanded.contains(&entry.norm_path) {
            self.expanded.remove(&entry.path);
            self.expanded.remove(&entry.norm_path);
        } else {
            self.expanded.insert(entry.norm_path);
        }
        self.refresh();
    }

    pub fn collapse_or_parent(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if entry.is_dir && entry.expanded {
            self.expanded.remove(&entry.path);
            self.expanded.remove(&entry.norm_path);
            self.refresh();
            return;
        }
        if let Some(parent) = entry.norm_path.parent() {
            let norm_p = normalize_path(parent);
            if let Some(idx) = self.entries.iter().position(|e| e.norm_path == norm_p) {
                self.selected = idx;
                self.ensure_selected_visible();
            }
        }
    }

    pub fn create(&mut self, rel_name: &str) -> Result<PathBuf, String> {
        let cleaned = rel_name.trim();
        if cleaned.is_empty() {
            return Err("Empty name".to_owned());
        }
        let base = self.selected_dir();
        let is_dir = cleaned.ends_with('/');
        let trimmed = cleaned.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err("Empty name".to_owned());
        }
        let target = base.join(trimmed);
        if is_dir {
            fs::create_dir_all(&target)
                .map_err(|err| format!("Failed to create directory: {err}"))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("Failed to create parent directory: {err}"))?;
            }
            write_atomic(&target, &[]).map_err(|err| format!("Failed to create file: {err}"))?;
        }
        let norm_base = normalize_path(&base);
        if norm_base != normalize_path(&self.root) {
            self.expanded.insert(norm_base);
        }
        self.refresh();
        Ok(normalize_path(&target))
    }

    pub fn rename_selected(&mut self, new_name: &str) -> Result<PathBuf, String> {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return Err("Nothing selected".to_owned());
        };
        let cleaned = new_name.trim();
        if cleaned.is_empty() {
            return Err("Empty name".to_owned());
        }
        let parent = entry.path.parent().unwrap_or(&self.root);
        let dst = parent.join(cleaned);
        fs::rename(&entry.path, &dst).map_err(|err| format!("Rename failed: {err}"))?;
        self.refresh();
        Ok(normalize_path(&dst))
    }

    pub fn delete_selected(&mut self) -> Result<PathBuf, String> {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return Err("Nothing selected".to_owned());
        };
        if entry.is_dir {
            fs::remove_dir_all(&entry.path).map_err(|err| format!("Delete failed: {err}"))?;
        } else {
            fs::remove_file(&entry.path).map_err(|err| format!("Delete failed: {err}"))?;
        }
        self.refresh();
        Ok(entry.norm_path)
    }

    pub fn copy_selected(&mut self) -> bool {
        let Some(entry) = self.entries.get(self.selected) else {
            return false;
        };
        self.clip_op = TreeClipOp::Copy;
        self.clip_path = entry.path.clone();
        true
    }

    pub fn cut_selected(&mut self) -> bool {
        let Some(entry) = self.entries.get(self.selected) else {
            return false;
        };
        self.clip_op = TreeClipOp::Cut;
        self.clip_path = entry.path.clone();
        true
    }

    pub fn paste(&mut self) -> Result<PathBuf, String> {
        if self.clip_op == TreeClipOp::None || self.clip_path.as_os_str().is_empty() {
            return Err("Tree clipboard empty".to_owned());
        }
        let base = self.selected_dir();
        let Some(fname) = self.clip_path.file_name() else {
            return Err("Invalid source path".to_owned());
        };
        let dst = base.join(fname);
        if normalize_path(&dst) == normalize_path(&self.clip_path) {
            return Err("Source and destination match".to_owned());
        }
        match self.clip_op {
            TreeClipOp::Cut => {
                fs::rename(&self.clip_path, &dst).map_err(|err| format!("Move failed: {err}"))?;
                self.clip_op = TreeClipOp::None;
                self.clip_path.clear();
            }
            TreeClipOp::Copy => {
                if fs_is_dir_follow(&self.clip_path) {
                    copy_dir_recursive(&self.clip_path, &dst)
                        .map_err(|err| format!("Copy failed: {err}"))?;
                } else {
                    fs::copy(&self.clip_path, &dst)
                        .map_err(|err| format!("Copy failed: {err}"))?;
                }
            }
            TreeClipOp::None => return Err("Tree clipboard empty".to_owned()),
        }
        let norm_base = normalize_path(&base);
        if norm_base != normalize_path(&self.root) {
            self.expanded.insert(norm_base);
        }
        self.refresh();
        Ok(normalize_path(&dst))
    }

    pub fn set_root(&mut self, next_root: impl Into<PathBuf>) {
        self.root = normalize_path(&next_root.into());
        self.expanded.clear();
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }
}
