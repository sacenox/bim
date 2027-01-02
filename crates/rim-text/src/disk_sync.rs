use std::fs;
use std::path::Path;

use crate::buffer::Buffer;
use crate::store::{LARGE_FILE_THRESHOLD, OpenMode, TextStore};
use crate::{Pos, Result, TextError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskStamp {
    pub len: u64,
    pub modified_ns: i128,
    pub changed_ns: i128,
    pub inode: u64,
    pub dev: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskHash {
    None,
    Fnv1a(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskState {
    Untracked,
    Synced { stamp: DiskStamp, hash: DiskHash },
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskSyncOutcome {
    Unchanged,
    Reloaded,
    Conflict,
    Removed,
    DecodeError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadOutcome {
    Reloaded,
    DirtyBlocked,
    Missing,
    DecodeError,
}

pub fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(unix)]
pub fn read_disk_stamp(path: &Path) -> Option<DiskStamp> {
    use std::os::unix::fs::MetadataExt;

    let meta = fs::metadata(path).ok()?;
    if meta.is_dir() {
        return None;
    }
    let modified_ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
    let changed_ns = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
    Some(DiskStamp {
        len: meta.len(),
        modified_ns,
        changed_ns,
        inode: meta.ino(),
        dev: meta.dev(),
    })
}

#[cfg(not(unix))]
pub fn read_disk_stamp(path: &Path) -> Option<DiskStamp> {
    use std::time::UNIX_EPOCH;

    let meta = fs::metadata(path).ok()?;
    if meta.is_dir() {
        return None;
    }
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i128);
    Some(DiskStamp {
        len: meta.len(),
        modified_ns,
        changed_ns: modified_ns,
        inode: 0,
        dev: 0,
    })
}

pub fn disk_state_from_open(path: &Path, has_hash: bool, hash: u64) -> DiskState {
    let dh = if has_hash {
        DiskHash::Fnv1a(hash)
    } else {
        DiskHash::None
    };
    match read_disk_stamp(path) {
        Some(stamp) => DiskState::Synced { stamp, hash: dh },
        None => DiskState::Untracked,
    }
}

pub fn disk_state_from_bytes(path: &Path, bytes: &[u8]) -> DiskState {
    let hash = fnv1a_hash(bytes);
    match read_disk_stamp(path) {
        Some(stamp) => DiskState::Synced {
            stamp,
            hash: DiskHash::Fnv1a(hash),
        },
        None => DiskState::Untracked,
    }
}

fn apply_reload_small(
    buf: &mut Buffer,
    raw: &[u8],
    stamp: DiskStamp,
    hash: u64,
    snap_cursor: Pos,
) -> Result<()> {
    if buf.store.total_bytes() < LARGE_FILE_THRESHOLD as u64 && raw.len() < LARGE_FILE_THRESHOLD {
        buf.push_undo(snap_cursor);
        let old_len = buf.store.total_bytes();
        buf.splice_bytes(0, old_len, raw)?;
        buf.saved_revision = buf.revision;
        buf.disk_state = DiskState::Synced {
            stamp,
            hash: DiskHash::Fnv1a(hash),
        };
    } else {
        let mut st = TextStore::from_bytes(raw);
        st.set_source_path(buf.path.clone());
        buf.store = st;
        buf.undo.clear();
        buf.revision += 1;
        buf.saved_revision = buf.revision;
        buf.edit_log.clear();
        buf.disk_state = DiskState::Synced {
            stamp,
            hash: DiskHash::Fnv1a(hash),
        };
    }
    Ok(())
}

fn apply_reload_store(
    buf: &mut Buffer,
    store: TextStore,
    stamp: DiskStamp,
    has_hash: bool,
    hash: u64,
) {
    buf.store = store;
    buf.undo.clear();
    buf.revision += 1;
    buf.saved_revision = buf.revision;
    buf.edit_log.clear();
    buf.disk_state = DiskState::Synced {
        stamp,
        hash: if has_hash {
            DiskHash::Fnv1a(hash)
        } else {
            DiskHash::None
        },
    };
}

pub fn sync_buffer_from_disk(
    buf: &mut Buffer,
    snap_cursor: Pos,
    force_read: bool,
) -> DiskSyncOutcome {
    let Some(path) = buf.path.clone() else {
        return DiskSyncOutcome::Unchanged;
    };
    let Some(cur_stamp) = read_disk_stamp(&path) else {
        if matches!(buf.disk_state, DiskState::Synced { .. }) {
            buf.disk_state = DiskState::Missing;
            return DiskSyncOutcome::Removed;
        }
        return DiskSyncOutcome::Unchanged;
    };

    if let DiskState::Synced { stamp, hash } = buf.disk_state
        && stamp == cur_stamp
        && (!force_read || cur_stamp.len >= LARGE_FILE_THRESHOLD as u64 || hash == DiskHash::None)
    {
        return DiskSyncOutcome::Unchanged;
    }

    if cur_stamp.len >= LARGE_FILE_THRESHOLD as u64 {
        if buf.modified() {
            buf.disk_state = DiskState::Synced {
                stamp: cur_stamp,
                hash: DiskHash::None,
            };
            return DiskSyncOutcome::Conflict;
        }
        return match TextStore::open(&path, OpenMode::Lazy) {
            Ok((store, has_h, h)) => {
                apply_reload_store(buf, store, cur_stamp, has_h, h);
                DiskSyncOutcome::Reloaded
            }
            Err(TextError::InvalidUtf8 { .. }) => {
                buf.disk_state = DiskState::Synced {
                    stamp: cur_stamp,
                    hash: DiskHash::None,
                };
                DiskSyncOutcome::DecodeError
            }
            Err(_) => DiskSyncOutcome::Unchanged,
        };
    }

    let Ok(raw) = fs::read(&path) else {
        return DiskSyncOutcome::Unchanged;
    };
    let cur_hash = fnv1a_hash(&raw);
    if let DiskState::Synced { hash, .. } = buf.disk_state
        && hash == DiskHash::Fnv1a(cur_hash)
    {
        buf.disk_state = DiskState::Synced {
            stamp: cur_stamp,
            hash: DiskHash::Fnv1a(cur_hash),
        };
        return DiskSyncOutcome::Unchanged;
    }

    if buf.modified() {
        buf.disk_state = DiskState::Synced {
            stamp: cur_stamp,
            hash: DiskHash::Fnv1a(cur_hash),
        };
        return DiskSyncOutcome::Conflict;
    }

    if std::str::from_utf8(&raw).is_err() {
        buf.disk_state = DiskState::Synced {
            stamp: cur_stamp,
            hash: DiskHash::Fnv1a(cur_hash),
        };
        return DiskSyncOutcome::DecodeError;
    }

    if apply_reload_small(buf, &raw, cur_stamp, cur_hash, snap_cursor).is_err() {
        return DiskSyncOutcome::Unchanged;
    }
    DiskSyncOutcome::Reloaded
}

pub fn reload_buffer_from_disk(
    buf: &mut Buffer,
    snap_cursor: Pos,
    force: bool,
) -> Result<ReloadOutcome> {
    let Some(path) = buf.path.clone() else {
        return Err(TextError::NoPath);
    };
    if buf.modified() && !force {
        return Ok(ReloadOutcome::DirtyBlocked);
    }
    let Some(stamp) = read_disk_stamp(&path) else {
        return Ok(ReloadOutcome::Missing);
    };
    if stamp.len < LARGE_FILE_THRESHOLD as u64 {
        let raw = fs::read(&path)?;
        if std::str::from_utf8(&raw).is_err() {
            return Ok(ReloadOutcome::DecodeError);
        }
        let hash = fnv1a_hash(&raw);
        apply_reload_small(buf, &raw, stamp, hash, snap_cursor)?;
        return Ok(ReloadOutcome::Reloaded);
    }
    match TextStore::open(&path, OpenMode::Lazy) {
        Ok((store, has_h, h)) => {
            apply_reload_store(buf, store, stamp, has_h, h);
            Ok(ReloadOutcome::Reloaded)
        }
        Err(TextError::InvalidUtf8 { .. }) => Ok(ReloadOutcome::DecodeError),
        Err(err) => Err(err),
    }
}
