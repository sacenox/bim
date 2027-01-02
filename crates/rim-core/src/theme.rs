pub const APP_DEFAULT_CODE_FONT: &str = "JetBrains Mono";
pub const APP_DEFAULT_CHROME_FONT: &str = "Figtree";

pub const THEME_COUNT: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn from_rgb(hex: u32, a: f32) -> Self {
        let r = ((hex >> 16) & 0xff) as f32 / 255.0;
        let g = ((hex >> 8) & 0xff) as f32 / 255.0;
        let b = (hex & 0xff) as f32 / 255.0;
        Self { r, g, b, a }
    }

    pub const fn from_hex(hex: u32) -> Self {
        Self::from_rgb(hex, 1.0)
    }

    pub fn to_hex_u32(self) -> u32 {
        let r = (self.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (self.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (self.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        (r << 16) | (g << 8) | b
    }
}

pub fn hex_color_str(hex: u32) -> String {
    format!("#{:06x}", hex & 0x00ff_ffff)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeId {
    #[default]
    Rust,
    Blood,
    SmuiDark,
    SmuiLight,
    Jellybeans,
    Slate,
    Paper,
    Bone,
}

impl ThemeId {
    pub const ALL: [Self; THEME_COUNT] = [
        Self::Rust,
        Self::Blood,
        Self::SmuiDark,
        Self::SmuiLight,
        Self::Jellybeans,
        Self::Slate,
        Self::Paper,
        Self::Bone,
    ];

    pub const fn at(idx: usize) -> Self {
        if idx < Self::ALL.len() {
            Self::ALL[idx]
        } else {
            Self::Rust
        }
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Rust => 0,
            Self::Blood => 1,
            Self::SmuiDark => 2,
            Self::SmuiLight => 3,
            Self::Jellybeans => 4,
            Self::Slate => 5,
            Self::Paper => 6,
            Self::Bone => 7,
        }
    }

    pub const fn as_name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Blood => "blood",
            Self::SmuiDark => "smui-dark",
            Self::SmuiLight => "smui-light",
            Self::Jellybeans => "jellybeans",
            Self::Slate => "slate",
            Self::Paper => "paper",
            Self::Bone => "bone",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Blood => "Blood",
            Self::SmuiDark => "SMUI Dark",
            Self::SmuiLight => "SMUI Light",
            Self::Jellybeans => "Jellybeans",
            Self::Slate => "Slate",
            Self::Paper => "Paper",
            Self::Bone => "Bone",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" => Self::Rust,
            "blood" => Self::Blood,
            "smui-dark" | "smui" => Self::SmuiDark,
            "smui-light" => Self::SmuiLight,
            "jellybeans" => Self::Jellybeans,
            "slate" => Self::Slate,
            "paper" => Self::Paper,
            "bone" => Self::Bone,
            _ => Self::Rust,
        }
    }

    pub const fn step(self, delta: isize) -> Self {
        let n = THEME_COUNT as isize;
        let next = ((self.index() as isize + delta) % n + n) % n;
        Self::at(next as usize)
    }

    pub const fn prescribed_fonts(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Blood => Some(("OpenMono Kinky", "OpenMono Kinky")),
            Self::SmuiDark | Self::SmuiLight => {
                Some(("JetBrainsMono Nerd Font", "JetBrainsMono Nerd Font"))
            }
            Self::Rust | Self::Jellybeans | Self::Slate | Self::Paper | Self::Bone => None,
        }
    }

    pub const fn default_fonts(self) -> (&'static str, &'static str) {
        match self.prescribed_fonts() {
            Some(pair) => pair,
            None => (APP_DEFAULT_CODE_FONT, APP_DEFAULT_CHROME_FONT),
        }
    }

    pub const fn has_accent_presets(self) -> bool {
        matches!(self, Self::SmuiDark | Self::SmuiLight)
    }

    pub fn accent_presets(self) -> &'static [AccentPreset] {
        match self {
            Self::SmuiDark => &SMUI_DARK_ACCENTS,
            Self::SmuiLight => &SMUI_LIGHT_ACCENTS,
            _ => &[],
        }
    }

    pub const fn summary_note(self) -> &'static str {
        match self {
            Self::Blood => "Theme defaults: OpenMono Kinky",
            Self::SmuiDark | Self::SmuiLight => {
                "Theme defaults: JetBrainsMono · Sharp corners · 9 accents"
            }
            _ => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub color: u32,
    pub fg: u32,
}

