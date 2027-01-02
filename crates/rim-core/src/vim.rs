use rim_text::buffer::{
    char_count_bytes, find_char_in_line, first_non_blank_bytes, is_word_byte, locate_char_byte,
    order_pos, sanitize_single_line,
};
use rim_text::{
    Buffer, CharFind, Pos, ScrollAnchor, VerticalMoveOpts, find_next_match, move_visual_vertical,
    step_scroll_anchor,
};

use crate::completion::cmd_comp_step;
use crate::config::LeaderKey;
use crate::editor::Editor;
use crate::ex::exec_ex_command;
use crate::picker::{PickerKind, buffer_display_name};
use crate::settings::{
    AcpConfigRow, AcpEditField, ConfigMode, ConfigRow, ConfigTab, acp_config_row_step,
    config_row_step,
};
use crate::theme::FontTarget;
use crate::tree::TreePromptKind;
use crate::workspace::SplitContent;
use crate::{EditorEffect, Focus, Key, LastFind, Mode, Mods, OpKind, PendingOp, RegisterKind, RepeatableEdit};

fn pop_last_char(s: &mut String) {
    s.pop();
}

fn take_count(ed: &mut Editor) -> usize {
    let c = ed.count_buf;
    ed.count_buf = 0;
    c.max(1)
}

fn is_copy_shortcut(key: Key, mods: Mods) -> bool {
    (mods.cmd && key == Key::Char('c')) || ((mods.cmd || mods.ctrl) && key == Key::Insert)
}

fn is_cut_shortcut(key: Key, mods: Mods) -> bool {
    (mods.cmd && key == Key::Char('x')) || (mods.shift && key == Key::Delete)
}

fn is_paste_shortcut(key: Key, mods: Mods) -> bool {
    (mods.cmd && key == Key::Char('v')) || (mods.shift && key == Key::Insert)
}

pub fn key_needs_clipboard_read(key: Key, mods: Mods) -> bool {
    is_paste_shortcut(key, mods) || matches!(key, Key::Char('p' | 'P'))
}

fn paste_single_line(ed: &Editor) -> Option<String> {
    let payload = ed.paste_payload(true)?;
    let clean = sanitize_single_line(&payload.text);
    (!clean.is_empty()).then_some(clean)
}

fn word_big_forward(buf: &mut Buffer, pos: Pos) -> Pos {
    let n = buf.line_count();
    if n == 0 {
        return Pos::default();
    }
    let line = pos.line.min(n - 1);
    let text = buf.line(line).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = pos.col.min(len);
    while i < len && !chars[i].is_whitespace() {
        i += 1;
    }
    while i < len && chars[i].is_whitespace() {
        i += 1;
    }
    if i < len {
        return Pos::new(line, i);
    }
    if line + 1 < n {
        let next = buf.line(line + 1).unwrap_or_default();
        return Pos::new(line + 1, first_non_blank_bytes(next.as_bytes()));
    }
    Pos::new(line, len.saturating_sub(1))
}

fn word_big_backward(buf: &mut Buffer, pos: Pos) -> Pos {
    let n = buf.line_count();
    if n == 0 {
        return Pos::default();
    }
    let mut line = pos.line.min(n - 1);
    let text = buf.line(line).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    if pos.col == 0 {
        if line == 0 {
            return Pos::default();
        }
        line -= 1;
        let prev = buf.line(line).unwrap_or_default();
        let pchars: Vec<char> = prev.chars().collect();
        if pchars.is_empty() {
            return Pos::new(line, 0);
        }
        let mut i = pchars.len() - 1;
        while i > 0 && pchars[i].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !pchars[i - 1].is_whitespace() {
            i -= 1;
        }
        return Pos::new(line, i);
    }
    let mut i = pos.col.min(chars.len()).saturating_sub(1);
    while i > 0 && chars[i].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    Pos::new(line, i)
}

fn word_big_end(buf: &mut Buffer, pos: Pos) -> Pos {
    let n = buf.line_count();
    if n == 0 {
        return Pos::default();
    }
    let mut line = pos.line.min(n - 1);
    let text = buf.line(line).unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    let mut i = pos.col + 1;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    if i < chars.len() {
        while i + 1 < chars.len() && !chars[i + 1].is_whitespace() {
            i += 1;
        }
        return Pos::new(line, i);
    }
    if line + 1 < n {
        line += 1;
        let next = buf.line(line).unwrap_or_default();
        let nchars: Vec<char> = next.chars().collect();
        let mut j = 0usize;
        while j < nchars.len() && nchars[j].is_whitespace() {
            j += 1;
        }
        if j < nchars.len() {
            while j + 1 < nchars.len() && !nchars[j + 1].is_whitespace() {
                j += 1;
            }
            return Pos::new(line, j);
        }
        return Pos::new(line, 0);
    }
    Pos::new(line, chars.len().saturating_sub(1))
}

fn text_object_range(buf: &mut Buffer, cursor: Pos, around: bool, obj: char) -> Option<(Pos, Pos)> {
    let n = buf.line_count();
    if n == 0 {
        return None;
    }
    let line_idx = cursor.line.min(n - 1);
    let line = buf.line(line_idx).ok()?;
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    if len == 0 {
        return None;
    }
    let col = cursor.col.min(len - 1);

    match obj {
        'w' => {
            let is_ws = |c: char| c == ' ' || c == '\t';
            let is_word = |c: char| c.is_ascii() && is_word_byte(c as u8) || (!c.is_ascii() && c.is_alphanumeric());
            let class = |c: char| -> u8 {
                if is_ws(c) {
                    0
                } else if is_word(c) {
                    1
                } else {
                    2
                }
            };
            let cls = class(chars[col]);
            let mut start = col;
            while start > 0 && class(chars[start - 1]) == cls {
                start -= 1;
            }
            let mut end = col;
            while end + 1 < len && class(chars[end + 1]) == cls {
                end += 1;
            }
            if around && cls != 0 {
                if end + 1 < len && is_ws(chars[end + 1]) {
                    while end + 1 < len && is_ws(chars[end + 1]) {
                        end += 1;
                    }
                } else if start > 0 && is_ws(chars[start - 1]) {
                    while start > 0 && is_ws(chars[start - 1]) {
                        start -= 1;
                    }
                }
            }
            Some((Pos::new(line_idx, start), Pos::new(line_idx, end)))
        }
        '"' | '\'' | '`' => {
            let quotes: Vec<usize> = chars
                .iter()
                .enumerate()
                .filter_map(|(i, &c)| (c == obj).then_some(i))
                .collect();
            if quotes.len() < 2 {
                return None;
            }
            let mut pair = None;
            for idx in (0..quotes.len() - 1).step_by(2) {
                let q0 = quotes[idx];
                let q1 = quotes[idx + 1];
                if col >= q0 && col <= q1 {
                    pair = Some((q0, q1));
                    break;
                }
                if col < q0 {
                    pair = Some((q0, q1));
                    break;
                }
            }
            let (q0, q1) = pair?;
            if around {
                Some((Pos::new(line_idx, q0), Pos::new(line_idx, q1)))
            } else {
                if q0 + 1 >= q1 {
                    return None;
                }
                Some((Pos::new(line_idx, q0 + 1), Pos::new(line_idx, q1 - 1)))
            }
        }
        '(' | ')' | 'b' | '[' | ']' | '{' | '}' | 'B' | '<' | '>' => {
            let (open, close) = match obj {
                '(' | ')' | 'b' => ('(', ')'),
                '[' | ']' => ('[', ']'),
                '{' | '}' | 'B' => ('{', '}'),
                '<' | '>' => ('<', '>'),
                _ => return None,
            };
            let (open_pos, close_pos) = find_enclosing_pair(buf, cursor, open, close)?;
            if around {
                Some((open_pos, close_pos))
            } else {
                let inner_start = step_pos_right(buf, open_pos)?;
                let inner_end = step_pos_left(buf, close_pos)?;
                if inner_start > inner_end {
                    return None;
                }
                Some((inner_start, inner_end))
            }
        }
        _ => None,
    }
}

fn step_pos_right(buf: &mut Buffer, pos: Pos) -> Option<Pos> {
    let line_len = buf.line_len_chars(pos.line).ok()?;
    if pos.col + 1 < line_len {
        return Some(Pos::new(pos.line, pos.col + 1));
    }
    if pos.line + 1 < buf.line_count() {
        return Some(Pos::new(pos.line + 1, 0));
    }
    None
}

fn step_pos_left(buf: &mut Buffer, pos: Pos) -> Option<Pos> {
    if pos.col > 0 {
        return Some(Pos::new(pos.line, pos.col - 1));
    }
    if pos.line > 0 {
        let prev_len = buf.line_len_chars(pos.line - 1).ok()?;
        return Some(Pos::new(pos.line - 1, prev_len.saturating_sub(1)));
    }
    None
}

fn find_enclosing_pair(buf: &mut Buffer, cursor: Pos, open: char, close: char) -> Option<(Pos, Pos)> {
    let n = buf.line_count();
    let cur_line = cursor.line.min(n.saturating_sub(1));
    let min_line = cur_line.saturating_sub(512);
    let max_line = (cur_line + 512).min(n.saturating_sub(1));

    let mut open_pos = None;
    let mut depth = 0usize;
    let mut l = cur_line;
    loop {
        let text = buf.line(l).ok()?;
        let chars: Vec<char> = text.chars().collect();
        let end = if l == cur_line {
            cursor.col.min(chars.len().saturating_sub(1)) + 1
        } else {
            chars.len()
        };
        for c_idx in (0..end.min(chars.len())).rev() {
            let ch = chars[c_idx];
            if l == cur_line && c_idx == cursor.col && ch == open {
                open_pos = Some(Pos::new(l, c_idx));
                break;
            }
            if ch == close && !(l == cur_line && c_idx == cursor.col) {
                depth += 1;
            } else if ch == open {
                if depth == 0 {
                    open_pos = Some(Pos::new(l, c_idx));
                    break;
                }
                depth -= 1;
            }
        }
        if open_pos.is_some() || l == min_line {
            break;
        }
        l -= 1;
    }

    if open_pos.is_none() {
        let text = buf.line(cur_line).ok()?;
        for (c_idx, ch) in text.chars().enumerate().skip(cursor.col) {
            if ch == open {
                open_pos = Some(Pos::new(cur_line, c_idx));
                break;
            }
        }
    }

    let op = open_pos?;
    let mut fwd_depth = 0usize;
    for fl in op.line..=max_line {
        let text = buf.line(fl).ok()?;
        let start_col = if fl == op.line { op.col } else { 0 };
        for (c_idx, ch) in text.chars().enumerate().skip(start_col) {
            if ch == open {
                fwd_depth += 1;
            } else if ch == close {
                fwd_depth = fwd_depth.saturating_sub(1);
                if fwd_depth == 0 {
                    return Some((op, Pos::new(fl, c_idx)));
                }
            }
        }
    }
    None
}

fn move_vertical_visual(ed: &mut Editor, bi: usize, delta: isize, insert_mode: bool) {
    let sp_idx = ed.active_split_idx();
    let wrap = ed.wrap_options_for_split(sp_idx);
    let (cur, desired) = {
        let sp = &ed.tabs[ed.active_tab].splits[sp_idx];
        (sp.cursor, sp.desired_vcol)
    };
    if let Ok(next) = move_visual_vertical(
        &mut ed.buffers[bi],
        cur,
        desired,
        delta,
        VerticalMoveOpts { wrap, insert_mode },
    ) {
        ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
    }
    ed.ensure_cursor_visible();
}

