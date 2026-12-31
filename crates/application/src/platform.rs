//! Desktop features: tray, notifications and links from the system.

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use dustterm_domain::identity::SessionId;
use uuid::Uuid;

use crate::{
    AppError, AppResult,
    preferences::settings::{TerminalBellMode, TerminalSettings},
};

pub mod external_launch;
pub mod window_state;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayAction {
    Show,
    Hide,
    Quit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlatformAvailability {
    Available,
    Conditional { reason: String },
    Unsupported { reason: String },
}

pub trait TrayPort {
    fn install(&mut self, actions: tokio::sync::mpsc::Sender<TrayAction>) -> AppResult<()>;

    fn availability(&self) -> PlatformAvailability;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationImportance {
    Low,
    Normal,
    High,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowVisibility {
    Foreground,
    Hidden,
    Minimized,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopNotificationEvent {
    TerminalNotification {
        session_id: SessionId,
        title: Option<String>,
        body: String,
    },
    TerminalCommandCompleted {
        session_id: SessionId,
        exit_code: Option<i32>,
        duration_ms: u64,
    },
    TerminalBell {
        session_id: SessionId,
    },
    SftpBatchCompleted {
        host_label: Option<String>,
        total_count: u32,
        succeeded_count: Option<u32>,
        failed_count: Option<u32>,
        duration: Duration,
        importance: Option<NotificationImportance>,
    },
    SftpTransferFailed {
        host_label: Option<String>,
        failed_count: u32,
        importance: Option<NotificationImportance>,
    },
}

impl DesktopNotificationEvent {
    fn key(&self) -> String {
        match self {
            Self::TerminalNotification { session_id, .. }
            | Self::TerminalCommandCompleted { session_id, .. }
            | Self::TerminalBell { session_id } => {
                event_key("terminal.session", session_id.as_str())
            }
            Self::SftpBatchCompleted { host_label, .. } => event_key(
                "sftp.batch.completed",
                host_label.as_deref().unwrap_or("unknown"),
            ),
            Self::SftpTransferFailed { host_label, .. } => event_key(
                "sftp.transfer.failed",
                host_label.as_deref().unwrap_or("unknown"),
            ),
        }
    }

    fn importance(&self) -> NotificationImportance {
        let override_value = match self {
            Self::SftpBatchCompleted { importance, .. }
            | Self::SftpTransferFailed { importance, .. } => *importance,
            Self::TerminalNotification { .. }
            | Self::TerminalCommandCompleted { .. }
            | Self::TerminalBell { .. } => None,
        };
        override_value.unwrap_or(match self {
            Self::SftpTransferFailed { .. } => NotificationImportance::High,
            Self::SftpBatchCompleted { .. }
            | Self::TerminalNotification { .. }
            | Self::TerminalCommandCompleted { .. }
            | Self::TerminalBell { .. } => NotificationImportance::Normal,
        })
    }

    fn payload(&self) -> NotificationPayload {
        let (title, body) = match self {
            Self::TerminalNotification { title, body, .. } => (
                title
                    .clone()
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "Terminal notification".to_owned()),
                body.clone(),
            ),
            Self::TerminalCommandCompleted {
                exit_code,
                duration_ms,
                ..
            } => (
                "Terminal command finished".to_owned(),
                format!(
                    "{}, took {:.1} s.",
                    exit_code.map_or_else(|| "Ended".to_owned(), |code| format!("Exit code {code}")),
                    *duration_ms as f64 / 1000.0
                ),
            ),
            Self::TerminalBell { .. } => ("Terminal bell".to_owned(), "The terminal requests attention.".to_owned()),
            Self::SftpBatchCompleted {
                host_label,
                total_count,
                succeeded_count,
                failed_count,
                ..
            } => {
                let failed = failed_count.unwrap_or(0).min(*total_count);
                let succeeded = succeeded_count
                    .unwrap_or_else(|| total_count.saturating_sub(failed))
                    .min(total_count.saturating_sub(failed));
                let title = if failed > 0 {
                    "SFTP transfer finished; some items failed"
                } else {
                    "SFTP transfer finished"
                };
                (
                    title.to_owned(),
                    format!(
                        "{succeeded}/{total_count} transferred{}.",
                        target_suffix(host_label.as_deref())
                    ),
                )
            }
            Self::SftpTransferFailed {
                host_label,
                failed_count,
                ..
            } => (
                "SFTP transfer failed".to_owned(),
                format!(
                    "{failed_count} transfers failed{}.",
                    target_suffix(host_label.as_deref())
                ),
            ),
        };
        NotificationPayload {
            title: sanitize_notification_text(&title, 72),
            body: sanitize_notification_text(&body, 180),
        }
    }

    fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::TerminalNotification { .. }
                | Self::TerminalCommandCompleted { .. }
                | Self::TerminalBell { .. }
        )
    }

