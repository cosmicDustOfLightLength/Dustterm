//! Detects, confirms and re-reads a changed or unknown SSH host key. The caller that owns the
//! handshake continues it.

use std::{cell::Cell, error::Error as _, rc::Rc};

use gpui_kit::{
    App, Window,
    assets::IconName,
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
    },
    div,
    prelude::*,
};
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{
        ChangedHostKey, HostKeyIdentity, HostKeyStatus, KnownHostsRepository, UnknownHostKey,
    },
};
use dustterm_domain::connections::HostEndpoint;

#[derive(Clone, Debug)]
pub(crate) enum HostKeyIssue {
    Unknown(UnknownHostKey),
    Changed(ChangedHostKey),
}

impl HostKeyIssue {
    fn key(&self) -> (&HostEndpoint, &HostKeyIdentity) {
        match self {
            Self::Unknown(key) => (&key.endpoint, &key.identity),
            Self::Changed(key) => (&key.endpoint, &key.identity),
        }
    }

    /// Everything the dialog shows comes from this one handshake.
    pub(crate) fn challenge(&self) -> HostKeyChallenge {
        let (endpoint, identity) = self.key();
        HostKeyChallenge {
            host: endpoint.host.clone(),
            port: endpoint.port,
            algorithm: identity.algorithm.clone(),
            fingerprint_sha256: identity.fingerprint_sha256.clone(),
            previous_fingerprint_sha256: match self {
                Self::Unknown(_) => None,
                Self::Changed(key) => Some(key.previous_fingerprint_sha256.clone()),
            },
        }
    }
}

pub(crate) fn host_key_issue_from_error(error: &AppError) -> Option<HostKeyIssue> {
    if error.public_code() == PublicErrorCode::Cancelled {
        return None;
    }
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(issue) = cause.downcast_ref::<UnknownHostKey>() {
            return Some(HostKeyIssue::Unknown(issue.clone()));
        }
        if let Some(issue) = cause.downcast_ref::<ChangedHostKey>() {
            return Some(HostKeyIssue::Changed(issue.clone()));
        }
        source = cause.source();
    }
    None
}

pub(crate) async fn record_and_verify_host_key(
    known_hosts: &dyn KnownHostsRepository,
    issue: &HostKeyIssue,
) -> AppResult<()> {
    let (endpoint, identity) = issue.key();
    let written = match issue {
        HostKeyIssue::Unknown(_) => known_hosts.record_unknown(endpoint, identity).await,
        HostKeyIssue::Changed(changed) => {
            known_hosts
                .record_changed(endpoint, identity, &changed.previous_fingerprint_sha256)
                .await
        }
    };
    let write_error = match written {
        Ok(()) => None,
        Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => Some(error),
        Err(error) => return Err(error),
    };
    match known_hosts.inspect_strict(endpoint, identity).await {
        Ok(HostKeyStatus::Known) => Ok(()),
        Ok(HostKeyStatus::Unknown | HostKeyStatus::Changed { .. }) => {
            Err(write_error.unwrap_or_else(|| AppError::conflict("The stored host fingerprint does not match; the connection did not continue")))
        }
        Err(error) => Err(write_error.unwrap_or(error)),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct HostKeyChallenge {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint_sha256: String,
    /// Set when this server was known under another key.
    pub previous_fingerprint_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostKeyDecision {
    TrustAndContinue,
    Cancel,
}

pub(crate) fn open_host_key_dialog(
    challenge: HostKeyChallenge,
    window: &mut Window,
    cx: &mut App,
    on_decision: impl Fn(HostKeyDecision, &mut Window, &mut App) + 'static,
) {
    let decided = Rc::new(Cell::new(false));
    let callback = Rc::new(on_decision);
    // Enter must run `on_ok` below. Without this the first button, "Connect anyway", would get it.
    let focus = crate::dialog_focus::DialogFocus::new(cx);
    let buttons = crate::dialog_focus::DialogButtons::new(cx);
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let detail = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(crate::locale::text(
                format!("Host: {}", challenge.host),
            ))
            .child(crate::locale::text(
                format!("Port: {}", challenge.port),
            ))
            .child(crate::locale::text(
                format!("Algorithm: {}", challenge.algorithm),
            ))
            .map(|detail| match &challenge.previous_fingerprint_sha256 {
                None => detail.child(format!("SHA-256: {}", challenge.fingerprint_sha256)),
                Some(previous) => detail
                    .child(crate::locale::text(
                        format!("Remembered key: {previous}"),
                    ))
                    .child(crate::locale::text(
                        format!("Key offered now: {}", challenge.fingerprint_sha256),
                    ))
                    .child(div().pt_2().child(crate::locale::text(
                        "The server may have been reinstalled, or someone may be impersonating it. No password has been sent. Connect anyway and remember the new key?",
                    ))),
            });
        let title = if challenge.previous_fingerprint_sha256.is_none() {
            crate::locale::text("Unknown host fingerprint")
        } else {
            crate::locale::text("The server key has changed")
        };
        let on_close_decided = decided.clone();
        let on_close_callback = callback.clone();
        let alert = alert
            .title(title)
            .description(focus.hold(detail, window, cx))
            .keyboard(true)
            .on_close(move |_, window, cx| {
                if !on_close_decided.replace(true) {
                    on_close_callback(HostKeyDecision::Cancel, window, cx);
                }
            });
        if challenge.previous_fingerprint_sha256.is_none() {
            let ok_decided = decided.clone();
            let ok_callback = callback.clone();
            let cancel_decided = decided.clone();
            let cancel_callback = callback.clone();
            alert
                .confirm()
                .footer(buttons.primary(
                    crate::locale::text("Trust and continue"),
                    IconName::ShieldCheck,
                ))
                .on_ok(move |_, window, cx| {
                    if !ok_decided.replace(true) {
                        ok_callback(HostKeyDecision::TrustAndContinue, window, cx);
                    }
                    true
                })
                .on_cancel(move |_, window, cx| {
                    if !cancel_decided.replace(true) {
                        cancel_callback(HostKeyDecision::Cancel, window, cx);
                    }
                    true
                })
        } else {
            let cancel_decided = decided.clone();
            let cancel_callback = callback.clone();
            let connect_decided = decided.clone();
            let connect_callback = callback.clone();
            // Enter and Escape both refuse; connecting needs a click on the warning button.
            alert
                .on_ok(move |_, window, cx| {
                    if !cancel_decided.replace(true) {
                        cancel_callback(HostKeyDecision::Cancel, window, cx);
                    }
                    true
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("host-key-connect-anyway")
                                .danger()
                                .icon(IconName::TriangleAlert)
                                .label(crate::locale::text("Connect anyway"))
                                .on_click(move |_, window, cx| {
                                    let first = !connect_decided.replace(true);
                                    window.close_dialog(cx);
                                    if first {
                                        connect_callback(
                                            HostKeyDecision::TrustAndContinue,
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                        )
                        .child(
                            Button::new("host-key-refuse")
                                .primary()
                                .icon(IconName::X)
                                .label(crate::locale::text("Do not connect"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                )
        }
    });
}