fn paste_normal(ed: &mut Editor, bi: usize, after: bool, force_charwise: bool) {
    let Some(payload) = ed.paste_payload(force_charwise) else {
        return;
    };
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    ed.buffers[bi].push_undo(cur);
    let next_pos = if payload.kind == RegisterKind::Linewise {
        if after {
            ed.buffers[bi]
                .insert_lines_after(cur.line, &payload.text)
                .unwrap_or(cur)
        } else {
            ed.buffers[bi]
                .insert_lines_before(cur.line, &payload.text)
                .unwrap_or(cur)
        }
    } else {
        let line_len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
        let ins_pos = if after && line_len > 0 {
            Pos::new(cur.line, (cur.col + 1).min(line_len))
        } else {
            cur
        };
        let end = ed.buffers[bi]
            .insert_str(ins_pos, &payload.text)
            .unwrap_or(ins_pos);
        let final_col = end.col.saturating_sub(1);
        ed.buffers[bi]
            .clamp_pos_io(Pos::new(end.line, final_col), false)
            .unwrap_or(cur)
    };
    ed.tabs[ed.active_tab].splits[sp_idx].cursor = next_pos;
    ed.sync_desired_vcol();
    ed.ensure_cursor_visible();
    ed.last_edit = Some(RepeatableEdit::Paste { after });
}

fn paste_over_visual(ed: &mut Editor, bi: usize, force_charwise: bool) {
    let Some(payload) = ed.paste_payload(force_charwise) else {
        return;
    };
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    ed.buffers[bi].push_undo(cur);
    let next_pos = match ed.mode {
        Mode::Visual { anchor } => {
            let (p0, p1) = order_pos(anchor, cur);
            if let Ok((yanked, pos)) = ed.buffers[bi].delete_range(p0, p1, true) {
                ed.set_yank(yanked, RegisterKind::Charwise);
                let end = ed.buffers[bi]
                    .insert_str(pos, &payload.text)
                    .unwrap_or(pos);
                ed.buffers[bi]
                    .clamp_pos_io(Pos::new(end.line, end.col.saturating_sub(1)), false)
                    .unwrap_or(pos)
            } else {
                cur
            }
        }
        Mode::VisualLine { anchor_line } => {
            let lo = anchor_line.min(cur.line);
            let hi = anchor_line.max(cur.line);
            if let Ok(yanked) = ed.buffers[bi].extract_lines(lo, hi) {
                ed.set_yank(yanked, RegisterKind::Linewise);
            }
            ed.buffers[bi]
                .replace_lines(lo, hi, &payload.text)
                .unwrap_or(cur)
        }
        _ => cur,
    };
    ed.tabs[ed.active_tab].splits[sp_idx].cursor = next_pos;
    exit_visual_mode(ed);
    ed.sync_desired_vcol();
    ed.ensure_cursor_visible();
}

fn exit_visual_mode(ed: &mut Editor) {
    if ed.visual_return_insert {
        ed.visual_return_insert = false;
        ed.mode = Mode::Insert;
    } else {
        ed.mode = Mode::Normal;
    }
    ed.pending = PendingOp::None;
    ed.count_buf = 0;
}

fn handle_global_tab_shortcut(ed: &mut Editor, key: Key, mods: Mods) -> bool {
    let primary = mods.ctrl || mods.cmd;
    if primary && key == Key::Tab {
        ed.step_tab(if mods.shift { -1 } else { 1 });
        return true;
    }
    if primary && mods.shift {
        if matches!(key, Key::Char('t' | 'T')) {
            ed.new_tab(None);
            return true;
        }
        if matches!(key, Key::Char('w' | 'W')) {
            let active = ed.active_tab;
            ed.close_tab(active, false);
            return true;
        }
    }
    if mods.alt && !mods.ctrl && !mods.cmd
        && let Key::Char(ch) = key
        && ch.is_ascii_digit()
        && ch != '0'
    {
        let idx = (ch as usize) - ('1' as usize);
        if idx < ed.tabs.len() {
            ed.switch_tab(idx);
        }
        return true;
    }
    false
}

fn handle_tab_prefix_key(ed: &mut Editor, key: Key) {
    match key {
        Key::Char('n') => ed.new_tab(None),
        Key::Char('c') => {
            let active = ed.active_tab;
            ed.close_tab(active, false);
        }
        Key::Char('o') => ed.close_other_tabs(false),
        Key::Char('l' | ']') | Key::Right => ed.step_tab(1),
        Key::Char('h' | '[') | Key::Left => ed.step_tab(-1),
        Key::Char(ch @ '1'..='9') => {
            let idx = (ch as usize) - ('1' as usize);
            if idx < ed.tabs.len() {
                ed.switch_tab(idx);
            }
        }
        _ => {}
    }
}

fn handle_window_key(ed: &mut Editor, key: Key) {
    match key {
        Key::Char('v') => ed.vsplit(None),
        Key::Char('h') | Key::Left => {
            let idx = ed.active_split_idx();
            if idx > 0 {
                ed.set_active_split_idx(idx - 1);
                ed.focus = Focus::Editor;
            } else if ed.tree.visible {
                ed.focus = Focus::Tree;
            }
        }
        Key::Char('l') | Key::Right => {
            let idx = ed.active_split_idx();
            if idx + 1 < ed.splits().len() {
                ed.set_active_split_idx(idx + 1);
                ed.focus = Focus::Editor;
            }
        }
        Key::Char('w') => {
            let len = ed.splits().len();
            if len > 1 {
                let next = (ed.active_split_idx() + 1) % len;
                ed.set_active_split_idx(next);
                ed.focus = Focus::Editor;
            }
        }
        Key::Char('q' | 'c') => ed.close_split_or_buffer(false),
        Key::Char('=') => ed.equalize_splits(),
        _ => {}
    }
}

fn handle_leader_key(ed: &mut Editor, ch: char) {
    match ch {
        'e' => {
            if ed.tree.visible && ed.focus == Focus::Tree {
                ed.tree.visible = false;
                ed.focus = Focus::Editor;
            } else {
                ed.tree.visible = true;
                ed.tree.refresh();
                ed.focus = Focus::Tree;
            }
        }
        'o' => ed.open_picker(PickerKind::FindFiles, ""),
        'g' => ed.open_picker(PickerKind::LiveGrep, ""),
        'f' => {
            let word = ed
                .active_buffer_idx()
                .map(|bi| {
                    let cur = ed.active_split().map_or(Pos::default(), |s| s.cursor);
                    ed.buffers[bi].word_under_cursor(cur)
                })
                .unwrap_or_default();
            ed.open_picker(PickerKind::LiveGrep, word);
        }
        'b' => ed.open_picker(PickerKind::OpenBuffers, ""),
        's' => ed.save_active(None),
        'S' => ed.save_all(),
        'q' => ed.quit_all(false),
        'Q' => ed.close_split_or_buffer(false),
        'h' => {
            ed.search_highlight = false;
            ed.set_status("", false);
        }
        'P' => ed.toggle_markdown_preview(),
        'a' => {
            if let Some(bi) = ed.active_buffer_idx() {
                let bid = ed.buffers[bi].id;
                let cur = ed.active_split().map_or(Pos::default(), |s| s.cursor);
                match ed.mode {
                    Mode::Visual { anchor } => {
                        let lo = anchor.line.min(cur.line);
                        let hi = anchor.line.max(cur.line);
                        ed.inline_prompt.text.clear();
                        ed.inline_prompt.buffer_id = Some(bid);
                        ed.inline_prompt.start_line = lo;
                        ed.inline_prompt.end_line = hi;
                        ed.focus = Focus::InlinePrompt;
                    }
                    Mode::VisualLine { anchor_line } => {
                        let lo = anchor_line.min(cur.line);
                        let hi = anchor_line.max(cur.line);
                        ed.inline_prompt.text.clear();
                        ed.inline_prompt.buffer_id = Some(bid);
                        ed.inline_prompt.start_line = lo;
                        ed.inline_prompt.end_line = hi;
                        ed.focus = Focus::InlinePrompt;
                    }
                    _ => {
                        ed.effects.push(EditorEffect::RequestInlineAiComplete {
                            buffer_id: bid,
                            cursor: cur,
                        });
                    }
                }
            }
        }
        'A' => {
            let attachment = ed.active_buffer_idx().and_then(|bi| {
                let cur = ed.active_split().map_or(Pos::default(), |s| s.cursor);
                let (lo, hi) = match ed.mode {
                    Mode::Visual { anchor } => (anchor.line.min(cur.line), anchor.line.max(cur.line)),
                    Mode::VisualLine { anchor_line } => (anchor_line.min(cur.line), anchor_line.max(cur.line)),
                    _ => return None,
                };
                let rel = buffer_display_name(&ed.buffers[bi], &ed.cwd);
                Some(format!("@{rel}:L{}-L{}", lo + 1, hi + 1))
            });
            if matches!(ed.mode, Mode::Visual { .. } | Mode::VisualLine { .. }) {
                ed.mode = Mode::Normal;
            }
            ed.open_or_toggle_agent(attachment);
        }
        't' => {
            ed.pending = PendingOp::Tab;
        }
        ',' => ed.toggle_settings(),
        _ => {}
    }
}

fn handle_picker_key(ed: &mut Editor, key: Key, mods: Mods) {
    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('j' | 'n') => ed.picker.move_selection(1, 10),
            Key::Char('k' | 'p') => ed.picker.move_selection(-1, 10),
            Key::Char('c') => ed.close_picker(),
            Key::Char('v') => {
                let sel = ed.picker.selected;
                ed.open_picker_item(sel, true);
            }
            _ => {}
        }
        return;
    }
    match key {
        Key::Escape => ed.close_picker(),
        Key::Down => ed.picker.move_selection(1, 10),
        Key::Up => ed.picker.move_selection(-1, 10),
        Key::Enter => {
            let sel = ed.picker.selected;
            ed.open_picker_item(sel, false);
        }
        Key::Backspace => {
            pop_last_char(&mut ed.picker.query);
            ed.refresh_picker_query();
        }
        Key::Space => {
            ed.picker.query.push(' ');
            ed.refresh_picker_query();
        }
        Key::Char(ch) if (ch as u32) >= 32 => {
            ed.picker.query.push(ch);
            ed.refresh_picker_query();
        }
        _ => {}
    }
}

