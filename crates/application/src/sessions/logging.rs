//! Port and state for recording raw terminal output, without secrets.

use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};

use async_trait::async_trait;
use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::{AppResult, sessions::SessionService};

pub fn redact_terminal_text(input: &str) -> (Zeroizing<String>, bool) {
    let assigned = Zeroizing::new(
        secret_assignment_regex()
            .replace_all(input, |captures: &regex::Captures<'_>| {
                format!("{}=[redacted]", &captures[1])
            })
            .into_owned(),
    );
    let bearer = Zeroizing::new(
        bearer_regex()
            .replace_all(&assigned, "${1}[redacted]")
            .into_owned(),
    );
    let redacted = Zeroizing::new(
        api_key_regex()
            .replace_all(&bearer, |captures: &regex::Captures<'_>| {
                format!("{}[redacted:api-key]{}", &captures[1], &captures[3])
            })
            .into_owned(),
    );
    let changed = redacted.as_str() != input;
    (redacted, changed)
}

fn secret_assignment_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?i)\b(api[_-]?key|token|password|passwd|secret)\b\s*[:=]\s*["']?[^\s"']+"#)
            .expect("legacy terminal credential assignment pattern is valid")
    })
}

fn bearer_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)\b(bearer\s+)[a-z0-9._~+/\-=]{10,}")
            .expect("legacy terminal bearer pattern is valid")
    })
}

fn api_key_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)(^|\\[rnt]|[^A-Za-z0-9_-])(sk-[A-Za-z0-9_-]{10,})([^A-Za-z0-9_-]|$)")
            .expect("legacy terminal API-key pattern is valid")
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionLogFormat {
    #[default]
    PlainText,
    AsciicastV2,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLogStartRequest {
    pub session_id: SessionId,
    pub title: Option<String>,
    pub shell: String,
    pub cwd: Option<String>,
    pub format: SessionLogFormat,
    pub initial_size: Option<TerminalSize>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AsciicastHeader {
    pub version: u8,
    pub width: u16,
    pub height: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AsciicastEvent {
    pub elapsed_seconds: f64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AsciicastRecording {
    pub header: AsciicastHeader,
    pub events: Vec<AsciicastEvent>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLogState {
    pub active: bool,
    pub path: Option<String>,
    pub started_at: Option<String>,
    pub bytes_written: u64,
    #[serde(default, skip_serializing_if = "is_plain_text")]
    pub format: SessionLogFormat,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_missing_sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<SessionLogFailureReason>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionLogFailureReason {
    QueueFull,
    SequenceGap,
    WriterIo,
    WriterStopped,
    Shutdown,
    RedactionSafetyLimit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputRecordResult {
    Ignored,
    Queued,
    Failed {
        first_missing_sequence: u64,
        reason: SessionLogFailureReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLogRecord {
    pub file_name: String,
    pub title: Option<String>,
    pub path: String,
    pub format: SessionLogFormat,
    pub exported: bool,
    pub active: bool,
    pub active_session_id: Option<SessionId>,
    pub bytes: u64,
    pub modified_unix_secs: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLogExportRequest {
    pub session_id: SessionId,
    pub title: String,
    pub shell: String,
    pub cwd: Option<String>,
    pub content: String,
}

#[async_trait]
pub trait SessionLogRepository: Send + Sync + 'static {
    async fn start(
        &self,
        cancellation: CancellationToken,
        request: SessionLogStartRequest,
    ) -> AppResult<SessionLogState>;

    async fn stop(
        &self,
        cancellation: CancellationToken,
        session_id: SessionId,
    ) -> AppResult<SessionLogState>;

    async fn state(
        &self,
        cancellation: CancellationToken,
        session_id: SessionId,
    ) -> AppResult<SessionLogState>;

    async fn list_records(
        &self,
        _cancellation: CancellationToken,
    ) -> AppResult<Vec<SessionLogRecord>> {
        Err(crate::AppError::unsupported(
            "This build cannot list recordings",
        ))
    }

    async fn delete_record(
        &self,
        _cancellation: CancellationToken,
        _file_name: String,
    ) -> AppResult<()> {
        Err(crate::AppError::unsupported(
            "This build cannot delete recording entries",
        ))
    }

    async fn export_snapshot(
        &self,
        _cancellation: CancellationToken,
        _request: SessionLogExportRequest,
    ) -> AppResult<SessionLogRecord> {
        Err(crate::AppError::unsupported(
            "This build cannot export terminal output",
        ))
    }
}

#[async_trait]
pub trait SessionOutputRecorder: Send + Sync + 'static {
    fn try_record_output(
        &self,
        session_id: &SessionId,
        sequence: u64,
        bytes: &[u8],
    ) -> OutputRecordResult;

    async fn finish_session(
        &self,
        session_id: &SessionId,
        deadline: Instant,
    ) -> AppResult<SessionLogState>;

    async fn shutdown_until(&self, deadline: Instant) -> AppResult<()>;
}

#[derive(Clone)]
pub struct SessionLogService {
    repository: Arc<dyn SessionLogRepository>,
}

impl SessionLogState {
    pub const fn inactive() -> Self {
        Self {
            active: false,
            path: None,
            started_at: None,
            bytes_written: 0,
            format: SessionLogFormat::PlainText,
            truncated: false,
            first_missing_sequence: None,
            failure_reason: None,
        }
    }
}

fn is_plain_text(format: &SessionLogFormat) -> bool {
    *format == SessionLogFormat::PlainText
}

fn is_false(value: &bool) -> bool {
    !value
}

impl SessionLogService {
    pub fn new(repository: Arc<dyn SessionLogRepository>) -> Self {
        Self { repository }
    }

    pub async fn start(
        &self,
        cancellation: CancellationToken,
        request: SessionLogStartRequest,
    ) -> AppResult<SessionLogState> {
        self.repository.start(cancellation, request).await
    }

    pub async fn stop(
        &self,
        cancellation: CancellationToken,
        session_id: SessionId,
    ) -> AppResult<SessionLogState> {
        self.repository.stop(cancellation, session_id).await
    }

    pub async fn state(
        &self,
        cancellation: CancellationToken,
        session_id: SessionId,
    ) -> AppResult<SessionLogState> {
        self.repository.state(cancellation, session_id).await
    }

    pub async fn list_records(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<SessionLogRecord>> {
        self.repository.list_records(cancellation).await
    }

    pub async fn delete_record(
        &self,
        cancellation: CancellationToken,
        file_name: String,
    ) -> AppResult<()> {
        self.repository.delete_record(cancellation, file_name).await
    }

    pub async fn export_snapshot(
        &self,
        cancellation: CancellationToken,
        request: SessionLogExportRequest,
    ) -> AppResult<SessionLogRecord> {
        self.repository.export_snapshot(cancellation, request).await
    }

    pub async fn ensure_session_exists(
        sessions: &dyn SessionService,
        session_id: &SessionId,
    ) -> AppResult<()> {
        sessions
            .list(Default::default())
            .await?
            .into_iter()
            .find(|session| &session.session_id == session_id)
            .map(|_| ())
            .ok_or_else(|| crate::AppError::not_found("The terminal session does not exist"))
    }
}
