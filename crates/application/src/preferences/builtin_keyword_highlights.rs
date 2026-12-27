//! Built-in keyword highlight templates. An import turns a template into normal user rules, without
//! duplicates and within the limit.

use std::collections::HashSet;

use uuid::Uuid;

use super::settings::{
    MAX_KEYWORD_HIGHLIGHT_RULES, TerminalKeywordHighlightMatchMode, TerminalKeywordHighlightRule,
    TerminalKeywordHighlightStyle, TerminalKeywordTriggerAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeywordHighlightPresetGroupId {
    LogLevels,
    FailureMessages,
    HttpErrors,
}

impl KeywordHighlightPresetGroupId {
    pub const fn key(self) -> &'static str {
        match self {
            Self::LogLevels => "log_levels",
            Self::FailureMessages => "failure_messages",
            Self::HttpErrors => "http_errors",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeywordHighlightPresetRule {
    pub pattern: &'static str,
    pub match_mode: TerminalKeywordHighlightMatchMode,
    pub case_sensitive: bool,
    pub note: &'static str,
    pub style: TerminalKeywordHighlightStyle,
}

impl KeywordHighlightPresetRule {
    pub fn matches_identity(&self, rule: &TerminalKeywordHighlightRule) -> bool {
        rule.pattern == self.pattern
            && rule.match_mode == self.match_mode
            && rule.case_sensitive == self.case_sensitive
    }

    fn instantiate(self, used_ids: &mut HashSet<String>) -> TerminalKeywordHighlightRule {
        let id = loop {
            let id = Uuid::new_v4().to_string();
            if used_ids.insert(id.clone()) {
                break id;
            }
        };
        TerminalKeywordHighlightRule {
            id,
            enabled: true,
            pattern: self.pattern.to_owned(),
            match_mode: self.match_mode,
            case_sensitive: self.case_sensitive,
            note: self.note.to_owned(),
            style: self.style,
            custom_colors: None,
            trigger_action: TerminalKeywordTriggerAction::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeywordHighlightPresetGroup {
    pub id: KeywordHighlightPresetGroupId,
    pub rules: &'static [KeywordHighlightPresetRule],
}

impl KeywordHighlightPresetGroup {
    pub const fn rule_count(&self) -> usize {
        self.rules.len()
    }

    pub fn missing_rule_count(&self, existing: &[TerminalKeywordHighlightRule]) -> usize {
        self.rules
            .iter()
            .filter(|preset| !existing.iter().any(|rule| preset.matches_identity(rule)))
            .count()
    }

    pub fn is_fully_applied(&self, existing: &[TerminalKeywordHighlightRule]) -> bool {
        self.missing_rule_count(existing) == 0
    }

    pub fn plan_import(
        &self,
        existing: &[TerminalKeywordHighlightRule],
    ) -> KeywordHighlightPresetImportPlan {
        plan_keyword_highlight_preset_import(existing, self.id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeywordHighlightPresetImportOutcome {
    Imported,
    AlreadyPresent,
    CapacityExceeded { available: usize, required: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeywordHighlightPresetImportPlan {
    pub group: KeywordHighlightPresetGroupId,
    pub rules: Vec<TerminalKeywordHighlightRule>,
    pub added_rules: Vec<TerminalKeywordHighlightRule>,
    pub skipped: usize,
    pub outcome: KeywordHighlightPresetImportOutcome,
}

impl KeywordHighlightPresetImportPlan {
    pub fn added(&self) -> usize {
        self.added_rules.len()
    }
}

const LOG_LEVEL_RULES: [KeywordHighlightPresetRule; 4] = [
    KeywordHighlightPresetRule {
        pattern: "ERROR",
        match_mode: TerminalKeywordHighlightMatchMode::WholeWord,
        case_sensitive: true,
        note: "Log level: ERROR",
        style: TerminalKeywordHighlightStyle::Red,
    },
    KeywordHighlightPresetRule {
        pattern: "FATAL",
        match_mode: TerminalKeywordHighlightMatchMode::WholeWord,
        case_sensitive: true,
        note: "Log level: FATAL",
        style: TerminalKeywordHighlightStyle::Red,
    },
    KeywordHighlightPresetRule {
        pattern: "WARN",
        match_mode: TerminalKeywordHighlightMatchMode::WholeWord,
        case_sensitive: true,
        note: "Log level: WARN",
        style: TerminalKeywordHighlightStyle::Orange,
    },
    KeywordHighlightPresetRule {
        pattern: "WARNING",
        match_mode: TerminalKeywordHighlightMatchMode::WholeWord,
        case_sensitive: true,
        note: "Log level: WARNING",
        style: TerminalKeywordHighlightStyle::Orange,
    },
];

const FAILURE_MESSAGE_RULES: [KeywordHighlightPresetRule; 3] = [
    KeywordHighlightPresetRule {
        pattern: "Permission denied",
        match_mode: TerminalKeywordHighlightMatchMode::Literal,
        case_sensitive: false,
        note: "Failure: permission denied",
        style: TerminalKeywordHighlightStyle::Red,
    },
    KeywordHighlightPresetRule {
        pattern: "Connection refused",
        match_mode: TerminalKeywordHighlightMatchMode::Literal,
        case_sensitive: false,
        note: "Failure: connection refused",
        style: TerminalKeywordHighlightStyle::Red,
    },
    KeywordHighlightPresetRule {
        pattern: "Connection timed out",
        match_mode: TerminalKeywordHighlightMatchMode::Literal,
        case_sensitive: false,
        note: "Failure: connection timed out",
        style: TerminalKeywordHighlightStyle::Orange,
    },
];

const HTTP_ERROR_RULES: [KeywordHighlightPresetRule; 2] = [
    KeywordHighlightPresetRule {
        pattern: r#"\bHTTP/[0-9.]+["]?\s+4[0-9]{2}\b"#,
        match_mode: TerminalKeywordHighlightMatchMode::Regex,
        case_sensitive: true,
        note: "HTTP client error (4xx)",
        style: TerminalKeywordHighlightStyle::Orange,
    },
    KeywordHighlightPresetRule {
        pattern: r#"\bHTTP/[0-9.]+["]?\s+5[0-9]{2}\b"#,
        match_mode: TerminalKeywordHighlightMatchMode::Regex,
        case_sensitive: true,
        note: "HTTP server error (5xx)",
        style: TerminalKeywordHighlightStyle::Red,
    },
];

const LOG_LEVEL_GROUP: KeywordHighlightPresetGroup = KeywordHighlightPresetGroup {
    id: KeywordHighlightPresetGroupId::LogLevels,
    rules: &LOG_LEVEL_RULES,
};
const FAILURE_MESSAGE_GROUP: KeywordHighlightPresetGroup = KeywordHighlightPresetGroup {
    id: KeywordHighlightPresetGroupId::FailureMessages,
    rules: &FAILURE_MESSAGE_RULES,
};
const HTTP_ERROR_GROUP: KeywordHighlightPresetGroup = KeywordHighlightPresetGroup {
    id: KeywordHighlightPresetGroupId::HttpErrors,
    rules: &HTTP_ERROR_RULES,
};

pub const KEYWORD_HIGHLIGHT_PRESET_GROUPS: [KeywordHighlightPresetGroup; 3] =
    [LOG_LEVEL_GROUP, FAILURE_MESSAGE_GROUP, HTTP_ERROR_GROUP];

pub fn keyword_highlight_preset_groups() -> &'static [KeywordHighlightPresetGroup] {
    &KEYWORD_HIGHLIGHT_PRESET_GROUPS
}

pub fn keyword_highlight_preset_group(
    id: KeywordHighlightPresetGroupId,
) -> &'static KeywordHighlightPresetGroup {
    match id {
        KeywordHighlightPresetGroupId::LogLevels => &LOG_LEVEL_GROUP,
        KeywordHighlightPresetGroupId::FailureMessages => &FAILURE_MESSAGE_GROUP,
        KeywordHighlightPresetGroupId::HttpErrors => &HTTP_ERROR_GROUP,
    }
}

pub fn plan_keyword_highlight_preset_import(
    existing: &[TerminalKeywordHighlightRule],
    group_id: KeywordHighlightPresetGroupId,
) -> KeywordHighlightPresetImportPlan {
    let group = keyword_highlight_preset_group(group_id);
    let mut used_ids = existing
        .iter()
        .map(|rule| rule.id.clone())
        .collect::<HashSet<_>>();
    let mut added_rules = Vec::new();
    let mut skipped = 0;
    for preset in group.rules {
        if existing.iter().any(|rule| preset.matches_identity(rule))
            || added_rules
                .iter()
                .any(|rule: &TerminalKeywordHighlightRule| preset.matches_identity(rule))
        {
            skipped += 1;
            continue;
        }
        added_rules.push(preset.instantiate(&mut used_ids));
    }

    if added_rules.is_empty() {
        return KeywordHighlightPresetImportPlan {
            group: group_id,
            rules: existing.to_vec(),
            added_rules,
            skipped,
            outcome: KeywordHighlightPresetImportOutcome::AlreadyPresent,
        };
    }

    let available = MAX_KEYWORD_HIGHLIGHT_RULES.saturating_sub(existing.len());
    let required = added_rules.len();
    if required > available {
        return KeywordHighlightPresetImportPlan {
            group: group_id,
            rules: existing.to_vec(),
            added_rules: Vec::new(),
            skipped,
            outcome: KeywordHighlightPresetImportOutcome::CapacityExceeded {
                available,
                required,
            },
        };
    }

    let mut rules = Vec::with_capacity(existing.len() + added_rules.len());
    rules.extend_from_slice(existing);
    rules.extend(added_rules.iter().cloned());
    KeywordHighlightPresetImportPlan {
        group: group_id,
        rules,
        added_rules,
        skipped,
        outcome: KeywordHighlightPresetImportOutcome::Imported,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/builtin_keyword_highlights.rs"]
mod preset_tests;
