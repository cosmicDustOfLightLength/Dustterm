
use super::{
    CancellablePeerStream, is_confirmed_remote_transport_end, is_expected_local_disconnect,
    local_ssh_transport_cancelled_error, session_cleanup_result,
};
use dustterm_application::{AppError, PublicErrorCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

#[test]
fn expected_disconnect_requires_local_request_and_exact_sentinel() {
    assert!(is_expected_local_disconnect(
        true,
        false,
        &russh::Error::Disconnect
    ));
    assert!(!is_expected_local_disconnect(
        false,
        true,
        &russh::Error::Disconnect
    ));
    assert!(!is_expected_local_disconnect(
        true,
        true,
        &russh::Error::RequestDenied
    ));
    assert!(!is_expected_local_disconnect(
        true,
        true,
        &russh::Error::SendError
    ));
}

#[test]
fn expected_transport_cancel_requires_owned_source_and_cancelled_session() {
    let owned = russh::Error::IO(local_ssh_transport_cancelled_error());
    assert!(is_expected_local_disconnect(false, true, &owned));
    assert!(!is_expected_local_disconnect(false, false, &owned));
    let unrelated = russh::Error::IO(std::io::Error::new(
        std::io::ErrorKind::ConnectionAborted,
        "SSH transport was cancelled locally",
    ));
    assert!(!is_expected_local_disconnect(true, true, &unrelated));
    let reset = russh::Error::IO(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
    assert!(!is_expected_local_disconnect(true, true, &reset));
}

#[test]
fn remote_transport_end_classification_is_narrow() {
    for kind in [
        std::io::ErrorKind::BrokenPipe,
        std::io::ErrorKind::ConnectionAborted,
        std::io::ErrorKind::ConnectionReset,
        std::io::ErrorKind::UnexpectedEof,
    ] {
        assert!(is_confirmed_remote_transport_end(&russh::Error::IO(
            std::io::Error::from(kind)
        )));
    }
    assert!(is_confirmed_remote_transport_end(&russh::Error::Disconnect));
    assert!(!is_confirmed_remote_transport_end(&russh::Error::IO(
        std::io::Error::other("ordinary writer failure")
    )));
    assert!(!is_confirmed_remote_transport_end(&russh::Error::IO(
        local_ssh_transport_cancelled_error()
    )));
    assert!(!is_confirmed_remote_transport_end(
        &russh::Error::RequestDenied
    ));
}

#[tokio::test]
async fn cancelled_peer_stream_preserves_owned_source_in_every_io_operation() {
    let (socket, _peer) = tokio::io::duplex(32);
    let cancellation = CancellationToken::new();
    let mut stream = CancellablePeerStream::new(Box::new(socket), cancellation.clone());
    cancellation.cancel();
    let mut byte = [0_u8];
    let errors = [
        stream.read(&mut byte).await.expect_err("cancelled read"),
        stream.write(b"input").await.expect_err("cancelled write"),
        stream.flush().await.expect_err("cancelled flush"),
        stream.shutdown().await.expect_err("cancelled shutdown"),
    ];
    for error in errors {
        assert!(is_expected_local_disconnect(
            false,
            true,
            &russh::Error::IO(error)
        ));
    }
}

#[test]
fn joined_session_errors_do_not_remain_pending_cleanup_resources() {
    let request_error = AppError::infrastructure("SSH session disconnect request failed");
    for exit in [
        Ok(()),
        Err(russh::Error::Disconnect),
        Err(russh::Error::SendError),
        Err(russh::Error::RequestDenied),
        Err(russh::Error::IO(std::io::Error::other("writer stopped"))),
    ] {
        let result = session_cleanup_result(Some(exit), true, false, Some(request_error.clone()));
        assert!(
            result.is_ok(),
            "a completed Handle Future leaves no transport resource to retry"
        );
    }
}

#[test]
fn unjoined_session_keeps_the_residual_cleanup_error() {
    let request_error = AppError::infrastructure("SSH session disconnect request failed");
    let error = session_cleanup_result(None, true, false, Some(request_error))
        .expect_err("an unjoined handle still owns the transport task");
    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);

    let timeout = session_cleanup_result(None, false, true, None)
        .expect_err("an unjoined handle without a prior error must time out");
    assert_eq!(timeout.public_code(), PublicErrorCode::Timeout);
}
