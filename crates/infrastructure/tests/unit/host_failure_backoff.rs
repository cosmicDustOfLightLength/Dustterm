
use super::*;

#[tokio::test]
async fn host_failure_backoff_escalates_across_expired_windows() {
    let backoff = HostFailureBackoff::new(
        8,
        Duration::from_millis(30),
        Duration::from_millis(200),
        Duration::from_millis(200),
    );
    backoff.mark_failure("host-a", false).await;
    assert!(backoff.is_backing_off("host-a").await);

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        !backoff.is_backing_off("host-a").await,
    );

    backoff.mark_failure("host-a", false).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        backoff.is_backing_off("host-a").await,
    );

    backoff.clear("host-a").await;
    assert!(!backoff.is_backing_off("host-a").await);
}
