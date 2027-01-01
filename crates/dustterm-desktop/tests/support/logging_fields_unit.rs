
use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};

use dustterm_application::data_migration::{
    DataMigrationOutcome, DataMigrationReport, DataMigrationSubsystem, RecoveredItem,
    RecoveryImpact, StartupRecoverySummary,
};
use tracing_subscriber::{EnvFilter, fmt::MakeWriter};

use dustterm_application::preferences::settings::ProgramLogSettings;

use super::{LogFiles, LogWriter, ReadableFields, RedactedFields, delete_old_files, report_migration};

#[test]
fn host_shutdown_events_survive_without_dynamic_error_text() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .fmt_fields(RedactedFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();
    let events = [
        "HOST_QUIT_SUBMITTED",
        "HOST_QUIT_BEGIN",
        "HOST_QUIT_COMPLETE",
        "HOST_QUIT_RECEIPT_SENT",
        "DESKTOP_HOST_RESPONSE_RECEIVED",
        "HOST_QUIT_FAILED",
        "HOST_FINALIZE_SUBMITTED",
        "HOST_FINALIZE_BEGIN",
        "HOST_FINALIZE_COMPLETE",
        "HOST_FINALIZE_FAILED",
        "HOST_COMMAND_SEND_FAILED",
        "HOST_COMMAND_RECEIPT_LOST",
        "HOST_COMPOSITION_STOP_BEGIN",
        "HOST_COMPOSITION_STOP_COMPLETE",
        "HOST_COMPOSITION_STOP_FAILED",
        "HOST_RESOURCE_STOP_FAILED",
        "HOST_LISTENER_STOP_BEGIN",
        "HOST_LISTENER_STOP_COMPLETE",
        "HOST_LISTENER_STOP_FAILED",
    ];
    tracing::subscriber::with_default(subscriber, || {
        for event in events {
            tracing::warn!(
                event,
                code = "timeout",
                shutdown_resource = "terminal_sessions",
                message = "synthetic private cleanup detail"
            );
        }
        tracing::warn!(shutdown_resource = "private-resource-name");
    });
    let output = String::from_utf8(output.lock().expect("log buffer").clone()).expect("UTF-8 logs");
    assert!(output.contains("shutdown_resource=terminal_sessions"));
    assert!(output.contains("shutdown_resource=<redacted>"));
    assert!(!output.contains("private-resource-name"));
    for event in events {
        assert!(
            output.contains(&format!("event={event}")),
            "fixed event must remain visible: {event}"
        );
    }
    assert!(output.contains("code=timeout"));
    assert!(output.contains("message=<redacted>"));
    assert!(!output.contains("synthetic private cleanup detail"));
}

#[test]
fn quit_task_sample_preserves_source_basename_without_paths_or_terminal_text() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .fmt_fields(RedactedFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(
            event = "DESKTOP_QUIT_MAIN_TASK_SAMPLE",
            task_source = "actions.rs",
            source_line = 86_u64,
            sequence = 2_u64,
            phase = 1_u64,
            duration_ms = 1828_u128,
            same_poll = 1_u64,
            message = "synthetic private terminal body",
        );
        tracing::info!(
            event = "DESKTOP_QUIT_MAIN_TASK_SAMPLE",
            task_source = "C:\\private-build\\src\\secret.rs",
        );
        tracing::info!(
            event = "DESKTOP_QUIT_MAIN_TASK_SAMPLE",
            task_source = "private\nsource.rs",
        );
    });
    let output = String::from_utf8(output.lock().expect("log buffer").clone()).expect("UTF-8 logs");
    for field in [
        "event=DESKTOP_QUIT_MAIN_TASK_SAMPLE",
        "task_source=actions.rs",
        "source_line=86",
        "sequence=2",
        "phase=1",
        "duration_ms=1828",
        "same_poll=1",
    ] {
        assert!(output.contains(field), "fixed diagnostic missing: {field}");
    }
    assert!(output.contains("task_source=<redacted>"));
    assert!(!output.contains("private-build"));
    assert!(!output.contains("private\nsource.rs"));
    assert!(!output.contains("synthetic private terminal body"));
}

