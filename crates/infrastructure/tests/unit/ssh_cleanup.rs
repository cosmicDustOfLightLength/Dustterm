
use super::{
    ConnectTask, MAX_ROUTE_OWNERS, PendingHandshakeCleanup, PendingRusshCleanup, RusshHandler,
};
use dustterm_application::{AppError, PublicErrorCode};
use dustterm_domain::connections::HostEndpoint;
use russh::client::Handle;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[test]
fn route_admission_is_bounded_and_released_after_route_completion() {
    let cleanup = PendingRusshCleanup::new();
    let mut reservations = (0..MAX_ROUTE_OWNERS)
        .map(|_| cleanup.reserve().expect("budget has one free slot"))
        .collect::<Vec<_>>();

    assert_eq!(cleanup.status(true).reserved_route_owners, MAX_ROUTE_OWNERS);
    assert!(cleanup.reserve().is_err());

    let completed_route = reservations.pop().expect("one reservation exists");
    completed_route.finish_route();
    assert_eq!(
        cleanup.status(true).reserved_route_owners,
        MAX_ROUTE_OWNERS - 1
    );
    assert!(cleanup.reserve().is_ok());

    drop(reservations);
    assert_eq!(cleanup.status(true).reserved_route_owners, 0);
}

#[test]
fn pending_cleanup_keeps_admission_until_join_acknowledgement() {
    let cleanup = PendingRusshCleanup::new();
    let reservations = (0..(MAX_ROUTE_OWNERS - 1))
        .map(|_| cleanup.reserve().expect("route budget remains available"))
        .collect::<Vec<_>>();
    let reservation = cleanup.reserve().expect("one route slot is available");
    reservation.add_pending_cleanup();
    reservation.finish_route();

    assert_eq!(cleanup.status(true).reserved_route_owners, MAX_ROUTE_OWNERS);
    assert!(cleanup.reserve().is_err());

    reservation.complete_pending_cleanup();
    assert_eq!(
        cleanup.status(true).reserved_route_owners,
        MAX_ROUTE_OWNERS - 1
    );
    assert!(cleanup.reserve().is_ok());
    drop(reservations);
    assert_eq!(cleanup.status(true).reserved_route_owners, 0);
}

#[tokio::test]
async fn handler_decision_error_takes_precedence_over_kex_failure() {
    let cleanup = PendingRusshCleanup::new();
    let reservation = cleanup.reserve().expect("route budget has a free slot");
    let endpoint = HostEndpoint {
        host: "example.test".to_owned(),
        port: 22,
        username: "test".to_owned(),
    };
    let task: ConnectTask =
        tokio::spawn(async { Err::<Handle<RusshHandler>, russh::Error>(russh::Error::Kex) });
    let handshake = PendingHandshakeCleanup::new(
        reservation,
        endpoint,
        Arc::new(StdMutex::new(Some(AppError::invalid(
            "test host key serialization failure",
        )))),
        CancellationToken::new(),
        task,
    );

    let error = handshake.map_connect_error(russh::Error::Kex);

    assert_eq!(error.public_code(), PublicErrorCode::Invalid);
}

#[tokio::test]
async fn completed_failed_handshake_does_not_remain_pending_cleanup() {
    let cleanup = PendingRusshCleanup::new();
    let reservation = cleanup.reserve().expect("route budget has a free slot");
    let endpoint = HostEndpoint {
        host: "example.test".to_owned(),
        port: 22,
        username: "test".to_owned(),
    };
    let task: ConnectTask =
        tokio::spawn(async { Err::<Handle<RusshHandler>, russh::Error>(russh::Error::Kex) });
    let handshake = PendingHandshakeCleanup::new(
        Arc::clone(&reservation),
        endpoint,
        Arc::new(StdMutex::new(None)),
        CancellationToken::new(),
        task,
    );
    cleanup.retain_handshake(handshake);
    reservation.finish_route();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    cleanup
        .drain_until(deadline)
        .await
        .expect("a completed handshake task leaves no session to clean");

    let status = cleanup.status(false);
    assert_eq!(status.pending_handshakes, 0);
    assert_eq!(status.pending_sessions, 0);
    assert_eq!(status.reserved_route_owners, 0);
}

#[tokio::test]
async fn completed_handshake_is_pruned_even_after_the_deadline() {
    let cleanup = PendingRusshCleanup::new();
    let reservation = cleanup.reserve().expect("route budget has a free slot");
    let handshake = PendingHandshakeCleanup::new(
        Arc::clone(&reservation),
        HostEndpoint {
            host: "example.test".to_owned(),
            port: 22,
            username: "test".to_owned(),
        },
        Arc::new(StdMutex::new(None)),
        CancellationToken::new(),
        tokio::spawn(async { Err(russh::Error::Kex) }),
    );
    cleanup.retain_handshake(Arc::clone(&handshake));
    reservation.finish_route();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    assert!(handshake.session_until(deadline).await.is_err());
    assert!(handshake.is_complete());

    cleanup
        .drain_until(tokio::time::Instant::now())
        .await
        .expect("pruning completed state does not need an I/O budget");
    assert_eq!(cleanup.status(false).pending_handshakes, 0);
}

#[tokio::test]
async fn running_handshake_remains_pending_after_drain_deadline() {
    let cleanup = PendingRusshCleanup::new();
    let reservation = cleanup.reserve().expect("route budget has a free slot");
    let endpoint = HostEndpoint {
        host: "example.test".to_owned(),
        port: 22,
        username: "test".to_owned(),
    };
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let task: ConnectTask = tokio::spawn(async move {
        let _ = released.await;
        Err::<Handle<RusshHandler>, russh::Error>(russh::Error::Kex)
    });
    let handshake = PendingHandshakeCleanup::new(
        Arc::clone(&reservation),
        endpoint,
        Arc::new(StdMutex::new(None)),
        CancellationToken::new(),
        task,
    );
    cleanup.retain_handshake(handshake);
    reservation.finish_route();

    let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
    let error = cleanup
        .drain_until(deadline)
        .await
        .expect_err("a handshake task that cannot join is still a pending owner");
    assert_eq!(error.public_code(), PublicErrorCode::Timeout);
    assert_eq!(cleanup.status(false).pending_handshakes, 1);

    let _ = release.send(());
}
