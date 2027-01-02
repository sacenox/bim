use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use rim_text::buffer::{
    byte_of_char, char_count_bytes, char_display_width, char_of_byte, cmp_ascii_ci,
    find_char_in_line, sanitize_single_line, str_display_width,
};
use rim_text::{
    Buffer, BufferId, CHUNK_CACHE_SLOTS, CHUNK_TARGET_BYTES, CharFind, ChunkData, FileType,
    INITIAL_INDEX_BYTES, OpenMode, Pos, SCAN_SLAB_BYTES, TextError, TextStore, UNDO_LIMIT,
    detect_filetype, detect_filetype_from_disk, is_image_path, is_mpeg_ts_video_bytes,
    is_video_file, is_video_path,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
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
fn empty_small_crlf_and_no_trailing_newline() {
    let dir = TempDirGuard::new("rim_text_basic");

    let empty_path = dir.path().join("empty.txt");
    fs::write(&empty_path, b"").unwrap();
    let mut b_empty = Buffer::open_file(BufferId(1), &empty_path, OpenMode::Lazy).unwrap();
    assert_eq!(b_empty.line_count(), 1);
    assert_eq!(b_empty.line(0).unwrap(), "");
    assert_eq!(b_empty.line_len_bytes(0).unwrap(), 0);
    assert_eq!(b_empty.line_len_chars(0).unwrap(), 0);
    assert!(!b_empty.modified());

    let crlf_path = dir.path().join("crlf.txt");
    fs::write(&crlf_path, b"alpha\r\nbeta\r\ngamma").unwrap();
    let mut b_crlf = Buffer::open_file(BufferId(2), &crlf_path, OpenMode::Eager).unwrap();
    assert_eq!(b_crlf.line_count(), 3);
    assert_eq!(b_crlf.line(0).unwrap(), "alpha");
    assert_eq!(b_crlf.line(1).unwrap(), "beta");
    assert_eq!(b_crlf.line(2).unwrap(), "gamma");

    let mut reuse = String::from("stale");
    b_crlf.line_into(1, &mut reuse).unwrap();
    assert_eq!(reuse, "beta");

    let pos = b_crlf
        .insert_str(Pos::new(0, 5), "\r\ninserted\rnext")
        .unwrap();
    assert_eq!(pos, Pos::new(2, 4));
    assert_eq!(b_crlf.line_count(), 5);
    assert_eq!(b_crlf.line(0).unwrap(), "alpha");
    assert_eq!(b_crlf.line(1).unwrap(), "inserted");
    assert_eq!(b_crlf.line(2).unwrap(), "next");
    assert_eq!(b_crlf.line(3).unwrap(), "beta");
    assert_eq!(b_crlf.line(4).unwrap(), "gamma");
    assert!(b_crlf.modified());

    b_crlf.save().unwrap();
    assert!(!b_crlf.modified());
    let saved = fs::read_to_string(&crlf_path).unwrap();
    assert!(saved.ends_with('\n'));
}

#[test]
fn multibyte_utf8_across_chunk_initial_and_slab_boundaries() {
    let dir = TempDirGuard::new("rim_text_utf8_bounds");
    let path = dir.path().join("utf8_boundaries.txt");

    let target_len = SCAN_SLAB_BYTES + 128 * 1024;
    let mut data = vec![b'a'; target_len];
    let crab = "🦀".as_bytes();
    for boundary in [CHUNK_TARGET_BYTES, INITIAL_INDEX_BYTES, SCAN_SLAB_BYTES] {
        data[boundary - 2..boundary + 2].copy_from_slice(crab);
        data[boundary + 2] = b'\n';
    }
    data[target_len - 1] = b'\n';
    fs::write(&path, &data).unwrap();

    let mut buf = Buffer::open_file(BufferId(3), &path, OpenMode::Lazy).unwrap();
    assert!(buf.store.is_indexing());
    let mut batches = 0usize;
    while buf.store.index_next_batch().unwrap() {
        batches += 1;
        if !buf.store.is_indexing() {
            break;
        }
    }
    assert!(batches >= 1);
    assert!(!buf.store.is_indexing());
    assert_eq!(buf.line_count(), 4);

    for li in 0..3 {
        let line = buf.line(li).unwrap();
        assert!(line.ends_with('🦀'));
    }
    assert_eq!(buf.byte_len(), target_len as u64);
}

#[test]
fn invalid_utf8_rejected_small_head_and_lazy_tail() {
    let dir = TempDirGuard::new("rim_text_bad_utf8");

    let small = dir.path().join("bad_small.bin");
    fs::write(&small, b"hello \xff\xfe world\n").unwrap();
    assert!(matches!(
        TextStore::open(&small, OpenMode::Eager),
        Err(TextError::InvalidUtf8 { offset: 6 })
    ));

    let large_head = dir.path().join("bad_head.bin");
    let mut head_bytes = vec![b'x'; INITIAL_INDEX_BYTES + 64 * 1024];
    head_bytes[100] = 0xff;
    fs::write(&large_head, &head_bytes).unwrap();
    assert!(matches!(
        TextStore::open(&large_head, OpenMode::Lazy),
        Err(TextError::InvalidUtf8 { offset: 100 })
    ));

    let large_tail = dir.path().join("bad_tail.bin");
    let mut tail_bytes = Vec::with_capacity(INITIAL_INDEX_BYTES + 256 * 1024);
    for i in 0..16000 {
        tail_bytes
            .extend_from_slice(format!("valid line number {i:06} payload text here\n").as_bytes());
    }
    let bad_pos = INITIAL_INDEX_BYTES + 128 * 1024;
    tail_bytes[bad_pos] = 0xfe;
    fs::write(&large_tail, &tail_bytes).unwrap();

    let (mut store, _, _) = TextStore::open(&large_tail, OpenMode::Lazy).unwrap();
    assert!(store.is_indexing());
    assert_eq!(
        store.line(0).unwrap(),
        "valid line number 000000 payload text here"
    );
    let err = store.finish_indexing().unwrap_err();
    assert!(matches!(err, TextError::InvalidUtf8 { .. }));
    assert!(!store.is_indexing());
    assert_eq!(
        store.line(0).unwrap(),
        "valid line number 000000 payload text here"
    );
}

#[test]
fn large_file_lru_cache_gap_edits_and_atomic_save_reclaim() {
    let dir = TempDirGuard::new("rim_text_large");
    let path = dir.path().join("big.txt");

    let n_lines = 40_000usize;
    let mut data = Vec::with_capacity(n_lines * 56);
    for i in 0..n_lines {
        data.extend_from_slice(
            format!("row {i:05} payload alpha beta gamma delta epsilon zeta\n").as_bytes(),
        );
    }
    fs::write(&path, &data).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    }

    let mut buf = Buffer::open_file(BufferId(9), &path, OpenMode::Lazy).unwrap();
    assert!(buf.store.is_indexing());
    buf.store.finish_indexing().unwrap();
    assert!(!buf.store.is_indexing());
    assert_eq!(buf.line_count(), n_lines);
    assert!(buf.store.chunks().len() > 30);
    assert!(matches!(buf.store.chunks()[0].data, ChunkData::File { .. }));

    for ci in 0..buf.store.chunks().len() {
        buf.store.ensure_chunk(ci).unwrap();
        assert!(buf.store.cache_len() <= CHUNK_CACHE_SLOTS);
    }
    assert_eq!(buf.store.cache_len(), CHUNK_CACHE_SLOTS);

    buf.push_undo(Pos::new(25_000, 0));
    let _ = buf.insert_str(Pos::new(25_000, 0), "EDITED ").unwrap();
    assert!(buf.modified());
    assert!(
        buf.store
            .chunks()
            .iter()
            .any(|c| matches!(c.data, ChunkData::Gap))
    );
    assert_eq!(
        buf.line(25_000).unwrap(),
        "EDITED row 25000 payload alpha beta gamma delta epsilon zeta"
    );

    let restored = buf.undo(Pos::new(25_000, 7)).unwrap();
    assert_eq!(restored, Some(Pos::new(25_000, 0)));
    assert_eq!(
        buf.line(25_000).unwrap(),
        "row 25000 payload alpha beta gamma delta epsilon zeta"
    );

    let _ = buf.redo(Pos::new(25_000, 0)).unwrap();
    assert_eq!(
        buf.line(25_000).unwrap(),
        "EDITED row 25000 payload alpha beta gamma delta epsilon zeta"
    );

    buf.save().unwrap();
    assert!(!buf.modified());
    assert!(
        buf.store
            .chunks()
            .iter()
            .all(|c| matches!(c.data, ChunkData::File { .. }))
    );
    assert_eq!(buf.store.cache_len(), 0);

    let entries: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["big.txt"]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    let mut reopened = Buffer::open_file(BufferId(10), &path, OpenMode::Eager).unwrap();
    assert_eq!(reopened.line_count(), n_lines);
    assert_eq!(
        reopened.line(25_000).unwrap(),
        "EDITED row 25000 payload alpha beta gamma delta epsilon zeta"
    );
    assert_eq!(
        reopened.line(n_lines - 1).unwrap(),
        "row 39999 payload alpha beta gamma delta epsilon zeta"
    );
}

