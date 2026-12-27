
use std::collections::HashSet;

use super::*;
use crate::preferences::settings::TerminalKeywordTriggerAction;
use crate::preferences::{
    MAX_KEYWORD_HIGHLIGHT_RULES, SettingsSnapshot, TerminalKeywordHighlightCustomColors,
    TerminalKeywordHighlightMatchMode, TerminalKeywordHighlightRule,
    TerminalKeywordHighlightSettings,
};

fn filler_rule(index: usize) -> TerminalKeywordHighlightRule {
    TerminalKeywordHighlightRule::new(format!("existing-{index}"), "existing")
}

fn validate_highlights(
    rules: Vec<TerminalKeywordHighlightRule>,
    enabled: bool,
) -> SettingsSnapshot {
    let mut snapshot = SettingsSnapshot::default();
    snapshot.terminal.keyword_highlights = TerminalKeywordHighlightSettings { enabled, rules };
    snapshot
        .validated()
        .expect("builtin preset rules must pass settings validation")
}

#[test]
fn builtin_presets_validate_as_settings_rules() {
    assert_eq!(keyword_highlight_preset_groups().len(), 3);
    assert_eq!(KeywordHighlightPresetGroupId::LogLevels.key(), "log_levels");
    assert_eq!(
        KeywordHighlightPresetGroupId::FailureMessages.key(),
        "failure_messages"
    );
    assert_eq!(
        KeywordHighlightPresetGroupId::HttpErrors.key(),
        "http_errors"
    );

    let mut total = 0;
    for group in keyword_highlight_preset_groups() {
        total += group.rule_count();
        let plan = plan_keyword_highlight_preset_import(&[], group.id);
        assert_eq!(plan.outcome, KeywordHighlightPresetImportOutcome::Imported);
        assert_eq!(plan.added(), group.rule_count());
        assert_eq!(plan.skipped, 0);
        for rule in &plan.rules {
            assert!(rule.enabled);
            assert_eq!(rule.trigger_action, TerminalKeywordTriggerAction::None);
            assert!(rule.custom_colors.is_none());
            assert!(!rule.pattern.is_empty());
            assert!(!rule.note.is_empty());
            assert!(rule.note.chars().count() <= 160);
        }
        let validated = validate_highlights(plan.rules, true);
        assert_eq!(
            validated.terminal.keyword_highlights.rules.len(),
            group.rule_count()
        );
    }
    assert_eq!(total, 9);
    assert_eq!(
        keyword_highlight_preset_group(KeywordHighlightPresetGroupId::LogLevels).rule_count(),
        4
    );
    assert_eq!(
        keyword_highlight_preset_group(KeywordHighlightPresetGroupId::FailureMessages).rule_count(),
        3
    );
    assert_eq!(
        keyword_highlight_preset_group(KeywordHighlightPresetGroupId::HttpErrors).rule_count(),
        2
    );
}

#[test]
fn import_is_ordered_and_idempotent() {
    let first = plan_keyword_highlight_preset_import(&[], KeywordHighlightPresetGroupId::LogLevels);
    assert_eq!(first.outcome, KeywordHighlightPresetImportOutcome::Imported);
    assert_eq!(first.added(), 4);
    assert_eq!(first.skipped, 0);
    let patterns = first
        .rules
        .iter()
        .map(|rule| rule.pattern.as_str())
        .collect::<Vec<_>>();
    assert_eq!(patterns, vec!["ERROR", "FATAL", "WARN", "WARNING"]);
    assert_eq!(
        first.rules[0].match_mode,
        TerminalKeywordHighlightMatchMode::WholeWord
    );
    assert!(first.rules[0].case_sensitive);
    assert_eq!(first.rules[0].style, TerminalKeywordHighlightStyle::Red);
    assert_eq!(first.rules[2].style, TerminalKeywordHighlightStyle::Orange);
    let ids = first
        .rules
        .iter()
        .map(|rule| rule.id.clone())
        .collect::<HashSet<_>>();
    assert_eq!(ids.len(), 4);

    let second = plan_keyword_highlight_preset_import(
        &first.rules,
        KeywordHighlightPresetGroupId::LogLevels,
    );
    assert_eq!(
        second.outcome,
        KeywordHighlightPresetImportOutcome::AlreadyPresent
    );
    assert_eq!(second.added(), 0);
    assert_eq!(second.skipped, 4);
    assert!(second.added_rules.is_empty());
    assert_eq!(second.rules, first.rules);
}

/// Imported rules get an English note.
#[test]
fn import_notes_are_english() {
    let plan =
        plan_keyword_highlight_preset_import(&[], KeywordHighlightPresetGroupId::LogLevels);
    assert_eq!(plan.rules[0].note, "Log level: ERROR");
    assert!(plan.rules.iter().all(|rule| rule.note.is_ascii()));
}

