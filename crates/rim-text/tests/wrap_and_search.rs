use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rim_text::buffer::byte_of_char;
use rim_text::{
    Buffer, BufferId, CHUNK_CACHE_SLOTS, OpenMode, Pos, ScrollAnchor, VerticalMoveOpts, WrapCache,
    WrapOptions, build_viewport_rows, ensure_cursor_scroll_anchor, find_matches_in_range,
    find_next_match, is_smart_case_sensitive, move_visual_vertical, step_scroll_anchor,
    viewport_pos_row, wrap_line_rows,
};

static WRAP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = WRAP_SEQ.fetch_add(1, Ordering::Relaxed);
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
fn soft_wrap_word_boundaries_utf8_wide_chars_and_tabs() {
    let mut b = Buffer::from_text(BufferId(1), None, "alpha beta gamma delta\nshort");
    let opts = WrapOptions {
        max_cols: 11,
        soft_wrap: true,
        tab_width: 2,
    };
    let rows = build_viewport_rows(&mut b, ScrollAnchor::default(), 10, opts).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        (
            rows[0].line,
            rows[0].start_col,
            rows[0].end_col,
            rows[0].is_first,
            rows[0].is_last
        ),
        (0, 0, 11, true, false)
    );
    assert_eq!(
        (
            rows[1].line,
            rows[1].start_col,
            rows[1].end_col,
            rows[1].is_first,
            rows[1].is_last
        ),
        (0, 11, 22, false, true)
    );
    assert_eq!(rows[2].line, 1);

    let vopts = VerticalMoveOpts {
        wrap: opts,
        insert_mode: false,
    };
    let p1 = move_visual_vertical(&mut b, Pos::new(0, 3), 3, 1, vopts).unwrap();
    assert_eq!(p1, Pos::new(0, 14));
    let p2 = move_visual_vertical(&mut b, p1, 3, 1, vopts).unwrap();
    assert_eq!(p2, Pos::new(1, 3));
    let p3 = move_visual_vertical(&mut b, p2, 3, -1, vopts).unwrap();
    assert_eq!(p3, Pos::new(0, 14));

    let mut utf8_b =
        Buffer::from_text(BufferId(2), None, "héllo — world — café\nabcdefghijklmno\n");
    let utf8_opts = WrapOptions {
        max_cols: 8,
        soft_wrap: true,
        tab_width: 2,
    };
    let urows = build_viewport_rows(&mut utf8_b, ScrollAnchor::default(), 10, utf8_opts).unwrap();
    assert_eq!(urows.len(), 5);
    for r in &urows {
        let s = utf8_b.line_cached(r.line);
        assert_eq!(r.start_byte, byte_of_char(&s, r.start_col));
        assert_eq!(r.end_byte, byte_of_char(&s, r.end_col));
    }

    let wide_rows = wrap_line_rows(
        0,
        "界界界界界",
        WrapOptions {
            max_cols: 5,
            soft_wrap: true,
            tab_width: 2,
        },
    );
    assert_eq!(wide_rows.len(), 3);
    assert_eq!((wide_rows[0].start_col, wide_rows[0].end_col), (0, 2));
    assert_eq!((wide_rows[1].start_col, wide_rows[1].end_col), (2, 4));
    assert_eq!((wide_rows[2].start_col, wide_rows[2].end_col), (4, 5));

    let tab_rows = wrap_line_rows(
        0,
        "\t\t\t",
        WrapOptions {
            max_cols: 6,
            soft_wrap: true,
            tab_width: 4,
        },
    );
    assert_eq!(tab_rows.len(), 3);
}