pub const SMUI_DARK_ACCENTS: [AccentPreset; 9] = [
    AccentPreset {
        id: "frost-2",
        label: "Frost",
        color: 0x88c0d0,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "frost-1",
        label: "Teal",
        color: 0x8fbcbb,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "frost-3",
        label: "Steel",
        color: 0x81a1c1,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "frost-4",
        label: "Cobalt",
        color: 0x5e81ac,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "green",
        label: "Green",
        color: 0xa3be8c,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "yellow",
        label: "Yellow",
        color: 0xebcb8b,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "orange",
        label: "Orange",
        color: 0xd08770,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "red",
        label: "Red",
        color: 0xd4737c,
        fg: 0x1a1e24,
    },
    AccentPreset {
        id: "purple",
        label: "Purple",
        color: 0xb48ead,
        fg: 0x1a1e24,
    },
];

pub const SMUI_LIGHT_ACCENTS: [AccentPreset; 9] = [
    AccentPreset {
        id: "frost-2",
        label: "Frost",
        color: 0x4c6d94,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "frost-1",
        label: "Teal",
        color: 0x478c89,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "frost-3",
        label: "Steel",
        color: 0x4c6d8e,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "frost-4",
        label: "Cobalt",
        color: 0x456487,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "green",
        label: "Green",
        color: 0x558040,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "yellow",
        label: "Yellow",
        color: 0xa57e1d,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "orange",
        label: "Orange",
        color: 0xbe5637,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "red",
        label: "Red",
        color: 0xbe3744,
        fg: 0xeceff4,
    },
    AccentPreset {
        id: "purple",
        label: "Purple",
        color: 0x8d5283,
        fg: 0xeceff4,
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AccentPref {
    #[default]
    ThemeDefault,
    Preset(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FontPref {
    #[default]
    ThemeDefault,
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontTarget {
    Code,
    Chrome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxRole {
    Plain,
    Keyword,
    StringLit,
    Comment,
    Number,
    Type,
    Function,
    Constant,
    Operator,
    Punctuation,
    Heading,
    Emphasis,
    Strong,
    Link,
    Code,
    Addition,
    Deletion,
    Info,
}

impl SyntaxRole {
    pub const ALL: [Self; 18] = [
        Self::Plain,
        Self::Keyword,
        Self::StringLit,
        Self::Comment,
        Self::Number,
        Self::Type,
        Self::Function,
        Self::Constant,
        Self::Operator,
        Self::Punctuation,
        Self::Heading,
        Self::Emphasis,
        Self::Strong,
        Self::Link,
        Self::Code,
        Self::Addition,
        Self::Deletion,
        Self::Info,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub id: ThemeId,
    pub is_light: bool,
    pub radius: f32,
    pub fg_hex: u32,
    pub muted_hex: u32,
    pub faint_hex: u32,
    pub accent_hex: u32,
    pub bg: Rgba,
    pub surface: Rgba,
    pub raised: Rgba,
    pub fg: Rgba,
    pub muted: Rgba,
    pub faint: Rgba,
    pub line: Rgba,
    pub accent: Rgba,
    pub accent_fg: Rgba,
    pub danger: Rgba,
    pub scrim: Rgba,
    pub selection: Rgba,
    pub current_line: Rgba,
    pub cursor: Rgba,
    pub cursor_fg: Rgba,
    pub search_bg: Rgba,
    pub search_fg: Rgba,
    pub git_add: Rgba,
    pub git_mod: Rgba,
    pub git_del: Rgba,
    pub diff_add_bg: Rgba,
    pub diff_del_bg: Rgba,
    pub mode_normal: Rgba,
    pub mode_insert: Rgba,
    pub mode_visual: Rgba,
    pub mode_cmd: Rgba,
    pub syn_keyword: Rgba,
    pub syn_string: Rgba,
    pub syn_comment: Rgba,
    pub syn_number: Rgba,
    pub syn_type: Rgba,
    pub syn_function: Rgba,
    pub syn_constant: Rgba,
    pub syn_operator: Rgba,
    pub syn_punctuation: Rgba,
    pub syn_heading: Rgba,
    pub syn_code: Rgba,
    pub syn_link: Rgba,
}

const fn rgb(hex: u32) -> Rgba {
    Rgba::from_hex(hex)
}

const fn rgba(hex: u32, a: f32) -> Rgba {
    Rgba::from_rgb(hex, a)
}

pub fn theme_active_accent_index(id: ThemeId, pref: &AccentPref) -> usize {
    let presets = id.accent_presets();
    if presets.is_empty() {
        return 0;
    }
    if let AccentPref::Preset(name) = pref
        && let Some(idx) = presets.iter().position(|p| p.id == name)
    {
        return idx;
    }
    0
}

pub fn theme_active_accent_label(id: ThemeId, pref: &AccentPref) -> &'static str {
    let presets = id.accent_presets();
    if presets.is_empty() {
        return "";
    }
    presets[theme_active_accent_index(id, pref)].label
}

impl Theme {
    pub const fn for_id(id: ThemeId) -> Self {
        match id {
            ThemeId::Rust => Self {
                id: ThemeId::Rust,
                is_light: false,
                radius: 4.0,
                fg_hex: 0xe7dfd5,
                muted_hex: 0x978c81,
                faint_hex: 0x645b53,
                accent_hex: 0xd96b38,
                bg: rgb(0x131110),
                surface: rgb(0x1a1715),
                raised: rgb(0x24201d),
                fg: rgb(0xe7dfd5),
                muted: rgb(0x978c81),
                faint: rgb(0x645b53),
                line: rgb(0x2f2a26),
                accent: rgb(0xd96b38),
                accent_fg: rgb(0x131110),
                danger: rgb(0xe05252),
                scrim: rgba(0x0a0908, 0.56),
                selection: rgb(0x3b261c),
                current_line: rgb(0x1c1816),
                cursor: rgb(0xd96b38),
                cursor_fg: rgb(0x131110),
                search_bg: rgb(0xe0a958),
                search_fg: rgb(0x131110),
                git_add: rgb(0x82a874),
                git_mod: rgb(0xdca35c),
                git_del: rgb(0xd9574e),
                diff_add_bg: rgb(0x182217),
                diff_del_bg: rgb(0x291615),
                mode_normal: rgb(0xd96b38),
                mode_insert: rgb(0x82a874),
                mode_visual: rgb(0xc78db4),
                mode_cmd: rgb(0xe0a958),
                syn_keyword: rgb(0xd96b38),
                syn_string: rgb(0x94b37e),
                syn_comment: rgb(0x766c63),
                syn_number: rgb(0xe08d63),
                syn_type: rgb(0xe0b26b),
                syn_function: rgb(0xf0cf99),
                syn_constant: rgb(0xc994b8),
                syn_operator: rgb(0xb8a391),
                syn_punctuation: rgb(0x978c81),
                syn_heading: rgb(0xe0844f),
                syn_code: rgb(0x94b37e),
                syn_link: rgb(0x7fa9c4),
            },
            ThemeId::Blood => Self {
                id: ThemeId::Blood,
                is_light: false,
                radius: 4.0,
                fg_hex: 0xe3e1dd,
                muted_hex: 0x787570,
                faint_hex: 0x5c5a57,
                accent_hex: 0xdc1f3a,
                bg: rgb(0x0a0a0a),
                surface: rgb(0x111111),
                raised: rgb(0x1b1a19),
                fg: rgb(0xe3e1dd),
                muted: rgb(0x8a8782),
                faint: rgb(0x5c5a57),
                line: rgb(0x262422),
                accent: rgb(0xdc1f3a),
                accent_fg: rgb(0x0a0a0a),
                danger: rgb(0xff4258),
                scrim: rgba(0x000000, 0.62),
                selection: rgb(0x3d161f),
                current_line: rgb(0x131212),
                cursor: rgb(0xdc1f3a),
                cursor_fg: rgb(0x0a0a0a),
                search_bg: rgb(0x4d3a1b),
                search_fg: rgb(0xe3e1dd),
                git_add: rgb(0x7ea676),
                git_mod: rgb(0xd1bc8c),
                git_del: rgb(0xdc1f3a),
                diff_add_bg: rgb(0x131d14),
                diff_del_bg: rgb(0x211014),
                mode_normal: rgb(0xdc1f3a),
                mode_insert: rgb(0xd1bc8c),
                mode_visual: rgb(0xe85d72),
                mode_cmd: rgb(0xf2f0ec),
                syn_keyword: rgb(0xdc1f3a),
                syn_string: rgb(0xd1bc8c),
                syn_comment: rgb(0x686868),
                syn_number: rgb(0xd1bc8c),
                syn_type: rgb(0xa8a195),
                syn_function: rgb(0xf7f5f0),
                syn_constant: rgb(0xe85d72),
                syn_operator: rgb(0xa8a195),
                syn_punctuation: rgb(0x787570),
                syn_heading: rgb(0xdc1f3a),
                syn_code: rgb(0xd1bc8c),
                syn_link: rgb(0xff4258),
            },
            ThemeId::SmuiDark => Self {
                id: ThemeId::SmuiDark,
                is_light: false,
                radius: 0.0,
                fg_hex: 0xd8dee9,
                muted_hex: 0x8e99a8,
                faint_hex: 0x5c6778,
                accent_hex: 0x88c0d0,
                bg: rgb(0x1a1e24),
                surface: rgb(0x21262e),
                raised: rgb(0x282e37),
                fg: rgb(0xd8dee9),
                muted: rgb(0x8e99a8),
                faint: rgb(0x5c6778),
                line: rgb(0x3b4252),
                accent: rgb(0x88c0d0),
                accent_fg: rgb(0x1a1e24),
                danger: rgb(0xd4737c),
                scrim: rgba(0x0d1014, 0.62),
                selection: rgb(0x2f3640),
                current_line: rgb(0x21262e),
                cursor: rgb(0x88c0d0),
                cursor_fg: rgb(0x1a1e24),
                search_bg: rgb(0xebcb8b),
                search_fg: rgb(0x1a1e24),
                git_add: rgb(0xa3be8c),
                git_mod: rgb(0xebcb8b),
                git_del: rgb(0xd4737c),
                diff_add_bg: rgb(0x222c27),
                diff_del_bg: rgb(0x2e2228),
                mode_normal: rgb(0x88c0d0),
                mode_insert: rgb(0xa3be8c),
                mode_visual: rgb(0xb48ead),
                mode_cmd: rgb(0xebcb8b),
                syn_keyword: rgb(0x81a1c1),
                syn_string: rgb(0xa3be8c),
                syn_comment: rgb(0x6c788b),
                syn_number: rgb(0xb48ead),
                syn_type: rgb(0x8fbcbb),
                syn_function: rgb(0x88c0d0),
                syn_constant: rgb(0xd08770),
                syn_operator: rgb(0x81a1c1),
                syn_punctuation: rgb(0x8e99a8),
                syn_heading: rgb(0x88c0d0),
                syn_code: rgb(0xa3be8c),
                syn_link: rgb(0x8fbcbb),
            },
            ThemeId::SmuiLight => Self {
                id: ThemeId::SmuiLight,
                is_light: true,
                radius: 0.0,
                fg_hex: 0x2e3440,
                muted_hex: 0x4c566a,
                faint_hex: 0x7b8599,
                accent_hex: 0x4c6d94,
                bg: rgb(0xeceff4),
                surface: rgb(0xe5e9f0),
                raised: rgb(0xd8dee9),
                fg: rgb(0x2e3440),
                muted: rgb(0x4c566a),
                faint: rgb(0x7b8599),
                line: rgb(0xc9cfda),
                accent: rgb(0x4c6d94),
                accent_fg: rgb(0xeceff4),
                danger: rgb(0xbe3744),
                scrim: rgba(0x2e3440, 0.25),
                selection: rgb(0xc9cfda),
                current_line: rgb(0xe5e9f0),
                cursor: rgb(0x4c6d94),
                cursor_fg: rgb(0xeceff4),
                search_bg: rgb(0xebcb8b),
                search_fg: rgb(0x2e3440),
                git_add: rgb(0x558040),
                git_mod: rgb(0xa57e1d),
                git_del: rgb(0xbe3744),
                diff_add_bg: rgb(0xdce6dc),
                diff_del_bg: rgb(0xecdce0),
                mode_normal: rgb(0x4c6d94),
                mode_insert: rgb(0x558040),
                mode_visual: rgb(0x8d5283),
                mode_cmd: rgb(0xa57e1d),
                syn_keyword: rgb(0x456487),
                syn_string: rgb(0x558040),
                syn_comment: rgb(0x6c778b),
                syn_number: rgb(0x8d5283),
                syn_type: rgb(0x478c89),
                syn_function: rgb(0x407a95),
                syn_constant: rgb(0xbe5637),
                syn_operator: rgb(0x4c6d8e),
                syn_punctuation: rgb(0x4c566a),
                syn_heading: rgb(0x4c6d94),
                syn_code: rgb(0x558040),
                syn_link: rgb(0x407a95),
            },
            ThemeId::Jellybeans => Self {
                id: ThemeId::Jellybeans,
                is_light: false,
                radius: 4.0,
                fg_hex: 0xe8e8d3,
                muted_hex: 0x888888,
                faint_hex: 0x605958,
                accent_hex: 0x8fbfdc,
                bg: rgb(0x151515),
                surface: rgb(0x1a1a1a),
                raised: rgb(0x242424),
                fg: rgb(0xe8e8d3),
                muted: rgb(0x888888),
                faint: rgb(0x605958),
                line: rgb(0x272727),
                accent: rgb(0x8fbfdc),
                accent_fg: rgb(0x151515),
                danger: rgb(0xcf6a4c),
                scrim: rgba(0x000000, 0.48),
                selection: rgb(0x343434),
                current_line: rgb(0x1d1d1d),
                cursor: rgb(0xe8e8d3),
                cursor_fg: rgb(0x151515),
                search_bg: rgb(0xf0a0c0),
                search_fg: rgb(0x151515),
                git_add: rgb(0x99ad6a),
                git_mod: rgb(0x8fbfdc),
                git_del: rgb(0xcf6a4c),
                diff_add_bg: rgb(0x1d231a),
                diff_del_bg: rgb(0x281a18),
                mode_normal: rgb(0x99ad6a),
                mode_insert: rgb(0x8fbfdc),
                mode_visual: rgb(0xc6b6ee),
                mode_cmd: rgb(0xffb964),
                syn_keyword: rgb(0x8197bf),
                syn_string: rgb(0x99ad6a),
                syn_comment: rgb(0x888888),
                syn_number: rgb(0xcf6a4c),
                syn_type: rgb(0xffb964),
                syn_function: rgb(0xfad07a),
                syn_constant: rgb(0xc6b6ee),
                syn_operator: rgb(0x8fbfdc),
                syn_punctuation: rgb(0xaaa59b),
                syn_heading: rgb(0xffb964),
                syn_code: rgb(0x99ad6a),
                syn_link: rgb(0x8fbfdc),
            },
            ThemeId::Slate => Self {
                id: ThemeId::Slate,
                is_light: false,
                radius: 4.0,
                fg_hex: 0xdce3ec,
                muted_hex: 0x7f8ea3,
                faint_hex: 0x4e5c70,
                accent_hex: 0x66b2ff,
                bg: rgb(0x12161c),
                surface: rgb(0x181e26),
                raised: rgb(0x212934),
                fg: rgb(0xdce3ec),
                muted: rgb(0x7f8ea3),
                faint: rgb(0x4e5c70),
                line: rgb(0x283240),
                accent: rgb(0x66b2ff),
                accent_fg: rgb(0x12161c),
                danger: rgb(0xe06c75),
                scrim: rgba(0x090c10, 0.52),
                selection: rgb(0x29384d),
                current_line: rgb(0x181f29),
                cursor: rgb(0x66b2ff),
                cursor_fg: rgb(0x12161c),
                search_bg: rgb(0xe5c07b),
                search_fg: rgb(0x12161c),
                git_add: rgb(0x68b382),
                git_mod: rgb(0xe0af68),
                git_del: rgb(0xe06c75),
                diff_add_bg: rgb(0x172521),
                diff_del_bg: rgb(0x271b22),
                mode_normal: rgb(0x66b2ff),
                mode_insert: rgb(0x68b382),
                mode_visual: rgb(0xb48ead),
                mode_cmd: rgb(0xe0af68),
                syn_keyword: rgb(0x7aa2f7),
                syn_string: rgb(0x88c08e),
                syn_comment: rgb(0x68778d),
                syn_number: rgb(0xd99166),
                syn_type: rgb(0x7dcfff),
                syn_function: rgb(0xe0af68),
                syn_constant: rgb(0xbb9af7),
                syn_operator: rgb(0x89ddff),
                syn_punctuation: rgb(0x94a3b8),
                syn_heading: rgb(0x7dcfff),
                syn_code: rgb(0x88c08e),
                syn_link: rgb(0x66b2ff),
            },
            ThemeId::Paper => Self {
                id: ThemeId::Paper,
                is_light: true,
                radius: 4.0,
                fg_hex: 0x24211d,
                muted_hex: 0x6b655c,
                faint_hex: 0x9c958a,
                accent_hex: 0x2d6699,
                bg: rgb(0xf4f1ea),
                surface: rgb(0xebe7de),
                raised: rgb(0xe1dcd0),
                fg: rgb(0x24211d),
                muted: rgb(0x6b655c),
                faint: rgb(0x9c958a),
                line: rgb(0xd6d0c4),
                accent: rgb(0x2d6699),
                accent_fg: rgb(0xf4f1ea),
                danger: rgb(0xb34232),
                scrim: rgba(0x24211d, 0.25),
                selection: rgb(0xd4dfe8),
                current_line: rgb(0xede9e0),
                cursor: rgb(0x24211d),
                cursor_fg: rgb(0xf4f1ea),
                search_bg: rgb(0xe8c77a),
                search_fg: rgb(0x24211d),
                git_add: rgb(0x3f7a4b),
                git_mod: rgb(0xa86b1f),
                git_del: rgb(0xb34232),
                diff_add_bg: rgb(0xe1eadc),
                diff_del_bg: rgb(0xf0dfd9),
                mode_normal: rgb(0x2d6699),
                mode_insert: rgb(0x3f7a4b),
                mode_visual: rgb(0x754e8c),
                mode_cmd: rgb(0xa86b1f),
                syn_keyword: rgb(0x2d5b88),
                syn_string: rgb(0x3f7048),
                syn_comment: rgb(0x837c72),
                syn_number: rgb(0xa44a2b),
                syn_type: rgb(0x94601e),
                syn_function: rgb(0x7c4d1a),
                syn_constant: rgb(0x6b4785),
                syn_operator: rgb(0x2d6699),
                syn_punctuation: rgb(0x6b655c),
                syn_heading: rgb(0x944d1e),
                syn_code: rgb(0x3f7048),
                syn_link: rgb(0x2d6699),
            },
            ThemeId::Bone => Self {
                id: ThemeId::Bone,
                is_light: true,
                radius: 4.0,
                fg_hex: 0x1f2328,
                muted_hex: 0x60666e,
                faint_hex: 0x9298a0,
                accent_hex: 0x1f6b75,
                bg: rgb(0xf1f0ec),
                surface: rgb(0xe8e7e2),
                raised: rgb(0xddddda),
                fg: rgb(0x1f2328),
                muted: rgb(0x60666e),
                faint: rgb(0x9298a0),
                line: rgb(0xd3d2cd),
                accent: rgb(0x1f6b75),
                accent_fg: rgb(0xf1f0ec),
                danger: rgb(0xb43c3c),
                scrim: rgba(0x1f2328, 0.24),
                selection: rgb(0xd0e2e4),
                current_line: rgb(0xe9e8e3),
                cursor: rgb(0x1f2328),
                cursor_fg: rgb(0xf1f0ec),
                search_bg: rgb(0xe8cf82),
                search_fg: rgb(0x1f2328),
                git_add: rgb(0x2e754a),
                git_mod: rgb(0x9a6520),
                git_del: rgb(0xb43c3c),
                diff_add_bg: rgb(0xdee8df),
                diff_del_bg: rgb(0xeee0de),
                mode_normal: rgb(0x1f6b75),
                mode_insert: rgb(0x2e754a),
                mode_visual: rgb(0x664e8c),
                mode_cmd: rgb(0x9a6520),
                syn_keyword: rgb(0x285680),
                syn_string: rgb(0x2d6e47),
                syn_comment: rgb(0x777d85),
                syn_number: rgb(0xa34329),
                syn_type: rgb(0x8c5a1a),
                syn_function: rgb(0x1f6b75),
                syn_constant: rgb(0x634887),
                syn_operator: rgb(0x1f6b75),
                syn_punctuation: rgb(0x60666e),
                syn_heading: rgb(0x1f6b75),
                syn_code: rgb(0x2d6e47),
                syn_link: rgb(0x285680),
            },
        }
    }

    pub fn for_config(id: ThemeId, accent: &AccentPref) -> Self {
        let mut t = Self::for_id(id);
        let presets = id.accent_presets();
        if presets.is_empty() {
            return t;
        }
        let p = presets[theme_active_accent_index(id, accent)];
        t.accent_hex = p.color;
        t.accent = rgb(p.color);
        t.accent_fg = rgb(p.fg);
        t.cursor = rgb(p.color);
        t.cursor_fg = rgb(p.fg);
        t.mode_normal = rgb(p.color);
        t
    }

    pub const fn syntax_color(&self, role: SyntaxRole) -> Rgba {
        match role {
            SyntaxRole::Plain => self.fg,
            SyntaxRole::Keyword => self.syn_keyword,
            SyntaxRole::StringLit => self.syn_string,
            SyntaxRole::Comment => self.syn_comment,
            SyntaxRole::Number => self.syn_number,
            SyntaxRole::Type => self.syn_type,
            SyntaxRole::Function => self.syn_function,
            SyntaxRole::Constant => self.syn_constant,
            SyntaxRole::Operator => self.syn_operator,
            SyntaxRole::Punctuation => self.syn_punctuation,
            SyntaxRole::Heading => self.syn_heading,
            SyntaxRole::Emphasis => self.syn_constant,
            SyntaxRole::Strong => self.syn_function,
            SyntaxRole::Link => self.syn_link,
            SyntaxRole::Code => self.syn_code,
            SyntaxRole::Addition => self.git_add,
            SyntaxRole::Deletion => self.git_del,
            SyntaxRole::Info => self.accent,
        }
    }
}