#[test]
fn undo_coalescing_256_cap_and_edit_log_composition() {
    let mut buf = Buffer::from_text(BufferId(20), None, "start");
    let rev0 = buf.revision;

    buf.push_undo(Pos::new(0, 5));
    let p1 = buf.insert_str(Pos::new(0, 5), " one").unwrap();
    let p2 = buf.insert_str(p1, " two").unwrap();
    let p3 = buf.insert_str(p2, "\nline2").unwrap();
    assert_eq!(buf.line_count(), 2);
    assert_eq!(buf.line(0).unwrap(), "start one two");
    assert_eq!(buf.line(1).unwrap(), "line2");

    let diff = buf.edit_range_since(rev0).unwrap();
    assert_eq!(diff.start_line, 0);
    assert_eq!(diff.old_end_line, 1);
    assert_eq!(diff.new_end_line, 2);

    let restored = buf.undo(p3).unwrap();
    assert_eq!(restored, Some(Pos::new(0, 4)));
    assert_eq!(buf.line_count(), 1);
    assert_eq!(buf.line(0).unwrap(), "start");

    let _ = buf.redo(Pos::new(0, 5)).unwrap();
    assert_eq!(buf.line_count(), 2);
    assert_eq!(buf.line(0).unwrap(), "start one two");

    let mut capped = Buffer::from_text(BufferId(21), None, "");
    let base_rev = capped.revision;
    let mut pos = Pos::default();
    for _ in 0..(UNDO_LIMIT + 14) {
        capped.push_undo(pos);
        pos = capped.insert_str(pos, "x").unwrap();
    }
    assert_eq!(capped.undo.undo_len(), UNDO_LIMIT);
    assert_eq!(capped.line_cached(0).len(), UNDO_LIMIT + 14);
    assert!(capped.edit_log.len() <= 64);
    let summary = capped.edit_range_since(base_rev).unwrap();
    assert_eq!(summary.from_rev, base_rev);
    assert_eq!(summary.to_rev, capped.revision);

    let mut undone = 0usize;
    while let Some(prev) = capped.undo(pos).unwrap() {
        pos = prev;
        undone += 1;
    }
    assert_eq!(undone, UNDO_LIMIT);
    assert_eq!(capped.line_cached(0).len(), 14);
    assert_eq!(capped.undo.redo_len(), UNDO_LIMIT);

    let mut redone = 0usize;
    while let Some(next) = capped.redo(pos).unwrap() {
        pos = next;
        redone += 1;
    }
    assert_eq!(redone, UNDO_LIMIT);
    assert_eq!(capped.line_cached(0).len(), UNDO_LIMIT + 14);
}

