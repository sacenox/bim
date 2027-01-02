use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::Key;
use crate::theme::{AccentPref, FontPref, ThemeId};

pub const FONT_SIZE_MIN: u16 = 10;
pub const FONT_SIZE_MAX: u16 = 32;
pub const TAB_WIDTH_MIN: u8 = 1;
pub const TAB_WIDTH_MAX: u8 = 8;
pub const SIDEBAR_WIDTH_MIN: u16 = 160;
pub const SIDEBAR_WIDTH_MAX: u16 = 520;

static ATOMIC_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LeaderKey {
    #[default]
    Space,
    Char(char),
}

impl LeaderKey {
    pub fn from_key(key: &Key) -> Option<Self> {
        match key {
            Key::Space => Some(Self::Space),
            Key::Char(ch) => {
                let code = *ch as u32;
                if code >= 33 && code != 127 {
                    Some(Self::Char(*ch))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn matches_key(self, key: &Key) -> bool {
        match self {
            Self::Space => matches!(key, Key::Space),
            Self::Char(ch) => matches!(key, Key::Char(c) if *c == ch),
        }
    }

    pub fn from_name(raw: &str) -> Self {
        let s = raw.trim();
        if s.is_empty() {
            return Self::Space;
        }
        match s.to_ascii_lowercase().as_str() {
            "space" => Self::Space,
            "comma" => Self::Char(','),
            "backslash" => Self::Char('\\'),
            "semicolon" => Self::Char(';'),
            _ => {
                let mut chars = s.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    let code = ch as u32;
                    if code >= 33 && code != 127 {
                        return Self::Char(ch);
                    }
                }
                Self::Space
            }
        }
    }

    pub fn as_name(self) -> String {
        match self {
            Self::Space => "space".to_owned(),
            Self::Char(',') => "comma".to_owned(),
            Self::Char('\\') => "backslash".to_owned(),
            Self::Char(';') => "semicolon".to_owned(),
            Self::Char(ch) => ch.to_string(),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Space => "Space".to_owned(),
            Self::Char(ch) => ch.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AcpPermissionMode {
    #[default]
    Ask,
    AutoRead,
    AllowAll,
}

impl AcpPermissionMode {
    pub const fn as_name(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::AutoRead => "auto_read",
            Self::AllowAll => "allow_all",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::AutoRead => "Auto-read",
            Self::AllowAll => "Allow all",
        }
    }

    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto_read" | "auto-read" | "autoread" => Self::AutoRead,
            "allow_all" | "allow-all" | "allowall" => Self::AllowAll,
            _ => Self::Ask,
        }
    }

    pub const fn step(self, delta: isize) -> Self {
        let idx = match self {
            Self::Ask => 0isize,
            Self::AutoRead => 1,
            Self::AllowAll => 2,
        };
        match ((idx + delta) % 3 + 3) % 3 {
            1 => Self::AutoRead,
            2 => Self::AllowAll,
            _ => Self::Ask,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpAgentConfig {
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
}

pub fn default_acp_agents() -> Vec<AcpAgentConfig> {
    vec![AcpAgentConfig {
        id: "agy".to_owned(),
        name: "Antigravity".to_owned(),
        command: "agy".to_owned(),
        args: vec!["acp".to_owned()],
        env: Vec::new(),
    }]
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub theme: ThemeId,
    pub accent: AccentPref,
    pub code_font: FontPref,
    pub chrome_font: FontPref,
    pub code_font_size: u16,
    pub chrome_font_size: u16,
    pub leader_key: LeaderKey,
    pub respect_gitignore: bool,
    pub relative_line_numbers: bool,
    pub soft_wrap: bool,
    pub tab_width: u8,
    pub sidebar_width: u16,
    pub acp_default: String,
    pub acp_inline: String,
    pub acp_permission_mode: AcpPermissionMode,
    pub acp_agents: Vec<AcpAgentConfig>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: ThemeId::Rust,
            accent: AccentPref::ThemeDefault,
            code_font: FontPref::ThemeDefault,
            chrome_font: FontPref::ThemeDefault,
            code_font_size: 15,
            chrome_font_size: 14,
            leader_key: LeaderKey::Space,
            respect_gitignore: true,
            relative_line_numbers: true,
            soft_wrap: true,
            tab_width: 2,
            sidebar_width: 260,
            acp_default: "agy".to_owned(),
            acp_inline: String::new(),
            acp_permission_mode: AcpPermissionMode::Ask,
            acp_agents: default_acp_agents(),
        }
    }
}

impl Config {
    pub fn effective_code_font(&self) -> &str {
        match &self.code_font {
            FontPref::ThemeDefault => self.theme.default_fonts().0,
            FontPref::Custom(family) => family.as_str(),
        }
    }

    pub fn effective_chrome_font(&self) -> &str {
        match &self.chrome_font {
            FontPref::ThemeDefault => self.theme.default_fonts().1,
            FontPref::Custom(family) => family.as_str(),
        }
    }

    pub fn resolve_acp_agent(&self, preferred_id: &str) -> Option<&AcpAgentConfig> {
        let target = if !preferred_id.is_empty() {
            preferred_id
        } else {
            self.acp_default.as_str()
        };
        let mut fallback = None;
        for ag in &self.acp_agents {
            if ag.command.trim().is_empty() {
                continue;
            }
            if !target.is_empty() && ag.id == target {
                return Some(ag);
            }
            if fallback.is_none() {
                fallback = Some(ag);
            }
        }
        fallback
    }

    pub fn resolve_acp_inline_agent(&self) -> Option<&AcpAgentConfig> {
        let pref = if !self.acp_inline.is_empty() {
            self.acp_inline.as_str()
        } else {
            self.acp_default.as_str()
        };
        self.resolve_acp_agent(pref)
    }
}

pub fn acp_format_args(args: &[String]) -> String {
    let mut out = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let needs_quote = a.is_empty()
            || a.contains(' ')
            || a.contains('\t')
            || a.contains('"')
            || a.contains('\'');
        if needs_quote {
            out.push('"');
            for ch in a.chars() {
                if ch == '"' || ch == '\\' {
                    out.push('\\');
                }
                out.push(ch);
            }
            out.push('"');
        } else {
            out.push_str(a);
        }
    }
    out
}

pub fn acp_parse_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n {
        while i < n && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut cur = Vec::new();
        let mut quote = 0u8;
        while i < n {
            let b = bytes[i];
            if quote != 0 {
                if b == b'\\' && quote == b'"' && i + 1 < n {
                    i += 1;
                    cur.push(bytes[i]);
                    i += 1;
                    continue;
                }
                if b == quote {
                    quote = 0;
                    i += 1;
                    continue;
                }
                cur.push(b);
                i += 1;
            } else if b == b' ' || b == b'\t' {
                break;
            } else if b == b'"' || b == b'\'' {
                quote = b;
                i += 1;
            } else {
                cur.push(b);
                i += 1;
            }
        }
        out.push(String::from_utf8_lossy(&cur).into_owned());
    }
    out
}

pub fn acp_agent_command_preview(ag: &AcpAgentConfig) -> String {
    let cmd = ag.command.trim();
    if cmd.is_empty() {
        return "(no command)".to_owned();
    }
    if ag.args.is_empty() {
        return cmd.to_owned();
    }
    format!("{cmd} {}", acp_format_args(&ag.args))
}

#[derive(Debug, Default, Deserialize)]
struct RawAcpAgent {
    id: Option<String>,
    name: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct RawAcpTable {
    default_agent: Option<String>,
    default: Option<String>,
    inline_agent: Option<String>,
    inline: Option<String>,
    permission_mode: Option<String>,
    agents: Option<Vec<RawAcpAgent>>,
}

#[derive(Debug, Default, Deserialize)]
struct RawConfig {
    theme: Option<String>,
    accent: Option<String>,
    code_font: Option<String>,
    chrome_font: Option<String>,
    font_size: Option<i64>,
    code_font_size: Option<i64>,
    chrome_font_size: Option<i64>,
    leader_key: Option<String>,
    respect_gitignore: Option<bool>,
    relative_line_numbers: Option<bool>,
    soft_wrap: Option<bool>,
    tab_width: Option<i64>,
    sidebar_width: Option<i64>,
    acp: Option<RawAcpTable>,
}

#[derive(Debug, Serialize)]
struct SerAcpAgent<'a> {
    id: &'a str,
    name: &'a str,
    command: &'a str,
    args: &'a [String],
    env: &'a [String],
}

#[derive(Debug, Serialize)]
struct SerAcpTable<'a> {
    default_agent: &'a str,
    inline_agent: &'a str,
    permission_mode: &'a str,
    agents: Vec<SerAcpAgent<'a>>,
}

#[derive(Debug, Serialize)]
struct SerConfig<'a> {
    theme: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    accent: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code_font: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chrome_font: Option<&'a str>,
    code_font_size: u16,
    chrome_font_size: u16,
    leader_key: String,
    respect_gitignore: bool,
    relative_line_numbers: bool,
    soft_wrap: bool,
    tab_width: u8,
    sidebar_width: u16,
    acp: SerAcpTable<'a>,
}

