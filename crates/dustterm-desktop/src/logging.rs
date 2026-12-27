//! Starts the program log with a writer that does not block.

use std::{
    error::Error,
    fmt, fs,
    io::Write as _,
    path::{Path, PathBuf},
};

use tracing::{
    Level,
    field::{Field, Visit},
    level_filters::LevelFilter,
};
use tracing_appender::{
    non_blocking::{NonBlockingBuilder, WorkerGuard},
    rolling::{RollingFileAppender, Rotation},
};
use tracing_subscriber::{
    EnvFilter, Layer as _,
    field::RecordFields,
    filter::Targets,
    fmt::{
        format::{FormatFields, Writer},
        time::{FormatTime as _, SystemTime},
    },
    layer::SubscriberExt as _,
    util::SubscriberInitExt as _,
};

#[path = "logging/migration.rs"]
mod migration;
#[allow(unused_imports)]
pub(crate) use migration::report_migration;

const LOG_DIRECTORY: &str = "logs";
const LOG_FILE_PREFIX: &str = "dustterm";
const CRASH_FILE: &str = "crash.log";
const OWN_TARGETS: [&str; 6] = [
    "dustterm",
    "dustterm_application",
    "dustterm_domain",
    "dustterm_infrastructure",
    "dustterm_terminal",
    "dustterm_ui",
];
const SECRET_NAMES: [&str; 7] = [
    "password", "passphrase", "secret", "token", "credential", "payload", "command",
];
const MAX_FIELD_CHARS: usize = 600;
const LOG_FILE_SUFFIX: &str = "log";
const RETAINED_LOG_FILES: usize = 8;
const LOG_QUEUE_CAPACITY: usize = 4096;
const SAFE_EVENTS: &[&str] = &[
    "DESKTOP_APPLICATION_STOPPED_AFTER_ERROR",
    "DESKTOP_APPLICATION_RETURNED",
    "DESKTOP_NATIVE_UI_RETURNED",
    "DESKTOP_HOST_FINALIZE_BEGIN",
    "DESKTOP_HOST_FINALIZE_COMPLETE",
    "DESKTOP_RUNTIME_STOP_BEGIN",
    "DESKTOP_RUNTIME_STOP_COMPLETE",
    "DESKTOP_NATIVE_QUIT_BEGIN",
    "DESKTOP_NATIVE_QUIT_REQUEST_QUEUED",
    "DESKTOP_HOST_RESPONSE_RECEIVED",
    "DESKTOP_QUIT_MAIN_TASK_SAMPLE",
    "HOST_QUIT_SUBMITTED",
    "HOST_QUIT_BEGIN",
    "HOST_QUIT_COMPLETE",
    "HOST_QUIT_RECEIPT_SENT",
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
    "WINDOW_STATE_LOAD_FAILED",
    "NATIVE_TRAY_SETUP_FINISHED",
    "NATIVE_TRAY_CONDITIONAL",
    "NATIVE_TRAY_UNSUPPORTED",
    "NATIVE_TRAY_INSTALL_FAILED",
    "SINGLE_INSTANCE_ACTIVATION_FAILED",
    "MACOS_EXTERNAL_QUIT_REQUESTED",
    "MACOS_DOCK_REOPENED_EXISTING_WINDOW",
    "MACOS_DOCK_REOPEN_WINDOW_NOT_READY",
    "MACOS_DOCK_REOPEN_VISIBILITY_FAILED",
    "MACOS_DOCK_REOPEN_WINDOW_INVALIDATED",
    "TRAY_WINDOW_ACTIVATION_FAILED",
    "TRAY_WINDOW_MINIMIZE_FAILED",
    "TRAY_BRIDGE_THREAD_STARTED",
    "TRAY_BRIDGE_THREAD_EXITED",
    "TRAY_BRIDGE_STOP_REQUESTED",
    "TRAY_BRIDGE_JOIN_BEGIN",
    "TRAY_BRIDGE_JOIN_COMPLETE",
    "TRAY_BRIDGE_JOIN_PANICKED",
    "TRAY_NATIVE_ICON_RELEASE_BEGIN",
    "TRAY_NATIVE_ICON_RELEASE_COMPLETE",
    "SINGLE_INSTANCE_MESSAGE_INVALID",
    "ACTIVATION_QUEUE_STOPPED",
    "COMMAND_SUGGESTION_RETENTION_CLEANUP_UNAVAILABLE",
    "DESKTOP_SETTINGS_RELOAD_FAILED",
    "SFTP_POLICY_REMAINS_LAST_VALID",
    "SFTP_TRANSFER_POLICY_UPDATE_FAILED",
    "TERMINAL_AUTO_RECONNECT_POLICY_UPDATE_FAILED",
    "DESKTOP_NOTIFICATION_SETTINGS_UPDATE_FAILED",
    "WINDOW_VISIBILITY_UNAVAILABLE",
    "SFTP_NOTIFICATION_HOST_LABEL_FAILED",
    "SFTP_TRANSFER_NOTIFICATION_FAILED",
    // Static typed-history stage diagnostics; payload and all identities remain excluded.
    "TERMINAL_TYPED_HISTORY_DIAGNOSTIC",
    // Opt-in terminal resize and CPR geometry diagnostics; all dynamic text remains excluded.
    "TERMINAL_RESIZE_DIAGNOSTIC",
    "TERMINAL_CPR_DIAGNOSTIC",
    // Opt-in IME callback/route/writer stages; no input text, key values or resource identities.
    "TERMINAL_IME_DIAGNOSTIC",
    "DATA_MIGRATION_SUMMARY",
    "DATA_MIGRATION_RECOVERY_SUMMARY",
    "DATA_MIGRATION_RECOVERY_ITEM",
    "DESKTOP_FILE_LOGGING_UNAVAILABLE",
    "SESSION_LOG_STORAGE_UNAVAILABLE",
    "CONFIGURATION_WATCHER_UNAVAILABLE",
    "FILE_CLIPBOARD_UNAVAILABLE",
    "DESKTOP_SETTINGS_LOAD_FALLBACK",
];
const SAFE_ERROR_CODES: &[&str] = &[
    "invalid",
    "not_found",
    "unsupported",
    "capability_not_supported",
    "conflict",
    "cancelled",
    "infrastructure",
    "outcome_unknown",
    "authentication_failed",
    "timeout",
    "remote_exit",
    "configuration_corrupt",
];
const SAFE_NUMERIC_FIELDS: &[&str] = &[
    "changed_file_count",
    "resumed_count",
    "backup_count",
    "recovery_item_count",
    "recovery_directory_count",
    "isolated_workspace_count",
    "previous_root_backup_count",
    "raw_os_error",
    "errno",
    "win32_code",
    "elapsed_ms",
    "duration_ms",
    "source_line",
    "same_poll",
    "bytes",
    "bytes_written",
    "count",
    "item_count",
    "session_count",
    "queue_depth",
    "sequence",
    "first_missing_sequence",
    // Typed-history event: booleans are 0/1; reason 0=available, 1..=11 map to the app enum,
    // 255 means no matching context/snapshot; Kitty flags are the protocol bit mask (0..=31).
    "ticket_present",
    "context_present",
    "context_available",
    "unavailable_reason",
    "candidate_present",
    "kitty_keyboard_flags",
    // Opt-in resize geometry and lifecycle stage codes; no arbitrary text or session IDs.
    "phase",
    "session_sequence",
    "transport_generation",
    "resize_generation",
    "native_process_id",
    "native_resize_call_sequence",
    "reader_sequence",
    "chunk_bytes",
    "old_columns",
    "old_rows",
    "old_pixel_width",
    "old_pixel_height",
    "new_columns",
    "new_rows",
    "new_pixel_width",
    "new_pixel_height",
    "target_columns",
    "target_rows",
    "target_pixel_width",
    "target_pixel_height",
    "cursor_row",
    "cursor_column",
    "engine_revision",
    "elapsed_present",
    "cpr_row",
    "cpr_column",
    // IME stages: 1..5 handler, 20..22 routing, 30..32 writer; reason is a fixed local enum.
    "ime_focus_owned",
    "ime_accepted",
    "ime_reason",
    "ime_session_generation",
];

