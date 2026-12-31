use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopNotificationSettings {
    pub enabled: bool,
    pub background_only: bool,
    pub important_only: bool,
    pub min_duration_ms: u32,
    pub throttle_ms: u32,
}

impl Default for DesktopNotificationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            background_only: true,
            important_only: false,
            min_duration_ms: 10_000,
            throttle_ms: 30_000,
        }
    }
}

impl DesktopNotificationSettings {
    pub(super) fn normalized(mut self) -> Self {
        self.min_duration_ms = self.min_duration_ms.clamp(1_000, 120_000);
        self.throttle_ms = self.throttle_ms.min(600_000);
        self
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SftpPerformanceSettings {
    pub global_transfers: usize,
    pub host_transfers: usize,
    pub pipeline_depth: usize,
    pub packet_bytes: u32,
    pub idle_timeout_seconds: u16,
}

impl Default for SftpPerformanceSettings {
    fn default() -> Self {
        Self {
            global_transfers: 4,
            host_transfers: 2,
            pipeline_depth: 8,
            packet_bytes: 256 * 1024,
            idle_timeout_seconds: 180,
        }
    }
}

impl SftpPerformanceSettings {
    pub(super) fn normalized(mut self) -> Self {
        self.global_transfers = self.global_transfers.clamp(1, 16);
        self.host_transfers = self.host_transfers.clamp(1, 8).min(self.global_transfers);
        self.pipeline_depth = self.pipeline_depth.clamp(1, 256);
        self.packet_bytes = self.packet_bytes.clamp(32 * 1024, 256 * 1024);
        self.idle_timeout_seconds = self.idle_timeout_seconds.clamp(30, 3600);
        self
    }
}

/// The group of connected serial ports in the host list.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct SerialPortSettings {
    pub show_group: bool,
    /// Name of the group in the host list; empty means the usual one.
    pub group_name: String,
    /// A Lucide icon before the name; empty means none.
    pub group_icon: String,
    /// Pinned: above the other groups. Otherwise below them.
    pub group_pinned: bool,
    /// An open tab connects again when its device comes back.
    pub auto_reconnect: bool,
    pub default_speed: u32,
    /// How long an RX or TX lamp stays lit, in milliseconds.
    pub lamp_blink: u32,
    /// Shows how many bytes pass every second next to the lamps of an open port.
    pub show_data_rate: bool,
    /// Speeds chosen for particular ports, such as `COM16`.
    pub speeds: BTreeMap<String, u32>,
}

/// Speeds offered in menus; any other value from 300 to 4000000 can be typed in a saved host.
pub const SERIAL_SPEEDS: [u32; 17] = [
    1_200, 2_400, 4_800, 9_600, 19_200, 38_400, 57_600, 74_880, 115_200, 230_400, 250_000, 460_800,
    500_000, 921_600, 1_500_000, 2_000_000, 3_000_000,
];
const MAX_REMEMBERED_SPEEDS: usize = 128;
pub const SERIAL_LAMP_BLINK: std::ops::RangeInclusive<u32> = 10..=1_000;

impl Default for SerialPortSettings {
    fn default() -> Self {
        Self {
            show_group: false,
            group_name: String::new(),
            group_icon: "cable".to_owned(),
            group_pinned: true,
            auto_reconnect: true,
            default_speed: 115_200,
            lamp_blink: 20,
            show_data_rate: false,
            speeds: BTreeMap::new(),
        }
    }
}

impl SerialPortSettings {
    pub fn speed_of(&self, port: &str) -> u32 {
        self.speeds.get(port).copied().unwrap_or(self.default_speed)
    }

    pub(super) fn normalized(mut self) -> Self {
        let valid = |speed: &u32| (300..=4_000_000).contains(speed);
        if !valid(&self.default_speed) {
            self.default_speed = Self::default().default_speed;
        }
        self.lamp_blink = self
            .lamp_blink
            .clamp(*SERIAL_LAMP_BLINK.start(), *SERIAL_LAMP_BLINK.end());
        self.speeds.retain(|port, speed| {
            valid(speed) && !port.trim().is_empty() && !port.chars().any(char::is_control)
        });
        while self.speeds.len() > MAX_REMEMBERED_SPEEDS {
            self.speeds.pop_first();
        }
        normalize_group(&mut self.group_name, &mut self.group_icon);
        self
    }
}

/// The name keeps spaces at its ends, because the user may be in the middle of typing.
fn normalize_group(name: &mut String, icon: &mut String) {
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        name.clear();
    }
    normalize_icon(icon);
}