#[test]
fn ime_diagnostics_preserve_stages_without_text_or_resource_identity() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .fmt_fields(RedactedFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(
            event = "TERMINAL_IME_DIAGNOSTIC",
            phase = 31_u64,
            count = 1_u64,
            ime_focus_owned = 1_u64,
            ime_accepted = 1_u64,
            ime_reason = 0_u64,
            ime_session_generation = 7_u64,
            kitty_keyboard_flags = 0_u64,
            bytes = 3_u64,
            text = "synthetic-private-ime-text",
            key = "synthetic-private-key",
            session_id = "synthetic-private-ime-session",
            target = "synthetic-private-target",
            secret_number = 987654_u64,
        );
    });
    let output = String::from_utf8(output.lock().expect("log buffer").clone())
        .expect("formatter should write UTF-8");
    for field in [
        "event=TERMINAL_IME_DIAGNOSTIC",
        "phase=31",
        "count=1",
        "ime_focus_owned=1",
        "ime_accepted=1",
        "ime_reason=0",
        "ime_session_generation=7",
        "kitty_keyboard_flags=0",
        "bytes=3",
    ] {
        assert!(output.contains(field), "safe IME field missing: {field}");
    }
    for field in ["text", "key", "session_id", "target", "secret_number"] {
        assert!(output.contains(&format!("{field}=<redacted>")));
    }
    assert!(!output.contains("synthetic-private"));
    assert!(!output.contains("987654"));
}

#[test]
fn migration_summary_preserves_counts_without_recovery_paths_or_payloads() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("trace"))
        .fmt_fields(RedactedFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();
    let report = DataMigrationReport {
        outcome: DataMigrationOutcome::Migrated,
        changed_file_count: 3,
        resumed: true,
        backup_relative_path: Some(".dustterm-recovery/private-backup".to_owned()),
        backup_relative_paths: vec![".dustterm-recovery/private-backup".to_owned()],
        recovery_summary: Some(StartupRecoverySummary {
            recovery_dir_relative_path: Some(".dustterm-recovery/private-backup".to_owned()),
            items: vec![
                RecoveredItem {
                    subsystem: DataMigrationSubsystem::Configuration,
                    original_relative_path: "snippets/private-manifest.json".to_owned(),
                    backup_relative_path: ".dustterm-recovery/private-manifest.json".to_owned(),
                    reason_code: "legacy_residue".to_owned(),
                    impact: RecoveryImpact::Notice,
                },
                RecoveredItem {
                    subsystem: DataMigrationSubsystem::Configuration,
                    original_relative_path: "settings.toml".to_owned(),
                    backup_relative_path: ".dustterm-recovery/settings.toml".to_owned(),
                    reason_code: "../private-reason".to_owned(),
                    impact: RecoveryImpact::ConfigurationReadOnly,
                },
            ],
            isolated_workspace: true,
            previous_root_backup_name: Some("private-root-backup".to_owned()),
        }),
    };

    tracing::subscriber::with_default(subscriber, || report_migration(&report, true));
    let output = String::from_utf8(output.lock().expect("log buffer").clone()).expect("UTF-8 logs");
    for field in [
        "event=DATA_MIGRATION_RECOVERY_SUMMARY",
        "changed_file_count=3",
        "resumed_count=1",
        "backup_count=1",
        "recovery_item_count=2",
        "recovery_directory_count=1",
        "isolated_workspace_count=1",
        "previous_root_backup_count=1",
        "subsystem=configuration",
        "subsystem=configuration",
        "reason_code=legacy_residue",
        "reason_code=invalid",
    ] {
        assert!(
            output.contains(field),
            "safe migration field missing: {field}"
        );
    }
    for private in [
        "private-backup",
        "private-manifest",
        "private-root-backup",
        "private-reason",
        "settings.toml",
    ] {
        assert!(
            !output.contains(private),
            "private migration data leaked: {private}"
        );
    }
}

#[derive(Clone)]
struct BufferFactory(Arc<Mutex<Vec<u8>>>);

struct BufferWriter(Arc<Mutex<Vec<u8>>>);

impl Write for BufferWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut buffer = self
            .0
            .lock()
            .map_err(|_| io::Error::other("test log buffer lock poisoned"))?;
        buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'writer> MakeWriter<'writer> for BufferFactory {
    type Writer = BufferWriter;

    fn make_writer(&'writer self) -> Self::Writer {
        BufferWriter(Arc::clone(&self.0))
    }
}

