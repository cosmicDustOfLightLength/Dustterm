//! Edits terminal suggestions and keyword rules.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use gpui_kit::component::searchable_list::SearchableListItem;
use gpui_kit::{
    AppContext as _, Context, Entity, Focusable as _, ScrollHandle, SharedString, Subscription,
    Task, Window,
    component::{
        Colorize as _,
        color_picker::{ColorPickerEvent, ColorPickerState},
        input::{InputEvent, InputState, TextareaState},
        select::{SelectEvent, SelectState},
    },
    rgb,
};
use dustterm_application::{
    AppError,
    preferences::{
        KeywordHighlightPresetGroupId, KeywordHighlightPresetImportOutcome,
        MAX_KEYWORD_HIGHLIGHT_RULES, MAX_THEME_IMPORT_BYTES, SettingsSnapshot,
        TerminalCommandSuggestionPresentation, TerminalCommandSuggestionRemoteRefresh,
        TerminalInlineSuggestionAcceptKey, TerminalKeywordHighlightCustomColors,
        TerminalKeywordHighlightMatchMode, TerminalKeywordHighlightRule,
        TerminalKeywordHighlightStyle, plan_keyword_highlight_preset_import,
        settings::TerminalKeywordTriggerAction,
    },
};

use super::super::DraftStatus;
use super::super::theme_import::{parse_theme, validate_theme_path};
use super::forms::{set_input, set_textarea};
use super::{PreferencesEvent, PreferencesPanel};

fn preset_import_success_message(added: usize, skipped: usize, enabled: bool) -> String {
    let en_us = match (skipped, enabled) {
        (0, true) => format!("Added {added} preset rules."),
        (skipped, true) => {
            format!("Added {added} preset rules and skipped {skipped} existing ones.")
        }
        (0, false) => format!(
            "Added {added} preset rules. The global switch is off; enable it to apply them."
        ),
        (skipped, false) => format!(
            "Added {added} preset rules and skipped {skipped} existing ones. The global switch is off; enable it to apply them."
        ),
    };
    crate::locale::text(en_us).to_string()
}

pub(in crate::features::preferences) const KEYWORD_RULE_LIMIT: usize = MAX_KEYWORD_HIGHLIGHT_RULES;
const KEYWORD_PATTERN_LIMIT: usize = 256;
const KEYWORD_NOTE_LIMIT: usize = 160;
const KEYWORD_DELETE_UNDO_WINDOW: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
struct SuggestionSelectOptionSpec {
    value: &'static str,
    label_en: &'static str,
}

const SUGGESTION_PRESENTATION_OPTIONS: [SuggestionSelectOptionSpec; 3] = [
    SuggestionSelectOptionSpec {
        value: "inlineAndMenu",
        label_en: "Ghost text and candidate list",
    },
    SuggestionSelectOptionSpec {
        value: "inline",
        label_en: "Ghost text only",
    },
    SuggestionSelectOptionSpec {
        value: "off",
        label_en: "Off",
    },
];

const SUGGESTION_ACCEPT_KEY_OPTIONS: [SuggestionSelectOptionSpec; 2] = [
    SuggestionSelectOptionSpec {
        value: "rightArrow",
        label_en: "Right arrow",
    },
    SuggestionSelectOptionSpec {
        value: "disabled",
        label_en: "Disabled",
    },
];

const SUGGESTION_REMOTE_REFRESH_OPTIONS: [SuggestionSelectOptionSpec; 2] = [
    SuggestionSelectOptionSpec {
        value: "safe",
        label_en: "Safe background refresh",
    },
    SuggestionSelectOptionSpec {
        value: "off",
        label_en: "Use cached results only",
    },
];

#[derive(Clone)]
pub(in crate::features::preferences) struct SuggestionSelectOption {
    value: String,
    label: SharedString,
}

impl SearchableListItem for SuggestionSelectOption {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

pub(in crate::features::preferences) struct SuggestionSelects {
    pub(in crate::features::preferences) presentation:
        Entity<SelectState<Vec<SuggestionSelectOption>>>,
    pub(in crate::features::preferences) accept_key:
        Entity<SelectState<Vec<SuggestionSelectOption>>>,
    pub(in crate::features::preferences) remote_refresh:
        Entity<SelectState<Vec<SuggestionSelectOption>>>,
    _subscriptions: Vec<Subscription>,
}

impl SuggestionSelects {
    pub(in crate::features::preferences) fn new(
        window: &mut Window,
        cx: &mut Context<PreferencesPanel>,
    ) -> Self {
        let presentation = cx.new(|cx| {
            SelectState::new(
                suggestion_select_options(&SUGGESTION_PRESENTATION_OPTIONS),
                None,
                window,
                cx,
            )
        });
        let accept_key = cx.new(|cx| {
            SelectState::new(
                suggestion_select_options(&SUGGESTION_ACCEPT_KEY_OPTIONS),
                None,
                window,
                cx,
            )
        });
        let remote_refresh = cx.new(|cx| {
            SelectState::new(
                suggestion_select_options(&SUGGESTION_REMOTE_REFRESH_OPTIONS),
                None,
                window,
                cx,
            )
        });
        let subscriptions = vec![
            cx.subscribe(
                &presentation,
                |panel, _, event: &SelectEvent<Vec<SuggestionSelectOption>>, cx| {
                    let SelectEvent::Confirm(Some(value)) = event else {
                        return;
                    };
                    let presentation = match value.as_str() {
                        "inlineAndMenu" => TerminalCommandSuggestionPresentation::InlineAndMenu,
                        "inline" => TerminalCommandSuggestionPresentation::Inline,
                        "off" => TerminalCommandSuggestionPresentation::Off,
                        _ => return,
                    };
                    panel.edit_settings(
                        |settings| {
                            let suggestion = &mut settings.terminal.inline_suggestion;
                            suggestion.presentation = presentation;
                            suggestion.enabled =
                                presentation != TerminalCommandSuggestionPresentation::Off;
                        },
                        cx,
                    );
                },
            ),
            cx.subscribe(
                &accept_key,
                |panel, _, event: &SelectEvent<Vec<SuggestionSelectOption>>, cx| {
                    let SelectEvent::Confirm(Some(value)) = event else {
                        return;
                    };
                    let accept_key = match value.as_str() {
                        "rightArrow" => TerminalInlineSuggestionAcceptKey::RightArrow,
                        "disabled" => TerminalInlineSuggestionAcceptKey::Disabled,
                        _ => return,
                    };
                    panel.edit_settings(
                        |settings| {
                            settings.terminal.inline_suggestion.accept_key = accept_key;
                        },
                        cx,
                    );
                },
            ),
            cx.subscribe(
                &remote_refresh,
                |panel, _, event: &SelectEvent<Vec<SuggestionSelectOption>>, cx| {
                    let SelectEvent::Confirm(Some(value)) = event else {
                        return;
                    };
                    let remote_refresh = match value.as_str() {
                        "safe" => TerminalCommandSuggestionRemoteRefresh::Safe,
                        "off" => TerminalCommandSuggestionRemoteRefresh::Off,
                        _ => return,
                    };
                    panel.edit_settings(
                        |settings| {
                            let suggestion = &mut settings.terminal.inline_suggestion;
                            suggestion.remote_refresh = remote_refresh;
                            suggestion.remote_probe_enabled =
                                remote_refresh != TerminalCommandSuggestionRemoteRefresh::Off;
                        },
                        cx,
                    );
                },
            ),
        ];

        Self {
            presentation,
            accept_key,
            remote_refresh,
            _subscriptions: subscriptions,
        }
    }

