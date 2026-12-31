//! Choice of the font of the interface.

use dustterm_application::preferences::SettingsSnapshot;
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, SharedString, Subscription, Window,
    component::{
        IndexPath,
        searchable_list::{SearchableListItem, SearchableVec},
        select::{Select, SelectEvent, SelectState},
    },
    prelude::*,
};

use crate::theme::ThemeTokens;

use super::panel::PreferencesPanel;

/// A font in the list; the empty name is the font of the system.
#[derive(Clone)]
struct FontChoice(String);

impl SearchableListItem for FontChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        if self.0.is_empty() {
            crate::locale::text("System font (default)")
        } else {
            self.0.clone().into()
        }
    }

    fn value(&self) -> &String {
        &self.0
    }
}

struct InterfaceFontPicker {
    select: Entity<SelectState<SearchableVec<FontChoice>>>,
    _subscriptions: [Subscription; 2],
}

impl InterfaceFontPicker {
    fn new(
        owner: Entity<PreferencesPanel>,
        chosen: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut names = vec![String::new()];
        // Names with a dot are internal ones of the system.
        names.extend(
            window
                .text_system()
                .all_font_names()
                .into_iter()
                .filter(|name| !name.is_empty() && !name.starts_with(['.', '@'])),
        );
        // A font that was removed from the system stays visible as the chosen one.
        if !names.iter().any(|name| name == chosen) {
            names.push(chosen.to_owned());
        }
        let selected = names.iter().position(|name| name == chosen).map(IndexPath::new);
        let choices = SearchableVec::new(names.into_iter().map(FontChoice).collect::<Vec<_>>());
        let select =
            cx.new(|cx| SelectState::new(choices, selected, window, cx).searchable(true));
        let weak_owner = owner.downgrade();
        let selection = cx.subscribe(
            &select,
            move |_, _, event: &SelectEvent<SearchableVec<FontChoice>>, cx| {
                let SelectEvent::Confirm(Some(name)) = event else {
                    return;
                };
                let name = name.clone();
                let _ = weak_owner.update(cx, |panel, cx| {
                    panel.edit_settings(|settings| settings.interface_font = name, cx);
                });
            },
        );
        let observation = cx.observe_in(&owner, window, |picker, owner, window, cx| {
            let Some(chosen) = owner
                .read(cx)
                .settings
                .as_ref()
                .map(|settings| settings.value().interface_font.clone())
            else {
                return;
            };
            if picker.select.read(cx).selected_value() != Some(&chosen) {
                picker
                    .select
                    .update(cx, |select, cx| select.set_selected_value(&chosen, window, cx));
            }
        });
        Self { select, _subscriptions: [selection, observation] }
    }
}

pub(super) fn interface_font_select(
    settings: &SettingsSnapshot,
    owner: Entity<PreferencesPanel>,
    locked: bool,
    theme: ThemeTokens,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let chosen = settings.interface_font.clone();
    let picker = window.use_keyed_state("preferences-interface-font-picker", cx, |window, cx| {
        InterfaceFontPicker::new(owner, &chosen, window, cx)
    });
    let select = picker.read(cx).select.clone();
    Select::new(&select)
        .id("interface-font-family")
        .h(theme.metrics.control_height)
        .accessibility_label(crate::locale::text("Interface font"))
        .search_placeholder(crate::locale::text("Search fonts"))
        .disabled(locked)
        .bg(theme.field_surface())
        .border_color(theme.strong_border())
        .rounded(theme.control_radius)
        .w_full()
}
