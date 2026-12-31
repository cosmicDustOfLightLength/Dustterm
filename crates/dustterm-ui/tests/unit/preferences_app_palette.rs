
use super::{AppColorScheme, color_scheme_name};

#[test]
fn palette_names_and_stable_ids_cover_each_builtin_scheme() {
    assert_eq!(
        AppColorScheme::ALL.map(color_scheme_name),
        [
            "Dustterm",
            "JetBrains",
            "Fleet",
            "Xcode",
            "Claude",
            "VS Code",
            "Custom"
        ]
    );
    assert_eq!(
        AppColorScheme::ALL.map(AppColorScheme::as_str),
        [
            "dustterm",
            "jetbrains",
            "fleet",
            "xcode",
            "claude",
            "vscode",
            "custom"
        ]
    );
}
