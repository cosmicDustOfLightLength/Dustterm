# Vendored source

`gpui_platform_linux` 0.3.0 from crates.io (<https://github.com/zed-industries/gpui>), Apache-2.0, see `LICENSE-APACHE`.

## Local changes

- Hiding and showing a window for the tray icon on X11 and Wayland (`src/linux/wayland/visibility.rs`, both `window.rs`).
- X11 without a compositor uses an opaque window, so nothing shines through.
