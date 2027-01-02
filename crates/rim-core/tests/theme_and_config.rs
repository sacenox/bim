use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use rim_core::config::{
    AcpAgentConfig, AcpPermissionMode, Config, FONT_SIZE_MAX, FONT_SIZE_MIN, LeaderKey,
    SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN, TAB_WIDTH_MAX, TAB_WIDTH_MIN, acp_agent_command_preview,
    acp_format_args, acp_parse_args, config_path_with_env, load_config_from, parse_config,
    save_config_to, serialize_config,
};
use rim_core::settings::{
    AcpConfigRow, AcpEditField, ConfigMode, ConfigRow, ConfigTab, FontFamilyInfo,
    config_rows_for_theme,
};
use rim_core::theme::{
    APP_DEFAULT_CHROME_FONT, APP_DEFAULT_CODE_FONT, AccentPref, FontPref, FontTarget,
    SMUI_DARK_ACCENTS, SMUI_LIGHT_ACCENTS, SyntaxRole, THEME_COUNT, Theme, ThemeId, hex_color_str,
    theme_active_accent_index, theme_active_accent_label,
};
use rim_core::{Editor, Key, Mods, Msg, handle_key};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rim_core_test_{prefix}_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn all_eight_themes_tokens_presets_and_syntax_roles() {
    assert_eq!(ThemeId::ALL.len(), THEME_COUNT);
    assert_eq!(ThemeId::default(), ThemeId::Rust);

    let rust = Theme::for_id(ThemeId::Rust);
    assert!(!rust.is_light);
    assert_eq!(rust.radius, 4.0);
    assert_eq!(rust.bg.to_hex_u32(), 0x131110);
    assert_eq!(rust.accent.to_hex_u32(), 0xd96b38);
    assert_eq!(rust.fg.to_hex_u32(), 0xe7dfd5);
    assert_eq!(hex_color_str(rust.accent_hex), "#d96b38");
    assert_eq!(
        ThemeId::Rust.default_fonts(),
        (APP_DEFAULT_CODE_FONT, APP_DEFAULT_CHROME_FONT)
    );

    assert_eq!(
        ThemeId::Blood.prescribed_fonts(),
        Some(("OpenMono Kinky", "OpenMono Kinky"))
    );
    assert_eq!(
        ThemeId::SmuiDark.prescribed_fonts(),
        Some(("JetBrainsMono Nerd Font", "JetBrainsMono Nerd Font"))
    );
    assert_eq!(Theme::for_id(ThemeId::SmuiDark).radius, 0.0);
    assert_eq!(Theme::for_id(ThemeId::SmuiLight).radius, 0.0);
    assert!(Theme::for_id(ThemeId::Paper).is_light);
    assert!(Theme::for_id(ThemeId::Bone).is_light);
    assert!(Theme::for_id(ThemeId::SmuiLight).is_light);

    assert_eq!(SMUI_DARK_ACCENTS.len(), 9);
    assert_eq!(SMUI_LIGHT_ACCENTS.len(), 9);
    assert_eq!(ThemeId::SmuiDark.accent_presets().len(), 9);
    assert_eq!(ThemeId::SmuiLight.accent_presets().len(), 9);
    assert!(ThemeId::Rust.accent_presets().is_empty());

    let smui_green = Theme::for_config(ThemeId::SmuiDark, &AccentPref::Preset("green".to_owned()));
    assert_eq!(smui_green.accent.to_hex_u32(), 0xa3be8c);
    assert_eq!(smui_green.cursor.to_hex_u32(), 0xa3be8c);
    assert_eq!(smui_green.mode_normal.to_hex_u32(), 0xa3be8c);
    assert_eq!(
        theme_active_accent_index(ThemeId::SmuiDark, &AccentPref::Preset("green".to_owned())),
        4
    );
    assert_eq!(
        theme_active_accent_label(ThemeId::SmuiDark, &AccentPref::Preset("green".to_owned())),
        "Green"
    );

    for &id in &ThemeId::ALL {
        assert_eq!(ThemeId::from_name(id.as_name()), id);
        let t = Theme::for_id(id);
        for &role in &SyntaxRole::ALL {
            let c = t.syntax_color(role);
            assert!(c.a > 0.0);
        }
    }
    assert_eq!(ThemeId::from_name("smui"), ThemeId::SmuiDark);
    assert_eq!(ThemeId::from_name("unknown-theme"), ThemeId::Rust);
    assert_eq!(ThemeId::Rust.step(1), ThemeId::Blood);
    assert_eq!(ThemeId::Rust.step(-1), ThemeId::Bone);
}

