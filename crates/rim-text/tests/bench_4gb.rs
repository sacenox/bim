use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use rim_text::{
    Buffer, BufferId, CHUNK_CACHE_SLOTS, OpenMode, Pos, ScrollAnchor, WrapOptions,
    build_viewport_rows, find_next_match,
};

struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read_proc_rss_kib() -> (u64, u64) {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return (0, 0);
    };
    let mut rss = 0u64;
    let mut hwm = 0u64;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    (rss, hwm)
}

#[test]
#[ignore]
fn bench_4gib_lazy_open_index_jump_and_slab_search() {
    const LINE_LEN: usize = 80;
    const TOTAL_LINES: usize = 53_673_984;
    const TOTAL_BYTES: u64 = (LINE_LEN * TOTAL_LINES) as u64;
    const NEEDLE_LINE: usize = 53_000_000;
    const NEEDLE_STR: &str = "RIM_UNIQUE_4GIB_MARKER_LINE_53000000";

    let path = std::env::temp_dir().join(format!("rim_bench_4gib_{}.txt", std::process::id()));
    let _guard = TempFileGuard::new(path.clone());

    let gen_start = Instant::now();
    {
        let mut f = File::create(&path).unwrap();
        let template_line =
            b"pub fn bench_sample(x: u64) -> u64 { let y = x + 42; y * 3 + 7 /* rim_pad_ */ }\n";
        assert_eq!(template_line.len(), LINE_LEN);
        let lines_per_block = (4 * 1024 * 1024) / LINE_LEN;
        let mut block = Vec::with_capacity(lines_per_block * LINE_LEN);
        for _ in 0..lines_per_block {
            block.extend_from_slice(template_line);
        }
        let mut marker_line = [b' '; LINE_LEN];
        let prefix = format!("pub fn marker() {{ /* {NEEDLE_STR} */ }}");
        marker_line[..prefix.len()].copy_from_slice(prefix.as_bytes());
        marker_line[LINE_LEN - 1] = b'\n';

        let mut written_lines = 0usize;
        while written_lines < TOTAL_LINES {
            let rem = TOTAL_LINES - written_lines;
            let batch_lines = rem.min(lines_per_block);
            let contains_marker =
                NEEDLE_LINE >= written_lines && NEEDLE_LINE < written_lines + batch_lines;
            if contains_marker {
                let rel = NEEDLE_LINE - written_lines;
                let before_bytes = rel * LINE_LEN;
                if before_bytes > 0 {
                    f.write_all(&block[..before_bytes]).unwrap();
                }
                f.write_all(&marker_line).unwrap();
                let after_start = (rel + 1) * LINE_LEN;
                let batch_bytes = batch_lines * LINE_LEN;
                if after_start < batch_bytes {
                    f.write_all(&block[after_start..batch_bytes]).unwrap();
                }
            } else {
                f.write_all(&block[..batch_lines * LINE_LEN]).unwrap();
            }
            written_lines += batch_lines;
        }
        f.flush().unwrap();
    }
    let gen_ms = gen_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(fs::metadata(&path).unwrap().len(), TOTAL_BYTES);

    let (rss_before_open, _) = read_proc_rss_kib();
    let open_start = Instant::now();
    let mut buf = Buffer::open_file(BufferId(1), &path, OpenMode::Lazy).unwrap();
    let line0 = buf.line(0).unwrap();
    let open_ms = open_start.elapsed().as_secs_f64() * 1000.0;
    let (rss_after_open, _) = read_proc_rss_kib();
    let open_rss_delta_mib = rss_after_open.saturating_sub(rss_before_open) as f64 / 1024.0;

    assert!(buf.store.is_indexing());
    assert!(line0.starts_with("pub fn bench_sample"));

    let idx_start = Instant::now();
    buf.store.finish_indexing().unwrap();
    let line_50m = buf.line(50_000_000).unwrap();
    let vrows = build_viewport_rows(
        &mut buf,
        ScrollAnchor {
            line: 50_000_000,
            subrow: 0,
        },
        40,
        WrapOptions::default(),
    )
    .unwrap();
    let idx_ms = idx_start.elapsed().as_secs_f64() * 1000.0;
    let (rss_after_idx, _) = read_proc_rss_kib();
    let idx_rss_delta_mib = rss_after_idx.saturating_sub(rss_before_open) as f64 / 1024.0;
    let gib = TOTAL_BYTES as f64 / (1024.0 * 1024.0 * 1024.0);
    let idx_gibs = gib / (idx_ms / 1000.0);

    assert!(!buf.store.is_indexing());
    assert_eq!(buf.line_count(), TOTAL_LINES);
    assert!(line_50m.starts_with("pub fn bench_sample"));
    assert_eq!(vrows.len(), 40);
    assert!(buf.store.cache_len() <= CHUNK_CACHE_SLOTS);

    let (rss_before_search, _) = read_proc_rss_kib();
    let search_cs_start = Instant::now();
    let hit_cs = find_next_match(&mut buf, NEEDLE_STR, Pos::new(0, 0), true).unwrap();
    let search_cs_ms = search_cs_start.elapsed().as_secs_f64() * 1000.0;
    let (rss_after_search_cs, _) = read_proc_rss_kib();
    let search_cs_gibs = gib / (search_cs_ms / 1000.0);
    let search_cs_rss_delta_mib =
        rss_after_search_cs.saturating_sub(rss_before_search) as f64 / 1024.0;

    assert_eq!(hit_cs, Some(Pos::new(NEEDLE_LINE, 21)));
    assert!(buf.store.cache_len() <= CHUNK_CACHE_SLOTS);

    let search_ci_start = Instant::now();
    let hit_ci = find_next_match(
        &mut buf,
        &NEEDLE_STR.to_ascii_lowercase(),
        Pos::new(0, 0),
        true,
    )
    .unwrap();
    let search_ci_ms = search_ci_start.elapsed().as_secs_f64() * 1000.0;
    let (rss_after_search_ci, peak_hwm) = read_proc_rss_kib();
    let search_ci_gibs = gib / (search_ci_ms / 1000.0);

    assert_eq!(hit_ci, Some(Pos::new(NEEDLE_LINE, 21)));
    assert!(buf.store.cache_len() <= CHUNK_CACHE_SLOTS);

    println!(
        "\n=== rim-text 4.00 GiB Benchmark ({TOTAL_BYTES} B, {TOTAL_LINES} lines) ===\n\
         Fixture gen:        {gen_ms:.1} ms\n\
         Lazy open + line 0: {open_ms:.2} ms  (RSS delta: +{open_rss_delta_mib:.2} MiB, VmRSS: {:.2} MiB)\n\
         finish_indexing + jump +50M + wrap 40: {idx_ms:.1} ms ({idx_gibs:.2} GiB/s, RSS delta: +{idx_rss_delta_mib:.2} MiB, VmRSS: {:.2} MiB)\n\
         Slab search (CS):   {search_cs_ms:.1} ms ({search_cs_gibs:.2} GiB/s, RSS delta: +{search_cs_rss_delta_mib:.2} MiB)\n\
         Slab search (CI):   {search_ci_ms:.1} ms ({search_ci_gibs:.2} GiB/s, VmRSS: {:.2} MiB, VmHWM: {:.2} MiB)\n\
         Chunks: {}, LRU cache slots: {}/{CHUNK_CACHE_SLOTS}",
        rss_after_open as f64 / 1024.0,
        rss_after_idx as f64 / 1024.0,
        rss_after_search_ci as f64 / 1024.0,
        peak_hwm as f64 / 1024.0,
        buf.store.chunks().len(),
        buf.store.cache_len(),
    );

    assert!(
        open_ms < 50.0,
        "lazy open took {open_ms:.2} ms (target < 50 ms)"
    );
    assert!(
        open_rss_delta_mib < 5.0,
        "lazy open RSS delta +{open_rss_delta_mib:.2} MiB (target < 5 MiB)"
    );
    assert!(
        search_cs_rss_delta_mib < 10.0,
        "slab search RSS delta +{search_cs_rss_delta_mib:.2} MiB (target ~4 MiB)"
    );
}
