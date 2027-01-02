use std::collections::VecDeque;

use crate::Pos;

pub const UNDO_LIMIT: usize = 256;
pub const EDIT_LOG_LIMIT: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOp {
    pub byte_start: u64,
    pub old_bytes: Vec<u8>,
    pub new_len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoGroup {
    pub cursor: Pos,
    pub ops: Vec<UndoOp>,
}

impl UndoGroup {
    pub fn new(cursor: Pos) -> Self {
        Self {
            cursor,
            ops: Vec::new(),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct UndoStack {
    undo: VecDeque<UndoGroup>,
    redo: Vec<UndoGroup>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_group(&mut self, cursor: Pos) {
        while self.undo.len() >= UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(UndoGroup::new(cursor));
        self.redo.clear();
    }

    pub fn record_op(&mut self, op: UndoOp) {
        if let Some(top) = self.undo.back_mut() {
            top.ops.push(op);
        }
    }

    pub fn pop_undo(&mut self) -> Option<UndoGroup> {
        self.undo.pop_back()
    }

    pub fn push_redo(&mut self, group: UndoGroup) {
        self.redo.push(group);
    }

    pub fn pop_redo(&mut self) -> Option<UndoGroup> {
        self.redo.pop()
    }

    pub fn push_undo_from_redo(&mut self, group: UndoGroup) {
        while self.undo.len() >= UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back(group);
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineEdit {
    pub from_rev: u64,
    pub to_rev: u64,
    pub start_line: usize,
    pub old_end_line: usize,
    pub new_end_line: usize,
}

pub fn compose_line_edit(a: LineEdit, b: LineEdit) -> LineEdit {
    let m1 = a.new_end_line.max(b.old_end_line);
    let start_line = a.start_line.min(b.start_line);
    let old_end_line = a.old_end_line + (m1 - a.new_end_line);
    let new_end_line = b.new_end_line + (m1 - b.old_end_line);
    LineEdit {
        from_rev: a.from_rev,
        to_rev: b.to_rev,
        start_line,
        old_end_line,
        new_end_line,
    }
}