#[must_use = "The log worker guard must be kept until the host exits and flushes"]
pub struct DesktopLogGuard {
    worker: WorkerGuard,
}

impl DesktopLogGuard {
    pub fn flush(self) {
        drop(self.worker);
    }
}

pub fn initialize(config_root: &Path) -> Result<DesktopLogGuard, Box<dyn Error + Send + Sync>> {
    let log_directory = config_root.join(LOG_DIRECTORY);
    fs::create_dir_all(&log_directory)?;

    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_FILE_PREFIX)
        .filename_suffix(LOG_FILE_SUFFIX)
        .max_log_files(RETAINED_LOG_FILES)
        .build(log_directory)?;
    let (writer, worker) = NonBlockingBuilder::default()
        .buffered_lines_limit(LOG_QUEUE_CAPACITY)
        .lossy(true)
        .thread_name("dustterm-log-writer")
        .finish(appender);

    // Our own modules log everything readable; libraries only leave a trace of warnings,
    // because their messages can contain data sent over the connection.
    let own = Targets::new().with_targets(OWN_TARGETS.map(|target| (target, Level::DEBUG)));
    let libraries = Targets::new()
        .with_default(Level::WARN)
        .with_targets(OWN_TARGETS.map(|target| (target, LevelFilter::OFF)));
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .fmt_fields(ReadableFields)
                .with_writer(writer.clone())
                .with_ansi(false)
                .with_line_number(true)
                .with_filter(own),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .fmt_fields(RedactedFields)
                .with_writer(writer)
                .with_ansi(false)
                .with_line_number(true)
                .with_filter(libraries),
        )
        .try_init()?;

    record_crashes(config_root.join(LOG_DIRECTORY).join(CRASH_FILE));
    gpui_kit::set_ui_trace(|kind, name| {
        // Editing keys in text fields say nothing useful and there are too many of them.
        if !name.starts_with("input::") {
            tracing::info!(name, "{kind}");
        }
    });
    // Without a matching DESKTOP_RUNTIME_STOP_COMPLETE the previous run ended abruptly.
    tracing::info!(
        event = "DESKTOP_STARTED",
        version = env!("CARGO_PKG_VERSION"),
        system = std::env::consts::OS,
        architecture = std::env::consts::ARCH,
        debug_build = cfg!(debug_assertions),
        "Dustterm started"
    );

    Ok(DesktopLogGuard { worker })
}

