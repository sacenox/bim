<p align="center">
  <img src="assets/logo.png" alt="Bim" width="320" />
</p>

# Bim

A native GUI Vim-like editor written in [Blood](https://blood-lang.org/), built for speed, low memory usage, and calm minimal chrome.

![Bim screenshot](docs/screenshot.png)

## Features

- **Modal editing**: Normal, Insert, Visual, Visual-Line, Command, and Search modes with undo/redo, counts, motions, text operators, vertical splits, mouse selection, and system clipboard support.
- **File tree sidebar**: Nvimtree-style workspace tree showing dotfiles, optional `.gitignore` filtering, live git status dots, and inline file create/rename/delete prompts.
- **Image viewer**: Opens PNG, JPEG, WebP, animated GIF, BMP, and SVG files directly inside editor splits with zoom controls.
- **Fuzzy picker**: Instant file finder, live grep across the workspace, grep for the word under cursor, and open buffer switching.
- **Readable defaults**: Word-boundary soft wrap with visual-line `j`/`k` motion, relative + absolute line numbers, 2-space soft tabs, smart-case literal search, syntax highlighting, git gutter signs, live disk auto-reload, and no swap/backup files.
- **Themes & fonts**: Defaults to the `Blood` theme paired with bundled `OpenMono Kinky` fonts, with a Settings overlay (`:config` or the statusbar gear icon) to switch between `Blood`, `Jellybeans`, `Slate`, `Paper`, and `Bone`, adjust font size, and change the leader key (`~/.config/bim/config.toml`).

## Keybinds

Leader defaults to `Space`:

| Keybind | Action |
| --- | --- |
| `<leader>e` | Toggle file tree |
| `<leader>o` | Find files |
| `<leader>g` | Live grep |
| `<leader>f` | Grep word under cursor |
| `<leader>b` | Open buffers |
| `<leader>s` / `<leader>S` | Save / save all |
| `<leader>q` / `<leader>Q` | Quit all / close split or buffer |
| `<leader>h` | Clear search highlight |

Ex commands: `:e`, `:w` / `:W`, `:q` / `:Q`, `:wq`, `:qa` / `:qall` (with `!`), `:vsp`, and `:config`.

## Build & Run

Requires the [Blood](https://blood-lang.org/) toolchain.

```sh
blood build bim.main -o ./bim
./bim
```

Open specific files, a vertical split, or jump to a line:

```sh
./bim +12 src/main.blood
./bim src/config.blood assets/icon.png
```

Install bundled fonts (`OpenMono Kinky` and `Figtree`) so `bim` finds them from any directory:

```sh
mkdir -p ~/.local/share/bim/fonts
cp assets/fonts/*.ttf ~/.local/share/bim/fonts/
```

Run the test suite:

```sh
blood test
```
