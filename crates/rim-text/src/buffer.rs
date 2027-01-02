use std::cmp::Ordering;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::disk_sync::{DiskState, disk_state_from_open};
use crate::store::{OpenMode, TextStore};
use crate::undo::{EDIT_LOG_LIMIT, LineEdit, UndoOp, UndoStack, compose_line_edit};
use crate::{BufferId, Pos, Result, TextError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileType {
    Plain,
    Markdown,
    Blood,
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Shell,
    Json,
    Config,
    C,
    Sql,
    Swift,
    Kotlin,
    Diff,
    Go,
    Html,
    Css,
    Zig,
    Lua,
    Image,
    Video,
}

impl FileType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Markdown => "markdown",
            Self::Blood => "blood",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Shell => "shell",
            Self::Json => "json",
            Self::Config => "config",
            Self::C => "c",
            Self::Sql => "sql",
            Self::Swift => "swift",
            Self::Kotlin => "kotlin",
            Self::Diff => "diff",
            Self::Go => "go",
            Self::Html => "html",
            Self::Css => "css",
            Self::Zig => "zig",
            Self::Lua => "lua",
            Self::Image => "image",
            Self::Video => "video",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharFind {
    pub target: char,
    pub forward: bool,
    pub till: bool,
}

#[derive(Debug)]
pub struct Buffer {
    pub id: BufferId,
    pub path: Option<PathBuf>,
    pub store: TextStore,
    pub revision: u64,
    pub saved_revision: u64,
    pub filetype: FileType,
    pub undo: UndoStack,
    pub edit_log: Vec<LineEdit>,
    pub disk_state: DiskState,
}

pub const fn utf8_char_len(lead: u8) -> usize {
    if lead < 0xc0 {
        1
    } else if lead < 0xe0 {
        2
    } else if lead < 0xf0 {
        3
    } else {
        4
    }
}

pub fn char_count_bytes(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| (b & 0xc0) != 0x80).count()
}

pub fn byte_of_char_bytes(bytes: &[u8], char_idx: usize) -> usize {
    let mut cur = 0usize;
    let mut byte_at = 0usize;
    let len = bytes.len();
    while byte_at < len && cur < char_idx {
        let step = utf8_char_len(bytes[byte_at]);
        byte_at = (byte_at + step).min(len);
        cur += 1;
    }
    byte_at
}

pub fn byte_of_char(s: &str, char_idx: usize) -> usize {
    byte_of_char_bytes(s.as_bytes(), char_idx)
}

pub fn char_of_byte_bytes(bytes: &[u8], byte_target: usize) -> usize {
    let limit = byte_target.min(bytes.len());
    char_count_bytes(&bytes[..limit])
}

pub fn char_of_byte(s: &str, byte_target: usize) -> usize {
    char_of_byte_bytes(s.as_bytes(), byte_target)
}

pub fn char_of_byte_from_bytes(
    bytes: &[u8],
    from_byte: usize,
    from_char: usize,
    byte_target: usize,
) -> usize {
    let limit = byte_target.min(bytes.len());
    if limit <= from_byte {
        return char_of_byte_bytes(bytes, limit);
    }
    from_char + char_count_bytes(&bytes[from_byte..limit])
}

pub fn next_char_byte(bytes: &[u8], pos: usize) -> usize {
    if pos >= bytes.len() {
        return bytes.len();
    }
    let step = utf8_char_len(bytes[pos]);
    (pos + step).min(bytes.len())
}

pub fn prev_char_byte(bytes: &[u8], pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    let mut p = pos - 1;
    while p > 0 && (bytes[p] & 0xc0) == 0x80 {
        p -= 1;
    }
    p
}

pub fn locate_char_byte(bytes: &[u8], target_col: usize) -> (usize, usize) {
    let mut p = 0usize;
    let mut c = 0usize;
    let n = bytes.len();
    while p < n && c < target_col {
        let step = utf8_char_len(bytes[p]);
        p = (p + step).min(n);
        c += 1;
    }
    (p, c)
}

pub fn char_display_width(ch: char, visual_col: usize, tab_width: u8) -> usize {
    if ch == '\t' {
        let tw = usize::from(tab_width.max(1));
        return tw - (visual_col % tw);
    }
    ch.width().unwrap_or(0)
}

pub fn str_display_width(s: &str, tab_width: u8) -> usize {
    if !s.as_bytes().contains(&b'\t') {
        return s.width();
    }
    let mut col = 0usize;
    for ch in s.chars() {
        col += char_display_width(ch, col, tab_width);
    }
    col
}

pub fn slice_chars(s: &str, c0: usize, c1: usize) -> &str {
    let b0 = byte_of_char(s, c0);
    let b1 = byte_of_char(s, c1);
    if b1 <= b0 || b0 >= s.len() {
        return "";
    }
    &s[b0..b1]
}