#[test]
fn filetype_detection_and_mpeg_ts_sniffing() {
    assert_eq!(
        detect_filetype(Some(Path::new("notes.md"))),
        FileType::Markdown
    );
    assert_eq!(detect_filetype(Some(Path::new("main.rs"))), FileType::Rust);
    assert_eq!(
        detect_filetype(Some(Path::new("app.ts"))),
        FileType::TypeScript
    );
    assert_eq!(
        detect_filetype(Some(Path::new("photo.webp"))),
        FileType::Image
    );
    assert_eq!(
        detect_filetype(Some(Path::new("clip.mkv"))),
        FileType::Video
    );
    assert_eq!(
        detect_filetype(Some(Path::new("Makefile"))),
        FileType::Config
    );
    assert_eq!(
        detect_filetype(Some(Path::new("COMMIT_EDITMSG"))),
        FileType::Markdown
    );
    assert!(is_image_path(Path::new("icon.SVG")));
    assert!(is_video_path(Path::new("demo.MP4")));

    let dir = TempDirGuard::new("rim_text_ts_sniff");
    let ts_code = dir.path().join("component.ts");
    let mut valid_g_ts = vec![b' '; 400];
    valid_g_ts[0] = b'G';
    valid_g_ts[188] = b'G';
    fs::write(&ts_code, &valid_g_ts).unwrap();
    assert!(!is_video_file(&ts_code));
    assert_eq!(detect_filetype_from_disk(&ts_code), FileType::TypeScript);

    let ts_mpeg = dir.path().join("stream.ts");
    let mut mpeg_bytes = vec![0x00u8; 564];
    mpeg_bytes[0] = 0x47;
    mpeg_bytes[188] = 0x47;
    mpeg_bytes[376] = 0x47;
    fs::write(&ts_mpeg, &mpeg_bytes).unwrap();
    assert!(is_mpeg_ts_video_bytes(&mpeg_bytes));
    assert!(is_video_file(&ts_mpeg));
    assert_eq!(detect_filetype_from_disk(&ts_mpeg), FileType::Video);

    let ts_two_pkt_bin = dir.path().join("short_stream.ts");
    let mut two_pkt = vec![0xffu8; 200];
    two_pkt[0] = 0x47;
    two_pkt[188] = 0x47;
    fs::write(&ts_two_pkt_bin, &two_pkt).unwrap();
    assert!(is_video_file(&ts_two_pkt_bin));
}

