//! Colour and icon of the messages in the lower right corner.

use gpui_kit::{Hsla, assets::IconName};

use crate::theme::ThemeTokens;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NoticeKind {
    /// Something is still going on.
    Progress,
    Info,
    Success,
    Warning,
    Error,
}

/// Something went wrong.
const ERROR: &[&str] = &[
    "fail",
    "error",
    "could not",
    "invalid",
    "timed out",
    "refused",
    "denied",
    "rejected",
    "damaged",
    "wrong",
    "not correct",
    "cannot protect",
    "corrupt",
    "unexpected",
    "lost",
    "unavailable",
    "no longer exist",
    "does not exist",
    "missing",
    "cannot be read",
    "outcome is unknown",
    "result is unknown",
    "not confirmed",
];

/// Nothing is broken, but the user has to know or do something.
const WARNING: &[&str] = &[
    "cannot",
    "not ready",
    "not available",
    "not supported",
    "does not support",
    "does not match",
    "not open",
    "not saved",
    "not complete",
    "changed",
    "disconnected",
    "expired",
    "stale",
    "already",
    "retry",
    "try again",
    "again",
    "first",
    "there is no",
    "there are no",
    "has no",
    "no longer",
    "wait",
    "must",
    "needs",
    "required",
    "in progress",
    "is full",
    "unknown",
    "ignored",
    "not ",
];

/// Somebody stopped it on purpose or decided to leave things as they are.
const INFO: &[&str] = &["cancelled", "abandoned", "was kept", "were kept", "are kept"];

const SUCCESS: &[&str] = &[
    "saved",
    "copied",
    "sent to",
    "started",
    "exported",
    "imported",
    "restored",
    "deleted",
    "removed",
    "connected",
    "created",
    "added",
    "queued",
    "completed",
    "finished",
    "enabled",
    "pinned",
    "stored",
    "moved",
];

impl NoticeKind {
    /// Messages come from all over the program as finished texts, so their English source decides.
    pub(super) fn of(shown: &str) -> Self {
        // "host name: message": the name is not a part of the message.
        if let Some((_, message)) = shown.split_once(": ") {
            let english = crate::locale::english(message);
            if english != message {
                return Self::of_english(&english);
            }
        }
        Self::of_english(&crate::locale::english(shown))
    }

    fn of_english(text: &str) -> Self {
        let text = text.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| text.contains(word));
        if text.ends_with('…') || text.ends_with("please wait.") {
            Self::Progress
        } else if has(ERROR) {
            Self::Error
        } else if has(INFO) {
            Self::Info
        } else if has(WARNING) {
            Self::Warning
        } else if has(SUCCESS) {
            Self::Success
        } else {
            Self::Info
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::Progress => IconName::LoaderCircle,
            Self::Info => IconName::Info,
            Self::Success => IconName::CircleCheck,
            Self::Warning => IconName::TriangleAlert,
            Self::Error => IconName::CircleAlert,
        }
    }

    pub(super) fn color(self, theme: ThemeTokens) -> Hsla {
        match self {
            Self::Progress | Self::Info => theme.information(),
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Error => theme.error,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_notice_kind.rs"]
mod tests;
