//! Allowed protocols of OSC 8 links; terminal text never gets the right to open files or run
//! programs.

use url::Url;

const MAX_TERMINAL_LINK_BYTES: usize = 4096;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SafeTerminalLink(String);

impl SafeTerminalLink {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalLinkError {
    TooLong,
    ForbiddenCharacters,
    InvalidUri,
    UnsupportedScheme,
    MissingHost,
    UserInfo,
}

pub fn validate_terminal_link(raw_uri: &str) -> Result<SafeTerminalLink, TerminalLinkError> {
    if raw_uri.len() > MAX_TERMINAL_LINK_BYTES {
        return Err(TerminalLinkError::TooLong);
    }
    if raw_uri
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
        || raw_uri.contains('\\')
    {
        return Err(TerminalLinkError::ForbiddenCharacters);
    }

    let parsed = Url::parse(raw_uri).map_err(|_| TerminalLinkError::InvalidUri)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(TerminalLinkError::UnsupportedScheme);
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(TerminalLinkError::MissingHost);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || has_user_info(raw_uri) {
        return Err(TerminalLinkError::UserInfo);
    }
    Ok(SafeTerminalLink(parsed.to_string()))
}

fn has_user_info(raw_uri: &str) -> bool {
    let Some((_, authority)) = raw_uri.split_once("://") else {
        return false;
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    authority.contains('@')
}
