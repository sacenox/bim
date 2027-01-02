use std::cmp::Ordering;
use std::fs;
use std::path::PathBuf;

use rim_text::buffer::cmp_ascii_ci;
use rim_text::is_smart_case_sensitive;

use crate::editor::{Editor, resolve_user_path_with_home};
use crate::tree::fs_is_dir_follow;

pub const CMD_COMPLETION_MAX: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdCompletionItem {
    pub label: String,
    pub cmdline: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CmdCompletionState {
    pub active: bool,
    pub orig_cmdline: String,
    pub items: Vec<CmdCompletionItem>,
    pub selected: usize,
}

impl CmdCompletionState {
    pub fn clear(&mut self) {
        self.active = false;
        self.orig_cmdline.clear();
        self.items.clear();
        self.selected = 0;
    }
}

fn parse_cmd_path_context(cmdline: &str) -> Option<(String, String, bool)> {
    let bytes = cmdline.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n && bytes[i] == b' ' {
        i += 1;
    }
    let cmd_start = i;
    while i < n && bytes[i] != b' ' {
        i += 1;
    }
    if i <= cmd_start || i >= n {
        return None;
    }
    let cmd = &cmdline[cmd_start..i];
    while i < n && bytes[i] == b' ' {
        i += 1;
    }
    let cmd_prefix = cmdline[..i].to_owned();
    let arg_raw = cmdline[i..].to_owned();
    let base = cmd.strip_suffix('!').unwrap_or(cmd);
    if matches!(
        base,
        "cd" | "chdir" | "tcd" | "tchdir" | "lcd" | "lchdir" | "Ex" | "Explore"
    ) {
        return Some((cmd_prefix, arg_raw, true));
    }
    if matches!(
        base,
        "e" | "edit"
            | "vsp"
            | "vsplit"
            | "sp"
            | "split"
            | "w"
            | "W"
            | "wq"
            | "x"
            | "tabnew"
            | "tabe"
            | "tabedit"
    ) {
        return Some((cmd_prefix, arg_raw, false));
    }
    None
}

fn cmp_cmd_comp_item(a: &CmdCompletionItem, b: &CmdCompletionItem) -> Ordering {
    match (a.is_dir, b.is_dir) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => cmp_ascii_ci(&a.label, &b.label),
    }
}

pub fn cmdline_collect_path_completions(ed: &Editor, cmdline: &str) -> Vec<CmdCompletionItem> {
    let Some((cmd_prefix, arg_raw, dirs_only)) = parse_cmd_path_context(cmdline) else {
        return Vec::new();
    };
    let home = ed.home_dir();
    if arg_raw == "~" {
        if let Some(h) = home.as_deref()
            && !h.as_os_str().is_empty()
        {
            return vec![CmdCompletionItem {
                label: "~/".to_owned(),
                cmdline: format!("{cmd_prefix}~/"),
                is_dir: true,
            }];
        }
        return Vec::new();
    }
    if arg_raw == ".." || arg_raw.ends_with("/..") {
        return vec![CmdCompletionItem {
            label: "../".to_owned(),
            cmdline: format!("{cmd_prefix}{arg_raw}/"),
            is_dir: true,
        }];
    }

    let (arg_dir_prefix, leaf) = match arg_raw.rfind('/') {
        Some(si) => (&arg_raw[..=si], &arg_raw[si + 1..]),
        None => ("", arg_raw.as_str()),
    };

    let active_cwd = ed.active_cwd();
    let search_dir: PathBuf = if arg_dir_prefix.is_empty() {
        active_cwd
    } else {
        resolve_user_path_with_home(&active_cwd, arg_dir_prefix, home.as_deref())
    };

    let Ok(read_dir) = fs::read_dir(&search_dir) else {
        return Vec::new();
    };

    let show_hidden = leaf.starts_with('.');
    let case_sensitive = is_smart_case_sensitive(leaf);
    let leaf_lo = if case_sensitive {
        String::new()
    } else {
        leaf.to_ascii_lowercase()
    };

    let mut out = Vec::new();
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        if name.starts_with('.') && !show_hidden {
            continue;
        }
        let path = entry.path();
        let is_dir = match entry.file_type() {
            Ok(ft) if ft.is_dir() => true,
            Ok(ft) if ft.is_symlink() => fs_is_dir_follow(&path),
            _ => false,
        };
        if dirs_only && !is_dir {
            continue;
        }
        if !leaf.is_empty() {
            let matches = if case_sensitive {
                name.starts_with(leaf)
            } else {
                name.to_ascii_lowercase().starts_with(&leaf_lo)
            };
            if !matches {
                continue;
            }
        }
        let label = if is_dir { format!("{name}/") } else { name };
        let full_cmd = format!("{cmd_prefix}{arg_dir_prefix}{label}");
        out.push(CmdCompletionItem {
            label,
            cmdline: full_cmd,
            is_dir,
        });
    }

    out.sort_by(cmp_cmd_comp_item);
    out.truncate(CMD_COMPLETION_MAX);
    out
}

pub fn cmd_comp_step(ed: &mut Editor, delta: isize) {
    if ed.cmd_comp.active && !ed.cmd_comp.items.is_empty() {
        let n = ed.cmd_comp.items.len() as isize;
        let next = ((ed.cmd_comp.selected as isize + delta) % n + n) % n;
        ed.cmd_comp.selected = next as usize;
        ed.cmdline = ed.cmd_comp.items[ed.cmd_comp.selected].cmdline.clone();
        return;
    }
    let items = cmdline_collect_path_completions(ed, &ed.cmdline);
    if items.is_empty() {
        ed.cmd_comp.clear();
        return;
    }
    let sel = if delta < 0 { items.len() - 1 } else { 0 };
    ed.cmd_comp.orig_cmdline = ed.cmdline.clone();
    ed.cmdline = items[sel].cmdline.clone();
    if items.len() == 1 {
        ed.cmd_comp.clear();
        return;
    }
    ed.cmd_comp.items = items;
    ed.cmd_comp.selected = sel;
    ed.cmd_comp.active = true;
}
