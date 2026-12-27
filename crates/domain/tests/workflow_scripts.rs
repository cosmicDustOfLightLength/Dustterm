use dustterm_domain::commands::{WorkflowStepInput, WorkflowValidationError, validate_workflow};

fn validate_script(command: &str) -> Result<(), WorkflowValidationError> {
    validate_workflow(
        "Script test",
        None,
        &[],
        &[WorkflowStepInput {
            id: None,
            title: "Multi-line script".to_owned(),
            command: command.to_owned(),
            description: None,
            scope: None,
            requires_confirmation: false,
        }],
    )
}

#[test]
fn workflow_accepts_multiline_shell_source_without_rewriting() {
    let script = "cat <<'EOF'\n ' \"\nEOF\nprintf '%s\\n' ' '";

    assert_eq!(validate_script(script), Ok(()));
    assert_eq!(script.lines().count(), 4);
}

#[test]
fn workflow_accepts_exact_character_and_utf8_byte_limits() {
    let script = "😀".repeat(8_000);

    assert_eq!(script.len(), 32_000);
    assert_eq!(validate_script(&script), Ok(()));
}

#[test]
fn workflow_rejects_scripts_over_character_limit() {
    assert_eq!(
        validate_script(&"x".repeat(8_001)),
        Err(WorkflowValidationError::StepCommandTooLong)
    );
}

#[test]
fn workflow_rejects_cr_nul_and_escape() {
    for script in ["echo one\recho two", "echo \0", "echo \u{1b}"] {
        assert_eq!(
            validate_script(script),
            Err(WorkflowValidationError::StepCommandControlCharacter)
        );
    }
}
