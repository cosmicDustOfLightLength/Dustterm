# Third-party code and licences

Dustterm itself is licensed under GPL-3.0-or-later ([LICENSE](LICENSE)). It is a modified version of [Kerminal](https://github.com/kongweiguang/Kerminal) 0.4.27 by kongweiguang; origin, copyright and changes are in the [README](README.md#license).

## Code kept in this repository

The folders in `vendor/` are copies of other projects with small changes. Each keeps its own licence file; the changes are described in the linked file.

| Project | Version | Licence | Changes |
| --- | --- | --- | --- |
| [gpui](https://github.com/zed-industries/gpui), gpui_platform_linux, gpui_platform_windows | 0.3.0 | Apache-2.0 | [gpui](vendor/gpui/VENDOR_SOURCE.md), [linux](vendor/gpui_platform_linux/VENDOR_SOURCE.md), [windows](vendor/gpui_platform_windows/VENDOR_SOURCE.md) |
| [rust-i18n-support](https://github.com/longbridge/rust-i18n) | 4.2.4 | MIT | [notes](vendor/rust-i18n-support/VENDOR_SOURCE.md) |
| [alacritty_terminal](https://github.com/alacritty/alacritty) | 0.26.0 | Apache-2.0 | [notes](vendor/alacritty_terminal/UPSTREAM_PATCHES.md) |
| [russh](https://github.com/Eugeny/russh) | 0.67.1 | Apache-2.0 | [notes](vendor/russh/VENDOR_SOURCE.md) |
| [portable-pty](https://github.com/wezterm/wezterm) | 0.9.0, WezTerm commit `f8921727a11b9f8b073e8c24821d72fd41283500` | MIT | [notes](vendor/portable-pty/UPSTREAM.md) |
| [single-application](https://github.com/mengyou1024/single-application) | 0.1.1 | MIT | [notes](vendor/single-application/VENDOR_SOURCE.md) |

## Other material

- The interface icons come from `gpui-kit-assets`: Lucide (ISC) and Feather (MIT). Their licence text: [GPUI_KIT_LUCIDE_LICENSE.txt](licenses/GPUI_KIT_LUCIDE_LICENSE.txt).
- The command descriptions in `crates/infrastructure/resources/command-specs/` come from Kerminal.
- The terminal key handling in `crates/terminal/src/input.rs` was written for Kerminal with the [Zed terminal](https://github.com/zed-industries/zed) behaviour as a reference; no code was copied.
- The Dustterm icon in `resources/icons/` was made for Dustterm.

## Libraries

All other libraries are downloaded by Cargo; exact versions are in [Cargo.lock](Cargo.lock). To make the list of them with full licence texts, for example before you share a built program:

```bash
cargo install cargo-about --locked
cargo about generate licenses/third-party-dependencies.hbs > licenses/THIRD_PARTY_DEPENDENCIES.html
```

Give LICENSE, README.md, this file, the generated list and `licenses/GPUI_KIT_LUCIDE_LICENSE.txt` together with the program, and offer its source code, as the GPL asks.
