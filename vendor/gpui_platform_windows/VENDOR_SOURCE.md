# Vendored source

`gpui_platform_windows` 0.3.0 from crates.io (<https://github.com/zed-industries/gpui>), Apache-2.0, see `LICENSE-APACHE`.

## Local changes

- Dragging files from the program to Explorer, also files that are still on a server (`src/external_drag.rs`, `src/external_drag/stream.rs`).
- Hiding and showing a window for the tray icon.
- The system menu of the custom title bar: right click and Alt+Space.
- The program can force a light or dark window frame, and the window material is reset when it changes.
- Only the picture formats the program needs are compiled in: PNG, JPEG, WebP, GIF, BMP and ICO (`Cargo.toml`).