    fn duration(&self) -> Duration {
        match self {
            Self::SftpBatchCompleted { duration, .. } => *duration,
            _ => Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopNotificationSettings {
    pub enabled: bool,
    pub background_only: bool,
    pub important_only: bool,
    pub min_duration: Duration,
    pub throttle: Duration,
}

impl From<crate::preferences::settings::DesktopNotificationSettings>
    for DesktopNotificationSettings
{
    fn from(settings: crate::preferences::settings::DesktopNotificationSettings) -> Self {
        Self {
            enabled: settings.enabled,
            background_only: settings.background_only,
            important_only: settings.important_only,
            min_duration: Duration::from_millis(
                u64::from(settings.min_duration_ms).clamp(1_000, 120_000),
            ),
            throttle: Duration::from_millis(u64::from(settings.throttle_ms).min(600_000)),
        }
    }
}

impl Default for DesktopNotificationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            background_only: true,
            important_only: false,
            min_duration: Duration::from_secs(10),
            throttle: Duration::from_secs(30),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NotificationPayload {
    pub title: String,
    pub body: String,
}

#[async_trait]
pub trait NotificationPort: Send + Sync + 'static {
    async fn send(&self, payload: NotificationPayload) -> AppResult<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationDisposition {
    Submitted,
    Disabled,
    BackgroundOnly,
    ImportantOnly,
    ForegroundShortEvent,
    Throttled,
}

#[derive(Clone, Copy)]
struct TerminalNotificationPolicy {
    bell_mode: TerminalBellMode,
    background_command_notify_seconds: u32,
}

#[derive(Clone)]
pub struct DesktopNotificationService {
    port: Arc<dyn NotificationPort>,
    settings: Arc<RwLock<DesktopNotificationSettings>>,
    terminal_policy: Arc<RwLock<Option<TerminalNotificationPolicy>>>,
    visibility: Arc<RwLock<WindowVisibility>>,
    last_sent_at: Arc<Mutex<HashMap<String, (Instant, Uuid)>>>,
    terminal_last_sent_at: Arc<Mutex<HashMap<String, (Instant, Uuid)>>>,
}

impl DesktopNotificationService {
    pub fn new(
        port: Arc<dyn NotificationPort>,
        settings: crate::preferences::settings::DesktopNotificationSettings,
    ) -> Self {
        Self {
            port,
            settings: Arc::new(RwLock::new(settings.into())),
            terminal_policy: Arc::new(RwLock::new(None)),
            visibility: Arc::new(RwLock::new(WindowVisibility::Foreground)),
            last_sent_at: Arc::new(Mutex::new(HashMap::new())),
            terminal_last_sent_at: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn set_window_visibility(&self, visibility: WindowVisibility) -> AppResult<()> {
        *self
            .visibility
            .write()
            .map_err(|_| AppError::infrastructure("The notification window state is unavailable"))? = visibility;
        Ok(())
    }

    pub fn window_visibility(&self) -> AppResult<WindowVisibility> {
        self.visibility
            .read()
            .map(|visibility| *visibility)
            .map_err(|_| AppError::infrastructure("The notification window state is unavailable"))
    }

    pub fn update_settings(
        &self,
        settings: crate::preferences::settings::DesktopNotificationSettings,
    ) -> AppResult<()> {
        *self
            .settings
            .write()
            .map_err(|_| AppError::infrastructure("The notification policy is unavailable"))? = settings.into();
        Ok(())
    }

    pub fn update_terminal_settings(&self, settings: &TerminalSettings) -> AppResult<()> {
        *self
            .terminal_policy
            .write()
            .map_err(|_| AppError::infrastructure("The terminal notification policy is unavailable"))? =
            Some(TerminalNotificationPolicy {
                bell_mode: settings.bell_mode,
                background_command_notify_seconds: settings.background_command_notify_seconds,
            });
        Ok(())
    }

    pub fn clear_terminal_settings(&self) -> AppResult<()> {
        *self
            .terminal_policy
            .write()
            .map_err(|_| AppError::infrastructure("The terminal notification policy is unavailable"))? = None;
        Ok(())
    }

    /// Has its own setting, so the other rules for notifications do not hold it back.
    pub async fn notify_serial_ports(&self, connected: bool, ports: &str) -> AppResult<()> {
        let title = if connected {
            "Serial port connected"
        } else {
            "Serial port disconnected"
        };
        self.port
            .send(NotificationPayload {
                title: title.to_owned(),
                body: sanitize_notification_text(ports, 180),
            })
            .await
    }

    pub async fn notify(
        &self,
        event: DesktopNotificationEvent,
        visibility: WindowVisibility,
    ) -> AppResult<NotificationDisposition> {
        let settings = *self
            .settings
            .read()
            .map_err(|_| AppError::infrastructure("The notification policy is unavailable"))?;
        if !settings.enabled {
            return Ok(NotificationDisposition::Disabled);
        }
        if event.is_terminal() {
            if visibility == WindowVisibility::Foreground {
                return Ok(NotificationDisposition::BackgroundOnly);
            }
            let policy = *self
                .terminal_policy
                .read()
                .map_err(|_| AppError::infrastructure("The terminal notification policy is unavailable"))?;
            match &event {
                DesktopNotificationEvent::TerminalCommandCompleted { duration_ms, .. } => {
                    if !policy.is_some_and(|policy| {
                        policy.background_command_notify_seconds > 0
                            && *duration_ms
                                >= u64::from(policy.background_command_notify_seconds) * 1000
                    }) {
                        return Ok(NotificationDisposition::Disabled);
                    }
                }
                DesktopNotificationEvent::TerminalBell { .. }
                    if !policy.is_some_and(|policy| {
                        policy.bell_mode == TerminalBellMode::Notification
                    }) =>
                {
                    return Ok(NotificationDisposition::Disabled);
                }
                _ => {}
            }
        }

        let importance = event.importance();
        if settings.important_only && importance != NotificationImportance::High {
            return Ok(NotificationDisposition::ImportantOnly);
        }
        if settings.background_only && visibility == WindowVisibility::Foreground {
            return Ok(NotificationDisposition::BackgroundOnly);
        }
        let min_duration = settings
            .min_duration
            .max(Duration::from_secs(1))
            .min(Duration::from_secs(120));
        let throttle = if event.is_terminal() {
            settings
                .throttle
                .min(Duration::from_secs(600))
                .max(Duration::from_secs(3))
        } else {
            settings.throttle.min(Duration::from_secs(600))
        };
        if visibility == WindowVisibility::Foreground
            && importance != NotificationImportance::High
            && event.duration() < min_duration
        {
            return Ok(NotificationDisposition::ForegroundShortEvent);
        }

        let key = event.key();
        let now = Instant::now();
        let reservation_id = Uuid::new_v4();
        {
            let reservations = if event.is_terminal() {
                &self.terminal_last_sent_at
            } else {
                &self.last_sent_at
            };
            let mut last_sent_at = reservations
                .lock()
                .map_err(|_| AppError::infrastructure("The notification throttle state is unavailable"))?;
            last_sent_at.retain(|_, (sent_at, _)| {
                now.saturating_duration_since(*sent_at) < Duration::from_secs(30 * 60)
            });
            if last_sent_at
                .get(&key)
                .is_some_and(|(sent_at, _)| now.saturating_duration_since(*sent_at) < throttle)
            {
                return Ok(NotificationDisposition::Throttled);
            }
            if last_sent_at.len() >= 256
                && !last_sent_at.contains_key(&key)
                && let Some((oldest_key, oldest_time)) = last_sent_at
                    .iter()
                    .min_by_key(|(_, reservation)| reservation.0)
                    .map(|(key, reservation)| (key.clone(), reservation.0))
            {
                if event.is_terminal()
                    && now.saturating_duration_since(oldest_time) < Duration::from_secs(3)
                {
                    return Ok(NotificationDisposition::Throttled);
                }
                last_sent_at.remove(&oldest_key);
            }
            last_sent_at.insert(key.clone(), (now, reservation_id));
        }

        if let Err(error) = self.port.send(event.payload()).await {
            let reservations = if event.is_terminal() {
                &self.terminal_last_sent_at
            } else {
                &self.last_sent_at
            };
            if let Ok(mut last_sent_at) = reservations.lock()
                && last_sent_at
                    .get(&key)
                    .is_some_and(|(_, current_id)| *current_id == reservation_id)
            {
                last_sent_at.remove(&key);
            }
            return Err(error);
        }
        Ok(NotificationDisposition::Submitted)
    }
}

fn sanitize_notification_text(value: &str, max_length: usize) -> String {
    use std::sync::OnceLock;

    static PATTERNS: OnceLock<Result<Vec<(regex::Regex, &'static str)>, regex::Error>> =
        OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        [
            (
                r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
                "[hidden-private-key]",
            ),
            (r"\bBearer\s+[A-Za-z0-9._~+/=-]+", "Bearer [hidden]"),
            (r"\bsk-[A-Za-z0-9_-]{12,}\b", "[hidden-token]"),
            (
                r"\b(password|passwd|token|api[_-]?key|secret)\s*[:=]\s*([^,\s;]+)",
                "$1=[hidden]",
            ),
            (r"\b[A-Za-z]:\\Users\\[^\\\s]+\\[^\s,;]+", "[local-path]"),
            (r"\b(?:/Users|/home)/[^/\s]+/[^\s,;]+", "[local-path]"),
        ]
        .into_iter()
        .map(|(pattern, replacement)| {
            regex::Regex::new(pattern).map(|compiled| (compiled, replacement))
        })
        .collect()
    });

    let Ok(patterns) = patterns else {
        return "[notification text omitted]".to_owned();
    };
    let mut text = value.to_owned();
    for (pattern, replacement) in patterns {
        if *replacement == "$1=[hidden]" {
            text = pattern
                .replace_all(&text, |captures: &regex::Captures<'_>| {
                    let value = captures.get(2).map_or("", |capture| capture.as_str());
                    if matches!(
                        value,
                        "[hidden]" | "[hidden-token]" | "[hidden-private-key]" | "[local-path]"
                    ) {
                        captures
                            .get(0)
                            .map_or("", |capture| capture.as_str())
                            .to_owned()
                    } else {
                        format!(
                            "{}=[hidden]",
                            captures.get(1).map_or("", |capture| capture.as_str())
                        )
                    }
                })
                .into_owned();
        } else {
            text = pattern.replace_all(&text, *replacement).into_owned();
        }
    }
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.len() <= max_length {
        return normalized;
    }
    let mut boundary = max_length.saturating_sub(3).min(normalized.len());
    while !normalized.is_char_boundary(boundary) {
        boundary = boundary.saturating_sub(1);
    }
    format!("{}...", normalized[..boundary].trim_end())
}

fn target_suffix(host_label: Option<&str>) -> String {
    host_label
        .map(|label| format!(" ({})", sanitize_notification_text(label, 72)))
        .unwrap_or_default()
}

fn event_key(family: &str, value: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{family}:{:016x}", hasher.finish())
}