    pub(in crate::features::preferences) fn sync_from_settings(
        &self,
        settings: &SettingsSnapshot,
        window: &mut Window,
        cx: &mut Context<PreferencesPanel>,
    ) {
        let suggestion = &settings.terminal.inline_suggestion;
        sync_suggestion_select(
            &self.presentation,
            presentation_option_value(suggestion.presentation).to_owned(),
            window,
            cx,
        );
        sync_suggestion_select(
            &self.accept_key,
            accept_key_option_value(suggestion.accept_key).to_owned(),
            window,
            cx,
        );
        sync_suggestion_select(
            &self.remote_refresh,
            remote_refresh_option_value(suggestion.remote_refresh).to_owned(),
            window,
            cx,
        );
    }
}

fn suggestion_select_options(specs: &[SuggestionSelectOptionSpec]) -> Vec<SuggestionSelectOption> {
    specs
        .iter()
        .map(|spec| SuggestionSelectOption {
            value: spec.value.to_owned(),
            label: crate::locale::text(spec.label_en),
        })
        .collect()
}

fn sync_suggestion_select(
    select: &Entity<SelectState<Vec<SuggestionSelectOption>>>,
    value: String,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) {
    if select
        .read(cx)
        .selected_value()
        .is_some_and(|selected| selected == &value)
    {
        return;
    }
    select.update(cx, |select, cx| {
        select.set_selected_value(&value, window, cx)
    });
}

fn presentation_option_value(value: TerminalCommandSuggestionPresentation) -> &'static str {
    match value {
        TerminalCommandSuggestionPresentation::Off => "off",
        TerminalCommandSuggestionPresentation::Inline => "inline",
        TerminalCommandSuggestionPresentation::InlineAndMenu => "inlineAndMenu",
    }
}

fn accept_key_option_value(value: TerminalInlineSuggestionAcceptKey) -> &'static str {
    match value {
        TerminalInlineSuggestionAcceptKey::Disabled => "disabled",
        TerminalInlineSuggestionAcceptKey::RightArrow => "rightArrow",
    }
}

fn remote_refresh_option_value(value: TerminalCommandSuggestionRemoteRefresh) -> &'static str {
    match value {
        TerminalCommandSuggestionRemoteRefresh::Off => "off",
        TerminalCommandSuggestionRemoteRefresh::Safe => "safe",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::features::preferences) enum KeywordColorTarget {
    LightForeground,
    LightBackground,
    DarkForeground,
    DarkBackground,
}

impl KeywordColorTarget {
    const ALL: [Self; 4] = [
        Self::LightForeground,
        Self::LightBackground,
        Self::DarkForeground,
        Self::DarkBackground,
    ];

    fn is_foreground(self) -> bool {
        matches!(self, Self::LightForeground | Self::DarkForeground)
    }

    fn is_light(self) -> bool {
        matches!(self, Self::LightForeground | Self::LightBackground)
    }

    fn fallback(self) -> &'static str {
        if self.is_foreground() {
            "#E5E7EB"
        } else {
            "#374151"
        }
    }

    pub(in crate::features::preferences) fn setting_value(
        self,
        colors: Option<&TerminalKeywordHighlightCustomColors>,
    ) -> Option<String> {
        let pair = if self.is_light() {
            colors.map(|colors| &colors.light)
        } else {
            colors.map(|colors| &colors.dark)
        };
        pair.and_then(|pair| {
            if self.is_foreground() {
                pair.foreground.clone()
            } else {
                pair.background.clone()
            }
        })
    }

    fn update(self, colors: &mut TerminalKeywordHighlightCustomColors, value: Option<String>) {
        let pair = if self.is_light() {
            &mut colors.light
        } else {
            &mut colors.dark
        };
        if self.is_foreground() {
            pair.foreground = value;
        } else {
            pair.background = value;
        }
    }

    pub(in crate::features::preferences) fn id_part(self) -> &'static str {
        match self {
            Self::LightForeground => "light-foreground",
            Self::LightBackground => "light-background",
            Self::DarkForeground => "dark-foreground",
            Self::DarkBackground => "dark-background",
        }
    }
}

pub(in crate::features::preferences) struct KeywordColorField {
    pub(in crate::features::preferences) target: KeywordColorTarget,
    pub(in crate::features::preferences) input: Entity<InputState>,
    pub(in crate::features::preferences) picker: Entity<ColorPickerState>,
    pub(in crate::features::preferences) picker_view:
        Entity<super::super::color_picker::ColorPickerView>,
}

#[derive(Clone)]
pub(in crate::features::preferences) struct KeywordEditSession {
    pub(in crate::features::preferences) base: Option<TerminalKeywordHighlightRule>,
    pub(in crate::features::preferences) draft: TerminalKeywordHighlightRule,
    pub(in crate::features::preferences) is_new: bool,
    return_rule_id: Option<String>,
    generation: u64,
    last_submitted: Option<TerminalKeywordHighlightRule>,
}

pub(in crate::features::preferences) struct KeywordPendingSave {
    rule: TerminalKeywordHighlightRule,
    draft: TerminalKeywordHighlightRule,
    generation: u64,
}

impl KeywordPendingSave {
    fn owns_session(&self, session: &KeywordEditSession) -> bool {
        self.generation == session.generation && self.rule.id == session.draft.id
    }
}

pub(in crate::features::preferences) struct KeywordDeleteUndoReceipt {
    pub(in crate::features::preferences) expires_at: Instant,
    pub(in crate::features::preferences) index: usize,
    pub(in crate::features::preferences) rule: TerminalKeywordHighlightRule,
    session: KeywordEditSession,
    generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::features::preferences) enum KeywordPresetNotice {
    Info(String),
    Success(String),
    Warning(String),
    Error(String),
}

