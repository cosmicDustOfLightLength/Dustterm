
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use single_application::{
    PrimaryInstanceShutdownError, SecondaryInstanceSendError, SingleApplication,
};
use tokio::{
    runtime::Builder,
    time::{Instant, timeout},
};

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

fn unique_instance_id() -> String {
    let sequence = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
    format!("kerminal-listener-test-{}-{sequence}", std::process::id())
}

#[test]
fn shutdown_joins_listener_and_releases_socket() {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should build");
    let id = unique_instance_id();

    runtime.block_on(async {
        let mut primary = match SingleApplication::<String>::new(&id) {
            SingleApplication::PrimaryInstance(primary) => primary,
            SingleApplication::SecondaryInstance(_) => panic!("first instance must be primary"),
        };
        let shutdown = primary.shutdown_handle();

        let secondary = match SingleApplication::<String>::new(&id) {
            SingleApplication::SecondaryInstance(secondary) => secondary,
            SingleApplication::PrimaryInstance(_) => {
                panic!("live listener must reject a second primary")
            }
        };
        assert!(matches!(
            secondary.try_send_message("normal wire".to_owned()).await,
            Ok(())
        ));
        assert_eq!(
            timeout(Duration::from_secs(2), primary.recv())
                .await
                .expect("normal wire should be received"),
            Some("normal wire".to_owned())
        );

        assert!(matches!(
            secondary.try_send_message("x".repeat(128 * 1024)).await,
            Err(SecondaryInstanceSendError::Oversized)
        ));
        assert!(
            timeout(Duration::from_millis(50), primary.recv())
                .await
                .is_err()
        );

        shutdown
            .shutdown_until(Instant::now() + Duration::from_secs(2))
            .await
            .expect("listener task must stop before deadline");
        shutdown
            .shutdown_until(Instant::now() + Duration::from_secs(2))
            .await
            .expect("completed shutdown must be idempotent");

        match SingleApplication::<String>::new(&id) {
            SingleApplication::PrimaryInstance(primary) => {
                primary
                    .shutdown_handle()
                    .shutdown_until(Instant::now() + Duration::from_secs(2))
                    .await
                    .expect("reacquired listener must also be joined");
            }
            SingleApplication::SecondaryInstance(_) => {
                panic!("released socket must allow another primary instance")
            }
        }
    });
}

#[test]
fn timed_out_shutdown_keeps_owner_for_retry() {
    let expired_deadline = Instant::now() - Duration::from_secs(1);
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should build");
    let id = unique_instance_id();

    runtime.block_on(async {
        let primary = match SingleApplication::<String>::new(&id) {
            SingleApplication::PrimaryInstance(primary) => primary,
            SingleApplication::SecondaryInstance(_) => panic!("first instance must be primary"),
        };
        let shutdown = primary.shutdown_handle();
        let first_shutdown_result = shutdown.shutdown_until(expired_deadline).await;
        assert!(
            matches!(
                &first_shutdown_result,
                Err(PrimaryInstanceShutdownError::TimedOut)
            ),
            "first shutdown must retain a pending owner: {first_shutdown_result:?}"
        );
        assert!(
            matches!(
                SingleApplication::<String>::new(&id),
                SingleApplication::SecondaryInstance(_)
            ),
            "timed-out owner must retain the original listener before the runtime yields"
        );
        shutdown
            .shutdown_until(Instant::now() + Duration::from_secs(2))
            .await
            .expect("same owner should finish after its earlier timeout");
        drop(primary);

        match SingleApplication::<String>::new(&id) {
            SingleApplication::PrimaryInstance(primary) => {
                primary
                    .shutdown_handle()
                    .shutdown_until(Instant::now() + Duration::from_secs(2))
                    .await
                    .expect("reacquired listener must also be joined");
            }
            SingleApplication::SecondaryInstance(_) => {
                panic!("completed retry should release the socket")
            }
        }
    });
}

#[test]
fn secondary_reports_closed_primary_connection() {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should build");
    let id = unique_instance_id();

    runtime.block_on(async {
        let primary = match SingleApplication::<String>::new(&id) {
            SingleApplication::PrimaryInstance(primary) => primary,
            SingleApplication::SecondaryInstance(_) => panic!("first instance must be primary"),
        };
        let shutdown = primary.shutdown_handle();
        let secondary = match SingleApplication::<String>::new(&id) {
            SingleApplication::SecondaryInstance(secondary) => secondary,
            SingleApplication::PrimaryInstance(_) => {
                panic!("live listener must reject a second primary")
            }
        };
        shutdown
            .shutdown_until(Instant::now() + Duration::from_secs(2))
            .await
            .expect("primary listener should be released");
        drop(primary);

        assert!(matches!(
            secondary.try_send_message("focus".to_owned()).await,
            Err(SecondaryInstanceSendError::Connect(_))
        ));
    });
}

#[test]
fn shutdown_error_has_stable_safe_display() {
    assert_eq!(
        PrimaryInstanceShutdownError::TimedOut.to_string(),
        "timed out waiting for the single-instance listener to stop"
    );
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
#[test]
fn reclaims_stale_unix_socket_after_unclean_exit() {
    use std::os::unix::net::UnixListener;

    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime should build");
    let id = unique_instance_id();
    let stale_socket_path = std::path::PathBuf::from("/tmp").join(&id);
    let _ = std::fs::remove_file(&stale_socket_path);

    let leaked_listener =
        UnixListener::bind(&stale_socket_path).expect("stale socket fixture should bind");
    drop(leaked_listener);
    assert!(
        stale_socket_path.exists(),
        "stale socket file should remain on disk before recovery"
    );

    runtime.block_on(async {
        let mut primary = match SingleApplication::<String>::new(&id) {
            SingleApplication::PrimaryInstance(primary) => primary,
            SingleApplication::SecondaryInstance(_) => {
                panic!("stale unowned Unix socket must be reclaimed as primary")
            }
        };
        let secondary = match SingleApplication::<String>::new(&id) {
            SingleApplication::SecondaryInstance(secondary) => secondary,
            SingleApplication::PrimaryInstance(_) => {
                panic!("live reclaimed primary must reject a second primary")
            }
        };
        secondary
            .try_send_message("recovered".to_owned())
            .await
            .expect("secondary must connect to reclaimed primary");
        assert_eq!(
            timeout(Duration::from_secs(2), primary.recv())
                .await
                .expect("primary should receive activation"),
            Some("recovered".to_owned())
        );

        primary
            .shutdown_handle()
            .shutdown_until(Instant::now() + Duration::from_secs(2))
            .await
            .expect("reclaimed primary should shut down cleanly");
    });
    let _ = std::fs::remove_file(std::path::PathBuf::from("/tmp").join(format!("{id}.lock")));
}
