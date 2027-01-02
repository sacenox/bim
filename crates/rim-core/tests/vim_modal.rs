use rim_core::config::Config;
use rim_core::rim_text::Pos;
use rim_core::{Editor, Key, Mode, Mods, RegisterKind, handle_key};

fn type_str(ed: &mut Editor, s: &str) {
    for ch in s.chars() {
        let key = match ch {
            ' ' => Key::Space,
            '\n' => Key::Enter,
            '\t' => Key::Tab,
            _ => Key::Char(ch),
        };
        handle_key(ed, key, Mods::NONE, None);
    }
}

fn active_text(ed: &Editor) -> String {
    ed.active_buffer()
        .unwrap()
        .to_text_cached()
        .trim_end_matches('\n')
        .to_owned()
}

fn active_cursor(ed: &Editor) -> Pos {
    ed.active_split().unwrap().cursor
}

#[test]
fn vim_normal_insert_visual_operators_undo_redo_and_dot_repeat() {
    let mut ed = Editor::new(".", Config::default());
    type_str(&mut ed, "ihello world\nsecond line");
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);
    assert_eq!(ed.mode, Mode::Normal);
    assert_eq!(active_text(&ed), "hello world\nsecond line");

    type_str(&mut ed, "ggx");
    assert_eq!(active_text(&ed), "ello world\nsecond line");
    type_str(&mut ed, ".");
    assert_eq!(active_text(&ed), "llo world\nsecond line");

    type_str(&mut ed, "uu");
    assert_eq!(active_text(&ed), "hello world\nsecond line");
    handle_key(&mut ed, Key::Char('r'), Mods::CTRL, None);
    assert_eq!(active_text(&ed), "ello world\nsecond line");
    type_str(&mut ed, "u");
    assert_eq!(active_text(&ed), "hello world\nsecond line");

    type_str(&mut ed, "yyjp");
    assert_eq!(ed.yank_kind, RegisterKind::Linewise);
    assert_eq!(active_text(&ed), "hello world\nsecond line\nhello world");

    type_str(&mut ed, "dd");
    assert_eq!(active_text(&ed), "hello world\nsecond line");

    type_str(&mut ed, "gg>>");
    assert_eq!(active_text(&ed), "  hello world\nsecond line");
    type_str(&mut ed, "<<");
    assert_eq!(active_text(&ed), "hello world\nsecond line");

    type_str(&mut ed, "ggv4ly");
    assert_eq!(ed.yank_text, "hello");
    assert_eq!(ed.yank_kind, RegisterKind::Charwise);

    type_str(&mut ed, "Vjd");
    assert_eq!(active_text(&ed), "");
    type_str(&mut ed, "u");
    assert_eq!(active_text(&ed), "hello world\nsecond line");
}

#[test]
fn vim_motions_soft_wrap_big_words_find_brackets_and_paragraphs() {
    let mut ed = Editor::new(".", Config::default());
    ed.tabs[0].splits[0].last_cols = 12;
    ed.config.soft_wrap = true;
    type_str(
        &mut ed,
        "ihello world wrapping here\nfoo-bar baz_qux\n(a [b {c}])\n\npara two",
    );
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);

    type_str(&mut ed, "gg0");
    assert_eq!(active_cursor(&ed), Pos::new(0, 0));
    type_str(&mut ed, "j");
    assert_eq!(active_cursor(&ed).line, 0);
    assert!(active_cursor(&ed).col > 0);
    type_str(&mut ed, "k");
    assert_eq!(active_cursor(&ed), Pos::new(0, 0));

    type_str(&mut ed, "2G0W");
    assert_eq!(active_cursor(&ed), Pos::new(1, 8));
    type_str(&mut ed, "B");
    assert_eq!(active_cursor(&ed), Pos::new(1, 0));
    type_str(&mut ed, "E");
    assert_eq!(active_cursor(&ed), Pos::new(1, 6));

    type_str(&mut ed, "3G0%");
    assert_eq!(active_cursor(&ed), Pos::new(2, 10));
    type_str(&mut ed, "%");
    assert_eq!(active_cursor(&ed), Pos::new(2, 0));

    type_str(&mut ed, "fb");
    assert_eq!(active_cursor(&ed), Pos::new(2, 4));
    type_str(&mut ed, "t)");
    assert_eq!(active_cursor(&ed), Pos::new(2, 9));
    type_str(&mut ed, "F[");
    assert_eq!(active_cursor(&ed), Pos::new(2, 3));

    type_str(&mut ed, "gg}");
    assert_eq!(active_cursor(&ed).line, 3);
    type_str(&mut ed, "{");
    assert_eq!(active_cursor(&ed).line, 0);
}

#[test]
fn vim_text_objects_and_search_forward_backward() {
    let mut ed = Editor::new(".", Config::default());
    type_str(
        &mut ed,
        "ialpha \"hello world\" (one two) [arr] {blk} <tag> 'sq'\nalpha beta alpha",
    );
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);

    type_str(&mut ed, "gg0diw");
    assert!(active_text(&ed).starts_with(" \"hello world\""));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0f\"ldi\"");
    assert!(active_text(&ed).contains("\"\""));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0f(ldi(");
    assert!(active_text(&ed).contains("()"));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0f[lda[");
    assert!(!active_text(&ed).contains("[arr]"));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0f{ldi{");
    assert!(active_text(&ed).contains("{}"));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0f<ldi<");
    assert!(active_text(&ed).contains("<>"));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0f'ldi'");
    assert!(active_text(&ed).contains("''"));
    type_str(&mut ed, "u");

    type_str(&mut ed, "gg0*");
    assert_eq!(active_cursor(&ed), Pos::new(1, 0));
    type_str(&mut ed, "n");
    assert_eq!(active_cursor(&ed), Pos::new(1, 11));
    type_str(&mut ed, "N");
    assert_eq!(active_cursor(&ed), Pos::new(1, 0));

    type_str(&mut ed, "?beta\n");
    assert_eq!(active_cursor(&ed), Pos::new(1, 6));

    type_str(&mut ed, "gg0#");
    assert_eq!(active_cursor(&ed), Pos::new(1, 11));
}

#[test]
fn vim_ctrl_w_splits_and_registers_clipboard() {
    let mut ed = Editor::new(".", Config::default());
    type_str(&mut ed, "ifirst line");
    handle_key(&mut ed, Key::Escape, Mods::NONE, None);

    handle_key(&mut ed, Key::Char('w'), Mods::CTRL, None);
    handle_key(&mut ed, Key::Char('v'), Mods::NONE, None);
    assert_eq!(ed.splits().len(), 2);
    assert_eq!(ed.active_split_idx(), 1);

    handle_key(&mut ed, Key::Char('w'), Mods::CTRL, None);
    handle_key(&mut ed, Key::Char('h'), Mods::NONE, None);
    assert_eq!(ed.active_split_idx(), 0);

    ed.clipboard_text = Some("EXT".to_owned());
    type_str(&mut ed, "\"+p");
    assert!(active_text(&ed).contains("EXT"));

    handle_key(&mut ed, Key::Char('w'), Mods::CTRL, None);
    handle_key(&mut ed, Key::Char('q'), Mods::NONE, None);
    assert_eq!(ed.splits().len(), 1);
}