#[test]
fn utf8_helpers_motions_and_editing_operations() {
    let s = "hé(foo_1 + bar_2)";
    assert_eq!(char_count_bytes(s.as_bytes()), 17);
    assert_eq!(byte_of_char(s, 2), 3);
    assert_eq!(char_of_byte(s, 3), 2);
    assert_eq!(char_display_width('界', 0, 2), 2);
    assert_eq!(char_display_width('\t', 1, 4), 3);
    assert_eq!(str_display_width("\t界a", 4), 7);
    assert_eq!(sanitize_single_line("foo\r\nbar\tbaz\r\n"), "foo bar baz");
    assert_eq!(cmp_ascii_ci("Alpha.rs", "beta.rs"), Ordering::Less);
    assert_eq!(cmp_ascii_ci("alpha.rs", "Alpha.rs"), Ordering::Greater);

    let mut b = Buffer::from_text(
        BufferId(30),
        Some(PathBuf::from("utf8.rs")),
        "hé(foo_1 + bar_2)\n  [baz(qux)]\n  é_end",
    );
    assert_eq!(b.word_forward(Pos::new(0, 0)), Pos::new(0, 1));
    assert_eq!(b.word_forward(Pos::new(0, 1)), Pos::new(0, 3));
    assert_eq!(b.word_backward(Pos::new(0, 11)), Pos::new(0, 9));
    assert_eq!(b.word_backward(Pos::new(1, 0)), Pos::new(0, 16));
    assert_eq!(b.word_end(Pos::new(0, 3)), Pos::new(0, 7));
    assert_eq!(b.word_under_cursor(Pos::new(0, 5)), "foo_1");
    assert_eq!(b.match_bracket(Pos::new(0, 2)), Some(Pos::new(0, 16)));
    assert_eq!(b.match_bracket(Pos::new(0, 16)), Some(Pos::new(0, 2)));

    let l0 = b.line_cached(0);
    assert_eq!(
        find_char_in_line(
            &l0,
            0,
            CharFind {
                target: 'é',
                forward: true,
                till: false
            }
        ),
        Some(1)
    );
    assert_eq!(
        find_char_in_line(
            &l0,
            16,
            CharFind {
                target: 'é',
                forward: false,
                till: true
            }
        ),
        Some(2)
    );

    b.indent_lines(0, 1, 2).unwrap();
    assert!(b.line(0).unwrap().starts_with("  hé"));
    b.dedent_lines(0, 1, 2).unwrap();
    assert!(b.line(0).unwrap().starts_with("hé"));

    let joined = b.join_line(0).unwrap();
    assert_eq!(joined.line, 0);
    assert_eq!(b.line_count(), 2);

    let (removed, _) = b.delete_lines(1, 1).unwrap();
    assert_eq!(removed, "  é_end");
    assert_eq!(b.line_count(), 1);

    let p = b.insert_newline_autoindent(Pos::new(0, 2)).unwrap();
    assert_eq!(p, Pos::new(1, 0));
    let p_back = b.backspace(p).unwrap();
    assert_eq!(p_back, Pos::new(0, 2));
}