#[test]
fn config_toml_roundtrip_clamping_and_atomic_save() {
    let dir = temp_dir("cfg_rt");
    let cfg_file = dir.join("nested").join("config.toml");

    let cfg = Config {
        theme: ThemeId::SmuiDark,
        accent: AccentPref::Preset("green".to_owned()),
        code_font: FontPref::Custom("Iosevka".to_owned()),
        chrome_font: FontPref::Custom("Inter".to_owned()),
        code_font_size: 16,
        chrome_font_size: 13,
        leader_key: LeaderKey::Char('-'),
        respect_gitignore: false,
        relative_line_numbers: false,
        soft_wrap: false,
        tab_width: 4,
        sidebar_width: 300,
        acp_default: "claude".to_owned(),
        acp_inline: "fast".to_owned(),
        acp_permission_mode: AcpPermissionMode::AutoRead,
        acp_agents: vec![
            AcpAgentConfig {
                id: "claude".to_owned(),
                name: "Claude Code".to_owned(),
                command: "claude".to_owned(),
                args: vec!["--flag".to_owned(), "hello world".to_owned()],
                env: vec!["FOO=bar".to_owned()],
            },
            AcpAgentConfig {
                id: "fast".to_owned(),
                name: "Fast".to_owned(),
                command: "agy".to_owned(),
                args: vec!["acp".to_owned()],
                env: Vec::new(),
            },
        ],
    };

    save_config_to(&cfg_file, &cfg).unwrap();
    let loaded = load_config_from(&cfg_file);
    assert_eq!(loaded, cfg);
    assert_eq!(loaded.effective_code_font(), "Iosevka");
    assert_eq!(loaded.effective_chrome_font(), "Inter");
    assert_eq!(loaded.resolve_acp_agent("").unwrap().id, "claude");
    assert_eq!(loaded.resolve_acp_inline_agent().unwrap().id, "fast");

    let clamped = parse_config(
        "code_font_size = 4\nchrome_font_size = 99\ntab_width = 0\nsidebar_width = 999\n",
    );
    assert_eq!(clamped.code_font_size, FONT_SIZE_MIN);
    assert_eq!(clamped.chrome_font_size, FONT_SIZE_MAX);
    assert_eq!(clamped.tab_width, TAB_WIDTH_MIN);
    assert_eq!(clamped.sidebar_width, SIDEBAR_WIDTH_MAX);

    let clamped2 = parse_config("tab_width = 99\nsidebar_width = 50\n");
    assert_eq!(clamped2.tab_width, TAB_WIDTH_MAX);
    assert_eq!(clamped2.sidebar_width, SIDEBAR_WIDTH_MIN);

    assert_eq!(
        config_path_with_env(Some("/xdg"), Some("/home/u")),
        PathBuf::from("/xdg/rim/config.toml")
    );
    assert_eq!(
        config_path_with_env(None, Some("/home/u")),
        PathBuf::from("/home/u/.config/rim/config.toml")
    );
    assert_eq!(config_path_with_env(None, None), PathBuf::from("rim.toml"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_font_size_migration_and_explicit_acp_empty_agents() {
    let legacy = parse_config("font_size = 18\n");
    assert_eq!(legacy.code_font_size, 18);
    assert_eq!(legacy.chrome_font_size, 17);

    let legacy_lo = parse_config("font_size = 4\n");
    assert_eq!(legacy_lo.code_font_size, FONT_SIZE_MIN);
    assert_eq!(legacy_lo.chrome_font_size, FONT_SIZE_MIN);

    let legacy_hi = parse_config("font_size = 99\n");
    assert_eq!(legacy_hi.code_font_size, FONT_SIZE_MAX);
    assert_eq!(legacy_hi.chrome_font_size, FONT_SIZE_MAX - 1);

    let override_code = parse_config("font_size = 18\ncode_font_size = 20\n");
    assert_eq!(override_code.code_font_size, 20);
    assert_eq!(override_code.chrome_font_size, 17);

    let override_both = parse_config("font_size = 18\ncode_font_size = 16\nchrome_font_size = 12\n");
    assert_eq!(override_both.code_font_size, 16);
    assert_eq!(override_both.chrome_font_size, 12);

    let no_acp = parse_config("theme = \"blood\"\ncode_font_size = 16\n");
    assert_eq!(no_acp.theme, ThemeId::Blood);
    assert_eq!(no_acp.acp_default, "agy");
    assert_eq!(no_acp.acp_agents.len(), 1);
    assert_eq!(no_acp.acp_agents[0].command, "agy");
    assert_eq!(no_acp.acp_agents[0].args, vec!["acp"]);

    let empty_cfg = Config {
        acp_default: String::new(),
        acp_agents: Vec::new(),
        ..Config::default()
    };
    let raw_empty = serialize_config(&empty_cfg);
    assert!(raw_empty.contains("agents = []"));
    let reparsed = parse_config(&raw_empty);
    assert!(reparsed.acp_agents.is_empty());

    let aliased = parse_config("[acp]\ndefault = \"custom\"\ninline = \"fast\"\npermission_mode = \"allow-all\"\n");
    assert_eq!(aliased.acp_default, "custom");
    assert_eq!(aliased.acp_inline, "fast");
    assert_eq!(aliased.acp_permission_mode, AcpPermissionMode::AllowAll);

    let args = vec![
        "acp".to_owned(),
        "--dir".to_owned(),
        "my path/with \"quotes\"".to_owned(),
    ];
    let formatted = acp_format_args(&args);
    assert_eq!(acp_parse_args(&formatted), args);
    assert_eq!(
        acp_agent_command_preview(&AcpAgentConfig {
            id: "a".to_owned(),
            name: "A".to_owned(),
            command: "agy".to_owned(),
            args: vec!["acp".to_owned()],
            env: Vec::new(),
        }),
        "agy acp"
    );
}

#[test]
fn settings_state_machine_general_fonts_leader_and_acp_zero_profiles() {
    let dir = temp_dir("settings");
    let cfg_path = dir.join("config.toml");

    let mut ed = Editor::new(&dir, Config::default());
    ed.config_path_override = Some(cfg_path.clone());
    ed.settings.available_fonts = vec![
        FontFamilyInfo {
            name: "JetBrains Mono".to_owned(),
            is_mono: true,
        },
        FontFamilyInfo {
            name: "Iosevka".to_owned(),
            is_mono: true,
        },
        FontFamilyInfo {
            name: "Figtree".to_owned(),
            is_mono: false,
        },
    ];

    ed.open_settings(Some(ConfigTab::General));
    assert!(ed.active_is_settings());
    assert_eq!(ed.mode_label(), "SETTINGS");

    assert!(!config_rows_for_theme(ThemeId::Rust).contains(&ConfigRow::Accent));
    assert!(config_rows_for_theme(ThemeId::SmuiDark).contains(&ConfigRow::Accent));

    ed.apply_ui_msg(Msg::ConfigSetTheme {
        theme: ThemeId::SmuiDark,
    });
    assert_eq!(ed.config.theme, ThemeId::SmuiDark);
    ed.apply_ui_msg(Msg::ConfigSetAccent { idx: 4 });
    assert_eq!(ed.config.accent, AccentPref::Preset("green".to_owned()));

    ed.apply_ui_msg(Msg::ConfigOpenFontPicker {
        target: FontTarget::Code,
    });
    assert_eq!(
        ed.settings.mode,
        ConfigMode::PickFont {
            target: FontTarget::Code
        }
    );
    assert!(ed.settings.font_picker.mono_only);
    handle_key(&mut ed, Key::Char('I'), Mods::NONE, None);
    handle_key(&mut ed, Key::Char('o'), Mods::NONE, None);
    handle_key(&mut ed, Key::Enter, Mods::NONE, None);
    assert_eq!(ed.config.code_font, FontPref::Custom("Iosevka".to_owned()));
    assert_eq!(ed.settings.mode, ConfigMode::Browse);

    ed.apply_ui_msg(Msg::ConfigStartLeaderCapture);
    assert_eq!(ed.settings.mode, ConfigMode::CaptureLeader);
    handle_key(&mut ed, Key::Enter, Mods::NONE, None);
    assert_eq!(ed.settings.mode, ConfigMode::CaptureLeader);
    handle_key(&mut ed, Key::Char(','), Mods::NONE, None);
    assert_eq!(ed.config.leader_key, LeaderKey::Char(','));
    assert_eq!(ed.settings.mode, ConfigMode::Browse);

    handle_key(&mut ed, Key::Tab, Mods::NONE, None);
    assert_eq!(ed.settings.tab, ConfigTab::Acp);

    ed.apply_ui_msg(Msg::ConfigAcpStartEdit {
        field: AcpEditField::Env,
    });
    assert_eq!(
        ed.settings.mode,
        ConfigMode::EditAcpField {
            field: AcpEditField::Env
        }
    );
    for ch in "API_KEY=abc DEBUG=1".chars() {
        let k = if ch == ' ' {
            Key::Space
        } else {
            Key::Char(ch)
        };
        handle_key(&mut ed, k, Mods::NONE, None);
    }
    handle_key(&mut ed, Key::Enter, Mods::NONE, None);
    assert_eq!(ed.config.acp_agents[0].env, vec!["API_KEY=abc", "DEBUG=1"]);

    handle_key(&mut ed, Key::Char('x'), Mods::NONE, None);
    assert!(ed.config.acp_agents.is_empty());
    assert_eq!(ed.settings.acp_row, AcpConfigRow::Profiles);

    handle_key(&mut ed, Key::Char('j'), Mods::NONE, None);
    assert_eq!(ed.settings.acp_row, AcpConfigRow::Profiles);
    handle_key(&mut ed, Key::Char('k'), Mods::NONE, None);
    assert_eq!(ed.settings.acp_row, AcpConfigRow::Profiles);

    handle_key(&mut ed, Key::Enter, Mods::NONE, None);
    assert_eq!(ed.config.acp_agents.len(), 1);
    assert_eq!(ed.settings.acp_row, AcpConfigRow::Name);

    let persisted = load_config_from(&cfg_path);
    assert_eq!(persisted.theme, ThemeId::SmuiDark);
    assert_eq!(persisted.leader_key, LeaderKey::Char(','));
    assert_eq!(persisted.acp_agents.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}