#[test]
fn safe_diagnostics_survive_and_sensitive_values_are_redacted() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("trace"))
        .fmt_fields(RedactedFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();

    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!(
            event = "WINDOW_STATE_LOAD_FAILED",
            code = "infrastructure",
            raw_os_error = 5_i64,
            elapsed_ms = 42_u64,
            message = "synthetic startup error with private value",
            error = "synthetic raw error",
            path = "C:/Users/example/private.toml",
            credential = "synthetic-secret-value",
            terminal_payload = "synthetic-terminal-content",
        );
        tracing::warn!(
            event = "UNLISTED_EVENT_WITH_PRIVATE_TEXT",
            code = "unlisted-error-code",
            count = 3_u64,
        );
        tracing::debug!(
            event = "TERMINAL_TYPED_HISTORY_DIAGNOSTIC",
            ticket_present = 1_i64,
            context_present = 1_i64,
            context_available = 0_i64,
            unavailable_reason = 8_i64,
            candidate_present = 0_i64,
            kitty_keyboard_flags = 0_u64,
            command = "synthetic-private-command",
            session_id = "synthetic-private-session",
        );
    });

    let output = String::from_utf8(
        output
            .lock()
            .expect("test log buffer lock should remain available")
            .clone(),
    )
    .expect("formatter should write UTF-8");
    assert!(output.contains("event=WINDOW_STATE_LOAD_FAILED"));
    assert!(output.contains("code=infrastructure"));
    assert!(output.contains("raw_os_error=5"));
    assert!(output.contains("elapsed_ms=42"));
    assert!(output.contains("credential=<redacted>"));
    assert!(output.contains("terminal_payload=<redacted>"));
    assert!(output.contains("message=<redacted>"));
    assert!(output.contains("error=<redacted>"));
    assert!(output.contains("path=<redacted>"));
    assert!(output.contains("event=<redacted>"));
    assert!(output.contains("code=<redacted>"));
    assert!(output.contains("count=3"));
    assert!(output.contains("event=TERMINAL_TYPED_HISTORY_DIAGNOSTIC"));
    assert!(output.contains("ticket_present=1"));
    assert!(output.contains("context_present=1"));
    assert!(output.contains("context_available=0"));
    assert!(output.contains("unavailable_reason=8"));
    assert!(output.contains("candidate_present=0"));
    assert!(output.contains("kitty_keyboard_flags=0"));
    assert!(output.contains("command=<redacted>"));
    assert!(output.contains("session_id=<redacted>"));
    assert!(!output.contains("synthetic-private-command"));
    assert!(!output.contains("synthetic-private-session"));
    assert!(!output.contains("synthetic-secret-value"));
    assert!(!output.contains("synthetic-terminal-content"));
    assert!(!output.contains("synthetic startup error"));
    assert!(!output.contains("synthetic raw error"));
    assert!(!output.contains("C:/Users/example/private.toml"));
    assert!(!output.contains("UNLISTED_EVENT_WITH_PRIVATE_TEXT"));
    assert!(!output.contains("unlisted-error-code"));
}

#[test]
fn resize_diagnostics_preserve_only_allowlisted_geometry() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("trace"))
        .fmt_fields(RedactedFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();

    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(
            event = "TERMINAL_RESIZE_DIAGNOSTIC",
            phase = 9_u64,
            session_sequence = 3_u64,
            transport_generation = 2_u64,
            resize_generation = 7_u64,
            reader_sequence = 21_u64,
            chunk_bytes = 4096_u64,
            native_process_id = 52596_u64,
            native_resize_call_sequence = 4_u64,
            old_columns = 112_u64,
            old_rows = 33_u64,
            old_pixel_width = 1005_u64,
            old_pixel_height = 594_u64,
            new_columns = 75_u64,
            new_rows = 33_u64,
            new_pixel_width = 675_u64,
            new_pixel_height = 594_u64,
            target_columns = 75_u64,
            target_rows = 33_u64,
            target_pixel_width = 675_u64,
            target_pixel_height = 594_u64,
            cursor_row = 31_u64,
            cursor_column = 14_u64,
            engine_revision = 88_u64,
            elapsed_present = 1_u64,
            elapsed_ms = 6_u64,
            secret_number = 987654_u64,
            session_id = "synthetic-private-session",
            command = "synthetic-private-command",
            raw_vt = "synthetic-private-vt",
            error = "synthetic-private-error",
        );
        tracing::info!(
            event = "TERMINAL_CPR_DIAGNOSTIC",
            session_sequence = 3_u64,
            transport_generation = 2_u64,
            resize_generation = 7_u64,
            cpr_row = 31_u64,
            cpr_column = 14_u64,
            session_id = "synthetic-private-session",
            payload = "synthetic-private-cpr-payload",
        );
    });

    let output = String::from_utf8(
        output
            .lock()
            .expect("test log buffer should remain available")
            .clone(),
    )
    .expect("formatter should write UTF-8");
    for field in [
        "phase=9",
        "session_sequence=3",
        "transport_generation=2",
        "resize_generation=7",
        "reader_sequence=21",
        "chunk_bytes=4096",
        "native_process_id=52596",
        "native_resize_call_sequence=4",
        "old_columns=112",
        "old_rows=33",
        "old_pixel_width=1005",
        "old_pixel_height=594",
        "new_columns=75",
        "new_rows=33",
        "new_pixel_width=675",
        "new_pixel_height=594",
        "target_columns=75",
        "target_rows=33",
        "target_pixel_width=675",
        "target_pixel_height=594",
        "cursor_row=31",
        "cursor_column=14",
        "engine_revision=88",
        "elapsed_present=1",
        "elapsed_ms=6",
        "cpr_row=31",
        "cpr_column=14",
    ] {
        assert!(
            output.contains(field),
            "allowlisted numeric field missing: {field}"
        );
    }
    assert!(output.contains("event=TERMINAL_RESIZE_DIAGNOSTIC"));
    assert!(output.contains("event=TERMINAL_CPR_DIAGNOSTIC"));
    for field in ["session_id", "command", "raw_vt", "error", "payload"] {
        assert!(output.contains(&format!("{field}=<redacted>")));
    }
    assert!(output.contains("secret_number=<redacted>"));
    assert!(!output.contains("secret_number=987654"));
    for private_value in [
        "synthetic-private-session",
        "synthetic-private-command",
        "synthetic-private-vt",
        "synthetic-private-error",
        "synthetic-private-cpr-payload",
    ] {
        assert!(!output.contains(private_value));
    }
}

