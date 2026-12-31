//! Settings, their fields and checks; reading and writing files belongs to the infrastructure.

use dustterm_domain::preferences::ConfigRevision;
use serde::{Deserialize, Serialize};

use crate::{AppError, AppResult};

mod advanced;
mod keybindings;
mod terminal;

use self::keybindings::default_keybindings;
pub use advanced::{
    AndroidSettings, AppColorRole, CustomAppColors, CustomPalette, HexColor, HostListSettings, DesktopNotificationSettings, PROGRAM_LOG_DAYS, ProgramLogSettings, SERIAL_LAMP_BLINK, SERIAL_SPEEDS, SerialPortSettings, StartupSettings, UpdateSettings, VAULT_LOCK_TIMES,
    VaultSettings,
    SftpPerformanceSettings, ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId,
    ToolbarItemId, ToolbarZone, WorkbenchActionItemId, WorkbenchLayoutSettings,
};
pub use keybindings::{KeybindingPreference, KeybindingScope};
pub use terminal::{
    CustomTerminalColorScheme, MAX_KEYWORD_HIGHLIGHT_RULES, TerminalBellMode, TerminalColorScheme,
    TerminalCommandSuggestionMenuShortcut, TerminalCommandSuggestionPresentation,
    TerminalCommandSuggestionRemoteRefresh, TerminalCursorStyle, TerminalFontWeight,
    TerminalInlineSuggestionAcceptKey, TerminalInlineSuggestionProviderSettings,
    TerminalInlineSuggestionSettings, TerminalKeywordHighlightColorPair,
    TerminalKeywordHighlightCustomColors, TerminalKeywordHighlightMatchMode,
    TerminalKeywordHighlightRule, TerminalKeywordHighlightSettings, TerminalKeywordHighlightStyle,
    TerminalKeywordTriggerAction, TerminalRightClickBehavior, TerminalSettings,
};
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsSnapshot {
    pub theme_mode: ThemeMode,
    #[serde(default)]
    pub app_color_scheme: AppColorScheme,
    #[serde(default)]
    pub custom_app_colors: CustomAppColors,
    pub interface_language: InterfaceLanguage,
    pub interface_density: InterfaceDensity,
    /// Size of the whole interface in percent; the terminal font keeps its own size.
    #[serde(default = "default_interface_scale")]
    pub interface_scale: u16,
    /// Font of the interface; empty is the font of the system.
    #[serde(default)]
    pub interface_font: String,
    pub background_enabled: bool,
    pub background_fit: BackgroundFit,
    pub background_image_path: String,
    pub background_opacity: u8,
    pub window_opacity: u8,
    #[serde(default)]
    pub window_backdrop: WindowBackdrop,
    pub terminal: TerminalSettings,
    pub keybindings: Vec<KeybindingPreference>,
    pub desktop_notifications: DesktopNotificationSettings,
    pub sftp: SftpPerformanceSettings,
    #[serde(default)]
    pub serial_ports: SerialPortSettings,
    #[serde(default)]
    pub android: AndroidSettings,
    #[serde(default)]
    pub host_list: HostListSettings,
    #[serde(default)]
    pub startup: StartupSettings,
    #[serde(default)]
    pub vault: VaultSettings,
    pub updates: UpdateSettings,
    #[serde(default)]
    pub program_log: ProgramLogSettings,
    pub tool_rail: ToolRailSettings,
    pub workbench_layout: WorkbenchLayoutSettings,
}

/// Smallest and largest interface size in percent.
pub const MIN_INTERFACE_SCALE: u16 = 80;
pub const MAX_INTERFACE_SCALE: u16 = 200;

/// Normal interface size.
pub const fn default_interface_scale() -> u16 {
    100
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::Dark,
            app_color_scheme: AppColorScheme::default(),
            custom_app_colors: CustomAppColors::default(),
            interface_language: InterfaceLanguage::System,
            interface_density: InterfaceDensity::Compact,
            interface_scale: default_interface_scale(),
            interface_font: String::new(),
            background_enabled: false,
            background_fit: BackgroundFit::Cover,
            background_image_path: String::new(),
            background_opacity: 100,
            window_opacity: 100,
            window_backdrop: WindowBackdrop::default(),
            terminal: TerminalSettings::default(),
            keybindings: default_keybindings(),
            desktop_notifications: DesktopNotificationSettings::default(),
            sftp: SftpPerformanceSettings::default(),
            serial_ports: SerialPortSettings::default(),
            android: AndroidSettings::default(),
            host_list: HostListSettings::default(),
            startup: StartupSettings::default(),
            vault: VaultSettings::default(),
            updates: UpdateSettings::default(),
            program_log: ProgramLogSettings::default(),
            tool_rail: ToolRailSettings::default(),
            workbench_layout: WorkbenchLayoutSettings::default(),
        }
    }
}

