//! Settings for the look of the terminal, suggestions and keyword highlights.

use std::collections::HashSet;

use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AppError, AppResult};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalColorScheme {
    #[default]
    #[serde(alias = "kerminal")]
    Dustterm,
    TokyoNight,
    Solarized,
    Github,
    Catppuccin,
    Dracula,
    Nord,
    Gruvbox,
    OneDark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalBellMode {
    #[default]
    None,
    Visual,
    Sound,
    Notification,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomTerminalColorScheme {
    pub id: String,
    pub name: String,
    pub foreground: String,
    pub background: String,
    pub cursor: String,
    pub ansi: [String; 16],
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalCursorStyle {
    #[default]
    Block,
    Bar,
    Underline,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalFontWeight {
    #[default]
    Normal,
    Medium,
    Bold,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalRightClickBehavior {
    None,
    Paste,
    #[default]
    Menu,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalInlineSuggestionAcceptKey {
    Disabled,
    #[default]
    RightArrow,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalCommandSuggestionPresentation {
    Off,
    Inline,
    #[default]
    InlineAndMenu,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalCommandSuggestionMenuShortcut {
    #[default]
    CtrlSpace,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalCommandSuggestionRemoteRefresh {
    Off,
    #[default]
    Safe,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalInlineSuggestionProviderSettings {
    pub history: bool,
    pub remote_path: bool,
    pub remote_command: bool,
    pub git: bool,
    pub spec: bool,
}

impl Default for TerminalInlineSuggestionProviderSettings {
    fn default() -> Self {
        Self {
            history: true,
            remote_path: true,
            remote_command: true,
            git: true,
            spec: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalInlineSuggestionSettings {
    pub enabled: bool,
    pub accept_key: TerminalInlineSuggestionAcceptKey,
    pub presentation: TerminalCommandSuggestionPresentation,
    pub menu_shortcut: TerminalCommandSuggestionMenuShortcut,
    pub tab_opens_menu: bool,
    pub partial_accept: bool,
    pub remote_refresh: TerminalCommandSuggestionRemoteRefresh,
    pub providers: TerminalInlineSuggestionProviderSettings,
    pub remote_probe_enabled: bool,
    pub audit_retention_days: u32,
    pub feedback_retention_days: u32,
}

impl Default for TerminalInlineSuggestionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            accept_key: TerminalInlineSuggestionAcceptKey::RightArrow,
            presentation: TerminalCommandSuggestionPresentation::InlineAndMenu,
            menu_shortcut: TerminalCommandSuggestionMenuShortcut::CtrlSpace,
            tab_opens_menu: false,
            partial_accept: true,
            remote_refresh: TerminalCommandSuggestionRemoteRefresh::Safe,
            providers: TerminalInlineSuggestionProviderSettings::default(),
            remote_probe_enabled: true,
            audit_retention_days: 30,
            feedback_retention_days: 365,
        }
    }
}

impl TerminalInlineSuggestionSettings {
    pub(super) fn normalized(mut self) -> Self {
        self.audit_retention_days = self.audit_retention_days.clamp(1, 3650);
        self.feedback_retention_days = self.feedback_retention_days.clamp(1, 3650);
        if !self.enabled {
            self.presentation = TerminalCommandSuggestionPresentation::Off;
        }
        if self.presentation == TerminalCommandSuggestionPresentation::Off {
            self.enabled = false;
        }
        if !self.remote_probe_enabled {
            self.remote_refresh = TerminalCommandSuggestionRemoteRefresh::Off;
        }
        if self.remote_refresh == TerminalCommandSuggestionRemoteRefresh::Off {
            self.remote_probe_enabled = false;
        }
        self
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TerminalKeywordHighlightMatchMode {
    #[default]
    Literal,
    WholeWord,
    Regex,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TerminalKeywordHighlightStyle {
    Red,
    Orange,
    #[default]
    Yellow,
    Green,
    Cyan,
    Blue,
    Purple,
    Pink,
    Custom,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalKeywordHighlightColorPair {
    pub foreground: Option<String>,
    pub background: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalKeywordHighlightCustomColors {
    pub light: TerminalKeywordHighlightColorPair,
    pub dark: TerminalKeywordHighlightColorPair,
}

pub const MAX_KEYWORD_HIGHLIGHT_RULES: usize = 64;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TerminalKeywordTriggerAction {
    #[default]
    None,
    Notify,
    TabBadge,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalKeywordHighlightRule {
    pub id: String,
    pub enabled: bool,
    pub pattern: String,
    pub match_mode: TerminalKeywordHighlightMatchMode,
    pub case_sensitive: bool,
    pub note: String,
    pub style: TerminalKeywordHighlightStyle,
    pub custom_colors: Option<TerminalKeywordHighlightCustomColors>,
    #[serde(default)]
    pub trigger_action: TerminalKeywordTriggerAction,
}

impl Default for TerminalKeywordHighlightRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            enabled: true,
            pattern: String::new(),
            match_mode: TerminalKeywordHighlightMatchMode::Literal,
            case_sensitive: false,
            note: String::new(),
            style: TerminalKeywordHighlightStyle::Yellow,
            custom_colors: None,
            trigger_action: TerminalKeywordTriggerAction::None,
        }
    }
}

impl TerminalKeywordHighlightRule {
    pub fn new(pattern: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            enabled: true,
            pattern: pattern.into(),
            match_mode: TerminalKeywordHighlightMatchMode::Literal,
            case_sensitive: false,
            note: note.into(),
            style: TerminalKeywordHighlightStyle::Yellow,
            custom_colors: None,
            trigger_action: TerminalKeywordTriggerAction::None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalKeywordHighlightSettings {
    pub enabled: bool,
    pub rules: Vec<TerminalKeywordHighlightRule>,
}

impl Default for TerminalKeywordHighlightSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            rules: Vec::new(),
        }
    }
}

impl TerminalKeywordHighlightSettings {
    pub(super) fn validated(mut self) -> AppResult<Self> {
        if self.rules.len() > MAX_KEYWORD_HIGHLIGHT_RULES {
            return Err(AppError::invalid("There are too many keyword highlight rules"));
        }
        let mut ids = HashSet::with_capacity(self.rules.len());
        for rule in &mut self.rules {
            rule.id = rule.id.trim().to_owned();
            rule.pattern = rule.pattern.trim().to_owned();
            rule.note = rule.note.trim().to_owned();
            if rule.id.is_empty() || !ids.insert(rule.id.clone()) {
                return Err(AppError::invalid("A keyword rule ID cannot be empty or duplicated"));
            }
            if rule.pattern.is_empty() || rule.pattern.chars().count() > 256 {
                return Err(AppError::invalid("The keyword cannot be empty or exceed 256 characters"));
            }
            if rule.note.chars().count() > 160 {
                return Err(AppError::invalid("The keyword note cannot exceed 160 characters"));
            }
            if rule.match_mode == TerminalKeywordHighlightMatchMode::Regex {
                validate_keyword_regex(&rule.pattern)?;
            }
            if let Some(colors) = rule.custom_colors.as_mut() {
                normalize_color_pair(&mut colors.light)?;
                normalize_color_pair(&mut colors.dark)?;
            }
            if rule.style == TerminalKeywordHighlightStyle::Custom
                && rule.custom_colors.as_ref().is_none_or(|colors| {
                    !has_custom_color(&colors.light) || !has_custom_color(&colors.dark)
                })
            {
                return Err(AppError::invalid(
                    "Custom keyword colors need separate values for the light and dark themes",
                ));
            }
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TerminalSettings {
    pub auto_reconnect: bool,
    pub color_scheme: TerminalColorScheme,
    pub light_color_scheme: TerminalColorScheme,
    pub dark_color_scheme: TerminalColorScheme,
    #[serde(default)]
    pub custom_color_scheme_id: Option<String>,
    #[serde(default)]
    pub custom_color_schemes: Vec<CustomTerminalColorScheme>,
    #[serde(default)]
    pub bell_mode: TerminalBellMode,
    #[serde(default = "default_background_command_notify_seconds")]
    pub background_command_notify_seconds: u32,
    #[serde(default = "default_enabled")]
    pub osc52_clipboard_write: bool,
    #[serde(default = "default_enabled")]
    pub confirm_multiline_paste: bool,
    #[serde(default)]
    pub font_fallbacks: Vec<String>,
    #[serde(default = "default_enabled")]
    pub font_ligatures: bool,
    #[serde(default = "default_minimum_contrast")]
    pub minimum_contrast: f32,
    #[serde(skip)]
    pub legacy_color_scheme_missing: bool,
    pub font_family: String,
    pub font_size: u16,
    pub font_weight: TerminalFontWeight,
    pub mac_option_is_meta: bool,
    pub line_height: f64,
    pub cursor_style: TerminalCursorStyle,
    pub cursor_blink: bool,
    pub right_click_behavior: TerminalRightClickBehavior,
    pub selection_copy: bool,
    pub show_command_block_rail: bool,
    pub show_tab_numbers: bool,
    pub confirm_close_tab: bool,
    /// A double-click on a host shows its open tab instead of opening another one.
    pub reuse_host_tab: bool,
    /// A Lucide icon in the host list on rows with an open tab; empty means none.
    pub open_tab_icon: String,
    /// Logging out of an SSH server closes the pane, and the tab with its last pane.
    pub close_tab_on_logout: bool,
    pub inline_suggestion: TerminalInlineSuggestionSettings,
    pub keyword_highlights: TerminalKeywordHighlightSettings,
    pub scrollback: u32,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            auto_reconnect: true,
            color_scheme: TerminalColorScheme::Dustterm,
            light_color_scheme: TerminalColorScheme::Dustterm,
            dark_color_scheme: TerminalColorScheme::Dustterm,
            custom_color_scheme_id: None,
            custom_color_schemes: Vec::new(),
            bell_mode: TerminalBellMode::None,
            background_command_notify_seconds: default_background_command_notify_seconds(),
            osc52_clipboard_write: true,
            confirm_multiline_paste: true,
            font_fallbacks: Vec::new(),
            font_ligatures: true,
            minimum_contrast: default_minimum_contrast(),
            legacy_color_scheme_missing: false,
            font_family: r#""JetBrains Mono", "SF Mono", "Cascadia Code", Consolas, monospace"#
                .to_owned(),
            font_size: 15,
            font_weight: TerminalFontWeight::Normal,
            mac_option_is_meta: false,
            line_height: 1.35,
            cursor_style: TerminalCursorStyle::Block,
            cursor_blink: true,
            right_click_behavior: TerminalRightClickBehavior::Menu,
            selection_copy: false,
            show_command_block_rail: true,
            show_tab_numbers: false,
            confirm_close_tab: true,
            reuse_host_tab: false,
            open_tab_icon: "app-window".to_owned(),
            close_tab_on_logout: false,
            inline_suggestion: TerminalInlineSuggestionSettings::default(),
            keyword_highlights: TerminalKeywordHighlightSettings::default(),
            scrollback: 5000,
        }
    }
}

impl TerminalSettings {
    pub fn resolve_legacy_terminal_scheme(&mut self, effective_dark: bool) {
        if !self.legacy_color_scheme_missing {
            return;
        }
        let selected = if effective_dark {
            self.dark_color_scheme
        } else {
            self.light_color_scheme
        };
        self.color_scheme = selected;
        self.light_color_scheme = selected;
        self.dark_color_scheme = selected;
        self.legacy_color_scheme_missing = false;
    }

    pub(super) fn validated(mut self) -> AppResult<Self> {
        if self.background_command_notify_seconds > 3600 {
            return Err(AppError::invalid("The background command notification limit cannot exceed 3600 seconds"));
        }
        if !self.minimum_contrast.is_finite() || !(1.0..=21.0).contains(&self.minimum_contrast) {
            return Err(AppError::invalid("The minimum terminal contrast must be between 1.0 and 21.0"));
        }
        if self.font_fallbacks.len() > 8 {
            return Err(AppError::invalid("At most 8 terminal fallback fonts are allowed"));
        }
        for family in &mut self.font_fallbacks {
            if family.chars().any(char::is_control) {
                return Err(AppError::invalid("A terminal fallback font cannot contain control characters"));
            }
            *family = family.trim().to_owned();
            if family.is_empty() || family.chars().count() > 128 {
                return Err(AppError::invalid("A terminal fallback font cannot be empty or exceed 128 characters"));
            }
        }
        if self.custom_color_schemes.len() > 32 {
            return Err(AppError::invalid("At most 32 custom terminal palettes are allowed"));
        }
        let mut ids = HashSet::with_capacity(self.custom_color_schemes.len());
        for scheme in &mut self.custom_color_schemes {
            scheme.id = scheme.id.trim().to_owned();
            if scheme.id.is_empty() || !ids.insert(scheme.id.clone()) {
                return Err(AppError::invalid("A custom terminal palette ID cannot be empty or duplicated"));
            }
            if [&scheme.foreground, &scheme.background, &scheme.cursor]
                .into_iter()
                .chain(scheme.ansi.iter())
                .any(|color| !is_hex_color(color))
            {
                return Err(AppError::invalid("Custom terminal colors must use #RRGGBB"));
            }
        }
        self.custom_color_scheme_id = self
            .custom_color_scheme_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        if self
            .custom_color_scheme_id
            .as_ref()
            .is_some_and(|id| !ids.contains(id))
        {
            return Err(AppError::invalid("The referenced custom terminal palette does not exist"));
        }
        self.inline_suggestion = self.inline_suggestion.normalized();
        super::advanced::normalize_icon(&mut self.open_tab_icon);
        self.keyword_highlights = self.keyword_highlights.validated()?;
        Ok(self)
    }
}

fn default_enabled() -> bool {
    true
}

fn default_background_command_notify_seconds() -> u32 {
    10
}

fn default_minimum_contrast() -> f32 {
    1.0
}

fn is_hex_color(color: &str) -> bool {
    let bytes = color.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

fn validate_keyword_regex(pattern: &str) -> AppResult<()> {
    if pattern.contains("(?=")
        || pattern.contains("(?!")
        || pattern.contains("(?<=")
        || pattern.contains("(?<!")
        || pattern.contains("\\1")
        || pattern.contains("\\2")
        || pattern.contains("\\k")
    {
        return Err(AppError::invalid("Keyword regular expressions do not support look-around or back-references"));
    }
    let regex = Regex::new(pattern).map_err(|_| AppError::invalid("The keyword regular expression is invalid"))?;
    const PROBES: [&str; 6] = ["", "a", "0", " ", "Medium", "ERROR"];
    if PROBES.iter().any(|probe| {
        regex
            .find_iter(probe)
            .any(|matched| matched.start() == matched.end())
    }) {
        return Err(AppError::invalid("A keyword regular expression cannot match empty text"));
    }
    Ok(())
}

fn normalize_color_pair(pair: &mut TerminalKeywordHighlightColorPair) -> AppResult<()> {
    normalize_hex_color(&mut pair.foreground)?;
    normalize_hex_color(&mut pair.background)
}

fn normalize_hex_color(color: &mut Option<String>) -> AppResult<()> {
    let Some(value) = color.as_mut() else {
        return Ok(());
    };
    *value = value.trim().to_ascii_uppercase();
    if value.is_empty() {
        *color = None;
        return Ok(());
    }
    if value.len() != 7
        || !value.starts_with('#')
        || !value[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(AppError::invalid("Keyword colors must use #RRGGBB"));
    }
    Ok(())
}

fn has_custom_color(pair: &TerminalKeywordHighlightColorPair) -> bool {
    pair.foreground.is_some() || pair.background.is_some()
}

#[cfg(test)]
#[path = "../../../tests/unit/terminal_settings_wp1b.rs"]
mod wp1b_tests;
