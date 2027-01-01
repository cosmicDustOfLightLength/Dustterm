
use std::{path::PathBuf, time::Duration};

use dustterm_domain::{
    files::{
        ConflictPolicy, FileEndpoint, TransferCommitSummary, TransferKind, TransferRequest,
        TransferStatus, TransferSummary,
    },
    identity::{HostId, TransferId},
};

use super::{notification_for, sftp_host_ids};

fn summary(
    status: TransferStatus,
    source: FileEndpoint,
    destination: FileEndpoint,
) -> TransferSummary {
    TransferSummary {
        id: TransferId::new(),
        request: TransferRequest {
            source,
            destination,
            kind: TransferKind::File,
            conflict_policy: ConflictPolicy::Overwrite,
            idle_timeout_seconds: None,
        },
        status,
        phase: None,
        bytes_transferred: 0,
        total_bytes: None,
        speed_bytes_per_second: 0,
        last_progress_at: None,
        effective_idle_timeout_seconds: None,
        retryable: false,
        resumable: false,
        failure_kind: None,
        safe_error: None,
        actual_destination: None,
        automatic_recovery_used: false,
        retry_successor: None,
        commit_summary: TransferCommitSummary::empty(),
        partial_commit: false,
        cleanup_pending: false,
        skipped: Default::default(),
    }
}

#[test]
fn recognizes_only_remote_file_transfers_for_sftp_notifications() {
    let host_id = HostId::parse("saved-host").expect("valid host identifier");
    let remote =
        FileEndpoint::remote(host_id.clone(), "/data/report.txt").expect("valid remote path");
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work\\report.txt"),
    };
    let sftp = summary(TransferStatus::Succeeded, local.clone(), remote);
    assert_eq!(sftp_host_ids(&sftp), Some(vec![host_id]));

    let container = FileEndpoint::Container {
        host_id: None,
        runtime: dustterm_domain::files::ContainerRuntime::Docker,
        container_id: "container-1".to_owned(),
        path: dustterm_domain::files::RemotePath::parse("/tmp/report.txt")
            .expect("valid container path"),
    };
    assert!(sftp_host_ids(&summary(TransferStatus::Failed, local.clone(), container)).is_none());
    assert!(sftp_host_ids(&summary(TransferStatus::Succeeded, local.clone(), local)).is_none());
}

#[test]
fn maps_only_supported_final_outcomes() {
    let host_id = HostId::parse("saved-host").expect("valid host identifier");
    let remote = FileEndpoint::remote(host_id, "/data/report.txt").expect("valid remote path");
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work\\report.txt"),
    };
    let duration = Duration::from_secs(20);
    let success = summary(TransferStatus::Succeeded, local.clone(), remote.clone());
    let failure = summary(TransferStatus::Failed, local.clone(), remote.clone());
    let cancelled = summary(TransferStatus::Cancelled, local, remote);

    let success_event = notification_for(&success, duration, Some("Build host".to_owned()))
        .expect("successful SFTP transfer notification");
    assert!(matches!(
        success_event,
        dustterm_application::platform::DesktopNotificationEvent::SftpBatchCompleted {
            total_count: 1,
            succeeded_count: Some(1),
            failed_count: Some(0),
            duration: event_duration,
            ..
        } if event_duration == duration
    ));

    let failure_event = notification_for(&failure, Duration::ZERO, None)
        .expect("failed SFTP transfer notification");
    assert!(matches!(
        failure_event,
        dustterm_application::platform::DesktopNotificationEvent::SftpTransferFailed {
            failed_count: 1,
            ..
        }
    ));
    assert!(notification_for(&cancelled, Duration::ZERO, None).is_none());
}
