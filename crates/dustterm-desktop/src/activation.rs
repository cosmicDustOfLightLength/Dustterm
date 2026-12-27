//! Starting Dustterm again only brings the window that is already open to the front.

use dustterm_application::{AppError, AppResult};
use tokio::sync::mpsc::{self, error::TrySendError};

/// What the second copy sends to the running one.
pub const ACTIVATE_MESSAGE: &str = "activate";
const ACTIVATION_QUEUE_CAPACITY: usize = 16;

/// Request to show the window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FocusRequest;

#[derive(Clone)]
pub struct ActivationQueueSender {
    sender: mpsc::Sender<FocusRequest>,
}

pub fn activation_queue() -> (ActivationQueueSender, mpsc::Receiver<FocusRequest>) {
    let (sender, receiver) = mpsc::channel(ACTIVATION_QUEUE_CAPACITY);
    (ActivationQueueSender { sender }, receiver)
}

impl ActivationQueueSender {
    /// Never waits; a full queue is an error.
    pub fn try_submit(&self, request: FocusRequest) -> AppResult<()> {
        self.sender.try_send(request).map_err(|error| match error {
            TrySendError::Full(_) => AppError::conflict("The window request queue is full"),
            TrySendError::Closed(_) => AppError::infrastructure("The window request queue is closed"),
        })
    }

    /// Waits for a free place in the queue.
    pub async fn submit(&self, request: FocusRequest) -> AppResult<()> {
        self.sender
            .send(request)
            .await
            .map_err(|_| AppError::infrastructure("The window request queue is closed"))
    }
}

/// Anything other than the known message is refused.
pub fn decode_message(wire: &str) -> AppResult<FocusRequest> {
    if wire == ACTIVATE_MESSAGE {
        Ok(FocusRequest)
    } else {
        Err(AppError::invalid("The message from another Dustterm copy is invalid"))
    }
}

#[cfg(test)]
#[path = "../tests/support/activation_unit.rs"]
mod tests;