#[derive(Clone, Debug)]
struct KeywordPresetPending {
    added_ids: Vec<String>,
    skipped: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KeywordPresetNoticeState {
    Message(KeywordPresetNotice),
    Imported { added: usize, skipped: usize },
}

impl KeywordPresetNoticeState {
    fn is_success(&self) -> bool {
        matches!(
            self,
            Self::Imported { .. } | Self::Message(KeywordPresetNotice::Success(_))
        )
    }
}

pub(in crate::features::preferences) struct KeywordEditorState {
    pub(in crate::features::preferences) search_input: Entity<InputState>,
    pub(in crate::features::preferences) pattern_input: Entity<InputState>,
    pub(in crate::features::preferences) note_input: Entity<TextareaState>,
    pub(in crate::features::preferences) colors: Vec<KeywordColorField>,
    pub(in crate::features::preferences) query: String,
    pub(in crate::features::preferences) session: Option<KeywordEditSession>,
    pub(in crate::features::preferences) save_pending: Option<KeywordPendingSave>,
    pub(in crate::features::preferences) error: Option<String>,
    preset_notice: Option<KeywordPresetNoticeState>,
    preset_pending: Option<KeywordPresetPending>,
    pub(in crate::features::preferences) undo_receipt: Option<KeywordDeleteUndoReceipt>,
    pub(in crate::features::preferences) list_scroll: ScrollHandle,
    pub(in crate::features::preferences) editor_scroll: ScrollHandle,
    pub(in crate::features::preferences) wide_layout: Option<bool>,
    parked_sessions: BTreeMap<String, KeywordEditSession>,
    session_generation: u64,
    _subscriptions: Vec<Subscription>,
    undo_task: Option<Task<()>>,
    undo_generation: u64,
}

impl KeywordEditorState {
    pub(in crate::features::preferences) fn new(
        window: &mut Window,
        cx: &mut Context<PreferencesPanel>,
    ) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text(
                "Search keywords, notes, or match modes",
            ))
        });
        let pattern_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text(
                "For example error, java-test, or error|exception",
            ))
        });
        let note_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text("Optional rule note"))
                .auto_grow(2, 5)
        });

        let mut subscriptions = vec![
            cx.subscribe(&search_input, |panel, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.keyword_editor.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.subscribe(&pattern_input, |panel, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.update_keyword_editor_pattern(input.read(cx).value().to_string(), cx);
                }
            }),
            cx.subscribe(&note_input, |panel, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.update_keyword_editor_note(input.read(cx).value().to_string(), cx);
                }
            }),
        ];

        let mut colors = Vec::with_capacity(KeywordColorTarget::ALL.len());
        for target in KeywordColorTarget::ALL {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("#RRGGBB"));
            let picker = cx.new(|cx| {
                ColorPickerState::new(window, cx)
                    .default_value(parse_hex_color(target.fallback()).unwrap())
            });
            subscriptions.push(cx.subscribe_in(
                &input,
                window,
                move |panel, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        panel.update_keyword_editor_color_text(
                            target,
                            input.read(cx).value().to_string(),
                            window,
                            cx,
                        );
                    }
                },
            ));
            subscriptions.push(cx.subscribe_in(
                &picker,
                window,
                move |panel, _, event: &ColorPickerEvent, window, cx| {
                    let ColorPickerEvent::Change(color) = event;
                    panel.update_keyword_editor_color(
                        target,
                        color.map(|color| color.to_hex()),
                        window,
                        cx,
                    );
                },
            ));
            let panel = cx.entity().downgrade();
            let on_sample: super::super::color_picker::ScreenColorPickerCallback =
                std::rc::Rc::new(move |picker, window, cx| {
                    let _ = panel.update(cx, |panel, cx| {
                        panel.sample_keyword_screen_color(picker, window, cx)
                    });
                });
            let picker_view = cx.new(|cx| {
                super::super::color_picker::ColorPickerView::new(
                    picker.clone(),
                    Some(on_sample),
                    window,
                    cx,
                )
            });
            colors.push(KeywordColorField {
                target,
                input,
                picker,
                picker_view,
            });
        }

        Self {
            search_input,
            pattern_input,
            note_input,
            colors,
            query: String::new(),
            session: None,
            save_pending: None,
            error: None,
            preset_notice: None,
            preset_pending: None,
            undo_receipt: None,
            list_scroll: ScrollHandle::default(),
            editor_scroll: ScrollHandle::default(),
            wide_layout: None,
            parked_sessions: BTreeMap::new(),
            session_generation: 0,
            _subscriptions: subscriptions,
            undo_task: None,
            undo_generation: 0,
        }
    }

    fn next_session_generation(&mut self) -> u64 {
        self.session_generation = self.session_generation.wrapping_add(1);
        self.session_generation
    }

    fn park_current_session(&mut self) {
        if let Some(session) = self.session.take()
            && (session.is_new
                || session.base.as_ref() != Some(&session.draft)
                || self.save_pending.as_ref().is_some_and(|pending| {
                    pending.generation == session.generation && pending.rule.id == session.draft.id
                }))
        {
            self.parked_sessions
                .insert(session.draft.id.clone(), session);
        }
    }

    fn session_for_rule(&mut self, rule: TerminalKeywordHighlightRule) -> KeywordEditSession {
        if let Some(mut session) = self.parked_sessions.remove(&rule.id) {
            if !session.is_new && session.base.as_ref() == Some(&session.draft) {
                session.base = Some(rule.clone());
                session.draft = rule;
            }
            session
        } else {
            let generation = self.next_session_generation();
            existing_session(rule, generation)
        }
    }

    pub(in crate::features::preferences) fn has_parked_new(&self) -> bool {
        self.parked_sessions.values().any(|session| session.is_new)
    }

    pub(super) fn has_unsaved_drafts(&self) -> bool {
        self.session
            .iter()
            .chain(self.parked_sessions.values())
            .any(|session| {
                let dirty = session.is_new || session.base.as_ref() != Some(&session.draft);
                let submitted = self.save_pending.as_ref().is_some_and(|pending| {
                    pending.owns_session(session) && pending.draft == session.draft
                });
                dirty && !submitted
            })
    }
}