fn handle_tree_key(ed: &mut Editor, key: Key, mods: Mods) {
    if ed.tree.prompt_kind != TreePromptKind::None {
        if (mods.ctrl || mods.cmd) && key == Key::Char('c') {
            ed.tree.prompt_kind = TreePromptKind::None;
            ed.tree.prompt_input.clear();
            return;
        }
        match key {
            Key::Escape => {
                ed.tree.prompt_kind = TreePromptKind::None;
                ed.tree.prompt_input.clear();
            }
            Key::Backspace => pop_last_char(&mut ed.tree.prompt_input),
            Key::Enter => {
                let kind = ed.tree.prompt_kind;
                let input = std::mem::take(&mut ed.tree.prompt_input);
                ed.tree.prompt_kind = TreePromptKind::None;
                match kind {
                    TreePromptKind::Create => match ed.tree.create(&input) {
                        Ok(created) => {
                            if created.is_file() {
                                ed.open_path(&created.to_string_lossy());
                            }
                        }
                        Err(e) => ed.set_status(e, true),
                    },
                    TreePromptKind::Rename => {
                        if let Err(e) = ed.tree.rename_selected(&input) {
                            ed.set_status(e, true);
                        }
                    }
                    TreePromptKind::DeleteConfirm => {
                        let ans = input.trim().to_ascii_lowercase();
                        if (ans == "y" || ans == "yes")
                            && let Err(e) = ed.tree.delete_selected()
                        {
                            ed.set_status(e, true);
                        }
                    }
                    TreePromptKind::None => {}
                }
            }
            Key::Space => ed.tree.prompt_input.push(' '),
            Key::Char(ch) if !(mods.ctrl || mods.cmd) && (ch as u32) >= 32 => {
                ed.tree.prompt_input.push(ch);
            }
            _ => {}
        }
        return;
    }

    if ed.pending == PendingOp::Leader {
        ed.pending = PendingOp::None;
        if let Key::Char(ch) = key {
            handle_leader_key(ed, ch);
        }
        return;
    }
    if ed.pending == PendingOp::Tab {
        ed.pending = PendingOp::None;
        handle_tab_prefix_key(ed, key);
        return;
    }
    if ed.pending == PendingOp::Window {
        ed.pending = PendingOp::None;
        handle_window_key(ed, key);
        return;
    }
    if !mods.ctrl && !mods.cmd && !mods.alt && ed.config.leader_key.matches_key(&key) {
        ed.pending = PendingOp::Leader;
        return;
    }

    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('l') => ed.focus = Focus::Editor,
            Key::Char('w') => ed.pending = PendingOp::Window,
            _ => {}
        }
        return;
    }

    match key {
        Key::Escape => ed.focus = Focus::Editor,
        Key::Down | Key::Char('j') => {
            if ed.tree.selected + 1 < ed.tree.entries.len() {
                ed.tree.selected += 1;
                ed.tree.ensure_selected_visible();
            }
        }
        Key::Up | Key::Char('k') => {
            if ed.tree.selected > 0 {
                ed.tree.selected -= 1;
                ed.tree.ensure_selected_visible();
            }
        }
        Key::Enter | Key::Char('l' | 'o') => {
            if let Some(entry) = ed.tree.entries.get(ed.tree.selected).cloned() {
                if entry.is_dir {
                    let sel = ed.tree.selected;
                    ed.tree.toggle_expand(sel);
                } else {
                    ed.open_path(&entry.path.to_string_lossy());
                }
            }
        }
        Key::Char('h') => ed.tree.collapse_or_parent(),
        Key::Char('v') => {
            if let Some(entry) = ed.tree.entries.get(ed.tree.selected).cloned()
                && !entry.is_dir
            {
                ed.vsplit(Some(&entry.path.to_string_lossy()));
            }
        }
        Key::Char('-') | Key::Backspace => ed.cd_parent(true),
        Key::Char('C') => ed.cd_tree_selected(),
        Key::Char('a') => {
            ed.tree.prompt_kind = TreePromptKind::Create;
            ed.tree.prompt_input.clear();
        }
        Key::Char('r') => {
            if let Some(entry) = ed.tree.entries.get(ed.tree.selected) {
                ed.tree.prompt_input = entry.name.clone();
                ed.tree.prompt_kind = TreePromptKind::Rename;
            }
        }
        Key::Char('d') => {
            if ed.tree.selected < ed.tree.entries.len() {
                ed.tree.prompt_kind = TreePromptKind::DeleteConfirm;
                ed.tree.prompt_input.clear();
            }
        }
        Key::Char('c') => {
            if ed.tree.copy_selected() {
                ed.set_status("Copied entry", false);
            }
        }
        Key::Char('x') => {
            if ed.tree.cut_selected() {
                ed.set_status("Cut entry", false);
            }
        }
        Key::Char('p') => {
            if let Err(e) = ed.tree.paste() {
                ed.set_status(e, true);
            }
        }
        Key::Char('I') => {
            let next = !ed.config.respect_gitignore;
            ed.set_respect_gitignore(next);
        }
        Key::Char('R') => {
            ed.tree.refresh();
            ed.refresh_git();
        }
        Key::Char('q') => {
            ed.tree.visible = false;
            ed.focus = Focus::Editor;
        }
        Key::Char(':') => {
            ed.focus = Focus::Editor;
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        _ => {}
    }
}

fn handle_inline_prompt_key(ed: &mut Editor, key: Key, mods: Mods) {
    if (mods.ctrl || mods.cmd) && key == Key::Char('c') {
        ed.focus = Focus::Editor;
        return;
    }
    match key {
        Key::Escape => {
            ed.focus = Focus::Editor;
        }
        Key::Enter => {
            if mods.shift || mods.ctrl || mods.cmd {
                let prompt = ed.inline_prompt.text.trim().to_owned();
                if let Some(bid) = ed.inline_prompt.buffer_id
                    && !prompt.is_empty()
                {
                    ed.effects.push(EditorEffect::RequestInlineAiEdit {
                        buffer_id: bid,
                        start_line: ed.inline_prompt.start_line,
                        end_line: ed.inline_prompt.end_line,
                        prompt,
                    });
                }
                ed.focus = Focus::Editor;
                ed.mode = Mode::Normal;
            } else {
                ed.inline_prompt.text.push('\n');
            }
        }
        Key::Backspace => pop_last_char(&mut ed.inline_prompt.text),
        Key::Space => ed.inline_prompt.text.push(' '),
        Key::Char(ch) if !(mods.ctrl || mods.cmd) && (ch as u32) >= 32 => {
            ed.inline_prompt.text.push(ch);
        }
        _ => {}
    }
}

fn handle_settings_font_picker_key(
    ed: &mut Editor,
    key: Key,
    mods: Mods,
    commit_text: Option<&str>,
) {
    if let Some(txt) = commit_text {
        if !txt.is_empty() {
            ed.settings.font_picker.query.push_str(txt);
            ed.settings.refresh_font_picker(&ed.config, false);
        }
        return;
    }
    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('j' | 'n') => ed.settings.font_picker.move_selection(1),
            Key::Char('k' | 'p') => ed.settings.font_picker.move_selection(-1),
            Key::Char('c') => ed.settings.mode = ConfigMode::Browse,
            _ => {}
        }
        return;
    }
    match key {
        Key::Escape => ed.settings.mode = ConfigMode::Browse,
        Key::Tab => {
            ed.settings.font_picker.mono_only = !ed.settings.font_picker.mono_only;
            ed.settings.refresh_font_picker(&ed.config, false);
        }
        Key::Down => ed.settings.font_picker.move_selection(1),
        Key::Up => ed.settings.font_picker.move_selection(-1),
        Key::Enter => {
            if ed.settings.apply_selected_font(&mut ed.config) {
                ed.fonts_dirty = true;
                ed.persist_config();
            }
        }
        Key::Backspace => {
            pop_last_char(&mut ed.settings.font_picker.query);
            ed.settings.refresh_font_picker(&ed.config, false);
        }
        Key::Space => {
            ed.settings.font_picker.query.push(' ');
            ed.settings.refresh_font_picker(&ed.config, false);
        }
        Key::Char(ch) if (ch as u32) >= 32 => {
            ed.settings.font_picker.query.push(ch);
            ed.settings.refresh_font_picker(&ed.config, false);
        }
        _ => {}
    }
}

fn handle_settings_acp_edit_key(
    ed: &mut Editor,
    key: Key,
    mods: Mods,
    commit_text: Option<&str>,
) {
    if let Some(txt) = commit_text {
        if !txt.is_empty() {
            ed.settings.acp_edit_buf.push_str(txt);
        }
        return;
    }
    if is_paste_shortcut(key, mods) {
        if let Some(txt) = paste_single_line(ed) {
            ed.settings.acp_edit_buf.push_str(&txt);
        }
        return;
    }
    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('c') => {
                ed.settings.mode = ConfigMode::Browse;
                ed.settings.acp_edit_buf.clear();
            }
            Key::Char('u') => ed.settings.acp_edit_buf.clear(),
            _ => {}
        }
        return;
    }
    match key {
        Key::Escape => {
            ed.settings.mode = ConfigMode::Browse;
            ed.settings.acp_edit_buf.clear();
        }
        Key::Enter => {
            if ed.settings.commit_acp_edit(&mut ed.config) {
                ed.persist_config();
            }
        }
        Key::Backspace => pop_last_char(&mut ed.settings.acp_edit_buf),
        Key::Space => ed.settings.acp_edit_buf.push(' '),
        Key::Char(ch) if (ch as u32) >= 32 => ed.settings.acp_edit_buf.push(ch),
        _ => {}
    }
}

fn handle_settings_acp_key(ed: &mut Editor, key: Key, mods: Mods) {
    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('w') => ed.pending = PendingOp::Window,
            Key::Char('d') => {
                if let Some(sp) = ed.active_split_mut() {
                    sp.settings_scroll_y += 180.0;
                }
            }
            Key::Char('u') => {
                if let Some(sp) = ed.active_split_mut() {
                    sp.settings_scroll_y = (sp.settings_scroll_y - 180.0).max(0.0);
                }
            }
            _ => {}
        }
        return;
    }
    match key {
        Key::Escape | Key::Char('q') => ed.close_settings(),
        Key::Tab => {
            ed.settings.tab = ConfigTab::General;
            ed.settings.mode = ConfigMode::Browse;
        }
        Key::Down | Key::Char('j') => {
            if ed.config.acp_agents.is_empty() {
                ed.settings.acp_row = AcpConfigRow::Profiles;
            } else {
                ed.settings.acp_row = acp_config_row_step(ed.settings.acp_row, 1);
            }
        }
        Key::Up | Key::Char('k') => {
            if ed.config.acp_agents.is_empty() {
                ed.settings.acp_row = AcpConfigRow::Profiles;
            } else {
                ed.settings.acp_row = acp_config_row_step(ed.settings.acp_row, -1);
            }
        }
        Key::Left | Key::Char('h') => match ed.settings.acp_row {
            AcpConfigRow::Profiles => {
                if !ed.config.acp_agents.is_empty() && ed.settings.acp_selected > 0 {
                    ed.settings.acp_selected -= 1;
                }
            }
            AcpConfigRow::InlineAgent => {
                if ed.settings.cycle_acp_inline(&mut ed.config, -1) {
                    ed.persist_config();
                }
            }
            AcpConfigRow::Permissions => {
                ed.config.acp_permission_mode = ed.config.acp_permission_mode.step(-1);
                ed.persist_config();
            }
            _ => {}
        },
        Key::Right | Key::Char('l') => match ed.settings.acp_row {
            AcpConfigRow::Profiles => {
                if ed.settings.acp_selected + 1 < ed.config.acp_agents.len() {
                    ed.settings.acp_selected += 1;
                }
            }
            AcpConfigRow::InlineAgent => {
                if ed.settings.cycle_acp_inline(&mut ed.config, 1) {
                    ed.persist_config();
                }
            }
            AcpConfigRow::Permissions => {
                ed.config.acp_permission_mode = ed.config.acp_permission_mode.step(1);
                ed.persist_config();
            }
            _ => {}
        },
        Key::Enter | Key::Space => match ed.settings.acp_row {
            AcpConfigRow::Profiles => {
                if ed.config.acp_agents.is_empty() {
                    ed.settings.add_acp_profile(&mut ed.config);
                    ed.persist_config();
                }
            }
            AcpConfigRow::Name => {
                let _ = ed.settings.start_acp_edit(&ed.config, AcpEditField::Name);
            }
            AcpConfigRow::Command => {
                let _ = ed
                    .settings
                    .start_acp_edit(&ed.config, AcpEditField::Command);
            }
            AcpConfigRow::Args => {
                let _ = ed.settings.start_acp_edit(&ed.config, AcpEditField::Args);
            }
            AcpConfigRow::Env => {
                let _ = ed.settings.start_acp_edit(&ed.config, AcpEditField::Env);
            }
            AcpConfigRow::DefaultAgent => {
                if ed.settings.toggle_acp_default(&mut ed.config) {
                    ed.persist_config();
                }
            }
            AcpConfigRow::InlineAgent => {
                if ed.settings.cycle_acp_inline(&mut ed.config, 1) {
                    ed.persist_config();
                }
            }
            AcpConfigRow::Permissions => {
                ed.config.acp_permission_mode = ed.config.acp_permission_mode.step(1);
                ed.persist_config();
            }
            AcpConfigRow::Actions => ed.request_acp_probe(),
        },
        Key::Char('t') => ed.request_acp_probe(),
        Key::Char('a') => {
            ed.settings.add_acp_profile(&mut ed.config);
            ed.persist_config();
        }
        Key::Char('x') => {
            if ed.settings.remove_acp_profile(&mut ed.config) {
                ed.persist_config();
            }
        }
        Key::Char(':') => {
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        _ => {}
    }
}

