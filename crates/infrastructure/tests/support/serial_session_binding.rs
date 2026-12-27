
use super::*;
use dustterm_application::sessions::{
    SerialDebugRegistry, SessionTransportFactory, SessionTransportOpenError,
};
use dustterm_domain::identity::SessionId;

struct SingleSerialFactory(Mutex<Option<SessionTransport>>);

#[async_trait::async_trait]
impl SessionTransportFactory for SingleSerialFactory {
    async fn open(
        &self,
        _: &dustterm_domain::sessions::SessionTarget,
        _: dustterm_domain::sessions::TerminalSize,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        self.0
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| AppError::conflict("Test text").into())
    }
}

#[tokio::test]
async fn manager_publishes_and_removes_serial_session_binding() {
    use dustterm_application::sessions::{CreateSessionRequest, SessionService};
    use dustterm_domain::{
        identity::{PaneId, TabId},
        sessions::{SerialSessionTarget, SessionOwner, SessionTarget, TerminalSize},
    };
    use dustterm_infrastructure::sessions::{SessionManager, SessionRuntimeConfig};
    let (transport, peer, registry, _) = mock_session(None, None);
    let manager = SessionManager::new(
        Arc::new(SingleSerialFactory(Mutex::new(Some(transport)))),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    );
    let session = manager
        .create(CreateSessionRequest {
            target: SessionTarget::Serial(SerialSessionTarget::new("virtual-device".into())),
            owner: SessionOwner::Ui {
                tab_id: TabId::new(),
                pane_id: PaneId::new(),
            },
            size: TerminalSize::new(80, 24, 0, 0).unwrap(),
            initial_palette: None,
        })
        .await
        .unwrap();
    let context = manager
        .terminal_command_context(session.session_id.clone())
        .await
        .unwrap();
    assert!(
        registry
            .for_session(&session.session_id, context.session_generation)
            .is_some()
    );
    manager
        .close(session.session_id.clone())
        .await
        .unwrap();
    assert!(
        registry
            .for_session(&session.session_id, context.session_generation)
            .is_none()
    );
    drop(peer);
}

#[tokio::test]
async fn session_binding_is_generation_exact_and_unbinds_on_close() {
    let registry = serial_source::SerialControlRegistry::default();
    let create = || {
        let (device, peer) = io::duplex(512);
        let transport = serial_source::make_serial_transport(
            MockSerial {
                stream: device,
                signals: Arc::new(Mutex::new(MockSignals::default())),
                gate: None,
                started: None,
            },
            128,
            "same-device".to_owned(),
            9_600,
            9_600,
            registry.clone(),
        );
        (transport, peer)
    };
    let session_id = SessionId::new();
    let (first, first_peer) = create();
    first.control.bind_session(&session_id, 3);
    let old = registry
        .for_session(&session_id, 3)
        .unwrap();
    assert!(registry.for_session(&session_id, 4).is_none());
    let (second, second_peer) = create();
    second.control.bind_session(&session_id, 4);
    assert!(registry.for_session(&session_id, 3).is_none());
    assert!(registry.for_session(&session_id, 4).is_some());
    first
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert!(old.snapshot().is_err());
    assert!(registry.for_session(&session_id, 4).is_some());
    second
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert!(registry.for_session(&session_id, 4).is_none());
    drop((first_peer, second_peer));
}