pub(super) fn normalize_icon(icon: &mut String) {
    let valid = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    if icon.len() > 64 || !icon.bytes().all(valid) {
        icon.clear();
    }
}

/// A colour written as `#RRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(into = "String")]
pub struct HexColor(pub u32);

impl HexColor {
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.trim().strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok().map(Self)
    }
}

impl From<HexColor> for String {
    fn from(color: HexColor) -> Self {
        format!("#{:06X}", color.0)
    }
}

/// A colour with a mistake counts as not chosen, so it cannot spoil the whole file.
fn lenient_color<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<HexColor>, D::Error> {
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.as_deref().and_then(HexColor::parse))
}

macro_rules! custom_palette {
    ($($(#[$note:meta])* $field:ident $role:ident,)*) => {
        /// Colours chosen for the `custom` palette; the others come from the usual one.
        #[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
        #[serde(rename_all = "camelCase", default)]
        pub struct CustomPalette {
            $(
                $(#[$note])*
                #[serde(deserialize_with = "lenient_color", skip_serializing_if = "Option::is_none")]
                pub $field: Option<HexColor>,
            )*
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum AppColorRole { $($role,)* }

        impl AppColorRole {
            pub const ALL: &'static [Self] = &[$(Self::$role,)*];

            pub const fn id(self) -> &'static str {
                match self { $(Self::$role => stringify!($field),)* }
            }
        }

        impl CustomPalette {
            pub fn get(&self, role: AppColorRole) -> Option<HexColor> {
                match role { $(AppColorRole::$role => self.$field,)* }
            }

            pub fn set(&mut self, role: AppColorRole, color: Option<HexColor>) {
                match role { $(AppColorRole::$role => self.$field = color,)* }
            }
        }
    };
}

custom_palette! {
    background Background,
    /// The host list and the bars at the edges.
    sidebar Sidebar,
    /// Windows, menus and groups of settings.
    panel Panel,
    foreground Text,
    muted MutedText,
    accent Accent,
    /// The main buttons and switches.
    primary Button,
    border Border,
}

/// The `custom` palette, separately for the dark and the light mode.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct CustomAppColors {
    pub dark: CustomPalette,
    pub light: CustomPalette,
}

impl CustomAppColors {
    pub fn mode(&self, dark: bool) -> &CustomPalette {
        if dark { &self.dark } else { &self.light }
    }

    pub fn mode_mut(&mut self, dark: bool) -> &mut CustomPalette {
        if dark { &mut self.dark } else { &mut self.light }
    }
}

/// The order of the host list set with the mouse.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct HostListSettings {
    /// Ids of groups, hosts and local terminals. Those not listed come after them.
    pub order: Vec<String>,
}

const MAX_HOST_LIST_ORDER: usize = 8_192;

impl HostListSettings {
    /// Puts neighbours of one group, or the groups themselves, in this order.
    pub fn place(&mut self, ids: Vec<String>) {
        self.order.retain(|id| !ids.contains(id));
        self.order.extend(ids);
    }

    pub(super) fn normalized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.order.retain(|id| {
            !id.is_empty()
                && id.len() <= 256
                && !id.chars().any(char::is_control)
                && seen.insert(id.clone())
        });
        let surplus = self.order.len().saturating_sub(MAX_HOST_LIST_ORDER);
        self.order.drain(..surplus);
        self
    }
}

/// Phones with Android in the host list, reached with the `adb` program of the user.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct AndroidSettings {
    pub show_devices: bool,
    /// Name of the group in the host list; empty means the usual one.
    pub group_name: String,
    /// A Lucide icon before the name; empty means none.
    pub group_icon: String,
    /// Pinned: above the other groups. Otherwise below them.
    pub group_pinned: bool,
    /// How long an RX or TX lamp stays lit, in milliseconds.
    pub lamp_blink: u32,
    /// Shows how many bytes pass every second next to the lamps of an open phone.
    pub show_data_rate: bool,
    /// The `adb` file or its folder; when empty, the program looks for it.
    pub adb_path: String,
}

