//! Small analysis of the typed prefix; it neither reads the screen nor runs anything.

use dustterm_application::connections::RemoteShellKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ShellFamily {
    Posix,
    Fish,
    PowerShell,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CurrentToken {
    pub(super) start: usize,
    pub(super) value: String,
    pub(super) quote: Option<char>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ShellWord {
    pub(super) start: usize,
    pub(super) value: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ParsedPrefix {
    pub(super) preceding_words: Vec<ShellWord>,
    pub(super) token: CurrentToken,
    pub(super) shell: ShellFamily,
}

pub(super) fn remote_shell_family(kind: RemoteShellKind) -> ShellFamily {
    match kind {
        RemoteShellKind::Bash | RemoteShellKind::Zsh => ShellFamily::Posix,
        RemoteShellKind::Fish => ShellFamily::Fish,
        RemoteShellKind::PowerShell => ShellFamily::PowerShell,
        RemoteShellKind::Other | RemoteShellKind::Unknown => ShellFamily::Unknown,
    }
}

pub(super) fn named_shell_family(shell: Option<&str>) -> ShellFamily {
    let name = shell
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match name.trim_end_matches(".exe") {
        "pwsh" | "powershell" => ShellFamily::PowerShell,
        "bash" | "zsh" => ShellFamily::Posix,
        "fish" => ShellFamily::Fish,
        _ => ShellFamily::Unknown,
    }
}

pub(super) fn parse_prefix(input: &str, cursor: usize, shell: ShellFamily) -> Option<ParsedPrefix> {
    if input.chars().any(char::is_control) {
        return None;
    }
    if shell == ShellFamily::Unknown {
        return parse_portable_prefix(input, cursor);
    }
    let chars = input.chars().take(cursor).collect::<Vec<_>>();
    let cursor = chars.len();
    let mut start = 0usize;
    let mut quote = None;
    let mut escaped = false;
    let mut value = String::new();
    let mut words = Vec::new();
    let mut current_started = false;
    let mut command_start = 0usize;
    let mut unsupported = false;

    for (index, character) in chars.iter().copied().enumerate() {
        if escaped {
            if (shell == ShellFamily::Posix
                && quote == Some('"')
                && !matches!(character, '$' | '`' | '"' | '\\'))
                || (shell == ShellFamily::Fish
                    && quote == Some('"')
                    && !matches!(character, '$' | '"' | '\\'))
                || (shell == ShellFamily::Fish
                    && quote == Some('\'')
                    && !matches!(character, '\'' | '\\'))
            {
                value.push('\\');
            }
            value.push(character);
            escaped = false;
            continue;
        }
        match quote {
            Some('\'') => {
                if character == '\'' {
                    quote = None;
                } else if character == '\\' && shell == ShellFamily::Fish {
                    escaped = true;
                } else {
                    value.push(character);
                }
                continue;
            }
            Some('"') => {
                if character == '"' {
                    quote = None;
                    continue;
                }
                if character == '\\' && matches!(shell, ShellFamily::Posix | ShellFamily::Fish) {
                    escaped = true;
                    continue;
                }
                if character == '`' && shell == ShellFamily::PowerShell {
                    escaped = true;
                    continue;
                }
                if character == '$' || (character == '`' && shell == ShellFamily::Posix) {
                    unsupported = true;
                }
                value.push(character);
                continue;
            }
            Some('`') => {
                if shell != ShellFamily::PowerShell {
                    unsupported = true;
                } else if character == '`' {
                    quote = None;
                } else {
                    value.push(character);
                }
                continue;
            }
            _ => {}
        }

        match character {
            '\'' | '"' if !current_started => {
                current_started = true;
                start = index;
                quote = Some(character);
            }
            '\'' | '"' => {
                unsupported = true;
                quote = Some(character);
            }
            '\\' if matches!(shell, ShellFamily::Posix | ShellFamily::Fish) => {
                if !current_started {
                    current_started = true;
                    start = index;
                }
                escaped = true;
            }
            '`' if shell == ShellFamily::PowerShell => {
                if !current_started {
                    current_started = true;
                    start = index;
                }
                escaped = true;
            }
            '$' | '*' | '?' | '[' | ']' | '{' | '}' => {
                unsupported = true;
                current_started = true;
                value.push(character);
            }
            ' ' | '\t' if current_started => {
                words.push(ShellWord {
                    start,
                    value: std::mem::take(&mut value),
                });
                current_started = false;
                quote = None;
            }
            ' ' | '\t' => {}
            ';' | '|' | '&' => {
                words.clear();
                value.clear();
                quote = None;
                escaped = false;
                current_started = false;
                command_start = index + 1;
            }
            _ => {
                if !current_started {
                    current_started = true;
                    start = index;
                }
                value.push(character);
            }
        }
    }

    if unsupported || escaped {
        return None;
    }
    if !current_started {
        start = cursor;
    }
    words.retain(|word| word.start >= command_start);
    Some(ParsedPrefix {
        preceding_words: words,
        token: CurrentToken {
            start,
            value,
            quote,
        },
        shell,
    })
}

fn parse_portable_prefix(input: &str, cursor: usize) -> Option<ParsedPrefix> {
    let chars = input.chars().take(cursor).collect::<Vec<_>>();
    let cursor = chars.len();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut start = cursor;
    for (index, character) in chars.iter().copied().enumerate() {
        if character == ' ' {
            if !current.is_empty() {
                words.push(ShellWord {
                    start,
                    value: std::mem::take(&mut current),
                });
            }
            start = index + 1;
            continue;
        }
        if !portable_character(character) {
            return None;
        }
        if current.is_empty() {
            start = index;
        }
        current.push(character);
    }
    Some(ParsedPrefix {
        preceding_words: words,
        token: CurrentToken {
            start,
            value: current,
            quote: None,
        },
        shell: ShellFamily::Unknown,
    })
}

pub(super) fn is_command_position(prefix: &ParsedPrefix) -> bool {
    prefix.preceding_words.is_empty()
}

pub(super) fn command_name(prefix: &ParsedPrefix) -> Option<&str> {
    prefix
        .preceding_words
        .first()
        .map(|word| word.value.rsplit(['/', '\\']).next().unwrap_or(&word.value))
}

pub(super) fn accepts_bare_path(command: &str) -> bool {
    matches!(
        command,
        "cd" | "cat"
            | "chmod"
            | "chown"
            | "cp"
            | "du"
            | "file"
            | "grep"
            | "head"
            | "less"
            | "ls"
            | "mkdir"
            | "mv"
            | "nano"
            | "rm"
            | "rmdir"
            | "sed"
            | "tail"
            | "tar"
            | "touch"
            | "vi"
            | "vim"
            | "zcat"
    )
}

pub(super) fn append_literal(
    input: &str,
    cursor: usize,
    prefix: &ParsedPrefix,
    completed: &str,
) -> Option<String> {
    let suffix = completed.strip_prefix(&prefix.token.value)?;
    if completed.chars().any(char::is_control) {
        return None;
    }
    let raw = input
        .chars()
        .skip(prefix.token.start)
        .take(cursor.checked_sub(prefix.token.start)?)
        .collect::<String>();
    if prefix.token.quote.is_none() && (raw.contains('\'') || raw.contains('"')) {
        return None;
    }
    let mut result = raw;
    for character in suffix.chars() {
        match (prefix.shell, prefix.token.quote) {
            (ShellFamily::Unknown, None) if portable_character(character) => result.push(character),
            (ShellFamily::Unknown, _) => return None,
            (ShellFamily::Posix | ShellFamily::Fish, Some('\'')) if character == '\'' => {
                result.push_str("'\\''")
            }
            (ShellFamily::Fish, Some('\'')) if character == '\\' => result.push_str("\\\\"),
            (ShellFamily::PowerShell, Some('\'')) if character == '\'' => result.push_str("''"),
            (ShellFamily::Posix, Some('"')) if matches!(character, '$' | '`' | '"' | '\\') => {
                result.push('\\');
                result.push(character);
            }
            (ShellFamily::Fish, Some('"')) if matches!(character, '$' | '"' | '\\') => {
                result.push('\\');
                result.push(character);
            }
            (ShellFamily::PowerShell, Some('"')) if matches!(character, '$' | '`' | '"') => {
                result.push('`');
                result.push(character);
            }
            (_, Some(_)) => result.push(character),
            (ShellFamily::Posix | ShellFamily::Fish, None)
                if !is_unquoted_literal(character, prefix.shell) =>
            {
                result.push('\\');
                result.push(character);
            }
            (ShellFamily::PowerShell, None)
                if !is_unquoted_literal(character, ShellFamily::PowerShell) =>
            {
                result.push('`');
                result.push(character);
            }
            (_, None) => result.push(character),
        }
    }
    if let Some(quote) = prefix.token.quote {
        result.push(quote);
    }
    Some(result)
}

fn is_unquoted_literal(character: char, shell: ShellFamily) -> bool {
    character.is_alphanumeric()
        || matches!(character, '.' | '_' | '-' | '/')
        || (shell == ShellFamily::PowerShell && matches!(character, '\\' | ':'))
}

fn portable_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '.' | '_' | '-' | '/')
}

#[cfg(test)]
#[path = "../../../tests/unit/command_suggestion_syntax.rs"]
mod tests;
