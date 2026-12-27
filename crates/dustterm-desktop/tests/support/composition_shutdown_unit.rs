
use std::{
    collections::BTreeMap,
    ffi::OsString,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use dustterm_application::{
    AppResult,
    executor::ApplicationTaskExecutor,
    sessions::{
        CreateSessionRequest, SessionTransport, SessionTransportControl, SessionTransportFactory,
        SessionTransportOpenError,
    },
};
use dustterm_domain::sessions::{
    LocalSessionTarget, SessionExitStatus, SessionOwner, SessionTarget, TerminalSize,
};
use dustterm_infrastructure::sessions::{SessionManager, SessionRuntimeConfig};
use tokio::{
    runtime::Handle,
    sync::{Notify, oneshot},
    time::Instant,
};


struct TestSessionControl {
    session_close_signal: Arc<Notify>,
    _peer: Mutex<Option<tokio::io::DuplexStream>>,
}

impl SessionTransportControl for TestSessionControl {
    fn resize<'life0, 'async_trait>(
        &'life0 self,
        _size: TerminalSize,
    ) -> Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }

    fn close_until<'life0, 'async_trait>(
        &'life0 self,
        _deadline: Instant,
    ) -> Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self._peer.lock().expect("test peer mutex").take();
            self.session_close_signal.notify_one();
            Ok(())
        })
    }

    fn wait_exit<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<Box<dyn Future<Output = AppResult<SessionExitStatus>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async {
            Ok(SessionExitStatus {
                code: Some(0),
                signal: None,
                success: true,
            })
        })
    }
}

struct TestSessionFactory {
    control: Arc<TestSessionControl>,
}

impl SessionTransportFactory for TestSessionFactory {
    fn open<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _target: &'life1 SessionTarget,
        _size: TerminalSize,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<SessionTransport, SessionTransportOpenError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let (stream, peer) = tokio::io::duplex(1024);
            *self.control._peer.lock().expect("test peer mutex") = Some(peer);
            let (reader, writer) = tokio::io::split(stream);
            Ok(SessionTransport {
                reader: Box::pin(reader),
                writer: Box::pin(writer),
                control: Arc::clone(&self.control) as Arc<dyn SessionTransportControl>,
                shell_dialect: dustterm_domain::connections::RemoteShellDialect::Unknown,
                process_id: None,
                shell_integration_enabled: false,
                shell_editing_nonce: None,
            })
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn session_close_unblocks_tracked_task_during_shared_shutdown_join() {
    let executor = ApplicationTaskExecutor::new(Handle::current());
    let close_signal = Arc::new(Notify::new());
    let control = Arc::new(TestSessionControl {
        session_close_signal: Arc::clone(&close_signal),
        _peer: Mutex::new(None),
    });
    let sessions = SessionManager::new(
        Arc::new(TestSessionFactory {
            control: Arc::clone(&control),
        }),
        Handle::current(),
        SessionRuntimeConfig::default(),
    );
    sessions
        .create(CreateSessionRequest {
            target: SessionTarget::Local(LocalSessionTarget {
                program: OsString::from("test-shell"),
                args: Vec::new(),
                working_directory: None,
                environment: BTreeMap::new(),
            }),
            owner: SessionOwner::Service {
                name: "test".to_owned(),
            },
            size: TerminalSize::new(80, 24, 0, 0).expect("valid test grid"),
            initial_palette: None,
        })
        .await
        .expect("fake session should be registered");

    let (started_sender, started_receiver) = oneshot::channel();

    let task_executor = executor.clone();
    let tracked_task = tokio::spawn(async move {
        task_executor
            .run(move |_cancel| async move {
                let _ = started_sender.send(());
                close_signal.notified().await;
                Ok(())
            })
            .await
    });
    started_receiver
        .await
        .expect("tracked operation should start before shutdown");

    let deadline = Instant::now() + Duration::from_secs(2);
    let (executor_result, session_result) = tokio::join!(
        executor.shutdown_until(deadline),
        sessions.close_all_until(deadline),
    );

    assert!(
        executor_result.is_ok(),
        "session close must unblock task join"
    );
    assert!(session_result.is_ok());
    assert!(tracked_task.await.expect("task waiter should join").is_ok());
}

