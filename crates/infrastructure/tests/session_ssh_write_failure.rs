
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use dustterm_application::sessions::{
    CreateSessionRequest, SessionService, SessionTransport, SessionTransportControl,
    SessionTransportFactory,
};
use dustterm_application::{AppError, AppResult};
use dustterm_domain::identity::{HostId, PaneId, TabId};
use dustterm_domain::sessions::{
    SessionExitStatus, SessionLifecycle, SessionOwner, SessionTarget, SshSessionTarget,
    TerminalSize,
};
use dustterm_infrastructure::sessions::{SessionManager, SessionRuntimeConfig};
use tokio::io::{AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

struct Factory {
    opens: AtomicUsize,
    opened: Arc<Notify>,
    exit_observed: Arc<AtomicUsize>,
    exit_notified: Arc<Notify>,
    first_peer: Mutex<Option<DuplexStream>>,
    replacement_peer: Mutex<Option<DuplexStream>>,
    first_write_failed: Arc<Notify>,
}

impl Default for Factory {
    fn default() -> Self {
        Self {
            opens: AtomicUsize::new(0),
            opened: Arc::new(Notify::new()),
            exit_observed: Arc::new(AtomicUsize::new(0)),
            exit_notified: Arc::new(Notify::new()),
            first_peer: Mutex::new(None),
            replacement_peer: Mutex::new(None),
            first_write_failed: Arc::new(Notify::new()),
        }
    }
}

struct FailingWriter {
    failed: Arc<Notify>,
    shutdown_attempted: bool,
}

impl AsyncWrite for FailingWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        _bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.failed.notify_one();
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "ssh channel closed",
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        if std::mem::replace(&mut self.shutdown_attempted, true) {
            return Poll::Ready(Ok(()));
        }
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "ssh channel closed",
        )))
    }
}

#[async_trait]
impl SessionTransportFactory for Factory {
    async fn open(
        &self,
        _target: &SessionTarget,
        _size: TerminalSize,
        cancellation: CancellationToken,
    ) -> Result<SessionTransport, dustterm_application::sessions::SessionTransportOpenError> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("test open cancelled").into());
        }
        let open_number = self.opens.fetch_add(1, Ordering::AcqRel) + 1;
        self.opened.notify_waiters();
        let (reader, peer) = tokio::io::duplex(4096);
        if open_number == 1 {
            *self.first_peer.lock().await = Some(peer);
            Ok(SessionTransport::new(
                reader,
                FailingWriter {
                    failed: Arc::clone(&self.first_write_failed),
                    shutdown_attempted: false,
                },
                FirstControl {
                    exit_observed: Arc::clone(&self.exit_observed),
                    exit_notified: Arc::clone(&self.exit_notified),
                },
            ))
        } else {
            *self.replacement_peer.lock().await = Some(peer);
            Ok(SessionTransport::new(
                reader,
                tokio::io::sink(),
                StableControl,
            ))
        }
    }
}

struct FirstControl {
    exit_observed: Arc<AtomicUsize>,
    exit_notified: Arc<Notify>,
}

#[async_trait]
impl SessionTransportControl for FirstControl {
    async fn resize(&self, _size: TerminalSize) -> AppResult<()> {
        Ok(())
    }

    async fn close_until(&self, _deadline: Instant) -> AppResult<()> {
        Ok(())
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        self.exit_observed.fetch_add(1, Ordering::AcqRel);
        self.exit_notified.notify_waiters();
        Err(AppError::retryable_remote_disconnect(io::Error::other(
            "test remote channel closed",
        )))
    }
}

struct StableControl;

#[async_trait]
impl SessionTransportControl for StableControl {
    async fn resize(&self, _size: TerminalSize) -> AppResult<()> {
        Ok(())
    }

    async fn close_until(&self, _deadline: Instant) -> AppResult<()> {
        Ok(())
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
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

async fn wait_for_open_count(factory: &Factory, expected: usize) {
    let opened = factory.opened.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while factory.opens.load(Ordering::Acquire) < expected {
            opened.notified().await;
        }
    })
    .await
    .expect("provider reaches expected open count");
}

#[tokio::test]
async fn ssh_parser_write_failure_preserves_typed_disconnect_and_reconnects() {
    let factory = Arc::new(Factory::default());
    let manager = Arc::new(SessionManager::new(
        factory.clone(),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    ));
    SessionService::set_auto_reconnect_enabled(&*manager, true)
        .await
        .expect("manager accepts the settings snapshot");
    let created = manager
        .create(create_request())
        .await
        .expect("interactive SSH test session opens");

    let mut peer = factory.first_peer.lock().await.take().expect("first peer");
    peer.write_all(b"\x1b[6n").await.expect("cpr query");
    tokio::time::timeout(
        Duration::from_secs(2),
        factory.first_write_failed.notified(),
    )
    .await
    .expect("parser response write is attempted");

    drop(peer);
    let exit_notified = factory.exit_notified.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let notified = exit_notified.notified();
            tokio::pin!(notified);
            if factory.exit_observed.load(Ordering::Acquire) > 0 {
                break;
            }
            tokio::time::timeout(Duration::from_secs(1), &mut notified)
                .await
                .expect("wait_exit notification");
        }
    })
    .await
    .expect("reader confirms exit through wait_exit");
    wait_for_open_count(&factory, 2).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let sessions = manager
                .list(Default::default())
                .await
                .expect("session list");
            if sessions.iter().any(|session| {
                session.session_id == created.session_id
                    && session.lifecycle == SessionLifecycle::Running
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("replacement transport becomes running");

    let sessions = manager
        .list(Default::default())
        .await
        .expect("session list");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, created.session_id);
    assert_eq!(sessions[0].lifecycle, SessionLifecycle::Running);
    drop(factory.replacement_peer.lock().await.take());
    manager.close(created.session_id).await.expect("close");
}

#[tokio::test]
async fn ssh_parser_write_failure_without_eof_does_not_reconnect() {
    let factory = Arc::new(Factory::default());
    let config = SessionRuntimeConfig {
        close_wait: Duration::from_millis(150),
        ..SessionRuntimeConfig::default()
    };
    let manager = SessionManager::new(factory.clone(), tokio::runtime::Handle::current(), config);
    SessionService::set_auto_reconnect_enabled(&manager, true)
        .await
        .expect("enable reconnect");
    let created = manager.create(create_request()).await.expect("open");
    let mut peer = factory.first_peer.lock().await.take().expect("first peer");
    peer.write_all(b"\x1b[6n").await.expect("cpr query");
    tokio::time::timeout(
        Duration::from_secs(2),
        factory.first_write_failed.notified(),
    )
    .await
    .expect("parser response write is attempted");

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let sessions = manager
                .list(Default::default())
                .await
                .expect("session list");
            if sessions[0].lifecycle == SessionLifecycle::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("unconfirmed failure closes the reader within the budget");
    assert_eq!(factory.exit_observed.load(Ordering::Acquire), 0);
    assert_eq!(factory.opens.load(Ordering::Acquire), 1);
    drop(peer);
    assert!(manager.close(created.session_id.clone()).await.is_err());
    manager
        .close(created.session_id)
        .await
        .expect("retry close");
}