impl Default for AndroidSettings {
    fn default() -> Self {
        Self {
            show_devices: false,
            group_name: String::new(),
            group_icon: "smartphone".to_owned(),
            group_pinned: true,
            lamp_blink: 20,
            show_data_rate: false,
            adb_path: String::new(),
        }
    }
}

impl AndroidSettings {
    pub(super) fn normalized(mut self) -> Self {
        // Windows copies a path together with quotation marks.
        self.adb_path = self.adb_path.trim().trim_matches('"').trim().to_owned();
        if self.adb_path.len() > 1024 || self.adb_path.chars().any(char::is_control) {
            self.adb_path.clear();
        }
        self.lamp_blink = self
            .lamp_blink
            .clamp(*SERIAL_LAMP_BLINK.start(), *SERIAL_LAMP_BLINK.end());
        normalize_group(&mut self.group_name, &mut self.group_icon);
        self
    }
}

/// What happens when the program starts and when its window is closed.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct StartupSettings {
    /// Opens the tabs of the last run again. When off, they are not saved either.
    pub restore_tabs: bool,
    /// The X of the window hides it in the tray; when off, the program ends.
    pub close_to_tray: bool,
}

impl Default for StartupSettings {
    fn default() -> Self {
        Self {
            restore_tabs: true,
            close_to_tray: true,
        }
    }
}

/// When a vault protected by a master password or a security key locks itself.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultSettings {
    /// Minutes without use; 0 keeps the vault open until the program ends.
    pub lock_after_minutes: u32,
    /// Also when Windows locks its screen or the computer goes to sleep.
    pub lock_with_screen: bool,
}

/// Times offered in the settings, in minutes; 0 means until the program ends.
pub const VAULT_LOCK_TIMES: [u32; 7] = [15, 30, 60, 4 * 60, 8 * 60, 12 * 60, 0];

impl Default for VaultSettings {
    fn default() -> Self {
        Self {
            lock_after_minutes: 60,
            lock_with_screen: false,
        }
    }
}

impl VaultSettings {
    pub(super) fn normalized(mut self) -> Self {
        self.lock_after_minutes = self.lock_after_minutes.min(24 * 60);
        self
    }
}

/// The log of the program itself, for finding faults; recordings of terminals are separate.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProgramLogSettings {
    pub enabled: bool,
    /// Older files are deleted, also those from the time when the log was on.
    pub keep_days: u16,
}

/// Numbers of days offered in the settings.
pub const PROGRAM_LOG_DAYS: [u16; 7] = [1, 2, 3, 5, 7, 14, 30];

impl Default for ProgramLogSettings {
    fn default() -> Self {
        Self { enabled: false, keep_days: 5 }
    }
}

impl ProgramLogSettings {
    pub(super) fn normalized(mut self) -> Self {
        self.keep_days = self.keep_days.clamp(1, 365);
        self
    }
}

/// New versions of the program.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSettings {
    pub check_automatically: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            check_automatically: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkbenchLayoutSettings {
    pub host_sidebar_collapsed: bool,
    pub host_sidebar_width: u16,
    #[serde(deserialize_with = "known_id_map")]
    pub dock_panel_widths: BTreeMap<ToolRailToolId, u16>,
    pub top_panel_height: u16,
    pub bottom_panel_height: u16,
}

impl Default for WorkbenchLayoutSettings {
    fn default() -> Self {
        Self {
            host_sidebar_collapsed: false,
            host_sidebar_width: 220,
            dock_panel_widths: BTreeMap::new(),
            top_panel_height: 240,
            bottom_panel_height: 240,
        }
    }
}

