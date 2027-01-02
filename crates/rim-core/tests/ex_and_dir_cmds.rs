use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rim_core::completion::cmdline_collect_path_completions;
use rim_core::config::Config;
use rim_core::ex::exec_ex_command;
use rim_core::workspace::{SplitContent, normalize_path};
use rim_core::{Editor, Focus, Key, Mode, Mods, handle_key};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rim_core_ex_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn canon(p: &std::path::Path) -> PathBuf {
    normalize_path(&fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

fn type_cmdline(ed: &mut Editor, s: &str) {
    for ch in s.chars() {
        let key = if ch == ' ' {
            Key::Space
        } else {
            Key::Char(ch)
        };
        handle_key(ed, key, Mods::NONE, None);
    }
}

#[test]
fn ex_cd_tcd_lcd_tilde_double_slash_symlinks_and_chmod_000() {
    let base = canon(&temp_dir("dir_cmds"));
    let home_dir = base.join("home_user");
    let proj_dir = home_dir.join("projects");
    let sub_dir = proj_dir.join("alpha");
    let other_dir = base.join("other");
    let plain_file = sub_dir.join("notes.txt");
    let other_file = other_dir.join("target.txt");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(&plain_file, "hello\n").unwrap();
    fs::write(&other_file, "other content\n").unwrap();

    let mut ed = Editor::new(&proj_dir, Config::default());
    ed.home_override = Some(home_dir.clone());
    ed.tree.refresh();

    exec_ex_command(&mut ed, "pwd");
    assert!(!ed.status_is_error);
    assert_eq!(ed.status_msg, proj_dir.to_string_lossy());

    exec_ex_command(&mut ed, "cd -");
    assert!(ed.status_is_error);
    assert!(ed.status_msg.contains("No previous directory"));

    exec_ex_command(&mut ed, "cd alpha");
    assert!(!ed.status_is_error);
    assert_eq!(ed.cwd, sub_dir);
    assert_eq!(ed.tree.root, sub_dir);
    assert_eq!(ed.status_msg, "~/projects/alpha");

    exec_ex_command(&mut ed, "cd ..");
    assert_eq!(ed.cwd, proj_dir);

    exec_ex_command(&mut ed, "cd -");
    assert_eq!(ed.cwd, sub_dir);

    exec_ex_command(&mut ed, "cd");
    assert_eq!(ed.cwd, home_dir);
    assert_eq!(ed.status_msg, "~");

    exec_ex_command(&mut ed, "cd ~//projects///alpha");
    assert!(!ed.status_is_error);
    assert_eq!(ed.cwd, sub_dir);

    exec_ex_command(&mut ed, &format!("cd {}", plain_file.display()));
    assert!(ed.status_is_error);
    assert!(ed.status_msg.contains("Not a directory"));
    assert_eq!(ed.cwd, sub_dir);

    exec_ex_command(&mut ed, "cd does_not_exist");
    assert!(ed.status_is_error);
    assert!(ed.status_msg.contains("Directory not found"));

    ed.vsplit(None);
    exec_ex_command(&mut ed, &format!("lcd {}", other_dir.display()));
    assert!(!ed.status_is_error);
    assert_eq!(ed.active_cwd(), other_dir);
    assert_eq!(ed.cwd, sub_dir);
    assert_eq!(ed.tree.root, sub_dir);

    exec_ex_command(&mut ed, "e target.txt");
    assert_eq!(
        ed.active_buffer().unwrap().to_text_cached(),
        "other content\n"
    );

    ed.vsplit(None);
    assert_eq!(ed.active_cwd(), other_dir);
    ed.set_active_split_idx(0);
    assert_eq!(ed.active_cwd(), sub_dir);

    ed.new_tab(None);
    exec_ex_command(&mut ed, &format!("tcd {}", other_dir.display()));
    assert_eq!(ed.cwd, other_dir);
    assert_eq!(ed.tree.root, other_dir);
    ed.switch_tab(0);
    assert_eq!(ed.cwd, sub_dir);

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let sym_dir = proj_dir.join("sym_alpha");
        let broken_sym = proj_dir.join("broken_sym");
        let cyclic_a = proj_dir.join("cyc_a");
        let cyclic_b = proj_dir.join("cyc_b");
        symlink(&sub_dir, &sym_dir).unwrap();
        symlink(proj_dir.join("missing_target"), &broken_sym).unwrap();
        symlink(&cyclic_b, &cyclic_a).unwrap();
        symlink(&cyclic_a, &cyclic_b).unwrap();

        exec_ex_command(&mut ed, &format!("cd {}", sym_dir.display()));
        assert!(!ed.status_is_error);
        assert_eq!(ed.cwd, sub_dir);

        exec_ex_command(&mut ed, &format!("cd {}", broken_sym.display()));
        assert!(ed.status_is_error);
        exec_ex_command(&mut ed, &format!("cd {}", cyclic_a.display()));
        assert!(ed.status_is_error);

        let locked = base.join("locked_dir");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        exec_ex_command(&mut ed, &format!("cd {}", locked.display()));
        let is_root = fs::metadata(locked.join(".")).is_ok();
        if !is_root {
            assert!(ed.status_is_error);
            assert!(ed.status_msg.contains("Permission denied"));
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn cmdline_path_completion_tab_shift_tab_esc_slash_and_dotfiles() {
    let base = canon(&temp_dir("comp"));
    let home = base.join("home");
    let work = home.join("work");
    fs::create_dir_all(work.join("alpha")).unwrap();
    fs::create_dir_all(work.join("beta")).unwrap();
    fs::create_dir_all(work.join(".hidden_dir")).unwrap();
    fs::write(work.join("apple.rs"), "fn a() {}\n").unwrap();
    fs::write(work.join(".env"), "A=1\n").unwrap();

    let mut ed = Editor::new(&work, Config::default());
    ed.home_override = Some(home.clone());

    let cd_items = cmdline_collect_path_completions(&ed, "cd ");
    assert_eq!(cd_items.len(), 2);
    assert_eq!(cd_items[0].label, "alpha/");
    assert_eq!(cd_items[1].label, "beta/");

    let e_items = cmdline_collect_path_completions(&ed, "e ");
    assert_eq!(e_items.len(), 3);
    assert_eq!(e_items[0].label, "alpha/");
    assert_eq!(e_items[1].label, "beta/");
    assert_eq!(e_items[2].label, "apple.rs");

    let dot_items = cmdline_collect_path_completions(&ed, "e .");
    assert_eq!(dot_items.len(), 2);
    assert_eq!(dot_items[0].label, ".hidden_dir/");
    assert_eq!(dot_items[1].label, ".env");

    let tilde = cmdline_collect_path_completions(&ed, "cd ~");
    assert_eq!(tilde.len(), 1);
    assert_eq!(tilde[0].cmdline, "cd ~/");

    handle_key(&mut ed, Key::Char(':'), Mods::NONE, None);
    type_cmdline(&mut ed, "cd ");
    handle_key(&mut ed, Key::Tab, Mods::NONE, None);
    assert!(ed.cmd_comp.active);
    assert_eq!(ed.cmdline, "cd alpha/");

    handle_key(&mut ed, Key::Tab, Mods::NONE, None);
    assert_eq!(ed.cmdline, "cd beta/");

    handle_key(&mut ed, Key::Tab, Mods::SHIFT, None);
    assert_eq!(ed.cmdline, "cd alpha/");

    handle_key(&mut ed, Key::Char('/'), Mods::NONE, None);
    assert_eq!(ed.cmdline, "cd alpha/");
    assert!(!ed.cmd_comp.active);

    handle_key(&mut ed, Key::Escape, Mods::NONE, None);
    assert_eq!(ed.mode, Mode::Normal);

    handle_key(&mut ed, Key::Char(':'), Mods::NONE, None);
    type_cmdline(&mut ed, "cd ");
    handle_key(&mut ed, Key::Tab, Mods::NONE, None);
    assert_eq!(ed.cmdline, "cd alpha/");
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);
    assert_eq!(ed.mode, Mode::Command);
    assert_eq!(ed.cmdline, "cd ");
    assert!(!ed.cmd_comp.active);
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);
    assert_eq!(ed.mode, Mode::Normal);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ex_commands_set_preview_agent_config_save_reload_and_explore() {
    let dir = canon(&temp_dir("ex_misc"));
    let md = dir.join("guide.md");
    fs::write(&md, "# Guide\nline 2\nline 3\n").unwrap();

    let mut ed = Editor::new(&dir, Config::default());
    exec_ex_command(&mut ed, "e guide.md");
    assert_eq!(ed.active_buffer().unwrap().line_count(), 3);

    exec_ex_command(&mut ed, "3");
    assert_eq!(ed.active_split().unwrap().cursor.line, 2);

    exec_ex_command(&mut ed, "set nowrap nornu tabwidth=4");
    assert!(!ed.config.soft_wrap);
    assert!(!ed.config.relative_line_numbers);
    assert_eq!(ed.config.tab_width, 4);

    exec_ex_command(&mut ed, "preview");
    assert!(matches!(
        ed.active_split().unwrap().content,
        SplitContent::MarkdownPreview { .. }
    ));
    exec_ex_command(&mut ed, "md");
    assert_eq!(ed.splits().len(), 1);

    exec_ex_command(&mut ed, "agent");
    assert!(matches!(
        ed.active_split().unwrap().content,
        SplitContent::Agent { .. }
    ));
    exec_ex_command(&mut ed, "agent close");
    assert_eq!(ed.splits().len(), 1);

    exec_ex_command(&mut ed, "config");
    assert!(ed.active_is_settings());
    exec_ex_command(&mut ed, "q");
    assert!(!ed.active_is_settings());

    exec_ex_command(&mut ed, "Ex");
    assert_eq!(ed.focus, Focus::Tree);
    assert!(ed.tree.visible);
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);

    fs::write(&md, "# Updated on disk\n").unwrap();
    exec_ex_command(&mut ed, "e!");
    assert_eq!(
        ed.active_buffer().unwrap().to_text_cached(),
        "# Updated on disk\n"
    );

    exec_ex_command(&mut ed, "w copy.md");
    assert!(dir.join("copy.md").is_file());

    let _ = fs::remove_dir_all(&dir);
}
