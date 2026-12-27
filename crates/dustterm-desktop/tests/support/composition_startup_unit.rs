use std::time::Duration;

use dustterm_application::{AppError, PublicErrorCode};
use tokio::{runtime::Handle, time::Instant};
use tokio_util::sync::CancellationToken;

use super::{DesktopComposition, available_file_clipboard};

#[test]
fn optional_platform_failures_have_no_shutdown_owner() {
    assert!(
        available_file_clipboard(Err(AppError::unsupported("isolated clipboard fixture")))
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_composition_survives_session_log_path_obstructions() {
    for obstruct_sessions_directory in [false, true] {
        let fixture = tempfile::tempdir().expect("isolated desktop log fixture");
        if obstruct_sessions_directory {
            std::fs::create_dir(fixture.path().join("logs")).expect("create logs directory");
            std::fs::write(fixture.path().join("logs/sessions"), b"not a directory")
                .expect("obstruct sessions directory");
        } else {
            std::fs::write(fixture.path().join("logs"), b"not a directory")
                .expect("obstruct logs directory");
        }

        let mut composition = DesktopComposition::build(Handle::current(), fixture.path())
            .await
            .expect("desktop composition must survive optional log storage failure");
        let sessions = composition
            .app_services
            .sessions
            .list(Default::default())
            .await
            .expect("core terminal registry remains usable");
        assert!(sessions.is_empty());

        let log_service = composition
            .app_services
            .session_logs
            .clone()
            .expect("recording facade remains wired");
        let error = log_service
            .list_records(CancellationToken::new())
            .await
            .expect_err("unavailable recording must not look like an empty directory");
        assert_eq!(error.public_code(), PublicErrorCode::Unsupported);

        composition
            .shutdown_until(Instant::now() + Duration::from_secs(30))
            .await
            .expect("desktop composition shuts down after local log degradation");
    }
}

