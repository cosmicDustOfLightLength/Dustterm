//! Maps file names to the built-in syntax highlighting.

pub(super) fn language_for_file_name(file_name: &str) -> Option<&'static str> {
    let name = file_name.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let language = match name.as_str() {
        "makefile" | "gnumakefile" => "make",
        ".bashrc" | ".bash_profile" | ".zshrc" | ".profile" => "bash",
        _ => match name.rsplit_once('.').map(|(_, extension)| extension)? {
            "bash" | "sh" | "zsh" => "bash",
            "c" | "h" => "c",
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
            "cs" => "csharp",
            "css" | "scss" => "css",
            "diff" | "patch" => "diff",
            "htm" | "html" => "html",
            "js" | "mjs" | "cjs" | "jsx" => "javascript",
            "json" | "jsonc" => "json",
            "lua" => "lua",
            "md" | "mdx" | "markdown" => "markdown",
            "php" | "php3" | "php4" | "php5" | "phtml" => "php",
            "py" | "pyi" => "python",
            "rs" => "rust",
            "toml" => "toml",
            "yaml" | "yml" => "yaml",
            _ => return None,
        },
    };
    Some(language)
}

#[cfg(test)]
#[path = "../../../tests/unit/editor_language.rs"]
mod tests;
