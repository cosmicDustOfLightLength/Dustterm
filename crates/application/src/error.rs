//! Stable error codes and safe messages that use cases return.

use std::{
    error::Error,
    fmt::{Debug, Display, Formatter},
    sync::Arc,
};

use dustterm_domain::DomainError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicErrorCode {
    Invalid,
    NotFound,
    Unsupported,
    CapabilityNotSupported,
    Conflict,
    Cancelled,
    Infrastructure,
    OutcomeUnknown,
    AuthenticationFailed,
    Timeout,
    RemoteExit,
    ConfigurationCorrupt,
}

impl PublicErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::NotFound => "not_found",
            Self::Unsupported => "unsupported",
            Self::CapabilityNotSupported => "capability_not_supported",
            Self::Conflict => "conflict",
            Self::Cancelled => "cancelled",
            Self::Infrastructure => "infrastructure",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::AuthenticationFailed => "authentication_failed",
            Self::Timeout => "timeout",
            Self::RemoteExit => "remote_exit",
            Self::ConfigurationCorrupt => "configuration_corrupt",
        }
    }
}

#[derive(Clone)]
pub enum AppError {
    Invalid {
        context: &'static str,
    },
    NotFound {
        context: &'static str,
    },
    Unsupported {
        context: &'static str,
    },
    CapabilityNotSupported {
        capability: String,
    },
    Conflict {
        context: &'static str,
    },
    Cancelled {
        context: &'static str,
    },
    Infrastructure {
        context: &'static str,
        source: Option<Arc<dyn Error + Send + Sync>>,
    },
    InfrastructureDetail {
        context: &'static str,
        detail: String,
        source: Option<Arc<dyn Error + Send + Sync>>,
    },
    RetryableRemoteDisconnect {
        source: Arc<dyn Error + Send + Sync>,
    },
    OutcomeUnknown {
        context: &'static str,
        source: Option<Arc<dyn Error + Send + Sync>>,
    },
    DiagnosticSource {
        code: PublicErrorCode,
        message: &'static str,
        source: Arc<dyn Error + Send + Sync>,
    },
    AuthenticationFailed,
    AuthenticationFailedWithDetail {
        detail: AuthenticationFailureDetail,
    },
    Timeout {
        operation: &'static str,
    },
    TimeoutDetail {
        operation: String,
    },
    RemoteExit {
        status: Option<i32>,
    },
    ConfigurationCorrupt {
        area: &'static str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthenticationFailureReason {
    Rejected,
    NoAuthRejected,
    AdditionalAuthenticationRequired,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticationFailureDetail {
    pub reason: AuthenticationFailureReason,
    pub remaining_methods: Vec<String>,
}

impl AuthenticationFailureDetail {
    pub fn new(reason: AuthenticationFailureReason, remaining_methods: Vec<String>) -> Self {
        Self {
            reason,
            remaining_methods,
        }
    }
}

/// Writes the real cause to the log; the interface only shows the fixed text.
#[track_caller]
fn log_failure(context: &'static str, source: &(dyn Error + 'static)) {
    let at = std::panic::Location::caller();
    tracing::warn!(
        at = %format_args!("{}:{}", at.file(), at.line()),
        cause = %cause_text(source),
        "{context}"
    );
}

/// Joins the causes. Parsers quote the file they read from the second line on or as `string "…"`,
/// and that could be a key or a password, so those parts are left out.
fn cause_text(source: &(dyn Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut next = Some(source);
    while let Some(error) = next {
        let text = error.to_string();
        let line = text.lines().next().unwrap_or_default();
        let line = line.split("string \"").next().unwrap_or_default().trim();
        if !line.is_empty() && parts.last().is_none_or(|last| last != line) {
            parts.push(line.to_owned());
        }
        next = error.source();
    }
    parts.join(": ")
}

pub type AppResult<T> = Result<T, AppError>;

impl AppError {
    pub fn invalid(context: &'static str) -> Self {
        Self::Invalid { context }
    }

    pub fn not_found(context: &'static str) -> Self {
        Self::NotFound { context }
    }

    pub fn unsupported(context: &'static str) -> Self {
        Self::Unsupported { context }
    }

    pub fn capability_not_supported(capability: &'static str) -> Self {
        Self::CapabilityNotSupported {
            capability: capability.to_owned(),
        }
    }

    pub fn conflict(context: &'static str) -> Self {
        Self::Conflict { context }
    }

    pub fn cancelled(context: &'static str) -> Self {
        Self::Cancelled { context }
    }

    pub fn infrastructure(context: &'static str) -> Self {
        Self::Infrastructure {
            context,
            source: None,
        }
    }

    #[track_caller]
    pub fn infrastructure_with_source<E>(context: &'static str, source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        log_failure(context, &source);
        Self::Infrastructure {
            context,
            source: Some(Arc::new(source)),
        }
    }

    #[track_caller]
    pub fn infrastructure_with_detail<E>(context: &'static str, detail: String, source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        log_failure(context, &source);
        Self::InfrastructureDetail {
            context,
            detail,
            source: Some(Arc::new(source)),
        }
    }

    #[track_caller]
    pub fn retryable_remote_disconnect<E>(source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        log_failure("The remote terminal connection was interrupted", &source);
        Self::RetryableRemoteDisconnect {
            source: Arc::new(source),
        }
    }

    pub fn is_retryable_remote_disconnect(&self) -> bool {
        matches!(self, Self::RetryableRemoteDisconnect { .. })
    }

    pub fn outcome_unknown(context: &'static str) -> Self {
        Self::OutcomeUnknown {
            context,
            source: None,
        }
    }

    #[track_caller]
    pub fn outcome_unknown_with_source<E>(context: &'static str, source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        log_failure(context, &source);
        Self::OutcomeUnknown {
            context,
            source: Some(Arc::new(source)),
        }
    }

    #[track_caller]
    pub fn with_source<E>(self, source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        let code = self.public_code();
        let message = self.public_message();
        log_failure(message, &source);
        Self::DiagnosticSource {
            code,
            message,
            source: Arc::new(source),
        }
    }

    pub fn authentication_failed() -> Self {
        Self::AuthenticationFailed
    }

    pub fn authentication_failed_with_detail(detail: AuthenticationFailureDetail) -> Self {
        Self::AuthenticationFailedWithDetail { detail }
    }

    pub fn authentication_failure_detail(&self) -> Option<&AuthenticationFailureDetail> {
        match self {
            Self::AuthenticationFailedWithDetail { detail } => Some(detail),
            _ => None,
        }
    }

    pub fn timeout(operation: &'static str) -> Self {
        Self::Timeout { operation }
    }

    pub fn timeout_owned(operation: String) -> Self {
        Self::TimeoutDetail { operation }
    }

    pub fn timeout_operation(&self) -> Option<&str> {
        match self {
            Self::Timeout { operation } => Some(operation),
            Self::TimeoutDetail { operation } => Some(operation),
            _ => None,
        }
    }

    pub fn diagnostic_detail(&self) -> Option<&str> {
        match self {
            Self::InfrastructureDetail { detail, .. } => Some(detail),
            _ => None,
        }
    }

    pub fn remote_exit(status: Option<i32>) -> Self {
        Self::RemoteExit { status }
    }

    pub fn configuration_corrupt(area: &'static str) -> Self {
        Self::ConfigurationCorrupt { area }
    }

    pub const fn public_code(&self) -> PublicErrorCode {
        match self {
            Self::Invalid { .. } => PublicErrorCode::Invalid,
            Self::NotFound { .. } => PublicErrorCode::NotFound,
            Self::Unsupported { .. } => PublicErrorCode::Unsupported,
            Self::CapabilityNotSupported { .. } => PublicErrorCode::CapabilityNotSupported,
            Self::Conflict { .. } => PublicErrorCode::Conflict,
            Self::Cancelled { .. } => PublicErrorCode::Cancelled,
            Self::Infrastructure { .. }
            | Self::InfrastructureDetail { .. }
            | Self::RetryableRemoteDisconnect { .. } => PublicErrorCode::Infrastructure,
            Self::OutcomeUnknown { .. } => PublicErrorCode::OutcomeUnknown,
            Self::DiagnosticSource { code, .. } => *code,
            Self::AuthenticationFailed | Self::AuthenticationFailedWithDetail { .. } => {
                PublicErrorCode::AuthenticationFailed
            }
            Self::Timeout { .. } | Self::TimeoutDetail { .. } => PublicErrorCode::Timeout,
            Self::RemoteExit { .. } => PublicErrorCode::RemoteExit,
            Self::ConfigurationCorrupt { .. } => PublicErrorCode::ConfigurationCorrupt,
        }
    }

    pub const fn public_message(&self) -> &'static str {
        match self {
            Self::Invalid { context }
            | Self::NotFound { context }
            | Self::Unsupported { context }
            | Self::Conflict { context }
            | Self::Cancelled { context }
            | Self::Infrastructure { context, .. }
            | Self::InfrastructureDetail { context, .. }
            | Self::OutcomeUnknown { context, .. } => context,
            Self::RetryableRemoteDisconnect { .. } => "The remote terminal connection was interrupted; you can retry",
            Self::DiagnosticSource { message, .. } => message,
            Self::CapabilityNotSupported { .. } => "The current connection does not support this feature",
            Self::AuthenticationFailed | Self::AuthenticationFailedWithDetail { .. } => {
                "Connection authentication failed"
            }
            Self::Timeout { .. } | Self::TimeoutDetail { .. } => "The operation timed out",
            Self::RemoteExit { .. } => "The remote command exited",
            Self::ConfigurationCorrupt { .. } => "The configuration file is damaged and needs recovery",
        }
    }
}

impl From<DomainError> for AppError {
    fn from(_error: DomainError) -> Self {
        Self::invalid("The domain identifier is invalid")
    }
}

impl Debug for AppError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AppError")
            .field("code", &self.public_code().as_str())
            .field("message", &self.public_message())
            .finish()
    }
}

impl Display for AppError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.public_message())
    }
}

impl Error for AppError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Infrastructure {
                source: Some(source),
                ..
            }
            | Self::InfrastructureDetail {
                source: Some(source),
                ..
            }
            | Self::RetryableRemoteDisconnect { source }
            | Self::OutcomeUnknown {
                source: Some(source),
                ..
            }
            | Self::DiagnosticSource { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_cause_keeps_the_reason_and_leaves_file_content_out() {
        let toml = toml::from_str::<toml::Value>("key = \"top-secret").unwrap_err();
        let logged = cause_text(&toml);
        assert!(logged.starts_with("TOML parse error"), "{logged}");
        assert!(!logged.contains("top-secret"));

        let json = serde_json::from_str::<u32>("\"top-secret\"").unwrap_err();
        assert!(!cause_text(&json).contains("top-secret"));

        let inner = std::io::Error::other("connection refused");
        let outer = AppError::infrastructure_with_source("Connecting failed", inner);
        assert!(cause_text(&outer).ends_with("connection refused"));
    }
}