pub fn sanitize_single_line(text: &str) -> String {
    let src = text.as_bytes();
    let mut n = src.len();
    while n > 0 && (src[n - 1] == b'\n' || src[n - 1] == b'\r') {
        n -= 1;
    }
    let mut out = Vec::with_capacity(n);
    let mut i = 0usize;
    while i < n {
        let b = src[i];
        if b == b'\r' {
            if i + 1 < n && src[i + 1] == b'\n' {
                i += 1;
            }
            out.push(b' ');
        } else if b == b'\n' || b == b'\t' {
            out.push(b' ');
        } else {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn normalize_lf_bytes(text: &str) -> Vec<u8> {
    let src = text.as_bytes();
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0usize;
    while i < src.len() {
        if src[i] == b'\r' {
            if i + 1 < src.len() && src[i + 1] == b'\n' {
                i += 1;
            }
            out.push(b'\n');
        } else {
            out.push(src[i]);
        }
        i += 1;
    }
    out
}

fn trim_trailing_newline_bytes(text: &str) -> Vec<u8> {
    let mut raw = normalize_lf_bytes(text);
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    raw
}

pub fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let min_len = ab.len().min(bb.len());
    for i in 0..min_len {
        let ca = ab[i].to_ascii_lowercase();
        let cb = bb[i].to_ascii_lowercase();
        if ca != cb {
            return ca.cmp(&cb);
        }
    }
    if ab.len() != bb.len() {
        return ab.len().cmp(&bb.len());
    }
    ab.cmp(bb)
}

pub fn first_non_blank_bytes(bytes: &[u8]) -> usize {
    for (i, &b) in bytes.iter().enumerate() {
        if b != b' ' && b != b'\t' {
            return i;
        }
    }
    0
}

pub fn leading_spaces_bytes(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|&&b| b == b' ').count()
}

pub const fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

const fn byte_class(b: u8) -> u8 {
    if b == b' ' || b == b'\t' {
        0
    } else if is_word_byte(b) {
        1
    } else {
        2
    }
}

fn path_ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
}

pub fn is_image_path(path: &Path) -> bool {
    matches!(
        path_ext_lower(path).as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg")
    )
}

pub fn is_video_path(path: &Path) -> bool {
    matches!(
        path_ext_lower(path).as_deref(),
        Some(
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ogv" | "mts" | "m2ts" | "flv" | "wmv"
        )
    )
}

pub fn is_mpeg_ts_video_bytes(data: &[u8]) -> bool {
    if data.len() >= 377 && data[0] == 0x47 && data[188] == 0x47 && data[376] == 0x47 {
        return true;
    }
    if data.len() >= 189 && data[0] == 0x47 && data[188] == 0x47 {
        return std::str::from_utf8(data).is_err();
    }
    false
}

pub fn is_video_file(path: &Path) -> bool {
    if is_video_path(path) {
        return true;
    }
    if path_ext_lower(path).as_deref() == Some("ts")
        && let Ok(meta) = std::fs::metadata(path)
        && meta.is_file()
        && let Ok(mut file) = File::open(path)
    {
        let mut buf = [0u8; 564];
        let mut filled = 0usize;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
        return is_mpeg_ts_video_bytes(&buf[..filled]);
    }
    false
}

pub fn detect_filetype(path: Option<&Path>) -> FileType {
    let Some(p) = path else {
        return FileType::Plain;
    };
    if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
        let lf = fname.to_ascii_lowercase();
        if matches!(lf.as_str(), "makefile" | "dockerfile" | ".gitignore") {
            return FileType::Config;
        }
        if lf == "commit_editmsg" {
            return FileType::Markdown;
        }
    }
    match path_ext_lower(p).as_deref() {
        Some("md" | "markdown" | "mdx") => FileType::Markdown,
        Some("blood") => FileType::Blood,
        Some("rs") => FileType::Rust,
        Some("py") => FileType::Python,
        Some("js" | "mjs" | "cjs" | "jsx") => FileType::JavaScript,
        Some("ts" | "tsx") => FileType::TypeScript,
        Some("sh" | "bash" | "zsh") => FileType::Shell,
        Some("json" | "jsonc") => FileType::Json,
        Some("toml" | "yaml" | "yml" | "ini" | "conf" | "cfg" | "env") => FileType::Config,
        Some("c" | "h" | "cpp" | "cc" | "hpp") => FileType::C,
        Some("sql") => FileType::Sql,
        Some("swift") => FileType::Swift,
        Some("kt" | "kts") => FileType::Kotlin,
        Some("diff" | "patch") => FileType::Diff,
        Some("go") => FileType::Go,
        Some("html" | "htm" | "xml") => FileType::Html,
        Some("css" | "scss") => FileType::Css,
        Some("zig") => FileType::Zig,
        Some("lua") => FileType::Lua,
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg") => FileType::Image,
        Some(
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ogv" | "mts" | "m2ts" | "flv" | "wmv",
        ) => FileType::Video,
        _ => FileType::Plain,
    }
}

pub fn detect_filetype_from_disk(path: &Path) -> FileType {
    if is_video_file(path) {
        return FileType::Video;
    }
    detect_filetype(Some(path))
}

pub fn order_pos(a: Pos, b: Pos) -> (Pos, Pos) {
    if a <= b { (a, b) } else { (b, a) }
}

pub fn find_char_in_line(line: &str, col: usize, spec: CharFind) -> Option<usize> {
    let b = line.as_bytes();
    let n = b.len();
    if n == 0 {
        return None;
    }
    if spec.forward {
        let (start_b, start_c) = locate_char_byte(b, col);
        if start_b >= n {
            return None;
        }
        let from_b = next_char_byte(b, start_b);
        if from_b >= n {
            return None;
        }
        let from_c = start_c + 1;
        if spec.target.is_ascii() {
            let rel = memchr::memchr(spec.target as u8, &b[from_b..])?;
            let hit = from_b + rel;
            let c = char_of_byte_from_bytes(b, from_b, from_c, hit);
            return Some(if spec.till && c > 0 { c - 1 } else { c });
        }
        for (c, ch) in (from_c..).zip(line[from_b..].chars()) {
            if ch == spec.target {
                return Some(if spec.till && c > 0 { c - 1 } else { c });
            }
        }
        return None;
    }
    if col == 0 {
        return None;
    }
    let (end_b, end_c) = locate_char_byte(b, col);
    if end_b == 0 {
        return None;
    }
    if spec.target.is_ascii() {
        let hit = memchr::memrchr(spec.target as u8, &b[..end_b])?;
        let c = char_of_byte_bytes(b, hit);
        return Some(if spec.till { c + 1 } else { c });
    }
    let mut c = end_c;
    for ch in line[..end_b].chars().rev() {
        c -= 1;
        if ch == spec.target {
            return Some(if spec.till { c + 1 } else { c });
        }
    }
    None
}

