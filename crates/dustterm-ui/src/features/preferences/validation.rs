//! Checks the settings form while typing.

use std::collections::BTreeMap;

use gpui_kit::Keystroke;

use crate::keybindings::{
    CompiledKeybindings, KeybindingAction, KeybindingDiagnosticKind,
    KeybindingPlatform as RuntimeKeybindingPlatform,
};
use dustterm_application::preferences::{
    KeybindingPreference, KeybindingScope, ProfileDraft, SettingsSnapshot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardPlatform {
    Windows,
    Linux,
    Mac,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsIssue {
    pub kind: SettingsIssueKind,
    pub actions: Vec<String>,
    pub message: String,
}

impl SettingsIssue {
    pub const fn blocks_save(&self) -> bool {
        !matches!(
            self.kind,
            SettingsIssueKind::UnknownKeybindingAction
                | SettingsIssueKind::TerminalReservedKeybinding
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsIssueKind {
    InvalidFontFamily,
    InvalidFontSize,
    InvalidBackgroundPath,
    InvalidWindowOpacity,
    InvalidLineHeight,
    InvalidScrollback,
    InvalidKeybinding,
    KeybindingCollision,
    UnknownKeybindingAction,
    TerminalReservedKeybinding,
    DuplicateAction,
    InvalidKeywordRule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileIssue {
    pub kind: ProfileIssueKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileIssueKind {
    InvalidName,
    InvalidShell,
    InvalidProcessValue,
    InvalidEnvironmentSize,
}

pub type SettingsDraft = SettingsSnapshot;

pub type KeybindingDraft = KeybindingPreference;

pub(super) fn binding_for_platform(
    binding: &KeybindingPreference,
    platform: KeyboardPlatform,
) -> String {
    match platform {
        KeyboardPlatform::Windows => effective_binding(&binding.windows_binding, &binding.binding),
        KeyboardPlatform::Mac => effective_binding(&binding.mac_binding, &binding.binding),
        KeyboardPlatform::Linux => binding
            .linux_binding
            .clone()
            .unwrap_or_else(|| effective_binding(&binding.windows_binding, &binding.binding)),
    }
}

pub(super) fn effective_binding(platform: &str, fallback: &str) -> String {
    if platform.trim().is_empty() {
        fallback.to_owned()
    } else {
        platform.to_owned()
    }
}

pub(super) fn binding_is_customized(
    binding: &KeybindingPreference,
    default: &KeybindingPreference,
    platform: KeyboardPlatform,
) -> bool {
    match platform {
        KeyboardPlatform::Windows => {
            effective_binding(&binding.windows_binding, &binding.binding)
                != effective_binding(&default.windows_binding, &default.binding)
        }
        KeyboardPlatform::Mac => {
            effective_binding(&binding.mac_binding, &binding.binding)
                != effective_binding(&default.mac_binding, &default.binding)
        }
        KeyboardPlatform::Linux => binding.linux_binding != default.linux_binding,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::preferences) enum ShortcutProblem {
    ModifierOnly,
    TerminalReserved,
    PlainCharacter,
}

impl ShortcutProblem {
    pub(in crate::features::preferences) fn message(self) -> String {
        match self {
            Self::ModifierOnly => validation_text("Add a key after the modifiers."),
            Self::TerminalReserved => {
                validation_text("This key is reserved for terminal copy or interrupt.")
            }
            Self::PlainCharacter => {
                validation_text("Use Ctrl, Alt, or the system key with a character.")
            }
        }
    }

    pub(in crate::features::preferences) fn blocks_save(self, scope: KeybindingScope) -> bool {
        match self {
            Self::TerminalReserved => scope == KeybindingScope::Terminal,
            Self::ModifierOnly | Self::PlainCharacter => true,
        }
    }
}

fn is_modifier_key(key: &str) -> bool {
    matches!(
        key,
        "ctrl"
            | "control"
            | "shift"
            | "alt"
            | "cmd"
            | "win"
            | "super"
            | "fn"
            | "platform"
            | "function"
    )
}

pub(in crate::features::preferences) fn is_focus_navigation_stroke(stroke: &Keystroke) -> bool {
    let modifiers = stroke.modifiers;
    stroke.key.eq_ignore_ascii_case("tab")
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.platform
        && !modifiers.function
}

fn is_plain_character_stroke(stroke: &Keystroke) -> bool {
    let modifiers = stroke.modifiers;
    !modifiers.control
        && !modifiers.alt
        && !modifiers.platform
        && !modifiers.function
        && stroke.key.chars().count() == 1
}

fn is_terminal_reserved_stroke(stroke: &Keystroke, platform: RuntimeKeybindingPlatform) -> bool {
    use RuntimeKeybindingPlatform::Mac;
    let modifiers = stroke.modifiers;
    if modifiers.alt || modifiers.function {
        return false;
    }
    let key = stroke.key.to_ascii_lowercase();
    key == "c"
        && ((modifiers.control && !modifiers.platform)
            || (platform == Mac && modifiers.platform && !modifiers.control && !modifiers.shift))
}

pub(in crate::features::preferences) fn shortcut_stroke_problem(
    stroke: &Keystroke,
    platform: RuntimeKeybindingPlatform,
) -> Option<ShortcutProblem> {
    if is_modifier_key(&stroke.key.to_ascii_lowercase()) {
        return Some(ShortcutProblem::ModifierOnly);
    }
    if is_terminal_reserved_stroke(stroke, platform) {
        return Some(ShortcutProblem::TerminalReserved);
    }
    if is_plain_character_stroke(stroke) {
        return Some(ShortcutProblem::PlainCharacter);
    }
    None
}

pub(in crate::features::preferences) fn shortcut_sequence_problem(
    value: &str,
    platform: RuntimeKeybindingPlatform,
) -> Option<ShortcutProblem> {
    let normalized = crate::keybindings::normalize_legacy_binding(value);
    let os = platform.operating_system();
    for part in normalized.split_whitespace() {
        let Ok(stroke) = Keystroke::parse_with_os(part, os) else {
            continue;
        };
        if let Some(problem) = shortcut_stroke_problem(&stroke, platform) {
            return Some(problem);
        }
    }
    None
}

pub(super) fn missing_default_keybindings(
    existing: &[KeybindingPreference],
) -> Vec<KeybindingPreference> {
    let existing_actions = existing
        .iter()
        .map(|binding| binding.action.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    SettingsSnapshot::default()
        .keybindings
        .into_iter()
        .filter(|binding| !existing_actions.contains(binding.action.as_str()))
        .collect()
}

pub fn validate_settings(draft: &SettingsDraft, platform: KeyboardPlatform) -> Vec<SettingsIssue> {
    let mut issues = Vec::new();
    let font_family = draft.terminal.font_family.trim();
    if font_family.is_empty() || font_family.len() > 160 {
        issues.push(SettingsIssue {
            kind: SettingsIssueKind::InvalidFontFamily,
            actions: Vec::new(),
            message: validation_text(
                "Terminal font family is required and must be at most 160 bytes.",
            ),
        });
    }
    if !(10..=24).contains(&draft.terminal.font_size) {
        issues.push(SettingsIssue {
            kind: SettingsIssueKind::InvalidFontSize,
            actions: Vec::new(),
            message: validation_text("Terminal font size must be between 10 and 24."),
        });
    }
    if draft.background_image_path.trim().len() > 1024 {
        issues.push(SettingsIssue {
            kind: SettingsIssueKind::InvalidBackgroundPath,
            actions: Vec::new(),
            message: validation_text("Background image path must be at most 1,024 characters."),
        });
    }
    if !(35..=100).contains(&draft.window_opacity) {
        issues.push(SettingsIssue {
            kind: SettingsIssueKind::InvalidWindowOpacity,
            actions: Vec::new(),
            message: validation_text("Window material opacity must be between 35 and 100."),
        });
    }
    if !(1.0..=1.8).contains(&draft.terminal.line_height) {
        issues.push(SettingsIssue {
            kind: SettingsIssueKind::InvalidLineHeight,
            actions: Vec::new(),
            message: validation_text("Terminal line height must be between 1.0 and 1.8."),
        });
    }
    if !(1_000..=50_000).contains(&draft.terminal.scrollback) {
        issues.push(SettingsIssue {
            kind: SettingsIssueKind::InvalidScrollback,
            actions: Vec::new(),
            message: validation_text("Scrollback must be between 1,000 and 50,000 lines."),
        });
    }
    let rules = &draft.terminal.keyword_highlights.rules;
    if rules.len() > dustterm_application::preferences::MAX_KEYWORD_HIGHLIGHT_RULES {
        let limit = dustterm_application::preferences::MAX_KEYWORD_HIGHLIGHT_RULES;
        issues.push(keyword_issue(&format!(
            "At most {limit} keyword highlight rules can be saved."
        )));
    }
    let mut keyword_ids = BTreeMap::new();
    for rule in rules {
        if rule.id.trim().is_empty() || keyword_ids.insert(&rule.id, ()).is_some() {
            issues.push(keyword_issue(
                "Keyword rule IDs must be non-empty and unique.",
            ));
        }
        if rule.pattern.trim().is_empty() || rule.pattern.chars().count() > 256 {
            issues.push(keyword_issue(
                "Keyword pattern is required and must be at most 256 characters.",
            ));
        }
        if rule.note.chars().count() > 160 {
            issues.push(keyword_issue(
                "Keyword note must be at most 160 characters.",
            ));
        }
        if let Some(colors) = &rule.custom_colors {
            let valid = [&colors.light, &colors.dark].into_iter().all(|pair| {
                [&pair.foreground, &pair.background]
                    .into_iter()
                    .flatten()
                    .all(|color| is_hex_color(color))
            });
            if !valid {
                issues.push(keyword_issue("Keyword colors must use #RRGGBB format."));
            }
        }
        if rule.style == dustterm_application::preferences::TerminalKeywordHighlightStyle::Custom
            && rule.custom_colors.as_ref().is_none_or(|colors| {
                !has_keyword_color(&colors.light) || !has_keyword_color(&colors.dark)
            })
        {
            issues.push(keyword_issue(
                "Custom keyword colors require at least one color for each of the light and dark themes.",
            ));
        }
    }

    let runtime_platform = match platform {
        KeyboardPlatform::Windows => RuntimeKeybindingPlatform::Windows,
        KeyboardPlatform::Linux => RuntimeKeybindingPlatform::Linux,
        KeyboardPlatform::Mac => RuntimeKeybindingPlatform::Mac,
    };
    let mut seen_actions = BTreeMap::<&str, usize>::new();
    for keybinding in &draft.keybindings {
        *seen_actions.entry(&keybinding.action).or_default() += 1;
        if keybinding.binding.len() > 128
            || keybinding.windows_binding.len() > 128
            || keybinding.mac_binding.len() > 128
            || keybinding
                .linux_binding
                .as_ref()
                .is_some_and(|binding| binding.len() > 128)
        {
            issues.push(SettingsIssue {
                kind: SettingsIssueKind::InvalidKeybinding,
                actions: vec![keybinding.action.clone()],
                message: validation_text(&format!(
                    "Shortcut for action '{}' exceeds the length limit.",
                    keybinding.action
                ))
                .to_string(),
            });
        }
        if KeybindingAction::from_id(&keybinding.action).is_none() {
            continue;
        }
        let effective = binding_for_platform(keybinding, platform);
        if let Some(problem) = shortcut_sequence_problem(&effective, runtime_platform) {
            let blocking = problem.blocks_save(keybinding.scope);
            let en_us = if blocking {
                format!(
                    "Binding '{}' for action '{}' is unavailable on this platform: {}",
                    effective,
                    keybinding.action,
                    problem.message()
                )
            } else {
                format!(
                    "Binding '{}' for action '{}' is consumed by terminal copy or interrupt inside the terminal; it still works elsewhere.",
                    effective, keybinding.action
                )
            };
            issues.push(SettingsIssue {
                kind: if blocking {
                    SettingsIssueKind::InvalidKeybinding
                } else {
                    SettingsIssueKind::TerminalReservedKeybinding
                },
                actions: vec![keybinding.action.clone()],
                message: validation_text(&en_us).to_string(),
            });
        }
    }
    for (action, count) in seen_actions {
        if count > 1 {
            issues.push(SettingsIssue {
                kind: SettingsIssueKind::DuplicateAction,
                actions: vec![action.to_string()],
                message: validation_text("The shortcut list contains duplicate action IDs."),
            });
        }
    }
    let compiled = CompiledKeybindings::compile(&draft.keybindings, runtime_platform);
    for diagnostic in compiled.diagnostics() {
        let (kind, en_us) = match diagnostic.kind {
            KeybindingDiagnosticKind::UnknownAction => (
                SettingsIssueKind::UnknownKeybindingAction,
                format!(
                    "Unknown shortcut action '{}' ({}) is preserved but will not run.",
                    diagnostic.action, diagnostic.binding
                ),
            ),
            KeybindingDiagnosticKind::InvalidBinding => (
                SettingsIssueKind::InvalidKeybinding,
                format!(
                    "Binding '{}' for action '{}' is invalid: {}",
                    diagnostic.binding, diagnostic.action, diagnostic.message
                ),
            ),
            KeybindingDiagnosticKind::Conflict => (
                SettingsIssueKind::KeybindingCollision,
                format!(
                    "Binding '{}' for action '{}' conflicts with '{}'.",
                    diagnostic.binding,
                    diagnostic.action,
                    diagnostic
                        .conflicts_with
                        .as_deref()
                        .unwrap_or("unknown action")
                ),
            ),
        };
        let mut actions = vec![diagnostic.action.clone()];
        if let Some(conflict) = &diagnostic.conflicts_with {
            actions.push(conflict.clone());
        }
        issues.push(SettingsIssue {
            kind,
            actions,
            message: validation_text(&en_us),
        });
    }
    issues
}

fn keyword_issue(en_us: &str) -> SettingsIssue {
    SettingsIssue {
        kind: SettingsIssueKind::InvalidKeywordRule,
        actions: Vec::new(),
        message: validation_text(en_us),
    }
}

fn is_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn has_keyword_color(
    pair: &dustterm_application::preferences::TerminalKeywordHighlightColorPair,
) -> bool {
    pair.foreground
        .as_ref()
        .is_some_and(|value| is_hex_color(value))
        || pair
            .background
            .as_ref()
            .is_some_and(|value| is_hex_color(value))
}

pub fn validate_profile(draft: &ProfileDraft) -> Vec<ProfileIssue> {
    let mut issues = Vec::new();
    if draft.name.trim().is_empty() || draft.name.len() > 256 {
        issues.push(ProfileIssue {
            kind: ProfileIssueKind::InvalidName,
            message: validation_text("Profile name is required and must be at most 256 bytes."),
        });
    }
    if draft.shell.trim().is_empty() || draft.shell.len() > 1024 {
        issues.push(ProfileIssue {
            kind: ProfileIssueKind::InvalidShell,
            message: validation_text("Shell path is required and must be at most 1,024 bytes."),
        });
    }
    let process_value_invalid = draft.shell.contains('\0')
        || draft.cwd.as_deref().is_some_and(|cwd| cwd.contains('\0'))
        || draft.args.iter().any(|argument| argument.contains('\0'))
        || draft.env.iter().any(|(name, value)| {
            name.is_empty() || name.contains('=') || name.contains('\0') || value.contains('\0')
        });
    if process_value_invalid {
        issues.push(ProfileIssue {
            kind: ProfileIssueKind::InvalidProcessValue,
            message: validation_text("Command, arguments, working directory, or environment variables contain unsupported characters."),
        });
    }
    if draft.cwd.as_ref().is_some_and(|cwd| cwd.len() > 4096)
        || draft.args.iter().any(|argument| argument.len() > 16 * 1024)
        || draft.env.len() > 256
        || draft
            .env
            .iter()
            .any(|(key, value)| key.len() > 1024 || value.len() > 16 * 1024)
    {
        issues.push(ProfileIssue {
            kind: ProfileIssueKind::InvalidEnvironmentSize,
            message: validation_text(
                "Profile arguments or environment variables exceed application limits.",
            ),
        });
    }
    issues
}

fn validation_text(en_us: &str) -> String {
    crate::locale::text(en_us).to_string()
}
