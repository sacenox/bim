use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rim_core::git::{
    FileGitStatus, GitCache, GitMark, compute_diff_hunks, compute_git_marks_from_blobs,
};
use rim_core::workspace::normalize_path;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rim_core_git_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Rim Test")
        .env("GIT_AUTHOR_EMAIL", "rim@example.com")
        .env("GIT_COMMITTER_NAME", "Rim Test")
        .env("GIT_COMMITTER_EMAIL", "rim@example.com")
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {:?} failed", args);
}

#[test]
fn imara_diff_hunks_and_gutter_marks() {
    let before = "line1\nline2\nline3\nline4\n";
    let after = "line1\nline2_mod\nline3\nadded_a\nadded_b\n";
    let hunks = compute_diff_hunks(before, after);
    assert_eq!(hunks.len(), 2);
    assert_eq!(hunks[0].old_lines, vec!["line2"]);
    assert_eq!(hunks[0].new_lines, vec!["line2_mod"]);
    assert_eq!(hunks[1].old_lines, vec!["line4"]);
    assert_eq!(hunks[1].new_lines, vec!["added_a", "added_b"]);

    let diff = compute_git_marks_from_blobs(before.as_bytes(), after.as_bytes(), 5);
    assert_eq!(diff.marks[0], GitMark::None);
    assert_eq!(diff.marks[1], GitMark::Modified);
    assert_eq!(diff.marks[2], GitMark::None);
    assert_eq!(diff.marks[3], GitMark::Modified);
    assert_eq!(diff.marks[4], GitMark::Added);
    assert_eq!(diff.counts.modified, 2);
    assert_eq!(diff.counts.added, 1);
    assert_eq!(diff.counts.deleted, 0);

    let del_diff = compute_git_marks_from_blobs(b"a\nb\nc\n", b"a\nc\n", 2);
    assert_eq!(del_diff.counts.deleted, 1);
    assert_eq!(del_diff.marks[0], GitMark::Deleted);
}

#[test]
fn git_negative_cache_post_start_init_status_and_external_repo() {
    let outer = temp_dir("neg_cache");
    let repo_dir = outer.join("repo");
    let non_repo = outer.join("plain");
    fs::create_dir_all(&repo_dir).unwrap();
    fs::create_dir_all(&non_repo).unwrap();

    let mut cache = GitCache::new();
    cache.ensure_repo(&repo_dir);
    assert!(cache.repo_checked);
    assert!(!cache.has_repo);
    assert_eq!(cache.branch(&repo_dir), None);

    run_git(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("tracked.txt"), "one\ntwo\nthree\n").unwrap();
    run_git(&repo_dir, &["add", "tracked.txt"]);
    run_git(&repo_dir, &["commit", "-m", "init"]);

    cache.recheck_repo();
    assert_eq!(cache.branch(&repo_dir).as_deref(), Some("main"));
    assert!(cache.has_repo);

    let tracked = fs::canonicalize(repo_dir.join("tracked.txt")).unwrap();
    let untracked = repo_dir.join("new_file.txt");
    fs::write(&tracked, "one\ntwo_changed\nthree\nfour\n").unwrap();
    fs::write(&untracked, "hello\n").unwrap();

    let statuses = cache.worktree_statuses(&repo_dir).unwrap();
    let canon_untracked = normalize_path(&fs::canonicalize(&untracked).unwrap());
    assert_eq!(
        statuses.get(&normalize_path(&tracked)),
        Some(&FileGitStatus::Modified)
    );
    assert_eq!(statuses.get(&canon_untracked), Some(&FileGitStatus::Added));

    let cur_bytes = fs::read(&tracked).unwrap();
    let gutter = cache.diff_bytes_cached(&repo_dir, &tracked, &cur_bytes, 4);
    assert_eq!(gutter.marks[0], GitMark::None);
    assert_eq!(gutter.marks[1], GitMark::Modified);
    assert_eq!(gutter.marks[2], GitMark::None);
    assert_eq!(gutter.marks[3], GitMark::Added);
    assert_eq!(gutter.counts.modified, 1);
    assert_eq!(gutter.counts.added, 1);

    let mut ext_cache = GitCache::new();
    let ext_gutter = ext_cache.diff_bytes_cached(&non_repo, &tracked, &cur_bytes, 4);
    assert_eq!(ext_gutter.counts.modified, 1);
    assert_eq!(ext_gutter.counts.added, 1);

    let _ = fs::remove_dir_all(&outer);
}
