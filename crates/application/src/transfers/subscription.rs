//! Wake-ups for the queue that can be cancelled; they only tell the reader to ask again.

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::transfers::TransferQueueEvent;

pub(crate) async fn receive_transfer_event(
    receiver: &mut broadcast::Receiver<TransferQueueEvent>,
    cancellation: &CancellationToken,
) -> Option<TransferQueueEvent> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => None,
        event = receiver.recv() => match event {
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Lagged(_)) => Some(TransferQueueEvent::Resync),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}
