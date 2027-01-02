pub mod buffer;
pub mod disk_sync;
pub mod search;
pub mod store;
pub mod undo;
pub mod wrap;

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BufferId(pub u64);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub const fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LineBounds {
    pub start: u64,
    pub content_end: u64,
    pub full_end: u64,
}

#[derive(Debug)]
pub enum TextError {
    Io(std::io::Error),
    InvalidUtf8 { offset: u64 },
    NoPath,
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::InvalidUtf8 { offset } => write!(f, "invalid UTF-8 at byte offset {offset}"),
            Self::NoPath => write!(f, "buffer has no file path"),
        }
    }
}

impl std::error::Error for TextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::InvalidUtf8 { .. } | Self::NoPath => None,
        }
    }
}

impl From<std::io::Error> for TextError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

pub type Result<T> = std::result::Result<T, TextError>;

pub use buffer::{
    Buffer, CharFind, FileType, detect_filetype, detect_filetype_from_disk, is_image_path,
    is_mpeg_ts_video_bytes, is_video_file, is_video_path,
};
pub use disk_sync::{
    DiskHash, DiskStamp, DiskState, DiskSyncOutcome, ReloadOutcome, disk_state_from_bytes,
    disk_state_from_open, fnv1a_hash, read_disk_stamp, reload_buffer_from_disk,
    sync_buffer_from_disk,
};
pub use search::{
    SearchMatch, find_matches_in_range, find_matches_in_range_into, find_next_match,
    is_smart_case_sensitive,
};
pub use store::{
    CHUNK_CACHE_SLOTS, CHUNK_MAX_BYTES, CHUNK_MAX_GAP, CHUNK_SUPER_SIZE, CHUNK_TARGET_BYTES, Chunk,
    ChunkData, GAP_SLACK, INDEX_BATCH_BYTES, INITIAL_INDEX_BYTES, IndexBatch, IndexState,
    IndexedChunkMeta, LARGE_FILE_THRESHOLD, OpenMode, SCAN_SLAB_BYTES, TextStore,
};
pub use undo::{
    EDIT_LOG_LIMIT, LineEdit, UNDO_LIMIT, UndoGroup, UndoOp, UndoStack, compose_line_edit,
};
pub use wrap::{
    ScrollAnchor, VerticalMoveOpts, VisualRow, WrapCache, WrapCacheEntry, WrapOptions,
    append_wrap_rows_tail, build_viewport_rows, build_viewport_rows_into, clamp_scroll_anchor,
    ensure_cursor_scroll_anchor, move_visual_vertical, pos_on_visual_row, pos_subrow_and_vcol,
    pos_vcol_in_buffer, step_scroll_anchor, try_slide_wrap_rows, viewport_pos_row,
    wrap_line_bytes_into, wrap_line_rows,
};