impl Buffer {
    pub fn empty(id: BufferId) -> Self {
        Self {
            id,
            path: None,
            store: TextStore::empty(),
            revision: 1,
            saved_revision: 1,
            filetype: FileType::Plain,
            undo: UndoStack::new(),
            edit_log: Vec::new(),
            disk_state: DiskState::Untracked,
        }
    }

    pub fn from_text(id: BufferId, path: Option<PathBuf>, text: &str) -> Self {
        let filetype = detect_filetype(path.as_deref());
        Self {
            id,
            path,
            store: TextStore::from_text(text),
            revision: 1,
            saved_revision: 1,
            filetype,
            undo: UndoStack::new(),
            edit_log: Vec::new(),
            disk_state: DiskState::Untracked,
        }
    }

    pub fn open_file(id: BufferId, path: impl Into<PathBuf>, mode: OpenMode) -> Result<Self> {
        let path = path.into();
        let (store, has_hash, hash) = TextStore::open(&path, mode)?;
        let filetype = detect_filetype_from_disk(&path);
        let disk_state = disk_state_from_open(&path, has_hash, hash);
        Ok(Self {
            id,
            path: Some(path),
            store,
            revision: 1,
            saved_revision: 1,
            filetype,
            undo: UndoStack::new(),
            edit_log: Vec::new(),
            disk_state,
        })
    }

    pub fn modified(&self) -> bool {
        self.revision != self.saved_revision
    }

    pub fn line_count(&self) -> usize {
        self.store.line_count()
    }

    pub fn byte_len(&self) -> u64 {
        self.store.total_bytes()
    }

    pub fn line_bytes_cached(&self, line: usize) -> Option<&[u8]> {
        self.store.line_bytes_cached(line)
    }

    pub fn line_str_cached(&self, line: usize) -> Option<&str> {
        self.store.line_str_cached(line)
    }

    pub fn copy_line_bytes_into(&self, line: usize, out: &mut Vec<u8>) {
        self.store.copy_line_bytes_into(line, out);
    }

    pub fn line_cached(&self, line: usize) -> String {
        self.store.line_cached(line)
    }

    pub fn line_into(&mut self, line: usize, out: &mut String) -> Result<()> {
        self.store.line_into(line, out)
    }

    pub fn line(&mut self, line: usize) -> Result<String> {
        self.store.line(line)
    }

    pub fn ensure_lines(&mut self, start_line: usize, end_line: usize) -> Result<()> {
        self.store.ensure_lines(start_line, end_line)
    }

    pub fn line_len_bytes(&mut self, line: usize) -> Result<usize> {
        self.store.line_len_bytes(line)
    }

    pub fn line_len_chars(&mut self, line: usize) -> Result<usize> {
        self.store.ensure_lines(line, line)?;
        if let Some(bytes) = self.store.line_bytes_cached(line) {
            return Ok(char_count_bytes(bytes));
        }
        let mut scratch = Vec::new();
        self.store.copy_line_bytes_into(line, &mut scratch);
        Ok(char_count_bytes(&scratch))
    }

    pub fn to_text_cached(&self) -> String {
        self.store.to_text_cached()
    }

    pub fn save(&mut self) -> Result<()> {
        let Some(path) = self.path.clone() else {
            return Err(TextError::NoPath);
        };
        let (has_hash, hash) = self.store.write_atomic(&path)?;
        self.saved_revision = self.revision;
        self.disk_state = disk_state_from_open(&path, has_hash, hash);
        Ok(())
    }

    pub fn save_as(&mut self, path: impl Into<PathBuf>) -> Result<()> {
        let path = path.into();
        let (has_hash, hash) = self.store.write_atomic(&path)?;
        self.filetype = detect_filetype_from_disk(&path);
        self.disk_state = disk_state_from_open(&path, has_hash, hash);
        self.path = Some(path);
        self.saved_revision = self.revision;
        Ok(())
    }

    pub fn clamp_pos(&self, pos: Pos, insert_mode: bool) -> Pos {
        let n = self.line_count();
        if n == 0 {
            return Pos::default();
        }
        let line = pos.line.min(n - 1);
        let len = if let Some(bytes) = self.line_bytes_cached(line) {
            char_count_bytes(bytes)
        } else {
            let mut scratch = Vec::new();
            self.copy_line_bytes_into(line, &mut scratch);
            char_count_bytes(&scratch)
        };
        let max_col = if insert_mode {
            len
        } else {
            len.saturating_sub(1)
        };
        Pos {
            line,
            col: pos.col.min(max_col),
        }
    }

    pub fn clamp_pos_io(&mut self, pos: Pos, insert_mode: bool) -> Result<Pos> {
        let n = self.line_count();
        if n == 0 {
            return Ok(Pos::default());
        }
        let line = pos.line.min(n - 1);
        self.ensure_lines(line, line)?;
        Ok(self.clamp_pos(pos, insert_mode))
    }

    pub fn push_undo(&mut self, cursor: Pos) {
        self.undo.push_group(cursor);
    }

