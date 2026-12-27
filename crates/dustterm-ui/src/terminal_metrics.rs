//! Cell sizes shared by drawing, the grid and input composition.

use std::sync::{Arc, OnceLock};

use gpui_kit::{
    FontFallbacks, FontFeatures, FontWeight, Pixels, Point, SharedString, TextStyle, Window, point,
    px,
};
use dustterm_application::preferences::{
    TerminalCursorStyle, TerminalFontWeight, TerminalSettings,
};
use dustterm_terminal::snapshot::{TerminalCursor, TerminalCursorShape};

use crate::features::terminal_tools::selection::ViewportCell;

#[derive(Clone, Debug)]
pub struct TerminalMetrics {
    pub font_family: SharedString,
    pub font_fallbacks: Option<FontFallbacks>,
    pub font_ligatures: bool,
    pub minimum_contrast: f32,
    pub font_size: f32,
    pub line_height: f32,
    pub font_weight: TerminalFontWeight,
    pub cursor_style: TerminalCursorStyle,
    pub cursor_blink: bool,
    pub inset: f32,
    cell_width_cache: Arc<OnceLock<f32>>,
}

impl TerminalMetrics {
    pub fn from_settings(settings: &TerminalSettings, installed_font_families: &[String]) -> Self {
        let font_family = resolve_font_family(&settings.font_family, installed_font_families);
        let mut fallbacks: Vec<String> = Vec::new();
        for configured in &settings.font_fallbacks {
            if let Some(installed) = installed_font_families
                .iter()
                .find(|family| family.eq_ignore_ascii_case(configured.trim()))
                && !installed.eq_ignore_ascii_case(&font_family)
                && !fallbacks
                    .iter()
                    .any(|family| family.eq_ignore_ascii_case(installed))
            {
                fallbacks.push(installed.clone());
            }
        }
        let font_size = f32::from(settings.font_size.clamp(8, 72));
        let line_height =
            (font_size * settings.line_height as f32).clamp(font_size, font_size * 3.0);

        Self {
            font_family: SharedString::from(font_family),
            font_fallbacks: (!fallbacks.is_empty()).then(|| FontFallbacks::from_fonts(fallbacks)),
            font_ligatures: settings.font_ligatures,
            minimum_contrast: settings.minimum_contrast,
            font_size,
            line_height,
            font_weight: settings.font_weight,
            cursor_style: settings.cursor_style,
            cursor_blink: settings.cursor_blink,
            inset: 12.0,
            cell_width_cache: Arc::new(OnceLock::new()),
        }
    }

    /// Keeps the chosen terminal font size on screen when the whole interface is zoomed.
    pub(crate) fn for_interface_scale(mut self, percent: u16) -> Self {
        let zoom = f32::from(percent.max(1)) / 100.;
        self.font_size /= zoom;
        self.line_height /= zoom;
        self.cell_width_cache = Arc::new(OnceLock::new());
        self
    }

    pub(crate) fn text_style(&self, window: &Window) -> TextStyle {
        self.apply_text_style(window.text_style())
    }

    pub(crate) fn apply_text_style(&self, mut style: TextStyle) -> TextStyle {
        style.font_family = self.font_family.clone();
        style.font_fallbacks = self.font_fallbacks.clone();
        style.font_features = if self.font_ligatures {
            FontFeatures::default()
        } else {
            FontFeatures::disable_ligatures()
        };
        style.font_size = px(self.font_size).into();
        style.line_height = px(self.line_height).into();
        style.font_weight = font_weight(self.font_weight);
        style
    }

    #[allow(dead_code)]
    pub fn with_zoom_delta(&self, delta: i8) -> Self {
        let mut metrics = self.clone();
        metrics.font_size = (self.font_size + f32::from(delta)).clamp(8.0, 48.0);
        metrics.line_height = metrics.font_size * (self.line_height / self.font_size);
        metrics.cell_width_cache = Arc::new(OnceLock::new());
        metrics
    }

    pub fn cell_width(&self, window: &mut Window) -> Pixels {
        let width = self.cell_width_cache.get_or_init(|| {
            let style = self.text_style(window);
            window
                .text_system()
                .shape_line("M".into(), px(self.font_size), &[style.to_run(1)], None)
                .width()
                .as_f32()
                .max(1.0)
        });
        px(*width)
    }

    pub fn cell_origin(
        &self,
        element_origin: Point<Pixels>,
        row: u16,
        column: u16,
        cell_width: Pixels,
    ) -> Point<Pixels> {
        point(
            element_origin.x + px(self.inset) + cell_width * usize::from(column),
            element_origin.y + px(self.inset) + px(self.line_height) * usize::from(row),
        )
    }

