# Bim a GUI vim-like editor, built for ux, memory efficiency, and speed with Blood.

- Vim keybinds, modes.
- Nvimtree like sidebar, with file operations support.
- Image viewing (PNG, JPEG, WebP, animated GIF, BMP, SVG).
- Fuzzy seach for greping the cwd, finding files, and open buffers.
- Space leader keybinds: `e` file tree, `o` find files, `g` live grep, `f` grep word under cursor, `b` open buffers, `s`/`S` save / save all, `q`/`Q` quit all / close split or buffer, `h` clear search highlight.
- Basic ex commands: `:e`, `:w`/`:W`, `:q`/`:Q`, `:wq`, `:qa`/`:qall` (with `!`), and `:vsp` splits.
- Word-boundary soft wrap with `j`/`k` moving by visual line, relative + absolute line numbers, 2-space soft tabs, smart-case literal search + `*` word search, and no swap/backup files.
- Sidebar and fuzzy finder show dotfiles while optionally respecting `.gitignore` (ignoring `.git/` and `node_modules/`).
- Syntax highlighting prioritizing Markdown/prose, configs, and common code languages.
- Git gutter signs and minimal flat chrome: Jellybeans dark palette, hidden command line when idle, and a background-matched statusline showing mode, filename + dirty flag, git branch + `+`/`~`/`-` counts, filetype, and scroll percentage.
- Skip LSP, autocomplete, snippets, macros, named registers/marks, tabs, and complex ex commands (`:s`, `:g`, `:!`).
- Config UI backed by a config file.
- Default theme is Jellybeans, code uses jetbrain mono, chrome uses figtree. (we will add more themes and fonts).
- Dev install: `~/.local/bin/bim` runs `./bim` detached via `setsid -f` (rebuild with `blood build bim.main -o ./bim`), and `Figtree.ttf` installs to `~/.local/share/bim/fonts/Figtree.ttf`.

## Performance

- Aim to match or beat vanilla `vim` and `nvim` on startup, memory usage, navigation, editing, search, and rendering across both everyday and multi-gigabyte files.
- Keep work proportional to the visible viewport (chunked disk-backed text storage, viewport wrapping, checkpointed syntax highlighting) and avoid full-file scans or allocations on hot paths.
- Guardrail: never reduce UX or cripple features for performance.

### Next tasks

1. **Async/cached Git diffs & status:** Cache resolved `git.Repo`, `git.object.Store`, and per-buffer `HEAD` blobs (invalidate on `GitMetaStamp` change); debounce or offload gutter diffs and worktree status refreshes instead of running synchronous full-file diffs on edits and watcher events.
2. **Non-blocking startup before frame 0:** Present frame 0 right after loading fonts and the initial file's visible viewport; defer full `git_worktree_statuses`, `git_diff_buffer`, `open_workspace_watcher`, and full tree scans until after frame 0.
3. **`TextStore` & multi-GB scale:** Add lazy/background chunk indexing (or `mmap_ro_fd`) on open, keep a persistent read `Fd`, add an active-chunk gap buffer, move chunks instead of cloning `s.chunks` on split/merge, binary-search superblock prefix sums, coalesce contiguous `.File` I/O into 1–4 MiB slabs in search and atomic saves, and avoid byte-by-byte chunk lowercasing during case-insensitive search.
4. **Zero-copy line reads & span coalescing:** Expose borrowed `[u8]` line slices for single-chunk lines to eliminate per-frame/per-keystroke copies and redundant UTF-8 re-validation across rendering, wrapping, highlighting, and search; coalesce adjacent `paint_text` spans sharing `(color, font)`.
5. **Incremental syntax highlighting:** Lower `HL_CHECKPOINT_STRIDE` to `64`–`128`, slide/reuse `window_spans` from saved end-of-window `Lexer` state on scroll, and stop re-lexing early after edits once lexer state converges.
6. **Eliminate `O(N²)` motions & picker bottlenecks:** Step byte offsets directly in `word_*`, `find_char_in_line`, `match_bracket`, and `double_click_range` instead of calling `char_at` in loops; replace `sort_picker_items` insertion sort with `sort_by` or bounded top-200 selection and cache relative paths; search raw bytes first in Live Grep and run file scans off-thread/in parallel with `std.tasks`.
7. **Event loop, sidebar, undo, & Blood hot loops:** Cache `.git` paths and skip `canonical_match_path` when `hints` holds zero items in 500ms idle checks; coalesce consecutive `Move` events and skip unchanged `set_cursor` calls; reuse `ed.wrap_cache` in mouse hit-testing and wheel scroll; precompute normalized paths and `is_image` in `tree_refresh` and avoid `lower_ascii` allocations in `cmp_entry_name`; cache visible search matches with a single sorted cursor; switch `undo_stack` to `std.VecDeque`; bind `let b: [u8] = s` once before tight byte loops; build release binaries with `--lto thin --opt 3`.

## Reference

- Blood lang https://blood-lang.org/
- My local nvim config.