fn clamp_i64_u16(v: i64, lo: u16, hi: u16) -> u16 {
    v.clamp(i64::from(lo), i64::from(hi)) as u16
}

fn clamp_i64_u8(v: i64, lo: u8, hi: u8) -> u8 {
    v.clamp(i64::from(lo), i64::from(hi)) as u8
}

fn parse_font_pref(raw: &str) -> FontPref {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("default") {
        FontPref::ThemeDefault
    } else {
        FontPref::Custom(s.to_owned())
    }
}

fn parse_accent_pref(raw: &str) -> AccentPref {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("default") {
        AccentPref::ThemeDefault
    } else {
        AccentPref::Preset(s.to_owned())
    }
}

pub fn parse_config(raw: &str) -> Config {
    let Ok(parsed) = toml::from_str::<RawConfig>(raw) else {
        return Config::default();
    };
    let mut cfg = Config::default();
    if let Some(v) = parsed.theme {
        cfg.theme = ThemeId::from_name(&v);
    }
    if let Some(v) = parsed.accent {
        cfg.accent = parse_accent_pref(&v);
    }
    if let Some(v) = parsed.code_font {
        cfg.code_font = parse_font_pref(&v);
    }
    if let Some(v) = parsed.chrome_font {
        cfg.chrome_font = parse_font_pref(&v);
    }
    if let Some(v) = parsed.font_size {
        let legacy = clamp_i64_u16(v, FONT_SIZE_MIN, FONT_SIZE_MAX);
        cfg.code_font_size = legacy;
        cfg.chrome_font_size = legacy.saturating_sub(1).max(FONT_SIZE_MIN);
    }
    if let Some(v) = parsed.code_font_size {
        cfg.code_font_size = clamp_i64_u16(v, FONT_SIZE_MIN, FONT_SIZE_MAX);
    }
    if let Some(v) = parsed.chrome_font_size {
        cfg.chrome_font_size = clamp_i64_u16(v, FONT_SIZE_MIN, FONT_SIZE_MAX);
    }
    if let Some(v) = parsed.leader_key {
        cfg.leader_key = LeaderKey::from_name(&v);
    }
    if let Some(v) = parsed.respect_gitignore {
        cfg.respect_gitignore = v;
    }
    if let Some(v) = parsed.relative_line_numbers {
        cfg.relative_line_numbers = v;
    }
    if let Some(v) = parsed.soft_wrap {
        cfg.soft_wrap = v;
    }
    if let Some(v) = parsed.tab_width {
        cfg.tab_width = clamp_i64_u8(v, TAB_WIDTH_MIN, TAB_WIDTH_MAX);
    }
    if let Some(v) = parsed.sidebar_width {
        cfg.sidebar_width = clamp_i64_u16(v, SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX);
    }
    if let Some(acp) = parsed.acp {
        if let Some(v) = acp.default_agent.or(acp.default) {
            cfg.acp_default = v.trim().to_owned();
        }
        if let Some(v) = acp.inline_agent.or(acp.inline) {
            cfg.acp_inline = v.trim().to_owned();
        }
        if let Some(v) = acp.permission_mode {
            cfg.acp_permission_mode = AcpPermissionMode::from_name(&v);
        }
        if let Some(items) = acp.agents {
            let mut agents = Vec::with_capacity(items.len());
            for (i, item) in items.into_iter().enumerate() {
                let id = item.id.unwrap_or_default().trim().to_owned();
                let name = item.name.unwrap_or_default().trim().to_owned();
                let command = item.command.unwrap_or_default().trim().to_owned();
                let final_id = if !id.is_empty() {
                    id
                } else if !name.is_empty() {
                    name.to_ascii_lowercase()
                } else {
                    format!("agent-{}", i + 1)
                };
                let final_name = if !name.is_empty() {
                    name
                } else {
                    final_id.clone()
                };
                agents.push(AcpAgentConfig {
                    id: final_id,
                    name: final_name,
                    command,
                    args: item.args.unwrap_or_default(),
                    env: item.env.unwrap_or_default(),
                });
            }
            cfg.acp_agents = agents;
        }
    }
    cfg
}

