
use dustterm_application::sessions::{
    CommandBlockId, CommandBlockState, CommandBlockText, CommandBlockTextUnknownReason,
};

use crate::features::terminal_tools::command_blocks::{
    CommandBlockContent, CommandBlockProjection, MAX_COPY_BYTES, TRUNCATION_MARKER,
    TextHighlightRange, block_export_revision, block_export_text, capture_revision_matches,
    normalized_text_segments, should_accept_snapshot,
};

#[test]
fn snapshot_revision_is_monotonic_per_generation() {
    assert!(should_accept_snapshot(Some(4), 12, 4, 12));
    assert!(should_accept_snapshot(Some(4), 12, 4, 13));
    assert!(!should_accept_snapshot(Some(4), 12, 4, 11));
    assert!(should_accept_snapshot(Some(4), 12, 5, 1));
}

#[test]
fn export_requires_known_command_and_loaded_transcript() {
    let mut block = projection(CommandBlockText::Known("printf safe".to_owned()), "output");
    assert_eq!(
        block_export_text(&block).as_deref(),
        Some("$ printf safe\noutput")
    );

    block.command = CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe);
    assert_eq!(block_export_text(&block), None);

    block.command = CommandBlockText::Known("printf safe".to_owned());
    block.content = CommandBlockContent::NotRequested;
    assert_eq!(block_export_text(&block), None);
}

#[test]
fn export_requires_stable_capture_revision() {
    let mut block = projection(CommandBlockText::Known("printf safe".to_owned()), "output");
    assert_eq!(block_export_revision(&block), Some(2));
    assert!(capture_revision_matches(
        Some(2),
        block_export_revision(&block)
    ));
    assert!(!capture_revision_matches(
        Some(1),
        block_export_revision(&block)
    ));
    assert!(!capture_revision_matches(
        None,
        block_export_revision(&block)
    ));

    block.content = CommandBlockContent::Available {
        text: "output".to_owned(),
        capture_revision: None,
        truncated: false,
        complete: true,
    };
    assert_eq!(block_export_revision(&block), None);
    assert_eq!(block_export_text(&block), None);
}

#[test]
fn export_marks_backend_truncated_output() {
    let mut block = projection(CommandBlockText::Known("cat file".to_owned()), "partial");
    block.content = CommandBlockContent::Available {
        text: "partial".to_owned(),
        capture_revision: Some(2),
        truncated: true,
        complete: true,
    };

    let exported = block_export_text(&block).expect("versioned transcript can be exported");
    assert!(exported.contains("transcript was truncated"));
}

#[test]
fn export_marks_incomplete_output_reason() {
    let mut block = projection(CommandBlockText::Known("cat file".to_owned()), "partial");
    block.content = CommandBlockContent::Incomplete {
        text: "partial".to_owned(),
        capture_revision: Some(2),
        reason: "Connection disconnected".to_owned(),
        truncated: false,
    };

    let exported = block_export_text(&block).expect("versioned transcript can be exported");
    assert!(exported.contains("Output is incomplete") || exported.contains("Output is incomplete"));
    assert!(exported.contains("Connection disconnected"));
}

#[test]
fn export_is_bounded_and_utf8_safe() {
    let block = projection(
        CommandBlockText::Known("printf safe".to_owned()),
        &"Medium".repeat(MAX_COPY_BYTES),
    );
    let exported = block_export_text(&block).expect("known transcript can be exported");

    assert!(exported.len() <= MAX_COPY_BYTES);
    assert!(exported.ends_with(TRUNCATION_MARKER));
    assert!(exported.is_char_boundary(exported.len()));
}

#[test]
fn export_respects_small_byte_budget() {
    let block = projection(CommandBlockText::Known("x".to_owned()), "Output");
    let exported = block_export_text(&block).expect("known transcript can be exported");
    let bounded = super::super::command_blocks::truncate_with_marker(&exported, 5);

    assert!(bounded.len() <= 5);
    assert!(bounded.is_char_boundary(bounded.len()));
}

#[test]
fn highlight_ranges_are_merged_at_character_boundaries() {
    let segments = normalized_text_segments(
        "a\u{4e2d}z",
        &[
            TextHighlightRange {
                start_byte: 2,
                end_byte: 5,
            },
            TextHighlightRange {
                start_byte: 1,
                end_byte: 3,
            },
        ],
    );

    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].text, "a");
    assert!(!segments[0].highlighted);
    assert_eq!(segments[1].text, "\u{4e2d}z");
    assert!(segments[1].highlighted);
}

fn projection(command: CommandBlockText, output: &str) -> CommandBlockProjection {
    CommandBlockProjection {
        id: CommandBlockId {
            session_generation: 7,
            prompt_epoch: 3,
            ordinal: 2,
        },
        command,
        state: CommandBlockState::Finished { exit_code: Some(0) },
        content: CommandBlockContent::Available {
            text: output.to_owned(),
            capture_revision: Some(2),
            truncated: false,
            complete: true,
        },
    }
}
