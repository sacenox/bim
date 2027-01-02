use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rim_core::config::Config;
use rim_core::ex::exec_ex_command;
use rim_core::rim_text::{Pos, ScrollAnchor};
use rim_core::workspace::{
    MAX_WATCH_PREFLIGHT_VISITED, MAX_WORKSPACE_WATCH_DIRS, WATCH_EXCLUDED_DIRS, WatchPreflight,
    dir_subtree_within_watch_budget, is_unwatchable_workspace_root,
    is_unwatchable_workspace_root_checked, preflight_workspace_watch,
};
use rim_core::{Editor, Focus, Key, Mods, handle_key};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rim_core_ws_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn tabs_lifecycle_disambiguation_dirty_guards_and_1gt() {
    let dir = temp_dir("tabs");
    let pkg_a = dir.join("pkg_a");
    let pkg_b = dir.join("pkg_b");
    fs::create_dir_all(&pkg_a).unwrap();
    fs::create_dir_all(&pkg_b).unwrap();
    let fa = pkg_a.join("main.rs");
    let fb = pkg_b.join("main.rs");
    let fc = dir.join("notes.md");
    fs::write(&fa, "fn a() {}\nline2\nline3\nline4\n").unwrap();
    fs::write(&fb, "fn b() {}\nline2\n").unwrap();
    fs::write(&fc, "# Title\n").unwrap();

    let mut ed = Editor::new(&dir, Config::default());
    ed.open_path(&fa.to_string_lossy());
    ed.vsplit(Some(&fb.to_string_lossy()));
    assert_eq!(ed.splits().len(), 2);
    ed.tabs[0].splits[0].cursor = Pos::new(3, 2);
    ed.tabs[0].splits[0].scroll = ScrollAnchor { line: 2, subrow: 0 };
    ed.tabs[0].splits[1].cursor = Pos::new(1, 4);
    ed.set_active_split_idx(1);

    ed.new_tab(Some(&fb.to_string_lossy()));
    assert_eq!(ed.tabs.len(), 2);
    assert_eq!(ed.active_tab, 1);

    ed.new_tab(Some(&fc.to_string_lossy()));
    assert_eq!(ed.tabs.len(), 3);
    assert_eq!(ed.active_tab, 2);

    ed.switch_tab(0);
    assert_eq!(ed.splits().len(), 2);
    assert_eq!(ed.active_split_idx(), 1);
    assert_eq!(ed.tabs[0].splits[0].cursor, Pos::new(3, 2));
    assert_eq!(
        ed.tabs[0].splits[0].scroll,
        ScrollAnchor { line: 2, subrow: 0 }
    );
    ed.set_active_split_idx(0);

    let titles = ed.tab_titles();
    assert_eq!(titles, vec!["pkg_a/main.rs", "pkg_b/main.rs", "notes.md"]);

    ed.switch_tab(2);
    handle_key(&mut ed, Key::Char('i'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('!'), Mods::NONE, None);
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);
    assert!(ed.tab_is_dirty(2));
    assert!(!ed.tab_is_dirty(0));

    exec_ex_command(&mut ed, "tabclose");
    assert_eq!(ed.tabs.len(), 3);
    assert!(ed.status_is_error);

    ed.switch_tab(0);
    exec_ex_command(&mut ed, "tabonly");
    assert_eq!(ed.tabs.len(), 3);
    assert!(ed.status_is_error);

    handle_key(&mut ed, Key::Char('3'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('g'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('t'), Mods::NONE, None);
    assert_eq!(ed.active_tab, 2);

    handle_key(&mut ed, Key::Char('1'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('g'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('t'), Mods::NONE, None);
    assert_eq!(ed.active_tab, 0);

    handle_key(&mut ed, Key::Char('g'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('T'), Mods::NONE, None);
    assert_eq!(ed.active_tab, 2);

    handle_key(&mut ed, Key::Char('1'), Mods::ALT, None);
    assert_eq!(ed.active_tab, 0);

    handle_key(&mut ed, Key::Tab, Mods::CTRL, None);
    assert_eq!(ed.active_tab, 1);

    exec_ex_command(&mut ed, "tabclose! 3");
    assert_eq!(ed.tabs.len(), 2);

    ed.focus = Focus::Tree;
    handle_key(&mut ed, Key::Space, Mods::NONE, None);
    handle_key(&mut ed, Key::Char('t'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('l'), Mods::NONE, None);
    assert_eq!(ed.active_tab, 0);

    exec_ex_command(&mut ed, "tabonly!");
    assert_eq!(ed.tabs.len(), 1);
    exec_ex_command(&mut ed, "tabclose");
    assert_eq!(ed.tabs.len(), 1);
    assert!(!ed.should_quit);
    assert_eq!(ed.status_msg, "Cannot close last tab");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unwatchable_root_guardrails_and_watch_budget() {
    assert_eq!(MAX_WORKSPACE_WATCH_DIRS, 4096);
    assert_eq!(MAX_WATCH_PREFLIGHT_VISITED, 32768);
    assert_eq!(WATCH_EXCLUDED_DIRS.len(), 14);

    let home = Some(Path::new("/home/alice"));
    assert!(is_unwatchable_workspace_root(Path::new(""), home));
    assert!(is_unwatchable_workspace_root(Path::new("/"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/home"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/Users"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/tmp"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/var"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/usr"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/etc"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/opt"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/proc"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/sys"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/dev"), home));
    assert!(is_unwatchable_workspace_root(Path::new("/home/alice"), home));
    assert!(is_unwatchable_workspace_root(
        Path::new("/home/alice/"),
        home
    ));
    assert!(!is_unwatchable_workspace_root(
        Path::new("/home/alice/repos/rim"),
        home
    ));
    assert!(!is_unwatchable_workspace_root(
        Path::new("/home/alice/Documents/notes"),
        home
    ));

    let nested_home = Some(Path::new("/var/data/users/bob"));
    assert!(is_unwatchable_workspace_root(
        Path::new("/var/data/users"),
        nested_home
    ));

    let dir = temp_dir("watch_budget");
    let fake_home = dir.join("fake_home");
    let proj = fake_home.join("proj");
    fs::create_dir_all(proj.join("src")).unwrap();
    fs::create_dir_all(proj.join("target/a/b/c/d/e")).unwrap();

    #[cfg(unix)]
    {
        let link_to_home = dir.join("link_home");
        std::os::unix::fs::symlink(&fake_home, &link_to_home).unwrap();
        assert!(is_unwatchable_workspace_root_checked(
            &link_to_home,
            Some(&fake_home)
        ));
    }

    assert!(!is_unwatchable_workspace_root_checked(
        &proj,
        Some(&fake_home)
    ));
    assert!(dir_subtree_within_watch_budget(&proj, false, 3));
    assert!(!dir_subtree_within_watch_budget(&proj, false, 1));
    assert_eq!(
        preflight_workspace_watch(&proj, false, Some(&fake_home)),
        WatchPreflight::Watchable
    );
    assert_eq!(
        preflight_workspace_watch(&fake_home, false, Some(&fake_home)),
        WatchPreflight::SkippedTooLarge
    );

    let _ = fs::remove_dir_all(&dir);
}
