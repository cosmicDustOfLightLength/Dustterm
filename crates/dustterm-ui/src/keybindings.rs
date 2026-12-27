//! Compiles stored shortcuts into a GPUI keymap that can be replaced while running.

use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    DummyKeyboardMapper, KeyBinding, KeyBindingContextPredicate, KeyContext, Keymap, Keystroke,
};
use dustterm_application::preferences::{KeybindingPreference, KeybindingScope, SettingsSnapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeybindingContext {
    App,
    Workspace,
    Terminal,
    TextInput,
}

impl KeybindingContext {
    pub const fn as_gpui_identifier(self) -> &'static str {
        match self {
            Self::App => "DusttermApp",
            Self::Workspace => "DusttermWorkspace",
            Self::Terminal => "DusttermTerminal",
            Self::TextInput => "DusttermTextInput",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeybindingAction {
    SettingsOpen,
    SettingsKeybindings,
    TerminalFocus,
    TerminalSearch,
    TerminalClearScrollback,
    TerminalPaste,
    TerminalNewTab,
    TerminalDetachTabToNewWindow,
    TerminalCloseTab,
    TerminalClosePane,
    TerminalSplitHorizontal,
    TerminalSplitVertical,
    TerminalPreviousTab,
    TerminalNextTab,
    TerminalJumpPreviousPrompt,
    TerminalJumpNextPrompt,
    TerminalDuplicateTab,
    TerminalCopyLastCommandOutput,
    TerminalToggleCopyMode,
    TerminalQuickSelect,
    TerminalToggleSessionLog,
    TerminalToggleBroadcast,
    TerminalZoomIn,
    TerminalZoomOut,
    TerminalZoomReset,
    TerminalFocusPaneUp,
    TerminalFocusPaneDown,
    TerminalFocusPaneLeft,
    TerminalFocusPaneRight,
    TerminalTogglePaneZoom,
    TerminalResizePaneUp,
    TerminalResizePaneDown,
    TerminalResizePaneLeft,
    TerminalResizePaneRight,
    TerminalSelectTab1,
    TerminalSelectTab2,
    TerminalSelectTab3,
    TerminalSelectTab4,
    TerminalSelectTab5,
    TerminalSelectTab6,
    TerminalSelectTab7,
    TerminalSelectTab8,
    TerminalSelectTab9,
    ToolTmux,
    ToolContainers,
    ToolSystem,
    ToolSftp,
    ToolPorts,
    ToolSnippets,
    ToolLogs,
    WorkspaceNewWindow,
    WorkspaceQuickOpen,
    WorkspaceCommandPalette,
    ApplicationQuit,
}

impl KeybindingAction {
    pub const ALL: [Self; 54] = [
        Self::SettingsOpen,
        Self::SettingsKeybindings,
        Self::TerminalFocus,
        Self::TerminalSearch,
        Self::TerminalClearScrollback,
        Self::TerminalPaste,
        Self::TerminalNewTab,
        Self::TerminalDetachTabToNewWindow,
        Self::TerminalCloseTab,
        Self::TerminalClosePane,
        Self::TerminalSplitHorizontal,
        Self::TerminalSplitVertical,
        Self::TerminalPreviousTab,
        Self::TerminalNextTab,
        Self::TerminalJumpPreviousPrompt,
        Self::TerminalJumpNextPrompt,
        Self::TerminalDuplicateTab,
        Self::TerminalCopyLastCommandOutput,
        Self::TerminalToggleCopyMode,
        Self::TerminalQuickSelect,
        Self::TerminalToggleSessionLog,
        Self::TerminalToggleBroadcast,
        Self::TerminalZoomIn,
        Self::TerminalZoomOut,
        Self::TerminalZoomReset,
        Self::TerminalFocusPaneUp,
        Self::TerminalFocusPaneDown,
        Self::TerminalFocusPaneLeft,
        Self::TerminalFocusPaneRight,
        Self::TerminalTogglePaneZoom,
        Self::TerminalResizePaneUp,
        Self::TerminalResizePaneDown,
        Self::TerminalResizePaneLeft,
        Self::TerminalResizePaneRight,
        Self::TerminalSelectTab1,
        Self::TerminalSelectTab2,
        Self::TerminalSelectTab3,
        Self::TerminalSelectTab4,
        Self::TerminalSelectTab5,
        Self::TerminalSelectTab6,
        Self::TerminalSelectTab7,
        Self::TerminalSelectTab8,
        Self::TerminalSelectTab9,
        Self::ToolTmux,
        Self::ToolContainers,
        Self::ToolSystem,
        Self::ToolSftp,
        Self::ToolPorts,
        Self::ToolSnippets,
        Self::ToolLogs,
        Self::WorkspaceNewWindow,
        Self::WorkspaceQuickOpen,
        Self::WorkspaceCommandPalette,
        Self::ApplicationQuit,
    ];

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "application.quit" => Some(Self::ApplicationQuit),
            "settings.open" => Some(Self::SettingsOpen),
            "settings.keybindings" => Some(Self::SettingsKeybindings),
            "terminal.focus" => Some(Self::TerminalFocus),
            "terminal.search" => Some(Self::TerminalSearch),
            "terminal.clearScrollback" => Some(Self::TerminalClearScrollback),
            "terminal.paste" => Some(Self::TerminalPaste),
            "terminal.newTab" => Some(Self::TerminalNewTab),
            "terminal.detachTabToNewWindow" => Some(Self::TerminalDetachTabToNewWindow),
            "terminal.closeTab" => Some(Self::TerminalCloseTab),
            "terminal.closePane" => Some(Self::TerminalClosePane),
            "terminal.splitHorizontal" => Some(Self::TerminalSplitHorizontal),
            "terminal.splitVertical" => Some(Self::TerminalSplitVertical),
            "terminal.previousTab" => Some(Self::TerminalPreviousTab),
            "terminal.nextTab" => Some(Self::TerminalNextTab),
            "terminal.jumpPreviousPrompt" => Some(Self::TerminalJumpPreviousPrompt),
            "terminal.jumpNextPrompt" => Some(Self::TerminalJumpNextPrompt),
            "terminal.duplicateTab" => Some(Self::TerminalDuplicateTab),
            "terminal.copyLastCommandOutput" => Some(Self::TerminalCopyLastCommandOutput),
            "terminal.toggleCopyMode" => Some(Self::TerminalToggleCopyMode),
            "terminal.quickSelect" => Some(Self::TerminalQuickSelect),
            "terminal.toggleSessionLog" => Some(Self::TerminalToggleSessionLog),
            "terminal.toggleBroadcast" => Some(Self::TerminalToggleBroadcast),
            "terminal.zoomIn" => Some(Self::TerminalZoomIn),
            "terminal.zoomOut" => Some(Self::TerminalZoomOut),
            "terminal.zoomReset" => Some(Self::TerminalZoomReset),
            "terminal.focusPaneUp" => Some(Self::TerminalFocusPaneUp),
            "terminal.focusPaneDown" => Some(Self::TerminalFocusPaneDown),
            "terminal.focusPaneLeft" => Some(Self::TerminalFocusPaneLeft),
            "terminal.focusPaneRight" => Some(Self::TerminalFocusPaneRight),
            "terminal.togglePaneZoom" => Some(Self::TerminalTogglePaneZoom),
            "terminal.resizePaneUp" => Some(Self::TerminalResizePaneUp),
            "terminal.resizePaneDown" => Some(Self::TerminalResizePaneDown),
            "terminal.resizePaneLeft" => Some(Self::TerminalResizePaneLeft),
            "terminal.resizePaneRight" => Some(Self::TerminalResizePaneRight),
            "terminal.selectTab1" => Some(Self::TerminalSelectTab1),
            "terminal.selectTab2" => Some(Self::TerminalSelectTab2),
            "terminal.selectTab3" => Some(Self::TerminalSelectTab3),
            "terminal.selectTab4" => Some(Self::TerminalSelectTab4),
            "terminal.selectTab5" => Some(Self::TerminalSelectTab5),
            "terminal.selectTab6" => Some(Self::TerminalSelectTab6),
            "terminal.selectTab7" => Some(Self::TerminalSelectTab7),
            "terminal.selectTab8" => Some(Self::TerminalSelectTab8),
            "terminal.selectTab9" => Some(Self::TerminalSelectTab9),
            "tool.tmux" => Some(Self::ToolTmux),
            "tool.containers" => Some(Self::ToolContainers),
            "tool.system" => Some(Self::ToolSystem),
            "tool.sftp" => Some(Self::ToolSftp),
            "tool.ports" => Some(Self::ToolPorts),
            "tool.snippets" => Some(Self::ToolSnippets),
            "tool.logs" => Some(Self::ToolLogs),
            "workspace.newWindow" => Some(Self::WorkspaceNewWindow),
            "workspace.quickOpen" => Some(Self::WorkspaceQuickOpen),
            "workspace.commandPalette" => Some(Self::WorkspaceCommandPalette),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::ApplicationQuit => "application.quit",
            Self::SettingsOpen => "settings.open",
            Self::SettingsKeybindings => "settings.keybindings",
            Self::TerminalFocus => "terminal.focus",
            Self::TerminalSearch => "terminal.search",
            Self::TerminalClearScrollback => "terminal.clearScrollback",
            Self::TerminalPaste => "terminal.paste",
            Self::TerminalNewTab => "terminal.newTab",
            Self::TerminalDetachTabToNewWindow => "terminal.detachTabToNewWindow",
            Self::TerminalCloseTab => "terminal.closeTab",
            Self::TerminalClosePane => "terminal.closePane",
            Self::TerminalSplitHorizontal => "terminal.splitHorizontal",
            Self::TerminalSplitVertical => "terminal.splitVertical",
            Self::TerminalPreviousTab => "terminal.previousTab",
            Self::TerminalNextTab => "terminal.nextTab",
            Self::TerminalJumpPreviousPrompt => "terminal.jumpPreviousPrompt",
            Self::TerminalJumpNextPrompt => "terminal.jumpNextPrompt",
            Self::TerminalDuplicateTab => "terminal.duplicateTab",
            Self::TerminalCopyLastCommandOutput => "terminal.copyLastCommandOutput",
            Self::TerminalToggleCopyMode => "terminal.toggleCopyMode",
            Self::TerminalQuickSelect => "terminal.quickSelect",
            Self::TerminalToggleSessionLog => "terminal.toggleSessionLog",
            Self::TerminalToggleBroadcast => "terminal.toggleBroadcast",
            Self::TerminalZoomIn => "terminal.zoomIn",
            Self::TerminalZoomOut => "terminal.zoomOut",
            Self::TerminalZoomReset => "terminal.zoomReset",
            Self::TerminalFocusPaneUp => "terminal.focusPaneUp",
            Self::TerminalFocusPaneDown => "terminal.focusPaneDown",
            Self::TerminalFocusPaneLeft => "terminal.focusPaneLeft",
            Self::TerminalFocusPaneRight => "terminal.focusPaneRight",
            Self::TerminalTogglePaneZoom => "terminal.togglePaneZoom",
            Self::TerminalResizePaneUp => "terminal.resizePaneUp",
            Self::TerminalResizePaneDown => "terminal.resizePaneDown",
            Self::TerminalResizePaneLeft => "terminal.resizePaneLeft",
            Self::TerminalResizePaneRight => "terminal.resizePaneRight",
            Self::TerminalSelectTab1 => "terminal.selectTab1",
            Self::TerminalSelectTab2 => "terminal.selectTab2",
            Self::TerminalSelectTab3 => "terminal.selectTab3",
            Self::TerminalSelectTab4 => "terminal.selectTab4",
            Self::TerminalSelectTab5 => "terminal.selectTab5",
            Self::TerminalSelectTab6 => "terminal.selectTab6",
            Self::TerminalSelectTab7 => "terminal.selectTab7",
            Self::TerminalSelectTab8 => "terminal.selectTab8",
            Self::TerminalSelectTab9 => "terminal.selectTab9",
            Self::ToolTmux => "tool.tmux",
            Self::ToolContainers => "tool.containers",
            Self::ToolSystem => "tool.system",
            Self::ToolSftp => "tool.sftp",
            Self::ToolPorts => "tool.ports",
            Self::ToolSnippets => "tool.snippets",
            Self::ToolLogs => "tool.logs",
            Self::WorkspaceNewWindow => "workspace.newWindow",
            Self::WorkspaceQuickOpen => "workspace.quickOpen",
            Self::WorkspaceCommandPalette => "workspace.commandPalette",
        }
    }

    pub const fn requires_terminal_binding(self) -> bool {
        matches!(
            self,
            Self::TerminalSearch
                | Self::TerminalClearScrollback
                | Self::TerminalPaste
                | Self::TerminalDetachTabToNewWindow
                | Self::TerminalJumpPreviousPrompt
                | Self::TerminalJumpNextPrompt
                | Self::TerminalDuplicateTab
                | Self::TerminalCopyLastCommandOutput
                | Self::TerminalQuickSelect
                | Self::TerminalToggleCopyMode
                | Self::TerminalToggleSessionLog
                | Self::TerminalToggleBroadcast
                | Self::TerminalTogglePaneZoom
                | Self::TerminalFocusPaneUp
                | Self::TerminalFocusPaneDown
                | Self::TerminalFocusPaneLeft
                | Self::TerminalFocusPaneRight
                | Self::TerminalResizePaneUp
                | Self::TerminalResizePaneDown
                | Self::TerminalResizePaneLeft
                | Self::TerminalResizePaneRight
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeybindingPlatform {
    Windows,
    Linux,
    Mac,
}

impl KeybindingPlatform {
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::Mac
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Self::Linux
        }
    }

    pub const fn operating_system(self) -> gpui_kit::OperatingSystem {
        match self {
            Self::Windows => gpui_kit::OperatingSystem::Windows,
            Self::Linux => gpui_kit::OperatingSystem::Linux,
            Self::Mac => gpui_kit::OperatingSystem::Mac,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeybindingDiagnosticKind {
    UnknownAction,
    InvalidBinding,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingDiagnostic {
    pub kind: KeybindingDiagnosticKind,
    pub action: String,
    pub binding: String,
    pub conflicts_with: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeybindingResolution {
    pub action: Option<KeybindingAction>,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.shortcut", no_json, no_register)]
pub struct DusttermShortcutAction {
    pub action: KeybindingAction,
}

pub struct CompiledKeybindings {
    keymap: Keymap,
    diagnostics: Vec<KeybindingDiagnostic>,
}

impl CompiledKeybindings {
    pub fn compile(preferences: &[KeybindingPreference], platform: KeybindingPlatform) -> Self {
        let mut bindings = Vec::new();
        let mut diagnostics = Vec::new();
        let mut parsed: Vec<(String, String, KeybindingScope, String)> = Vec::new();

        for preference in preferences {
            let selected = effective_binding(preference, platform);
            let Some(action) = KeybindingAction::from_id(&preference.action) else {
                diagnostics.push(KeybindingDiagnostic {
                    kind: KeybindingDiagnosticKind::UnknownAction,
                    action: preference.action.clone(),
                    binding: selected.to_owned(),
                    conflicts_with: None,
                    message: "An unknown shortcut action was kept but will not run.".to_owned(),
                });
                continue;
            };
            if selected.trim().is_empty() {
                continue;
            }

            let normalized = normalize_legacy_binding(selected);
            let predicate =
                match KeyBindingContextPredicate::parse(context_predicate(preference.scope)) {
                    Ok(predicate) => Rc::new(predicate),
                    Err(error) => {
                        diagnostics.push(KeybindingDiagnostic {
                            kind: KeybindingDiagnosticKind::InvalidBinding,
                            action: preference.action.clone(),
                            binding: selected.to_owned(),
                            conflicts_with: None,
                            message: format!("The shortcut scope is invalid: {error}"),
                        });
                        continue;
                    }
                };
            let os = platform.operating_system();
            let binding = match KeyBinding::load_with_os(
                &normalized,
                Box::new(DusttermShortcutAction { action }),
                Some(predicate),
                false,
                None,
                &DummyKeyboardMapper,
                os,
            ) {
                Ok(binding) => binding,
                Err(error) => {
                    diagnostics.push(KeybindingDiagnostic {
                        kind: KeybindingDiagnosticKind::InvalidBinding,
                        action: preference.action.clone(),
                        binding: selected.to_owned(),
                        conflicts_with: None,
                        message: format!("The shortcut could not be parsed: {error}"),
                    });
                    continue;
                }
            };
            let canonical = binding
                .keystrokes()
                .iter()
                .map(|stroke| stroke.unparse(os))
                .collect::<Vec<_>>()
                .join(" ");

            for (previous_action, previous_binding, previous_scope, previous_sequence) in &parsed {
                if sequences_overlap(previous_sequence, &canonical)
                    && scopes_overlap(*previous_scope, preference.scope)
                {
                    diagnostics.push(KeybindingDiagnostic {
                        kind: KeybindingDiagnosticKind::Conflict,
                        action: preference.action.clone(),
                        binding: selected.to_owned(),
                        conflicts_with: Some(previous_action.clone()),
                        message: format!(
                            "Overlaps binding {previous_binding} of action {previous_action} or forms a chord prefix."
                        ),
                    });
                }
            }

            parsed.push((
                preference.action.clone(),
                selected.to_owned(),
                preference.scope,
                canonical,
            ));
            bindings.push(binding);
        }

        Self {
            keymap: Keymap::new(bindings),
            diagnostics,
        }
    }

    pub fn diagnostics(&self) -> &[KeybindingDiagnostic] {
        &self.diagnostics
    }

    pub fn single_stroke_binding(
        &self,
        action: KeybindingAction,
        platform: KeybindingPlatform,
    ) -> Option<String> {
        let os = platform.operating_system();
        self.keymap
            .bindings_for_action(&DusttermShortcutAction { action })
            .find_map(|binding| {
                let strokes = binding.keystrokes();
                (strokes.len() == 1).then(|| strokes[0].unparse(os))
            })
    }

    pub fn resolve(
        &self,
        input: &[Keystroke],
        context_stack: &[KeyContext],
        ime_composing: bool,
        text_input_focused: bool,
        repeated: bool,
    ) -> KeybindingResolution {
        if ime_composing
            || text_input_focused
            || repeated
            || context_stack
                .iter()
                .any(|context| context.contains(KeybindingContext::TextInput.as_gpui_identifier()))
            || input.iter().any(Keystroke::is_ime_in_progress)
        {
            return KeybindingResolution::default();
        }

        let (matched, pending) = self.keymap.bindings_for_input(input, context_stack);
        let action = matched.first().and_then(|binding| {
            binding
                .action()
                .as_any()
                .downcast_ref::<DusttermShortcutAction>()
                .map(|shortcut| shortcut.action)
        });

        KeybindingResolution { action, pending }
    }
}

fn sequences_overlap(left: &str, right: &str) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|suffix| suffix.starts_with(' '))
        || right
            .strip_prefix(left)
            .is_some_and(|suffix| suffix.starts_with(' '))
}

fn effective_binding(preference: &KeybindingPreference, platform: KeybindingPlatform) -> &str {
    let override_binding = match platform {
        KeybindingPlatform::Windows => &preference.windows_binding,
        KeybindingPlatform::Linux => {
            if let Some(linux_binding) = preference.linux_binding.as_deref() {
                return linux_binding;
            }
            &preference.windows_binding
        }
        KeybindingPlatform::Mac => &preference.mac_binding,
    };
    if override_binding.trim().is_empty() {
        &preference.binding
    } else {
        override_binding
    }
}

pub(crate) fn normalize_legacy_binding(binding: &str) -> String {
    binding
        .split_whitespace()
        .map(|stroke| {
            stroke
                .split('+')
                .map(str::trim)
                .filter(|component| !component.is_empty())
                .map(normalize_component)
                .collect::<Vec<_>>()
                .join("-")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_component(component: &str) -> String {
    match component.to_ascii_lowercase().as_str() {
        "control" => "ctrl".to_owned(),
        "option" => "alt".to_owned(),
        "command" | "meta" => "cmd".to_owned(),
        "windows" => "win".to_owned(),
        key if key.starts_with("arrow") => key.trim_start_matches("arrow").to_owned(),
        key if key.starts_with("digit") && key.len() == 6 => key[5..].to_owned(),
        key if key.starts_with("key") && key.len() == 4 => key[3..].to_owned(),
        key => key.to_owned(),
    }
}

fn context_predicate(scope: KeybindingScope) -> &'static str {
    match scope {
        KeybindingScope::Global => "DusttermApp && !DusttermTextInput",
        KeybindingScope::Workspace => "(DusttermApp > DusttermWorkspace) && !DusttermTextInput",
        KeybindingScope::Terminal => {
            "(DusttermApp > DusttermWorkspace > DusttermTerminal) && !DusttermTextInput"
        }
    }
}

fn scopes_overlap(left: KeybindingScope, right: KeybindingScope) -> bool {
    matches!(
        (left, right),
        (KeybindingScope::Global, _)
            | (_, KeybindingScope::Global)
            | (KeybindingScope::Workspace, KeybindingScope::Workspace)
            | (KeybindingScope::Workspace, KeybindingScope::Terminal)
            | (KeybindingScope::Terminal, KeybindingScope::Workspace)
            | (KeybindingScope::Terminal, KeybindingScope::Terminal)
    )
}

fn canonical_binding_sequence(
    preference: &KeybindingPreference,
    platform: KeybindingPlatform,
) -> Option<String> {
    let _action = KeybindingAction::from_id(&preference.action)?;
    let selected = effective_binding(preference, platform);
    if selected.trim().is_empty() {
        return None;
    }
    let normalized = normalize_legacy_binding(selected);
    let os = platform.operating_system();
    let canonical = normalized
        .split_whitespace()
        .map(|source| Keystroke::parse_with_os(source, os).map(|stroke| stroke.unparse(os)))
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .join(" ");
    Some(canonical)
}

pub(crate) fn merge_runtime_default_keybindings(
    configured: &[KeybindingPreference],
    platform: KeybindingPlatform,
) -> Vec<KeybindingPreference> {
    let mut merged = configured.to_vec();
    let existing_actions = configured
        .iter()
        .map(|preference| preference.action.as_str())
        .collect::<HashSet<_>>();
    let mut active_bindings = configured
        .iter()
        .filter_map(|preference| {
            canonical_binding_sequence(preference, platform)
                .map(|sequence| (preference.scope, sequence))
        })
        .collect::<Vec<_>>();

    for default in SettingsSnapshot::default().keybindings {
        if existing_actions.contains(default.action.as_str()) {
            continue;
        }
        let Some(canonical) = canonical_binding_sequence(&default, platform) else {
            continue;
        };
        let conflicts = active_bindings
            .iter()
            .any(|(existing_scope, existing_sequence)| {
                sequences_overlap(existing_sequence, &canonical)
                    && scopes_overlap(*existing_scope, default.scope)
            });
        if conflicts {
            continue;
        }
        active_bindings.push((default.scope, canonical));
        merged.push(default);
    }

    merged
}

pub(crate) fn effective_runtime_shortcuts(
    configured: &[KeybindingPreference],
    platform: KeybindingPlatform,
) -> BTreeMap<KeybindingAction, String> {
    let merged = merge_runtime_default_keybindings(configured, platform);
    let mut shortcuts = BTreeMap::new();
    let mut seen_actions = HashSet::new();
    let mut active_bindings: Vec<(KeybindingScope, String)> = Vec::new();

    for preference in &merged {
        let Some(action) = KeybindingAction::from_id(&preference.action) else {
            continue;
        };
        if !seen_actions.insert(action) {
            continue;
        }
        let Some(canonical) = canonical_binding_sequence(preference, platform) else {
            continue;
        };
        let conflicts = active_bindings
            .iter()
            .any(|(existing_scope, existing_sequence)| {
                sequences_overlap(existing_sequence, &canonical)
                    && scopes_overlap(*existing_scope, preference.scope)
            });
        if conflicts {
            continue;
        }
        active_bindings.push((preference.scope, canonical));
        let display = effective_binding(preference, platform).trim().to_owned();
        if !display.is_empty() {
            shortcuts.insert(action, display);
        }
    }

    shortcuts
}

pub(crate) fn effective_action_shortcut(
    configured: &[KeybindingPreference],
    action: KeybindingAction,
    platform: KeybindingPlatform,
) -> Option<String> {
    effective_runtime_shortcuts(configured, platform).remove(&action)
}

#[cfg(test)]
#[path = "../tests/unit/keybindings_wp3b.rs"]
mod wp3b_tests;
