use std::collections::HashMap;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher};
use rim_text::buffer::cmp_ascii_ci;

use crate::config::{
    AcpAgentConfig, AcpPermissionMode, Config, FONT_SIZE_MAX, FONT_SIZE_MIN, LeaderKey,
    acp_format_args, acp_parse_args,
};
use crate::picker::fuzzy_match_score;
use crate::theme::{AccentPref, FontPref, FontTarget, ThemeId, theme_active_accent_index};

pub const FONT_PICKER_VISIBLE_ROWS: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigTab {
    #[default]
    General,
    Acp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigRow {
    #[default]
    Theme,
    Accent,
    CodeFont,
    ChromeFont,
    CodeFontSize,
    ChromeFontSize,
    LeaderKey,
    RespectGitignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AcpConfigRow {
    #[default]
    Profiles,
    Name,
    Command,
    Args,
    Env,
    DefaultAgent,
    InlineAgent,
    Permissions,
    Actions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpEditField {
    Name,
    Command,
    Args,
    Env,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfigMode {
    #[default]
    Browse,
    CaptureLeader,
    PickFont {
        target: FontTarget,
    },
    EditAcpField {
        field: AcpEditField,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamilyInfo {
    pub name: String,
    pub is_mono: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontPickerItem {
    pub family: Option<String>,
    pub label: String,
    pub is_mono: bool,
    pub score: i64,
    pub positions: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct FontPickerState {
    pub target: Option<FontTarget>,
    pub query: String,
    pub mono_only: bool,
    pub items: Vec<FontPickerItem>,
    pub selected: usize,
    pub scroll: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AcpProbeState {
    #[default]
    Idle,
    Running,
    Ok {
        summary: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct SettingsState {
    pub tab: ConfigTab,
    pub row: ConfigRow,
    pub acp_row: AcpConfigRow,
    pub acp_selected: usize,
    pub acp_edit_buf: String,
    pub mode: ConfigMode,
    pub font_picker: FontPickerState,
    pub available_fonts: Vec<FontFamilyInfo>,
    pub acp_probe_status: HashMap<String, AcpProbeState>,
}

pub fn config_rows_for_theme(id: ThemeId) -> Vec<ConfigRow> {
    if id.has_accent_presets() {
        vec![
            ConfigRow::Theme,
            ConfigRow::Accent,
            ConfigRow::CodeFont,
            ConfigRow::ChromeFont,
            ConfigRow::CodeFontSize,
            ConfigRow::ChromeFontSize,
            ConfigRow::LeaderKey,
            ConfigRow::RespectGitignore,
        ]
    } else {
        vec![
            ConfigRow::Theme,
            ConfigRow::CodeFont,
            ConfigRow::ChromeFont,
            ConfigRow::CodeFontSize,
            ConfigRow::ChromeFontSize,
            ConfigRow::LeaderKey,
            ConfigRow::RespectGitignore,
        ]
    }
}

pub fn config_row_step(id: ThemeId, cur: ConfigRow, delta: isize) -> ConfigRow {
    let rows = config_rows_for_theme(id);
    let idx = rows.iter().position(|&r| r == cur).unwrap_or(0) as isize;
    let next = (idx + delta).clamp(0, rows.len().saturating_sub(1) as isize) as usize;
    rows[next]
}

pub fn acp_config_row_step(cur: AcpConfigRow, delta: isize) -> AcpConfigRow {
    const ROWS: [AcpConfigRow; 9] = [
        AcpConfigRow::Profiles,
        AcpConfigRow::Name,
        AcpConfigRow::Command,
        AcpConfigRow::Args,
        AcpConfigRow::Env,
        AcpConfigRow::DefaultAgent,
        AcpConfigRow::InlineAgent,
        AcpConfigRow::Permissions,
        AcpConfigRow::Actions,
    ];
    let idx = ROWS.iter().position(|&r| r == cur).unwrap_or(0) as isize;
    let next = (idx + delta).clamp(0, (ROWS.len() - 1) as isize) as usize;
    ROWS[next]
}

pub fn step_font_size(cur: u16, delta: isize) -> u16 {
    let next = i32::from(cur) + delta as i32;
    next.clamp(i32::from(FONT_SIZE_MIN), i32::from(FONT_SIZE_MAX)) as u16
}

fn next_custom_agent_id(cfg: &Config) -> String {
    let mut n = cfg.acp_agents.len() + 1;
    loop {
        let cand = format!("custom-{n}");
        if !cfg.acp_agents.iter().any(|a| a.id == cand) {
            return cand;
        }
        n += 1;
    }
}

impl FontPickerState {
    pub fn ensure_visible(&mut self) {
        let vis = FONT_PICKER_VISIBLE_ROWS;
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected - vis + 1;
        }
        let max_scroll = self.items.len().saturating_sub(vis);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if delta > 0 {
            self.selected = (self.selected + delta as usize).min(self.items.len() - 1);
        } else if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        }
        self.ensure_visible();
    }
}

impl SettingsState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn selected_agent_idx(&self, cfg: &Config) -> Option<usize> {
        if cfg.acp_agents.is_empty() {
            return None;
        }
        Some(self.acp_selected.min(cfg.acp_agents.len() - 1))
    }

    pub fn probe_state(&self, agent_id: &str) -> AcpProbeState {
        self.acp_probe_status
            .get(agent_id)
            .cloned()
            .unwrap_or(AcpProbeState::Idle)
    }

    pub fn select_acp_profile(&mut self, cfg: &Config, idx: usize) {
        if cfg.acp_agents.is_empty() {
            self.acp_selected = 0;
            self.acp_row = AcpConfigRow::Profiles;
            return;
        }
        self.acp_selected = idx.min(cfg.acp_agents.len() - 1);
        self.mode = ConfigMode::Browse;
        self.acp_edit_buf.clear();
    }

    pub fn add_acp_profile(&mut self, cfg: &mut Config) {
        let id = next_custom_agent_id(cfg);
        let was_empty = cfg.acp_agents.is_empty();
        cfg.acp_agents.push(AcpAgentConfig {
            id: id.clone(),
            name: "Custom ACP".to_owned(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
        });
        self.acp_selected = cfg.acp_agents.len() - 1;
        if was_empty || cfg.acp_default.is_empty() {
            cfg.acp_default = id;
        }
        self.acp_row = AcpConfigRow::Name;
        self.mode = ConfigMode::Browse;
        self.acp_edit_buf.clear();
    }

    pub fn remove_acp_profile(&mut self, cfg: &mut Config) -> bool {
        let Some(idx) = self.selected_agent_idx(cfg) else {
            return false;
        };
        let removed = cfg.acp_agents.remove(idx);
        self.acp_probe_status.remove(&removed.id);
        if cfg.acp_default == removed.id {
            cfg.acp_default = cfg
                .acp_agents
                .first()
                .map_or_else(String::new, |a| a.id.clone());
        }
        if cfg.acp_inline == removed.id {
            cfg.acp_inline.clear();
        }
        if cfg.acp_agents.is_empty() {
            self.acp_selected = 0;
            self.acp_row = AcpConfigRow::Profiles;
        } else if self.acp_selected >= cfg.acp_agents.len() {
            self.acp_selected = cfg.acp_agents.len() - 1;
        }
        self.mode = ConfigMode::Browse;
        self.acp_edit_buf.clear();
        true
    }

    pub fn start_acp_edit(&mut self, cfg: &Config, field: AcpEditField) -> bool {
        let Some(idx) = self.selected_agent_idx(cfg) else {
            return false;
        };
        let ag = &cfg.acp_agents[idx];
        self.acp_row = match field {
            AcpEditField::Name => AcpConfigRow::Name,
            AcpEditField::Command => AcpConfigRow::Command,
            AcpEditField::Args => AcpConfigRow::Args,
            AcpEditField::Env => AcpConfigRow::Env,
        };
        self.acp_edit_buf = match field {
            AcpEditField::Name => ag.name.clone(),
            AcpEditField::Command => ag.command.clone(),
            AcpEditField::Args => acp_format_args(&ag.args),
            AcpEditField::Env => acp_format_args(&ag.env),
        };
        self.mode = ConfigMode::EditAcpField { field };
        true
    }

    pub fn commit_acp_edit(&mut self, cfg: &mut Config) -> bool {
        let ConfigMode::EditAcpField { field } = self.mode else {
            return false;
        };
        let Some(idx) = self.selected_agent_idx(cfg) else {
            self.mode = ConfigMode::Browse;
            self.acp_edit_buf.clear();
            return false;
        };
        let val = self.acp_edit_buf.trim().to_owned();
        let ag = &mut cfg.acp_agents[idx];
        match field {
            AcpEditField::Name => {
                if !val.is_empty() {
                    ag.name = val;
                }
            }
            AcpEditField::Command => {
                ag.command = val;
                self.acp_probe_status.remove(&ag.id);
            }
            AcpEditField::Args => {
                ag.args = acp_parse_args(&val);
                self.acp_probe_status.remove(&ag.id);
            }
            AcpEditField::Env => {
                ag.env = acp_parse_args(&val);
                self.acp_probe_status.remove(&ag.id);
            }
        }
        self.mode = ConfigMode::Browse;
        self.acp_edit_buf.clear();
        true
    }

    pub fn toggle_acp_default(&self, cfg: &mut Config) -> bool {
        let Some(idx) = self.selected_agent_idx(cfg) else {
            return false;
        };
        let aid = cfg.acp_agents[idx].id.clone();
        if cfg.acp_default == aid {
            cfg.acp_default.clear();
        } else {
            cfg.acp_default = aid;
        }
        true
    }

    pub fn cycle_acp_inline(&self, cfg: &mut Config, delta: isize) -> bool {
        if cfg.acp_agents.is_empty() {
            cfg.acp_inline.clear();
            return false;
        }
        let mut options = Vec::with_capacity(cfg.acp_agents.len() + 1);
        options.push(String::new());
        for ag in &cfg.acp_agents {
            options.push(ag.id.clone());
        }
        let cur = options
            .iter()
            .position(|id| id == &cfg.acp_inline)
            .unwrap_or(0) as isize;
        let n = options.len() as isize;
        let next = ((cur + delta) % n + n) % n;
        cfg.acp_inline = options[next as usize].clone();
        true
    }

    pub fn set_acp_permission(&self, cfg: &mut Config, mode: AcpPermissionMode) {
        cfg.acp_permission_mode = mode;
    }

    pub fn open_font_picker(&mut self, cfg: &Config, target: FontTarget) {
        self.font_picker.target = Some(target);
        self.font_picker.query.clear();
        self.font_picker.mono_only = match target {
            FontTarget::Code => match &cfg.code_font {
                FontPref::ThemeDefault => true,
                FontPref::Custom(fam) => !self
                    .available_fonts
                    .iter()
                    .any(|f| f.name == *fam && !f.is_mono),
            },
            FontTarget::Chrome => false,
        };
        self.mode = ConfigMode::PickFont { target };
        self.refresh_font_picker(cfg, true);
    }

    pub fn refresh_font_picker(&mut self, cfg: &Config, select_active: bool) {
        let Some(target) = self.font_picker.target else {
            return;
        };
        let default_name = match target {
            FontTarget::Code => cfg.theme.default_fonts().0,
            FontTarget::Chrome => cfg.theme.default_fonts().1,
        };
        let mut items = Vec::new();
        let query = self.font_picker.query.trim();
        if query.is_empty() {
            items.push(FontPickerItem {
                family: None,
                label: format!("Theme default ({default_name})"),
                is_mono: target == FontTarget::Code,
                score: i64::MAX,
                positions: Vec::new(),
            });
            for f in &self.available_fonts {
                if self.font_picker.mono_only && !f.is_mono {
                    continue;
                }
                items.push(FontPickerItem {
                    family: Some(f.name.clone()),
                    label: f.name.clone(),
                    is_mono: f.is_mono,
                    score: 0,
                    positions: Vec::new(),
                });
            }
            items[1..].sort_by(|a, b| cmp_ascii_ci(&a.label, &b.label));
        } else {
            let mut matcher = Matcher::new(NucleoConfig::DEFAULT);
            let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
            let mut char_buf = Vec::new();
            let mut raw_idx = Vec::new();
            for f in &self.available_fonts {
                if self.font_picker.mono_only && !f.is_mono {
                    continue;
                }
                if let Some(score) =
                    fuzzy_match_score(&mut matcher, &pattern, &f.name, &mut char_buf, &mut raw_idx)
                {
                    raw_idx.sort_unstable();
                    raw_idx.dedup();
                    items.push(FontPickerItem {
                        family: Some(f.name.clone()),
                        label: f.name.clone(),
                        is_mono: f.is_mono,
                        score: i64::from(score),
                        positions: raw_idx.iter().map(|&i| i as usize).collect(),
                    });
                }
            }
            items.sort_by(|a, b| {
                b.score
                    .cmp(&a.score)
                    .then_with(|| cmp_ascii_ci(&a.label, &b.label))
            });
        }

        self.font_picker.items = items;
        if select_active {
            let active_pref = match target {
                FontTarget::Code => &cfg.code_font,
                FontTarget::Chrome => &cfg.chrome_font,
            };
            self.font_picker.selected = match active_pref {
                FontPref::ThemeDefault => 0,
                FontPref::Custom(fam) => self
                    .font_picker
                    .items
                    .iter()
                    .position(|it| it.family.as_deref() == Some(fam.as_str()))
                    .unwrap_or(0),
            };
        } else if self.font_picker.selected >= self.font_picker.items.len() {
            self.font_picker.selected = 0;
        }
        self.font_picker.scroll = 0;
        self.font_picker.ensure_visible();
    }

    pub fn apply_selected_font(&mut self, cfg: &mut Config) -> bool {
        let Some(target) = self.font_picker.target else {
            return false;
        };
        let Some(item) = self.font_picker.items.get(self.font_picker.selected) else {
            self.mode = ConfigMode::Browse;
            return false;
        };
        let pref = match &item.family {
            None => FontPref::ThemeDefault,
            Some(fam) => FontPref::Custom(fam.clone()),
        };
        match target {
            FontTarget::Code => cfg.code_font = pref,
            FontTarget::Chrome => cfg.chrome_font = pref,
        }
        self.mode = ConfigMode::Browse;
        true
    }

    pub fn reset_font(&mut self, cfg: &mut Config, target: FontTarget) {
        match target {
            FontTarget::Code => cfg.code_font = FontPref::ThemeDefault,
            FontTarget::Chrome => cfg.chrome_font = FontPref::ThemeDefault,
        }
    }

    pub fn apply_leader_key(&mut self, cfg: &mut Config, key: LeaderKey) {
        cfg.leader_key = key;
        self.mode = ConfigMode::Browse;
    }

    pub fn step_accent(&self, cfg: &mut Config, delta: isize) -> bool {
        let presets = cfg.theme.accent_presets();
        if presets.is_empty() {
            return false;
        }
        let cur = theme_active_accent_index(cfg.theme, &cfg.accent) as isize;
        let n = presets.len() as isize;
        let next = ((cur + delta) % n + n) % n;
        cfg.accent = AccentPref::Preset(presets[next as usize].id.to_owned());
        true
    }
}