impl SettingsSnapshot {
    pub fn validated(mut self) -> AppResult<Self> {
        self.background_image_path = self.background_image_path.trim().to_owned();
        if self.background_image_path.len() > 1024 {
            return Err(AppError::invalid("The background image path cannot exceed 1024 characters"));
        }
        self.background_opacity = self.background_opacity.min(100);
        self.window_opacity = self.window_opacity.clamp(35, 100);
        self.interface_scale = self
            .interface_scale
            .clamp(MIN_INTERFACE_SCALE, MAX_INTERFACE_SCALE);
        self.interface_font = self.interface_font.trim().to_owned();
        if self.interface_font.len() > 160 {
            self.interface_font.clear();
        }
        self.terminal.font_family = self.terminal.font_family.trim().to_owned();
        if self.terminal.font_family.is_empty() || self.terminal.font_family.len() > 160 {
            return Err(AppError::invalid("The terminal font configuration is invalid"));
        }
        if !(10..=24).contains(&self.terminal.font_size) {
            return Err(AppError::invalid("The terminal font size must be between 10 and 24"));
        }
        if !(1.0..=1.8).contains(&self.terminal.line_height) {
            return Err(AppError::invalid("The terminal line height must be between 1.0 and 1.8"));
        }
        if !(1_000..=50_000).contains(&self.terminal.scrollback) {
            return Err(AppError::invalid("The scrollback must be between 1000 and 50000 lines"));
        }
        self.terminal = self.terminal.validated()?;
        self.desktop_notifications = self.desktop_notifications.normalized();
        self.sftp = self.sftp.normalized();
        self.serial_ports = self.serial_ports.normalized();
        self.android = self.android.normalized();
        self.host_list = self.host_list.normalized();
        self.vault = self.vault.normalized();
        self.program_log = self.program_log.normalized();
        self.tool_rail = self.tool_rail.normalized();
        self.workbench_layout = self.workbench_layout.normalized();
        // Older settings still list these removed shortcuts; their keys have to be free again.
        self.keybindings.retain(|binding| {
            !matches!(binding.action.as_str(), "tool.agentLauncher" | "workspace.commandPalette")
        });
        let mut actions = std::collections::BTreeSet::new();
        if self.keybindings.iter().any(|binding| {
            binding.action.trim().is_empty()
                || binding.binding.len() > 128
                || binding.windows_binding.len() > 128
                || binding.mac_binding.len() > 128
                || binding
                    .linux_binding
                    .as_ref()
                    .is_some_and(|value| value.len() > 128)
                || !actions.insert(binding.action.clone())
        }) {
            return Err(AppError::invalid("The shortcut configuration is duplicated or too long"));
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AppColorScheme {
    // Settings copied from Kerminal use its name for this palette.
    #[default]
    #[serde(alias = "kerminal")]
    Dustterm,
    #[serde(rename = "jetbrains")]
    JetBrains,
    Fleet,
    Xcode,
    Claude,
    #[serde(rename = "vscode")]
    VsCode,
    /// Colours of the user, in `custom_app_colors`.
    Custom,
}

impl AppColorScheme {
    pub const ALL: [Self; 7] = [
        Self::Dustterm,
        Self::JetBrains,
        Self::Fleet,
        Self::Xcode,
        Self::Claude,
        Self::VsCode,
        Self::Custom,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dustterm => "dustterm",
            Self::JetBrains => "jetbrains",
            Self::Fleet => "fleet",
            Self::Xcode => "xcode",
            Self::Claude => "claude",
            Self::VsCode => "vscode",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InterfaceLanguage {
    /// Chinese was removed from this build; a saved Chinese choice follows the system.
    #[default]
    #[serde(alias = "zhCn")]
    System,
    EnUs,
    PlPl,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InterfaceDensity {
    #[default]
    Compact,
    Comfortable,
    Spacious,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundFit {
    #[default]
    Cover,
    Contain,
    Tile,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowBackdrop {
    #[default]
    Blurred,
    Transparent,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VersionedSettings {
    pub settings: SettingsSnapshot,
    pub revision: Option<ConfigRevision>,
}
