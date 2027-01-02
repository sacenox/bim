use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gix::bstr::{BString, ByteSlice};
use gix::diff::index::Change as TreeIndexChange;
use gix::status::{Item as StatusItem, UntrackedFiles, index_worktree};
use imara_diff::{Algorithm, Diff, InternedInput};
use rim_text::{Buffer, DiskStamp, read_disk_stamp};

use crate::workspace::normalize_path;

pub const GIT_DIFF_MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileGitStatus {
    #[default]
    None,
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitRefreshState {
    #[default]
    Idle,
    Dirty,
    Force,
    RetryWait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GitMark {
    #[default]
    None,
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GitCounts {
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitDiffResult {
    pub marks: Vec<GitMark>,
    pub counts: GitCounts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GitMetaStamp {
    pub head: Option<DiskStamp>,
    pub index: Option<DiskStamp>,
    pub ref_stamp: Option<DiskStamp>,
    pub packed_refs: Option<DiskStamp>,
}

#[derive(Debug, Clone)]
pub enum CachedHeadBlob {
    Untracked,
    Blob(Vec<u8>),
}

#[derive(Default)]
pub struct GitCache {
    pub root_dir: PathBuf,
    pub repo_checked: bool,
    pub has_repo: bool,
    pub repo_root: PathBuf,
    pub resolved_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub head_path: PathBuf,
    pub index_path: PathBuf,
    pub head_loaded: bool,
    pub head_tree_id: Option<gix::ObjectId>,
    pub meta_stamp: GitMetaStamp,
    pub head_blobs: HashMap<PathBuf, CachedHeadBlob>,
}

fn split_lines_lossy(bytes: &[u8]) -> Vec<String> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(bytes);
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    if bytes.ends_with(b"\n") {
        lines.pop();
    }
    lines
}

pub fn compute_diff_hunks(before: &str, after: &str) -> Vec<DiffHunk> {
    let input = InternedInput::new(before, after);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let old_lines = split_lines_lossy(before.as_bytes());
    let new_lines = split_lines_lossy(after.as_bytes());
    let mut out = Vec::new();
    for hunk in diff.hunks() {
        let os = hunk.before.start as usize;
        let oe = (hunk.before.end as usize).min(old_lines.len());
        let ns = hunk.after.start as usize;
        let ne = (hunk.after.end as usize).min(new_lines.len());
        out.push(DiffHunk {
            old_start: os,
            old_count: oe.saturating_sub(os),
            new_start: ns,
            new_count: ne.saturating_sub(ns),
            old_lines: old_lines[os.min(old_lines.len())..oe].to_vec(),
            new_lines: new_lines[ns.min(new_lines.len())..ne].to_vec(),
        });
    }
    out
}

pub fn compute_git_marks_from_blobs(
    head_bytes: &[u8],
    cur_bytes: &[u8],
    line_count: usize,
) -> GitDiffResult {
    let mut marks = vec![GitMark::None; line_count];
    let mut counts = GitCounts::default();
    if head_bytes == cur_bytes {
        return GitDiffResult { marks, counts };
    }
    let before = String::from_utf8_lossy(head_bytes);
    let after = String::from_utf8_lossy(cur_bytes);
    let input = InternedInput::new(before.as_ref(), after.as_ref());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    for hunk in diff.hunks() {
        let old_len = (hunk.before.end - hunk.before.start) as usize;
        let new_start = hunk.after.start as usize;
        let new_len = (hunk.after.end - hunk.after.start) as usize;
        if old_len == 0 && new_len > 0 {
            counts.added += new_len;
            let end = new_start.saturating_add(new_len).min(line_count);
            for mark in &mut marks[new_start.min(line_count)..end] {
                *mark = GitMark::Added;
            }
        } else if new_len == 0 && old_len > 0 {
            counts.deleted += old_len;
            if line_count > 0 {
                let anchor = new_start.saturating_sub(1).min(line_count - 1);
                if marks[anchor] == GitMark::None {
                    marks[anchor] = GitMark::Deleted;
                }
            }
        } else if old_len > 0 && new_len > 0 {
            let shared = old_len.min(new_len);
            counts.modified += shared;
            if new_len > old_len {
                counts.added += new_len - old_len;
            } else if old_len > new_len {
                counts.deleted += old_len - new_len;
            }
            for i in 0..new_len {
                let line = new_start + i;
                if line >= line_count {
                    break;
                }
                marks[line] = if i < shared {
                    GitMark::Modified
                } else {
                    GitMark::Added
                };
            }
        }
    }

    GitDiffResult { marks, counts }
}

fn is_worktree_ref(ref_rel: &str) -> bool {
    ref_rel == "HEAD"
        || ref_rel.starts_with("refs/bisect/")
        || ref_rel.starts_with("refs/worktree/")
        || ref_rel.starts_with("refs/rewritten/")
}

fn open_repo_at(path: &Path) -> Option<gix::Repository> {
    gix::open(path).ok()
}

fn discover_repo(dir: &Path) -> Option<gix::Repository> {
    gix::discover(dir).ok()
}

fn resolve_repo_paths(repo: &gix::Repository) -> Option<(PathBuf, PathBuf, PathBuf, PathBuf)> {
    let workdir = repo.workdir()?.to_path_buf();
    let resolved = std::fs::canonicalize(&workdir).unwrap_or_else(|_| workdir.clone());
    let git_dir = repo.git_dir().to_path_buf();
    let common_dir = repo.common_dir().to_path_buf();
    Some((workdir, normalize_path(&resolved), git_dir, common_dir))
}

fn read_head_blob_from_repo(
    repo: &gix::Repository,
    tree_id: gix::ObjectId,
    rel: &Path,
) -> Option<Vec<u8>> {
    let tree = repo.find_tree(tree_id).ok()?;
    let rel_str = rel.to_string_lossy();
    let entry = tree.lookup_entry_by_path(rel_str.as_ref()).ok()??;
    let obj = entry.object().ok()?;
    if obj.kind != gix::object::Kind::Blob {
        return None;
    }
    Some(obj.data.clone())
}

fn rel_path_within(root: &Path, target: &Path) -> Option<PathBuf> {
    let norm_root = normalize_path(root);
    let norm_target = normalize_path(target);
    let rel = norm_target.strip_prefix(&norm_root).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(rel.to_path_buf())
}

fn merge_status_priority(prev: FileGitStatus, next: FileGitStatus) -> FileGitStatus {
    match (prev, next) {
        (FileGitStatus::None, s) => s,
        (s, FileGitStatus::None) => s,
        (FileGitStatus::Deleted, _) | (_, FileGitStatus::Deleted) => FileGitStatus::Deleted,
        (FileGitStatus::Modified, _) | (_, FileGitStatus::Modified) => FileGitStatus::Modified,
        (FileGitStatus::Added, FileGitStatus::Added) => FileGitStatus::Added,
    }
}

fn git_diff_external_bytes(file_path: &Path, cur_bytes: &[u8], line_count: usize) -> GitDiffResult {
    let empty = GitDiffResult::default();
    let parent = file_path.parent().unwrap_or_else(|| Path::new("."));
    let Some(repo) = discover_repo(parent) else {
        return empty;
    };
    let Some((_, resolved_root, _, _)) = resolve_repo_paths(&repo) else {
        return empty;
    };
    let resolved_file =
        std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    let Some(rel) = rel_path_within(&resolved_root, &resolved_file) else {
        return empty;
    };
    let Ok(tree_id) = repo.head_tree_id() else {
        return GitDiffResult {
            marks: vec![GitMark::Added; line_count],
            counts: GitCounts {
                added: line_count,
                modified: 0,
                deleted: 0,
            },
        };
    };
    let Some(head_blob) = read_head_blob_from_repo(&repo, tree_id.detach(), &rel) else {
        return GitDiffResult {
            marks: vec![GitMark::Added; line_count],
            counts: GitCounts {
                added: line_count,
                modified: 0,
                deleted: 0,
            },
        };
    };
    compute_git_marks_from_blobs(&head_blob, cur_bytes, line_count)
}

impl GitCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate_head(&mut self) {
        self.head_tree_id = None;
        self.head_loaded = false;
        self.head_blobs.clear();
    }

    pub fn ensure_repo(&mut self, dir: &Path) {
        let norm_dir = normalize_path(dir);
        if self.repo_checked && self.root_dir == norm_dir {
            if self.has_repo {
                if read_disk_stamp(&self.head_path).is_some() {
                    return;
                }
            } else if !norm_dir.join(".git").exists() {
                return;
            }
        }
        self.root_dir = norm_dir.clone();
        self.repo_checked = true;
        self.has_repo = false;
        self.repo_root.clear();
        self.resolved_root.clear();
        self.git_dir.clear();
        self.common_dir.clear();
        self.head_path.clear();
        self.index_path.clear();
        self.invalidate_head();

        if let Some(repo) = discover_repo(&norm_dir)
            && let Some((workdir, resolved_root, git_dir, common_dir)) = resolve_repo_paths(&repo)
        {
            self.head_path = git_dir.join("HEAD");
            self.index_path = git_dir.join("index");
            self.repo_root = workdir;
            self.resolved_root = resolved_root;
            self.git_dir = git_dir;
            self.common_dir = common_dir;
            self.has_repo = true;
        }
    }

    pub fn recheck_repo(&mut self) {
        if !self.has_repo {
            self.repo_checked = false;
        }
    }

    pub fn read_meta_stamp(&mut self, dir: &Path) -> GitMetaStamp {
        self.ensure_repo(dir);
        if !self.has_repo {
            return GitMetaStamp::default();
        }
        let ref_stamp = std::fs::read_to_string(&self.head_path)
            .ok()
            .and_then(|raw| {
                let trimmed = raw.trim();
                let rest = trimmed.strip_prefix("ref:")?.trim();
                if rest.is_empty() {
                    return None;
                }
                let base = if is_worktree_ref(rest) {
                    &self.git_dir
                } else {
                    &self.common_dir
                };
                read_disk_stamp(&base.join(rest))
            });
        let packed_path = self.common_dir.join("packed-refs");
        GitMetaStamp {
            head: read_disk_stamp(&self.head_path),
            index: read_disk_stamp(&self.index_path),
            ref_stamp,
            packed_refs: read_disk_stamp(&packed_path),
        }
    }

    pub fn sync_meta(&mut self, dir: &Path) -> bool {
        let next = self.read_meta_stamp(dir);
        if next != self.meta_stamp {
            self.meta_stamp = next;
            self.invalidate_head();
            return true;
        }
        false
    }

    fn ensure_head_tree(&mut self, dir: &Path) -> Option<gix::Repository> {
        self.ensure_repo(dir);
        if !self.has_repo {
            return None;
        }
        let repo = open_repo_at(&self.repo_root)?;
        if !self.head_loaded {
            self.head_loaded = true;
            self.head_tree_id = repo.head_tree_id().ok().map(gix::Id::detach);
        }
        Some(repo)
    }

    pub fn branch(&mut self, dir: &Path) -> Option<String> {
        self.ensure_repo(dir);
        if !self.has_repo {
            return None;
        }
        let repo = open_repo_at(&self.repo_root)?;
        if let Ok(Some(name)) = repo.head_name() {
            return Some(name.shorten().to_str_lossy().into_owned());
        }
        if let Ok(id) = repo.head_id() {
            let hex = id.to_hex().to_string();
            return Some(hex.chars().take(7).collect());
        }
        None
    }

    pub fn worktree_statuses(&mut self, dir: &Path) -> Option<HashMap<PathBuf, FileGitStatus>> {
        self.ensure_repo(dir);
        if !self.has_repo {
            return Some(HashMap::new());
        }
        let repo = open_repo_at(&self.repo_root)?;
        let iter = repo
            .status(gix::progress::Discard)
            .ok()?
            .untracked_files(UntrackedFiles::Files)
            .into_iter(Vec::<BString>::new())
            .ok()?;

        let mut out: HashMap<PathBuf, FileGitStatus> = HashMap::new();
        for item_res in iter {
            let item = item_res.ok()?;
            match item {
                StatusItem::IndexWorktree(iw) => match iw {
                    index_worktree::Item::Modification {
                        rela_path, status, ..
                    } => {
                        let st = match status {
                            gix::status::plumbing::index_as_worktree::EntryStatus::Change(
                                gix::status::plumbing::index_as_worktree::Change::Removed,
                            ) => FileGitStatus::Deleted,
                            _ => FileGitStatus::Modified,
                        };
                        let rel = rela_path.to_str_lossy();
                        let full = normalize_path(&self.resolved_root.join(rel.as_ref()));
                        out.entry(full)
                            .and_modify(|prev| *prev = merge_status_priority(*prev, st))
                            .or_insert(st);
                    }
                    index_worktree::Item::DirectoryContents { entry, .. } => {
                        if matches!(
                            entry.status,
                            gix::dir::entry::Status::Untracked
                        ) {
                            let rel = entry.rela_path.to_str_lossy();
                            let full = normalize_path(&self.resolved_root.join(rel.as_ref()));
                            out.entry(full)
                                .and_modify(|prev| {
                                    *prev = merge_status_priority(*prev, FileGitStatus::Added);
                                })
                                .or_insert(FileGitStatus::Added);
                        }
                    }
                    index_worktree::Item::Rewrite {
                        dirwalk_entry, ..
                    } => {
                        let rel = dirwalk_entry.rela_path.to_str_lossy();
                        let full = normalize_path(&self.resolved_root.join(rel.as_ref()));
                        out.entry(full)
                            .and_modify(|prev| {
                                *prev = merge_status_priority(*prev, FileGitStatus::Modified);
                            })
                            .or_insert(FileGitStatus::Modified);
                    }
                },
                StatusItem::TreeIndex(change) => {
                    let (rela, st) = match change {
                        TreeIndexChange::Addition { location, .. } => {
                            (location, FileGitStatus::Added)
                        }
                        TreeIndexChange::Deletion { location, .. } => {
                            (location, FileGitStatus::Deleted)
                        }
                        TreeIndexChange::Modification { location, .. } => {
                            (location, FileGitStatus::Modified)
                        }
                        TreeIndexChange::Rewrite { location, .. } => {
                            (location, FileGitStatus::Modified)
                        }
                    };
                    let rel = rela.to_str_lossy();
                    let full = normalize_path(&self.resolved_root.join(rel.as_ref()));
                    out.entry(full)
                        .and_modify(|prev| *prev = merge_status_priority(*prev, st))
                        .or_insert(st);
                }
            }
        }
        Some(out)
    }

    pub fn diff_bytes_cached(
        &mut self,
        dir: &Path,
        file_path: &Path,
        cur_bytes: &[u8],
        line_count: usize,
    ) -> GitDiffResult {
        if cur_bytes.len() > GIT_DIFF_MAX_BYTES {
            return GitDiffResult::default();
        }
        let repo_opt = self.ensure_head_tree(dir);
        let norm_key = normalize_path(file_path);
        if let Some(cached) = self.head_blobs.get(&norm_key) {
            return match cached {
                CachedHeadBlob::Untracked => GitDiffResult {
                    marks: vec![GitMark::Added; line_count],
                    counts: GitCounts {
                        added: line_count,
                        modified: 0,
                        deleted: 0,
                    },
                },
                CachedHeadBlob::Blob(bytes) => {
                    compute_git_marks_from_blobs(bytes, cur_bytes, line_count)
                }
            };
        }

        let (Some(repo), Some(tree_id)) = (repo_opt, self.head_tree_id) else {
            return git_diff_external_bytes(file_path, cur_bytes, line_count);
        };
        let resolved_file =
            std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        let Some(rel) = rel_path_within(&self.resolved_root, &resolved_file) else {
            return git_diff_external_bytes(file_path, cur_bytes, line_count);
        };
        let Some(head_blob) = read_head_blob_from_repo(&repo, tree_id, &rel) else {
            self.head_blobs.insert(norm_key, CachedHeadBlob::Untracked);
            return GitDiffResult {
                marks: vec![GitMark::Added; line_count],
                counts: GitCounts {
                    added: line_count,
                    modified: 0,
                    deleted: 0,
                },
            };
        };
        let res = compute_git_marks_from_blobs(&head_blob, cur_bytes, line_count);
        self.head_blobs
            .insert(norm_key, CachedHeadBlob::Blob(head_blob));
        res
    }

    pub fn diff_buffer_cached(&mut self, dir: &Path, buf: &Buffer) -> GitDiffResult {
        if buf.byte_len() as usize > GIT_DIFF_MAX_BYTES {
            return GitDiffResult::default();
        }
        let Some(file_path) = buf.path.as_deref() else {
            return GitDiffResult::default();
        };
        let line_count = buf.line_count();
        let text = buf.to_text_cached();
        self.diff_bytes_cached(dir, file_path, text.as_bytes(), line_count)
    }
}

pub fn git_worktree_statuses(dir: &Path) -> HashMap<PathBuf, FileGitStatus> {
    let mut cache = GitCache::new();
    cache.worktree_statuses(dir).unwrap_or_default()
}
