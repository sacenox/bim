use std::fs::File;

use memchr::memmem;

use crate::buffer::{Buffer, byte_of_char_bytes, char_count_bytes, char_of_byte_from_bytes};
use crate::store::{ChunkData, SCAN_SLAB_BYTES, count_byte, read_at_all};
use crate::{Pos, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub line: usize,
    pub start_col: usize,
    pub end_col: usize,
}

pub fn is_smart_case_sensitive(needle: &str) -> bool {
    needle.as_bytes().iter().any(u8::is_ascii_uppercase)
}

fn match_ascii_ci_at(bytes: &[u8], pos: usize, pat_lower: &[u8]) -> bool {
    for (j, &pj) in pat_lower.iter().enumerate() {
        let c = bytes[pos + j];
        if pj.is_ascii_lowercase() {
            if (c | 0x20) != pj {
                return false;
            }
        } else if c != pj {
            return false;
        }
    }
    true
}

fn byte_rarity(b: u8) -> u8 {
    match b {
        b' ' | b'\t' | b'\n' | b'_' | b'.' | b',' | b';' | b':' | b'(' | b')' | b'e' | b't'
        | b'a' | b'o' | b'i' | b'n' | b's' | b'r' => 0,
        b'h' | b'l' | b'd' | b'c' | b'u' | b'm' | b'f' | b'p' | b'g' | b'w' => 1,
        b'0'..=b'9' => 2,
        b'b' | b'k' | b'v' | b'y' => 3,
        b'j' | b'q' | b'x' | b'z' => 5,
        _ => 4,
    }
}

fn pick_probe_index(pat_lower: &[u8]) -> usize {
    let mut best_idx = 0usize;
    let mut best_score = 0u8;
    for (i, &b) in pat_lower.iter().enumerate() {
        let score = byte_rarity(b);
        if score > best_score {
            best_score = score;
            best_idx = i;
            if score == 5 {
                break;
            }
        }
    }
    best_idx
}