fn handle_settings_split_key(
    ed: &mut Editor,
    key: Key,
    mods: Mods,
    commit_text: Option<&str>,
) {
    if ed.pending == PendingOp::Window {
        ed.pending = PendingOp::None;
        handle_window_key(ed, key);
        return;
    }
    match ed.settings.mode {
        ConfigMode::CaptureLeader => {
            if commit_text.is_some() {
                return;
            }
            if key == Key::Escape {
                ed.settings.mode = ConfigMode::Browse;
                return;
            }
            if mods.ctrl || mods.cmd || mods.alt {
                return;
            }
            if let Some(lk) = LeaderKey::from_key(&key) {
                ed.apply_leader_key(lk);
            }
            return;
        }
        ConfigMode::PickFont { .. } => {
            handle_settings_font_picker_key(ed, key, mods, commit_text);
            return;
        }
        ConfigMode::EditAcpField { .. } => {
            handle_settings_acp_edit_key(ed, key, mods, commit_text);
            return;
        }
        ConfigMode::Browse => {}
    }
    if commit_text.is_some() {
        return;
    }
    if ed.settings.tab == ConfigTab::Acp {
        handle_settings_acp_key(ed, key, mods);
        return;
    }
    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('w') => ed.pending = PendingOp::Window,
            Key::Char('d') => {
                if let Some(sp) = ed.active_split_mut() {
                    sp.settings_scroll_y += 180.0;
                }
            }
            Key::Char('u') => {
                if let Some(sp) = ed.active_split_mut() {
                    sp.settings_scroll_y = (sp.settings_scroll_y - 180.0).max(0.0);
                }
            }
            _ => {}
        }
        return;
    }
    match key {
        Key::Escape | Key::Char('q') => ed.close_settings(),
        Key::Tab => {
            ed.settings.tab = ConfigTab::Acp;
            ed.settings.mode = ConfigMode::Browse;
            if ed.config.acp_agents.is_empty() {
                ed.settings.acp_row = AcpConfigRow::Profiles;
            }
        }
        Key::Down | Key::Char('j') => {
            ed.settings.row = config_row_step(ed.config.theme, ed.settings.row, 1);
        }
        Key::Up | Key::Char('k') => {
            ed.settings.row = config_row_step(ed.config.theme, ed.settings.row, -1);
        }
        Key::Left | Key::Char('h') => {
            let row = ed.settings.row;
            ed.apply_config_adjust(row, -1);
        }
        Key::Right | Key::Char('l') => {
            let row = ed.settings.row;
            ed.apply_config_adjust(row, 1);
        }
        Key::Enter | Key::Space => {
            let row = ed.settings.row;
            match row {
                ConfigRow::CodeFont => ed.settings.open_font_picker(&ed.config, FontTarget::Code),
                ConfigRow::ChromeFont => {
                    ed.settings.open_font_picker(&ed.config, FontTarget::Chrome);
                }
                ConfigRow::LeaderKey => ed.settings.mode = ConfigMode::CaptureLeader,
                _ => ed.apply_config_adjust(row, 1),
            }
        }
        Key::Backspace | Key::Char('r') => match ed.settings.row {
            ConfigRow::CodeFont => {
                ed.settings.reset_font(&mut ed.config, FontTarget::Code);
                ed.fonts_dirty = true;
                ed.persist_config();
            }
            ConfigRow::ChromeFont => {
                ed.settings.reset_font(&mut ed.config, FontTarget::Chrome);
                ed.fonts_dirty = true;
                ed.persist_config();
            }
            _ => {}
        },
        Key::Char(':') => {
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        _ => {}
    }
}

