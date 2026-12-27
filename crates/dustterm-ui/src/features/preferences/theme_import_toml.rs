//! Reads the simple Dustterm colour file (a strict part of TOML).

use super::{INVALID_COLORS, INVALID_TOML, ParsedTheme, color, theme_name};
use dustterm_application::{AppError, AppResult};
use std::collections::BTreeMap;

pub(super) fn parse_toml(source: &str, fallback_name: &str) -> AppResult<ParsedTheme> {
    let mut parser = TomlReader { source, pos: 0 };
    let mut strings = BTreeMap::new();
    let mut ansi = None;
    while parser.skip_space_and_comments() {
        let key = parser.key()?;
        parser.skip_inline_space();
        parser.expect(b'=')?;
        parser.skip_inline_space();
        if key == "ansi" {
            if ansi.is_some() {
                return Err(AppError::invalid(INVALID_TOML));
            }
            ansi = Some(parser.array()?);
        } else if matches!(
            key.as_str(),
            "name" | "foreground" | "background" | "cursor"
        ) {
            let value = parser.string()?;
            if strings.insert(key, value).is_some() {
                return Err(AppError::invalid(INVALID_TOML));
            }
        } else {
            return Err(AppError::invalid(INVALID_TOML));
        }
        parser.skip_inline_space();
        if parser.peek() == Some(b'#') {
            parser.skip_comment();
        }
        match parser.peek() {
            None => break,
            Some(b'\n') => parser.pos += 1,
            Some(b'\r') if parser.source.as_bytes().get(parser.pos + 1) == Some(&b'\n') => {
                parser.pos += 2
            }
            _ => return Err(AppError::invalid(INVALID_TOML)),
        }
    }
    let values = ansi.ok_or_else(|| AppError::invalid(INVALID_COLORS))?;
    let ansi: [String; 16] = values
        .try_into()
        .map_err(|_| AppError::invalid(INVALID_COLORS))?;
    Ok(ParsedTheme {
        name: theme_name(
            strings
                .get("name")
                .map(String::as_str)
                .unwrap_or(fallback_name),
        )?,
        foreground: color(
            strings
                .get("foreground")
                .ok_or_else(|| AppError::invalid(INVALID_COLORS))?,
        )?,
        background: color(
            strings
                .get("background")
                .ok_or_else(|| AppError::invalid(INVALID_COLORS))?,
        )?,
        cursor: color(
            strings
                .get("cursor")
                .ok_or_else(|| AppError::invalid(INVALID_COLORS))?,
        )?,
        ansi,
    })
}

struct TomlReader<'a> {
    source: &'a str,
    pos: usize,
}

impl TomlReader<'_> {
    fn peek(&self) -> Option<u8> {
        self.source.as_bytes().get(self.pos).copied()
    }

    fn skip_inline_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn skip_comment(&mut self) {
        while !matches!(self.peek(), None | Some(b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn skip_space_and_comments(&mut self) -> bool {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.pos += 1;
            }
            if self.peek() != Some(b'#') {
                break;
            }
            self.skip_comment();
        }
        self.peek().is_some()
    }

    fn expect(&mut self, expected: u8) -> AppResult<()> {
        if self.peek() != Some(expected) {
            return Err(AppError::invalid(INVALID_TOML));
        }
        self.pos += 1;
        Ok(())
    }

    fn key(&mut self) -> AppResult<String> {
        if matches!(self.peek(), Some(b'"' | b'\'')) {
            return self.string();
        }
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(AppError::invalid(INVALID_TOML));
        }
        Ok(self.source[start..self.pos].to_owned())
    }

    fn string(&mut self) -> AppResult<String> {
        let quote = self.peek().ok_or_else(|| AppError::invalid(INVALID_TOML))?;
        if !matches!(quote, b'"' | b'\'') {
            return Err(AppError::invalid(INVALID_TOML));
        }
        self.pos += 1;
        let mut value = String::new();
        loop {
            let ch = self.source[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| AppError::invalid(INVALID_TOML))?;
            self.pos += ch.len_utf8();
            if ch as u32 == u32::from(quote) {
                return Ok(value);
            }
            if ch == '\n' || ch == '\r' || (ch.is_control() && ch != '\t') {
                return Err(AppError::invalid(INVALID_TOML));
            }
            if quote == b'"' && ch == '\\' {
                let escaped = self.source[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| AppError::invalid(INVALID_TOML))?;
                self.pos += escaped.len_utf8();
                let decoded = match escaped {
                    '"' => '"',
                    '\\' => '\\',
                    'b' => '\u{8}',
                    't' => '\t',
                    'n' => '\n',
                    'f' => '\u{c}',
                    'r' => '\r',
                    'u' => self.unicode_escape(4)?,
                    'U' => self.unicode_escape(8)?,
                    _ => return Err(AppError::invalid(INVALID_TOML)),
                };
                value.push(decoded);
            } else {
                value.push(ch);
            }
        }
    }

    fn unicode_escape(&mut self, digits: usize) -> AppResult<char> {
        let end = self
            .pos
            .checked_add(digits)
            .ok_or_else(|| AppError::invalid(INVALID_TOML))?;
        let raw = self
            .source
            .get(self.pos..end)
            .ok_or_else(|| AppError::invalid(INVALID_TOML))?;
        if !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(AppError::invalid(INVALID_TOML));
        }
        self.pos = end;
        let value = u32::from_str_radix(raw, 16).map_err(|_| AppError::invalid(INVALID_TOML))?;
        char::from_u32(value).ok_or_else(|| AppError::invalid(INVALID_TOML))
    }

    fn array(&mut self) -> AppResult<Vec<String>> {
        self.expect(b'[')?;
        let mut colors = Vec::with_capacity(16);
        loop {
            self.skip_space_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(colors);
            }
            if colors.len() >= 16 {
                return Err(AppError::invalid(INVALID_COLORS));
            }
            colors.push(color(&self.string()?)?);
            self.skip_space_and_comments();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(colors);
                }
                _ => return Err(AppError::invalid(INVALID_TOML)),
            }
        }
    }
}
