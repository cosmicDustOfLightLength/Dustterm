//! Colours that the user picks from a palette or types as `#RRGGBB`.

use dustterm_application::preferences::{
    AppColorScheme, SettingsSnapshot,
    settings::{AppColorRole, HexColor},
};
use gpui_kit::{
    Context, Entity, SharedString, Subscription, Window,
    component::{
        Colorize as _,
        color_picker::{ColorPickerEvent, ColorPickerState},
        input::{InputEvent, InputState},
    },
    prelude::*,
    rgb,
};

use super::{PreferencesPanel, set_input};
use crate::features::preferences::color_picker::ColorPickerView;

/// The setting behind a field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::features::preferences) enum ColorTarget {
    App { dark: bool, role: AppColorRole },
}

impl ColorTarget {
    fn all() -> impl Iterator<Item = Self> {
        [true, false].into_iter().flat_map(|dark| {
            AppColorRole::ALL.iter().map(move |role| Self::App { dark, role: *role })
        })
    }

    pub(in crate::features::preferences) fn id(self) -> String {
        match self {
            Self::App { dark, role } => {
                format!("app-{}-{}", if dark { "dark" } else { "light" }, role.id())
            }
        }
    }

    pub(in crate::features::preferences) fn label(self) -> SharedString {
        crate::locale::text(match self {
            Self::App { role, .. } => match role {
                AppColorRole::Background => "Background",
                AppColorRole::Sidebar => "Side panels",
                AppColorRole::Panel => "Windows and menus",
                AppColorRole::Text => "Text",
                AppColorRole::MutedText => "Less important text",
                AppColorRole::Accent => "Accent",
                AppColorRole::Button => "Buttons",
                AppColorRole::Border => "Borders",
            },
        })
    }

    fn value(self, settings: &SettingsSnapshot) -> Option<HexColor> {
        match self {
            Self::App { dark, role } => {
                let palette = settings.custom_app_colors.mode(dark);
                Some(crate::theme::custom_app_color(palette, dark, role))
            }
        }
    }

    fn set(self, settings: &mut SettingsSnapshot, color: HexColor) {
        match self {
            Self::App { dark, role } => {
                settings.custom_app_colors.mode_mut(dark).set(role, Some(color));
            }
        }
    }
}

pub(in crate::features::preferences) struct ColorField {
    pub(in crate::features::preferences) target: ColorTarget,
    pub(in crate::features::preferences) input: Entity<InputState>,
    pub(in crate::features::preferences) picker: Entity<ColorPickerState>,
    pub(in crate::features::preferences) picker_view: Entity<ColorPickerView>,
    _subscriptions: [Subscription; 2],
}

impl ColorField {
    pub(super) fn all(window: &mut Window, cx: &mut Context<PreferencesPanel>) -> Vec<Self> {
        ColorTarget::all().map(|target| Self::new(target, window, cx)).collect()
    }

    fn new(target: ColorTarget, window: &mut Window, cx: &mut Context<PreferencesPanel>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("#RRGGBB"));
        let picker = cx.new(|cx| ColorPickerState::new(window, cx));
        let typed = cx.subscribe_in(
            &input,
            window,
            move |panel, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(color) = HexColor::parse(&input.read(cx).value())
                {
                    panel.choose_color(target, color, window, cx);
                }
            },
        );
        let picked = cx.subscribe_in(
            &picker,
            window,
            move |panel, _, event: &ColorPickerEvent, window, cx| {
                let ColorPickerEvent::Change(color) = event;
                let color = color.map(|color| color.to_hex());
                if let Some(color) = color.as_deref().and_then(HexColor::parse) {
                    panel.choose_color(target, color, window, cx);
                }
            },
        );
        let picker_view = cx.new(|cx| ColorPickerView::new(picker.clone(), None, window, cx));
        Self {
            target,
            input,
            picker,
            picker_view,
            _subscriptions: [typed, picked],
        }
    }

    /// Shows a colour that came from the settings or from the other half of the field.
    fn show(&self, color: HexColor, window: &mut Window, cx: &mut Context<PreferencesPanel>) {
        if HexColor::parse(&self.input.read(cx).value()) != Some(color) {
            set_input(&self.input, color.into(), window, cx);
        }
        let shown = self.picker.read(cx).value().map(|color| color.to_hex());
        if shown.as_deref().and_then(HexColor::parse) != Some(color) {
            self.picker
                .update(cx, |picker, cx| picker.set_value(rgb(color.0), window, cx));
        }
    }
}

impl PreferencesPanel {
    fn choose_color(
        &mut self,
        target: ColorTarget,
        color: HexColor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_settings(|settings| target.set(settings, color), cx);
        if let Some(field) = self.color_fields.iter().find(|field| field.target == target) {
            field.show(color, window, cx);
        }
    }

    pub(super) fn sync_color_fields(
        &self,
        settings: &SettingsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for field in &self.color_fields {
            if let Some(color) = field.target.value(settings) {
                field.show(color, window, cx);
            }
        }
    }

    /// Turns on a palette; the first own one begins as a copy of the palette used until now.
    pub(in crate::features::preferences) fn choose_app_colors(
        &mut self,
        scheme: AppColorScheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_settings(
            |settings| {
                if scheme == AppColorScheme::Custom
                    && settings.custom_app_colors == Default::default()
                {
                    for dark in [true, false] {
                        *settings.custom_app_colors.mode_mut(dark) =
                            crate::theme::copied_app_palette(settings.app_color_scheme, dark);
                    }
                }
                settings.app_color_scheme = scheme;
            },
            cx,
        );
        self.show_edited_colors(window, cx);
    }

    /// Replaces the own colours of one mode with those of a ready palette.
    pub(in crate::features::preferences) fn copy_app_colors(
        &mut self,
        scheme: AppColorScheme,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_settings(
            |settings| {
                *settings.custom_app_colors.mode_mut(dark) =
                    crate::theme::copied_app_palette(scheme, dark);
            },
            cx,
        );
        self.show_edited_colors(window, cx);
    }

    fn show_edited_colors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) {
            self.sync_color_fields(&settings, window, cx);
        }
    }
}