/// Writes a panic straight to `crash.log`, because the process may end before the log is flushed.
fn record_crashes(path: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let thread = std::thread::current();
        let report = format!(
            "{} Dustterm {} {} {}\nthread: {}\n{panic}\n{}\n\n",
            humantime(),
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            thread.name().unwrap_or("unnamed"),
            std::backtrace::Backtrace::force_capture(),
        );
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| file.write_all(report.as_bytes()));
        tracing::error!("The program crashed, see crash.log");
        previous(panic);
    }));
}

/// Same time format as in the log, so both files can be compared.
fn humantime() -> String {
    let mut text = String::new();
    let _ = SystemTime.format_time(&mut Writer::new(&mut text));
    text
}

pub fn initialize_stderr() -> Result<(), Box<dyn Error + Send + Sync>> {
    let filter = std::env::var("DUSTTERM_LOG")
        .ok()
        .and_then(|value| EnvFilter::try_new(value).ok())
        .unwrap_or_else(|| EnvFilter::new("warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .fmt_fields(RedactedFields)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(true)
        .try_init()?;
    Ok(())
}

const SAFE_SHUTDOWN_RESOURCES: &[&str] = &[
    "connection_probe",
    "operations",
    "notifications",
    "transfer",
    "configuration_watcher",
    "command_suggestions",
    "ssh",
    "task_executor",
    "terminal_sessions",
    "session_logs",
    "temporary_targets",
];

/// Fields of our own messages, readable except for names that suggest a secret.
struct ReadableFields;

impl<'writer> FormatFields<'writer> for ReadableFields {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'writer>, fields: R) -> fmt::Result {
        let mut visitor = ReadableFieldVisitor {
            writer,
            first: true,
            result: Ok(()),
        };
        fields.record(&mut visitor);
        visitor.result
    }
}

struct ReadableFieldVisitor<'writer> {
    writer: Writer<'writer>,
    first: bool,
    result: fmt::Result,
}