pub fn serialize_config(cfg: &Config) -> String {
    let accent = match &cfg.accent {
        AccentPref::ThemeDefault => None,
        AccentPref::Preset(name) => Some(name.as_str()),
    };
    let code_font = match &cfg.code_font {
        FontPref::ThemeDefault => None,
        FontPref::Custom(family) => Some(family.as_str()),
    };
    let chrome_font = match &cfg.chrome_font {
        FontPref::ThemeDefault => None,
        FontPref::Custom(family) => Some(family.as_str()),
    };
    let ser = SerConfig {
        theme: cfg.theme.as_name(),
        accent,
        code_font,
        chrome_font,
        code_font_size: cfg.code_font_size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX),
        chrome_font_size: cfg.chrome_font_size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX),
        leader_key: cfg.leader_key.as_name(),
        respect_gitignore: cfg.respect_gitignore,
        relative_line_numbers: cfg.relative_line_numbers,
        soft_wrap: cfg.soft_wrap,
        tab_width: cfg.tab_width.clamp(TAB_WIDTH_MIN, TAB_WIDTH_MAX),
        sidebar_width: cfg
            .sidebar_width
            .clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX),
        acp: SerAcpTable {
            default_agent: cfg.acp_default.as_str(),
            inline_agent: cfg.acp_inline.as_str(),
            permission_mode: cfg.acp_permission_mode.as_name(),
            agents: cfg
                .acp_agents
                .iter()
                .map(|ag| SerAcpAgent {
                    id: ag.id.as_str(),
                    name: ag.name.as_str(),
                    command: ag.command.as_str(),
                    args: ag.args.as_slice(),
                    env: ag.env.as_slice(),
                })
                .collect(),
        },
    };
    toml::to_string(&ser).unwrap_or_default()
}

pub fn config_path_with_env(xdg: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(x) = xdg
        && !x.is_empty()
    {
        return PathBuf::from(x).join("rim").join("config.toml");
    }
    if let Some(h) = home
        && !h.is_empty()
    {
        return PathBuf::from(h)
            .join(".config")
            .join("rim")
            .join("config.toml");
    }
    PathBuf::from("rim.toml")
}

pub fn config_path() -> PathBuf {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    config_path_with_env(xdg.as_deref(), home.as_deref())
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rim_tmp");
    let pid = std::process::id();
    let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{fname}.{pid}.{seq}.tmp"));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn load_config_from(path: &Path) -> Config {
    match fs::read_to_string(path) {
        Ok(raw) if !raw.is_empty() => parse_config(&raw),
        _ => Config::default(),
    }
}

pub fn load_config() -> Config {
    load_config_from(&config_path())
}

pub fn save_config_to(path: &Path, cfg: &Config) -> std::io::Result<()> {
    let body = serialize_config(cfg);
    write_atomic(path, body.as_bytes())
}

pub fn save_config(cfg: &Config) -> std::io::Result<()> {
    save_config_to(&config_path(), cfg)
}
