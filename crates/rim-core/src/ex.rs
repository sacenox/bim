use rim_text::Pos;

use crate::config::{TAB_WIDTH_MAX, TAB_WIDTH_MIN};
use crate::editor::{Editor, expand_tilde_with_home, resolve_user_path_with_home};
use crate::tree::fs_is_dir_follow;
use crate::workspace::SplitContent;

fn split_ex_cmd(raw: &str) -> (&str, &str) {
    let trimmed = raw.trim();
    match trimmed.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    }
}

fn handle_set_command(ed: &mut Editor, arg: &str) {
    if arg.is_empty() {
        let msg = format!(
            "wrap={} rnu={} tabwidth={}",
            ed.config.soft_wrap, ed.config.relative_line_numbers, ed.config.tab_width
        );
        ed.set_status(msg, false);
        return;
    }
    let mut changed = false;
    for tok in arg.split_whitespace() {
        if tok == "wrap" {
            ed.config.soft_wrap = true;
            changed = true;
        } else if tok == "nowrap" {
            ed.config.soft_wrap = false;
            changed = true;
        } else if tok == "rnu" || tok == "relativenumber" {
            ed.config.relative_line_numbers = true;
            changed = true;
        } else if tok == "nornu" || tok == "norelativenumber" {
            ed.config.relative_line_numbers = false;
            changed = true;
        } else if let Some(val) = tok
            .strip_prefix("tabwidth=")
            .or_else(|| tok.strip_prefix("tw="))
            .or_else(|| tok.strip_prefix("tabstop="))
            .or_else(|| tok.strip_prefix("ts="))
        {
            match val.parse::<u8>() {
                Ok(n) if (TAB_WIDTH_MIN..=TAB_WIDTH_MAX).contains(&n) => {
                    ed.config.tab_width = n;
                    changed = true;
                }
                _ => {
                    ed.set_status(
                        format!(
                            "Invalid tabwidth: {val} (expected {TAB_WIDTH_MIN}..={TAB_WIDTH_MAX})"
                        ),
                        true,
                    );
                    return;
                }
            }
        } else {
            ed.set_status(format!("Unknown option: {tok}"), true);
            return;
        }
    }
    if changed {
        ed.invalidate_all_wrap_caches();
        ed.persist_config();
        let msg = format!(
            "wrap={} rnu={} tabwidth={}",
            ed.config.soft_wrap, ed.config.relative_line_numbers, ed.config.tab_width
        );
        ed.set_status(msg, false);
    }
}