#[test]
fn sliding_wrap_cache_matches_full_build_across_regressions() {
    let mut src = String::new();
    for _ in 0..30 {
        src.push_str("word12345 ");
    }
    src.push('\n');
    for i in 1..60 {
        src.push_str(&format!("alpha beta gamma delta epsilon line_{i}\n"));
    }

    let mut buf = Buffer::from_text(BufferId(10), None, &src);
    let mut cache = WrapCache::new();
    let opts = WrapOptions {
        max_cols: 12,
        soft_wrap: true,
        tab_width: 2,
    };

    let (a0, r0) = cache
        .ensure(&mut buf, ScrollAnchor::default(), 10, opts)
        .unwrap();
    assert_eq!(a0, ScrollAnchor::default());
    assert_eq!(r0.len(), 10);

    let scroll_down_small = step_scroll_anchor(&mut buf, a0, 3, opts).unwrap();
    let (_, r_down) = cache.ensure(&mut buf, scroll_down_small, 10, opts).unwrap();
    let exp_down = build_viewport_rows(&mut buf, scroll_down_small, 10, opts).unwrap();
    assert_eq!(r_down, exp_down.as_slice());

    let deep_same_line = ScrollAnchor {
        line: 0,
        subrow: 15,
    };
    let (_, r_same_down) = cache.ensure(&mut buf, deep_same_line, 10, opts).unwrap();
    let exp_same_down = build_viewport_rows(&mut buf, deep_same_line, 10, opts).unwrap();
    assert_eq!(r_same_down, exp_same_down.as_slice());

    let up_grow = ScrollAnchor {
        line: 0,
        subrow: 13,
    };
    let (_, r_up_grow) = cache.ensure(&mut buf, up_grow, 22, opts).unwrap();
    let exp_up_grow = build_viewport_rows(&mut buf, up_grow, 22, opts).unwrap();
    assert_eq!(r_up_grow.len(), 22);
    assert_eq!(r_up_grow, exp_up_grow.as_slice());

    let bot_scroll =
        ensure_cursor_scroll_anchor(&mut buf, up_grow, Pos::new(59, 0), 20, opts).unwrap();
    let (_, r_bot) = cache.ensure(&mut buf, bot_scroll, 22, opts).unwrap();
    let exp_bot = build_viewport_rows(&mut buf, bot_scroll, 22, opts).unwrap();
    assert_eq!(r_bot, exp_bot.as_slice());
    assert!(viewport_pos_row(r_bot, Pos::new(59, 0)).is_some());

    let nowrap_opts = WrapOptions {
        max_cols: 12,
        soft_wrap: false,
        tab_width: 2,
    };
    let top_nowrap =
        ensure_cursor_scroll_anchor(&mut buf, bot_scroll, Pos::new(0, 0), 20, nowrap_opts).unwrap();
    assert_eq!(top_nowrap, ScrollAnchor { line: 0, subrow: 0 });
    let (_, r_nowrap) = cache.ensure(&mut buf, top_nowrap, 22, nowrap_opts).unwrap();
    let exp_nowrap = build_viewport_rows(&mut buf, top_nowrap, 22, nowrap_opts).unwrap();
    assert_eq!(r_nowrap, exp_nowrap.as_slice());

    let _ = buf.insert_str(Pos::new(0, 0), "prefix ").unwrap();
    let (_, r_edited) = cache.ensure(&mut buf, top_nowrap, 22, opts).unwrap();
    let exp_edited = build_viewport_rows(&mut buf, top_nowrap, 22, opts).unwrap();
    assert_eq!(r_edited, exp_edited.as_slice());
}

#[test]
fn smart_case_search_and_large_file_slab_search_bypass_lru() {
    assert!(!is_smart_case_sensitive("hello"));
    assert!(is_smart_case_sensitive("Hello"));

    let mut small = Buffer::from_text(BufferId(20), None, "Hello world\nhello again\nHELLO end");
    let ins = find_matches_in_range(&small, "hello", 0, small.line_count());
    assert_eq!(ins.len(), 3);
    let sens = find_matches_in_range(&small, "Hello", 0, small.line_count());
    assert_eq!(sens.len(), 1);
    assert_eq!(sens[0].line, 0);

    assert_eq!(
        find_next_match(&mut small, "hello", Pos::new(0, 0), true).unwrap(),
        Some(Pos::new(1, 0))
    );
    assert_eq!(
        find_next_match(&mut small, "hello", Pos::new(2, 0), true).unwrap(),
        Some(Pos::new(0, 0))
    );
    assert_eq!(
        find_next_match(&mut small, "hello", Pos::new(0, 0), false).unwrap(),
        Some(Pos::new(2, 0))
    );

    let dir = TempDirGuard::new("rim_text_search_slab");
    let path = dir.path().join("huge_search.txt");
    let n_lines = 25_000usize;
    let mut data = Vec::with_capacity(n_lines * 52);
    for i in 0..n_lines {
        data.extend_from_slice(
            format!("line {i:05} Alpha Beta Gamma Delta Epsilon Zeta\n").as_bytes(),
        );
    }
    fs::write(&path, &data).unwrap();

    let mut big = Buffer::open_file(BufferId(21), &path, OpenMode::Lazy).unwrap();
    let cache_before = big.store.cache_len();

    let fwd_ci = find_next_match(&mut big, "line 21234 alpha", Pos::new(0, 0), true).unwrap();
    assert_eq!(fwd_ci, Some(Pos::new(21_234, 0)));

    let fwd_cs = find_next_match(&mut big, "line 22345 Alpha", Pos::new(21_234, 0), true).unwrap();
    assert_eq!(fwd_cs, Some(Pos::new(22_345, 0)));

    let miss_cs = find_next_match(&mut big, "line 22345 ALPHA", Pos::new(0, 0), true).unwrap();
    assert_eq!(miss_cs, None);

    let bwd_ci = find_next_match(&mut big, "line 01234 alpha", Pos::new(22_345, 0), false).unwrap();
    assert_eq!(bwd_ci, Some(Pos::new(1_234, 0)));

    assert!(big.store.cache_len() <= CHUNK_CACHE_SLOTS);
    assert!(big.store.cache_len() <= cache_before + 4);
}