impl PreferencesPanel {
    pub(in crate::features::preferences) fn choose_terminal_theme(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() || self.theme_import_loading {
            return;
        }
        self.theme_import_generation = self.theme_import_generation.wrapping_add(1);
        let generation = self.theme_import_generation;
        self.theme_import_loading = true;
        self.theme_import_error = None;
        let paths = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(crate::locale::text("Choose a terminal theme file")),
        });
        let loader = self.theme_import_loader.clone();
        let executor = self.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let selection = paths.await;
            let active = this
                .update(cx, |panel, _| {
                    panel.theme_import_generation == generation && panel.theme_import_loading
                })
                .unwrap_or(false);
            if !active {
                return;
            }
            let result = match selection {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        executor
                            .run(move |cancel| async move {
                                if cancel.is_cancelled() {
                                    return Err(AppError::cancelled("Theme import was cancelled"));
                                }
                                let (extension, name) = validate_theme_path(&path)?;
                                let loader = loader.ok_or_else(|| {
                                    AppError::infrastructure("The theme file loader is not configured")
                                })?;
                                let bytes =
                                    loader.load_theme_file(&path, MAX_THEME_IMPORT_BYTES).await;
                                if cancel.is_cancelled() {
                                    return Err(AppError::cancelled("Theme import was cancelled"));
                                }
                                parse_theme(extension, &bytes?, &name)
                            })
                            .await,
                    ),
                    None => None,
                },
                Ok(Ok(None)) => None,
                Ok(Err(_)) | Err(_) => Some(Err(AppError::infrastructure("The system file picker is unavailable"))),
            };
            let _ = this.update_in(cx, |panel, _, cx| {
                if panel.theme_import_generation != generation {
                    return;
                }
                panel.theme_import_loading = false;
                match result {
                    None => {}
                    Some(Err(error)) => {
                        panel.theme_import_error = Some(crate::locale::static_text(error.public_message()).to_owned())
                    }
                    Some(Ok(parsed)) if panel.settings_controls_locked() => {
                        panel.theme_import_error = Some(
                            crate::locale::text(
                                "Settings are currently read-only. Try again later.",
                            )
                            .to_string(),
                        );
                        let _ = parsed;
                    }
                    Some(Ok(parsed)) => {
                        let Some(settings) = panel.settings.as_ref().map(|draft| draft.value())
                        else {
                            panel.theme_import_error = Some(
                                crate::locale::text("Settings are not loaded. Try again.")
                                    .to_string(),
                            );
                            cx.notify();
                            return;
                        };
                        if settings.terminal.custom_color_schemes.len() >= 32 {
                            panel.theme_import_error = Some(
                                crate::locale::text("At most 32 custom themes can be saved.")
                                    .to_string(),
                            );
                        } else {
                            let id = loop {
                                let id = uuid::Uuid::new_v4().to_string();
                                if !settings
                                    .terminal
                                    .custom_color_schemes
                                    .iter()
                                    .any(|scheme| scheme.id == id)
                                {
                                    break id;
                                }
                            };
                            let scheme = parsed.into_scheme(id.clone());
                            panel.edit_settings(
                                |settings| {
                                    settings.terminal.custom_color_schemes.push(scheme);
                                    settings.terminal.custom_color_scheme_id = Some(id);
                                },
                                cx,
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::features::preferences) fn clear_keyword_preset_state(&mut self) {
        self.keyword_editor.preset_notice = None;
        self.keyword_editor.preset_pending = None;
    }

    pub(in crate::features::preferences) fn clear_keyword_preset_notice(&mut self) {
        self.keyword_editor.preset_notice = None;
    }

    pub(in crate::features::preferences) fn discard_pending_keyword_rule(&mut self) {
        let pending = self.keyword_editor.save_pending.as_ref().map(|pending| {
            (
                pending.rule.id.clone(),
                pending.generation,
                pending.draft.clone(),
            )
        });
        if let Some((id, generation, draft)) = pending {
            if let Some(session) = self.keyword_editor.session.as_mut() {
                if session.generation == generation && session.draft.id == id {
                    session.draft.clone_from(&draft);
                } else {
                    self.keyword_editor.session = None;
                }
            }
            self.keyword_editor.parked_sessions.retain(|_, session| {
                if session.generation == generation && session.draft.id == id {
                    session.draft.clone_from(&draft);
                    true
                } else {
                    false
                }
            });
        } else {
            self.keyword_editor.session = None;
            self.keyword_editor.parked_sessions.clear();
        }
        self.keyword_editor.error = None;
        self.clear_keyword_preset_state();
    }

    pub(super) fn reconcile_keyword_editor(
        &mut self,
        rules: &[TerminalKeywordHighlightRule],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_id = self
            .keyword_editor
            .session
            .as_ref()
            .filter(|session| !session.is_new)
            .map(|session| session.draft.id.clone());
        let selected = existing_id
            .as_deref()
            .and_then(|id| rules.iter().find(|rule| rule.id == id));

        let mut replacement = None;
        match self.keyword_editor.session.as_mut() {
            Some(session) if session.is_new => return,
            Some(session) if session.base.as_ref() != Some(&session.draft) => return,
            Some(session) => {
                if let Some(rule) = selected {
                    session.base = Some(rule.clone());
                    session.draft = rule.clone();
                } else {
                    replacement = rules.first().cloned();
                }
            }
            None => replacement = rules.first().cloned(),
        }
        if let Some(rule) = replacement {
            self.keyword_editor.session = Some(self.keyword_editor.session_for_rule(rule));
        } else if selected.is_none()
            && self
                .keyword_editor
                .session
                .as_ref()
                .is_some_and(|session| !session.is_new)
        {
            self.keyword_editor.session = None;
        }
        self.sync_keyword_editor_inputs(window, cx);
    }

    pub(in crate::features::preferences) fn sync_keyword_editor_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = self
            .keyword_editor
            .session
            .as_ref()
            .map(|session| session.draft.clone());
        let pattern = draft
            .as_ref()
            .map(|rule| rule.pattern.clone())
            .unwrap_or_default();
        let note = draft
            .as_ref()
            .map(|rule| rule.note.clone())
            .unwrap_or_default();
        set_input(&self.keyword_editor.pattern_input, pattern, window, cx);
        set_textarea(&self.keyword_editor.note_input, note, window, cx);
        for color in &self.keyword_editor.colors {
            let value = KeywordColorTarget::setting_value(
                color.target,
                draft.as_ref().and_then(|rule| rule.custom_colors.as_ref()),
            );
            set_input(&color.input, value.clone().unwrap_or_default(), window, cx);
            let picker_value = value
                .as_deref()
                .and_then(parse_hex_color)
                .unwrap_or_else(|| parse_hex_color(color.target.fallback()).unwrap());
            color
                .picker
                .update(cx, |state, cx| state.set_value(picker_value, window, cx));
        }
    }

    pub(in crate::features::preferences) fn import_keyword_highlight_preset(
        &mut self,
        group_id: KeywordHighlightPresetGroupId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() || self.keyword_editor.save_pending.is_some() {
            return;
        }
        let Some(settings_ref) = self.settings.as_ref() else {
            return;
        };
        if settings_ref.status() == DraftStatus::Saving {
            return;
        }
        let settings_value = settings_ref.value().clone();
        self.keyword_editor.preset_notice = None;
        self.keyword_editor.preset_pending = None;
        let previous_highlights = settings_value.terminal.keyword_highlights.clone();
        let empty_state_visible = previous_highlights.rules.is_empty()
            && !self
                .keyword_editor
                .session
                .as_ref()
                .is_some_and(|session| session.is_new);
        let plan = plan_keyword_highlight_preset_import(&previous_highlights.rules, group_id);
        match &plan.outcome {
            KeywordHighlightPresetImportOutcome::AlreadyPresent => {
                self.keyword_editor.preset_notice =
                    Some(KeywordPresetNoticeState::Message(KeywordPresetNotice::Info(
                        crate::locale::text(
                            "All preset rules in this group are already present; nothing was added.",
                        )
                        .to_string(),
                    )));
                cx.notify();
                return;
            }
            KeywordHighlightPresetImportOutcome::CapacityExceeded {
                available,
                required,
            } => {
                self.keyword_editor.preset_notice =
                    Some(KeywordPresetNoticeState::Message(KeywordPresetNotice::Error(
                        crate::locale::text(
                            format!(
                                "Not enough capacity: this group needs {required} new rules, but only {available} can be added."
                            ),
                        )
                        .to_string(),
                    )));
                cx.notify();
                return;
            }
            KeywordHighlightPresetImportOutcome::Imported => {}
        }

        let added_ids = plan
            .added_rules
            .iter()
            .map(|rule| rule.id.clone())
            .collect::<Vec<_>>();
        let skipped = plan.skipped;
        let expected_rule_count = previous_highlights.rules.len() + added_ids.len();
        let new_rules = plan.rules;
        self.edit_settings(
            |settings| settings.terminal.keyword_highlights.rules = new_rules,
            cx,
        );
        let applied = self.settings.as_ref().is_some_and(|draft| {
            draft.value().terminal.keyword_highlights.rules.len() == expected_rule_count
        });
        if !applied {
            self.keyword_editor.preset_notice =
                Some(KeywordPresetNoticeState::Message(KeywordPresetNotice::Error(
                    crate::locale::text(
                        "Preset rules could not be written to the current settings draft. Try again.",
                    )
                    .to_string(),
                )));
            cx.notify();
            return;
        }
        if !self.save_settings(cx) {
            let reason = self.status.clone().filter(|message| !message.is_empty());
            self.edit_settings(
                |settings| settings.terminal.keyword_highlights = previous_highlights,
                cx,
            );
            let message = match reason {
                Some(reason) => crate::locale::text(format!(
                    "Could not save preset rules; the original rules were restored: {reason}"
                )),
                None => crate::locale::text(
                    "Could not save preset rules. The original rules were restored; try again.",
                ),
            };
            self.keyword_editor.preset_notice = Some(KeywordPresetNoticeState::Message(
                KeywordPresetNotice::Error(message.to_string()),
            ));
            cx.notify();
            return;
        }
        self.keyword_editor.preset_pending = Some(KeywordPresetPending { added_ids, skipped });
        if empty_state_visible {
            let focus = self.keyword_editor.search_input.read(cx).focus_handle(cx);
            let panel = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                if panel
                    .upgrade()
                    .is_some_and(|panel| !panel.read(cx).has_leave_confirmation())
                {
                    window.focus(&focus, cx);
                }
            });
        }
        cx.notify();
    }

    pub(in crate::features::preferences) fn keyword_preset_notice(
        &self,
    ) -> Option<KeywordPresetNotice> {
        if self.keyword_editor.preset_pending.is_some() {
            let draft = self.settings.as_ref()?;
            return match draft.status() {
                DraftStatus::Saving => Some(KeywordPresetNotice::Info(
                    crate::locale::text("Saving preset rules…").to_string(),
                )),
                DraftStatus::Failed => Some(KeywordPresetNotice::Error(
                    crate::locale::text(
                        "Preset rules were not saved. The rules are preserved; retry saving.",
                    )
                    .to_string(),
                )),
                DraftStatus::ExternalConflict => Some(KeywordPresetNotice::Warning(
                    crate::locale::text(
                        "Settings changed externally. Preset rules are preserved; read back to verify.",
                    )
                    .to_string(),
                )),
                DraftStatus::OutcomeUnknown => Some(KeywordPresetNotice::Warning(
                    crate::locale::text(
                        "The save outcome is unconfirmed. Preset rules are preserved; read back to verify.",
                    )
                    .to_string(),
                )),
                DraftStatus::Ready => self.resolve_keyword_preset_notice(),
            };
        }
        self.resolve_keyword_preset_notice()
    }

    fn resolve_keyword_preset_notice(&self) -> Option<KeywordPresetNotice> {
        self.keyword_editor
            .preset_notice
            .as_ref()
            .map(|notice| match notice {
                KeywordPresetNoticeState::Message(message) => message.clone(),
                KeywordPresetNoticeState::Imported { added, skipped } => {
                    let enabled = self
                        .settings
                        .as_ref()
                        .is_none_or(|draft| draft.value().terminal.keyword_highlights.enabled);
                    KeywordPresetNotice::Success(preset_import_success_message(
                        *added, *skipped, enabled,
                    ))
                }
            })
    }

    pub(in crate::features::preferences) fn start_keyword_rule(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.screen_color_sampling.cancel();
        if self.settings_controls_locked() {
            return;
        }
        if self
            .keyword_editor
            .session
            .as_ref()
            .is_some_and(|session| session.is_new)
        {
            return;
        }
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value()) else {
            return;
        };
        if settings.terminal.keyword_highlights.rules.len() >= KEYWORD_RULE_LIMIT
            && !self.keyword_editor.has_parked_new()
        {
            self.keyword_editor.error = Some(
                crate::locale::text(format!(
                    "At most {KEYWORD_RULE_LIMIT} keyword rules can be saved."
                ))
                .to_string(),
            );
            cx.notify();
            return;
        }
        let return_rule_id = self
            .keyword_editor
            .session
            .as_ref()
            .map(|session| session.draft.id.clone())
            .or_else(|| {
                settings
                    .terminal
                    .keyword_highlights
                    .rules
                    .first()
                    .map(|rule| rule.id.clone())
            });
        self.keyword_editor.park_current_session();
        let pending_new = self
            .keyword_editor
            .parked_sessions
            .iter()
            .find_map(|(id, session)| session.is_new.then(|| id.clone()));
        self.keyword_editor.session = if let Some(id) = pending_new {
            self.keyword_editor.parked_sessions.remove(&id)
        } else {
            let generation = self.keyword_editor.next_session_generation();
            Some(KeywordEditSession {
                base: None,
                draft: TerminalKeywordHighlightRule::new("", ""),
                is_new: true,
                return_rule_id,
                generation,
                last_submitted: None,
            })
        };
        self.keyword_editor.error = None;
        self.keyword_editor.preset_notice = None;
        self.keyword_editor
            .editor_scroll
            .set_offset(Default::default());
        self.sync_keyword_editor_inputs(window, cx);
        cx.notify();
    }

    pub(in crate::features::preferences) fn select_keyword_rule(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.screen_color_sampling.cancel();
        if self
            .keyword_editor
            .session
            .as_ref()
            .is_some_and(|session| session.draft.id == id)
        {
            return;
        }
        let Some(rule) = self.settings.as_ref().and_then(|draft| {
            draft
                .value()
                .terminal
                .keyword_highlights
                .rules
                .iter()
                .find(|rule| rule.id == id)
                .cloned()
        }) else {
            return;
        };
        self.keyword_editor.park_current_session();
        self.keyword_editor.session = Some(self.keyword_editor.session_for_rule(rule));
        self.keyword_editor.error = None;
        self.keyword_editor.preset_notice = None;
        self.keyword_editor
            .editor_scroll
            .set_offset(Default::default());
        self.sync_keyword_editor_inputs(window, cx);
        cx.notify();
    }

    fn update_keyword_editor_pattern(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(session) = self.keyword_editor.session.as_mut() {
            session.draft.pattern = truncate_chars(value, KEYWORD_PATTERN_LIMIT);
            self.keyword_editor.error = None;
            self.keyword_editor.preset_notice = None;
            cx.notify();
        }
    }

    fn update_keyword_editor_note(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(session) = self.keyword_editor.session.as_mut() {
            session.draft.note = truncate_chars(value, KEYWORD_NOTE_LIMIT);
            self.keyword_editor.error = None;
            self.keyword_editor.preset_notice = None;
            cx.notify();
        }
    }

    fn update_keyword_editor_color_text(
        &mut self,
        target: KeywordColorTarget,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.trim().to_ascii_uppercase();
        let setting_value = (!value.is_empty()).then_some(value.clone());
        self.apply_keyword_editor_color(target, setting_value, cx);
        if let (Some(color), Some(field)) = (
            parse_hex_color(&value),
            self.keyword_editor
                .colors
                .iter()
                .find(|field| field.target == target),
        ) {
            field
                .picker
                .update(cx, |state, cx| state.set_value(color, window, cx));
        }
    }

    pub(in crate::features::preferences) fn update_keyword_editor_color(
        &mut self,
        target: KeywordColorTarget,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.map(|value| value.to_ascii_uppercase());
        self.apply_keyword_editor_color(target, value.clone(), cx);
        if let Some(field) = self
            .keyword_editor
            .colors
            .iter()
            .find(|field| field.target == target)
        {
            set_input(&field.input, value.unwrap_or_default(), window, cx);
        }
    }

    fn apply_keyword_editor_color(
        &mut self,
        target: KeywordColorTarget,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.keyword_editor.session.as_mut() {
            target.update(
                session
                    .draft
                    .custom_colors
                    .get_or_insert_with(Default::default),
                value,
            );
            self.keyword_editor.error = None;
            self.keyword_editor.preset_notice = None;
            cx.notify();
        }
    }

    pub(in crate::features::preferences) fn set_keyword_rule_style(
        &mut self,
        style: TerminalKeywordHighlightStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.keyword_editor.session.as_mut() {
            if style == TerminalKeywordHighlightStyle::Custom
                && session.draft.custom_colors.is_none()
            {
                session.draft.custom_colors = Some(preset_custom_colors(session.draft.style));
            }
            session.draft.style = style;
            self.keyword_editor.error = None;
            self.keyword_editor.preset_notice = None;
            self.sync_keyword_editor_inputs(window, cx);
            cx.notify();
        }
    }

    pub(in crate::features::preferences) fn update_keyword_rule_draft(
        &mut self,
        update: impl FnOnce(&mut TerminalKeywordHighlightRule),
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.keyword_editor.session.as_mut() {
            update(&mut session.draft);
            self.keyword_editor.error = None;
            self.keyword_editor.preset_notice = None;
            cx.notify();
        }
    }

    pub(in crate::features::preferences) fn save_keyword_rule(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() {
            return;
        }
        if self.keyword_editor.save_pending.is_some() {
            return;
        }
        let Some(session) = self.keyword_editor.session.as_ref() else {
            return;
        };
        let mut candidate = session.draft.clone();
        let is_new = session.is_new;
        let draft = session.draft.clone();
        let generation = session.generation;
        let base = session.base.clone();
        let last_submitted = session.last_submitted.clone();
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return;
        };
        let rules = &settings.terminal.keyword_highlights.rules;
        let existing = rules.iter().find(|rule| rule.id == candidate.id);
        let retrying = existing.is_some() && existing == last_submitted.as_ref();
        if is_new && existing.is_some() && !retrying {
            self.keyword_editor.error =
                Some(crate::locale::text("The rule ID conflicts with another rule.").to_string());
            cx.notify();
            return;
        }
        let error = validate_keyword_rule(&candidate, rules, is_new && !retrying);
        if let Some(error) = error {
            self.keyword_editor.error = Some(error);
            cx.notify();
            return;
        }

        candidate.pattern = candidate.pattern.trim().to_owned();
        candidate.note = candidate.note.trim().to_owned();
        normalize_rule_colors(&mut candidate);
        if !is_new && !retrying && base.as_ref() == Some(&candidate) && existing == Some(&candidate)
        {
            if let Some(session) = self.keyword_editor.session.as_mut() {
                session.draft = candidate;
            }
            self.keyword_editor.error = None;
            self.sync_keyword_editor_inputs(window, cx);
            cx.notify();
            return;
        }
        let mut next = settings.terminal.keyword_highlights.clone();
        if is_new && !retrying {
            next.rules.push(candidate.clone());
        } else if let Some(rule) = next.rules.iter_mut().find(|rule| rule.id == candidate.id) {
            if base.as_ref() != Some(&*rule) && !retrying {
                self.keyword_editor.error = Some(crate::locale::text(
                    "This rule changed externally. The draft is retained; review it before cancelling or editing again.",
                ).to_string());
                cx.notify();
                return;
            }
            *rule = candidate.clone();
        } else {
            self.keyword_editor.error = Some(
                crate::locale::text(
                    "This rule was removed from settings; the draft was not saved.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if let Some(session) = self.keyword_editor.session.as_mut() {
            session.last_submitted = Some(candidate.clone());
        }
        self.keyword_editor.save_pending = Some(KeywordPendingSave {
            rule: candidate,
            draft,
            generation,
        });
        self.edit_settings(|settings| settings.terminal.keyword_highlights = next, cx);
        self.keyword_editor.error = None;
        if !self.save_settings(cx) {
            self.fail_keyword_rule_save(cx);
        }
        let _ = window;
        cx.notify();
    }

    pub(in crate::features::preferences) fn confirm_keyword_rule_saved(
        &mut self,
        saved: &SettingsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(preset_pending) = self.keyword_editor.preset_pending.take() {
            let saved_rules = &saved.terminal.keyword_highlights.rules;
            let persisted_added = preset_pending
                .added_ids
                .iter()
                .filter(|id| saved_rules.iter().any(|rule| &rule.id == *id))
                .count();
            if persisted_added > 0 {
                self.keyword_editor.preset_notice = Some(KeywordPresetNoticeState::Imported {
                    added: persisted_added,
                    skipped: preset_pending.skipped,
                });
            } else {
                self.keyword_editor.preset_notice = None;
            }
            cx.notify();
        } else if self
            .keyword_editor
            .preset_notice
            .as_ref()
            .is_some_and(|notice| !notice.is_success())
        {
            self.keyword_editor.preset_notice = None;
            cx.notify();
        }
        let Some(pending) = self.keyword_editor.save_pending.as_ref() else {
            return;
        };
        let Some(rule) = saved
            .terminal
            .keyword_highlights
            .rules
            .iter()
            .find(|rule| rule.id == pending.rule.id)
        else {
            return;
        };
        if rule != &pending.rule {
            return;
        }
        let Some(pending) = self.keyword_editor.save_pending.take() else {
            return;
        };
        let active_matches = self.keyword_editor.session.as_ref().is_some_and(|session| {
            session.generation == pending.generation && session.draft.id == rule.id
        });
        if active_matches {
            if let Some(session) = self.keyword_editor.session.as_mut() {
                apply_keyword_save_receipt(session, &pending, rule);
            }
            self.keyword_editor.error = None;
            self.sync_keyword_editor_inputs(window, cx);
        } else if let Some(session) = self.keyword_editor.parked_sessions.get_mut(&rule.id)
            && session.generation == pending.generation
        {
            apply_keyword_save_receipt(session, &pending, rule);
        }
        cx.notify();
    }

    pub(in crate::features::preferences) fn fail_keyword_rule_save(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if let Some(pending) = self.keyword_editor.save_pending.take() {
            self.restore_failed_keyword_projection(&pending.rule, cx);
            if self.keyword_editor.session.as_ref().is_some_and(|session| {
                session.generation == pending.generation && session.draft.id == pending.rule.id
            }) {
                self.keyword_editor.error = Some(
                    crate::locale::text(
                        "The rule was not saved. The draft is retained and can be retried.",
                    )
                    .to_string(),
                );
            }
            cx.notify();
        }
    }

    fn restore_failed_keyword_projection(
        &mut self,
        submitted: &TerminalKeywordHighlightRule,
        cx: &mut Context<Self>,
    ) {
        let rollback = self.settings.as_ref().and_then(|settings| {
            let current = settings
                .value()
                .terminal
                .keyword_highlights
                .rules
                .iter()
                .find(|rule| rule.id == submitted.id);
            (current == Some(submitted)).then(|| {
                let confirmed = settings
                    .baseline_value()
                    .terminal
                    .keyword_highlights
                    .rules
                    .iter()
                    .find(|rule| rule.id == submitted.id)
                    .cloned();
                (settings.value().clone(), confirmed, settings.status())
            })
        });
        let Some((mut value, confirmed, status)) = rollback else {
            return;
        };
        let rules = &mut value.terminal.keyword_highlights.rules;
        if let Some(index) = rules.iter().position(|rule| rule.id == submitted.id) {
            if let Some(confirmed) = confirmed {
                rules[index] = confirmed;
            } else {
                rules.remove(index);
            }
        }
        if status == super::super::DraftStatus::Saving {
            if self
                .settings
                .as_mut()
                .is_some_and(|draft| draft.replace_value_during_save(value.clone()).is_ok())
            {
                self.refresh_settings_issues();
                cx.emit(PreferencesEvent::SettingsPreview(value));
                cx.notify();
            }
        } else if !self.settings_controls_locked() {
            self.edit_settings(|settings| *settings = value, cx);
        }
    }

    pub(in crate::features::preferences) fn cancel_keyword_rule(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keyword_editor.save_pending.is_some() {
            return;
        }
        self.screen_color_sampling.cancel();
        let failed_submission = self
            .keyword_editor
            .session
            .as_ref()
            .and_then(|session| session.last_submitted.as_ref().cloned());
        if let Some(submitted) = failed_submission {
            self.restore_failed_keyword_projection(&submitted, cx);
        }
        let return_rule_id = self
            .keyword_editor
            .session
            .as_ref()
            .and_then(|session| session.return_rule_id.clone());
        let current_id = self
            .keyword_editor
            .session
            .as_ref()
            .filter(|session| !session.is_new)
            .map(|session| session.draft.id.clone());
        let settings = self.settings.as_ref().map(|draft| draft.value().clone());
        let rule = settings.as_ref().and_then(|settings| {
            let rules = &settings.terminal.keyword_highlights.rules;
            current_id
                .as_deref()
                .or(return_rule_id.as_deref())
                .and_then(|id| rules.iter().find(|rule| rule.id == id))
                .or_else(|| rules.first())
                .cloned()
        });
        self.keyword_editor.session = None;
        self.keyword_editor.session = rule.map(|rule| {
            if current_id.is_some() {
                self.keyword_editor.parked_sessions.remove(&rule.id);
            }
            self.keyword_editor.session_for_rule(rule)
        });
        self.keyword_editor.error = None;
        self.keyword_editor.preset_notice = None;
        self.keyword_editor
            .editor_scroll
            .set_offset(Default::default());
        self.sync_keyword_editor_inputs(window, cx);
        cx.notify();
    }

    pub(in crate::features::preferences) fn toggle_keyword_rule(
        &mut self,
        id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() || self.keyword_editor.save_pending.is_some() {
            return;
        }
        self.keyword_editor.preset_notice = None;
        self.edit_settings(
            |settings| {
                if let Some(rule) = settings
                    .terminal
                    .keyword_highlights
                    .rules
                    .iter_mut()
                    .find(|rule| rule.id == id)
                {
                    rule.enabled = enabled;
                }
            },
            cx,
        );
        if let Some(session) = self
            .keyword_editor
            .session
            .as_mut()
            .filter(|session| session.draft.id == id)
        {
            session.draft.enabled = enabled;
            if let Some(base) = session.base.as_mut() {
                base.enabled = enabled;
            }
        }
        if let Some(session) = self.keyword_editor.parked_sessions.get_mut(id) {
            session.draft.enabled = enabled;
            if let Some(base) = session.base.as_mut() {
                base.enabled = enabled;
            }
        }
    }

    pub(in crate::features::preferences) fn set_keyword_rule_trigger(
        &mut self,
        id: &str,
        action: TerminalKeywordTriggerAction,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() || self.keyword_editor.save_pending.is_some() {
            return;
        }
        self.keyword_editor.preset_notice = None;
        self.edit_settings(
            |settings| {
                if let Some(rule) = settings
                    .terminal
                    .keyword_highlights
                    .rules
                    .iter_mut()
                    .find(|rule| rule.id == id)
                {
                    rule.trigger_action = action;
                }
            },
            cx,
        );
        if let Some(session) = self
            .keyword_editor
            .session
            .as_mut()
            .filter(|session| session.draft.id == id)
        {
            session.draft.trigger_action = action;
            if let Some(base) = session.base.as_mut() {
                base.trigger_action = action;
            }
        }
        if let Some(session) = self.keyword_editor.parked_sessions.get_mut(id) {
            session.draft.trigger_action = action;
            if let Some(base) = session.base.as_mut() {
                base.trigger_action = action;
            }
        }
    }

    pub(in crate::features::preferences) fn move_keyword_rule(
        &mut self,
        id: &str,
        offset: isize,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() || self.keyword_editor.save_pending.is_some() {
            return;
        }
        self.keyword_editor.preset_notice = None;
        self.edit_settings(
            |settings| {
                let rules = &mut settings.terminal.keyword_highlights.rules;
                let Some(index) = rules.iter().position(|rule| rule.id == id) else {
                    return;
                };
                let target = index
                    .saturating_add_signed(offset)
                    .min(rules.len().saturating_sub(1));
                if target < rules.len() {
                    let rule = rules.remove(index);
                    rules.insert(target, rule);
                }
            },
            cx,
        );
    }

    pub(in crate::features::preferences) fn move_keyword_rule_before(
        &mut self,
        source_id: &str,
        target_id: &str,
        cx: &mut Context<Self>,
    ) {
        if source_id == target_id
            || self.settings_controls_locked()
            || self.keyword_editor.save_pending.is_some()
        {
            return;
        }
        self.keyword_editor.preset_notice = None;
        self.edit_settings(
            |settings| {
                let rules = &mut settings.terminal.keyword_highlights.rules;
                let Some(source_index) = rules.iter().position(|rule| rule.id == source_id) else {
                    return;
                };
                let Some(target_index) = rules.iter().position(|rule| rule.id == target_id) else {
                    return;
                };
                let source = rules.remove(source_index);
                let adjusted_target = if source_index < target_index {
                    target_index - 1
                } else {
                    target_index
                };
                rules.insert(adjusted_target, source);
            },
            cx,
        );
    }

    pub(in crate::features::preferences) fn delete_selected_keyword_rule(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() || self.keyword_editor.save_pending.is_some() {
            return;
        }
        let Some(session) = self
            .keyword_editor
            .session
            .as_ref()
            .filter(|session| !session.is_new)
        else {
            return;
        };
        let id = session.draft.id.clone();
        let deleted_session = session.clone();
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return;
        };
        let Some(index) = settings
            .terminal
            .keyword_highlights
            .rules
            .iter()
            .position(|rule| rule.id == id)
        else {
            return;
        };
        let deleted = settings.terminal.keyword_highlights.rules[index].clone();
        let mut rules = settings.terminal.keyword_highlights.rules.clone();
        rules.remove(index);
        self.keyword_editor.preset_notice = None;
        self.edit_settings(
            |settings| settings.terminal.keyword_highlights.rules = rules.clone(),
            cx,
        );
        let next = rules.get(index.min(rules.len().saturating_sub(1))).cloned();
        self.keyword_editor.session = next.map(|rule| self.keyword_editor.session_for_rule(rule));
        self.keyword_editor.error = None;
        self.keyword_editor
            .editor_scroll
            .set_offset(Default::default());
        self.sync_keyword_editor_inputs(window, cx);
        self.keyword_editor.undo_generation = self.keyword_editor.undo_generation.wrapping_add(1);
        let generation = self.keyword_editor.undo_generation;
        self.keyword_editor.undo_receipt = Some(KeywordDeleteUndoReceipt {
            expires_at: Instant::now() + KEYWORD_DELETE_UNDO_WINDOW,
            index,
            rule: deleted,
            session: deleted_session,
            generation,
        });
        let timer_generation = generation;
        self.keyword_editor.undo_task = Some(cx.spawn(async move |panel_entity, cx| {
            cx.background_executor()
                .timer(KEYWORD_DELETE_UNDO_WINDOW)
                .await;
            let _ = panel_entity.update(cx, |panel, cx| {
                if panel.keyword_editor.undo_generation == timer_generation {
                    panel.keyword_editor.undo_receipt = None;
                    panel.keyword_editor.undo_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    pub(in crate::features::preferences) fn undo_keyword_rule_delete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() {
            return;
        }
        let Some(receipt) = self.keyword_editor.undo_receipt.take() else {
            return;
        };
        if receipt.generation != self.keyword_editor.undo_generation
            || receipt.expires_at <= Instant::now()
        {
            self.keyword_editor.undo_task = None;
            cx.notify();
            return;
        }
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            self.keyword_editor.undo_receipt = Some(receipt);
            return;
        };
        if settings
            .terminal
            .keyword_highlights
            .rules
            .iter()
            .any(|rule| rule.id == receipt.rule.id)
        {
            self.keyword_editor.undo_task = None;
            cx.notify();
            return;
        }
        if settings.terminal.keyword_highlights.rules.len() >= KEYWORD_RULE_LIMIT {
            self.keyword_editor.undo_receipt = Some(receipt);
            self.status = Some(
                crate::locale::text(format!(
                    "The {KEYWORD_RULE_LIMIT}-rule limit prevents restoring this rule."
                ))
                .to_string(),
            );
            cx.notify();
            return;
        }
        let mut rules = settings.terminal.keyword_highlights.rules;
        rules.insert(receipt.index.min(rules.len()), receipt.rule.clone());
        self.keyword_editor.preset_notice = None;
        self.edit_settings(
            |settings| settings.terminal.keyword_highlights.rules = rules,
            cx,
        );
        self.keyword_editor.park_current_session();
        self.keyword_editor.session = Some(receipt.session);
        self.keyword_editor.undo_generation = self.keyword_editor.undo_generation.wrapping_add(1);
        self.keyword_editor.undo_task = None;
        self.keyword_editor.error = None;
        self.keyword_editor
            .editor_scroll
            .set_offset(Default::default());
        self.sync_keyword_editor_inputs(window, cx);
        cx.notify();
    }
}

fn existing_session(rule: TerminalKeywordHighlightRule, generation: u64) -> KeywordEditSession {
    KeywordEditSession {
        base: Some(rule.clone()),
        draft: rule,
        is_new: false,
        return_rule_id: None,
        generation,
        last_submitted: None,
    }
}

fn apply_keyword_save_receipt(
    session: &mut KeywordEditSession,
    pending: &KeywordPendingSave,
    rule: &TerminalKeywordHighlightRule,
) {
    if session.draft == pending.draft {
        session.draft = rule.clone();
    }
    session.base = Some(rule.clone());
    session.is_new = false;
    session.last_submitted = None;
}

fn truncate_chars(value: String, limit: usize) -> String {
    value.chars().take(limit).collect()
}

pub(in crate::features::preferences) fn parse_hex_color(value: &str) -> Option<gpui_kit::Hsla> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(rgb(u32::from_str_radix(digits, 16).ok()?).into())
}

pub(in crate::features::preferences) fn preset_custom_colors(
    style: TerminalKeywordHighlightStyle,
) -> TerminalKeywordHighlightCustomColors {
    use TerminalKeywordHighlightStyle as Style;
    let (light_foreground, light_background, dark_foreground, dark_background) = match style {
        Style::Red => ("#991B1B", "#FEE2E2", "#FCA5A5", "#450A0A"),
        Style::Orange => ("#9A3412", "#FFEDD5", "#FDBA74", "#431407"),
        Style::Yellow | Style::Custom => ("#854D0E", "#FEF9C3", "#FDE047", "#422006"),
        Style::Green => ("#166534", "#DCFCE7", "#86EFAC", "#052E16"),
        Style::Cyan => ("#155E75", "#CFFAFE", "#67E8F9", "#083344"),
        Style::Blue => ("#1E40AF", "#DBEAFE", "#93C5FD", "#172554"),
        Style::Purple => ("#6B21A8", "#F3E8FF", "#D8B4FE", "#3B0764"),
        Style::Pink => ("#9D174D", "#FCE7F3", "#F9A8D4", "#500724"),
    };
    TerminalKeywordHighlightCustomColors {
        light: dustterm_application::preferences::TerminalKeywordHighlightColorPair {
            foreground: Some(light_foreground.to_owned()),
            background: Some(light_background.to_owned()),
        },
        dark: dustterm_application::preferences::TerminalKeywordHighlightColorPair {
            foreground: Some(dark_foreground.to_owned()),
            background: Some(dark_background.to_owned()),
        },
    }
}

fn validate_keyword_rule(
    rule: &TerminalKeywordHighlightRule,
    stored: &[TerminalKeywordHighlightRule],
    is_new: bool,
) -> Option<String> {
    let pattern = rule.pattern.trim();
    if pattern.is_empty() || pattern.chars().count() > KEYWORD_PATTERN_LIMIT {
        return Some(
            crate::locale::text("A keyword is required and must be at most 256 characters.")
                .to_string(),
        );
    }
    if rule.note.chars().count() > KEYWORD_NOTE_LIMIT {
        return Some(crate::locale::text("Notes must be at most 160 characters.").to_string());
    }
    if is_new && stored.len() >= KEYWORD_RULE_LIMIT {
        return Some(
            crate::locale::text(format!(
                "At most {KEYWORD_RULE_LIMIT} keyword rules can be saved."
            ))
            .to_string(),
        );
    }
    if stored
        .iter()
        .filter(|candidate| candidate.id == rule.id)
        .count()
        > 1
    {
        return Some(crate::locale::text("The rule ID conflicts with another rule.").to_string());
    }
    if rule.match_mode == TerminalKeywordHighlightMatchMode::Regex {
        if ["(?=", "(?!", "(?<=", "(?<!", "\\1", "\\2", "\\k"]
            .iter()
            .any(|unsupported| pattern.contains(unsupported))
        {
            return Some(
                crate::locale::text(
                    "Regular expressions do not support lookaround or backreferences.",
                )
                .to_string(),
            );
        }
        let regex = match regex::RegexBuilder::new(pattern)
            .case_insensitive(!rule.case_sensitive)
            .size_limit(1_000_000)
            .dfa_size_limit(1_000_000)
            .build()
        {
            Ok(regex) => regex,
            Err(_) => {
                return Some(crate::locale::text("The regular expression is invalid.").to_string());
            }
        };
        if ["", "a", "0", " ", "Medium", "ERROR"].iter().any(|probe| {
            regex
                .find_iter(probe)
                .any(|matched| matched.start() == matched.end())
        }) {
            return Some(
                crate::locale::text("The regular expression cannot match empty text.").to_string(),
            );
        }
    }
    if rule.style == TerminalKeywordHighlightStyle::Custom {
        let Some(colors) = rule.custom_colors.as_ref() else {
            return Some(
                crate::locale::text("Custom colors are required for both light and dark themes.")
                    .to_string(),
            );
        };
        for pair in [&colors.light, &colors.dark] {
            for value in [&pair.foreground, &pair.background].into_iter().flatten() {
                if parse_hex_color(value).is_none() {
                    return Some(
                        crate::locale::text("Colors must use #RRGGBB format.").to_string(),
                    );
                }
            }
        }
        if [&colors.light, &colors.dark]
            .iter()
            .any(|pair| pair.foreground.is_none() && pair.background.is_none())
        {
            return Some(
                crate::locale::text("Each theme needs at least a foreground or background color.")
                    .to_string(),
            );
        }
    }
    None
}

fn normalize_rule_colors(rule: &mut TerminalKeywordHighlightRule) {
    let Some(colors) = rule.custom_colors.as_mut() else {
        return;
    };
    for value in [
        &mut colors.light.foreground,
        &mut colors.light.background,
        &mut colors.dark.foreground,
        &mut colors.dark.background,
    ]
    .into_iter()
    .flatten()
    {
        *value = value.trim().to_ascii_uppercase();
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/preferences_suggestion_select_mapping.rs"]
mod suggestion_select_mapping_tests;