    pub fn edit_range_since(&self, since_rev: u64) -> Option<LineEdit> {
        if since_rev == self.revision {
            return None;
        }
        let idx = self.edit_log.iter().position(|e| e.from_rev == since_rev)?;
        let mut acc = self.edit_log[idx];
        for &next in &self.edit_log[idx + 1..] {
            if next.from_rev != acc.to_rev {
                return None;
            }
            acc = compose_line_edit(acc, next);
        }
        if acc.to_rev != self.revision {
            return None;
        }
        Some(acc)
    }

    pub(crate) fn mark_edited_range(
        &mut self,
        start_line: usize,
        old_end_line: usize,
        new_end_line: usize,
    ) {
        let from_rev = self.revision;
        self.revision += 1;
        let step = LineEdit {
            from_rev,
            to_rev: self.revision,
            start_line,
            old_end_line,
            new_end_line,
        };
        if self.edit_log.len() >= EDIT_LOG_LIMIT {
            let mut acc = self.edit_log[0];
            for &entry in &self.edit_log[1..] {
                acc = compose_line_edit(acc, entry);
            }
            self.edit_log.clear();
            self.edit_log.push(acc);
        }
        self.edit_log.push(step);
    }

    fn replace_store_range_tracked(
        store: &mut TextStore,
        byte_start: u64,
        byte_end: u64,
        replacement: &[u8],
    ) -> Result<(Vec<u8>, LineEdit)> {
        let old_total = store.line_count();
        let start_line = store.line_of_byte(byte_start)?;
        let old_end_l = if byte_end <= byte_start {
            start_line
        } else {
            store.line_of_byte(byte_end)?
        };
        let old_end_line = (old_end_l + 1).min(old_total);
        let suffix = old_total - old_end_line;
        let deleted = store.replace_range(byte_start, byte_end, replacement)?;
        let new_total = store.line_count();
        let new_end_line = new_total.saturating_sub(suffix);
        Ok((
            deleted,
            LineEdit {
                from_rev: 0,
                to_rev: 0,
                start_line,
                old_end_line,
                new_end_line,
            },
        ))
    }

    pub fn splice_bytes(
        &mut self,
        byte_start: u64,
        byte_end: u64,
        replacement: &[u8],
    ) -> Result<()> {
        let (deleted, ed) =
            Self::replace_store_range_tracked(&mut self.store, byte_start, byte_end, replacement)?;
        self.undo.record_op(UndoOp {
            byte_start,
            old_bytes: deleted,
            new_len: replacement.len(),
        });
        self.mark_edited_range(ed.start_line, ed.old_end_line, ed.new_end_line);
        Ok(())
    }

    pub fn undo(&mut self, cursor: Pos) -> Result<Option<Pos>> {
        let Some(mut group) = self.undo.pop_undo() else {
            return Ok(None);
        };
        let mut redo_ops = Vec::with_capacity(group.ops.len());
        let mut combined: Option<LineEdit> = None;
        while let Some(op) = group.ops.pop() {
            let (cur_bytes, step) = Self::replace_store_range_tracked(
                &mut self.store,
                op.byte_start,
                op.byte_start + op.new_len as u64,
                &op.old_bytes,
            )?;
            combined = Some(match combined {
                None => step,
                Some(prev) => compose_line_edit(prev, step),
            });
            redo_ops.push(UndoOp {
                byte_start: op.byte_start,
                old_bytes: cur_bytes,
                new_len: op.old_bytes.len(),
            });
        }
        self.undo.push_redo(crate::undo::UndoGroup {
            cursor,
            ops: redo_ops,
        });
        match combined {
            Some(ed) => self.mark_edited_range(ed.start_line, ed.old_end_line, ed.new_end_line),
            None => {
                let n = self.line_count();
                self.mark_edited_range(0, n, n);
            }
        }
        Ok(Some(self.clamp_pos_io(group.cursor, false)?))
    }

    pub fn redo(&mut self, cursor: Pos) -> Result<Option<Pos>> {
        let Some(mut group) = self.undo.pop_redo() else {
            return Ok(None);
        };
        let mut undo_ops = Vec::with_capacity(group.ops.len());
        let mut combined: Option<LineEdit> = None;
        while let Some(op) = group.ops.pop() {
            let (cur_bytes, step) = Self::replace_store_range_tracked(
                &mut self.store,
                op.byte_start,
                op.byte_start + op.new_len as u64,
                &op.old_bytes,
            )?;
            combined = Some(match combined {
                None => step,
                Some(prev) => compose_line_edit(prev, step),
            });
            undo_ops.push(UndoOp {
                byte_start: op.byte_start,
                old_bytes: cur_bytes,
                new_len: op.old_bytes.len(),
            });
        }
        self.undo.push_undo_from_redo(crate::undo::UndoGroup {
            cursor,
            ops: undo_ops,
        });
        match combined {
            Some(ed) => self.mark_edited_range(ed.start_line, ed.old_end_line, ed.new_end_line),
            None => {
                let n = self.line_count();
                self.mark_edited_range(0, n, n);
            }
        }
        Ok(Some(self.clamp_pos_io(group.cursor, false)?))
    }

    pub fn insert_str(&mut self, pos: Pos, text: &str) -> Result<Pos> {
        let p = self.clamp_pos_io(pos, true)?;
        let cur = self.line(p.line)?;
        let lb = self.store.line_bounds(p.line)?;
        let split_b = byte_of_char(&cur, p.col);
        let at = lb.start + split_b as u64;
        let ins = normalize_lf_bytes(text);
        self.splice_bytes(at, at, &ins)?;
        let nl_count = crate::store::count_byte(&ins, b'\n');
        if nl_count == 0 {
            return Ok(Pos {
                line: p.line,
                col: p.col + char_count_bytes(&ins),
            });
        }
        let last_start = memchr::memrchr(b'\n', &ins).map_or(0, |i| i + 1);
        Ok(Pos {
            line: p.line + nl_count,
            col: char_count_bytes(&ins[last_start..]),
        })
    }

