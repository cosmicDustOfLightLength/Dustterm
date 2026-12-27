//! Sends commands to one terminal in order, so workflows, snippets and broadcast never mix.

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use dustterm_domain::identity::SessionId;
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Clone, Default)]
pub(super) struct SessionCommandCoordinator {
    locks: Arc<Mutex<HashMap<SessionId, Weak<Mutex<()>>>>>,
}

impl SessionCommandCoordinator {
    pub(super) async fn acquire(&self, session_id: &SessionId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().await;
            locks.retain(|_, lock| lock.strong_count() > 0);
            match locks.get(session_id).and_then(Weak::upgrade) {
                Some(lock) => lock,
                None => {
                    let lock = Arc::new(Mutex::new(()));
                    locks.insert(session_id.clone(), Arc::downgrade(&lock));
                    lock
                }
            }
        };
        lock.lock_owned().await
    }
}
