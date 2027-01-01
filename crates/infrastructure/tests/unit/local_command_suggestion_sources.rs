
use std::{path::Path, process::Command};

use dustterm_application::AppError;
use dustterm_domain::commands::{
    CommandHistoryTarget, CommandSuggestionRequest, SuggestionProviderKind, SuggestionQueryMode,
};
use tokio_util::sync::CancellationToken;

use super::git_suggestions;
#[cfg(windows)]
use super::{is_network_or_device_path, resolve_directory};
#[cfg(windows)]
use std::os::windows::process::CommandExt;

fn run_git(cwd: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join(".missing-global-config"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_TEMPLATE_DIR")
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = command
        .output()
        .expect("Git is required for the local ref test");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn initialize_repository(cwd: &Path) {
    std::fs::create_dir_all(cwd).expect("create isolated Git repository");
    run_git(cwd, &["init", "--quiet"]);
    run_git(
        cwd,
        &[
            "-c",
            "user.name=Dustterm Test",
            "-c",
            "user.email=dustterm@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=.dustterm-no-hooks",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
}

fn git_request(cwd: Option<&Path>) -> CommandSuggestionRequest {
    let input = "git checkout feature-";
    CommandSuggestionRequest {
        input: input.to_owned(),
        cursor: input.chars().count(),
        target: CommandHistoryTarget::Local,
        session_id: Some("session-test".to_owned()),
        pane_id: None,
        profile_id: None,
        remote_host_id: None,
        cwd: cwd.map(|path| path.to_string_lossy().into_owned()),
        shell: Some("powershell".to_owned()),
        providers: Some(vec![SuggestionProviderKind::Git]),
        limit: Some(20),
        mode: SuggestionQueryMode::Inline,
        generation: Some(1),
        context_key: None,
    }
}

async fn suggested_refs(cwd: &Path) -> Vec<String> {
    git_suggestions(&git_request(Some(cwd)), CancellationToken::new())
        .await
        .expect("read local Git refs")
        .into_iter()
        .map(|candidate| {
            assert_eq!(candidate.replacement_text, candidate.display_text);
            candidate.display_text
        })
        .collect()
}

#[cfg(windows)]
#[test]
fn windows_network_and_device_prefixes_are_rejected_without_io() {
    for path in [
        r"\\server\share\folder\",
        "//server/share/folder/",
        r"/\server\share\folder\",
        r"\/server/share/folder/",
        r"\\?\UNC\server\share\folder\",
        r"\\.\pipe\example\",
        "//./pipe/example/",
        r"\\?\C:\folder\",
    ] {
        assert!(is_network_or_device_path(Path::new(path)), "{path}");
        assert_eq!(resolve_directory(path, Some(r"C:\local")), None, "{path}");
    }
    for path in [r"C:\local\folder\", "C:/local/folder/"] {
        assert!(!is_network_or_device_path(Path::new(path)), "{path}");
        assert_eq!(
            resolve_directory(path, None).as_deref(),
            Some(Path::new(path)),
            "{path}"
        );
    }
}

#[tokio::test]
async fn local_git_refs_follow_repository_changes_and_current_directory() {
    let fixture = tempfile::tempdir().expect("create isolated Git fixture");
    let first = fixture.path().join("first");
    let second = fixture.path().join("second");
    initialize_repository(&first);
    initialize_repository(&second);
    run_git(&first, &["branch", "feature-initial"]);
    run_git(&first, &["tag", "feature-tag-initial"]);
    run_git(&second, &["branch", "feature-second"]);
    run_git(&second, &["tag", "feature-tag-second"]);

    assert_eq!(
        suggested_refs(&first).await,
        ["feature-initial", "feature-tag-initial"]
    );
    assert_eq!(
        suggested_refs(&second).await,
        ["feature-second", "feature-tag-second"]
    );

    run_git(&first, &["branch", "-D", "feature-initial"]);
    run_git(&first, &["tag", "-d", "feature-tag-initial"]);
    run_git(&first, &["branch", "feature-updated"]);
    run_git(&first, &["tag", "feature-tag-updated"]);
    assert_eq!(
        suggested_refs(&first).await,
        ["feature-tag-updated", "feature-updated"]
    );
    assert_eq!(
        suggested_refs(&second).await,
        ["feature-second", "feature-tag-second"]
    );
}

#[tokio::test]
async fn cancelled_local_git_request_stops_before_repository_lookup() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(matches!(
        git_suggestions(&git_request(None), cancellation).await,
        Err(AppError::Cancelled { .. })
    ));
}
