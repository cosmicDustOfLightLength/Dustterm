//! The only rules for changing the state of a session.

use std::fmt;

use super::SessionLifecycle;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLifecycleEvent {
    CloseRequested,
    CloseSucceeded,
    CloseFailedToHistory {
        previous: SessionLifecycle,
    },
    TransportExited,
    TransportFailed,
    ReconnectStarted,
    RestartStarted,
    ReconnectSucceeded,
    ReconnectFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionLifecycleTransitionError {
    pub current: SessionLifecycle,
    pub event: SessionLifecycleEvent,
}

impl SessionLifecycle {
    pub const fn transition(
        self,
        event: SessionLifecycleEvent,
    ) -> Result<Self, SessionLifecycleTransitionError> {
        use SessionLifecycle::{Closed, Closing, Exited, Failed, Running, Starting};
        use SessionLifecycleEvent::{
            CloseFailedToHistory, CloseRequested, CloseSucceeded, ReconnectFailed,
            ReconnectStarted, ReconnectSucceeded, RestartStarted, TransportExited, TransportFailed,
        };

        let next = match (self, event) {
            (Starting | Running | Exited | Failed, CloseRequested) | (Closing, CloseRequested) => {
                Closing
            }
            (Closing, CloseSucceeded) => Closed,
            (Closing, CloseFailedToHistory { previous }) if matches!(previous, Exited | Failed) => {
                previous
            }
            (Running, TransportExited) => Exited,
            (Starting | Running, TransportFailed) => Failed,
            (Exited | Failed, ReconnectStarted) => Starting,
            (Running | Exited | Failed, RestartStarted) => Starting,
            (Starting, ReconnectSucceeded) => Running,
            (Starting, ReconnectFailed) => Failed,
            _ => {
                return Err(SessionLifecycleTransitionError {
                    current: self,
                    event,
                });
            }
        };

        Ok(next)
    }
}

impl fmt::Display for SessionLifecycleTransitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Session state {:?} does not allow event {:?}",
            self.current, self.event
        )
    }
}

impl std::error::Error for SessionLifecycleTransitionError {}