    pub fn insert_char(&mut self, pos: Pos, ch: char) -> Result<Pos> {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.insert_str(pos, s)
    }

    pub fn insert_newline_autoindent(&mut self, pos: Pos) -> Result<Pos> {
        let p = self.clamp_pos_io(pos, true)?;
        let cur = self.line(p.line)?;
        let indent = leading_spaces_bytes(cur.as_bytes()).min(p.col);
        let lb = self.store.line_bounds(p.line)?;
        let at = lb.start + byte_of_char(&cur, p.col) as u64;
        let mut ins = Vec::with_capacity(indent + 1);
        ins.push(b'\n');
        ins.resize(indent + 1, b' ');
        self.splice_bytes(at, at, &ins)?;
        Ok(Pos {
            line: p.line + 1,
            col: indent,
        })
    }

    pub fn backspace(&mut self, pos: Pos) -> Result<Pos> {
        let p = self.clamp_pos_io(pos, true)?;
        if p.col > 0 {
            let cur = self.line(p.line)?;
            let lb = self.store.line_bounds(p.line)?;
            let b0 = byte_of_char(&cur, p.col - 1);
            let b1 = byte_of_char(&cur, p.col);
            self.splice_bytes(lb.start + b0 as u64, lb.start + b1 as u64, &[])?;
            return Ok(Pos {
                line: p.line,
                col: p.col - 1,
            });
        }
        if p.line == 0 {
            return Ok(p);
        }
        let prev = self.line(p.line - 1)?;
        let join_col = char_count_bytes(prev.as_bytes());
        let prev_lb = self.store.line_bounds(p.line - 1)?;
        self.splice_bytes(prev_lb.content_end, prev_lb.full_end, &[])?;
        Ok(Pos {
            line: p.line - 1,
            col: join_col,
        })
    }

    pub fn delete_char_at(&mut self, pos: Pos) -> Result<(String, Pos)> {
        let p = self.clamp_pos_io(pos, false)?;
        let cur = self.line(p.line)?;
        if cur.is_empty() {
            return Ok((String::new(), p));
        }
        let lb = self.store.line_bounds(p.line)?;
        let b0 = byte_of_char(&cur, p.col);
        let b1 = byte_of_char(&cur, p.col + 1);
        let removed = cur[b0..b1].to_owned();
        self.splice_bytes(lb.start + b0 as u64, lb.start + b1 as u64, &[])?;
        let next = self.clamp_pos_io(p, false)?;
        Ok((removed, next))
    }

    pub fn replace_char_at(&mut self, pos: Pos, ch: char) -> Result<Pos> {
        let p = self.clamp_pos_io(pos, false)?;
        let cur = self.line(p.line)?;
        if cur.is_empty() {
            return Ok(p);
        }
        let lb = self.store.line_bounds(p.line)?;
        let b0 = byte_of_char(&cur, p.col);
        let b1 = byte_of_char(&cur, p.col + 1);
        let mut buf = [0u8; 4];
        let rep = ch.encode_utf8(&mut buf);
        self.splice_bytes(lb.start + b0 as u64, lb.start + b1 as u64, rep.as_bytes())?;
        Ok(p)
    }

    pub fn extract_lines(&mut self, l0: usize, l1: usize) -> Result<String> {
        let n = self.line_count();
        if n == 0 {
            return Ok(String::new());
        }
        let lo = l0.min(l1).min(n - 1);
        let hi = l0.max(l1).min(n - 1);
        let mut out = String::new();
        for i in lo..=hi {
            out.push_str(&self.line(i)?);
            if i < hi {
                out.push('\n');
            }
        }
        Ok(out)
    }

    pub fn delete_lines(&mut self, l0: usize, l1: usize) -> Result<(String, Pos)> {
        let n = self.line_count();
        if n == 0 {
            return Ok((String::new(), Pos::default()));
        }
        let start = l0.min(n - 1);
        let end = l1.min(n - 1);
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let yanked = self.extract_lines(lo, hi)?;
        let lb0 = self.store.line_bounds(lo)?;
        let lb1 = self.store.line_bounds(hi)?;
        let (del_start, del_end) = if lo == 0 && hi + 1 == n {
            (0, self.store.total_bytes())
        } else if hi + 1 == n && lo > 0 && !self.store.ends_with_nl() {
            let prev_lb = self.store.line_bounds(lo - 1)?;
            (prev_lb.content_end, lb1.full_end)
        } else {
            (lb0.start, lb1.full_end)
        };
        self.splice_bytes(del_start, del_end, &[])?;
        let new_n = self.line_count();
        let target_line = lo.min(new_n - 1);
        let target_text = self.line(target_line)?;
        Ok((
            yanked,
            Pos {
                line: target_line,
                col: first_non_blank_bytes(target_text.as_bytes()),
            },
        ))
    }

    pub fn extract_range(&mut self, a: Pos, c: Pos, inclusive: bool) -> Result<String> {
        let (p0, p1) = order_pos(a, c);
        if p0.line == p1.line {
            let line = self.line(p0.line)?;
            let end_c = if inclusive { p1.col + 1 } else { p1.col };
            return Ok(slice_chars(&line, p0.col, end_c).to_owned());
        }
        let mut out = String::new();
        let first = self.line(p0.line)?;
        let b0 = byte_of_char(&first, p0.col);
        out.push_str(&first[b0..]);
        out.push('\n');
        for i in (p0.line + 1)..p1.line {
            out.push_str(&self.line(i)?);
            out.push('\n');
        }
        let last = self.line(p1.line)?;
        let end_c = if inclusive { p1.col + 1 } else { p1.col };
        let b1 = byte_of_char(&last, end_c);
        out.push_str(&last[..b1]);
        Ok(out)
    }

