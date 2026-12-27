//! Text styles, dimming and overlay colours.

use gpui_kit::{
    FontStyle, FontWeight, Hsla, StrikethroughStyle, TextRun, UnderlineStyle as GpuiUnderlineStyle,
    px,
};
use dustterm_terminal::snapshot::{
    TerminalColor, TerminalPalette, TerminalRgb, TerminalStyle,
    UnderlineStyle as TerminalUnderlineStyle,
};

use super::overlay::{CellOverlayPaint, TerminalOverlayKind};
use crate::theme::{TerminalSelectionStyle, enforce_minimum_contrast};

pub(super) fn apply_terminal_style(
    run: &mut TextRun,
    style: TerminalStyle,
    palette: &TerminalPalette,
) {
    run.color = terminal_rgb(effective_terminal_foreground(style, palette));
    run.background_color = None;
    if style.attributes.bold {
        run.font.weight = FontWeight::BOLD;
    }
    if style.attributes.italic {
        run.font.style = FontStyle::Italic;
    }
    run.underline = match style.attributes.underline {
        TerminalUnderlineStyle::None => None,
        TerminalUnderlineStyle::Curly => Some(GpuiUnderlineStyle {
            thickness: px(1.0),
            color: style
                .underline_color
                .map(|color| terminal_rgb(palette.resolve(color))),
            wavy: true,
        }),
        TerminalUnderlineStyle::Double => Some(GpuiUnderlineStyle {
            thickness: px(2.0),
            color: style
                .underline_color
                .map(|color| terminal_rgb(palette.resolve(color))),
            wavy: false,
        }),
        TerminalUnderlineStyle::Single
        | TerminalUnderlineStyle::Dotted
        | TerminalUnderlineStyle::Dashed => Some(GpuiUnderlineStyle {
            thickness: px(1.0),
            color: style
                .underline_color
                .map(|color| terminal_rgb(palette.resolve(color))),
            wavy: false,
        }),
    };
    run.strikethrough = style
        .attributes
        .strikethrough
        .then_some(StrikethroughStyle {
            thickness: px(1.0),
            color: Some(run.color),
        });
    if style.attributes.hidden {
        hide_text(run);
    }
}

pub(super) fn effective_terminal_foreground(
    style: TerminalStyle,
    palette: &TerminalPalette,
) -> TerminalRgb {
    let foreground = if style.attributes.inverse {
        style.background
    } else {
        style.foreground
    };
    resolve_foreground(foreground, style.attributes.dim, palette)
}

fn resolve_foreground(color: TerminalColor, dim: bool, palette: &TerminalPalette) -> TerminalRgb {
    if !dim {
        return palette.resolve(color);
    }
    match color {
        TerminalColor::DefaultForeground | TerminalColor::BrightForeground => {
            palette.resolve(TerminalColor::DimForeground)
        }
        TerminalColor::Ansi(index @ 0..=7) => palette.resolve(TerminalColor::DimAnsi(index)),
        TerminalColor::DimAnsi(_) | TerminalColor::DimForeground => palette.resolve(color),
        TerminalColor::DefaultBackground
        | TerminalColor::Cursor
        | TerminalColor::Ansi(_)
        | TerminalColor::Indexed(_)
        | TerminalColor::Rgb { .. } => dim_rgb(palette.resolve(color)),
    }
}

pub(super) fn apply_minimum_contrast(
    run: &mut TextRun,
    style: TerminalStyle,
    paint: Option<CellOverlayPaint>,
    palette: &TerminalPalette,
    selection: TerminalSelectionStyle,
    minimum_contrast: f32,
) {
    if minimum_contrast <= 1.0 || !minimum_contrast.is_finite() {
        return;
    }
    let background = paint
        .and_then(|overlay| {
            overlay
                .style
                .and_then(|style| style.background)
                .or_else(|| {
                    (overlay.style.is_none() && overlay.kind == TerminalOverlayKind::Selection)
                        .then_some(selection.background)
                        .or_else(|| {
                            overlay
                                .style
                                .is_none()
                                .then(|| highlight_colors(overlay.kind, palette))
                                .flatten()
                                .map(|(_, bg)| bg)
                        })
                })
        })
        .unwrap_or_else(|| {
            palette.resolve(if style.attributes.inverse {
                style.foreground
            } else {
                style.background
            })
        });
    run.color = readable_foreground(run.color, terminal_rgb(background), minimum_contrast);
    if let Some(strikethrough) = &mut run.strikethrough {
        strikethrough.color = Some(run.color);
    }
}

pub(super) fn readable_foreground(foreground: Hsla, background: Hsla, minimum: f32) -> Hsla {
    let to_terminal_rgb = |color: Hsla| {
        let color: gpui_kit::Rgba = color.into();
        let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        TerminalRgb::new(channel(color.r), channel(color.g), channel(color.b))
    };
    terminal_rgb(enforce_minimum_contrast(
        to_terminal_rgb(foreground),
        to_terminal_rgb(background),
        minimum,
    ))
}

pub(super) fn hide_text(run: &mut TextRun) {
    run.color.a = 0.0;
    run.underline = None;
    run.strikethrough = None;
}

pub(super) fn apply_overlay_paint(
    run: &mut TextRun,
    paint: CellOverlayPaint,
    palette: &TerminalPalette,
    effective_foreground: TerminalRgb,
    selection: TerminalSelectionStyle,
) {
    if let Some(style) = paint.style {
        if let Some(foreground) = style.foreground {
            run.color = terminal_rgb(foreground);
        }
        if let Some(background) = style.background {
            run.background_color = Some(terminal_rgb(background));
        }
        return;
    }

    if paint.kind == TerminalOverlayKind::Selection {
        run.color = terminal_rgb(selection.foreground_for(effective_foreground));
        run.background_color = None;
        return;
    }

    if let Some((foreground, background)) = highlight_colors(paint.kind, palette) {
        run.color = terminal_rgb(foreground);
        run.background_color = Some(terminal_rgb(background));
    }
}

pub(super) fn highlight_colors(
    kind: TerminalOverlayKind,
    palette: &TerminalPalette,
) -> Option<(TerminalRgb, TerminalRgb)> {
    match kind {
        TerminalOverlayKind::Keyword | TerminalOverlayKind::Search => Some((
            palette.resolve(TerminalColor::DefaultForeground),
            palette.resolve(TerminalColor::Ansi(3)),
        )),
        TerminalOverlayKind::ActiveSearch => Some((
            palette.resolve(TerminalColor::DefaultBackground),
            palette.resolve(TerminalColor::Ansi(3)),
        )),
        TerminalOverlayKind::Selection => None,
    }
}

fn dim_rgb(color: TerminalRgb) -> TerminalRgb {
    TerminalRgb::new(
        ((u16::from(color.red) * 2) / 3) as u8,
        ((u16::from(color.green) * 2) / 3) as u8,
        ((u16::from(color.blue) * 2) / 3) as u8,
    )
}

pub(super) fn terminal_rgb(color: TerminalRgb) -> Hsla {
    gpui_kit::rgb(u32::from(color.red) << 16 | u32::from(color.green) << 8 | u32::from(color.blue))
        .into()
}