/// Our own messages are readable, on one line, and never show values of secret-looking fields.
#[test]
fn own_messages_are_readable_without_secrets() {
    let output = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .fmt_fields(ReadableFields)
        .with_writer(BufferFactory(Arc::clone(&output)))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!(
            cause = "connection\nrefused",
            user_password = "top-secret",
            command = "rm private",
            "Connecting failed"
        );
    });
    let output = String::from_utf8(output.lock().expect("log buffer").clone()).expect("UTF-8 logs");
    assert!(output.contains("Connecting failed cause=connection refused"), "{output}");
    assert!(output.contains("user_password=<redacted>"));
    assert!(!output.contains("top-secret") && !output.contains("rm private"));
}

/// A crash leaves its reason and place in the file even though the log is not flushed.
#[test]
fn crash_file_keeps_reason_and_place() {
    let path = std::env::temp_dir().join(format!("dustterm-crash-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    super::record_crashes(path.clone());
    let _ = std::thread::Builder::new()
        .name("crash-test".to_owned())
        .spawn(|| panic!("synthetic crash"))
        .expect("thread starts")
        .join();
    let _ = std::panic::take_hook();
    let report = std::fs::read_to_string(&path).expect("crash file is written");
    let _ = std::fs::remove_file(&path);
    assert!(report.contains("thread: crash-test"), "{report}");
    assert!(report.contains("synthetic crash"));
    assert!(report.contains("logging_fields_unit.rs:"));
}

#[test]
fn only_old_files_of_the_program_log_are_deleted() {
    let root = tempfile::tempdir().expect("log folder");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(6 * 24 * 60 * 60);
    let create = |name: &str, is_old: bool| {
        let file = std::fs::File::create(root.path().join(name)).expect("log file");
        if is_old {
            file.set_modified(old).expect("time of the file");
        }
    };
    create("dustterm.2026-01-01.log", true);
    create("crash.log", true);
    create("notes.log", true);
    create("dustterm.2026-01-07.log", false);
    std::fs::create_dir(root.path().join("sessions")).expect("recordings");
    create("sessions/dustterm.log", true);

    let exists = |name: &str| root.path().join(name).exists();
    delete_old_files(root.path(), 7);
    assert!(exists("dustterm.2026-01-01.log"));
    delete_old_files(root.path(), 5);
    assert!(!exists("dustterm.2026-01-01.log"));
    assert!(!exists("crash.log"));
    assert!(exists("notes.log"));
    assert!(exists("dustterm.2026-01-07.log"));
    assert!(exists("sessions/dustterm.log"));
}

#[test]
fn the_log_is_written_only_while_it_is_on() {
    let root = tempfile::tempdir().expect("log folder");
    let files = Arc::new(LogFiles::new(root.path().to_path_buf()));
    let writer = LogWriter(Arc::clone(&files));
    let write = |text: &str| {
        writer.make_writer().write_all(text.as_bytes()).expect("log line");
    };
    let written = || {
        std::fs::read_dir(root.path())
            .expect("log folder")
            .map(|entry| std::fs::read_to_string(entry.expect("entry").path()).expect("log"))
            .collect::<String>()
    };
    let settings = |enabled| ProgramLogSettings { enabled, keep_days: 5 };

    files.apply(ProgramLogSettings::default());
    write("before\n");
    assert_eq!(std::fs::read_dir(root.path()).expect("log folder").count(), 0);

    files.apply(settings(true));
    assert!(files.is_enabled());
    write("during\n");
    files.apply(settings(false));
    write("after\n");
    assert_eq!(written(), "during\n");

    files.apply(settings(true));
    write("again\n");
    files.close();
    assert_eq!(written(), "during\nagain\n");
}