    pub fn delete_range(&mut self, a: Pos, c: Pos, inclusive: bool) -> Result<(String, Pos)> {
        let (p0, p1) = order_pos(a, c);
        let yanked = self.extract_range(p0, p1, inclusive)?;
        let first = self.line(p0.line)?;
        let lb0 = self.store.line_bounds(p0.line)?;
        let b0 = lb0.start + byte_of_char(&first, p0.col) as u64;
        let (last, lb1) = if p1.line == p0.line {
            (first, lb0)
        } else {
            (self.line(p1.line)?, self.store.line_bounds(p1.line)?)
        };
        let end_c = if inclusive { p1.col + 1 } else { p1.col };
        let b1 = lb1.start + byte_of_char(&last, end_c) as u64;
        self.splice_bytes(b0, b1, &[])?;
        let next = self.clamp_pos_io(p0, false)?;
        Ok((yanked, next))
    }

    pub fn replace_lines(&mut self, l0: usize, l1: usize, text: &str) -> Result<Pos> {
        let n = self.line_count();
        let rep = trim_trailing_newline_bytes(text);
        if n == 0 || self.store.total_bytes() == 0 {
            let end = self.store.total_bytes();
            self.splice_bytes(0, end, &rep)?;
            let l = self.line(0)?;
            return Ok(Pos {
                line: 0,
                col: first_non_blank_bytes(l.as_bytes()),
            });
        }
        let lo = l0.min(l1).min(n - 1);
        let hi = l0.max(l1).min(n - 1);
        let lb0 = self.store.line_bounds(lo)?;
        let lb1 = self.store.line_bounds(hi)?;
        self.splice_bytes(lb0.start, lb1.content_end, &rep)?;
        let l = self.line(lo)?;
        Ok(Pos {
            line: lo,
            col: first_non_blank_bytes(l.as_bytes()),
        })
    }

    pub fn insert_lines_after(&mut self, line: usize, text: &str) -> Result<Pos> {
        let n = self.line_count();
        let at = line.min(n.saturating_sub(1));
        let lb = self.store.line_bounds(at)?;
        let body = trim_trailing_newline_bytes(text);
        let mut ins = Vec::with_capacity(body.len() + 1);
        ins.push(b'\n');
        ins.extend_from_slice(&body);
        self.splice_bytes(lb.content_end, lb.content_end, &ins)?;
        let target = at + 1;
        let l = self.line(target)?;
        Ok(Pos {
            line: target,
            col: first_non_blank_bytes(l.as_bytes()),
        })
    }

    pub fn insert_lines_before(&mut self, line: usize, text: &str) -> Result<Pos> {
        let n = self.line_count();
        let at = line.min(n.saturating_sub(1));
        let lb = self.store.line_bounds(at)?;
        let body = trim_trailing_newline_bytes(text);
        let mut ins = Vec::with_capacity(body.len() + 1);
        ins.extend_from_slice(&body);
        if self.store.total_bytes() > 0 {
            ins.push(b'\n');
        }
        self.splice_bytes(lb.start, lb.start, &ins)?;
        let l = self.line(at)?;
        Ok(Pos {
            line: at,
            col: first_non_blank_bytes(l.as_bytes()),
        })
    }

    pub fn indent_lines(&mut self, l0: usize, l1: usize, tab_width: usize) -> Result<()> {
        let n = self.line_count();
        if n == 0 {
            return Ok(());
        }
        let lo = l0.min(l1).min(n - 1);
        let hi = l0.max(l1).min(n - 1);
        let pad = " ".repeat(tab_width);
        let mut out = String::new();
        for i in lo..=hi {
            let cur = self.line(i)?;
            if !cur.is_empty() {
                out.push_str(&pad);
                out.push_str(&cur);
            }
            if i < hi {
                out.push('\n');
            }
        }
        let lb0 = self.store.line_bounds(lo)?;
        let lb1 = self.store.line_bounds(hi)?;
        self.splice_bytes(lb0.start, lb1.content_end, out.as_bytes())
    }

    pub fn dedent_lines(&mut self, l0: usize, l1: usize, tab_width: usize) -> Result<()> {
        let n = self.line_count();
        if n == 0 {
            return Ok(());
        }
        let lo = l0.min(l1).min(n - 1);
        let hi = l0.max(l1).min(n - 1);
        let mut out = String::new();
        for i in lo..=hi {
            let cur = self.line(i)?;
            let cut = cur
                .as_bytes()
                .iter()
                .take(tab_width)
                .take_while(|&&b| b == b' ')
                .count();
            out.push_str(&cur[cut..]);
            if i < hi {
                out.push('\n');
            }
        }
        let lb0 = self.store.line_bounds(lo)?;
        let lb1 = self.store.line_bounds(hi)?;
        self.splice_bytes(lb0.start, lb1.content_end, out.as_bytes())
    }

    pub fn join_line(&mut self, line: usize) -> Result<Pos> {
        let n = self.line_count();
        if line + 1 >= n {
            return Ok(Pos { line, col: 0 });
        }
        let cur = self.line(line)?;
        let next_raw = self.line(line + 1)?;
        let next = next_raw.trim();
        let join_col = char_count_bytes(cur.as_bytes());
        let lb0 = self.store.line_bounds(line)?;
        let lb1 = self.store.line_bounds(line + 1)?;
        let mut out = String::with_capacity(cur.len() + next.len() + 1);
        out.push_str(&cur);
        if !cur.is_empty() && !next.is_empty() {
            out.push(' ');
        }
        out.push_str(next);
        self.splice_bytes(lb0.start, lb1.content_end, out.as_bytes())?;
        self.clamp_pos_io(
            Pos {
                line,
                col: join_col,
            },
            false,
        )
    }

