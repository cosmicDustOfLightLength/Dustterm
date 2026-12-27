//! Every language offered by the editor must really be compiled in.

use gpui_kit::component::highlighter::LanguageRegistry;

#[test]
fn offered_languages_have_a_highlighter() {
    let registry = LanguageRegistry::singleton();
    for language in [
        "bash", "c", "cpp", "csharp", "css", "diff", "html", "javascript", "json", "lua", "make",
        "markdown", "php", "python", "rust", "toml", "yaml",
    ] {
        assert!(registry.language(language).is_some(), "{language}");
    }
}
