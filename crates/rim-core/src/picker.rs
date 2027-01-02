use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering as AtomicOrdering};

use ignore::WalkBuilder;
use memchr::memmem;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use rim_text::buffer::cmp_ascii_ci;
use rim_text::{Buffer, BufferId, is_image_path, is_smart_case_sensitive, is_video_path};

use crate::workspace::{Split, SplitContent, normalize_path};

pub const PICKER_MAX_FILES: usize = 200;
pub const PICKER_MAX_GREP: usize = 150;
pub const PICKER_COLLECT_CAP: usize = 10_000;
pub const PICKER_MAX_VISITED: usize = 65_536;
pub const PICKER_GREP_FILE_MAX_BYTES: u64 = 524_288;
pub const PICKER_GREP_PREVIEW_MAX_BYTES: usize = 96;

pub const PICKER_HEAVY_DIRS: [&str; 14] = [
    ".cache",
    ".local",
    ".cargo",
    ".npm",
    ".gradle",
    ".android",
    ".mozilla",
    ".steam",
    ".nv",
    ".venv",
    "__pycache__",
    "target",
    ".meh",
    ".rustup",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerKind {
    #[default]
    FindFiles,
    LiveGrep,
    OpenBuffers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PickerJobState {
    #[default]
    Idle,
    Queued,
    Running,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PickerFilesCache {
    #[default]
    Empty,
    Ready {
        root: PathBuf,
        respect_gitignore: bool,
        skip_heavy_dirs: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PickerCollectOpts {
    pub respect_gitignore: bool,
    pub skip_heavy_dirs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerFile {
    pub path: PathBuf,
    pub rel: String,
    pub is_image: bool,
    pub is_video: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    pub label: String,
    pub detail: String,
    pub path: PathBuf,
    pub line: usize,
    pub buffer_id: Option<BufferId>,
    pub is_preview: bool,
    pub score: i64,
    pub positions: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct PickerState {
    pub kind: PickerKind,
    pub query: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub scroll: usize,
    pub all_files: Vec<PickerFile>,
    pub files_cache: PickerFilesCache,
    pub files_gen: u64,
    pub files_job: PickerJobState,
    pub grep_gen: u64,
    pub grep_job: PickerJobState,
}

fn is_heavy_dir_name(name: &str) -> bool {
    PICKER_HEAVY_DIRS.contains(&name)
}

fn picker_should_skip_dir_name(name: &str, skip_heavy_dirs: bool) -> bool {
    if name == ".git" || name == "node_modules" {
        return true;
    }
    skip_heavy_dirs && is_heavy_dir_name(name)
}

pub fn picker_collect_files(
    root: &Path,
    opts: PickerCollectOpts,
    latest_gen: &AtomicU64,
    my_gen: u64,
) -> Vec<PickerFile> {
    let norm_root = normalize_path(root);
    let max_depth = if opts.skip_heavy_dirs { 12 } else { 64 };
    let skip_heavy = opts.skip_heavy_dirs;
    let mut builder = WalkBuilder::new(&norm_root);
    builder
        .hidden(false)
        .git_ignore(opts.respect_gitignore)
        .git_global(opts.respect_gitignore)
        .git_exclude(opts.respect_gitignore)
        .ignore(opts.respect_gitignore)
        .parents(opts.respect_gitignore)
        .require_git(false)
        .max_depth(Some(max_depth))
        .follow_links(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir())
                && let Some(name) = entry.file_name().to_str()
                && picker_should_skip_dir_name(name, skip_heavy)
            {
                return false;
            }
            true
        });

    let mut files = Vec::new();
    let mut visited = 0usize;
    for res in builder.build() {
        if (visited & 63) == 0 && latest_gen.load(AtomicOrdering::Acquire) != my_gen {
            return Vec::new();
        }
        let Ok(entry) = res else {
            continue;
        };
        visited += 1;
        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            let path = normalize_path(entry.path());
            let rel = path
                .strip_prefix(&norm_root)
                .map_or_else(
                    |_| path.to_string_lossy().into_owned(),
                    |r| r.to_string_lossy().into_owned(),
                );
            if !rel.is_empty() {
                let is_image = is_image_path(&path);
                let is_video = is_video_path(&path);
                files.push(PickerFile {
                    path,
                    rel,
                    is_image,
                    is_video,
                });
                if files.len() >= PICKER_COLLECT_CAP {
                    break;
                }
            }
        }
        if visited >= PICKER_MAX_VISITED {
            break;
        }
    }
    if latest_gen.load(AtomicOrdering::Acquire) != my_gen {
        return Vec::new();
    }
    files.sort_by(|a, b| cmp_ascii_ci(&a.rel, &b.rel));
    files
}

fn cmp_picker_item_desc(a: &PickerItem, b: &PickerItem) -> Ordering {
    b.score
        .cmp(&a.score)
        .then_with(|| a.label.len().cmp(&b.label.len()))
        .then_with(|| cmp_ascii_ci(&a.label, &b.label))
}

pub fn fuzzy_match_score(
    matcher: &mut Matcher,
    pattern: &Pattern,
    haystack: &str,
    char_buf: &mut Vec<char>,
    indices: &mut Vec<u32>,
) -> Option<u32> {
    char_buf.clear();
    indices.clear();
    let utf32 = Utf32Str::new(haystack, char_buf);
    pattern.indices(utf32, matcher, indices)
}

pub fn picker_filter_files(files: &[PickerFile], query: &str) -> Vec<PickerItem> {
    if query.is_empty() {
        return files
            .iter()
            .take(PICKER_MAX_FILES)
            .map(|f| PickerItem {
                label: f.rel.clone(),
                detail: String::new(),
                path: f.path.clone(),
                line: 0,
                buffer_id: None,
                is_preview: false,
                score: 0,
                positions: Vec::new(),
            })
            .collect();
    }
    let mut matcher = Matcher::new(NucleoConfig::DEFAULT.match_paths());
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut char_buf = Vec::new();
    let mut raw_idx = Vec::new();
    let mut matched = Vec::new();
    for f in files {
        if let Some(score) =
            fuzzy_match_score(&mut matcher, &pattern, &f.rel, &mut char_buf, &mut raw_idx)
        {
            raw_idx.sort_unstable();
            raw_idx.dedup();
            matched.push(PickerItem {
                label: f.rel.clone(),
                detail: String::new(),
                path: f.path.clone(),
                line: 0,
                buffer_id: None,
                is_preview: false,
                score: i64::from(score),
                positions: raw_idx.iter().map(|&i| i as usize).collect(),
            });
        }
    }
    matched.sort_by(cmp_picker_item_desc);
    matched.truncate(PICKER_MAX_FILES);
    matched
}

fn find_bytes_ci(hay: &[u8], pat_lower: &[u8], from: usize) -> Option<usize> {
    let plen = pat_lower.len();
    if plen == 0 || from + plen > hay.len() {
        return None;
    }
    let first = pat_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let mut i = from;
    let limit = hay.len() - plen + 1;
    while i < limit {
        let rel = if first.is_ascii_lowercase() {
            memchr::memchr2(first, first_upper, &hay[i..limit])?
        } else {
            memchr::memchr(first, &hay[i..limit])?
        };
        let pos = i + rel;
        let mut ok = true;
        for j in 1..plen {
            let pj = pat_lower[j];
            let hj = hay[pos + j];
            if pj.is_ascii_lowercase() {
                if (hj | 0x20) != pj {
                    ok = false;
                    break;
                }
            } else if hj != pj {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

fn clip_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut cut = max_bytes;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    trimmed[..cut].to_owned()
}

fn grep_single_file(
    file: &PickerFile,
    pat_bytes: &[u8],
    sensitive: bool,
    finder: Option<&memmem::Finder<'_>>,
    budget: usize,
    out: &mut Vec<PickerItem>,
) {
    if budget == 0 || file.is_image || file.is_video {
        return;
    }
    let Ok(meta) = fs::metadata(&file.path) else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > PICKER_GREP_FILE_MAX_BYTES {
        return;
    }
    let Ok(raw) = fs::read(&file.path) else {
        return;
    };
    let first_hit = if sensitive {
        finder.and_then(|f| f.find(&raw))
    } else {
        find_bytes_ci(&raw, pat_bytes, 0)
    };
    let Some(mut hit) = first_hit else {
        return;
    };
    let Ok(text) = std::str::from_utf8(&raw) else {
        return;
    };
    let bytes = text.as_bytes();
    let mut line_idx = memchr::memchr_iter(b'\n', &bytes[..hit]).count();
    let mut prev_pos = hit;
    let mut last_reported_line = usize::MAX;
    loop {
        if out.len() >= budget {
            break;
        }
        if hit > prev_pos {
            line_idx += memchr::memchr_iter(b'\n', &bytes[prev_pos..hit]).count();
        }
        prev_pos = hit;
        let line_start = memchr::memrchr(b'\n', &bytes[..hit]).map_or(0, |nl| nl + 1);
        let line_end = memchr::memchr(b'\n', &bytes[hit..]).map_or(bytes.len(), |nl| hit + nl);
        if line_idx != last_reported_line {
            last_reported_line = line_idx;
            let raw_line = text[line_start..line_end]
                .strip_suffix('\r')
                .unwrap_or(&text[line_start..line_end]);
            let preview = clip_utf8_bytes(raw_line, PICKER_GREP_PREVIEW_MAX_BYTES);
            out.push(PickerItem {
                label: format!("{}:{}", file.rel, line_idx + 1),
                detail: preview,
                path: file.path.clone(),
                line: line_idx,
                buffer_id: None,
                is_preview: false,
                score: 0,
                positions: Vec::new(),
            });
        }
        let next_start = line_end.saturating_add(1);
        if next_start >= bytes.len() {
            break;
        }
        let next_hit = if sensitive {
            finder
                .and_then(|f| f.find(&bytes[next_start..]))
                .map(|r| next_start + r)
        } else {
            find_bytes_ci(bytes, pat_bytes, next_start)
        };
        match next_hit {
            Some(pos) => hit = pos,
            None => break,
        }
    }
}

pub fn picker_live_grep(
    files: &[PickerFile],
    query: &str,
    latest_gen: &AtomicU64,
    my_gen: u64,
) -> Vec<PickerItem> {
    if query.is_empty() || files.is_empty() {
        return Vec::new();
    }
    let sensitive = is_smart_case_sensitive(query);
    let pat_owned;
    let pat_bytes = if sensitive {
        query.as_bytes()
    } else {
        pat_owned = query.to_ascii_lowercase();
        pat_owned.as_bytes()
    };
    let n = files.len();
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
        .min(n.max(1));
    let next_idx = AtomicUsize::new(0);
    let found_count = AtomicUsize::new(0);
    let batch_sz = 16usize;

    let per_worker: Vec<Vec<(usize, Vec<PickerItem>)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let finder = sensitive.then(|| memmem::Finder::new(pat_bytes));
                let mut local = Vec::new();
                loop {
                    if found_count.load(AtomicOrdering::Relaxed) >= PICKER_MAX_GREP
                        || latest_gen.load(AtomicOrdering::Acquire) != my_gen
                    {
                        break;
                    }
                    let start = next_idx.fetch_add(batch_sz, AtomicOrdering::Relaxed);
                    if start >= n {
                        break;
                    }
                    let end = (start + batch_sz).min(n);
                    for (fi, file) in files.iter().enumerate().take(end).skip(start) {
                        let so_far = found_count.load(AtomicOrdering::Relaxed);
                        if so_far >= PICKER_MAX_GREP
                            || latest_gen.load(AtomicOrdering::Acquire) != my_gen
                        {
                            break;
                        }
                        let mut file_out = Vec::new();
                        grep_single_file(
                            file,
                            pat_bytes,
                            sensitive,
                            finder.as_ref(),
                            PICKER_MAX_GREP - so_far,
                            &mut file_out,
                        );
                        if !file_out.is_empty() {
                            found_count.fetch_add(file_out.len(), AtomicOrdering::Relaxed);
                            local.push((fi, file_out));
                        }
                    }
                }
                local
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    });

    if latest_gen.load(AtomicOrdering::Acquire) != my_gen {
        return Vec::new();
    }
    let mut merged: Vec<(usize, Vec<PickerItem>)> = per_worker.into_iter().flatten().collect();
    merged.sort_by_key(|(fi, _)| *fi);
    let mut out = Vec::new();
    for (_, items) in merged {
        for item in items {
            if out.len() >= PICKER_MAX_GREP {
                return out;
            }
            out.push(item);
        }
    }
    out
}

pub fn buffer_display_name(buf: &Buffer, cwd: &Path) -> String {
    let Some(path) = buf.path.as_deref() else {
        return "[No Name]".to_owned();
    };
    let norm_cwd = normalize_path(cwd);
    let norm_p = normalize_path(path);
    if let Ok(rel) = norm_p.strip_prefix(&norm_cwd)
        && !rel.as_os_str().is_empty()
    {
        return rel.to_string_lossy().into_owned();
    }
    norm_p.to_string_lossy().into_owned()
}

impl PickerState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_files_items(&mut self) {
        self.items = picker_filter_files(&self.all_files, &self.query);
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn update_buffers(&mut self, buffers: &[Buffer], splits: &[Split], cwd: &Path) {
        let mut out = Vec::new();
        let mut matcher = Matcher::new(NucleoConfig::DEFAULT.match_paths());
        let pattern = (!self.query.is_empty())
            .then(|| Pattern::parse(&self.query, CaseMatching::Smart, Normalization::Smart));
        let mut char_buf = Vec::new();
        let mut raw_idx = Vec::new();

        for buf in buffers {
            let name = buffer_display_name(buf, cwd);
            let detail = if buf.modified() {
                format!("[+] {}", buf.filetype.as_str())
            } else {
                buf.filetype.as_str().to_owned()
            };
            let path = buf.path.clone().unwrap_or_default();
            match &pattern {
                None => out.push(PickerItem {
                    label: name,
                    detail,
                    path,
                    line: 0,
                    buffer_id: Some(buf.id),
                    is_preview: false,
                    score: 0,
                    positions: Vec::new(),
                }),
                Some(pat) => {
                    if let Some(score) =
                        fuzzy_match_score(&mut matcher, pat, &name, &mut char_buf, &mut raw_idx)
                    {
                        raw_idx.sort_unstable();
                        raw_idx.dedup();
                        out.push(PickerItem {
                            label: name,
                            detail,
                            path,
                            line: 0,
                            buffer_id: Some(buf.id),
                            is_preview: false,
                            score: i64::from(score),
                            positions: raw_idx.iter().map(|&i| i as usize).collect(),
                        });
                    }
                }
            }
        }

        let mut seen_previews = HashSet::new();
        for sp in splits {
            let SplitContent::MarkdownPreview { source_buffer_id } = sp.content else {
                continue;
            };
            if !seen_previews.insert(source_buffer_id) {
                continue;
            }
            let Some(buf) = buffers.iter().find(|b| b.id == source_buffer_id) else {
                continue;
            };
            let base = buffer_display_name(buf, cwd);
            let label = format!("{base} [Preview]");
            let path = buf.path.clone().unwrap_or_default();
            match &pattern {
                None => out.push(PickerItem {
                    label,
                    detail: "markdown preview".to_owned(),
                    path,
                    line: 0,
                    buffer_id: Some(source_buffer_id),
                    is_preview: true,
                    score: 0,
                    positions: Vec::new(),
                }),
                Some(pat) => {
                    if let Some(score) =
                        fuzzy_match_score(&mut matcher, pat, &label, &mut char_buf, &mut raw_idx)
                    {
                        raw_idx.sort_unstable();
                        raw_idx.dedup();
                        out.push(PickerItem {
                            label,
                            detail: "markdown preview".to_owned(),
                            path,
                            line: 0,
                            buffer_id: Some(source_buffer_id),
                            is_preview: true,
                            score: i64::from(score),
                            positions: raw_idx.iter().map(|&i| i as usize).collect(),
                        });
                    }
                }
            }
        }

        if pattern.is_some() {
            out.sort_by(cmp_picker_item_desc);
        }
        self.items = out;
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn move_selection(&mut self, delta: isize, visible_rows: usize) {
        let len = self.items.len();
        if len == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if delta > 0 {
            self.selected = (self.selected + delta as usize).min(len - 1);
        } else if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        }
        let vis = visible_rows.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected - vis + 1;
        }
    }
}