#[test]
fn import_preserves_user_customized_duplicate_and_appends_after_existing() {
    let existing = vec![
        TerminalKeywordHighlightRule::new("house-rule", "user"),
        TerminalKeywordHighlightRule {
            id: "custom-permission-denied".to_owned(),
            enabled: false,
            pattern: "Permission denied".to_owned(),
            match_mode: TerminalKeywordHighlightMatchMode::Literal,
            case_sensitive: false,
            note: "keep user note".to_owned(),
            style: TerminalKeywordHighlightStyle::Blue,
            custom_colors: Some(TerminalKeywordHighlightCustomColors::default()),
            trigger_action: TerminalKeywordTriggerAction::Notify,
        },
    ];
    let customized = existing[1].clone();
    let plan = plan_keyword_highlight_preset_import(
        &existing,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    assert_eq!(plan.outcome, KeywordHighlightPresetImportOutcome::Imported);
    assert_eq!(plan.added(), 2);
    assert_eq!(plan.skipped, 1);
    assert_eq!(plan.rules.len(), 4);
    assert_eq!(plan.rules[0], existing[0]);
    assert_eq!(plan.rules[1], customized);
    assert_eq!(plan.rules[2].pattern, "Connection refused");
    assert_eq!(plan.rules[3].pattern, "Connection timed out");
    assert_eq!(plan.rules[2].style, TerminalKeywordHighlightStyle::Red);
    assert_eq!(plan.rules[3].style, TerminalKeywordHighlightStyle::Orange);
    assert!(plan.added_rules.iter().all(|rule| {
        rule.trigger_action == TerminalKeywordTriggerAction::None
            && !existing.iter().any(|old| old.id == rule.id)
    }));
}

#[test]
fn import_identity_includes_match_mode_and_case_sensitivity() {
    let existing = vec![TerminalKeywordHighlightRule {
        id: "literal-error".to_owned(),
        enabled: true,
        pattern: "ERROR".to_owned(),
        match_mode: TerminalKeywordHighlightMatchMode::Literal,
        case_sensitive: true,
        note: "literal".to_owned(),
        style: TerminalKeywordHighlightStyle::Yellow,
        custom_colors: None,
        trigger_action: TerminalKeywordTriggerAction::None,
    }];
    let plan =
        plan_keyword_highlight_preset_import(&existing, KeywordHighlightPresetGroupId::LogLevels);
    assert_eq!(plan.added(), 4);
    assert_eq!(plan.skipped, 0);
    assert_eq!(plan.rules[0], existing[0]);
    assert_eq!(plan.rules[1].pattern, "ERROR");
    assert_eq!(
        plan.rules[1].match_mode,
        TerminalKeywordHighlightMatchMode::WholeWord
    );
}

#[test]
fn import_rejects_entire_group_when_capacity_is_insufficient() {
    let existing = (0..MAX_KEYWORD_HIGHLIGHT_RULES - 2)
        .map(filler_rule)
        .collect::<Vec<_>>();
    let plan = plan_keyword_highlight_preset_import(
        &existing,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    assert_eq!(
        plan.outcome,
        KeywordHighlightPresetImportOutcome::CapacityExceeded {
            available: 2,
            required: 3,
        }
    );
    assert_eq!(plan.added(), 0);
    assert_eq!(plan.skipped, 0);
    assert!(plan.added_rules.is_empty());
    assert_eq!(plan.rules, existing);
}

#[test]
fn import_dedup_count_is_used_for_capacity_boundary() {
    let mut existing = (0..MAX_KEYWORD_HIGHLIGHT_RULES - 3)
        .map(filler_rule)
        .collect::<Vec<_>>();
    existing.push(TerminalKeywordHighlightRule::new(
        "Permission denied",
        "user",
    ));
    let plan = plan_keyword_highlight_preset_import(
        &existing,
        KeywordHighlightPresetGroupId::FailureMessages,
    );
    assert_eq!(plan.outcome, KeywordHighlightPresetImportOutcome::Imported);
    assert_eq!(plan.added(), 2);
    assert_eq!(plan.skipped, 1);
    assert_eq!(plan.rules.len(), MAX_KEYWORD_HIGHLIGHT_RULES);
    assert_eq!(
        plan.rules
            .last()
            .expect("imported plan must contain the appended timeout rule")
            .pattern,
        "Connection timed out"
    );
    validate_highlights(plan.rules, true);
}

#[test]
fn import_plan_does_not_enable_global_switch() {
    let plan = plan_keyword_highlight_preset_import(&[], KeywordHighlightPresetGroupId::HttpErrors);
    assert_eq!(plan.outcome, KeywordHighlightPresetImportOutcome::Imported);
    let validated = validate_highlights(plan.rules, false);
    assert!(!validated.terminal.keyword_highlights.enabled);
    assert_eq!(validated.terminal.keyword_highlights.rules.len(), 2);
    assert_eq!(
        validated.terminal.keyword_highlights.rules[0].match_mode,
        TerminalKeywordHighlightMatchMode::Regex
    );
    assert!(validated.terminal.keyword_highlights.rules[0].case_sensitive);
    assert_eq!(
        validated.terminal.keyword_highlights.rules[0].pattern,
        r#"\bHTTP/[0-9.]+["]?\s+4[0-9]{2}\b"#
    );
    assert_eq!(
        validated.terminal.keyword_highlights.rules[1].pattern,
        r#"\bHTTP/[0-9.]+["]?\s+5[0-9]{2}\b"#
    );
}