fn handle_agent_split_key(ed: &mut Editor, key: Key, mods: Mods, commit_text: Option<&str>) {
    if ed.pending == PendingOp::Window {
        ed.pending = PendingOp::None;
        handle_window_key(ed, key);
        return;
    }
    if ed.agent_composer_focused {
        if let Some(txt) = commit_text {
            ed.agent_composer_text.push_str(txt);
            return;
        }
        match key {
            Key::Escape => ed.agent_composer_focused = false,
            Key::Backspace => pop_last_char(&mut ed.agent_composer_text),
            Key::Enter if mods.shift => ed.agent_composer_text.push('\n'),
            Key::Enter => {
                ed.agent_composer_text.clear();
            }
            Key::Space => ed.agent_composer_text.push(' '),
            Key::Char(ch) if !(mods.ctrl || mods.cmd) && (ch as u32) >= 32 => {
                ed.agent_composer_text.push(ch);
            }
            _ => {}
        }
        return;
    }
    if (mods.ctrl || mods.cmd) && key == Key::Char('w') {
        ed.pending = PendingOp::Window;
        return;
    }
    match key {
        Key::Char('i' | 'a') => ed.agent_composer_focused = true,
        Key::Char('q') => {
            if let Some(sid) = ed.active_agent_session_id() {
                ed.close_agent_session(sid);
            }
        }
        Key::Char(':') => {
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        _ => {}
    }
}

fn handle_preview_split_key(ed: &mut Editor, key: Key, mods: Mods) {
    if ed.pending == PendingOp::Window {
        ed.pending = PendingOp::None;
        handle_window_key(ed, key);
        return;
    }
    if ed.pending == PendingOp::Leader {
        ed.pending = PendingOp::None;
        if let Key::Char(ch) = key {
            handle_leader_key(ed, ch);
        }
        return;
    }
    if ed.pending == PendingOp::Tab {
        ed.pending = PendingOp::None;
        handle_tab_prefix_key(ed, key);
        return;
    }
    if !mods.ctrl && !mods.cmd && !mods.alt && ed.config.leader_key.matches_key(&key) {
        ed.pending = PendingOp::Leader;
        return;
    }
    if (mods.ctrl || mods.cmd) && key == Key::Char('w') {
        ed.pending = PendingOp::Window;
        return;
    }
    match key {
        Key::Char('j') | Key::Down => {
            if let Some(sp) = ed.active_split_mut() {
                sp.preview_scroll_y += 40.0;
            }
        }
        Key::Char('k') | Key::Up => {
            if let Some(sp) = ed.active_split_mut() {
                sp.preview_scroll_y = (sp.preview_scroll_y - 40.0).max(0.0);
            }
        }
        Key::Char('q') => ed.close_split_or_buffer(true),
        Key::Char(':') => {
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        _ => {}
    }
}

fn handle_media_split_key(ed: &mut Editor, key: Key, mods: Mods, is_video: bool) {
    if ed.pending == PendingOp::Window {
        ed.pending = PendingOp::None;
        handle_window_key(ed, key);
        return;
    }
    if let PendingOp::Go { had_count } = ed.pending {
        ed.pending = PendingOp::None;
        let count = take_count(ed);
        match key {
            Key::Char('t') => {
                if had_count {
                    if count >= 1 && count <= ed.tabs.len() {
                        ed.switch_tab(count - 1);
                    }
                } else {
                    ed.step_tab(1);
                }
            }
            Key::Char('T') => ed.step_tab(-(count as isize)),
            _ => {}
        }
        return;
    }
    if (mods.ctrl || mods.cmd) && key == Key::Char('w') {
        ed.pending = PendingOp::Window;
        return;
    }
    if is_video && key == Key::Space {
        return;
    }
    match key {
        Key::Char('g') => {
            ed.pending = PendingOp::Go {
                had_count: ed.count_buf > 0,
            };
        }
        Key::Char(':') => {
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        Key::Char('+' | '=') if !is_video => {
            if let Some(sp) = ed.active_split_mut() {
                sp.zoom = (sp.zoom * 1.25).min(4.0);
            }
        }
        Key::Char('-') if !is_video => {
            if let Some(sp) = ed.active_split_mut() {
                sp.zoom = (sp.zoom * 0.8).max(0.25);
            }
        }
        Key::Char('0') if !is_video => {
            if let Some(sp) = ed.active_split_mut() {
                sp.zoom = 1.0;
                sp.pan_x = 0.0;
                sp.pan_y = 0.0;
            }
        }
        Key::Char(d @ '1'..='9') => {
            let digit = (d as usize) - ('0' as usize);
            ed.count_buf = (ed.count_buf * 10 + digit).min(9999);
        }
        _ => {}
    }
}

fn run_search_jump(ed: &mut Editor, bi: usize, forward: bool) {
    if ed.search_query.is_empty() {
        return;
    }
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    let query = ed.search_query.clone();
    if let Ok(Some(hit)) = find_next_match(&mut ed.buffers[bi], &query, cur, forward) {
        ed.tabs[ed.active_tab].splits[sp_idx].cursor = hit;
        ed.sync_desired_vcol();
        ed.ensure_cursor_visible();
    } else {
        ed.set_status(format!("Pattern not found: {query}"), true);
    }
}

fn apply_motion(ed: &mut Editor, bi: usize, key: Key, count: usize) -> bool {
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    let n = ed.buffers[bi].line_count();
    if n == 0 {
        return false;
    }
    match key {
        Key::Char('h') | Key::Left => {
            let next = Pos::new(cur.line, cur.col.saturating_sub(count));
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('l') | Key::Right => {
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            let max_col = len.saturating_sub(1);
            let next = Pos::new(cur.line, cur.col.saturating_add(count).min(max_col));
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('j') | Key::Down => {
            move_vertical_visual(ed, bi, count as isize, false);
            true
        }
        Key::Char('k') | Key::Up => {
            move_vertical_visual(ed, bi, -(count as isize), false);
            true
        }
        Key::Char('0') | Key::Home => {
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, 0);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('^') => {
            let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
            let col = first_non_blank_bytes(line.as_bytes());
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, col);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('$') | Key::End => {
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor =
                Pos::new(cur.line, len.saturating_sub(1));
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('w') => {
            let mut p = cur;
            for _ in 0..count {
                let _ = ed.buffers[bi].ensure_lines(p.line, (p.line + 1).min(n - 1));
                p = ed.buffers[bi].word_forward(p);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('b') => {
            let mut p = cur;
            for _ in 0..count {
                let _ = ed.buffers[bi].ensure_lines(p.line.saturating_sub(1), p.line);
                p = ed.buffers[bi].word_backward(p);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('e') => {
            let mut p = cur;
            for _ in 0..count {
                let _ = ed.buffers[bi].ensure_lines(p.line, (p.line + 1).min(n - 1));
                p = ed.buffers[bi].word_end(p);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('W') => {
            let mut p = cur;
            for _ in 0..count {
                p = word_big_forward(&mut ed.buffers[bi], p);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('B') => {
            let mut p = cur;
            for _ in 0..count {
                p = word_big_backward(&mut ed.buffers[bi], p);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('E') => {
            let mut p = cur;
            for _ in 0..count {
                p = word_big_end(&mut ed.buffers[bi], p);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('%') => {
            let _ = ed.buffers[bi].ensure_lines(cur.line, cur.line);
            if let Some(hit) = ed.buffers[bi].match_bracket(cur) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = hit;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
            true
        }
        Key::Char('{') => {
            let mut line = cur.line;
            for _ in 0..count {
                line = ed.buffers[bi].paragraph_prev(line).unwrap_or(line);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(line, 0);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char('}') => {
            let mut line = cur.line;
            for _ in 0..count {
                line = ed.buffers[bi].paragraph_next(line).unwrap_or(line);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(line, 0);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
            true
        }
        Key::Char(';') | Key::Char(',') => {
            if let Some(last) = ed.last_find {
                let forward = if key == Key::Char(';') {
                    last.forward
                } else {
                    !last.forward
                };
                let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
                let mut col = cur.col;
                for _ in 0..count {
                    if let Some(hit) = find_char_in_line(
                        &line,
                        col,
                        CharFind {
                            target: last.ch,
                            forward,
                            till: last.till,
                        },
                    ) {
                        col = hit;
                    }
                }
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, col);
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
            true
        }
        _ => false,
    }
}

fn apply_op_on_range(
    ed: &mut Editor,
    bi: usize,
    op: OpKind,
    p0: Pos,
    p1: Pos,
    inclusive: bool,
) {
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    match op {
        OpKind::Yank => {
            if let Ok(text) = ed.buffers[bi].extract_range(p0, p1, inclusive) {
                ed.set_yank(text, RegisterKind::Charwise);
            }
        }
        OpKind::Delete => {
            ed.buffers[bi].push_undo(cur);
            if let Ok((yanked, next)) = ed.buffers[bi].delete_range(p0, p1, inclusive) {
                ed.set_yank(yanked, RegisterKind::Charwise);
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        OpKind::Change => {
            ed.buffers[bi].push_undo(cur);
            if let Ok((yanked, _)) = ed.buffers[bi].delete_range(p0, p1, inclusive) {
                ed.set_yank(yanked, RegisterKind::Charwise);
                let (lo, _) = order_pos(p0, p1);
                let ins = ed.buffers[bi].clamp_pos_io(lo, true).unwrap_or(lo);
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = ins;
                ed.mode = Mode::Insert;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
    }
}

fn apply_op_on_lines(ed: &mut Editor, bi: usize, op: OpKind, l0: usize, l1: usize) {
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    match op {
        OpKind::Yank => {
            if let Ok(text) = ed.buffers[bi].extract_lines(l0, l1) {
                ed.set_yank(text, RegisterKind::Linewise);
            }
        }
        OpKind::Delete => {
            ed.buffers[bi].push_undo(cur);
            if let Ok((yanked, next)) = ed.buffers[bi].delete_lines(l0, l1) {
                ed.set_yank(yanked, RegisterKind::Linewise);
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        OpKind::Change => {
            ed.buffers[bi].push_undo(cur);
            let lo = l0.min(l1);
            let hi = l0.max(l1);
            if let Ok(yanked) = ed.buffers[bi].extract_lines(lo, hi) {
                ed.set_yank(yanked, RegisterKind::Linewise);
            }
            if let Ok(next) = ed.buffers[bi].replace_lines(lo, hi, "") {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.mode = Mode::Insert;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
    }
}

fn apply_operator_motion(ed: &mut Editor, bi: usize, op: OpKind, key: Key, count: usize) {
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    let n = ed.buffers[bi].line_count();
    if n == 0 {
        return;
    }

    match key {
        Key::Char('i') => {
            ed.pending = PendingOp::TextObj { op, around: false };
            return;
        }
        Key::Char('a') => {
            ed.pending = PendingOp::TextObj { op, around: true };
            return;
        }
        _ => {}
    }

    let is_doubled = matches!(
        (op, key),
        (OpKind::Delete, Key::Char('d'))
            | (OpKind::Change, Key::Char('c'))
            | (OpKind::Yank, Key::Char('y'))
    );
    if is_doubled {
        let l1 = cur.line.saturating_add(count - 1).min(n - 1);
        apply_op_on_lines(ed, bi, op, cur.line, l1);
        if op == OpKind::Delete {
            ed.last_edit = Some(RepeatableEdit::DeleteLines { count });
        }
        return;
    }

    match key {
        Key::Char('j') | Key::Down => {
            let l1 = cur.line.saturating_add(count).min(n - 1);
            apply_op_on_lines(ed, bi, op, cur.line, l1);
        }
        Key::Char('k') | Key::Up => {
            let l0 = cur.line.saturating_sub(count);
            apply_op_on_lines(ed, bi, op, l0, cur.line);
        }
        Key::Char('G') => {
            apply_op_on_lines(ed, bi, op, cur.line, n - 1);
        }
        Key::Char('w') => {
            let mut end = cur;
            for _ in 0..count {
                let _ = ed.buffers[bi].ensure_lines(end.line, (end.line + 1).min(n - 1));
                end = ed.buffers[bi].word_forward(end);
            }
            if end.line > cur.line {
                let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
                apply_op_on_range(ed, bi, op, cur, Pos::new(cur.line, len), false);
            } else {
                apply_op_on_range(ed, bi, op, cur, end, false);
            }
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: 'w', count });
            }
        }
        Key::Char('W') => {
            let mut end = cur;
            for _ in 0..count {
                end = word_big_forward(&mut ed.buffers[bi], end);
            }
            if end.line > cur.line {
                let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
                apply_op_on_range(ed, bi, op, cur, Pos::new(cur.line, len), false);
            } else {
                apply_op_on_range(ed, bi, op, cur, end, false);
            }
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: 'W', count });
            }
        }
        Key::Char('e') => {
            let mut end = cur;
            for _ in 0..count {
                let _ = ed.buffers[bi].ensure_lines(end.line, (end.line + 1).min(n - 1));
                end = ed.buffers[bi].word_end(end);
            }
            apply_op_on_range(ed, bi, op, cur, end, true);
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: 'e', count });
            }
        }
        Key::Char('E') => {
            let mut end = cur;
            for _ in 0..count {
                end = word_big_end(&mut ed.buffers[bi], end);
            }
            apply_op_on_range(ed, bi, op, cur, end, true);
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: 'E', count });
            }
        }
        Key::Char('b') => {
            let mut dst = cur;
            for _ in 0..count {
                let _ = ed.buffers[bi].ensure_lines(dst.line.saturating_sub(1), dst.line);
                dst = ed.buffers[bi].word_backward(dst);
            }
            apply_op_on_range(ed, bi, op, dst, cur, false);
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: 'b', count });
            }
        }
        Key::Char('B') => {
            let mut dst = cur;
            for _ in 0..count {
                dst = word_big_backward(&mut ed.buffers[bi], dst);
            }
            apply_op_on_range(ed, bi, op, dst, cur, false);
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: 'B', count });
            }
        }
        Key::Char('$') | Key::End => {
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            if len > 0 {
                apply_op_on_range(ed, bi, op, cur, Pos::new(cur.line, len - 1), true);
            }
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteToEol);
            }
        }
        Key::Char('0') | Key::Home => {
            apply_op_on_range(ed, bi, op, Pos::new(cur.line, 0), cur, false);
            if op == OpKind::Delete {
                ed.last_edit = Some(RepeatableEdit::DeleteMotion { motion: '0', count });
            }
        }
        Key::Char('^') => {
            let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
            let col = first_non_blank_bytes(line.as_bytes());
            let target = Pos::new(cur.line, col);
            if target < cur {
                apply_op_on_range(ed, bi, op, target, cur, false);
            } else {
                apply_op_on_range(ed, bi, op, cur, target, false);
            }
        }
        Key::Char('%') => {
            let _ = ed.buffers[bi].ensure_lines(cur.line, cur.line);
            if let Some(hit) = ed.buffers[bi].match_bracket(cur) {
                apply_op_on_range(ed, bi, op, cur, hit, true);
            }
        }
        _ => {}
    }
}

fn replay_last_edit(ed: &mut Editor, bi: usize) {
    let Some(edit) = ed.last_edit.clone() else {
        return;
    };
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    let n = ed.buffers[bi].line_count();
    if n == 0 {
        return;
    }
    match edit {
        RepeatableEdit::DeleteChar { count } => {
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            let mut yanked = String::new();
            for _ in 0..count {
                if let Ok((ch, next)) = ed.buffers[bi].delete_char_at(pos) {
                    if ch.is_empty() {
                        break;
                    }
                    yanked.push_str(&ch);
                    pos = next;
                }
            }
            if !yanked.is_empty() {
                ed.set_yank(yanked, RegisterKind::Charwise);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        RepeatableEdit::DeleteCharBefore { count } => {
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            for _ in 0..count {
                if pos.col == 0 {
                    break;
                }
                if let Ok((_, next)) = ed.buffers[bi].delete_char_at(Pos::new(pos.line, pos.col - 1)) {
                    pos = next;
                }
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        RepeatableEdit::ReplaceChar { ch, count } => {
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            for i in 0..count {
                let target = Pos::new(pos.line, pos.col + i);
                if let Ok(next) = ed.buffers[bi].replace_char_at(target, ch) {
                    pos = next;
                }
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        RepeatableEdit::JoinLine { count } => {
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            for _ in 0..count {
                if let Ok(next) = ed.buffers[bi].join_line(pos.line) {
                    pos = next;
                }
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        RepeatableEdit::DeleteLines { count } => {
            let l1 = cur.line.saturating_add(count - 1).min(n - 1);
            apply_op_on_lines(ed, bi, OpKind::Delete, cur.line, l1);
        }
        RepeatableEdit::DeleteToEol => {
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            if len > 0 {
                apply_op_on_range(ed, bi, OpKind::Delete, cur, Pos::new(cur.line, len - 1), true);
            }
        }
        RepeatableEdit::IndentLines { count } => {
            ed.buffers[bi].push_undo(cur);
            let l1 = cur.line.saturating_add(count - 1).min(n - 1);
            let tw = usize::from(ed.config.tab_width);
            let _ = ed.buffers[bi].indent_lines(cur.line, l1, tw);
        }
        RepeatableEdit::DedentLines { count } => {
            ed.buffers[bi].push_undo(cur);
            let l1 = cur.line.saturating_add(count - 1).min(n - 1);
            let tw = usize::from(ed.config.tab_width);
            let _ = ed.buffers[bi].dedent_lines(cur.line, l1, tw);
        }
        RepeatableEdit::Paste { after } => {
            paste_normal(ed, bi, after, false);
        }
        RepeatableEdit::DeleteMotion { motion, count } => {
            apply_operator_motion(ed, bi, OpKind::Delete, Key::Char(motion), count);
        }
        RepeatableEdit::DeleteTextObj { around, obj } => {
            if let Some((p0, p1)) = text_object_range(&mut ed.buffers[bi], cur, around, obj) {
                apply_op_on_range(ed, bi, OpKind::Delete, p0, p1, true);
            }
        }
    }
}

fn handle_insert_key(
    ed: &mut Editor,
    bi: usize,
    key: Key,
    mods: Mods,
    commit_text: Option<&str>,
) {
    let sp_idx = ed.active_split_idx();
    if let Some(txt) = commit_text {
        if !txt.is_empty() {
            let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
            if let Ok(next) = ed.buffers[bi].insert_str(cur, txt) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        return;
    }

    if is_paste_shortcut(key, mods) {
        if let Some(payload) = ed.paste_payload(true) {
            let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
            if let Ok(next) = ed.buffers[bi].insert_str(cur, &payload.text) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        return;
    }
    if (mods.cmd && mods.shift && key == Key::Char('c'))
        || ((mods.cmd || mods.ctrl) && key == Key::Insert)
    {
        let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
        if let Ok(line) = ed.buffers[bi].line(cur.line) {
            ed.set_yank(line, RegisterKind::Linewise);
        }
        return;
    }
    if (mods.cmd && mods.shift && key == Key::Char('x')) || (mods.shift && key == Key::Delete) {
        let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
        if let Ok((yanked, next)) = ed.buffers[bi].delete_lines(cur.line, cur.line) {
            ed.set_yank(yanked, RegisterKind::Linewise);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        return;
    }

    let is_exit = key == Key::Escape
        || ((mods.ctrl || mods.cmd) && !mods.shift && key == Key::Char('c'))
        || (mods.ctrl && key == Key::Char('['));
    if is_exit {
        let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
        let stepped = Pos::new(cur.line, cur.col.saturating_sub(1));
        ed.tabs[ed.active_tab].splits[sp_idx].cursor = ed.buffers[bi]
            .clamp_pos_io(stepped, false)
            .unwrap_or(stepped);
        ed.mode = Mode::Normal;
        ed.sync_desired_vcol();
        ed.ensure_cursor_visible();
        return;
    }

    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    match key {
        Key::Enter => {
            let at_eof_without_nl = !ed.buffers[bi].store.ends_with_nl()
                && cur.line + 1 == ed.buffers[bi].line_count()
                && cur.col >= ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            let indent = ed.buffers[bi]
                .line(cur.line)
                .map_or(0, |l| l.as_bytes().iter().take_while(|&&b| b == b' ').count().min(cur.col));
            let res = if at_eof_without_nl && indent == 0 {
                let end = ed.buffers[bi].byte_len();
                ed.buffers[bi]
                    .splice_bytes(end, end, b"\n\n")
                    .map(|()| Pos::new(cur.line + 1, 0))
            } else {
                ed.buffers[bi].insert_newline_autoindent(cur)
            };
            if let Ok(next) = res {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        Key::Tab => {
            let spaces = " ".repeat(usize::from(ed.config.tab_width));
            if let Ok(next) = ed.buffers[bi].insert_str(cur, &spaces) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        Key::Backspace => {
            if let Ok(next) = ed.buffers[bi].backspace(cur) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        Key::Delete => {
            let line_len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            if cur.col < line_len {
                let _ = ed.buffers[bi].delete_char_at(cur);
            } else if cur.line + 1 < ed.buffers[bi].line_count() {
                let _ = ed.buffers[bi].backspace(Pos::new(cur.line + 1, 0));
            }
            ed.ensure_cursor_visible();
        }
        Key::Left => {
            ed.tabs[ed.active_tab].splits[sp_idx].cursor =
                Pos::new(cur.line, cur.col.saturating_sub(1));
            ed.sync_desired_vcol();
        }
        Key::Right => {
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, (cur.col + 1).min(len));
            ed.sync_desired_vcol();
        }
        Key::Up => move_vertical_visual(ed, bi, -1, true),
        Key::Down => move_vertical_visual(ed, bi, 1, true),
        Key::Home => {
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, 0);
            ed.sync_desired_vcol();
        }
        Key::End => {
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, len);
            ed.sync_desired_vcol();
        }
        Key::Space if !(mods.ctrl || mods.cmd) => {
            if let Ok(next) = ed.buffers[bi].insert_char(cur, ' ') {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        Key::Char(ch) if !(mods.ctrl || mods.cmd) && (ch as u32) >= 32 => {
            if let Ok(next) = ed.buffers[bi].insert_char(cur, ch) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        _ => {}
    }
}

fn handle_visual_key(ed: &mut Editor, bi: usize, key: Key, mods: Mods) {
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;

    if is_copy_shortcut(key, mods) {
        match ed.mode {
            Mode::Visual { anchor } => {
                if let Ok(text) = ed.buffers[bi].extract_range(anchor, cur, true) {
                    ed.set_yank(text, RegisterKind::Charwise);
                }
            }
            Mode::VisualLine { anchor_line } => {
                let lo = anchor_line.min(cur.line);
                let hi = anchor_line.max(cur.line);
                if let Ok(text) = ed.buffers[bi].extract_lines(lo, hi) {
                    ed.set_yank(text, RegisterKind::Linewise);
                }
            }
            _ => {}
        }
        exit_visual_mode(ed);
        return;
    }
    if is_cut_shortcut(key, mods) {
        ed.buffers[bi].push_undo(cur);
        match ed.mode {
            Mode::Visual { anchor } => {
                if let Ok((yanked, next)) = ed.buffers[bi].delete_range(anchor, cur, true) {
                    ed.set_yank(yanked, RegisterKind::Charwise);
                    ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                }
            }
            Mode::VisualLine { anchor_line } => {
                let lo = anchor_line.min(cur.line);
                let hi = anchor_line.max(cur.line);
                if let Ok((yanked, next)) = ed.buffers[bi].delete_lines(lo, hi) {
                    ed.set_yank(yanked, RegisterKind::Linewise);
                    ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                }
            }
            _ => {}
        }
        exit_visual_mode(ed);
        ed.sync_desired_vcol();
        ed.ensure_cursor_visible();
        return;
    }
    if is_paste_shortcut(key, mods) {
        paste_over_visual(ed, bi, true);
        return;
    }

    if ed.pending == PendingOp::Leader {
        ed.pending = PendingOp::None;
        if let Key::Char(ch) = key {
            handle_leader_key(ed, ch);
        }
        return;
    }
    if ed.pending == PendingOp::Register {
        ed.pending = PendingOp::None;
        return;
    }
    if let PendingOp::TextObj { around, .. } = ed.pending {
        ed.pending = PendingOp::None;
        if let Key::Char(obj) = key
            && let Some((p0, p1)) = text_object_range(&mut ed.buffers[bi], cur, around, obj)
        {
            ed.mode = Mode::Visual { anchor: p0 };
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = p1;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        return;
    }
    if let PendingOp::FindChar { forward, till } = ed.pending {
        ed.pending = PendingOp::None;
        if let Key::Char(target) = key {
            let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
            if let Some(hit) = find_char_in_line(&line, cur.col, CharFind { target, forward, till })
            {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, hit);
                ed.last_find = Some(LastFind {
                    ch: target,
                    forward,
                    till,
                });
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        return;
    }
    if let PendingOp::Go { had_count } = ed.pending {
        ed.pending = PendingOp::None;
        let count = take_count(ed);
        match key {
            Key::Char('g') => {
                let target_line = if had_count {
                    count
                        .saturating_sub(1)
                        .min(ed.buffers[bi].line_count().saturating_sub(1))
                } else {
                    0
                };
                let line = ed.buffers[bi].line(target_line).unwrap_or_default();
                let col = first_non_blank_bytes(line.as_bytes());
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(target_line, col);
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
            Key::Char('j') => move_vertical_visual(ed, bi, count as isize, false),
            Key::Char('k') => move_vertical_visual(ed, bi, -(count as isize), false),
            _ => {}
        }
        return;
    }

    if !mods.ctrl && !mods.cmd && !mods.alt && ed.config.leader_key.matches_key(&key) {
        ed.pending = PendingOp::Leader;
        return;
    }

    if (mods.ctrl || mods.cmd) && !mods.shift {
        match key {
            Key::Char('c') => {
                exit_visual_mode(ed);
                return;
            }
            Key::Char('d') => {
                let half = (ed.tabs[ed.active_tab].splits[sp_idx].last_rows / 2).max(10) as isize;
                move_vertical_visual(ed, bi, half, false);
                return;
            }
            Key::Char('u') => {
                let half = (ed.tabs[ed.active_tab].splits[sp_idx].last_rows / 2).max(10) as isize;
                move_vertical_visual(ed, bi, -half, false);
                return;
            }
            _ => {}
        }
    }

    match key {
        Key::Escape => exit_visual_mode(ed),
        Key::Char('v') => {
            if matches!(ed.mode, Mode::Visual { .. }) {
                exit_visual_mode(ed);
            } else {
                ed.mode = Mode::Visual { anchor: cur };
            }
        }
        Key::Char('V') => {
            if matches!(ed.mode, Mode::VisualLine { .. }) {
                exit_visual_mode(ed);
            } else {
                ed.mode = Mode::VisualLine {
                    anchor_line: cur.line,
                };
            }
        }
        Key::Char('i') => {
            ed.pending = PendingOp::TextObj {
                op: OpKind::Yank,
                around: false,
            };
        }
        Key::Char('a') => {
            ed.pending = PendingOp::TextObj {
                op: OpKind::Yank,
                around: true,
            };
        }
        Key::Char('"') => ed.pending = PendingOp::Register,
        Key::Char('g') => {
            ed.pending = PendingOp::Go {
                had_count: ed.count_buf > 0,
            };
        }
        Key::Char('G') => {
            let n = ed.buffers[bi].line_count();
            let target_line = if ed.count_buf > 0 {
                let c = take_count(ed);
                c.saturating_sub(1).min(n.saturating_sub(1))
            } else {
                n.saturating_sub(1)
            };
            let line = ed.buffers[bi].line(target_line).unwrap_or_default();
            let col = first_non_blank_bytes(line.as_bytes());
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(target_line, col);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('f') => {
            ed.pending = PendingOp::FindChar {
                forward: true,
                till: false,
            };
        }
        Key::Char('F') => {
            ed.pending = PendingOp::FindChar {
                forward: false,
                till: false,
            };
        }
        Key::Char('t') => {
            ed.pending = PendingOp::FindChar {
                forward: true,
                till: true,
            };
        }
        Key::Char('T') => {
            ed.pending = PendingOp::FindChar {
                forward: false,
                till: true,
            };
        }
        Key::Char('y') => {
            match ed.mode {
                Mode::Visual { anchor } => {
                    if let Ok(text) = ed.buffers[bi].extract_range(anchor, cur, true) {
                        ed.set_yank(text, RegisterKind::Charwise);
                    }
                }
                Mode::VisualLine { anchor_line } => {
                    let lo = anchor_line.min(cur.line);
                    let hi = anchor_line.max(cur.line);
                    if let Ok(text) = ed.buffers[bi].extract_lines(lo, hi) {
                        ed.set_yank(text, RegisterKind::Linewise);
                    }
                }
                _ => {}
            }
            exit_visual_mode(ed);
        }
        Key::Char('d' | 'x') => {
            ed.buffers[bi].push_undo(cur);
            match ed.mode {
                Mode::Visual { anchor } => {
                    if let Ok((yanked, next)) = ed.buffers[bi].delete_range(anchor, cur, true) {
                        ed.set_yank(yanked, RegisterKind::Charwise);
                        ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                    }
                }
                Mode::VisualLine { anchor_line } => {
                    let lo = anchor_line.min(cur.line);
                    let hi = anchor_line.max(cur.line);
                    if let Ok((yanked, next)) = ed.buffers[bi].delete_lines(lo, hi) {
                        ed.set_yank(yanked, RegisterKind::Linewise);
                        ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                    }
                }
                _ => {}
            }
            exit_visual_mode(ed);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('c') => {
            ed.buffers[bi].push_undo(cur);
            let next_pos = match ed.mode {
                Mode::Visual { anchor } => {
                    let (p0, p1) = order_pos(anchor, cur);
                    if let Ok((yanked, _)) = ed.buffers[bi].delete_range(p0, p1, true) {
                        ed.set_yank(yanked, RegisterKind::Charwise);
                    }
                    ed.buffers[bi].clamp_pos_io(p0, true).unwrap_or(p0)
                }
                Mode::VisualLine { anchor_line } => {
                    let lo = anchor_line.min(cur.line);
                    let hi = anchor_line.max(cur.line);
                    if let Ok(yanked) = ed.buffers[bi].extract_lines(lo, hi) {
                        ed.set_yank(yanked, RegisterKind::Linewise);
                    }
                    ed.buffers[bi].replace_lines(lo, hi, "").unwrap_or(cur)
                }
                _ => cur,
            };
            ed.visual_return_insert = false;
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = next_pos;
            ed.mode = Mode::Insert;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('>') => {
            let (lo, hi) = match ed.mode {
                Mode::Visual { anchor } => (anchor.line.min(cur.line), anchor.line.max(cur.line)),
                Mode::VisualLine { anchor_line } => {
                    (anchor_line.min(cur.line), anchor_line.max(cur.line))
                }
                _ => (cur.line, cur.line),
            };
            ed.buffers[bi].push_undo(cur);
            let tw = usize::from(ed.config.tab_width);
            let _ = ed.buffers[bi].indent_lines(lo, hi, tw);
            exit_visual_mode(ed);
        }
        Key::Char('<') => {
            let (lo, hi) = match ed.mode {
                Mode::Visual { anchor } => (anchor.line.min(cur.line), anchor.line.max(cur.line)),
                Mode::VisualLine { anchor_line } => {
                    (anchor_line.min(cur.line), anchor_line.max(cur.line))
                }
                _ => (cur.line, cur.line),
            };
            ed.buffers[bi].push_undo(cur);
            let tw = usize::from(ed.config.tab_width);
            let _ = ed.buffers[bi].dedent_lines(lo, hi, tw);
            exit_visual_mode(ed);
        }
        Key::Char('p' | 'P') => paste_over_visual(ed, bi, false),
        Key::Char(d @ '1'..='9') => {
            let digit = (d as usize) - ('0' as usize);
            ed.count_buf = (ed.count_buf * 10 + digit).min(9999);
        }
        Key::Char('0') if ed.count_buf > 0 => {
            ed.count_buf = (ed.count_buf * 10).min(9999);
        }
        _ => {
            let count = take_count(ed);
            let _ = apply_motion(ed, bi, key, count);
        }
    }
}

fn handle_normal_key(ed: &mut Editor, bi: usize, key: Key, mods: Mods) {
    let sp_idx = ed.active_split_idx();
    let cur = ed.tabs[ed.active_tab].splits[sp_idx].cursor;
    let n = ed.buffers[bi].line_count();

    if (mods.cmd && mods.shift && key == Key::Char('c'))
        || ((mods.cmd || mods.ctrl) && key == Key::Insert)
    {
        if let Ok(line) = ed.buffers[bi].line(cur.line) {
            ed.set_yank(line, RegisterKind::Linewise);
        }
        return;
    }
    if (mods.cmd && mods.shift && key == Key::Char('x')) || (mods.shift && key == Key::Delete) {
        ed.buffers[bi].push_undo(cur);
        if let Ok((yanked, next)) = ed.buffers[bi].delete_lines(cur.line, cur.line) {
            ed.set_yank(yanked, RegisterKind::Linewise);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        return;
    }
    if is_paste_shortcut(key, mods) {
        paste_normal(ed, bi, true, true);
        return;
    }

    match ed.pending {
        PendingOp::Leader => {
            ed.pending = PendingOp::None;
            if let Key::Char(ch) = key {
                handle_leader_key(ed, ch);
            }
            return;
        }
        PendingOp::Tab => {
            ed.pending = PendingOp::None;
            handle_tab_prefix_key(ed, key);
            return;
        }
        PendingOp::Window => {
            ed.pending = PendingOp::None;
            handle_window_key(ed, key);
            return;
        }
        PendingOp::Register => {
            ed.pending = PendingOp::None;
            return;
        }
        PendingOp::ReplaceChar => {
            ed.pending = PendingOp::None;
            let count = take_count(ed);
            if let Key::Char(ch) = key {
                ed.buffers[bi].push_undo(cur);
                let mut pos = cur;
                for i in 0..count {
                    let target = Pos::new(cur.line, cur.col + i);
                    if let Ok(next) = ed.buffers[bi].replace_char_at(target, ch) {
                        pos = next;
                    }
                }
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
                ed.last_edit = Some(RepeatableEdit::ReplaceChar { ch, count });
                ed.sync_desired_vcol();
            }
            return;
        }
        PendingOp::FindChar { forward, till } => {
            ed.pending = PendingOp::None;
            let count = take_count(ed);
            let target = match key {
                Key::Char(ch) => Some(ch),
                Key::Space => Some(' '),
                _ => None,
            };
            if let Some(ch) = target {
                let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
                let mut col = cur.col;
                let mut matched = false;
                for _ in 0..count {
                    if let Some(hit) =
                        find_char_in_line(&line, col, CharFind { target: ch, forward, till })
                    {
                        col = hit;
                        matched = true;
                    }
                }
                ed.last_find = Some(LastFind { ch, forward, till });
                if matched {
                    ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, col);
                    ed.sync_desired_vcol();
                    ed.ensure_cursor_visible();
                }
            }
            return;
        }
        PendingOp::Go { had_count } => {
            ed.pending = PendingOp::None;
            let count = take_count(ed);
            match key {
                Key::Char('g') => {
                    let target_line = if had_count {
                        count.saturating_sub(1).min(n.saturating_sub(1))
                    } else {
                        0
                    };
                    let line = ed.buffers[bi].line(target_line).unwrap_or_default();
                    let col = first_non_blank_bytes(line.as_bytes());
                    ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(target_line, col);
                    ed.sync_desired_vcol();
                    ed.ensure_cursor_visible();
                }
                Key::Char('j') => move_vertical_visual(ed, bi, count as isize, false),
                Key::Char('k') => move_vertical_visual(ed, bi, -(count as isize), false),
                Key::Char('t') => {
                    if had_count {
                        if count >= 1 && count <= ed.tabs.len() {
                            ed.switch_tab(count - 1);
                        }
                    } else {
                        ed.step_tab(1);
                    }
                }
                Key::Char('T') => ed.step_tab(-(count as isize)),
                _ => {}
            }
            return;
        }
        PendingOp::Indent => {
            ed.pending = PendingOp::None;
            let count = take_count(ed);
            if key == Key::Char('>') && n > 0 {
                ed.buffers[bi].push_undo(cur);
                let l1 = cur.line.saturating_add(count - 1).min(n - 1);
                let tw = usize::from(ed.config.tab_width);
                let _ = ed.buffers[bi].indent_lines(cur.line, l1, tw);
                ed.last_edit = Some(RepeatableEdit::IndentLines { count });
            }
            return;
        }
        PendingOp::Dedent => {
            ed.pending = PendingOp::None;
            let count = take_count(ed);
            if key == Key::Char('<') && n > 0 {
                ed.buffers[bi].push_undo(cur);
                let l1 = cur.line.saturating_add(count - 1).min(n - 1);
                let tw = usize::from(ed.config.tab_width);
                let _ = ed.buffers[bi].dedent_lines(cur.line, l1, tw);
                ed.last_edit = Some(RepeatableEdit::DedentLines { count });
            }
            return;
        }
        PendingOp::Z => {
            ed.pending = PendingOp::None;
            let vis = ed.tabs[ed.active_tab].splits[sp_idx].last_rows.max(1);
            let opts = ed.wrap_options_for_split(sp_idx);
            let cur_anchor = ScrollAnchor {
                line: cur.line,
                subrow: 0,
            };
            match key {
                Key::Char('t') => {
                    ed.tabs[ed.active_tab].splits[sp_idx].scroll = cur_anchor;
                }
                Key::Char('z') => {
                    let half = (vis / 2) as isize;
                    if let Ok(s) = step_scroll_anchor(&mut ed.buffers[bi], cur_anchor, -half, opts)
                    {
                        ed.tabs[ed.active_tab].splits[sp_idx].scroll = s;
                    }
                }
                Key::Char('b') => {
                    let off = (vis.saturating_sub(1)) as isize;
                    if let Ok(s) = step_scroll_anchor(&mut ed.buffers[bi], cur_anchor, -off, opts) {
                        ed.tabs[ed.active_tab].splits[sp_idx].scroll = s;
                    }
                }
                _ => {}
            }
            return;
        }
        PendingOp::Delete | PendingOp::Change | PendingOp::Yank => {
            let op = match ed.pending {
                PendingOp::Delete => OpKind::Delete,
                PendingOp::Change => OpKind::Change,
                _ => OpKind::Yank,
            };
            if let Key::Char(d @ '1'..='9') = key {
                let digit = (d as usize) - ('0' as usize);
                ed.count_buf = (ed.count_buf * 10 + digit).min(9999);
                return;
            }
            if key == Key::Char('0') && ed.count_buf > 0 {
                ed.count_buf = (ed.count_buf * 10).min(9999);
                return;
            }
            ed.pending = PendingOp::None;
            let count = take_count(ed);
            apply_operator_motion(ed, bi, op, key, count);
            return;
        }
        PendingOp::TextObj { op, around } => {
            ed.pending = PendingOp::None;
            ed.count_buf = 0;
            if let Key::Char(obj) = key
                && let Some((p0, p1)) = text_object_range(&mut ed.buffers[bi], cur, around, obj)
            {
                apply_op_on_range(ed, bi, op, p0, p1, true);
                if op == OpKind::Delete {
                    ed.last_edit = Some(RepeatableEdit::DeleteTextObj { around, obj });
                }
            }
            return;
        }
        PendingOp::BracketNext | PendingOp::BracketPrev => {
            ed.pending = PendingOp::None;
            return;
        }
        PendingOp::None => {}
    }

    if !mods.ctrl && !mods.cmd && !mods.alt && ed.config.leader_key.matches_key(&key) {
        ed.pending = PendingOp::Leader;
        return;
    }

    if mods.ctrl || mods.cmd {
        match key {
            Key::Char('w') => ed.pending = PendingOp::Window,
            Key::Char('r') => {
                if let Ok(Some(next)) = ed.buffers[bi].redo(cur) {
                    ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                    ed.sync_desired_vcol();
                    ed.ensure_cursor_visible();
                }
            }
            Key::Char('d') => {
                let half = (ed.tabs[ed.active_tab].splits[sp_idx].last_rows / 2).max(10) as isize;
                move_vertical_visual(ed, bi, half, false);
            }
            Key::Char('u') => {
                let half = (ed.tabs[ed.active_tab].splits[sp_idx].last_rows / 2).max(10) as isize;
                move_vertical_visual(ed, bi, -half, false);
            }
            Key::Char('f') => {
                let page = ed.tabs[ed.active_tab].splits[sp_idx]
                    .last_rows
                    .saturating_sub(2)
                    .max(1) as isize;
                move_vertical_visual(ed, bi, page, false);
            }
            Key::Char('b') => {
                let page = ed.tabs[ed.active_tab].splits[sp_idx]
                    .last_rows
                    .saturating_sub(2)
                    .max(1) as isize;
                move_vertical_visual(ed, bi, -page, false);
            }
            _ => {}
        }
        return;
    }

    match key {
        Key::Escape => {
            ed.count_buf = 0;
            ed.pending = PendingOp::None;
            ed.set_status("", false);
        }
        Key::Char(d @ '1'..='9') => {
            let digit = (d as usize) - ('0' as usize);
            ed.count_buf = (ed.count_buf * 10 + digit).min(9999);
        }
        Key::Char('0') if ed.count_buf > 0 => {
            ed.count_buf = (ed.count_buf * 10).min(9999);
        }
        Key::Space => {
            let count = take_count(ed);
            let _ = apply_motion(ed, bi, Key::Char('l'), count);
        }
        Key::Char('i') => {
            ed.count_buf = 0;
            ed.buffers[bi].push_undo(cur);
            ed.mode = Mode::Insert;
        }
        Key::Char('I') => {
            ed.count_buf = 0;
            let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
            let col = first_non_blank_bytes(line.as_bytes());
            let next = Pos::new(cur.line, col);
            ed.buffers[bi].push_undo(cur);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
            ed.mode = Mode::Insert;
            ed.sync_desired_vcol();
        }
        Key::Char('a') => {
            ed.count_buf = 0;
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            let col = if len == 0 { 0 } else { (cur.col + 1).min(len) };
            ed.buffers[bi].push_undo(cur);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, col);
            ed.mode = Mode::Insert;
            ed.sync_desired_vcol();
        }
        Key::Char('A') => {
            ed.count_buf = 0;
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            ed.buffers[bi].push_undo(cur);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, len);
            ed.mode = Mode::Insert;
            ed.sync_desired_vcol();
        }
        Key::Char('o') => {
            ed.count_buf = 0;
            let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
            let indent = line.as_bytes().iter().take_while(|&&b| b == b' ').count();
            let pad = " ".repeat(indent);
            ed.buffers[bi].push_undo(cur);
            if !ed.buffers[bi].store.ends_with_nl()
                && indent == 0
                && cur.line + 1 == ed.buffers[bi].line_count()
            {
                let end = ed.buffers[bi].byte_len();
                let _ = ed.buffers[bi].splice_bytes(end, end, b"\n\n");
            } else {
                let _ = ed.buffers[bi].insert_lines_after(cur.line, &pad);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line + 1, indent);
            ed.mode = Mode::Insert;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('O') => {
            ed.count_buf = 0;
            let line = ed.buffers[bi].line(cur.line).unwrap_or_default();
            let indent = line.as_bytes().iter().take_while(|&&b| b == b' ').count();
            let pad = " ".repeat(indent);
            ed.buffers[bi].push_undo(cur);
            let _ = ed.buffers[bi].insert_lines_before(cur.line, &pad);
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(cur.line, indent);
            ed.mode = Mode::Insert;
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('v') => {
            ed.count_buf = 0;
            ed.visual_return_insert = false;
            ed.mode = Mode::Visual { anchor: cur };
        }
        Key::Char('V') => {
            ed.count_buf = 0;
            ed.visual_return_insert = false;
            ed.mode = Mode::VisualLine {
                anchor_line: cur.line,
            };
        }
        Key::Char('x') => {
            let count = take_count(ed);
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            let mut yanked = String::new();
            for _ in 0..count {
                if let Ok((ch, next)) = ed.buffers[bi].delete_char_at(pos) {
                    if ch.is_empty() {
                        break;
                    }
                    yanked.push_str(&ch);
                    pos = next;
                }
            }
            if !yanked.is_empty() {
                ed.set_yank(yanked, RegisterKind::Charwise);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.last_edit = Some(RepeatableEdit::DeleteChar { count });
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('X') => {
            let count = take_count(ed);
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            let mut removed = Vec::new();
            for _ in 0..count {
                if pos.col == 0 {
                    break;
                }
                if let Ok((ch, next)) =
                    ed.buffers[bi].delete_char_at(Pos::new(pos.line, pos.col - 1))
                {
                    removed.push(ch);
                    pos = next;
                }
            }
            if !removed.is_empty() {
                removed.reverse();
                ed.set_yank(removed.concat(), RegisterKind::Charwise);
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.last_edit = Some(RepeatableEdit::DeleteCharBefore { count });
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('r') => ed.pending = PendingOp::ReplaceChar,
        Key::Char('D') => {
            ed.count_buf = 0;
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            if len > 0 {
                apply_op_on_range(ed, bi, OpKind::Delete, cur, Pos::new(cur.line, len - 1), true);
            }
            ed.last_edit = Some(RepeatableEdit::DeleteToEol);
        }
        Key::Char('C') => {
            ed.count_buf = 0;
            let len = ed.buffers[bi].line_len_chars(cur.line).unwrap_or(0);
            if len > 0 {
                apply_op_on_range(ed, bi, OpKind::Change, cur, Pos::new(cur.line, len - 1), true);
            } else {
                ed.buffers[bi].push_undo(cur);
                ed.mode = Mode::Insert;
            }
        }
        Key::Char('Y') => {
            let count = take_count(ed);
            let l1 = cur.line.saturating_add(count - 1).min(n.saturating_sub(1));
            apply_op_on_lines(ed, bi, OpKind::Yank, cur.line, l1);
        }
        Key::Char('J') => {
            let count = take_count(ed);
            ed.buffers[bi].push_undo(cur);
            let mut pos = cur;
            for _ in 0..count {
                if let Ok(next) = ed.buffers[bi].join_line(pos.line) {
                    pos = next;
                }
            }
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = pos;
            ed.last_edit = Some(RepeatableEdit::JoinLine { count });
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('d') => ed.pending = PendingOp::Delete,
        Key::Char('c') => ed.pending = PendingOp::Change,
        Key::Char('y') => ed.pending = PendingOp::Yank,
        Key::Char('"') => ed.pending = PendingOp::Register,
        Key::Char('>') => ed.pending = PendingOp::Indent,
        Key::Char('<') => ed.pending = PendingOp::Dedent,
        Key::Char('g') => {
            ed.pending = PendingOp::Go {
                had_count: ed.count_buf > 0,
            };
        }
        Key::Char('z') => ed.pending = PendingOp::Z,
        Key::Char(']') => ed.pending = PendingOp::BracketNext,
        Key::Char('[') => ed.pending = PendingOp::BracketPrev,
        Key::Char('G') => {
            let target_line = if ed.count_buf > 0 {
                let c = take_count(ed);
                c.saturating_sub(1).min(n.saturating_sub(1))
            } else {
                n.saturating_sub(1)
            };
            let line = ed.buffers[bi].line(target_line).unwrap_or_default();
            let col = first_non_blank_bytes(line.as_bytes());
            ed.tabs[ed.active_tab].splits[sp_idx].cursor = Pos::new(target_line, col);
            ed.sync_desired_vcol();
            ed.ensure_cursor_visible();
        }
        Key::Char('f') => {
            ed.pending = PendingOp::FindChar {
                forward: true,
                till: false,
            };
        }
        Key::Char('F') => {
            ed.pending = PendingOp::FindChar {
                forward: false,
                till: false,
            };
        }
        Key::Char('t') => {
            ed.pending = PendingOp::FindChar {
                forward: true,
                till: true,
            };
        }
        Key::Char('T') => {
            ed.pending = PendingOp::FindChar {
                forward: false,
                till: true,
            };
        }
        Key::Char('p') => {
            ed.count_buf = 0;
            paste_normal(ed, bi, true, false);
        }
        Key::Char('P') => {
            ed.count_buf = 0;
            paste_normal(ed, bi, false, false);
        }
        Key::Char('u') => {
            ed.count_buf = 0;
            if let Ok(Some(next)) = ed.buffers[bi].undo(cur) {
                ed.tabs[ed.active_tab].splits[sp_idx].cursor = next;
                ed.sync_desired_vcol();
                ed.ensure_cursor_visible();
            }
        }
        Key::Char('.') => {
            ed.count_buf = 0;
            replay_last_edit(ed, bi);
        }
        Key::Char('/') => {
            ed.count_buf = 0;
            ed.mode = Mode::Search { forward: true };
            ed.search_forward = true;
            ed.cmdline.clear();
        }
        Key::Char('?') => {
            ed.count_buf = 0;
            ed.mode = Mode::Search { forward: false };
            ed.search_forward = false;
            ed.cmdline.clear();
        }
        Key::Char('*') => {
            ed.count_buf = 0;
            let _ = ed.buffers[bi].ensure_lines(cur.line, cur.line);
            let word = ed.buffers[bi].word_under_cursor(cur);
            if !word.is_empty() {
                ed.search_query = word;
                ed.search_forward = true;
                ed.search_highlight = true;
                run_search_jump(ed, bi, true);
            }
        }
        Key::Char('#') => {
            ed.count_buf = 0;
            let _ = ed.buffers[bi].ensure_lines(cur.line, cur.line);
            let word = ed.buffers[bi].word_under_cursor(cur);
            if !word.is_empty() {
                ed.search_query = word;
                ed.search_forward = false;
                ed.search_highlight = true;
                run_search_jump(ed, bi, false);
            }
        }
        Key::Char('n') => {
            let count = take_count(ed);
            let dir = ed.search_forward;
            ed.search_highlight = !ed.search_query.is_empty();
            for _ in 0..count {
                run_search_jump(ed, bi, dir);
            }
        }
        Key::Char('N') => {
            let count = take_count(ed);
            let dir = !ed.search_forward;
            ed.search_highlight = !ed.search_query.is_empty();
            for _ in 0..count {
                run_search_jump(ed, bi, dir);
            }
        }
        Key::Char(':') => {
            ed.count_buf = 0;
            ed.mode = Mode::Command;
            ed.cmdline.clear();
            ed.cmd_comp.clear();
        }
        _ => {
            let count = take_count(ed);
            let _ = apply_motion(ed, bi, key, count);
        }
    }
}

pub fn handle_key(ed: &mut Editor, key: Key, mods: Mods, commit_text: Option<&str>) {
    let allow_global_tabs = (ed.focus == Focus::Editor
        && !matches!(ed.mode, Mode::Command | Mode::Search { .. }))
        || (ed.focus == Focus::Tree && ed.tree.prompt_kind == TreePromptKind::None);
    if allow_global_tabs && handle_global_tab_shortcut(ed, key, mods) {
        return;
    }

    match ed.focus {
        Focus::Picker => {
            handle_picker_key(ed, key, mods);
            return;
        }
        Focus::Tree => {
            handle_tree_key(ed, key, mods);
            return;
        }
        Focus::InlinePrompt => {
            handle_inline_prompt_key(ed, key, mods);
            return;
        }
        Focus::Editor => {}
    }

    match ed.mode {
        Mode::Command => {
            if is_paste_shortcut(key, mods) {
                if let Some(txt) = paste_single_line(ed) {
                    ed.cmd_comp.clear();
                    ed.cmdline.push_str(&txt);
                }
                return;
            }
            if (mods.cmd && mods.shift && key == Key::Char('c'))
                || ((mods.cmd || mods.ctrl) && key == Key::Insert)
            {
                if !ed.cmdline.is_empty() {
                    let s = ed.cmdline.clone();
                    ed.set_yank(s, RegisterKind::Charwise);
                }
                return;
            }
            if (mods.ctrl || mods.cmd) && !mods.shift && key == Key::Char('c') {
                ed.cmd_comp.clear();
                ed.mode = Mode::Normal;
                ed.cmdline.clear();
                return;
            }
            if mods.ctrl && !mods.cmd && !mods.alt {
                if key == Key::Char('n') {
                    cmd_comp_step(ed, 1);
                    return;
                }
                if key == Key::Char('p') {
                    cmd_comp_step(ed, -1);
                    return;
                }
            }
            match key {
                Key::Tab => cmd_comp_step(ed, if mods.shift { -1 } else { 1 }),
                Key::Escape => {
                    if ed.cmd_comp.active {
                        ed.cmdline = ed.cmd_comp.orig_cmdline.clone();
                        ed.cmd_comp.clear();
                    } else {
                        ed.cmd_comp.clear();
                        ed.mode = Mode::Normal;
                        ed.cmdline.clear();
                    }
                }
                Key::Backspace => {
                    ed.cmd_comp.clear();
                    if ed.cmdline.is_empty() {
                        ed.mode = Mode::Normal;
                    } else {
                        pop_last_char(&mut ed.cmdline);
                    }
                }
                Key::Enter => {
                    let cmd = std::mem::take(&mut ed.cmdline);
                    ed.cmd_comp.clear();
                    ed.mode = Mode::Normal;
                    exec_ex_command(ed, &cmd);
                }
                Key::Space => {
                    ed.cmd_comp.clear();
                    ed.cmdline.push(' ');
                }
                Key::Char(ch) if !(mods.ctrl || mods.cmd) && (ch as u32) >= 32 => {
                    let was_comp = ed.cmd_comp.active;
                    ed.cmd_comp.clear();
                    if !(was_comp && ch == '/' && ed.cmdline.ends_with('/')) {
                        ed.cmdline.push(ch);
                    }
                }
                _ => {}
            }
            return;
        }
        Mode::Search { forward } => {
            if is_paste_shortcut(key, mods) {
                if let Some(txt) = paste_single_line(ed) {
                    ed.cmdline.push_str(&txt);
                    ed.search_query = ed.cmdline.clone();
                    ed.search_highlight = !ed.search_query.is_empty();
                }
                return;
            }
            if (mods.ctrl || mods.cmd) && !mods.shift && key == Key::Char('c') {
                ed.mode = Mode::Normal;
                ed.cmdline.clear();
                return;
            }
            match key {
                Key::Escape => {
                    ed.mode = Mode::Normal;
                    ed.cmdline.clear();
                }
                Key::Backspace => {
                    if ed.cmdline.is_empty() {
                        ed.mode = Mode::Normal;
                    } else {
                        pop_last_char(&mut ed.cmdline);
                        ed.search_query = ed.cmdline.clone();
                        ed.search_highlight = !ed.search_query.is_empty();
                    }
                }
                Key::Enter => {
                    let query = std::mem::take(&mut ed.cmdline);
                    ed.mode = Mode::Normal;
                    if !query.is_empty() {
                        ed.search_query = query;
                        ed.search_forward = forward;
                        ed.search_highlight = true;
                        if let Some(bi) = ed.active_buffer_idx() {
                            run_search_jump(ed, bi, forward);
                        }
                    }
                }
                Key::Space => {
                    ed.cmdline.push(' ');
                    ed.search_query = ed.cmdline.clone();
                    ed.search_highlight = !ed.search_query.is_empty();
                }
                Key::Char(ch) if !(mods.ctrl || mods.cmd) && (ch as u32) >= 32 => {
                    ed.cmdline.push(ch);
                    ed.search_query = ed.cmdline.clone();
                    ed.search_highlight = !ed.search_query.is_empty();
                }
                _ => {}
            }
            return;
        }
        _ => {}
    }

    let Some(content) = ed.active_split().map(|s| s.content.clone()) else {
        return;
    };
    match content {
        SplitContent::Settings => {
            handle_settings_split_key(ed, key, mods, commit_text);
        }
        SplitContent::Agent { .. } => {
            handle_agent_split_key(ed, key, mods, commit_text);
        }
        SplitContent::MarkdownPreview { .. } => {
            handle_preview_split_key(ed, key, mods);
        }
        SplitContent::Image { .. } => {
            handle_media_split_key(ed, key, mods, false);
        }
        SplitContent::Video { .. } => {
            handle_media_split_key(ed, key, mods, true);
        }
        SplitContent::Text { buffer_id } => {
            let Some(bi) = ed.find_buffer_idx(buffer_id) else {
                return;
            };
            match ed.mode {
                Mode::Insert => handle_insert_key(ed, bi, key, mods, commit_text),
                Mode::Visual { .. } | Mode::VisualLine { .. } => {
                    handle_visual_key(ed, bi, key, mods);
                }
                Mode::Normal => handle_normal_key(ed, bi, key, mods),
                Mode::Command | Mode::Search { .. } => {}
            }
        }
    }
}

pub fn line_char_count_for_cursor(bytes: &[u8], col: usize) -> usize {
    let (bp, _) = locate_char_byte(bytes, col);
    char_count_bytes(&bytes[..bp])
}
