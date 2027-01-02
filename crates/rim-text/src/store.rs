use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::disk_sync::fnv1a_hash;
use crate::{LineBounds, Result, TextError};

pub const CHUNK_TARGET_BYTES: usize = 64 * 1024;
pub const CHUNK_MAX_BYTES: usize = 128 * 1024;
pub const CHUNK_MAX_GAP: usize = CHUNK_MAX_BYTES;
pub const CHUNK_SUPER_SIZE: usize = 256;
pub const CHUNK_CACHE_SLOTS: usize = 16;
pub const LARGE_FILE_THRESHOLD: usize = 256 * 1024;
pub const INITIAL_INDEX_BYTES: usize = 512 * 1024;
pub const SCAN_SLAB_BYTES: usize = 4 * 1024 * 1024;
pub const INDEX_BATCH_BYTES: usize = 16 * 1024 * 1024;
pub const GAP_SLACK: usize = 4 * 1024;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    Eager,
    Lazy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    Complete,
    Partial {
        indexed_file_off: u64,
        file_size: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexedChunkMeta {
    pub offset: u64,
    pub len: usize,
    pub newlines: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexBatch {
    pub start_file_off: u64,
    pub chunks: Vec<IndexedChunkMeta>,
    pub next_file_off: u64,
    pub done: bool,
    pub ends_with_nl: bool,
    pub valid_utf8: bool,
    pub invalid_utf8_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkData {
    File { offset: u64, len: usize },
    Mem(String),
    Gap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub data: ChunkData,
    pub byte_len: usize,
    pub newlines: usize,
}

#[derive(Debug, Clone)]
struct CachedChunk {
    chunk_idx: usize,
    text: String,
    line_ends: Vec<u32>,
    stamp: u64,
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Debug)]
pub struct TextStore {
    source_path: Option<PathBuf>,
    read_file: Option<File>,
    index_state: IndexState,
    active_gap_chunk: Option<usize>,
    gap_buf: Vec<u8>,
    gap_start: usize,
    gap_end: usize,
    chunks: Vec<Chunk>,
    super_bytes: Vec<u64>,
    super_newlines: Vec<usize>,
    total_bytes: u64,
    total_newlines: usize,
    ends_with_nl: bool,
    cache: Vec<CachedChunk>,
    cache_clock: u64,
}

fn validate_utf8_and_count_nl(bytes: &[u8]) -> std::result::Result<usize, usize> {
    let mut count = 0usize;
    let mut non_ascii = 0u8;
    let (chunks, remainder) = bytes.as_chunks::<64>();
    for chunk in chunks {
        let mut sum = 0u8;
        let mut or_acc = 0u8;
        for &b in chunk {
            or_acc |= b;
            sum += u8::from(b == b'\n');
        }
        non_ascii |= or_acc;
        count += usize::from(sum);
    }
    for &b in remainder {
        non_ascii |= b;
        count += usize::from(b == b'\n');
    }
    if (non_ascii & 0x80) == 0 {
        return Ok(count);
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => Ok(count),
        Err(err) => Err(err.valid_up_to()),
    }
}

pub(crate) fn count_byte(bytes: &[u8], needle: u8) -> usize {
    let mut count = 0usize;
    let (chunks, remainder) = bytes.as_chunks::<64>();
    for chunk in chunks {
        let mut sum = 0u8;
        for &b in chunk {
            sum += u8::from(b == needle);
        }
        count += usize::from(sum);
    }
    for &b in remainder {
        count += usize::from(b == needle);
    }
    count
}

#[cfg(unix)]
pub(crate) fn read_at_all(file: &File, offset: u64, mut buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;

    let mut total = 0usize;
    let mut cur_off = offset;
    while !buf.is_empty() {
        match file.read_at(buf, cur_off) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                cur_off += n as u64;
                buf = &mut buf[n..];
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

#[cfg(not(unix))]
pub(crate) fn read_at_all(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::io::{Read, Seek, SeekFrom};

    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    let mut total = 0usize;
    while total < buf.len() {
        match cloned.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

pub(crate) fn utf8_safe_prefix_len(bytes: &[u8]) -> usize {
    let n = bytes.len();
    if n == 0 {
        return 0;
    }
    let lookback = n.min(4);
    let start = n - lookback;
    let mut i = n;
    while i > start {
        i -= 1;
        let b = bytes[i];
        if (b & 0xc0) != 0x80 {
            let expected = if b < 0x80 {
                1
            } else if b < 0xc2 {
                return n;
            } else if b < 0xe0 {
                2
            } else if b < 0xf0 {
                3
            } else if b < 0xf5 {
                4
            } else {
                return n;
            };
            if i + expected > n {
                return i;
            }
            return n;
        }
    }
    n
}

fn utf8_split_boundary(bytes: &[u8], pos: usize, max_end: usize) -> usize {
    if let Some(rel) = memchr::memrchr(b'\n', &bytes[pos..max_end]) {
        return pos + rel + 1;
    }
    let safe = utf8_safe_prefix_len(&bytes[pos..max_end]);
    if safe > 0 { pos + safe } else { max_end }
}

fn build_line_ends(bytes: &[u8]) -> Vec<u32> {
    let mut out = Vec::new();
    for pos in memchr::memchr_iter(b'\n', bytes) {
        out.push(pos as u32);
    }
    out
}

fn build_line_ends_gap(buf: &[u8], gap_start: usize, gap_end: usize) -> Vec<u32> {
    let mut out = Vec::new();
    for pos in memchr::memchr_iter(b'\n', &buf[..gap_start]) {
        out.push(pos as u32);
    }
    let gap_len = gap_end - gap_start;
    for rel in memchr::memchr_iter(b'\n', &buf[gap_end..]) {
        out.push((gap_end + rel - gap_len) as u32);
    }
    out
}

fn load_file_chunk_bytes(file: &File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let got = read_at_all(file, offset, &mut buf)?;
    buf.truncate(got);
    Ok(buf)
}

fn load_file_chunk_string(file: &File, offset: u64, len: usize) -> io::Result<String> {
    let buf = load_file_chunk_bytes(file, offset, len)?;
    Ok(match String::from_utf8(buf) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

fn push_mem_str_chunks(text: &str, out: &mut Vec<Chunk>) {
    let bytes = text.as_bytes();
    let n = bytes.len();
    if n == 0 {
        return;
    }
    if n <= CHUNK_TARGET_BYTES {
        let nl = count_byte(bytes, b'\n');
        out.push(Chunk {
            data: ChunkData::Mem(text.to_owned()),
            byte_len: n,
            newlines: nl,
        });
        return;
    }
    let mut pos = 0usize;
    while pos < n {
        let max_end = (pos + CHUNK_TARGET_BYTES).min(n);
        let end = if max_end < n {
            utf8_split_boundary(bytes, pos, max_end)
        } else {
            n
        };
        let sub = &text[pos..end];
        let nl = count_byte(sub.as_bytes(), b'\n');
        out.push(Chunk {
            data: ChunkData::Mem(sub.to_owned()),
            byte_len: sub.len(),
            newlines: nl,
        });
        pos = end;
    }
}

fn push_mem_bytes_chunks(bytes: &[u8], out: &mut Vec<Chunk>) {
    let n = bytes.len();
    let mut pos = 0usize;
    while pos < n {
        let max_end = (pos + CHUNK_TARGET_BYTES).min(n);
        let end = if max_end < n {
            utf8_split_boundary(bytes, pos, max_end)
        } else {
            n
        };
        let sub = &bytes[pos..end];
        let text = match std::str::from_utf8(sub) {
            Ok(s) => s.to_owned(),
            Err(_) => String::from_utf8_lossy(sub).into_owned(),
        };
        let nl = count_byte(text.as_bytes(), b'\n');
        let blen = text.len();
        out.push(Chunk {
            data: ChunkData::Mem(text),
            byte_len: blen,
            newlines: nl,
        });
        pos = end;
    }
}

pub fn index_range_from_file(
    file: &File,
    start_off: u64,
    max_bytes: u64,
    file_size: u64,
) -> Result<IndexBatch> {
    let mut slab = Vec::new();
    index_range_with_slab(file, start_off, max_bytes, file_size, &mut slab)
}

fn index_range_with_slab(
    file: &File,
    start_off: u64,
    max_bytes: u64,
    file_size: u64,
    slab: &mut Vec<u8>,
) -> Result<IndexBatch> {
    let mut chunks = Vec::new();
    if start_off >= file_size {
        return Ok(IndexBatch {
            start_file_off: start_off,
            chunks,
            next_file_off: file_size,
            done: true,
            ends_with_nl: false,
            valid_utf8: true,
            invalid_utf8_offset: None,
        });
    }
    let stop_off = if max_bytes == 0 || file_size - start_off <= max_bytes {
        file_size
    } else {
        start_off + max_bytes
    };
    let slab_cap = (stop_off - start_off)
        .max(4)
        .min(file_size - start_off)
        .min(SCAN_SLAB_BYTES as u64) as usize;
    if slab.len() < slab_cap {
        slab.resize(slab_cap, 0);
    }
    let mut file_off = start_off;
    let mut last_byte = 0u8;
    let mut any_bytes = false;

    while file_off < stop_off {
        let rem = stop_off - file_off;
        let want = if stop_off < file_size {
            rem.max(4)
                .min(file_size - file_off)
                .min(SCAN_SLAB_BYTES as u64) as usize
        } else {
            rem.min(SCAN_SLAB_BYTES as u64) as usize
        };
        if slab.len() < want {
            slab.resize(want, 0);
        }
        let got = read_at_all(file, file_off, &mut slab[..want])?;
        if got == 0 {
            return Ok(IndexBatch {
                start_file_off: start_off,
                chunks,
                next_file_off: file_size,
                done: true,
                ends_with_nl: any_bytes && last_byte == b'\n',
                valid_utf8: true,
                invalid_utf8_offset: None,
            });
        }
        let at_eof = file_off + got as u64 >= file_size;
        let mut safe = if at_eof {
            got
        } else {
            let sp = utf8_safe_prefix_len(&slab[..got]);
            if sp == 0 { got } else { sp }
        };
        if !at_eof
            && safe > CHUNK_TARGET_BYTES
            && let Some(last_nl) = memchr::memrchr(b'\n', &slab[..safe])
            && last_nl + 1 >= safe / 2
        {
            safe = last_nl + 1;
        }
        let view = &slab[..safe];
        let mut pos = 0usize;
        let slab_start_chunk_len = chunks.len();
        while pos < safe {
            let max_end = (pos + CHUNK_TARGET_BYTES).min(safe);
            let end = if max_end < safe {
                utf8_split_boundary(view, pos, max_end)
            } else {
                safe
            };
            let sub = &view[pos..end];
            let nl = match validate_utf8_and_count_nl(sub) {
                Ok(n) => n,
                Err(valid_up_to) => {
                    chunks.truncate(slab_start_chunk_len);
                    return Ok(IndexBatch {
                        start_file_off: start_off,
                        chunks,
                        next_file_off: file_off,
                        done: true,
                        ends_with_nl: any_bytes && last_byte == b'\n',
                        valid_utf8: false,
                        invalid_utf8_offset: Some(file_off + pos as u64 + valid_up_to as u64),
                    });
                }
            };
            chunks.push(IndexedChunkMeta {
                offset: file_off + pos as u64,
                len: end - pos,
                newlines: nl,
            });
            last_byte = view[end - 1];
            any_bytes = true;
            pos = end;
        }
        file_off += safe as u64;
        if file_off >= stop_off {
            break;
        }
    }

    Ok(IndexBatch {
        start_file_off: start_off,
        chunks,
        next_file_off: file_off,
        done: file_off >= file_size,
        ends_with_nl: any_bytes && last_byte == b'\n',
        valid_utf8: true,
        invalid_utf8_offset: None,
    })
}

fn create_sibling_temp(target: &Path) -> io::Result<(PathBuf, File)> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let fname = target.file_name().and_then(|n| n.to_str()).unwrap_or("rim");
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{fname}.rimtmp.{pid}.{seq}"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "failed to create unique temporary file",
    ))
}

impl TextStore {
    pub fn empty() -> Self {
        let mut store = Self {
            source_path: None,
            read_file: None,
            index_state: IndexState::Complete,
            active_gap_chunk: None,
            gap_buf: Vec::new(),
            gap_start: 0,
            gap_end: 0,
            chunks: Vec::new(),
            super_bytes: Vec::new(),
            super_newlines: Vec::new(),
            total_bytes: 0,
            total_newlines: 0,
            ends_with_nl: false,
            cache: Vec::new(),
            cache_clock: 0,
        };
        store.rebuild_index();
        store
    }

    pub fn from_text(text: &str) -> Self {
        let mut store = Self::empty();
        store.chunks.clear();
        if !text.is_empty() {
            push_mem_str_chunks(text, &mut store.chunks);
        }
        store.rebuild_index();
        store.ends_with_nl = text.as_bytes().last() == Some(&b'\n');
        store
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut store = Self::empty();
        store.chunks.clear();
        if !bytes.is_empty() {
            push_mem_bytes_chunks(bytes, &mut store.chunks);
        }
        store.rebuild_index();
        store.ends_with_nl = bytes.last() == Some(&b'\n');
        store
    }

    pub fn open(path: &Path, mode: OpenMode) -> Result<(Self, bool, u64)> {
        let file = File::open(path)?;
        let fsize = file.metadata()?.len();
        if fsize < LARGE_FILE_THRESHOLD as u64 {
            let mut buf = vec![0u8; fsize as usize];
            let got = read_at_all(&file, 0, &mut buf)?;
            buf.truncate(got);
            drop(file);
            if let Err(err) = std::str::from_utf8(&buf) {
                return Err(TextError::InvalidUtf8 {
                    offset: err.valid_up_to() as u64,
                });
            }
            let hash = fnv1a_hash(&buf);
            let ends_nl = buf.last() == Some(&b'\n');
            let mut store = if buf.len() <= CHUNK_TARGET_BYTES {
                let nl = count_byte(&buf, b'\n');
                let text = String::from_utf8(buf).map_err(|err| TextError::InvalidUtf8 {
                    offset: err.utf8_error().valid_up_to() as u64,
                })?;
                let blen = text.len();
                let mut st = Self::empty();
                st.chunks.clear();
                if blen > 0 {
                    st.chunks.push(Chunk {
                        data: ChunkData::Mem(text),
                        byte_len: blen,
                        newlines: nl,
                    });
                }
                st.rebuild_index();
                st.ends_with_nl = ends_nl;
                st
            } else {
                let text = String::from_utf8(buf).map_err(|err| TextError::InvalidUtf8 {
                    offset: err.utf8_error().valid_up_to() as u64,
                })?;
                Self::from_text(&text)
            };
            store.source_path = Some(path.to_path_buf());
            return Ok((store, true, hash));
        }

        let init_limit = if mode == OpenMode::Lazy && fsize > INITIAL_INDEX_BYTES as u64 {
            INITIAL_INDEX_BYTES as u64
        } else {
            0
        };
        let batch = index_range_from_file(&file, 0, init_limit, fsize)?;
        if !batch.valid_utf8 {
            return Err(TextError::InvalidUtf8 {
                offset: batch.invalid_utf8_offset.unwrap_or(batch.next_file_off),
            });
        }
        let cap_chunks = if batch.done {
            batch.chunks.len() + 1
        } else {
            (fsize / CHUNK_TARGET_BYTES as u64) as usize + 16
        };
        let mut chunks = Vec::with_capacity(cap_chunks);
        for meta in &batch.chunks {
            chunks.push(Chunk {
                data: ChunkData::File {
                    offset: meta.offset,
                    len: meta.len,
                },
                byte_len: meta.len,
                newlines: meta.newlines,
            });
        }
        let index_state = if batch.done {
            IndexState::Complete
        } else {
            IndexState::Partial {
                indexed_file_off: batch.next_file_off,
                file_size: fsize,
            }
        };
        let mut store = Self {
            source_path: Some(path.to_path_buf()),
            read_file: Some(file),
            index_state,
            active_gap_chunk: None,
            gap_buf: Vec::new(),
            gap_start: 0,
            gap_end: 0,
            chunks,
            super_bytes: Vec::new(),
            super_newlines: Vec::new(),
            total_bytes: 0,
            total_newlines: 0,
            ends_with_nl: batch.ends_with_nl,
            cache: Vec::new(),
            cache_clock: 0,
        };
        store.rebuild_index();
        Ok((store, false, 0))
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    pub fn set_source_path(&mut self, path: Option<PathBuf>) {
        self.source_path = path;
    }

    pub fn index_state(&self) -> IndexState {
        self.index_state
    }

    pub fn is_indexing(&self) -> bool {
        matches!(self.index_state, IndexState::Partial { .. })
    }

    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn total_newlines(&self) -> usize {
        self.total_newlines
    }

    pub fn ends_with_nl(&self) -> bool {
        self.ends_with_nl
    }

    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub fn line_count(&self) -> usize {
        if self.total_bytes == 0 {
            return 1;
        }
        if self.ends_with_nl {
            if self.total_newlines == 0 {
                1
            } else {
                self.total_newlines
            }
        } else {
            self.total_newlines + 1
        }
    }

    pub fn append_index_batch(&mut self, batch: IndexBatch) -> Result<bool> {
        let IndexState::Partial {
            indexed_file_off,
            file_size,
        } = self.index_state
        else {
            return Ok(false);
        };
        if batch.start_file_off != indexed_file_off {
            return Ok(false);
        }
        if !batch.valid_utf8 {
            self.index_state = IndexState::Complete;
            return Err(TextError::InvalidUtf8 {
                offset: batch.invalid_utf8_offset.unwrap_or(batch.next_file_off),
            });
        }
        let added = batch.chunks.len();
        for meta in batch.chunks {
            let ci = self.chunks.len();
            self.chunks.push(Chunk {
                data: ChunkData::File {
                    offset: meta.offset,
                    len: meta.len,
                },
                byte_len: meta.len,
                newlines: meta.newlines,
            });
            self.total_bytes += meta.len as u64;
            self.total_newlines += meta.newlines;
            let sb = ci / CHUNK_SUPER_SIZE;
            if sb == self.super_bytes.len() {
                self.super_bytes.push(self.total_bytes);
                self.super_newlines.push(self.total_newlines);
            } else {
                self.super_bytes[sb] = self.total_bytes;
                self.super_newlines[sb] = self.total_newlines;
            }
        }
        if added > 0 {
            self.ends_with_nl = batch.ends_with_nl;
        }
        if batch.done || batch.next_file_off >= file_size {
            self.index_state = IndexState::Complete;
        } else {
            self.index_state = IndexState::Partial {
                indexed_file_off: batch.next_file_off,
                file_size,
            };
        }
        Ok(added > 0 || batch.done)
    }

    pub fn index_next_batch(&mut self) -> Result<bool> {
        let IndexState::Partial {
            indexed_file_off,
            file_size,
        } = self.index_state
        else {
            return Ok(false);
        };
        let mut slab = Vec::new();
        let batch = {
            let Some(file) = self.ensure_file()? else {
                self.index_state = IndexState::Complete;
                return Ok(false);
            };
            index_range_with_slab(
                file,
                indexed_file_off,
                INDEX_BATCH_BYTES as u64,
                file_size,
                &mut slab,
            )?
        };
        self.append_index_batch(batch)
    }

    pub fn finish_indexing(&mut self) -> Result<()> {
        let IndexState::Partial {
            indexed_file_off,
            file_size,
        } = self.index_state
        else {
            return Ok(());
        };
        if self.ensure_file()?.is_none() {
            self.index_state = IndexState::Complete;
            return Ok(());
        }
        let mut slab = vec![0u8; SCAN_SLAB_BYTES];
        let mut file_off = indexed_file_off;
        let mut last_byte = if self.ends_with_nl { b'\n' } else { 0u8 };
        let mut any_bytes = self.total_bytes > 0;

        while file_off < file_size {
            let rem = file_size - file_off;
            let want = rem.min(SCAN_SLAB_BYTES as u64) as usize;
            let file = self
                .read_file
                .as_ref()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing backing file"))?;
            let got = read_at_all(file, file_off, &mut slab[..want])?;
            if got == 0 {
                break;
            }
            let at_eof = file_off + got as u64 >= file_size;
            let mut safe = if at_eof {
                got
            } else {
                let sp = utf8_safe_prefix_len(&slab[..got]);
                if sp == 0 { got } else { sp }
            };
            if !at_eof
                && safe > CHUNK_TARGET_BYTES
                && let Some(last_nl) = memchr::memrchr(b'\n', &slab[..safe])
                && last_nl + 1 >= safe / 2
            {
                safe = last_nl + 1;
            }
            let view = &slab[..safe];
            let mut pos = 0usize;
            while pos < safe {
                let max_end = (pos + CHUNK_TARGET_BYTES).min(safe);
                let end = if max_end < safe {
                    utf8_split_boundary(view, pos, max_end)
                } else {
                    safe
                };
                let sub = &view[pos..end];
                let nl = match validate_utf8_and_count_nl(sub) {
                    Ok(n) => n,
                    Err(valid_up_to) => {
                        self.index_state = IndexState::Complete;
                        self.ends_with_nl = any_bytes && last_byte == b'\n';
                        return Err(TextError::InvalidUtf8 {
                            offset: file_off + pos as u64 + valid_up_to as u64,
                        });
                    }
                };
                let len = end - pos;
                let ci = self.chunks.len();
                self.chunks.push(Chunk {
                    data: ChunkData::File {
                        offset: file_off + pos as u64,
                        len,
                    },
                    byte_len: len,
                    newlines: nl,
                });
                self.total_bytes += len as u64;
                self.total_newlines += nl;
                let sb = ci / CHUNK_SUPER_SIZE;
                if sb == self.super_bytes.len() {
                    self.super_bytes.push(self.total_bytes);
                    self.super_newlines.push(self.total_newlines);
                } else {
                    self.super_bytes[sb] = self.total_bytes;
                    self.super_newlines[sb] = self.total_newlines;
                }
                last_byte = view[end - 1];
                any_bytes = true;
                pos = end;
            }
            file_off += safe as u64;
        }
        self.ends_with_nl = any_bytes && last_byte == b'\n';
        self.index_state = IndexState::Complete;
        Ok(())
    }

    pub(crate) fn ensure_file(&mut self) -> io::Result<Option<&File>> {
        if self.read_file.is_none() {
            let Some(path) = self.source_path.as_ref() else {
                return Ok(None);
            };
            self.read_file = Some(File::open(path)?);
        }
        Ok(self.read_file.as_ref())
    }

    pub(crate) fn read_file_ref(&self) -> Option<&File> {
        self.read_file.as_ref()
    }

    fn rebuild_index(&mut self) {
        if self.chunks.is_empty() {
            self.chunks.push(Chunk {
                data: ChunkData::Mem(String::new()),
                byte_len: 0,
                newlines: 0,
            });
        }
        let n = self.chunks.len();
        let n_sup = n.div_ceil(CHUNK_SUPER_SIZE);
        self.super_bytes = Vec::with_capacity(n_sup);
        self.super_newlines = Vec::with_capacity(n_sup);
        let mut tot_b = 0u64;
        let mut tot_nl = 0usize;
        for sb in 0..n_sup {
            let lo = sb * CHUNK_SUPER_SIZE;
            let hi = (lo + CHUNK_SUPER_SIZE).min(n);
            for chunk in &self.chunks[lo..hi] {
                tot_b += chunk.byte_len as u64;
                tot_nl += chunk.newlines;
            }
            self.super_bytes.push(tot_b);
            self.super_newlines.push(tot_nl);
        }
        self.total_bytes = tot_b;
        self.total_newlines = tot_nl;
    }

    fn find_cache_slot(&self, ci: usize) -> Option<usize> {
        self.cache.iter().position(|c| c.chunk_idx == ci)
    }

    fn invalidate_cache_chunk(&mut self, ci: usize) {
        if let Some(slot) = self.find_cache_slot(ci) {
            self.cache.swap_remove(slot);
        }
    }

    fn put_cache_entry(&mut self, ci: usize, text: String, line_ends: Vec<u32>) {
        self.cache_clock += 1;
        let stamp = self.cache_clock;
        if let Some(slot) = self.find_cache_slot(ci) {
            self.cache[slot] = CachedChunk {
                chunk_idx: ci,
                text,
                line_ends,
                stamp,
            };
            return;
        }
        if self.cache.len() < CHUNK_CACHE_SLOTS {
            self.cache.push(CachedChunk {
                chunk_idx: ci,
                text,
                line_ends,
                stamp,
            });
            return;
        }
        let mut evict = 0usize;
        let mut min_stamp = self.cache[0].stamp;
        for (i, entry) in self.cache.iter().enumerate().skip(1) {
            if entry.stamp < min_stamp {
                min_stamp = entry.stamp;
                evict = i;
            }
        }
        self.cache[evict] = CachedChunk {
            chunk_idx: ci,
            text,
            line_ends,
            stamp,
        };
    }

    pub fn ensure_chunk(&mut self, ci: usize) -> Result<()> {
        if ci >= self.chunks.len() {
            return Ok(());
        }
        if let Some(slot) = self.find_cache_slot(ci) {
            self.cache_clock += 1;
            self.cache[slot].stamp = self.cache_clock;
            return Ok(());
        }
        match &self.chunks[ci].data {
            ChunkData::Mem(text) => {
                let ends = build_line_ends(text.as_bytes());
                self.put_cache_entry(ci, String::new(), ends);
            }
            ChunkData::Gap => {
                let ends = build_line_ends_gap(&self.gap_buf, self.gap_start, self.gap_end);
                self.put_cache_entry(ci, String::new(), ends);
            }
            ChunkData::File { offset, len } => {
                let (offset, len) = (*offset, *len);
                let Some(file) = self.ensure_file()? else {
                    return Ok(());
                };
                let raw = load_file_chunk_string(file, offset, len)?;
                let ends = build_line_ends(raw.as_bytes());
                self.put_cache_entry(ci, raw, ends);
            }
        }
        Ok(())
    }

    pub fn ensure_chunk_range(&mut self, ci0: usize, ci1: usize) -> Result<()> {
        if self.chunks.is_empty() {
            return Ok(());
        }
        let last = self.chunks.len() - 1;
        let lo = ci0.min(last);
        let hi = ci1.min(last);
        if lo > hi {
            return Ok(());
        }
        let need_file = (lo..=hi).any(|ci| {
            self.find_cache_slot(ci).is_none()
                && matches!(self.chunks[ci].data, ChunkData::File { .. })
        });
        if need_file {
            let _ = self.ensure_file()?;
        }
        for ci in lo..=hi {
            self.ensure_chunk(ci)?;
        }
        Ok(())
    }

    pub fn ensure_lines(&mut self, start_line: usize, end_line: usize) -> Result<()> {
        let total = self.line_count();
        if total == 0 || self.chunks.is_empty() {
            return Ok(());
        }
        let lo_l = start_line.min(total - 1);
        let hi_l = end_line.min(total - 1);
        let ci0 = if lo_l == 0 {
            0
        } else if lo_l - 1 < self.total_newlines {
            self.locate_newline_chunk(lo_l - 1).0
        } else {
            self.chunks.len() - 1
        };
        let ci1 = if hi_l < self.total_newlines {
            self.locate_newline_chunk(hi_l).0
        } else {
            self.chunks.len() - 1
        };
        if ci1 >= ci0 && ci1 - ci0 < CHUNK_CACHE_SLOTS {
            self.ensure_chunk_range(ci0, ci1)
        } else {
            self.ensure_chunk(ci0)?;
            if ci1 != ci0 {
                self.ensure_chunk(ci1)?;
            }
            Ok(())
        }
    }

    fn locate_newline_chunk(&self, nl_idx: usize) -> (usize, usize, u64) {
        let n_sup = self.super_newlines.len();
        let sb = self.super_newlines.partition_point(|&v| v <= nl_idx);
        let mut cum_nl = if sb > 0 && sb <= n_sup {
            self.super_newlines[sb - 1]
        } else {
            0
        };
        let mut cum_b = if sb > 0 && sb <= n_sup {
            self.super_bytes[sb - 1]
        } else {
            0
        };
        let lo = sb * CHUNK_SUPER_SIZE;
        let hi = (lo + CHUNK_SUPER_SIZE).min(self.chunks.len());
        for (offset, chunk) in self.chunks[lo..hi].iter().enumerate() {
            let cn = chunk.newlines;
            if cum_nl + cn > nl_idx {
                return (lo + offset, nl_idx - cum_nl, cum_b);
            }
            cum_nl += cn;
            cum_b += chunk.byte_len as u64;
        }
        let last = self.chunks.len().saturating_sub(1);
        (last, 0, self.total_bytes)
    }

    pub fn locate_byte(&self, byte_pos: u64) -> (usize, usize) {
        if self.chunks.is_empty() {
            return (0, 0);
        }
        if byte_pos >= self.total_bytes {
            let last = self.chunks.len() - 1;
            return (last, self.chunks[last].byte_len);
        }
        let n_sup = self.super_bytes.len();
        let sb = self.super_bytes.partition_point(|&v| v <= byte_pos);
        let mut cum_b = if sb > 0 && sb <= n_sup {
            self.super_bytes[sb - 1]
        } else {
            0
        };
        let lo = sb * CHUNK_SUPER_SIZE;
        let hi = (lo + CHUNK_SUPER_SIZE).min(self.chunks.len());
        for (offset, chunk) in self.chunks[lo..hi].iter().enumerate() {
            let clen = chunk.byte_len as u64;
            if cum_b + clen > byte_pos {
                return (lo + offset, (byte_pos - cum_b) as usize);
            }
            cum_b += clen;
        }
        let last = self.chunks.len() - 1;
        (last, self.chunks[last].byte_len)
    }

    pub fn chunk_start_line(&self, target_ci: usize) -> usize {
        let full_sb = target_ci / CHUNK_SUPER_SIZE;
        let mut line = if full_sb > 0 && full_sb <= self.super_newlines.len() {
            self.super_newlines[full_sb - 1]
        } else {
            0
        };
        let lo = full_sb * CHUNK_SUPER_SIZE;
        for chunk in &self.chunks[lo..target_ci.min(self.chunks.len())] {
            line += chunk.newlines;
        }
        line
    }

    pub fn line_of_byte(&mut self, byte_pos: u64) -> Result<usize> {
        let clamped = byte_pos.min(self.total_bytes);
        let n_sup = self.super_bytes.len();
        let sb = self.super_bytes.partition_point(|&v| v <= clamped);
        let mut cum_b = if sb > 0 && sb <= n_sup {
            self.super_bytes[sb - 1]
        } else {
            0
        };
        let mut cum_nl = if sb > 0 && sb <= n_sup {
            self.super_newlines[sb - 1]
        } else {
            0
        };
        let lo = sb * CHUNK_SUPER_SIZE;
        let hi = (lo + CHUNK_SUPER_SIZE).min(self.chunks.len());
        for ci in lo..hi {
            let clen = self.chunks[ci].byte_len as u64;
            if cum_b + clen > clamped {
                let off = (clamped - cum_b) as usize;
                self.ensure_chunk(ci)?;
                let inside = self.count_nl_before(ci, off);
                let total_l = self.line_count();
                let ln = cum_nl + inside;
                return Ok(ln.min(total_l.saturating_sub(1)));
            }
            cum_b += clen;
            cum_nl += self.chunks[ci].newlines;
        }
        Ok(self.line_count().saturating_sub(1))
    }

    fn count_nl_before(&self, ci: usize, off: usize) -> usize {
        if let Some(slot) = self.find_cache_slot(ci) {
            return self.cache[slot]
                .line_ends
                .partition_point(|&v| (v as usize) < off);
        }
        match &self.chunks[ci].data {
            ChunkData::Mem(text) => {
                let lim = off.min(text.len());
                count_byte(&text.as_bytes()[..lim], b'\n')
            }
            ChunkData::Gap => {
                let lim1 = off.min(self.gap_start);
                let mut n = count_byte(&self.gap_buf[..lim1], b'\n');
                if off > self.gap_start {
                    let rem = off - self.gap_start;
                    let lim2 = (self.gap_end + rem).min(self.gap_buf.len());
                    n += count_byte(&self.gap_buf[self.gap_end..lim2], b'\n');
                }
                n
            }
            ChunkData::File { .. } => 0,
        }
    }

    fn chunk_nl_offset_cached(&self, ci: usize, rel_nl: usize) -> usize {
        if let Some(slot) = self.find_cache_slot(ci)
            && let Some(&pos) = self.cache[slot].line_ends.get(rel_nl)
        {
            return pos as usize;
        }
        match &self.chunks[ci].data {
            ChunkData::Mem(text) => memchr::memchr_iter(b'\n', text.as_bytes())
                .nth(rel_nl)
                .unwrap_or(text.len()),
            ChunkData::Gap => {
                let mut seen = 0usize;
                for pos in memchr::memchr_iter(b'\n', &self.gap_buf[..self.gap_start]) {
                    if seen == rel_nl {
                        return pos;
                    }
                    seen += 1;
                }
                let gap_len = self.gap_end - self.gap_start;
                for rel in memchr::memchr_iter(b'\n', &self.gap_buf[self.gap_end..]) {
                    if seen == rel_nl {
                        return self.gap_end + rel - gap_len;
                    }
                    seen += 1;
                }
                self.chunks[ci].byte_len
            }
            ChunkData::File { .. } => self.chunks[ci].byte_len,
        }
    }

    fn gap_byte(&self, off: usize) -> Option<u8> {
        if off < self.gap_start {
            return self.gap_buf.get(off).copied();
        }
        let phys = self.gap_end + (off - self.gap_start);
        self.gap_buf.get(phys).copied()
    }

    fn chunk_byte_cached(&self, ci: usize, off: usize) -> Option<u8> {
        let chunk = self.chunks.get(ci)?;
        match &chunk.data {
            ChunkData::Mem(text) => text.as_bytes().get(off).copied(),
            ChunkData::Gap => self.gap_byte(off),
            ChunkData::File { .. } => {
                let slot = self.find_cache_slot(ci)?;
                self.cache[slot].text.as_bytes().get(off).copied()
            }
        }
    }

    fn append_gap_slice(&self, start: usize, end: usize, out: &mut Vec<u8>) {
        if end <= start {
            return;
        }
        let logical_len = self.gap_buf.len() - (self.gap_end - self.gap_start);
        let a = start.min(logical_len);
        let b = end.min(logical_len);
        if b <= a {
            return;
        }
        if a < self.gap_start {
            let hi1 = b.min(self.gap_start);
            if hi1 > a {
                out.extend_from_slice(&self.gap_buf[a..hi1]);
            }
        }
        if b > self.gap_start {
            let lo2 = a.saturating_sub(self.gap_start);
            let hi2 = b - self.gap_start;
            if hi2 > lo2 {
                out.extend_from_slice(&self.gap_buf[self.gap_end + lo2..self.gap_end + hi2]);
            }
        }
    }

    fn append_chunk_slice_cached(&self, ci: usize, start: usize, end: usize, out: &mut Vec<u8>) {
        if end <= start || ci >= self.chunks.len() {
            return;
        }
        match &self.chunks[ci].data {
            ChunkData::Mem(text) => {
                let b = text.as_bytes();
                let a = start.min(b.len());
                let e = end.min(b.len());
                if e > a {
                    out.extend_from_slice(&b[a..e]);
                }
            }
            ChunkData::Gap => self.append_gap_slice(start, end, out),
            ChunkData::File { .. } => {
                if let Some(slot) = self.find_cache_slot(ci) {
                    let b = self.cache[slot].text.as_bytes();
                    let a = start.min(b.len());
                    let e = end.min(b.len());
                    if e > a {
                        out.extend_from_slice(&b[a..e]);
                    }
                }
            }
        }
    }

    fn line_chunk_endpoints(&self, line_idx: usize) -> (usize, usize, usize, usize) {
        let (start_ci, start_off) = if line_idx > 0 {
            let (pci, prel, _) = self.locate_newline_chunk(line_idx - 1);
            let nl_off = self.chunk_nl_offset_cached(pci, prel);
            if nl_off + 1 < self.chunks[pci].byte_len {
                (pci, nl_off + 1)
            } else if pci + 1 < self.chunks.len() {
                (pci + 1, 0)
            } else {
                (pci, self.chunks[pci].byte_len)
            }
        } else {
            (0, 0)
        };
        let (end_ci, end_off) = if line_idx < self.total_newlines {
            let (eci, erel, _) = self.locate_newline_chunk(line_idx);
            let nl_off = self.chunk_nl_offset_cached(eci, erel);
            (eci, nl_off)
        } else {
            let last = self.chunks.len().saturating_sub(1);
            let off = self.chunks.get(last).map_or(0, |c| c.byte_len);
            (last, off)
        };
        (start_ci, start_off, end_ci, end_off)
    }

    pub fn line_bytes_cached(&self, line_idx: usize) -> Option<&[u8]> {
        let total = self.line_count();
        if total == 0 || line_idx >= total || self.total_bytes == 0 {
            return Some(b"");
        }
        let (start_ci, start_off, end_ci, end_off) = self.line_chunk_endpoints(line_idx);
        if start_ci != end_ci {
            return None;
        }
        if end_off <= start_off {
            return Some(b"");
        }
        match &self.chunks[start_ci].data {
            ChunkData::Mem(text) => {
                let b = text.as_bytes();
                let a = start_off.min(b.len());
                let mut e = end_off.min(b.len());
                if e > a && b[e - 1] == b'\r' {
                    e -= 1;
                }
                Some(&b[a..e])
            }
            ChunkData::File { .. } => {
                let slot = self.find_cache_slot(start_ci)?;
                let b = self.cache[slot].text.as_bytes();
                let a = start_off.min(b.len());
                let mut e = end_off.min(b.len());
                if e > a && b[e - 1] == b'\r' {
                    e -= 1;
                }
                Some(&b[a..e])
            }
            ChunkData::Gap => {
                let logical_len = self.gap_buf.len() - (self.gap_end - self.gap_start);
                let a = start_off.min(logical_len);
                let mut e = end_off.min(logical_len);
                if e <= a {
                    return Some(b"");
                }
                if e <= self.gap_start {
                    if self.gap_buf[e - 1] == b'\r' {
                        e -= 1;
                    }
                    return Some(&self.gap_buf[a..e]);
                }
                if a >= self.gap_start {
                    let pa = self.gap_end + (a - self.gap_start);
                    let mut pe = self.gap_end + (e - self.gap_start);
                    if pe > pa && self.gap_buf[pe - 1] == b'\r' {
                        pe -= 1;
                    }
                    return Some(&self.gap_buf[pa..pe]);
                }
                None
            }
        }
    }

    pub fn line_str_cached(&self, line_idx: usize) -> Option<&str> {
        let bytes = self.line_bytes_cached(line_idx)?;
        std::str::from_utf8(bytes).ok()
    }

    pub fn copy_line_bytes_into(&self, line_idx: usize, out: &mut Vec<u8>) {
        out.clear();
        let total = self.line_count();
        if total == 0 || line_idx >= total || self.total_bytes == 0 {
            return;
        }
        let (start_ci, start_off, end_ci, end_off) = self.line_chunk_endpoints(line_idx);
        if start_ci == end_ci {
            if end_off <= start_off {
                return;
            }
            let mut trim_end = end_off;
            if trim_end > start_off && self.chunk_byte_cached(start_ci, trim_end - 1) == Some(b'\r')
            {
                trim_end -= 1;
            }
            if trim_end <= start_off {
                return;
            }
            self.append_chunk_slice_cached(start_ci, start_off, trim_end, out);
            return;
        }
        self.append_chunk_slice_cached(start_ci, start_off, self.chunks[start_ci].byte_len, out);
        for ci in (start_ci + 1)..end_ci {
            self.append_chunk_slice_cached(ci, 0, self.chunks[ci].byte_len, out);
        }
        self.append_chunk_slice_cached(end_ci, 0, end_off, out);
        if out.last() == Some(&b'\r') {
            out.pop();
        }
    }

    pub fn line_cached(&self, line_idx: usize) -> String {
        if let Some(s) = self.line_str_cached(line_idx) {
            return s.to_owned();
        }
        let mut out = Vec::new();
        self.copy_line_bytes_into(line_idx, &mut out);
        match String::from_utf8(out) {
            Ok(s) => s,
            Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
        }
    }

    pub fn line_into(&mut self, line_idx: usize, out: &mut String) -> Result<()> {
        out.clear();
        self.ensure_lines(line_idx, line_idx)?;
        if let Some(s) = self.line_str_cached(line_idx) {
            out.push_str(s);
            return Ok(());
        }
        let mut raw = Vec::new();
        self.copy_line_bytes_into(line_idx, &mut raw);
        match std::str::from_utf8(&raw) {
            Ok(s) => out.push_str(s),
            Err(_) => out.push_str(&String::from_utf8_lossy(&raw)),
        }
        Ok(())
    }

    pub fn line(&mut self, line_idx: usize) -> Result<String> {
        let mut out = String::new();
        self.line_into(line_idx, &mut out)?;
        Ok(out)
    }

    pub fn line_len_bytes(&mut self, line_idx: usize) -> Result<usize> {
        self.ensure_lines(line_idx, line_idx)?;
        if let Some(bytes) = self.line_bytes_cached(line_idx) {
            return Ok(bytes.len());
        }
        let mut scratch = Vec::new();
        self.copy_line_bytes_into(line_idx, &mut scratch);
        Ok(scratch.len())
    }

    pub fn line_bounds(&mut self, line_idx: usize) -> Result<LineBounds> {
        let total = self.line_count();
        if total == 0 || self.total_bytes == 0 {
            return Ok(LineBounds::default());
        }
        let li = line_idx.min(total - 1);
        self.ensure_lines(li, li)?;
        let start_b = if li == 0 {
            0
        } else {
            let (pci, prel, p_base) = self.locate_newline_chunk(li - 1);
            p_base + self.chunk_nl_offset_cached(pci, prel) as u64 + 1
        };
        let (raw_end_b, full_end_b) = if li < self.total_newlines {
            let (eci, erel, e_base) = self.locate_newline_chunk(li);
            let nl_b = e_base + self.chunk_nl_offset_cached(eci, erel) as u64;
            (nl_b, nl_b + 1)
        } else {
            (self.total_bytes, self.total_bytes)
        };
        let mut content_end_b = raw_end_b;
        if content_end_b > start_b {
            let (bci, boff) = self.locate_byte(content_end_b - 1);
            self.ensure_chunk(bci)?;
            if self.chunk_byte_cached(bci, boff) == Some(b'\r') {
                content_end_b -= 1;
            }
        }
        Ok(LineBounds {
            start: start_b,
            content_end: content_end_b,
            full_end: full_end_b,
        })
    }

    fn gap_to_string(&self) -> String {
        let tail_len = self.gap_buf.len() - self.gap_end;
        let mut out = Vec::with_capacity(self.gap_start + tail_len);
        out.extend_from_slice(&self.gap_buf[..self.gap_start]);
        out.extend_from_slice(&self.gap_buf[self.gap_end..]);
        match String::from_utf8(out) {
            Ok(s) => s,
            Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
        }
    }

    fn gap_to_vec(&self) -> Vec<u8> {
        let tail_len = self.gap_buf.len() - self.gap_end;
        let mut out = Vec::with_capacity(self.gap_start + tail_len);
        out.extend_from_slice(&self.gap_buf[..self.gap_start]);
        out.extend_from_slice(&self.gap_buf[self.gap_end..]);
        out
    }

    fn flatten_gap_chunk(&mut self, ci: usize) {
        if ci >= self.chunks.len() {
            return;
        }
        if matches!(self.chunks[ci].data, ChunkData::Gap) {
            let flat = self.gap_to_string();
            let blen = flat.len();
            let nl = self.chunks[ci].newlines;
            self.chunks[ci] = Chunk {
                data: ChunkData::Mem(flat),
                byte_len: blen,
                newlines: nl,
            };
            self.gap_buf.clear();
            self.gap_start = 0;
            self.gap_end = 0;
            self.invalidate_cache_chunk(ci);
        }
        if self.active_gap_chunk == Some(ci) {
            self.active_gap_chunk = None;
        }
    }

    pub fn flatten_active_gap(&mut self) {
        if let Some(ci) = self.active_gap_chunk {
            self.flatten_gap_chunk(ci);
        }
    }

    fn materialize_chunk(&mut self, ci: usize) -> Result<()> {
        if ci >= self.chunks.len() {
            return Ok(());
        }
        match self.chunks[ci].data {
            ChunkData::Mem(_) => Ok(()),
            ChunkData::Gap => {
                self.flatten_gap_chunk(ci);
                Ok(())
            }
            ChunkData::File { offset, len } => {
                let raw = if let Some(slot) = self.find_cache_slot(ci) {
                    self.cache[slot].text.clone()
                } else {
                    let Some(file) = self.ensure_file()? else {
                        return Ok(());
                    };
                    load_file_chunk_string(file, offset, len)?
                };
                let nl = count_byte(raw.as_bytes(), b'\n');
                let blen = raw.len();
                self.chunks[ci] = Chunk {
                    data: ChunkData::Mem(raw),
                    byte_len: blen,
                    newlines: nl,
                };
                self.invalidate_cache_chunk(ci);
                Ok(())
            }
        }
    }

    fn ensure_gap_chunk(&mut self, ci: usize, at_off: usize, extra_need: usize) -> Result<()> {
        if let Some(prev) = self.active_gap_chunk
            && prev != ci
        {
            self.flatten_gap_chunk(prev);
        }
        if matches!(self.chunks[ci].data, ChunkData::Gap) {
            self.active_gap_chunk = Some(ci);
            return Ok(());
        }
        self.materialize_chunk(ci)?;
        let old_nl = self.chunks[ci].newlines;
        let old_len = self.chunks[ci].byte_len;
        let slack = (extra_need + GAP_SLACK).max(GAP_SLACK);
        self.gap_buf.clear();
        self.gap_buf.reserve(old_len + slack);
        let split = at_off.min(old_len);
        if let ChunkData::Mem(text) = &self.chunks[ci].data {
            let v = text.as_bytes();
            self.gap_buf.extend_from_slice(&v[..split]);
            self.gap_buf.resize(split + slack, 0);
            self.gap_buf.extend_from_slice(&v[split..old_len]);
        } else {
            self.gap_buf.resize(slack, 0);
        }
        self.gap_start = split;
        self.gap_end = split + slack;
        self.chunks[ci] = Chunk {
            data: ChunkData::Gap,
            byte_len: old_len,
            newlines: old_nl,
        };
        self.active_gap_chunk = Some(ci);
        self.invalidate_cache_chunk(ci);
        Ok(())
    }

    fn read_chunk_bytes(&mut self, ci: usize) -> Result<Vec<u8>> {
        if ci >= self.chunks.len() {
            return Ok(Vec::new());
        }
        match &self.chunks[ci].data {
            ChunkData::Mem(text) => Ok(text.as_bytes().to_vec()),
            ChunkData::Gap => Ok(self.gap_to_vec()),
            ChunkData::File { offset, len } => {
                let (offset, len) = (*offset, *len);
                if let Some(slot) = self.find_cache_slot(ci) {
                    return Ok(self.cache[slot].text.as_bytes().to_vec());
                }
                let Some(file) = self.ensure_file()? else {
                    return Ok(Vec::new());
                };
                Ok(load_file_chunk_bytes(file, offset, len)?)
            }
        }
    }

    fn update_ends_with_nl_mem(&mut self) {
        if self.total_bytes == 0 {
            self.ends_with_nl = false;
            return;
        }
        for ci in (0..self.chunks.len()).rev() {
            if self.chunks[ci].byte_len > 0 {
                match &self.chunks[ci].data {
                    ChunkData::Mem(text) => {
                        self.ends_with_nl = text.as_bytes().last() == Some(&b'\n');
                        return;
                    }
                    ChunkData::Gap => {
                        self.ends_with_nl =
                            self.gap_byte(self.chunks[ci].byte_len - 1) == Some(b'\n');
                        return;
                    }
                    ChunkData::File { .. } => return,
                }
            }
        }
        self.ends_with_nl = false;
    }

    fn refresh_ends_with_nl(&mut self) -> Result<()> {
        if self.total_bytes == 0 {
            self.ends_with_nl = false;
            return Ok(());
        }
        for ci in (0..self.chunks.len()).rev() {
            if self.chunks[ci].byte_len > 0 {
                self.ensure_chunk(ci)?;
                self.ends_with_nl =
                    self.chunk_byte_cached(ci, self.chunks[ci].byte_len - 1) == Some(b'\n');
                return Ok(());
            }
        }
        self.ends_with_nl = false;
        Ok(())
    }

    fn splice_chunks(&mut self, ci0: usize, ci1: usize, replacement_bytes: &[u8]) {
        let mut new_chunks = Vec::new();
        if !replacement_bytes.is_empty() {
            push_mem_bytes_chunks(replacement_bytes, &mut new_chunks);
        }
        self.chunks.splice(ci0..=ci1, new_chunks);
        self.active_gap_chunk = None;
        self.gap_buf.clear();
        self.gap_start = 0;
        self.gap_end = 0;
        self.cache.clear();
        self.rebuild_index();
    }

    pub fn insert(&mut self, byte_pos: u64, text: &str) -> Result<()> {
        let _ = self.replace_range(byte_pos, byte_pos, text.as_bytes())?;
        Ok(())
    }

    pub fn delete_range(&mut self, byte_start: u64, byte_end: u64) -> Result<Vec<u8>> {
        self.replace_range(byte_start, byte_end, &[])
    }

    pub fn replace_range(
        &mut self,
        byte_start: u64,
        byte_end: u64,
        replacement: &[u8],
    ) -> Result<Vec<u8>> {
        let b0 = byte_start.min(self.total_bytes);
        let b1 = byte_end.min(self.total_bytes);
        let (lo, hi) = if b0 <= b1 { (b0, b1) } else { (b1, b0) };
        if self.chunks.is_empty() {
            self.rebuild_index();
        }
        let (ci0, off0) = self.locate_byte(lo);
        let (ci1, off1) = self.locate_byte(hi);

        if ci0 == ci1 {
            let old_len = self.chunks[ci0].byte_len;
            let old_nl = self.chunks[ci0].newlines;
            let del_len = off1.saturating_sub(off0);
            let rep_len = replacement.len();
            let next_len = (old_len - del_len) + rep_len;
            if next_len <= CHUNK_MAX_BYTES && (next_len > 0 || self.chunks.len() == 1) {
                self.ensure_gap_chunk(ci0, off0, rep_len)?;
                let mut gstart = self.gap_start;
                let mut gend = self.gap_end;
                if off0 < gstart {
                    let dist = gstart - off0;
                    self.gap_buf.copy_within(off0..gstart, gend - dist);
                    gstart = off0;
                    gend -= dist;
                } else if off0 > gstart {
                    let dist = off0 - gstart;
                    self.gap_buf.copy_within(gend..gend + dist, gstart);
                    gstart += dist;
                    gend += dist;
                }
                let (deleted, del_nl) = if del_len > 0 {
                    let del_slice = &self.gap_buf[gend..gend + del_len];
                    let nl = count_byte(del_slice, b'\n');
                    let copy = del_slice.to_vec();
                    gend += del_len;
                    (copy, nl)
                } else {
                    (Vec::new(), 0)
                };
                let avail = gend - gstart;
                if rep_len > avail {
                    let target_gap = (rep_len + GAP_SLACK).max(GAP_SLACK * 2);
                    let add = target_gap - avail;
                    let cur_total = self.gap_buf.len();
                    let tail_len = cur_total - gend;
                    self.gap_buf.resize(cur_total + add, 0);
                    if tail_len > 0 {
                        self.gap_buf.copy_within(gend..gend + tail_len, gend + add);
                    }
                    gend += add;
                }
                if rep_len > 0 {
                    self.gap_buf[gstart..gstart + rep_len].copy_from_slice(replacement);
                    gstart += rep_len;
                }
                self.gap_start = gstart;
                self.gap_end = gend;
                let ins_nl = count_byte(replacement, b'\n');
                let new_nl = (old_nl - del_nl) + ins_nl;
                self.chunks[ci0].byte_len = next_len;
                self.chunks[ci0].newlines = new_nl;
                let sb0 = ci0 / CHUNK_SUPER_SIZE;
                for sb in sb0..self.super_bytes.len() {
                    self.super_bytes[sb] =
                        (self.super_bytes[sb] - old_len as u64) + next_len as u64;
                    self.super_newlines[sb] = (self.super_newlines[sb] - old_nl) + new_nl;
                }
                self.total_bytes = (self.total_bytes - old_len as u64) + next_len as u64;
                self.total_newlines = (self.total_newlines - old_nl) + new_nl;
                self.invalidate_cache_chunk(ci0);
                if ci0 + 1 == self.chunks.len() {
                    self.update_ends_with_nl_mem();
                }
                return Ok(deleted);
            }
            self.flatten_active_gap();
            self.materialize_chunk(ci0)?;
            let mut deleted = Vec::new();
            let mut merged = Vec::with_capacity(next_len);
            if let ChunkData::Mem(text) = &self.chunks[ci0].data {
                let v = text.as_bytes();
                if off1 > off0 {
                    deleted.extend_from_slice(&v[off0..off1]);
                }
                merged.extend_from_slice(&v[..off0]);
                merged.extend_from_slice(replacement);
                merged.extend_from_slice(&v[off1..]);
            }
            self.splice_chunks(ci0, ci0, &merged);
            self.refresh_ends_with_nl()?;
            return Ok(deleted);
        }

        self.flatten_active_gap();
        self.materialize_chunk(ci0)?;
        self.materialize_chunk(ci1)?;
        let mut del_buf = Vec::new();
        let mut merged = Vec::new();
        if let ChunkData::Mem(text) = &self.chunks[ci0].data {
            let v = text.as_bytes();
            merged.extend_from_slice(&v[..off0]);
            del_buf.extend_from_slice(&v[off0..]);
        }
        for mid in (ci0 + 1)..ci1 {
            let mb = self.read_chunk_bytes(mid)?;
            del_buf.extend_from_slice(&mb);
        }
        merged.extend_from_slice(replacement);
        if let ChunkData::Mem(text) = &self.chunks[ci1].data {
            let v = text.as_bytes();
            del_buf.extend_from_slice(&v[..off1]);
            merged.extend_from_slice(&v[off1..]);
        }
        self.splice_chunks(ci0, ci1, &merged);
        self.refresh_ends_with_nl()?;
        Ok(del_buf)
    }

    pub fn extract_bytes(&mut self, byte_start: u64, byte_end: u64) -> Result<Vec<u8>> {
        let b0 = byte_start.min(self.total_bytes);
        let b1 = byte_end.min(self.total_bytes);
        if b1 <= b0 {
            return Ok(Vec::new());
        }
        let (ci0, off0) = self.locate_byte(b0);
        let (ci1, off1) = self.locate_byte(b1);
        let mut out = Vec::with_capacity((b1 - b0) as usize);
        if ci0 == ci1 {
            if matches!(self.chunks[ci0].data, ChunkData::Gap) {
                self.append_gap_slice(off0, off1, &mut out);
            } else {
                let raw = self.read_chunk_bytes(ci0)?;
                let a = off0.min(raw.len());
                let b = off1.min(raw.len());
                if b > a {
                    out.extend_from_slice(&raw[a..b]);
                }
            }
            return Ok(out);
        }
        let first = self.read_chunk_bytes(ci0)?;
        if off0 < first.len() {
            out.extend_from_slice(&first[off0..]);
        }
        for mid in (ci0 + 1)..ci1 {
            let mb = self.read_chunk_bytes(mid)?;
            out.extend_from_slice(&mb);
        }
        let last = self.read_chunk_bytes(ci1)?;
        let end_l = off1.min(last.len());
        if end_l > 0 {
            out.extend_from_slice(&last[..end_l]);
        }
        Ok(out)
    }

    pub fn to_text_cached(&self) -> String {
        let mut out = Vec::with_capacity(self.total_bytes as usize + 1);
        let mut scratch = Vec::new();
        let n = self.line_count();
        for i in 0..n {
            if let Some(line) = self.line_bytes_cached(i) {
                out.extend_from_slice(line);
            } else {
                self.copy_line_bytes_into(i, &mut scratch);
                out.extend_from_slice(&scratch);
            }
            out.push(b'\n');
        }
        match String::from_utf8(out) {
            Ok(s) => s,
            Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
        }
    }

    pub fn write_atomic(&mut self, path: &Path) -> Result<(bool, u64)> {
        self.finish_indexing()?;
        let add_nl = self.total_bytes == 0 || !self.ends_with_nl;
        let out_len = self.total_bytes + u64::from(add_nl);
        let existing_perms = fs::metadata(path).ok().map(|m| m.permissions());

        let (tmp_path, mut tmp_file) = create_sibling_temp(path)?;
        let mut guard = TempFileGuard::new(tmp_path.clone());
        if let Some(perms) = existing_perms {
            fs::set_permissions(&tmp_path, perms)?;
        }

        let is_large_out = out_len >= LARGE_FILE_THRESHOLD as u64;
        let mut hash_buf = if !is_large_out {
            Vec::with_capacity(out_len as usize)
        } else {
            Vec::new()
        };
        let mut new_chunks = if is_large_out {
            Vec::with_capacity(self.chunks.len() + 1)
        } else {
            Vec::new()
        };
        let has_file_chunks = self
            .chunks
            .iter()
            .any(|c| matches!(c.data, ChunkData::File { .. }));
        if has_file_chunks && self.ensure_file()?.is_none() {
            return Err(TextError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                "missing backing file for disk-backed chunks",
            )));
        }

        let mut xfer = if has_file_chunks {
            vec![0u8; SCAN_SLAB_BYTES]
        } else {
            Vec::new()
        };
        let mut written = 0u64;
        let n_chunks = self.chunks.len();
        let mut ci = 0usize;
        while ci < n_chunks {
            match &self.chunks[ci].data {
                ChunkData::Mem(text) => {
                    let chunk_start = written;
                    let clen = self.chunks[ci].byte_len;
                    let cnl = self.chunks[ci].newlines;
                    if !text.is_empty() {
                        tmp_file.write_all(text.as_bytes())?;
                        if !is_large_out {
                            hash_buf.extend_from_slice(text.as_bytes());
                        }
                        written += text.len() as u64;
                    }
                    if is_large_out && clen > 0 {
                        new_chunks.push(Chunk {
                            data: ChunkData::File {
                                offset: chunk_start,
                                len: clen,
                            },
                            byte_len: clen,
                            newlines: cnl,
                        });
                    }
                    ci += 1;
                }
                ChunkData::Gap => {
                    let chunk_start = written;
                    let clen = self.chunks[ci].byte_len;
                    let cnl = self.chunks[ci].newlines;
                    if self.gap_start > 0 {
                        let head = &self.gap_buf[..self.gap_start];
                        tmp_file.write_all(head)?;
                        if !is_large_out {
                            hash_buf.extend_from_slice(head);
                        }
                        written += head.len() as u64;
                    }
                    if self.gap_end < self.gap_buf.len() {
                        let tail = &self.gap_buf[self.gap_end..];
                        tmp_file.write_all(tail)?;
                        if !is_large_out {
                            hash_buf.extend_from_slice(tail);
                        }
                        written += tail.len() as u64;
                    }
                    if is_large_out && clen > 0 {
                        new_chunks.push(Chunk {
                            data: ChunkData::File {
                                offset: chunk_start,
                                len: clen,
                            },
                            byte_len: clen,
                            newlines: cnl,
                        });
                    }
                    ci += 1;
                }
                ChunkData::File { offset, len } => {
                    let run_start_ci = ci;
                    let run_off = *offset;
                    let mut run_len = *len as u64;
                    let mut next_ci = ci + 1;
                    while next_ci < n_chunks {
                        if let ChunkData::File {
                            offset: noff,
                            len: nlen,
                        } = self.chunks[next_ci].data
                            && noff == run_off + run_len
                        {
                            run_len += nlen as u64;
                            next_ci += 1;
                            continue;
                        }
                        break;
                    }
                    let run_written_base = written;
                    let src_file = self.read_file.as_ref().ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "missing backing file")
                    })?;
                    let mut copied = 0u64;
                    while copied < run_len {
                        let rem = run_len - copied;
                        let step = rem.min(SCAN_SLAB_BYTES as u64) as usize;
                        let got = read_at_all(src_file, run_off + copied, &mut xfer[..step])?;
                        if got == 0 {
                            break;
                        }
                        tmp_file.write_all(&xfer[..got])?;
                        if !is_large_out {
                            hash_buf.extend_from_slice(&xfer[..got]);
                        }
                        copied += got as u64;
                        written += got as u64;
                    }
                    if is_large_out {
                        let mut rel_off = 0u64;
                        for chunk in &self.chunks[run_start_ci..next_ci] {
                            let clen = chunk.byte_len;
                            let cnl = chunk.newlines;
                            if clen > 0 {
                                new_chunks.push(Chunk {
                                    data: ChunkData::File {
                                        offset: run_written_base + rel_off,
                                        len: clen,
                                    },
                                    byte_len: clen,
                                    newlines: cnl,
                                });
                                rel_off += clen as u64;
                            }
                        }
                    }
                    ci = next_ci;
                }
            }
        }

        if add_nl {
            tmp_file.write_all(b"\n")?;
            if !is_large_out {
                hash_buf.push(b'\n');
            }
            if is_large_out {
                if let Some(last) = new_chunks.last_mut() {
                    if let ChunkData::File { offset, len } = last.data {
                        last.data = ChunkData::File {
                            offset,
                            len: len + 1,
                        };
                        last.byte_len += 1;
                        last.newlines += 1;
                    }
                } else {
                    new_chunks.push(Chunk {
                        data: ChunkData::File { offset: 0, len: 1 },
                        byte_len: 1,
                        newlines: 1,
                    });
                }
            }
        }

        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, path)?;
        guard.disarm();

        self.read_file = None;
        self.source_path = Some(path.to_path_buf());
        if is_large_out {
            self.chunks = new_chunks;
            self.active_gap_chunk = None;
            self.gap_buf.clear();
            self.gap_start = 0;
            self.gap_end = 0;
            self.cache.clear();
            self.rebuild_index();
            self.ends_with_nl = true;
            return Ok((false, 0));
        }
        if add_nl {
            let _ = self.replace_range(self.total_bytes, self.total_bytes, b"\n")?;
        }
        Ok((true, fnv1a_hash(&hash_buf)))
    }
}
