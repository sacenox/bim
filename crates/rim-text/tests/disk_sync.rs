use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rim_text::{
    Buffer, BufferId, DiskState, DiskSyncOutcome, LARGE_FILE_THRESHOLD, OpenMode, Pos,
    ReloadOutcome, reload_buffer_from_disk, sync_buffer_from_disk,
};

static SYNC_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = SYNC_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}_{}_{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn disk_sync_reloads_clean_buffer_with_undo() {
    let dir = TempDirGuard::new("rim_sync_reload");
    let path = dir.path().join("notes.txt");
    fs::write(&path, "line one\nline two\nline three\n").unwrap();

    let mut buf = Buffer::open_file(BufferId(1), &path, OpenMode::Eager).unwrap();
    let rev0 = buf.revision;

    fs::write(&path, "short\n").unwrap();
    let outcome = sync_buffer_from_disk(&mut buf, Pos::new(2, 3), true);
    assert_eq!(outcome, DiskSyncOutcome::Reloaded);
    assert_eq!(buf.line_count(), 1);
    assert_eq!(buf.line(0).unwrap(), "short");
    assert!(!buf.modified());
    assert!(buf.revision > rev0);

    let undone = buf.undo(Pos::new(0, 0)).unwrap();
    assert_eq!(undone, Some(Pos::new(2, 3)));
    assert_eq!(buf.line_count(), 3);
    assert_eq!(buf.line(2).unwrap(), "line three");
    assert!(buf.modified());
}

#[test]
fn disk_sync_suppresses_self_save_echo_even_after_typing() {
    let dir = TempDirGuard::new("rim_sync_echo");
    let path = dir.path().join("saved.txt");
    fs::write(&path, "alpha\n").unwrap();

    let mut buf = Buffer::open_file(BufferId(2), &path, OpenMode::Eager).unwrap();
    let _ = buf.insert_str(Pos::new(0, 5), " beta").unwrap();
    buf.save().unwrap();
    assert!(!buf.modified());
    let rev_after_save = buf.revision;

    let _ = buf.insert_str(Pos::new(0, 10), "!").unwrap();
    assert!(buf.modified());

    let outcome = sync_buffer_from_disk(&mut buf, Pos::new(0, 11), true);
    assert_eq!(outcome, DiskSyncOutcome::Unchanged);
    assert_eq!(buf.line(0).unwrap(), "alpha beta!");
    assert_eq!(buf.revision, rev_after_save + 1);
}

#[test]
fn disk_sync_conflict_detection_and_force_reload() {
    let dir = TempDirGuard::new("rim_sync_conflict");
    let path = dir.path().join("doc.txt");
    fs::write(&path, "initial\n").unwrap();

    let mut buf = Buffer::open_file(BufferId(3), &path, OpenMode::Eager).unwrap();
    let _ = buf.insert_str(Pos::new(0, 0), "local ").unwrap();
    assert!(buf.modified());

    fs::write(&path, "external edit\n").unwrap();
    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Conflict
    );
    assert_eq!(buf.line(0).unwrap(), "local initial");
    assert!(buf.modified());

    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Unchanged
    );

    assert_eq!(
        reload_buffer_from_disk(&mut buf, Pos::default(), false).unwrap(),
        ReloadOutcome::DirtyBlocked
    );
    assert_eq!(
        reload_buffer_from_disk(&mut buf, Pos::default(), true).unwrap(),
        ReloadOutcome::Reloaded
    );
    assert_eq!(buf.line(0).unwrap(), "external edit");
    assert!(!buf.modified());
}

#[test]
fn disk_sync_deletion_recreation_decode_error_and_large_reload() {
    let dir = TempDirGuard::new("rim_sync_lifecycle");
    let path = dir.path().join("gone.txt");
    fs::write(&path, "still here\n").unwrap();

    let mut buf = Buffer::open_file(BufferId(4), &path, OpenMode::Eager).unwrap();
    fs::remove_file(&path).unwrap();

    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Removed
    );
    assert_eq!(buf.disk_state, DiskState::Missing);
    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Unchanged
    );

    fs::write(&path, "back again\n").unwrap();
    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Reloaded
    );
    assert_eq!(buf.line(0).unwrap(), "back again");

    fs::write(&path, b"bad \xff\xfe bytes\n").unwrap();
    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::DecodeError
    );
    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Unchanged
    );

    let mut big = Vec::with_capacity(LARGE_FILE_THRESHOLD + 64 * 1024);
    for i in 0..8000 {
        big.extend_from_slice(format!("large reloaded line {i:05} payload text ok\n").as_bytes());
    }
    fs::write(&path, &big).unwrap();
    assert_eq!(
        sync_buffer_from_disk(&mut buf, Pos::default(), true),
        DiskSyncOutcome::Reloaded
    );
    assert_eq!(
        buf.line(0).unwrap(),
        "large reloaded line 00000 payload text ok"
    );
    assert!(!buf.modified());
}