fn find_first_ascii_ci(bytes: &[u8], pat_lower: &[u8]) -> Option<usize> {
    let n = bytes.len();
    let plen = pat_lower.len();
    if plen == 0 || n < plen {
        return None;
    }
    let limit = n - plen + 1;
    let probe_idx = pick_probe_index(pat_lower);
    let pb = pat_lower[probe_idx];
    let mut i = 0usize;
    if pb.is_ascii_lowercase() {
        let pb_upper = pb.to_ascii_uppercase();
        while i < limit {
            let rel = memchr::memchr2(pb, pb_upper, &bytes[i + probe_idx..limit + probe_idx])?;
            let pos = i + rel;
            if match_ascii_ci_at(bytes, pos, pat_lower) {
                return Some(pos);
            }
            i = pos + 1;
        }
        return None;
    }
    while i < limit {
        let rel = memchr::memchr(pb, &bytes[i + probe_idx..limit + probe_idx])?;
        let pos = i + rel;
        if match_ascii_ci_at(bytes, pos, pat_lower) {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

fn find_last_ascii_ci(bytes: &[u8], pat_lower: &[u8]) -> Option<usize> {
    let n = bytes.len();
    let plen = pat_lower.len();
    if plen == 0 || n < plen {
        return None;
    }
    let probe_idx = pick_probe_index(pat_lower);
    let pb = pat_lower[probe_idx];
    let mut end = n - plen + 1;
    if pb.is_ascii_lowercase() {
        let pb_upper = pb.to_ascii_uppercase();
        while end > 0 {
            let hit_probe = memchr::memrchr2(pb, pb_upper, &bytes[probe_idx..end + probe_idx])?;
            if match_ascii_ci_at(bytes, hit_probe, pat_lower) {
                return Some(hit_probe);
            }
            end = hit_probe;
        }
        return None;
    }
    while end > 0 {
        let hit_probe = memchr::memrchr(pb, &bytes[probe_idx..end + probe_idx])?;
        if match_ascii_ci_at(bytes, hit_probe, pat_lower) {
            return Some(hit_probe);
        }
        end = hit_probe;
    }
    None
}

fn find_bytes_from(hay: &[u8], pat: &[u8], sensitive: bool, at: usize) -> Option<usize> {
    let n = hay.len();
    let plen = pat.len();
    if plen == 0 || at + plen > n {
        return None;
    }
    if sensitive {
        memmem::find(&hay[at..], pat).map(|rel| at + rel)
    } else {
        find_first_ascii_ci(&hay[at..], pat).map(|rel| at + rel)
    }
}

fn scan_line_matches_into(
    hay: &[u8],
    li: usize,
    pat: &[u8],
    pat_chars: usize,
    pat_step: usize,
    sensitive: bool,
    out: &mut Vec<SearchMatch>,
) {
    let mut at = 0usize;
    let mut scan_byte = 0usize;
    let mut scan_col = 0usize;
    while at + pat.len() <= hay.len() {
        let Some(byte_pos) = find_bytes_from(hay, pat, sensitive, at) else {
            break;
        };
        let col = char_of_byte_from_bytes(hay, scan_byte, scan_col, byte_pos);
        scan_byte = byte_pos;
        scan_col = col;
        out.push(SearchMatch {
            line: li,
            start_col: col,
            end_col: col + pat_chars,
        });
        at = byte_pos + pat_step;
    }
}

pub fn find_matches_in_range_into(
    buf: &Buffer,
    needle: &str,
    start_line: usize,
    end_line: usize,
    out: &mut Vec<SearchMatch>,
) {
    out.clear();
    let n = buf.line_count();
    if needle.is_empty() || n == 0 || start_line >= n {
        return;
    }
    let hi = end_line.min(n);
    let sensitive = is_smart_case_sensitive(needle);
    let pat_owned;
    let pat_bytes = if sensitive {
        needle.as_bytes()
    } else {
        pat_owned = needle.to_ascii_lowercase();
        pat_owned.as_bytes()
    };
    let pat_chars = char_count_bytes(pat_bytes);
    let pat_step = pat_bytes.len().max(1);
    let mut scratch = Vec::new();
    for li in start_line..hi {
        if let Some(raw) = buf.line_bytes_cached(li) {
            scan_line_matches_into(raw, li, pat_bytes, pat_chars, pat_step, sensitive, out);
        } else {
            buf.copy_line_bytes_into(li, &mut scratch);
            scan_line_matches_into(&scratch, li, pat_bytes, pat_chars, pat_step, sensitive, out);
        }
    }
}

pub fn find_matches_in_range(
    buf: &Buffer,
    needle: &str,
    start_line: usize,
    end_line: usize,
) -> Vec<SearchMatch> {
    let mut out = Vec::new();
    find_matches_in_range_into(buf, needle, start_line, end_line, &mut out);
    out
}

fn find_in_line_after_bytes(
    hay: &[u8],
    pat: &[u8],
    sensitive: bool,
    after_col: usize,
) -> Option<usize> {
    let start_b = byte_of_char_bytes(hay, after_col);
    let bp = find_bytes_from(hay, pat, sensitive, start_b)?;
    Some(char_of_byte_from_bytes(hay, start_b, after_col, bp))
}

fn find_in_line_before_bytes(
    hay: &[u8],
    pat: &[u8],
    sensitive: bool,
    before_col: usize,
) -> Option<usize> {
    let pat_step = pat.len().max(1);
    let mut at = 0usize;
    let mut scan_b = 0usize;
    let mut scan_c = 0usize;
    let mut best = None;
    while at + pat.len() <= hay.len() {
        let Some(bp) = find_bytes_from(hay, pat, sensitive, at) else {
            break;
        };
        let col = char_of_byte_from_bytes(hay, scan_b, scan_c, bp);
        if col >= before_col {
            break;
        }
        best = Some(col);
        scan_b = bp;
        scan_c = col;
        at = bp + pat_step;
    }
    best
}

fn find_in_buffer_line_after(
    buf: &mut Buffer,
    line_idx: usize,
    pat: &[u8],
    sensitive: bool,
    after_col: usize,
    scratch: &mut Vec<u8>,
) -> Result<Option<usize>> {
    buf.ensure_lines(line_idx, line_idx)?;
    if let Some(raw) = buf.line_bytes_cached(line_idx) {
        return Ok(find_in_line_after_bytes(raw, pat, sensitive, after_col));
    }
    buf.copy_line_bytes_into(line_idx, scratch);
    Ok(find_in_line_after_bytes(scratch, pat, sensitive, after_col))
}

fn find_in_buffer_line_before(
    buf: &mut Buffer,
    line_idx: usize,
    pat: &[u8],
    sensitive: bool,
    before_col: usize,
    scratch: &mut Vec<u8>,
) -> Result<Option<usize>> {
    buf.ensure_lines(line_idx, line_idx)?;
    if let Some(raw) = buf.line_bytes_cached(line_idx) {
        return Ok(find_in_line_before_bytes(raw, pat, sensitive, before_col));
    }
    buf.copy_line_bytes_into(line_idx, scratch);
    Ok(find_in_line_before_bytes(
        scratch, pat, sensitive, before_col,
    ))
}

fn pos_in_chunk_at(bytes: &[u8], base_line: usize, byte_off: usize) -> Pos {
    let prefix = &bytes[..byte_off];
    let lines_before = count_byte(prefix, b'\n');
    let line_start = memchr::memrchr(b'\n', prefix).map_or(0, |nl| nl + 1);
    let col = char_count_bytes(&bytes[line_start..byte_off]);
    Pos {
        line: base_line + lines_before,
        col,
    }
}

fn search_slice_first(
    bytes: &[u8],
    pat_bytes: &[u8],
    sensitive: bool,
    finder: Option<&memmem::Finder<'_>>,
) -> Option<usize> {
    if sensitive {
        finder.and_then(|f| f.find(bytes))
    } else {
        find_first_ascii_ci(bytes, pat_bytes)
    }
}

fn search_slice_last(
    bytes: &[u8],
    pat_bytes: &[u8],
    sensitive: bool,
    finder_rev: Option<&memmem::FinderRev<'_>>,
) -> Option<usize> {
    if sensitive {
        finder_rev.and_then(|f| f.rfind(bytes))
    } else {
        find_last_ascii_ci(bytes, pat_bytes)
    }
}

pub fn find_next_match(
    buf: &mut Buffer,
    needle: &str,
    cursor: Pos,
    forward: bool,
) -> Result<Option<Pos>> {
    if needle.is_empty() {
        return Ok(None);
    }
    buf.store.finish_indexing()?;
    buf.store.flatten_active_gap();
    let total_lines = buf.line_count();
    if total_lines == 0 {
        return Ok(None);
    }
    let sensitive = is_smart_case_sensitive(needle);
    let pat_owned;
    let pat_bytes = if sensitive {
        needle.as_bytes()
    } else {
        pat_owned = needle.to_ascii_lowercase();
        pat_owned.as_bytes()
    };
    let mut scratch = Vec::new();
    let cur_line = cursor.line.min(total_lines - 1);

    if forward {
        if let Some(col) = find_in_buffer_line_after(
            buf,
            cur_line,
            pat_bytes,
            sensitive,
            cursor.col + 1,
            &mut scratch,
        )? {
            return Ok(Some(Pos {
                line: cur_line,
                col,
            }));
        }
    } else if cursor.col > 0
        && let Some(col) = find_in_buffer_line_before(
            buf,
            cur_line,
            pat_bytes,
            sensitive,
            cursor.col,
            &mut scratch,
        )?
    {
        return Ok(Some(Pos {
            line: cur_line,
            col,
        }));
    }

    let n_chunks = buf.store.chunks().len();
    if n_chunks == 0 {
        return Ok(None);
    }
    let lb = buf.store.line_bounds(cur_line)?;
    let (cur_ci, _) = buf.store.locate_byte(lb.start);
    let has_file = buf
        .store
        .chunks()
        .iter()
        .any(|c| matches!(c.data, ChunkData::File { .. }));

    if forward {
        let base_line = buf.store.chunk_start_line(cur_ci);
        let lim_same = (base_line + buf.store.chunks()[cur_ci].newlines + 1).min(total_lines);
        for check_line in (cur_line + 1)..lim_same {
            if let Some(col) =
                find_in_buffer_line_after(buf, check_line, pat_bytes, sensitive, 0, &mut scratch)?
            {
                return Ok(Some(Pos {
                    line: check_line,
                    col,
                }));
            }
        }

        let finder = sensitive.then(|| memmem::Finder::new(pat_bytes));
        let opened_file = if has_file && buf.store.read_file_ref().is_none() {
            buf.store.source_path().and_then(|p| File::open(p).ok())
        } else {
            None
        };
        let file_ref = buf.store.read_file_ref().or(opened_file.as_ref());
        let mut slab = if has_file {
            vec![0u8; SCAN_SLAB_BYTES]
        } else {
            Vec::new()
        };

        let mut step = 1usize;
        while step <= n_chunks {
            let ci = (cur_ci + step) % n_chunks;
            match &buf.store.chunks()[ci].data {
                ChunkData::Mem(text) => {
                    if let Some(off) =
                        search_slice_first(text.as_bytes(), pat_bytes, sensitive, finder.as_ref())
                    {
                        let bl = buf.store.chunk_start_line(ci);
                        let pos = pos_in_chunk_at(text.as_bytes(), bl, off);
                        if ci != cur_ci
                            || pos.line < cur_line
                            || (pos.line == cur_line && pos.col <= cursor.col)
                        {
                            return Ok(Some(pos));
                        }
                    }
                    step += 1;
                }
                ChunkData::File { offset, len } => {
                    let run_off = *offset;
                    let mut run_len = *len;
                    let mut run_steps = 1usize;
                    if ci != cur_ci {
                        while step + run_steps <= n_chunks && run_len < SCAN_SLAB_BYTES {
                            let next_ci = (cur_ci + step + run_steps) % n_chunks;
                            if next_ci != ci + run_steps || next_ci == cur_ci {
                                break;
                            }
                            if let ChunkData::File {
                                offset: noff,
                                len: nlen,
                            } = buf.store.chunks()[next_ci].data
                                && noff == run_off + run_len as u64
                                && run_len + nlen <= SCAN_SLAB_BYTES
                            {
                                run_len += nlen;
                                run_steps += 1;
                                continue;
                            }
                            break;
                        }
                    }
                    if let Some(file) = file_ref {
                        let got = read_at_all(file, run_off, &mut slab[..run_len])?;
                        if got > 0
                            && let Some(off) = search_slice_first(
                                &slab[..got],
                                pat_bytes,
                                sensitive,
                                finder.as_ref(),
                            )
                        {
                            let bl = buf.store.chunk_start_line(ci);
                            let pos = pos_in_chunk_at(&slab[..got], bl, off);
                            if ci != cur_ci
                                || pos.line < cur_line
                                || (pos.line == cur_line && pos.col <= cursor.col)
                            {
                                return Ok(Some(pos));
                            }
                        }
                    }
                    step += run_steps;
                }
                ChunkData::Gap => {
                    step += 1;
                }
            }
        }
        return Ok(None);
    }

    let base_line = buf.store.chunk_start_line(cur_ci);
    let mut cl = cur_line;
    while cl > base_line {
        cl -= 1;
        if let Some(col) =
            find_in_buffer_line_before(buf, cl, pat_bytes, sensitive, usize::MAX, &mut scratch)?
        {
            return Ok(Some(Pos { line: cl, col }));
        }
    }

    let finder_rev = sensitive.then(|| memmem::FinderRev::new(pat_bytes));
    let opened_file = if has_file && buf.store.read_file_ref().is_none() {
        buf.store.source_path().and_then(|p| File::open(p).ok())
    } else {
        None
    };
    let file_ref = buf.store.read_file_ref().or(opened_file.as_ref());
    let mut slab = if has_file {
        vec![0u8; SCAN_SLAB_BYTES]
    } else {
        Vec::new()
    };

    let mut step = 1usize;
    while step <= n_chunks {
        let ci = (cur_ci + n_chunks - step) % n_chunks;
        match &buf.store.chunks()[ci].data {
            ChunkData::Mem(text) => {
                if let Some(off) =
                    search_slice_last(text.as_bytes(), pat_bytes, sensitive, finder_rev.as_ref())
                {
                    let bl = buf.store.chunk_start_line(ci);
                    let pos = pos_in_chunk_at(text.as_bytes(), bl, off);
                    if ci != cur_ci
                        || pos.line > cur_line
                        || (pos.line == cur_line && pos.col >= cursor.col)
                    {
                        return Ok(Some(pos));
                    }
                }
                step += 1;
            }
            ChunkData::File { offset, len } => {
                let mut run_first_ci = ci;
                let mut run_off = *offset;
                let mut run_len = *len;
                let mut run_steps = 1usize;
                if ci != cur_ci {
                    while step + run_steps <= n_chunks
                        && run_len < SCAN_SLAB_BYTES
                        && run_first_ci > 0
                    {
                        let prev_ci = run_first_ci - 1;
                        if prev_ci == cur_ci {
                            break;
                        }
                        if let ChunkData::File {
                            offset: poff,
                            len: plen,
                        } = buf.store.chunks()[prev_ci].data
                            && poff + plen as u64 == run_off
                            && run_len + plen <= SCAN_SLAB_BYTES
                        {
                            run_first_ci = prev_ci;
                            run_off = poff;
                            run_len += plen;
                            run_steps += 1;
                            continue;
                        }
                        break;
                    }
                }
                if let Some(file) = file_ref {
                    let got = read_at_all(file, run_off, &mut slab[..run_len])?;
                    if got > 0
                        && let Some(off) = search_slice_last(
                            &slab[..got],
                            pat_bytes,
                            sensitive,
                            finder_rev.as_ref(),
                        )
                    {
                        let bl = buf.store.chunk_start_line(run_first_ci);
                        let pos = pos_in_chunk_at(&slab[..got], bl, off);
                        if run_first_ci != cur_ci
                            || pos.line > cur_line
                            || (pos.line == cur_line && pos.col >= cursor.col)
                        {
                            return Ok(Some(pos));
                        }
                    }
                }
                step += run_steps;
            }
            ChunkData::Gap => {
                step += 1;
            }
        }
    }
    Ok(None)
}
