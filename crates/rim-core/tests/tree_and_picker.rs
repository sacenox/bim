use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rim_core::config::Config;
use rim_core::picker::{
    PickerCollectOpts, PickerKind, picker_collect_files, picker_filter_files, picker_live_grep,
};
use rim_core::tree::TreeState;
use rim_core::{Editor, Focus, Key, Mods, handle_key};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rim_core_tp_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn file_tree_expand_symlinks_gitignore_crud_and_dir_mtimes_guard() {
    let dir = temp_dir("tree");
    let sub = dir.join("alpha");
    let ext_target = dir.join("ext_target");
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&ext_target).unwrap();
    fs::write(dir.join(".gitignore"), "ignored.log\n").unwrap();
    fs::write(dir.join("ignored.log"), "secret\n").unwrap();
    fs::write(dir.join("README.md"), "# Rim\n").unwrap();
    fs::write(sub.join("inside.rs"), "fn main() {}\n").unwrap();
    fs::write(ext_target.join("linked.txt"), "ok\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&ext_target, dir.join("sym_dir")).unwrap();
    }

    let mut tree = TreeState::new(&dir, true);
    tree.refresh();
    assert!(!tree.dirs_changed_on_disk());

    tree.expanded.insert(tree.root.clone());
    assert!(!tree.dirs_changed_on_disk());
    tree.expanded.remove(&tree.root);

    assert!(!tree.entries.iter().any(|e| e.name == "ignored.log"));
    assert!(tree.entries.iter().any(|e| e.name == ".gitignore"));
    #[cfg(unix)]
    {
        let sym = tree.entries.iter().find(|e| e.name == "sym_dir").unwrap();
        assert!(sym.is_dir);
    }

    tree.respect_gitignore = false;
    tree.refresh();
    let ignored = tree
        .entries
        .iter()
        .find(|e| e.name == "ignored.log")
        .unwrap();
    assert!(ignored.is_ignored);

    let alpha_idx = tree.entries.iter().position(|e| e.name == "alpha").unwrap();
    tree.toggle_expand(alpha_idx);
    assert!(tree.entries.iter().any(|e| e.name == "inside.rs"));

    tree.selected = alpha_idx;
    let created_dir = tree.create("nested/sub/").unwrap();
    assert!(created_dir.is_dir());
    let created_file = tree.create("fresh.txt").unwrap();
    assert!(created_file.is_file());

    let fresh_idx = tree
        .entries
        .iter()
        .position(|e| e.name == "fresh.txt")
        .unwrap();
    tree.selected = fresh_idx;
    let renamed = tree.rename_selected("renamed.txt").unwrap();
    assert!(renamed.is_file());

    let ren_idx = tree
        .entries
        .iter()
        .position(|e| e.name == "renamed.txt")
        .unwrap();
    tree.selected = ren_idx;
    assert!(tree.copy_selected());
    tree.selected = tree
        .entries
        .iter()
        .position(|e| e.name == "README.md")
        .unwrap();
    let pasted = tree.paste().unwrap();
    assert!(pasted.is_file());

    let pasted_idx = tree
        .entries
        .iter()
        .position(|e| e.norm_path == pasted)
        .unwrap();
    tree.selected = pasted_idx;
    tree.delete_selected().unwrap();
    assert!(!pasted.exists());

    let mut ed = Editor::new(&sub, Config::default());
    ed.tree.refresh();
    ed.focus = Focus::Tree;
    handle_key(&mut ed, Key::Char('-'), Mods::NONE, None);
    assert_eq!(ed.tree.root, fs::canonicalize(&dir).unwrap());
    assert_eq!(ed.tree.entries[ed.tree.selected].name, "alpha");

    handle_key(&mut ed, Key::Char('C'), Mods::NONE, None);
    assert_eq!(ed.tree.root, fs::canonicalize(&sub).unwrap());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn picker_nucleo_find_files_live_grep_open_buffers_heavy_dirs_and_cancel() {
    let dir = temp_dir("picker");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join(".config/rim")).unwrap();
    fs::create_dir_all(dir.join(".cache/junk")).unwrap();
    fs::create_dir_all(dir.join("target/debug")).unwrap();
    fs::write(dir.join("src/editor.rs"), "pub fn HelloWorld() {}\nfn lower() {}\n").unwrap();
    fs::write(dir.join("src/theme.rs"), "pub const RUST_ACCENT: u32 = 0xd96b38;\n").unwrap();
    fs::write(dir.join(".bashrc"), "export PATH=$PATH\n").unwrap();
    fs::write(dir.join(".config/rim/config.toml"), "theme = \"rust\"\n").unwrap();
    fs::write(dir.join(".cache/junk/blob.txt"), "HelloWorld cached\n").unwrap();
    fs::write(dir.join("target/debug/out.txt"), "HelloWorld target\n").unwrap();
    fs::write(dir.join("pic.png"), [0x89, b'P', b'N', b'G']).unwrap();

    let cancel_gen = AtomicU64::new(1);
    let files_heavy = picker_collect_files(
        &dir,
        PickerCollectOpts {
            respect_gitignore: false,
            skip_heavy_dirs: true,
        },
        &cancel_gen,
        1,
    );
    let rels: Vec<&str> = files_heavy.iter().map(|f| f.rel.as_str()).collect();
    assert!(rels.contains(&"src/editor.rs"));
    assert!(rels.contains(&".bashrc"));
    assert!(rels.contains(&".config/rim/config.toml"));
    assert!(!rels.iter().any(|r| r.contains(".cache")));
    assert!(!rels.iter().any(|r| r.contains("target/")));

    let matched = picker_filter_files(&files_heavy, "edrs");
    assert!(!matched.is_empty());
    assert_eq!(matched[0].label, "src/editor.rs");
    assert!(!matched[0].positions.is_empty());

    let grep_ci = picker_live_grep(&files_heavy, "helloworld", &cancel_gen, 1);
    assert_eq!(grep_ci.len(), 1);
    assert_eq!(grep_ci[0].label, "src/editor.rs:1");
    assert!(grep_ci[0].detail.contains("HelloWorld"));

    let grep_cs = picker_live_grep(&files_heavy, "HelloWorld", &cancel_gen, 1);
    assert_eq!(grep_cs.len(), 1);
    let grep_miss = picker_live_grep(&files_heavy, "HELLOWORLD", &cancel_gen, 1);
    assert!(grep_miss.is_empty());

    let cancelled_files = picker_collect_files(
        &dir,
        PickerCollectOpts {
            respect_gitignore: false,
            skip_heavy_dirs: true,
        },
        &cancel_gen,
        999,
    );
    assert!(cancelled_files.is_empty());
    let cancelled_grep = picker_live_grep(&files_heavy, "HelloWorld", &cancel_gen, 999);
    assert!(cancelled_grep.is_empty());

    let mut ed = Editor::new(&dir, Config::default());
    let md_path = dir.join("doc.md");
    fs::write(&md_path, "# Preview Test\n").unwrap();
    ed.open_path(&md_path.to_string_lossy());
    ed.toggle_markdown_preview();
    ed.open_picker(PickerKind::OpenBuffers, "");
    assert!(
        ed.picker
            .items
            .iter()
            .any(|it| it.is_preview && it.label.contains("[Preview]"))
    );

    let _ = fs::remove_dir_all(&dir);
}