impl Visit for ReadableFieldVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_debug(field, &format_args!("{value}"));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if self.result.is_err() {
            return;
        }
        let separator = if self.first { "" } else { " " };
        self.first = false;
        let name = field.name();
        if SECRET_NAMES.iter().any(|secret| name.contains(secret)) {
            self.result = write!(self.writer, "{separator}{name}=<redacted>");
            return;
        }
        // One line per entry; the tail of long texts is dropped.
        let text: String = format!("{value:?}")
            .chars()
            .take(MAX_FIELD_CHARS)
            .map(|character| if character.is_control() { ' ' } else { character })
            .collect();
        self.result = if name == "message" {
            write!(self.writer, "{separator}{text}")
        } else {
            write!(self.writer, "{separator}{name}={text}")
        };
    }
}

struct RedactedFields;

impl<'writer> FormatFields<'writer> for RedactedFields {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'writer>, fields: R) -> fmt::Result {
        let mut visitor = RedactedFieldVisitor {
            writer,
            first: true,
            error: None,
        };
        fields.record(&mut visitor);
        visitor.error.map_or(Ok(()), Err)
    }
}

struct RedactedFieldVisitor<'writer> {
    writer: Writer<'writer>,
    first: bool,
    error: Option<fmt::Error>,
}

impl Visit for RedactedFieldVisitor<'_> {
    fn record_debug(&mut self, field: &Field, _value: &dyn fmt::Debug) {
        self.record_field(field, "<redacted>");
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        let safe_value = match field.name() {
            "event" if SAFE_EVENTS.contains(&value) => value,
            "code" if SAFE_ERROR_CODES.contains(&value) => value,
            "shutdown_resource" if SAFE_SHUTDOWN_RESOURCES.contains(&value) => value,
            "subsystem" if migration::is_safe_subsystem(value) => value,
            "reason_code" if migration::is_safe_reason_code(value) => value,
            "task_source" if is_rust_source_basename(value) => value,
            _ => "<redacted>",
        };
        self.record_field(field, safe_value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_numeric(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_numeric(field, value);
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.record_numeric(field, value);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.record_numeric(field, value);
    }
}

fn is_rust_source_basename(value: &str) -> bool {
    value.len() <= 96
        && !value.starts_with('.')
        && value.ends_with(".rs")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

impl RedactedFieldVisitor<'_> {
    fn record_field(&mut self, field: &Field, value: &str) {
        if self.error.is_some() {
            return;
        }
        let separator = if self.first { "" } else { " " };
        self.first = false;
        self.error = write!(self.writer, "{separator}{}={value}", field.name()).err();
    }

    fn record_numeric(&mut self, field: &Field, value: impl fmt::Display) {
        if SAFE_NUMERIC_FIELDS.contains(&field.name()) {
            if self.error.is_some() {
                return;
            }
            let separator = if self.first { "" } else { " " };
            self.first = false;
            self.error = write!(self.writer, "{separator}{}={value}", field.name()).err();
        } else {
            self.record_field(field, "<redacted>");
        }
    }
}

#[cfg(test)]
#[path = "../tests/support/logging_fields_unit.rs"]
mod tests;
