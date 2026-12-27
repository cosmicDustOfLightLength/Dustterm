# Vendored source

`gpui` 0.3.0 from crates.io (<https://github.com/zed-industries/gpui>), Apache-2.0, see `LICENSE-APACHE`. The examples and benchmarks are left out.

## Local changes

- Interface zoom: the window keeps a zoom factor and applies it to sizes and pointer positions (`src/app.rs`, `src/window.rs`, `src/platform.rs`, `src/interactive.rs`).
- A window can be hidden and shown without closing it, for the tray icon (`supports_visibility_control`, `set_window_visibility`).
- Files that do not exist yet can be dragged out of a window (`DeferredFiles` and related types), and a drop target can report that it accepted the files.
- `App::open_window_sync` is public: Dustterm starts in a fixed order.
- `ui_trace.rs`: optional timing of the interface.
- `KeyBinding::load_with_os`: shortcuts can be loaded for another system.
- Tab and Enter never count as printable keys.
- `request_animation_frame` works outside a rendered view.
- `glyph_ink_bounds` (Linux): the real outline of a glyph.
- `Window::background_appearance`, and `debug_selector_bounds` for tests.
- Only the picture formats the program needs are compiled in: PNG, JPEG, WebP, GIF, BMP and ICO (`Cargo.toml`).