pub fn exec_ex_command(ed: &mut Editor, raw_cmd: &str) {
    let trimmed = raw_cmd.trim();
    if trimmed.is_empty() {
        return;
    }

    if let Ok(line_1based) = trimmed.parse::<usize>() {
        if let Some(bi) = ed.active_buffer_idx() {
            let max_line = ed.buffers[bi].line_count().saturating_sub(1);
            let target_line = line_1based.saturating_sub(1).min(max_line);
            let _ = ed.buffers[bi].ensure_lines(target_line, target_line);
            if let Some(sp) = ed.active_split_mut() {
                sp.cursor = Pos::new(target_line, 0);
                sp.desired_vcol = 0;
            }
            ed.ensure_cursor_visible();
        }
        return;
    }

    let (cmd, arg) = split_ex_cmd(trimmed);
    let (base, force) = match cmd.strip_suffix('!') {
        Some(b) => (b, true),
        None => (cmd, false),
    };

    let home = ed.home_dir();

    match base {
        "w" | "W" => {
            let path = (!arg.is_empty())
                .then(|| expand_tilde_with_home(arg, home.as_deref()));
            ed.save_active(path.as_deref());
        }
        "q" | "Q" => {
            ed.close_split_or_buffer(force);
        }
        "wq" | "x" => {
            let path = (!arg.is_empty())
                .then(|| expand_tilde_with_home(arg, home.as_deref()));
            ed.save_active(path.as_deref());
            if !ed.status_is_error || force {
                ed.close_split_or_buffer(force);
            }
        }
        "qa" | "qall" => {
            ed.quit_all(force);
        }
        "cd" | "chdir" => {
            ed.cd(arg);
        }
        "tcd" | "tchdir" => {
            ed.tcd(arg);
        }
        "lcd" | "lchdir" => {
            ed.lcd(arg);
        }
        "pwd" => {
            ed.pwd();
        }
        "Ex" | "Explore" => {
            ed.explore_dir(arg);
        }
        "e" | "edit" => {
            if arg.is_empty() {
                let _ = ed.reload_active(force);
            } else {
                let resolved = resolve_user_path_with_home(&ed.active_cwd(), arg, home.as_deref());
                if fs_is_dir_follow(&resolved) {
                    ed.explore_dir(arg);
                } else {
                    let expanded = expand_tilde_with_home(arg, home.as_deref());
                    ed.open_path(&expanded);
                    if force {
                        let _ = ed.reload_active(true);
                    }
                }
            }
        }
        "vsp" | "vsplit" | "sp" | "split" => {
            if arg.is_empty() {
                ed.vsplit(None);
            } else {
                let resolved = resolve_user_path_with_home(&ed.active_cwd(), arg, home.as_deref());
                if fs_is_dir_follow(&resolved) {
                    ed.explore_dir(arg);
                } else {
                    let expanded = expand_tilde_with_home(arg, home.as_deref());
                    ed.vsplit(Some(&expanded));
                }
            }
        }
        "tabnew" | "tabe" | "tabedit" => {
            if arg.is_empty() {
                ed.new_tab(None);
            } else {
                let expanded = expand_tilde_with_home(arg, home.as_deref());
                ed.new_tab(Some(&expanded));
            }
        }
        "tabclose" | "tabc" => {
            if arg.is_empty() {
                let active = ed.active_tab;
                ed.close_tab(active, force);
            } else {
                match arg.parse::<usize>() {
                    Ok(n) if n >= 1 && n <= ed.tabs.len() => {
                        ed.close_tab(n - 1, force);
                    }
                    Ok(n) => {
                        ed.set_status(format!("Tab {n} does not exist"), true);
                    }
                    Err(_) => {
                        ed.set_status(format!("Invalid tab number: {arg}"), true);
                    }
                }
            }
        }
        "tabnext" | "tabn" => {
            if arg.is_empty() {
                ed.step_tab(1);
            } else {
                match arg.parse::<usize>() {
                    Ok(n) if n >= 1 && n <= ed.tabs.len() => {
                        ed.switch_tab(n - 1);
                    }
                    Ok(n) => {
                        ed.set_status(format!("Tab {n} does not exist"), true);
                    }
                    Err(_) => {
                        ed.set_status(format!("Invalid tab number: {arg}"), true);
                    }
                }
            }
        }
        "tabprev" | "tabp" | "tabN" => {
            if arg.is_empty() {
                ed.step_tab(-1);
            } else {
                match arg.parse::<usize>() {
                    Ok(n) if n >= 1 => {
                        ed.step_tab(-(n as isize));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        ed.set_status(format!("Invalid tab count: {arg}"), true);
                    }
                }
            }
        }
        "tabonly" | "tabo" => {
            ed.close_other_tabs(force);
        }
        "tabfirst" | "tabfir" | "tabr" | "tabrewind" => {
            ed.switch_tab(0);
        }
        "tablast" | "tabl" => {
            if !ed.tabs.is_empty() {
                let last = ed.tabs.len() - 1;
                ed.switch_tab(last);
            }
        }
        "config" | "settings" => {
            ed.open_settings(None);
        }
        "agent" | "acp" => {
            if arg == "close" {
                if let Some(sp_i) = ed.find_agent_split_idx()
                    && let SplitContent::Agent { session_id } = ed.splits()[sp_i].content
                {
                    ed.close_agent_session(session_id);
                }
            } else if arg == "new" {
                if let Some(sp_i) = ed.find_agent_split_idx()
                    && let SplitContent::Agent { session_id } = ed.splits()[sp_i].content
                {
                    ed.new_agent_session(session_id);
                } else {
                    ed.open_or_toggle_agent(None);
                }
            } else {
                ed.open_or_toggle_agent(None);
            }
        }
        "preview" | "md" => {
            ed.toggle_markdown_preview();
        }
        "set" => {
            handle_set_command(ed, arg);
        }
        "noh" | "nohlsearch" => {
            ed.search_highlight = false;
        }
        _ => {
            ed.set_status(format!("Unknown command: :{trimmed}"), true);
        }
    }
}