impl WorkbenchLayoutSettings {
    pub(super) fn normalized(mut self) -> Self {
        self.host_sidebar_width = self.host_sidebar_width.clamp(168, 360);
        for width in self.dock_panel_widths.values_mut() {
            *width = (*width).clamp(130, 1_360);
        }
        self.top_panel_height = self.top_panel_height.clamp(180, 4_000);
        self.bottom_panel_height = self.bottom_panel_height.clamp(180, 4_000);
        self
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolRailToolId {
    Context,
    Sftp,
    Containers,
    Snippets,
    Tmux,
    Ports,
    System,
    Logs,
}

impl ToolRailToolId {
    pub fn from_id(value: &str) -> Option<Self> {
        Some(match value {
            "context" => Self::Context,
            "sftp" => Self::Sftp,
            "containers" => Self::Containers,
            "snippets" => Self::Snippets,
            "tmux" => Self::Tmux,
            "ports" => Self::Ports,
            "system" => Self::System,
            "logs" => Self::Logs,
            _ => return None,
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Sftp => "sftp",
            Self::Containers => "containers",
            Self::Snippets => "snippets",
            Self::Tmux => "tmux",
            Self::Ports => "ports",
            Self::System => "system",
            Self::Logs => "logs",
        }
    }
}

impl Serialize for ToolRailToolId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

trait SettingsId: Sized + Ord {
    fn from_settings_id(value: &str) -> Option<Self>;
}

impl SettingsId for ToolRailToolId {
    fn from_settings_id(value: &str) -> Option<Self> {
        Self::from_id(value)
    }
}

impl SettingsId for ToolbarItemId {
    fn from_settings_id(value: &str) -> Option<Self> {
        Self::from_id(value)
    }
}

fn known_ids<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: SettingsId,
{
    Ok(Vec::<String>::deserialize(deserializer)?
        .iter()
        .filter_map(|value| T::from_settings_id(value))
        .collect())
}

fn known_id_map<'de, D, T, V>(deserializer: D) -> Result<BTreeMap<T, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: SettingsId,
    V: Deserialize<'de>,
{
    Ok(BTreeMap::<String, V>::deserialize(deserializer)?
        .into_iter()
        .filter_map(|(key, value)| Some((T::from_settings_id(&key)?, value)))
        .collect())
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ToolRailPanelPlacement {
    #[default]
    Attached,
    Left,
    Top,
    Bottom,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkbenchActionItemId {
    ToggleHostSidebar,
    CommandPalette,
    Settings,
    CreateHost,
    SftpWorkbench,
    KeyVault,
}

impl WorkbenchActionItemId {
    pub fn from_id(value: &str) -> Option<Self> {
        match value {
            "toggleHostSidebar" => Some(Self::ToggleHostSidebar),
            "commandPalette" => Some(Self::CommandPalette),
            "settings" => Some(Self::Settings),
            "createHost" => Some(Self::CreateHost),
            "sftpWorkbench" => Some(Self::SftpWorkbench),
            "keyVault" => Some(Self::KeyVault),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToggleHostSidebar => "toggleHostSidebar",
            Self::CommandPalette => "commandPalette",
            Self::Settings => "settings",
            Self::CreateHost => "createHost",
            Self::SftpWorkbench => "sftpWorkbench",
            Self::KeyVault => "keyVault",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolbarZone {
    TopLeft,
    TopRight,
    LeftBottom,
    LeftBottomRight,
    #[default]
    RightMain,
    RightBottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolbarItemId {
    Action(WorkbenchActionItemId),
    Tool(ToolRailToolId),
}

impl ToolbarItemId {
    pub fn from_id(value: &str) -> Option<Self> {
        if let Some(action) = WorkbenchActionItemId::from_id(value) {
            return Some(Self::Action(action));
        }
        ToolRailToolId::from_id(value).map(Self::Tool)
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Action(action) => action.as_str(),
            Self::Tool(tool) => tool.as_str(),
        }
    }

    pub fn default_toolbar_order() -> Vec<Self> {
        vec![
            Self::Action(WorkbenchActionItemId::ToggleHostSidebar),
            Self::Action(WorkbenchActionItemId::KeyVault),
            Self::Action(WorkbenchActionItemId::SftpWorkbench),
            Self::Action(WorkbenchActionItemId::CommandPalette),
            Self::Action(WorkbenchActionItemId::Settings),
            Self::Action(WorkbenchActionItemId::CreateHost),
            Self::Tool(ToolRailToolId::Sftp),
            Self::Tool(ToolRailToolId::Snippets),
            Self::Tool(ToolRailToolId::Tmux),
            Self::Tool(ToolRailToolId::Ports),
            Self::Tool(ToolRailToolId::System),
            Self::Tool(ToolRailToolId::Logs),
            Self::Tool(ToolRailToolId::Containers),
        ]
    }

    pub fn default_zone(&self) -> ToolbarZone {
        match self {
            Self::Action(WorkbenchActionItemId::ToggleHostSidebar) => ToolbarZone::TopLeft,
            Self::Action(
                WorkbenchActionItemId::KeyVault
                | WorkbenchActionItemId::SftpWorkbench
                | WorkbenchActionItemId::CommandPalette,
            ) => ToolbarZone::TopRight,
            Self::Action(WorkbenchActionItemId::Settings) => ToolbarZone::LeftBottom,
            Self::Action(WorkbenchActionItemId::CreateHost) => ToolbarZone::LeftBottomRight,
            Self::Tool(ToolRailToolId::Logs) => ToolbarZone::RightBottom,
            Self::Tool(_) => ToolbarZone::RightMain,
        }
    }

    pub fn allows_zone(&self, zone: ToolbarZone) -> bool {
        !matches!(
            (self, zone),
            (
                Self::Action(WorkbenchActionItemId::ToggleHostSidebar),
                ToolbarZone::LeftBottom | ToolbarZone::LeftBottomRight
            )
        )
    }
}

impl From<WorkbenchActionItemId> for ToolbarItemId {
    fn from(action: WorkbenchActionItemId) -> Self {
        Self::Action(action)
    }
}

impl From<ToolRailToolId> for ToolbarItemId {
    fn from(tool: ToolRailToolId) -> Self {
        Self::Tool(tool)
    }
}

impl Serialize for ToolbarItemId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ToolRailSettings {
    #[serde(
        default = "ToolbarItemId::default_toolbar_order",
        deserialize_with = "known_ids"
    )]
    pub order: Vec<ToolbarItemId>,
    #[serde(default, deserialize_with = "known_ids")]
    pub hidden: Vec<ToolbarItemId>,
    #[serde(default, deserialize_with = "known_id_map")]
    pub zones: BTreeMap<ToolbarItemId, ToolbarZone>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "known_ids"
    )]
    pub bottom: Vec<ToolRailToolId>,
    #[serde(
        default = "default_panel_placements",
        deserialize_with = "known_id_map"
    )]
    pub panel_placements: BTreeMap<ToolRailToolId, ToolRailPanelPlacement>,
}

impl Default for ToolRailSettings {
    fn default() -> Self {
        Self {
            order: ToolbarItemId::default_toolbar_order(),
            hidden: Vec::new(),
            zones: default_toolbar_zones(),
            bottom: Vec::new(),
            panel_placements: default_panel_placements(),
        }
    }
}

impl ToolRailSettings {
    pub fn effective_zone(&self, item: ToolbarItemId) -> ToolbarZone {
        let zone = self
            .zones
            .get(&item)
            .copied()
            .unwrap_or_else(|| item.default_zone());
        if item.allows_zone(zone) {
            zone
        } else {
            item.default_zone()
        }
    }

    pub fn effective_panel_placement(&self, tool: ToolRailToolId) -> ToolRailPanelPlacement {
        self.panel_placements
            .get(&tool)
            .copied()
            .unwrap_or_default()
    }

    pub fn is_hidden(&self, item: ToolbarItemId) -> bool {
        self.hidden.contains(&item)
    }

    pub fn reorder_drop_onto(
        &mut self,
        source: ToolbarItemId,
        target: ToolbarItemId,
        target_zone: ToolbarZone,
    ) -> bool {
        if source == target
            || matches!(source, ToolbarItemId::Tool(ToolRailToolId::Context))
            || !source.allows_zone(target_zone)
        {
            return false;
        }

        let before = self.clone();
        if !self.order.contains(&source) {
            self.order.push(source);
        }
        if !self.order.contains(&target) {
            self.order.push(target);
        }

        let same_visible_zone =
            !self.is_hidden(source) && self.effective_zone(source) == target_zone;
        let source_was_before_target = match (
            self.order.iter().position(|item| *item == source),
            self.order.iter().position(|item| *item == target),
        ) {
            (Some(source_idx), Some(target_idx)) => source_idx < target_idx,
            _ => false,
        };

        self.hidden.retain(|candidate| *candidate != source);
        self.zones.insert(source, target_zone);
        self.order.retain(|candidate| *candidate != source);

        if let Some(target_idx) = self.order.iter().position(|item| *item == target) {
            let insert_idx = if same_visible_zone && source_was_before_target {
                target_idx + 1
            } else {
                target_idx
            };
            self.order.insert(insert_idx, source);
        } else {
            self.order.push(source);
        }

        *self != before
    }

    pub fn reorder_drop_at_zone_end(
        &mut self,
        source: ToolbarItemId,
        target_zone: ToolbarZone,
    ) -> bool {
        if matches!(source, ToolbarItemId::Tool(ToolRailToolId::Context))
            || !source.allows_zone(target_zone)
        {
            return false;
        }

        let already_last_visible_in_zone =
            !self.is_hidden(source)
                && self.effective_zone(source) == target_zone
                && self.order.contains(&source)
                && self.order.iter().rev().find(|item| {
                    !self.is_hidden(**item) && self.effective_zone(**item) == target_zone
                }) == Some(&source);
        if already_last_visible_in_zone {
            return false;
        }

        let before = self.clone();
        self.hidden.retain(|candidate| *candidate != source);
        self.zones.insert(source, target_zone);
        self.order.retain(|candidate| *candidate != source);

        let last_visible_idx = self
            .order
            .iter()
            .rposition(|item| !self.is_hidden(*item) && self.effective_zone(*item) == target_zone);
        match last_visible_idx {
            Some(index) => self.order.insert(index + 1, source),
            None => self.order.push(source),
        }

        *self != before
    }

    pub(super) fn normalized(mut self) -> Self {

        let mut order = Vec::new();
        for item in self.order {
            if !order.contains(&item) {
                order.push(item);
            }
        }
        // Settings of older versions do not know the padlock; it goes to its usual neighbour.
        let padlock = ToolbarItemId::Action(WorkbenchActionItemId::KeyVault);
        let neighbour = ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench);
        if !order.contains(&padlock)
            && let Some(position) = order.iter().position(|item| *item == neighbour)
        {
            order.insert(position, padlock);
        }
        for item in ToolbarItemId::default_toolbar_order() {
            if !order.contains(&item) {
                order.push(item);
            }
        }

        let mut hidden = Vec::new();
        for item in self.hidden {
            if order.contains(&item) && !hidden.contains(&item)
            {
                hidden.push(item);
            }
        }

        let mut zones = default_toolbar_zones();
        if self.zones.is_empty() && !self.bottom.is_empty() {
            for (item, zone) in &mut zones {
                if matches!(item, ToolbarItemId::Tool(_)) && *zone == ToolbarZone::RightBottom {
                    *zone = ToolbarZone::RightMain;
                }
            }
        }
        for tool in self.bottom {
            let item = ToolbarItemId::Tool(tool);
            if order.contains(&item) && !self.zones.contains_key(&item)
            {
                zones.insert(item, ToolbarZone::RightBottom);
            }
        }
        for (item, zone) in self.zones {
            if order.contains(&item) {
                zones.insert(item, zone);
            }
        }
        for (item, zone) in &mut zones {
            if !item.allows_zone(*zone) {
                *zone = item.default_zone();
            }
        }

        let mut placements = default_panel_placements();
        for (tool, placement) in self.panel_placements {
            if order.contains(&ToolbarItemId::Tool(tool))
                || matches!(tool, ToolRailToolId::Context)
            {
                placements.insert(tool, placement);
            }
        }

        self.order = order;
        self.hidden = hidden;
        self.zones = zones;
        self.bottom = Vec::new();
        self.panel_placements = placements;
        self
    }
}

fn default_toolbar_zones() -> BTreeMap<ToolbarItemId, ToolbarZone> {
    ToolbarItemId::default_toolbar_order()
        .into_iter()
        .map(|item| (item, item.default_zone()))
        .collect()
}

fn default_panel_placements() -> BTreeMap<ToolRailToolId, ToolRailPanelPlacement> {
    default_tool_rail_order()
        .into_iter()
        .map(|tool| (tool, ToolRailPanelPlacement::Attached))
        .collect()
}

fn default_tool_rail_order() -> Vec<ToolRailToolId> {
    vec![
        ToolRailToolId::Sftp,
        ToolRailToolId::Snippets,
        ToolRailToolId::Tmux,
        ToolRailToolId::Ports,
        ToolRailToolId::System,
        ToolRailToolId::Logs,
        ToolRailToolId::Containers,
    ]
}

#[cfg(test)]
mod host_list_tests {
    use super::HostListSettings;

    #[test]
    fn placed_entries_keep_the_others_and_never_repeat() {
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let mut list = HostListSettings { order: ids(&["a", "b", "x"]) };
        list.place(ids(&["b", "a", "new"]));
        assert_eq!(list.order, ["x", "b", "a", "new"]);

        let list = HostListSettings { order: ids(&["a", "", "a", "bad\n"]) };
        assert_eq!(list.normalized().order, ["a"]);
    }
}