    #[allow(dead_code)]
    pub fn point_to_cell(
        &self,
        element_origin: Point<Pixels>,
        position: Point<Pixels>,
        cell_width: Pixels,
    ) -> Option<ViewportCell> {
        let width = cell_width.as_f32();
        let height = self.line_height;
        let local_x = (position.x - element_origin.x).as_f32() - self.inset;
        let local_y = (position.y - element_origin.y).as_f32() - self.inset;
        if !width.is_finite()
            || width <= 0.0
            || !height.is_finite()
            || height <= 0.0
            || !local_x.is_finite()
            || !local_y.is_finite()
            || local_x < 0.0
            || local_y < 0.0
        {
            return None;
        }

        let column = (local_x / width).floor();
        let row = (local_y / height).floor();
        if column > f32::from(u16::MAX) || row > f32::from(u16::MAX) {
            return None;
        }
        Some(ViewportCell {
            row: row as u16,
            column: column as u16,
        })
    }

    pub fn point_to_clamped_cell(
        &self,
        element_origin: Point<Pixels>,
        position: Point<Pixels>,
        cell_width: Pixels,
        columns: u16,
        rows: u16,
    ) -> Option<ViewportCell> {
        if columns == 0 || rows == 0 {
            return None;
        }
        let width = cell_width.as_f32();
        let height = self.line_height;
        let inset = self.inset;
        let local_x = ((position.x - element_origin.x).as_f32() - inset).max(0.0);
        let local_y = ((position.y - element_origin.y).as_f32() - inset).max(0.0);
        if !width.is_finite()
            || width <= 0.0
            || !height.is_finite()
            || height <= 0.0
            || !inset.is_finite()
            || inset < 0.0
            || !position.x.as_f32().is_finite()
            || !position.y.as_f32().is_finite()
            || !element_origin.x.as_f32().is_finite()
            || !element_origin.y.as_f32().is_finite()
            || !local_x.is_finite()
            || !local_y.is_finite()
        {
            return None;
        }
        let raw_column = (local_x / width).floor();
        let raw_row = (local_y / height).floor();
        let column = if raw_column >= f32::from(columns) {
            columns.saturating_sub(1)
        } else {
            raw_column as u16
        };
        let row = if raw_row >= f32::from(rows) {
            rows.saturating_sub(1)
        } else {
            raw_row as u16
        };
        Some(ViewportCell { row, column })
    }
}

pub(crate) fn font_weight(value: TerminalFontWeight) -> FontWeight {
    let weight = match value {
        TerminalFontWeight::Normal => 400.0,
        TerminalFontWeight::Medium => 500.0,
        TerminalFontWeight::Bold => 600.0,
    };
    FontWeight::from(weight)
}

pub(crate) fn effective_cursor_shape(
    configured: TerminalCursorStyle,
    terminal: TerminalCursorShape,
    style_from_terminal: bool,
) -> TerminalCursorShape {
    if style_from_terminal {
        return terminal;
    }
    match configured {
        TerminalCursorStyle::Block => TerminalCursorShape::Block,
        TerminalCursorStyle::Bar => TerminalCursorShape::Beam,
        TerminalCursorStyle::Underline => TerminalCursorShape::Underline,
    }
}

pub(crate) fn cursor_visible_in_phase(
    cursor: &TerminalCursor,
    blink_enabled: bool,
    phase_visible: bool,
) -> bool {
    !blink_enabled || (cursor.blink_from_terminal && !cursor.blinking) || phase_visible
}

fn resolve_font_family(configured: &str, installed_font_families: &[String]) -> String {
    let find_installed = |candidate: &str| {
        installed_font_families
            .iter()
            .find(|family| family.eq_ignore_ascii_case(candidate))
            .cloned()
    };

    if let Some(family) = find_installed(configured.trim()) {
        return family;
    }

    for candidate in configured.split(',') {
        let candidate = candidate
            .trim()
            .trim_matches(|character| character == '"' || character == '\'')
            .trim();
        if candidate.is_empty() {
            continue;
        }
        if candidate.eq_ignore_ascii_case("monospace") {
            if let Some(family) = installed_monospace_fallback(installed_font_families) {
                return family;
            }
        } else if let Some(family) = find_installed(candidate) {
            return family;
        }
    }

    if let Some(family) = installed_monospace_fallback(installed_font_families) {
        return family;
    }

    tracing::warn!(
        "GPUI reported no known installed monospace family; using the generic monospace family as a last resort"
    );
    "monospace".to_owned()
}

fn installed_monospace_fallback(installed_font_families: &[String]) -> Option<String> {
    platform_monospace_fallbacks().iter().find_map(|candidate| {
        installed_font_families
            .iter()
            .find(|family| family.eq_ignore_ascii_case(candidate))
            .cloned()
    })
}

fn platform_monospace_fallbacks() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["Cascadia Code", "Cascadia Mono", "Consolas", "Courier New"]
    }
    #[cfg(target_os = "macos")]
    {
        &["Menlo", "SF Mono", "Monaco"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        &[
            "Ubuntu Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono",
        ]
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        &[
            "Cascadia Code",
            "Consolas",
            "Menlo",
            "DejaVu Sans Mono",
            "Liberation Mono",
        ]
    }
}
