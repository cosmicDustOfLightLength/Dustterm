//! Sizes of the menus in the right panel; colors come from the theme of the Kit.

use gpui_kit::{Pixels, component::{Side, menu::PopupMenu}, px};

use crate::theme::ThemeTokens;

#[cfg(test)]
#[path = "../tests/unit/context_menu_dispatch.rs"]
mod context_menu_dispatch;

pub(crate) fn dropdown_menu(menu: PopupMenu) -> PopupMenu {
    menu.check_side(Side::Right).max_h(px(256.)).scrollable(true)
}

pub(crate) fn context_menu(
    menu: PopupMenu,
    fixed_width: Option<Pixels>,
) -> PopupMenu {
    let menu = menu.check_side(Side::Right);
    if let Some(width) = fixed_width {
        menu.min_w(width).max_w(width)
    } else {
        menu
    }
}

pub(crate) fn file_bookmark_menu(
    menu: PopupMenu,
    theme: ThemeTokens,
    viewport_width: Pixels,
) -> PopupMenu {
    let scale = theme.text_body.as_f32() / 14.;
    let width = px((viewport_width.as_f32() - 16.).clamp(0., 320. * scale));
    menu.min_w(width).max_w(width)
}

pub(crate) fn file_view_menu(menu: PopupMenu, theme: ThemeTokens) -> PopupMenu {
    let width = px(160. * theme.text_body.as_f32() / 14.);
    menu.check_side(Side::Right).min_w(width).max_w(width)
}

pub(crate) fn file_upload_menu(menu: PopupMenu, theme: ThemeTokens) -> PopupMenu {
    let width = px(176. * theme.text_body.as_f32() / 14.);
    menu.min_w(width).max_w(width)
}
