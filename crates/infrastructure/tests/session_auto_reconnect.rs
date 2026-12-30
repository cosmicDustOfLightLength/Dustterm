
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use async_trait::async_trait;
use dustterm_application::sessions::{
    CreateSessionRequest, SessionService, SessionTransport, SessionTransportControl,
    SessionTransportFactory,
};
use dustterm_application::{AppError, AppResult};
use dustterm_domain::identity::{HostId, PaneId, SessionId, TabId};
use dustterm_domain::sessions::{
    SessionExitStatus, SessionLifecycle, SessionOwner, SessionTarget, SshSessionTarget,
    TerminalSize,
};
use dustterm_infrastructure::sessions::{SessionManager, SessionRuntimeConfig};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

struct ReconnectingFactory {
    open_count: AtomicUsize,
    failures_before_stable: usize,
    latest_control: Mutex<Option<ReconnectingControl>>,
}

impl ReconnectingFactory {
    fn new(failures_before_stable: usize) -> Self {
        Self {
            open_count: AtomicUsize::new(0),
            failures_before_stable,
            latest_control: Mutex::new(None),
        }
    }
}

#[async_trait]
impl SessionTransportFactory for ReconnectingFactory {
    async fn open(
        &self,
        _target: &SessionTarget,
        _size: TerminalSize,
        cancellation: CancellationToken,
    ) -> Result<SessionTransport, dustterm_application::sessions::SessionTransportOpenError> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("test open cancelled").into());
        }
        let open_number = self.open_count.fetch_add(1, Ordering::AcqRel) + 1;
        let (reader, peer) = tokio::io::duplex(128);
        let retryable_disconnect = open_number <= self.failures_before_stable;
        let keep_peer = if retryable_disconnect {
            drop(peer);
            None
        } else {
            Some(peer)
        };
        let control = ReconnectingControl {
            peer: Arc::new(Mutex::new(keep_peer)),
            retryable_disconnect: Arc::new(AtomicBool::new(retryable_disconnect)),
        };
        *self.latest_control.lock().await = Some(control.clone());
        Ok(SessionTransport::new(reader, tokio::io::sink(), control))
    }
}

#[derive(Clone)]
struct ReconnectingControl {
    peer: Arc<Mutex<Option<tokio::io::DuplexStream>>>,
    retryable_disconnect: Arc<AtomicBool>,
}

#[async_trait]
impl SessionTransportControl for ReconnectingControl {
    async fn resize(&self, _size: TerminalSize) -> AppResult<()> {
        Ok(())
    }

    async fn close_until(&self, _deadline: Instant) -> AppResult<()> {
        self.peer.lock().await.take();
        Ok(())
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        if self.retryable_disconnect.load(Ordering::Acquire) {
            return Err(AppError::retryable_remote_disconnect(
                std::io::Error::other("test remote channel closed"),
            ));
        }
        Ok(SessionExitStatus {
            code: Some(0),
            signal: None,
            success: true,
        })
    }
}

fn create_request() -> CreateSessionRequest {
    CreateSessionRequest {
        target: SessionTarget::Ssh(SshSessionTarget {
            host_id: HostId::new(),
            working_directory: None,
            command: None,
        }),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        size: TerminalSize::new(80, 24, 0, 0).expect("valid test terminal size"),
        initial_palette: None,
    }
}

async fn wait_for_open_count(factory: &ReconnectingFactory, expected: usize) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while factory.open_count.load(Ordering::Acquire) < expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("provider reaches expected open count");
}

async fn wait_for_running_session(manager: &SessionManager, session_id: &SessionId) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let sessions = manager
                .list(Default::default())
                .await
                .expect("session list");
            if sessions.iter().any(|session| {
                &session.session_id == session_id && session.lifecycle == SessionLifecycle::Running
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the replacement transport becomes running");
}

#[tokio::test]
async fn enabled_setting_reconnects_same_ui_session_after_typed_disconnect() {
    let factory = Arc::new(ReconnectingFactory::new(1));
    let manager = Arc::new(SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    ));
    manager
        .set_auto_reconnect_enabled(true)
        .await
        .expect("manager accepts the settings snapshot");
    let created = manager
        .create(create_request())
        .await
        .expect("interactive SSH test session opens");

    wait_for_open_count(&factory, 2).await;
    let sessions = manager
        .list(Default::default())
        .await
        .expect("session list");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, created.session_id);
    assert_eq!(sessions[0].owner, created.owner);
    assert_eq!(factory.open_count.load(Ordering::Acquire), 2);

    manager
        .close_until(created.session_id, Instant::now() + Duration::from_secs(5))
        .await
        .expect("reconnected session closes cleanly");
}

