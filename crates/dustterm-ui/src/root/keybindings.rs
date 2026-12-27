//! Context for resolving shortcuts.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui_kit::{KeyContext, Keystroke};
use dustterm_application::preferences::KeybindingPreference;

use crate::keybindings::{
    CompiledKeybindings, KeybindingAction, KeybindingContext, KeybindingPlatform,
};

const KEY_SEQUENCE_TIMEOUT: Duration = Duration::from_millis(1_000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeybindingFocusScope {
    App,
    Workspace,
    Terminal,
    Editor,
    EditorGlobal,
    Modal,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum KeybindingDispatch {
    Unhandled,
    Pending,
    Action(KeybindingAction),
}

pub(super) struct RootKeybindingRuntime {
    compiled: CompiledKeybindings,
    editor_global_runtime: Option<Box<RootKeybindingRuntime>>,
    pending_strokes: Vec<Keystroke>,
    pending_scope: Option<KeybindingFocusScope>,
    pending_since: Option<Instant>,
    terminal_shortcut_keys: HashMap<String, TerminalShortcutKind>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalShortcutKind {
    SingleAction,
    ViewportScroll,
}

impl Default for RootKeybindingRuntime {
    fn default() -> Self {
        Self {
            compiled: CompiledKeybindings::compile(&[], KeybindingPlatform::current()),
            editor_global_runtime: None,
            pending_strokes: Vec::new(),
            pending_scope: None,
            pending_since: None,
            terminal_shortcut_keys: HashMap::new(),
        }
    }
}

impl RootKeybindingRuntime {
    pub(super) fn update(&mut self, preferences: &[KeybindingPreference]) {
        self.clear_terminal_shortcut_keys();
        self.compiled = CompiledKeybindings::compile(preferences, KeybindingPlatform::current());
        let editor_preferences = preferences
            .iter()
            .filter(|preference| {
                [
                    KeybindingAction::ApplicationQuit,
                    KeybindingAction::SettingsOpen,
                ]
                .iter()
                .any(|action| preference.action == action.id())
            })
            .cloned()
            .collect::<Vec<_>>();
        let editor_global_runtime = Self {
            compiled: CompiledKeybindings::compile(
                &editor_preferences,
                KeybindingPlatform::current(),
            ),
            ..Self::default()
        };
        self.editor_global_runtime = Some(Box::new(editor_global_runtime));
        self.clear_pending();
    }

    pub(super) fn dispatch(
        &mut self,
        keystroke: &Keystroke,
        scope: KeybindingFocusScope,
        ime_composing: bool,
        text_input_focused: bool,
        repeated: bool,
    ) -> KeybindingDispatch {
        let Some(contexts) = context_stack(scope) else {
            self.clear_pending();
            return KeybindingDispatch::Unhandled;
        };
        if ime_composing
            || text_input_focused
            || repeated
            || keystroke.is_ime_in_progress()
            || is_plain_text_stroke(keystroke)
        {
            self.clear_pending();
            return KeybindingDispatch::Unhandled;
        }

        let now = Instant::now();
        let sequence_expired = self
            .pending_since
            .is_some_and(|started| now.duration_since(started) > KEY_SEQUENCE_TIMEOUT);
        if sequence_expired || self.pending_scope.is_some_and(|pending| pending != scope) {
            self.clear_pending();
        }

        let mut sequence = self.pending_strokes.clone();
        sequence.push(keystroke.clone());
        let resolution = self.compiled.resolve(
            &sequence,
            &contexts,
            ime_composing,
            text_input_focused,
            repeated,
        );
        if let Some(action) = resolution.action {
            self.clear_pending();
            return KeybindingDispatch::Action(action);
        }
        if resolution.pending {
            self.pending_strokes = sequence;
            self.pending_scope = Some(scope);
            self.pending_since = Some(now);
            return KeybindingDispatch::Pending;
        }

        if !self.pending_strokes.is_empty() {
            self.clear_pending();
            let resolution = self.compiled.resolve(
                std::slice::from_ref(keystroke),
                &contexts,
                ime_composing,
                text_input_focused,
                repeated,
            );
            if let Some(action) = resolution.action {
                return KeybindingDispatch::Action(action);
            }
            if resolution.pending {
                self.pending_strokes.push(keystroke.clone());
                self.pending_scope = Some(scope);
                self.pending_since = Some(now);
                return KeybindingDispatch::Pending;
            }
        } else {
            self.clear_pending();
        }
        KeybindingDispatch::Unhandled
    }

    pub(super) fn dispatch_editor_shortcut(
        &mut self,
        keystroke: &Keystroke,
        ime_composing: bool,
        prefer_character_input: bool,
        repeated: bool,
    ) -> KeybindingDispatch {
        let Some(runtime) = self.editor_global_runtime.as_mut() else {
            return KeybindingDispatch::Unhandled;
        };
        if prefer_character_input {
            runtime.clear_pending();
            return KeybindingDispatch::Unhandled;
        }
        runtime.dispatch(
            keystroke,
            KeybindingFocusScope::EditorGlobal,
            ime_composing,
            false,
            repeated,
        )
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending_strokes.clear();
        self.pending_scope = None;
        self.pending_since = None;
        if let Some(editor_global_runtime) = self.editor_global_runtime.as_mut() {
            editor_global_runtime.clear_pending();
        }
    }

    pub(super) fn remember_terminal_shortcut_key(&mut self, keystroke: &Keystroke) {
        if !keystroke.key.is_empty() {
            self.terminal_shortcut_keys.insert(
                keystroke.key.to_ascii_lowercase(),
                TerminalShortcutKind::SingleAction,
            );
        }
    }

    pub(super) fn remember_terminal_scroll_key(&mut self, keystroke: &Keystroke) {
        self.terminal_shortcut_keys.insert(
            keystroke.key.to_ascii_lowercase(),
            TerminalShortcutKind::ViewportScroll,
        );
    }

    pub(super) fn is_terminal_scroll_key(&self, keystroke: &Keystroke) -> bool {
        self.terminal_shortcut_keys
            .get(&keystroke.key.to_ascii_lowercase())
            == Some(&TerminalShortcutKind::ViewportScroll)
    }

    pub(super) fn is_terminal_shortcut_repeat(&self, keystroke: &Keystroke) -> bool {
        self.terminal_shortcut_keys
            .contains_key(&keystroke.key.to_ascii_lowercase())
    }

    pub(super) fn release_terminal_shortcut_key(&mut self, keystroke: &Keystroke) -> bool {
        self.terminal_shortcut_keys
            .remove(&keystroke.key.to_ascii_lowercase())
            .is_some()
    }

    pub(super) fn clear_terminal_shortcut_keys(&mut self) {
        self.terminal_shortcut_keys.clear();
    }

    pub(super) fn single_stroke_binding(&self, action: KeybindingAction) -> Option<String> {
        self.compiled
            .single_stroke_binding(action, KeybindingPlatform::current())
    }
}

fn is_plain_text_stroke(keystroke: &Keystroke) -> bool {
    let modifiers = &keystroke.modifiers;
    !modifiers.control
        && !modifiers.alt
        && !modifiers.platform
        && !modifiers.function
        && keystroke.key.chars().count() == 1
}

pub(super) fn context_stack(scope: KeybindingFocusScope) -> Option<Vec<KeyContext>> {
    let os = KeybindingPlatform::current().operating_system();
    let mut app = KeyContext::new_with_defaults(os);
    app.add(KeybindingContext::App.as_gpui_identifier());

    match scope {
        KeybindingFocusScope::App => Some(vec![app]),
        KeybindingFocusScope::Workspace => {
            let mut workspace = KeyContext::new_with_defaults(os);
            workspace.add(KeybindingContext::Workspace.as_gpui_identifier());
            Some(vec![app, workspace])
        }
        KeybindingFocusScope::Terminal => {
            let mut workspace = KeyContext::new_with_defaults(os);
            workspace.add(KeybindingContext::Workspace.as_gpui_identifier());
            let mut terminal = KeyContext::new_with_defaults(os);
            terminal.add(KeybindingContext::Terminal.as_gpui_identifier());
            Some(vec![app, workspace, terminal])
        }
        KeybindingFocusScope::Editor => {
            let mut workspace = KeyContext::new_with_defaults(os);
            workspace.add(KeybindingContext::Workspace.as_gpui_identifier());
            let mut editor = KeyContext::new_with_defaults(os);
            editor.add(KeybindingContext::TextInput.as_gpui_identifier());
            Some(vec![app, workspace, editor])
        }
        KeybindingFocusScope::EditorGlobal => Some(vec![app]),
        KeybindingFocusScope::Modal => None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_keybindings.rs"]
mod tests;
