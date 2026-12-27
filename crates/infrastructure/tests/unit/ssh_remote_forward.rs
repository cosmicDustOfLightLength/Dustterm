
use super::{
    ForwardRouter, effective_remote_forward_port, is_definitive_remote_forward_request_failure,
};
use dustterm_application::PublicErrorCode;
use tokio::sync::mpsc;

#[test]
fn fixed_port_accepts_empty_or_matching_server_reply() {
    assert_eq!(effective_remote_forward_port(22_222, 0).unwrap(), 22_222);
    assert_eq!(
        effective_remote_forward_port(22_222, 22_222).unwrap(),
        22_222
    );
}

#[test]
fn dynamic_port_requires_valid_server_assignment() {
    assert_eq!(effective_remote_forward_port(0, 31_111).unwrap(), 31_111);
    assert!(effective_remote_forward_port(0, 0).is_err());
    assert!(effective_remote_forward_port(0, 65_536).is_err());
}

#[test]
fn fixed_port_rejects_mismatching_server_assignment() {
    assert!(effective_remote_forward_port(22_222, 22_223).is_err());
}

#[test]
fn retired_fixed_port_blocks_pending_fallback_without_clearing_it() {
    let router = ForwardRouter::default();
    let (fixed_sender, _fixed_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    let (pending_sender, _pending_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register(22_222, fixed_sender).unwrap();
    router.register_pending(pending_sender).unwrap();

    router.remove_request(0);
    assert!(router.sender(22_222).is_some());
    assert!(router.sender(22_223).is_none());

    let (pending_sender, _pending_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register_pending(pending_sender).unwrap();

    router.retire(22_222).unwrap();
    assert!(router.sender(22_222).is_none());
    assert!(router.sender(22_223).is_some()); // Other unknown ports still cover dynamic promote race.
}

#[test]
fn unknown_fixed_request_stays_retired_until_cancel_ack() {
    let router = ForwardRouter::default();
    let (old_sender, _old_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register(22_222, old_sender).unwrap();

    router.retain_unknown_request(22_222);
    router.remove_request(22_222);
    assert!(router.sender(22_222).is_none());

    let (retry_sender, _retry_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    assert!(router.register(22_222, retry_sender).is_err());

    router.confirm_cancel(22_222);
    let (reused_sender, _reused_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register(22_222, reused_sender).unwrap();
    assert!(router.sender(22_222).is_some());
}

#[test]
fn unknown_dynamic_request_blocks_retry_until_peer_clear() {
    let router = ForwardRouter::default();
    let (exact_sender, _exact_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register(22_222, exact_sender).unwrap();
    let (pending_sender, _pending_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register_pending(pending_sender).unwrap();

    router.retain_unknown_request(0);
    router.remove_request(0);
    router.confirm_cancel(0);

    assert!(router.sender(22_222).is_some());
    assert!(router.sender(22_223).is_none());

    let (retry_sender, _retry_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    let error = router.register_pending(retry_sender).unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(
        error.public_message(),
        "The result of the earlier dynamic forward is unknown; close this connection, reconnect and try again"
    );

    let (promoted_sender, _promoted_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    let error = router.promote_pending(22_224, promoted_sender).unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(
        error.public_message(),
        "The result of the earlier dynamic forward is unknown; close this connection, reconnect and try again"
    );
    assert!(router.sender(22_222).is_some());
    assert!(router.sender(22_225).is_none());

    router.clear();
    let (new_pending_sender, _new_pending_receiver) =
        mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register_pending(new_pending_sender).unwrap();
    assert!(router.sender(22_225).is_some());
}

#[test]
fn only_unqueued_remote_forward_request_is_definitive() {
    assert!(!is_definitive_remote_forward_request_failure(
        &russh::Error::RequestDenied
    ));
    assert!(is_definitive_remote_forward_request_failure(
        &russh::Error::SendError
    ));
    assert!(!is_definitive_remote_forward_request_failure(
        &russh::Error::Disconnect
    ));
    assert!(!is_definitive_remote_forward_request_failure(
        &russh::Error::IO(std::io::Error::other("transport result is unknown"))
    ));
}

#[test]
fn retired_port_can_be_reused_after_confirmed_cancel() {
    let router = ForwardRouter::default();
    router.retire(22_222).unwrap();

    let (fixed_sender, _fixed_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    assert!(router.register(22_222, fixed_sender).is_err());

    let (pending_sender, _pending_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register_pending(pending_sender).unwrap();
    let (promoted_sender, _promoted_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    assert!(router.promote_pending(22_222, promoted_sender).is_err());
    assert!(router.sender(22_222).is_none());
    assert!(router.sender(22_223).is_none()); // A failed promotion consumes only its own pending slot.

    router.confirm_cancel(22_222);
    let (reused_sender, _reused_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register(22_222, reused_sender).unwrap();
    assert!(router.sender(22_222).is_some());
}

#[test]
fn retired_port_rejects_values_outside_tcp_port_domain() {
    let router = ForwardRouter::default();

    assert!(router.retire(0).is_err());
    assert!(router.retire(65_536).is_err());
    assert!(router.sender(0).is_none());
    assert!(router.sender(65_536).is_none());
}

#[test]
fn clearing_peer_router_releases_retired_ports() {
    let router = ForwardRouter::default();
    router.retire(22_222).unwrap();

    let (pending_sender, _pending_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register_pending(pending_sender).unwrap();
    assert!(router.sender(22_222).is_none());

    router.clear();
    let (reused_sender, _reused_receiver) = mpsc::channel::<russh::Channel<super::Msg>>(1);
    router.register(22_222, reused_sender).unwrap();
    assert!(router.sender(22_222).is_some());
    assert!(router.sender(22_223).is_none());
}