#[tokio::test]
async fn a_session_disconnected_by_the_user_waits_until_it_is_connected_again() {
    let factory = Arc::new(ReconnectingFactory::new(0));
    let manager = Arc::new(SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    ));
    manager
        .set_auto_reconnect_enabled(true)
        .await
        .expect("manager accepts the settings snapshot");
    let created = manager
        .create(create_request())
        .await
        .expect("interactive SSH test session opens");

    // Even a transport that reports a lost connection is not connected by itself.
    let control = factory.latest_control.lock().await.clone().expect("control");
    control.retryable_disconnect.store(true, Ordering::Release);
    manager
        .disconnect(created.session_id.clone())
        .await
        .expect("the connection ends");
    assert!(control.peer.lock().await.is_none(), "the transport is closed");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(factory.open_count.load(Ordering::Acquire), 1);
    let sessions = manager.list(Default::default()).await.expect("session list");
    assert_eq!(sessions[0].lifecycle, SessionLifecycle::Failed);

    manager
        .reconnect(created.session_id.clone())
        .await
        .expect("the same session connects again");
    wait_for_running_session(&manager, &created.session_id).await;
    assert_eq!(factory.open_count.load(Ordering::Acquire), 2);
    manager
        .close_all_until(Instant::now() + Duration::from_secs(5))
        .await
        .expect("the session closes cleanly");
}

#[tokio::test]
async fn disabling_setting_cancels_a_queued_retry() {
    let factory = Arc::new(ReconnectingFactory::new(1));
    let manager = Arc::new(SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    ));
    manager
        .set_auto_reconnect_enabled(true)
        .await
        .expect("manager accepts the settings snapshot");
    manager
        .create(create_request())
        .await
        .expect("interactive SSH test session opens");
    tokio::time::sleep(Duration::from_millis(100)).await;

    manager
        .set_auto_reconnect_enabled(false)
        .await
        .expect("manager cancels the waiting retry");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(factory.open_count.load(Ordering::Acquire), 1);

    manager
        .close_all_until(Instant::now() + Duration::from_secs(5))
        .await
        .expect("failed session is still explicitly closeable");
}

#[tokio::test]
async fn rapid_disconnects_keep_the_same_backoff_incident() {
    let factory = Arc::new(ReconnectingFactory::new(3));
    let manager = Arc::new(SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    ));
    manager
        .set_auto_reconnect_enabled(true)
        .await
        .expect("manager accepts the settings snapshot");
    manager
        .create(create_request())
        .await
        .expect("interactive SSH test session opens");

    let started = Instant::now();
    wait_for_open_count(&factory, 3).await;
    assert!(started.elapsed() >= Duration::from_millis(2800));
    manager
        .close_all_until(Instant::now() + Duration::from_secs(5))
        .await
        .expect("rapidly reconnecting session closes cleanly");
}

#[tokio::test]
async fn stable_reconnect_resets_backoff_before_a_later_disconnect() {
    let factory = Arc::new(ReconnectingFactory::new(1));
    let manager = SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    );
    manager
        .set_auto_reconnect_enabled(true)
        .await
        .expect("manager accepts the settings snapshot");
    let created = manager
        .create(create_request())
        .await
        .expect("interactive SSH test session opens");

    wait_for_open_count(&factory, 2).await;
    wait_for_running_session(&manager, &created.session_id).await;
    tokio::time::sleep(Duration::from_secs(31)).await;

    let control = factory
        .latest_control
        .lock()
        .await
        .clone()
        .expect("the replacement transport has a control");
    control.retryable_disconnect.store(true, Ordering::Release);
    control.peer.lock().await.take();
    tokio::time::timeout(Duration::from_millis(1800), async {
        while factory.open_count.load(Ordering::Acquire) < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a separate disconnect starts again with the one-second backoff");
    wait_for_running_session(&manager, &created.session_id).await;

    manager
        .close_until(created.session_id, Instant::now() + Duration::from_secs(5))
        .await
        .expect("reconnected session closes cleanly");
}

#[tokio::test]
async fn same_host_multiple_sessions_pace_auto_reconnect_without_burst() {
    let factory = Arc::new(ReconnectingFactory::new(2));
    let manager = Arc::new(SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    ));
    manager
        .set_auto_reconnect_enabled(true)
        .await
        .expect("manager accepts the settings snapshot");

    let shared_host = HostId::new();
    let make_request = || CreateSessionRequest {
        target: SessionTarget::Ssh(SshSessionTarget {
            host_id: shared_host.clone(),
            working_directory: None,
            command: None,
        }),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        size: TerminalSize::new(80, 24, 0, 0).expect("valid test terminal size"),
        initial_palette: None,
    };

    let started = Instant::now();
    let first = manager
        .create(make_request())
        .await
        .expect("first session opens");
    let second = manager
        .create(make_request())
        .await
        .expect("second session opens");

    tokio::time::timeout(Duration::from_secs(6), async {
        while factory.open_count.load(Ordering::Acquire) < 4 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both sessions eventually recover");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(2800),
    );
    wait_for_running_session(&manager, &first.session_id).await;
    wait_for_running_session(&manager, &second.session_id).await;

    manager
        .close_all_until(Instant::now() + Duration::from_secs(5))
        .await
        .expect("all sessions close cleanly");
}
