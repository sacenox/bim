<p align="center">
  <img src="assets/logo.png" alt="Rim" width="480" />
</p>

# Rim

Standalone Vim/Neovim-inspired native GPU code editor written in Rust (`wgpu`, `winit`, `cosmic-text`, and `tree-sitter`), built for fast huge-file editing (4 GiB+), native media and video viewing, and first-class ACP (Agent Client Protocol v1) support.

## Status

`main` is undergoing a clean-room Rust rewrite. The prior Blood prototype is archived on branch [`archive/blood-bim`](https://github.com/sacenox/rim/tree/archive/blood-bim) and tag [`blood-final`](https://github.com/sacenox/rim/tree/blood-final).

## Features

- Modal Vim editing (Normal, Insert, Visual, Visual-Line, Command, Search) backed by a disk-streamed chunked text engine (no `mmap`) for 4 GiB+ files, with word-boundary soft wrap, hybrid relative/absolute line numbers, smart-case search, git gutter signs, and atomic saves with no swap or backup files.
- Workspace tabs, flat side-by-side vertical splits, an Nvimtree-style file sidebar, a `nucleo`-powered fuzzy picker (files, live grep, open buffers), and directory commands (`:cd`, `:tcd`, `:lcd`, `:pwd`, `:Ex`) with cmdline path completion.
- Incremental `tree-sitter` syntax highlighting and a live GitHub-Flavored Markdown preview split (`<leader>P`) with tables, fenced code blocks, and local inline images.
- Native still and animated image viewing (PNG, JPEG, WebP, GIF, BMP, SVG) and hardware-accelerated GPU video playback (FFmpeg decode with planar YUV `wgpu` rendering and audio sync) inside regular editor splits.
- Two-speed ACP v1 integration: fast inline AI completions and anchored visual edits with per-hunk review (`<leader>a`), plus a full right-side Agent split (`<leader>A` / `:agent`) with buffer-first file I/O, PTY terminals, and non-modal permissions.
- Live side-by-side Settings split (`<leader>,` / `:config`) backed by `~/.config/rim/config.toml` for themes (8 built-in palettes, defaulting to `Rust`), fonts, leader key, and ACP agent profiles.

## Scope

Rim intentionally omits LSP clients, completion popups, Vim macros, named registers, marks, Visual-Block/Replace modes, nested horizontal splits, swap/backup files, and Vimscript/Lua plugins.

## Keybinds

Leader defaults to `Space`:

| Keybind | Action |
| --- | --- |
| `<leader>e` | Toggle file tree sidebar |
| `<leader>o` | Fuzzy find files |
| `<leader>g` | Live grep across workspace |
| `<leader>f` | Live grep word under cursor |
| `<leader>b` | Switch open buffers |
| `<leader>s` / `<leader>S` | Save / save all |
| `<leader>q` / `<leader>Q` | Quit all / close split, tab, or buffer |
| `<leader>h` | Clear search highlight |
| `<leader>P` | Toggle live Markdown preview split |
| `<leader>a` | Inline AI completion (Normal) or edit prompt (Visual); review hunks with `y`/`n`/`Y`/`N`/`]c`/`[c`/`r` |
| `<leader>A` | Toggle ACP Agent split (attaches selection in Visual) |
| `<leader>t` + `n`/`c`/`o`/`l`/`h`/`1`-`9` | New tab, close, close others, next, prev, jump 1-9 |
| `<leader>,` | Toggle Settings split pane |

Splits and tabs: `Ctrl-w` + `v`/`h`/`l`/`w`/`q`/`=` manage vertical splits; `gt`/`gT`, `(Ctrl|Cmd)+Tab`, `(Ctrl|Cmd)+Shift+T`/`W`, and `Alt+1`-`9` navigate and manage tabs.

Ex commands: `:e[!]`, `:w` / `:W`, `:q[!]`, `:wq[!]`, `:qa[!]`, `:vsp`, `:cd`, `:tcd`, `:lcd`, `:pwd`, `:Ex`, `:tabnew`, `:tabclose[!]`, `:tabnext`, `:tabprev`, `:tabonly[!]`, `:tabfirst`, `:tablast`, `:config`, `:agent [new|close]`, and `:noh`.