    pub fn word_forward(&self, pos: Pos) -> Pos {
        let line = pos.line;
        let mut scratch = Vec::new();
        let (found, end_len) = if let Some(bytes) = self.line_bytes_cached(line) {
            word_forward_in_bytes(bytes, pos.col)
        } else {
            self.copy_line_bytes_into(line, &mut scratch);
            word_forward_in_bytes(&scratch, pos.col)
        };
        if let Some(col) = found {
            return Pos { line, col };
        }
        if line + 1 < self.line_count() {
            let nl = line + 1;
            let col = if let Some(bytes) = self.line_bytes_cached(nl) {
                first_non_blank_bytes(bytes)
            } else {
                self.copy_line_bytes_into(nl, &mut scratch);
                first_non_blank_bytes(&scratch)
            };
            return Pos { line: nl, col };
        }
        self.clamp_pos(Pos { line, col: end_len }, false)
    }

    pub fn word_backward(&self, pos: Pos) -> Pos {
        let mut scratch = Vec::new();
        if pos.col == 0 {
            if pos.line == 0 {
                return Pos::default();
            }
            let line = pos.line - 1;
            let col = if let Some(bytes) = self.line_bytes_cached(line) {
                word_backward_in_bytes(bytes, 0, true)
            } else {
                self.copy_line_bytes_into(line, &mut scratch);
                word_backward_in_bytes(&scratch, 0, true)
            };
            return Pos { line, col };
        }
        let col = if let Some(bytes) = self.line_bytes_cached(pos.line) {
            word_backward_in_bytes(bytes, pos.col, false)
        } else {
            self.copy_line_bytes_into(pos.line, &mut scratch);
            word_backward_in_bytes(&scratch, pos.col, false)
        };
        Pos {
            line: pos.line,
            col,
        }
    }

    pub fn word_end(&self, pos: Pos) -> Pos {
        let line = pos.line;
        let mut scratch = Vec::new();
        let (past_eol, found, end_len) = if let Some(bytes) = self.line_bytes_cached(line) {
            word_end_scan_bytes(bytes, pos.col + 1)
        } else {
            self.copy_line_bytes_into(line, &mut scratch);
            word_end_scan_bytes(&scratch, pos.col + 1)
        };
        if let Some(col) = found {
            return Pos { line, col };
        }
        if !past_eol || line + 1 >= self.line_count() {
            return self.clamp_pos(Pos { line, col: end_len }, false);
        }
        let nl = line + 1;
        let (_, found2, end_len2) = if let Some(bytes) = self.line_bytes_cached(nl) {
            word_end_scan_bytes(bytes, 0)
        } else {
            self.copy_line_bytes_into(nl, &mut scratch);
            word_end_scan_bytes(&scratch, 0)
        };
        match found2 {
            Some(col) => Pos { line: nl, col },
            None => self.clamp_pos(
                Pos {
                    line: nl,
                    col: end_len2,
                },
                false,
            ),
        }
    }

    pub fn word_under_cursor(&self, pos: Pos) -> String {
        let p = self.clamp_pos(pos, false);
        if let Some(bytes) = self.line_bytes_cached(p.line) {
            word_under_cursor_bytes(bytes, p.col)
        } else {
            let mut scratch = Vec::new();
            self.copy_line_bytes_into(p.line, &mut scratch);
            word_under_cursor_bytes(&scratch, p.col)
        }
    }

    pub fn match_bracket(&self, pos: Pos) -> Option<Pos> {
        let p = self.clamp_pos(pos, false);
        let mut scratch = Vec::new();
        let (start_b, ch) = if let Some(bytes) = self.line_bytes_cached(p.line) {
            let (sb, _) = locate_char_byte(bytes, p.col);
            (sb, bytes.get(sb).copied()?)
        } else {
            self.copy_line_bytes_into(p.line, &mut scratch);
            let (sb, _) = locate_char_byte(&scratch, p.col);
            (sb, scratch.get(sb).copied()?)
        };
        let (open, close, forward) = match ch {
            b'(' => (b'(', b')', true),
            b')' => (b')', b'(', false),
            b'[' => (b'[', b']', true),
            b']' => (b']', b'[', false),
            b'{' => (b'{', b'}', true),
            b'}' => (b'}', b'{', false),
            _ => return None,
        };
        let mut depth = 0usize;
        let n = self.line_count();
        let limit = 4096usize;
        if forward {
            for (scanned, l) in (p.line..n).enumerate() {
                if scanned >= limit {
                    break;
                }
                let from_b = if l == p.line { start_b } else { 0 };
                let hit_col = if let Some(bytes) = self.line_bytes_cached(l) {
                    match_bracket_scan_fwd(bytes, from_b, open, close, &mut depth)
                        .map(|hit| char_of_byte_bytes(bytes, hit))
                } else {
                    self.copy_line_bytes_into(l, &mut scratch);
                    match_bracket_scan_fwd(&scratch, from_b, open, close, &mut depth)
                        .map(|hit| char_of_byte_bytes(&scratch, hit))
                };
                if let Some(col) = hit_col {
                    return Some(Pos { line: l, col });
                }
            }
            return None;
        }
        let mut l = p.line;
        for _ in 0..limit {
            let hit_col = if let Some(bytes) = self.line_bytes_cached(l) {
                let end_excl = if l == p.line {
                    start_b + 1
                } else {
                    bytes.len()
                };
                match_bracket_scan_bwd(bytes, end_excl, open, close, &mut depth)
                    .map(|hit| char_of_byte_bytes(bytes, hit))
            } else {
                self.copy_line_bytes_into(l, &mut scratch);
                let end_excl = if l == p.line {
                    start_b + 1
                } else {
                    scratch.len()
                };
                match_bracket_scan_bwd(&scratch, end_excl, open, close, &mut depth)
                    .map(|hit| char_of_byte_bytes(&scratch, hit))
            };
            if let Some(col) = hit_col {
                return Some(Pos { line: l, col });
            }
            if l == 0 {
                break;
            }
            l -= 1;
        }
        None
    }

