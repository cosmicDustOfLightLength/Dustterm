
use super::language_for_file_name;

#[test]
fn known_extensions_resolve_case_insensitively() {
    assert_eq!(language_for_file_name("src/app.PY"), Some("python"));
    assert_eq!(language_for_file_name("settings.JSON"), Some("json"));
    assert_eq!(language_for_file_name("C:\\repo\\index.php"), Some("php"));
    assert_eq!(language_for_file_name("/srv/config.yml"), Some("yaml"));
    assert_eq!(language_for_file_name("theme.scss"), Some("css"));
    assert_eq!(language_for_file_name("Makefile"), Some("make"));
    assert_eq!(language_for_file_name("src/main.RS"), Some("rust"));
    assert_eq!(language_for_file_name("Program.cs"), Some("csharp"));
    assert_eq!(language_for_file_name("hlr.c"), Some("c"));
    assert_eq!(language_for_file_name("main.cpp"), Some("cpp"));
}

#[test]
fn unsupported_names_remain_plain_text() {
    assert_eq!(language_for_file_name("README"), None);
    assert_eq!(language_for_file_name("component.vue"), None);
    assert_eq!(language_for_file_name("main.swift"), None);
}

#[test]
fn shell_dotfiles_resolve_without_an_extension() {
    assert_eq!(language_for_file_name(".zshrc"), Some("bash"));
}
