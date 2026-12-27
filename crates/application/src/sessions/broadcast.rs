//! Checks the targets of a terminal broadcast.

use dustterm_domain::{
    identity::SessionId,
    sessions::{SessionInfo, SessionLifecycle},
};

use super::{SessionFilter, SessionService};
use crate::{AppError, AppResult};

pub const MAX_BROADCAST_TARGETS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BroadcastTargetAvailability {
    Ready,
    NotRunning(SessionLifecycle),
    Missing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BroadcastTargetCheck {
    pub session_id: SessionId,
    pub availability: BroadcastTargetAvailability,
}

pub async fn validate_broadcast_targets(
    sessions: &dyn SessionService,
    session_ids: &[SessionId],
) -> AppResult<Vec<BroadcastTargetCheck>> {
    validate_target_ids(session_ids)?;

    let live_sessions = sessions.list(SessionFilter::default()).await?;
    Ok(project_target_checks(session_ids, &live_sessions))
}

fn validate_target_ids(session_ids: &[SessionId]) -> AppResult<()> {
    if session_ids.is_empty() || session_ids.len() > MAX_BROADCAST_TARGETS {
        return Err(AppError::invalid("There must be 1 to 64 broadcast targets"));
    }

    let mut seen: Vec<SessionId> = Vec::with_capacity(session_ids.len());
    for session_id in session_ids {
        if seen.contains(session_id) {
            return Err(AppError::invalid("Broadcast targets cannot repeat"));
        }
        seen.push(session_id.clone());
    }
    Ok(())
}

fn classify_target(
    session_id: &SessionId,
    live_sessions: &[SessionInfo],
) -> BroadcastTargetAvailability {
    match live_sessions
        .iter()
        .find(|session| &session.session_id == session_id)
    {
        Some(session) if session.lifecycle == SessionLifecycle::Running => {
            BroadcastTargetAvailability::Ready
        }
        Some(session) => BroadcastTargetAvailability::NotRunning(session.lifecycle),
        None => BroadcastTargetAvailability::Missing,
    }
}

fn project_target_checks(
    session_ids: &[SessionId],
    live_sessions: &[SessionInfo],
) -> Vec<BroadcastTargetCheck> {
    session_ids
        .iter()
        .map(|session_id| BroadcastTargetCheck {
            session_id: session_id.clone(),
            availability: classify_target(session_id, live_sessions),
        })
        .collect()
}

#[cfg(test)]
#[path = "../../tests/unit/session_broadcast.rs"]
mod tests;
