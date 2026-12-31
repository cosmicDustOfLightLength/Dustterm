//! Colours that the user picks from a palette or types as `#RRGGBB`.

use dustterm_application::preferences::{
    AppColorScheme, SettingsSnapshot, TerminalColorScheme, ThemeMode,
    settings::{AppColorRole, CustomTerminalColorScheme, HexColor},
};
use dustterm_terminal::snapshot::{TerminalColor, TerminalPalette};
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
    Terminal(TerminalSlot),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::features::preferences) enum TerminalSlot {
    Background,
    Text,
    Cursor,
    /// One of the 16 colours that programs ask for by number.
    Ansi(usize),
}

/// The identifier of the own colours among the saved terminal schemes.
pub(in crate::features::preferences) const OWN_TERMINAL_COLORS: &str = "own";

const ANSI_NAMES: [&str; 16] = [
    "Black",
    "Red",
    "Green",
    "Yellow",
    "Blue",
    "Magenta",
    "Cyan",
    "White",
    "Bright black",
    "Bright red",
    "Bright green",
    "Bright yellow",
    "Bright blue",
    "Bright magenta",
    "Bright cyan",
    "Bright white",
];

impl TerminalSlot {
    fn of(self, scheme: &mut CustomTerminalColorScheme) -> &mut String {
        match self {
            Self::Background => &mut scheme.background,
            Self::Text => &mut scheme.foreground,
            Self::Cursor => &mut scheme.cursor,
            Self::Ansi(index) => &mut scheme.ansi[index],
        }
    }
}

fn own_terminal_colors(
    settings: &mut SettingsSnapshot,
) -> Option<&mut CustomTerminalColorScheme> {
    settings
        .terminal
        .custom_color_schemes
        .iter_mut()
        .find(|scheme| scheme.id == OWN_TERMINAL_COLORS)
}

fn terminal_colors(palette: TerminalPalette) -> CustomTerminalColorScheme {
    let hex = |color| {
        let color = palette.resolve(color);
        format!("#{:02X}{:02X}{:02X}", color.red, color.green, color.blue)
    };
    CustomTerminalColorScheme {
        id: OWN_TERMINAL_COLORS.to_owned(),
        name: "Custom".to_owned(),
        foreground: hex(TerminalColor::DefaultForeground),
        background: hex(TerminalColor::DefaultBackground),
        cursor: hex(TerminalColor::Cursor),
        ansi: std::array::from_fn(|index| hex(TerminalColor::Indexed(index as u8))),
    }
}

impl ColorTarget {
    fn all() -> impl Iterator<Item = Self> {
        let app = [true, false].into_iter().flat_map(|dark| {
            AppColorRole::ALL.iter().map(move |role| Self::App { dark, role: *role })
        });
        // A colour stands next to its bright version.
        let ansi = (0..8).flat_map(|index| [index, index + 8]).map(TerminalSlot::Ansi);
        let main = [TerminalSlot::Background, TerminalSlot::Text, TerminalSlot::Cursor];
        app.chain(main.into_iter().chain(ansi).map(Self::Terminal))
    }

    pub(in crate::features::preferences) fn id(self) -> String {
        match self {
            Self::App { dark, role } => {
                format!("app-{}-{}", if dark { "dark" } else { "light" }, role.id())
            }
            Self::Terminal(TerminalSlot::Ansi(index)) => format!("terminal-{index}"),
            Self::Terminal(slot) => format!("terminal-{slot:?}").to_lowercase(),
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
            Self::Terminal(slot) => match slot {
                TerminalSlot::Background => "Background",
                TerminalSlot::Text => "Text",
                TerminalSlot::Cursor => "Cursor",
                TerminalSlot::Ansi(index) => ANSI_NAMES[index],
            },
        })
    }

    fn value(self, settings: &SettingsSnapshot) -> Option<HexColor> {
        match self {
            Self::App { dark, role } => {
                let palette = settings.custom_app_colors.mode(dark);
                Some(crate::theme::custom_app_color(palette, dark, role))
            }
            Self::Terminal(slot) => {
                let mut scheme = settings
                    .terminal
                    .custom_color_schemes
                    .iter()
                    .find(|scheme| scheme.id == OWN_TERMINAL_COLORS)?
                    .clone();
                HexColor::parse(slot.of(&mut scheme))
            }
        }
    }

    fn set(self, settings: &mut SettingsSnapshot, color: HexColor) {
        match self {
            Self::App { dark, role } => {
                settings.custom_app_colors.mode_mut(dark).set(role, Some(color));
            }
            Self::Terminal(slot) => {
                if let Some(scheme) = own_terminal_colors(settings) {
                    *slot.of(scheme) = color.into();
                }
            }
        }
    }
}

fn mode_of(dark: bool) -> ThemeMode {
    if dark { ThemeMode::Dark } else { ThemeMode::Light }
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

    /// Turns on the own terminal colours; the first ones are a copy of the current colours.
    pub(in crate::features::preferences) fn choose_own_terminal_colors(
        &mut self,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_settings(
            |settings| {
                if own_terminal_colors(settings).is_none() {
                    let current = crate::theme::terminal_palette_for_settings(
                        window.appearance(),
                        mode_of(dark),
                        &settings.terminal,
                    );
                    settings.terminal.custom_color_schemes.push(terminal_colors(current));
                }
                settings.terminal.custom_color_scheme_id = Some(OWN_TERMINAL_COLORS.to_owned());
            },
            cx,
        );
        self.show_edited_colors(window, cx);
    }

    pub(in crate::features::preferences) fn copy_terminal_colors(
        &mut self,
        scheme: TerminalColorScheme,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let palette = crate::theme::terminal_palette_for_mode(
            window.appearance(),
            mode_of(dark),
            scheme,
        );
        self.edit_settings(
            |settings| {
                if let Some(own) = own_terminal_colors(settings) {
                    *own = terminal_colors(palette);
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_colors_are_copied_and_changed_one_by_one() {
        let palette = crate::theme::terminal_palette_for_mode(
            gpui_kit::WindowAppearance::Dark,
            ThemeMode::Dark,
            TerminalColorScheme::Dracula,
        );
        let mut settings = SettingsSnapshot::default();
        let red = ColorTarget::Terminal(TerminalSlot::Ansi(1));
        assert_eq!(red.value(&settings), None);
        settings.terminal.custom_color_schemes.push(terminal_colors(palette));
        assert_eq!(red.value(&settings), Some(HexColor(0xff5555)));
        let background = ColorTarget::Terminal(TerminalSlot::Background);
        assert_eq!(background.value(&settings), Some(HexColor(0x282a36)));

        red.set(&mut settings, HexColor(0x123456));
        assert_eq!(red.value(&settings), Some(HexColor(0x123456)));
        settings.terminal.custom_color_scheme_id = Some(OWN_TERMINAL_COLORS.to_owned());
        assert!(settings.clone().validated().is_ok());
        let shown = crate::theme::terminal_palette_for_settings(
            gpui_kit::WindowAppearance::Light,
            ThemeMode::Light,
            &settings.terminal,
        );
        assert_eq!(terminal_colors(shown).ansi[1], "#123456");
    }

    #[test]
    fn every_field_has_its_own_identifier() {
        let mut ids = ColorTarget::all().map(ColorTarget::id).collect::<Vec<_>>();
        let count = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), count);
        assert_eq!(count, 2 * AppColorRole::ALL.len() + 3 + 16);
    }
}