    pub fn paragraph_prev(&mut self, line: usize) -> Result<usize> {
        if line == 0 {
            return Ok(0);
        }
        let mut l = line - 1;
        while l > 0 && self.line(l)?.trim().is_empty() {
            l -= 1;
        }
        while l > 0 && !self.line(l)?.trim().is_empty() {
            l -= 1;
        }
        Ok(l)
    }

    pub fn paragraph_next(&mut self, line: usize) -> Result<usize> {
        let n = self.line_count();
        if line + 1 >= n {
            return Ok(n.saturating_sub(1));
        }
        let mut l = line + 1;
        while l + 1 < n && self.line(l)?.trim().is_empty() {
            l += 1;
        }
        while l + 1 < n && !self.line(l)?.trim().is_empty() {
            l += 1;
        }
        Ok(l)
    }
}

fn word_forward_in_bytes(bytes: &[u8], target_col: usize) -> (Option<usize>, usize) {
    let n = bytes.len();
    let (mut p, mut c) = locate_char_byte(bytes, target_col);
    if p < n {
        let cls = byte_class(bytes[p]);
        while p < n && byte_class(bytes[p]) == cls {
            p = next_char_byte(bytes, p);
            c += 1;
        }
        while p < n {
            if byte_class(bytes[p]) != 0 {
                return (Some(c), c);
            }
            p = next_char_byte(bytes, p);
            c += 1;
        }
    }
    (None, c)
}

fn word_backward_in_bytes(bytes: &[u8], col_after: usize, from_eol: bool) -> usize {
    let n = bytes.len();
    if n == 0 {
        return 0;
    }
    let (mut p, mut c) = if from_eol {
        let len = char_count_bytes(bytes);
        if len == 0 {
            return 0;
        }
        (prev_char_byte(bytes, n), len - 1)
    } else {
        let (p_end, c_end) = locate_char_byte(bytes, col_after);
        if c_end == 0 {
            return 0;
        }
        (prev_char_byte(bytes, p_end), c_end - 1)
    };
    while c > 0 && byte_class(bytes[p]) == 0 {
        p = prev_char_byte(bytes, p);
        c -= 1;
    }
    let cls = byte_class(bytes[p]);
    while c > 0 {
        let pp = prev_char_byte(bytes, p);
        if byte_class(bytes[pp]) != cls {
            break;
        }
        p = pp;
        c -= 1;
    }
    c
}

fn word_end_scan_bytes(bytes: &[u8], start_col: usize) -> (bool, Option<usize>, usize) {
    let n = bytes.len();
    let (mut p, mut c) = locate_char_byte(bytes, start_col);
    if p >= n {
        return (true, None, c);
    }
    while p < n && byte_class(bytes[p]) == 0 {
        p = next_char_byte(bytes, p);
        c += 1;
    }
    if p >= n {
        return (false, None, c);
    }
    let cls = byte_class(bytes[p]);
    loop {
        let np = next_char_byte(bytes, p);
        if np >= n || byte_class(bytes[np]) != cls {
            break;
        }
        p = np;
        c += 1;
    }
    (false, Some(c), c)
}

fn word_under_cursor_bytes(bytes: &[u8], col: usize) -> String {
    let n = bytes.len();
    if n == 0 {
        return String::new();
    }
    let (bp, _) = locate_char_byte(bytes, col);
    if bp >= n || !is_word_byte(bytes[bp]) {
        return String::new();
    }
    let mut b0 = bp;
    while b0 > 0 && is_word_byte(bytes[b0 - 1]) {
        b0 -= 1;
    }
    let mut b1 = bp + 1;
    while b1 < n && is_word_byte(bytes[b1]) {
        b1 += 1;
    }
    String::from_utf8_lossy(&bytes[b0..b1]).into_owned()
}

fn match_bracket_scan_fwd(
    bytes: &[u8],
    from_b: usize,
    open: u8,
    close: u8,
    depth: &mut usize,
) -> Option<usize> {
    let mut bp = from_b;
    while bp < bytes.len() {
        let rel = memchr::memchr2(open, close, &bytes[bp..])?;
        let hit = bp + rel;
        if bytes[hit] == open {
            *depth += 1;
        } else {
            *depth -= 1;
            if *depth == 0 {
                return Some(hit);
            }
        }
        bp = hit + 1;
    }
    None
}

fn match_bracket_scan_bwd(
    bytes: &[u8],
    end_excl: usize,
    open: u8,
    close: u8,
    depth: &mut usize,
) -> Option<usize> {
    let mut i = end_excl.min(bytes.len());
    while i > 0 {
        i -= 1;
        let k = bytes[i];
        if k == open {
            *depth += 1;
        } else if k == close {
            *depth -= 1;
            if *depth == 0 {
                return Some(i);
            }
        }
    }
    None
}
