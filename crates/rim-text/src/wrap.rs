use unicode_width::UnicodeWidthChar;

use crate::buffer::{Buffer, char_count_bytes, utf8_char_len};
use crate::{BufferId, Pos, Result};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScrollAnchor {
    pub line: usize,
    pub subrow: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualRow {
    pub line: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub is_first: bool,
    pub is_last: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrapOptions {
    pub max_cols: usize,
    pub soft_wrap: bool,
    pub tab_width: u8,
}

impl Default for WrapOptions {
    fn default() -> Self {
        Self {
            max_cols: 80,
            soft_wrap: true,
            tab_width: 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerticalMoveOpts {
    pub wrap: WrapOptions,
    pub insert_mode: bool,
}

#[derive(Debug, Clone)]
pub struct WrapCacheEntry {
    pub buffer_id: BufferId,
    pub revision: u64,
    pub scroll: ScrollAnchor,
    pub opts: WrapOptions,
    pub vis_rows: usize,
    pub rows: Vec<VisualRow>,
}

#[derive(Debug, Default, Clone)]
pub struct WrapCache {
    entry: Option<WrapCacheEntry>,
}

const fn is_wrap_break_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'-' | b'/' | b',' | b';')
}

fn decode_utf8_char_at(bytes: &[u8], idx: usize) -> (char, usize) {
    let lead = bytes[idx];
    if lead < 0x80 {
        return (lead as char, 1);
    }
    let step = utf8_char_len(lead).min(bytes.len() - idx);
    match std::str::from_utf8(&bytes[idx..idx + step])
        .ok()
        .and_then(|s| s.chars().next())
    {
        Some(ch) => (ch, ch.len_utf8()),
        None => ('\u{FFFD}', step),
    }
}

pub fn wrap_line_bytes_into(
    line_idx: usize,
    line: &[u8],
    opts: WrapOptions,
    out: &mut Vec<VisualRow>,
) {
    let len = line.len();
    let max_cols = opts.max_cols;
    if !opts.soft_wrap
        || max_cols == 0
        || (len <= max_cols && memchr::memchr(b'\t', line).is_none())
    {
        let total = char_count_bytes(line);
        out.push(VisualRow {
            line: line_idx,
            start_col: 0,
            end_col: total,
            start_byte: 0,
            end_byte: len,
            is_first: true,
            is_last: true,
        });
        return;
    }

    let tw = usize::from(opts.tab_width.max(1));
    let mut row_start_col = 0usize;
    let mut row_start_byte = 0usize;
    let mut first = true;

    while row_start_byte < len {
        let mut col = row_start_col;
        let mut b = row_start_byte;
        let mut row_vcol = 0usize;
        let mut best_col = row_start_col;
        let mut best_byte = row_start_byte;

        while b < len {
            let byte_val = line[b];
            let (step, w, is_break) = if byte_val < 0x80 {
                let width = if byte_val == b'\t' {
                    tw - (row_vcol % tw)
                } else {
                    1
                };
                (1usize, width, is_wrap_break_byte(byte_val))
            } else {
                let (ch, clen) = decode_utf8_char_at(line, b);
                (clen, ch.width().unwrap_or(0), false)
            };

            if row_vcol + w > max_cols && col > row_start_col {
                break;
            }
            row_vcol += w;
            b += step;
            col += 1;
            if is_break {
                best_col = col;
                best_byte = b;
            }
            if row_vcol >= max_cols {
                break;
            }
        }

        if b >= len {
            out.push(VisualRow {
                line: line_idx,
                start_col: row_start_col,
                end_col: col,
                start_byte: row_start_byte,
                end_byte: len,
                is_first: first,
                is_last: true,
            });
            return;
        }

        let (end_col, end_byte) = if best_col > row_start_col {
            (best_col, best_byte)
        } else {
            (col, b)
        };
        out.push(VisualRow {
            line: line_idx,
            start_col: row_start_col,
            end_col,
            start_byte: row_start_byte,
            end_byte,
            is_first: first,
            is_last: end_byte >= len,
        });
        row_start_col = end_col;
        row_start_byte = end_byte;
        first = false;
    }
}

pub fn wrap_line_rows(line_idx: usize, line: &str, opts: WrapOptions) -> Vec<VisualRow> {
    let mut out = Vec::new();
    wrap_line_bytes_into(line_idx, line.as_bytes(), opts, &mut out);
    out
}

fn wrap_buffer_line_cached_into(
    buf: &Buffer,
    line_idx: usize,
    opts: WrapOptions,
    scratch: &mut Vec<u8>,
    out: &mut Vec<VisualRow>,
) {
    if let Some(bytes) = buf.line_bytes_cached(line_idx) {
        wrap_line_bytes_into(line_idx, bytes, opts, out);
    } else {
        buf.copy_line_bytes_into(line_idx, scratch);
        wrap_line_bytes_into(line_idx, scratch, opts, out);
    }
}

fn wrap_buffer_line_into(
    buf: &mut Buffer,
    line_idx: usize,
    opts: WrapOptions,
    scratch: &mut Vec<u8>,
    out: &mut Vec<VisualRow>,
) -> Result<()> {
    buf.ensure_lines(line_idx, line_idx)?;
    wrap_buffer_line_cached_into(buf, line_idx, opts, scratch, out);
    Ok(())
}

pub fn pos_subrow_and_vcol(rows: &[VisualRow], col: usize) -> (usize, usize) {
    if rows.is_empty() {
        return (0, 0);
    }
    for (i, r) in rows.iter().enumerate() {
        let is_last = i + 1 >= rows.len();
        if col >= r.start_col && (col < r.end_col || (is_last && col <= r.end_col)) {
            return (i, col - r.start_col);
        }
    }
    let last_i = rows.len() - 1;
    let r = rows[last_i];
    (last_i, r.end_col.saturating_sub(r.start_col))
}

pub fn pos_on_visual_row(r: VisualRow, desired_vcol: usize, insert_mode: bool) -> Pos {
    let span = r.end_col.saturating_sub(r.start_col);
    let max_off = if span == 0 {
        0
    } else if insert_mode && r.is_last {
        span
    } else {
        span - 1
    };
    Pos {
        line: r.line,
        col: r.start_col + desired_vcol.min(max_off),
    }
}

pub fn pos_vcol_in_buffer(buf: &mut Buffer, pos: Pos, opts: WrapOptions) -> Result<usize> {
    let mut scratch = Vec::new();
    let mut rows = Vec::new();
    wrap_buffer_line_into(buf, pos.line, opts, &mut scratch, &mut rows)?;
    let (_, vc) = pos_subrow_and_vcol(&rows, pos.col);
    Ok(vc)
}

pub fn clamp_scroll_anchor(
    buf: &mut Buffer,
    anchor: ScrollAnchor,
    opts: WrapOptions,
) -> Result<ScrollAnchor> {
    let n = buf.line_count();
    if n == 0 {
        return Ok(ScrollAnchor::default());
    }
    let line = anchor.line.min(n - 1);
    if !opts.soft_wrap {
        return Ok(ScrollAnchor { line, subrow: 0 });
    }
    let mut scratch = Vec::new();
    let mut rows = Vec::new();
    wrap_buffer_line_into(buf, line, opts, &mut scratch, &mut rows)?;
    let max_sub = rows.len().saturating_sub(1);
    Ok(ScrollAnchor {
        line,
        subrow: anchor.subrow.min(max_sub),
    })
}

pub fn step_scroll_anchor(
    buf: &mut Buffer,
    anchor: ScrollAnchor,
    delta: isize,
    opts: WrapOptions,
) -> Result<ScrollAnchor> {
    let n = buf.line_count();
    if n == 0 {
        return Ok(ScrollAnchor::default());
    }
    let cur = clamp_scroll_anchor(buf, anchor, opts)?;
    if delta == 0 {
        return Ok(cur);
    }
    if !opts.soft_wrap {
        let next_line = if delta > 0 {
            cur.line.saturating_add(delta as usize).min(n - 1)
        } else {
            cur.line.saturating_sub(delta.unsigned_abs())
        };
        return Ok(ScrollAnchor {
            line: next_line,
            subrow: 0,
        });
    }
    let mut scratch = Vec::new();
    let mut rows = Vec::new();
    if delta > 0 {
        let mut rem = delta as usize;
        let mut line = cur.line;
        let mut sub = cur.subrow;
        let preload_hi = line.saturating_add(rem).min(n - 1);
        buf.ensure_lines(line, preload_hi)?;
        while rem > 0 {
            rows.clear();
            if let Some(bytes) = buf.line_bytes_cached(line) {
                wrap_line_bytes_into(line, bytes, opts, &mut rows);
            } else {
                wrap_buffer_line_into(buf, line, opts, &mut scratch, &mut rows)?;
            }
            let last_sub = rows.len().saturating_sub(1);
            let avail = last_sub.saturating_sub(sub);
            if rem <= avail {
                return Ok(ScrollAnchor {
                    line,
                    subrow: sub + rem,
                });
            }
            if line + 1 >= n {
                return Ok(ScrollAnchor {
                    line,
                    subrow: last_sub,
                });
            }
            rem -= avail + 1;
            line += 1;
            sub = 0;
        }
        return Ok(ScrollAnchor { line, subrow: sub });
    }

    let mut rem = delta.unsigned_abs();
    let mut line = cur.line;
    let mut sub = cur.subrow;
    let preload_lo = line.saturating_sub(rem);
    buf.ensure_lines(preload_lo, line)?;
    while rem > 0 {
        if rem <= sub {
            return Ok(ScrollAnchor {
                line,
                subrow: sub - rem,
            });
        }
        if line == 0 {
            return Ok(ScrollAnchor::default());
        }
        rem -= sub + 1;
        line -= 1;
        rows.clear();
        if let Some(bytes) = buf.line_bytes_cached(line) {
            wrap_line_bytes_into(line, bytes, opts, &mut rows);
        } else {
            wrap_buffer_line_into(buf, line, opts, &mut scratch, &mut rows)?;
        }
        sub = rows.len().saturating_sub(1);
    }
    Ok(ScrollAnchor { line, subrow: sub })
}

pub fn move_visual_vertical(
    buf: &mut Buffer,
    pos: Pos,
    desired_vcol: usize,
    delta: isize,
    opts: VerticalMoveOpts,
) -> Result<Pos> {
    let n = buf.line_count();
    if n == 0 {
        return Ok(Pos::default());
    }
    let line = pos.line.min(n - 1);
    let mut scratch = Vec::new();
    let mut cur_rows = Vec::new();
    wrap_buffer_line_into(buf, line, opts.wrap, &mut scratch, &mut cur_rows)?;
    let (sub, _) = pos_subrow_and_vcol(&cur_rows, pos.col);
    let dst = step_scroll_anchor(buf, ScrollAnchor { line, subrow: sub }, delta, opts.wrap)?;
    let dst_rows = if dst.line == line {
        cur_rows
    } else {
        let mut out = Vec::new();
        wrap_buffer_line_into(buf, dst.line, opts.wrap, &mut scratch, &mut out)?;
        out
    };
    let idx = dst.subrow.min(dst_rows.len().saturating_sub(1));
    Ok(pos_on_visual_row(
        dst_rows[idx],
        desired_vcol,
        opts.insert_mode,
    ))
}

pub fn ensure_cursor_scroll_anchor(
    buf: &mut Buffer,
    scroll: ScrollAnchor,
    cursor: Pos,
    vis_rows: usize,
    opts: WrapOptions,
) -> Result<ScrollAnchor> {
    let n = buf.line_count();
    if n == 0 {
        return Ok(ScrollAnchor::default());
    }
    let rows_h = vis_rows.max(1);
    let cur_line = cursor.line.min(n - 1);
    if !opts.soft_wrap {
        let top_line = scroll.line.min(n - 1);
        if cur_line < top_line {
            return Ok(ScrollAnchor {
                line: cur_line,
                subrow: 0,
            });
        }
        if cur_line >= top_line + rows_h {
            return Ok(ScrollAnchor {
                line: cur_line - (rows_h - 1),
                subrow: 0,
            });
        }
        return Ok(ScrollAnchor {
            line: top_line,
            subrow: 0,
        });
    }

    let top = clamp_scroll_anchor(buf, scroll, opts)?;
    let mut scratch = Vec::new();
    let mut cur_rows = Vec::new();
    wrap_buffer_line_into(buf, cur_line, opts, &mut scratch, &mut cur_rows)?;
    let (cur_sub, _) = pos_subrow_and_vcol(&cur_rows, cursor.col);
    let cur_anchor = ScrollAnchor {
        line: cur_line,
        subrow: cur_sub,
    };
    if cur_line < top.line || (cur_line == top.line && cur_sub < top.subrow) {
        return Ok(cur_anchor);
    }
    if cur_line >= top.line + rows_h {
        return step_scroll_anchor(buf, cur_anchor, -((rows_h - 1) as isize), opts);
    }

    buf.ensure_lines(top.line, cur_line)?;
    let mut dist = 0usize;
    let mut l = top.line;
    let mut tmp = Vec::new();
    while l < cur_line && dist < rows_h + 8 {
        tmp.clear();
        if let Some(bytes) = buf.line_bytes_cached(l) {
            wrap_line_bytes_into(l, bytes, opts, &mut tmp);
        } else {
            wrap_buffer_line_into(buf, l, opts, &mut scratch, &mut tmp)?;
        }
        let cnt = tmp.len();
        if l == top.line {
            dist += cnt.saturating_sub(top.subrow);
        } else {
            dist += cnt;
        }
        l += 1;
    }
    if cur_line == top.line {
        dist = cur_sub.saturating_sub(top.subrow);
    } else {
        dist += cur_sub;
    }
    if dist < rows_h {
        return Ok(top);
    }
    if l == cur_line && dist < rows_h + 8 {
        return step_scroll_anchor(buf, top, (dist - rows_h + 1) as isize, opts);
    }
    step_scroll_anchor(buf, cur_anchor, -((rows_h - 1) as isize), opts)
}

pub fn build_viewport_rows_into(
    buf: &mut Buffer,
    anchor: ScrollAnchor,
    max_rows: usize,
    opts: WrapOptions,
    out: &mut Vec<VisualRow>,
) -> Result<()> {
    out.clear();
    let n = buf.line_count();
    if n == 0 {
        out.push(VisualRow {
            line: 0,
            start_col: 0,
            end_col: 0,
            start_byte: 0,
            end_byte: 0,
            is_first: true,
            is_last: true,
        });
        return Ok(());
    }
    let top = clamp_scroll_anchor(buf, anchor, opts)?;
    let want = max_rows.max(1);
    let preload_end = top.line.saturating_add(want + 4).min(n - 1);
    buf.ensure_lines(top.line, preload_end)?;
    let mut line = top.line;
    let mut tmp = Vec::new();
    let mut scratch = Vec::new();
    while line < n && out.len() < want {
        tmp.clear();
        if let Some(bytes) = buf.line_bytes_cached(line) {
            wrap_line_bytes_into(line, bytes, opts, &mut tmp);
        } else {
            wrap_buffer_line_into(buf, line, opts, &mut scratch, &mut tmp)?;
        }
        let start_sub = if line == top.line { top.subrow } else { 0 };
        for &row in tmp.iter().skip(start_sub) {
            if out.len() >= want {
                break;
            }
            out.push(row);
        }
        line += 1;
    }
    if out.is_empty() {
        out.push(VisualRow {
            line: 0,
            start_col: 0,
            end_col: 0,
            start_byte: 0,
            end_byte: 0,
            is_first: true,
            is_last: true,
        });
    }
    Ok(())
}

pub fn build_viewport_rows(
    buf: &mut Buffer,
    anchor: ScrollAnchor,
    max_rows: usize,
    opts: WrapOptions,
) -> Result<Vec<VisualRow>> {
    let mut out = Vec::with_capacity(max_rows.max(1));
    build_viewport_rows_into(buf, anchor, max_rows, opts, &mut out)?;
    Ok(out)
}

pub fn viewport_pos_row(vrows: &[VisualRow], pos: Pos) -> Option<usize> {
    for (i, r) in vrows.iter().enumerate() {
        if r.line == pos.line {
            if pos.col >= r.start_col
                && (pos.col < r.end_col || (r.is_last && pos.col <= r.end_col))
            {
                return Some(i);
            }
        } else if r.line > pos.line {
            break;
        }
    }
    None
}

pub fn append_wrap_rows_tail(
    buf: &mut Buffer,
    total_lines: usize,
    want_rows: usize,
    opts: WrapOptions,
    rows: &mut Vec<VisualRow>,
) -> Result<()> {
    let Some(&last) = rows.last() else {
        return Ok(());
    };
    if rows.len() >= want_rows {
        return Ok(());
    }
    let need_more = want_rows - rows.len();
    let next_line = if last.is_last {
        last.line + 1
    } else {
        last.line
    };
    if next_line >= total_lines {
        return Ok(());
    }
    let preload_end = next_line.saturating_add(need_more + 4).min(total_lines - 1);
    buf.ensure_lines(next_line, preload_end)?;
    let mut tmp = Vec::new();
    let mut scratch = Vec::new();
    let mut cur_l = next_line;
    while cur_l < total_lines && rows.len() < want_rows {
        tmp.clear();
        if let Some(bytes) = buf.line_bytes_cached(cur_l) {
            wrap_line_bytes_into(cur_l, bytes, opts, &mut tmp);
        } else {
            wrap_buffer_line_into(buf, cur_l, opts, &mut scratch, &mut tmp)?;
        }
        let start_s = if !last.is_last && cur_l == last.line {
            tmp.iter()
                .position(|r| r.start_col > last.start_col)
                .unwrap_or(tmp.len())
        } else {
            0
        };
        for &row in &tmp[start_s..] {
            if rows.len() >= want_rows {
                break;
            }
            rows.push(row);
        }
        cur_l += 1;
    }
    Ok(())
}

pub fn try_slide_wrap_rows(
    buf: &mut Buffer,
    old_scroll: ScrollAnchor,
    new_scroll: ScrollAnchor,
    want_rows: usize,
    opts: WrapOptions,
    rows: &mut Vec<VisualRow>,
) -> Result<bool> {
    let old_n = rows.len();
    if old_n == 0 {
        return Ok(false);
    }
    let total_lines = buf.line_count();
    if total_lines == 0 {
        return Ok(false);
    }
    if want_rows == 0 {
        rows.clear();
        return Ok(true);
    }

    let mut sub = old_scroll.subrow;
    let mut match_idx = None;
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            sub = if r.is_first { 0 } else { sub + 1 };
        }
        if r.line == new_scroll.line && sub == new_scroll.subrow {
            match_idx = Some(i);
            break;
        }
        if r.line > new_scroll.line {
            break;
        }
    }
    if let Some(shift) = match_idx {
        if shift > 0 {
            rows.drain(..shift);
        }
        if rows.len() >= want_rows {
            rows.truncate(want_rows);
            return Ok(true);
        }
        append_wrap_rows_tail(buf, total_lines, want_rows, opts, rows)?;
        return Ok(true);
    }

    let is_scroll_up = new_scroll.line < old_scroll.line
        || (new_scroll.line == old_scroll.line && new_scroll.subrow < old_scroll.subrow);
    if is_scroll_up && (old_scroll.line - new_scroll.line) < want_rows {
        let mut prefix = Vec::with_capacity(want_rows);
        buf.ensure_lines(new_scroll.line, old_scroll.line)?;
        let mut tmp = Vec::new();
        let mut scratch = Vec::new();
        let mut cur_l = new_scroll.line;
        while cur_l <= old_scroll.line && prefix.len() < want_rows {
            tmp.clear();
            if let Some(bytes) = buf.line_bytes_cached(cur_l) {
                wrap_line_bytes_into(cur_l, bytes, opts, &mut tmp);
            } else {
                wrap_buffer_line_into(buf, cur_l, opts, &mut scratch, &mut tmp)?;
            }
            let s0 = if cur_l == new_scroll.line {
                new_scroll.subrow
            } else {
                0
            };
            let s_end = if cur_l == old_scroll.line {
                old_scroll.subrow.min(tmp.len())
            } else {
                tmp.len()
            };
            for &row in &tmp[s0.min(s_end)..s_end] {
                if prefix.len() >= want_rows {
                    break;
                }
                prefix.push(row);
            }
            cur_l += 1;
        }
        let take_old = want_rows.saturating_sub(prefix.len()).min(old_n);
        prefix.extend_from_slice(&rows[..take_old]);
        *rows = prefix;
        if rows.len() < want_rows {
            append_wrap_rows_tail(buf, total_lines, want_rows, opts, rows)?;
        }
        return Ok(true);
    }

    Ok(false)
}

impl WrapCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }

    pub fn rows(&self) -> &[VisualRow] {
        self.entry.as_ref().map_or(&[], |e| e.rows.as_slice())
    }

    pub fn entry(&self) -> Option<&WrapCacheEntry> {
        self.entry.as_ref()
    }

    pub fn ensure(
        &mut self,
        buf: &mut Buffer,
        scroll: ScrollAnchor,
        want_rows: usize,
        opts: WrapOptions,
    ) -> Result<(ScrollAnchor, &[VisualRow])> {
        let rev = buf.revision;
        let bid = buf.id;
        if let Some(ref entry) = self.entry
            && entry.buffer_id == bid
            && entry.revision == rev
            && entry.scroll == scroll
            && entry.opts == opts
            && entry.vis_rows >= want_rows
        {
            let clamped = entry.scroll;
            return Ok((clamped, self.rows()));
        }
        let clamped = clamp_scroll_anchor(buf, scroll, opts)?;
        if let Some(ref mut entry) = self.entry {
            if entry.buffer_id == bid
                && entry.revision == rev
                && entry.scroll == clamped
                && entry.opts == opts
                && entry.vis_rows >= want_rows
            {
                return Ok((clamped, entry.rows.as_slice()));
            }
            let can_slide = entry.buffer_id == bid && entry.revision == rev && entry.opts == opts;
            let old_scroll = entry.scroll;
            let slid = if can_slide {
                try_slide_wrap_rows(buf, old_scroll, clamped, want_rows, opts, &mut entry.rows)?
            } else {
                false
            };
            if !slid {
                build_viewport_rows_into(buf, clamped, want_rows, opts, &mut entry.rows)?;
            }
            entry.buffer_id = bid;
            entry.revision = rev;
            entry.scroll = clamped;
            entry.opts = opts;
            entry.vis_rows = want_rows;
            return Ok((clamped, entry.rows.as_slice()));
        }

        let rows = build_viewport_rows(buf, clamped, want_rows, opts)?;
        self.entry = Some(WrapCacheEntry {
            buffer_id: bid,
            revision: rev,
            scroll: clamped,
            opts,
            vis_rows: want_rows,
            rows,
        });
        Ok((clamped, self.rows()))
    }
}
