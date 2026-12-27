
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dustterm_application::configuration_changes::{
    ConfigurationChangeMessage, ConfigurationChangeService, ConfigurationChangeSubscription,
};
use dustterm_application::preferences::ConfigurationRepository;
use dustterm_domain::preferences::{ConfigDocumentPath, ConfigurationMode};
use dustterm_infrastructure::configuration::ConfigurationStore;
use dustterm_infrastructure::configuration_changes::ConfigurationChangeWatcher;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct TemporaryConfigRoot(PathBuf);

impl TemporaryConfigRoot {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("dustterm-watch-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for TemporaryConfigRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const MODE_WAIT_WINDOW: Duration = Duration::from_secs(5);
const MODE_WAIT_DEADLINE: Duration = Duration::from_secs(30);

async fn try_wait_for_mode(
    subscription: &mut ConfigurationChangeSubscription,
    expected: ConfigurationMode,
    window: Duration,
    observed: &mut Vec<ConfigurationMode>,
) -> Result<(), tokio::time::error::Elapsed> {
    let cancellation = CancellationToken::new();
    tokio::time::timeout(window, async {
        loop {
            match subscription.recv(cancellation.clone()).await {
                ConfigurationChangeMessage::Changed(event) => {
                    observed.push(event.recovery_state.mode);
                    if event.recovery_state.mode == expected {
                        return;
                    }
                }
                ConfigurationChangeMessage::RescanRequired => {}
                ConfigurationChangeMessage::Cancelled => panic!("Test cancelled token"),
                ConfigurationChangeMessage::Closed => panic!("Test text"),
            }
        }
    })
    .await
}

async fn wait_for_mode_retrying(
    subscription: &mut ConfigurationChangeSubscription,
    expected: ConfigurationMode,
    deadline: Instant,
    configuration: &ConfigurationStore,
    settings_path: &Path,
    retrigger: impl Fn(),
) {
    let mut observed = Vec::new();
    let mut rewrites = 0usize;
    loop {
        match try_wait_for_mode(subscription, expected, MODE_WAIT_WINDOW, &mut observed).await {
            Ok(()) => return,
            Err(_) if Instant::now() < deadline => {
                rewrites += 1;
                retrigger();
            }
            Err(error) => {
                let recovery = configuration.recovery_state();
                let settings = fs::metadata(settings_path).ok();
                eprintln!(
                    "configuration watcher timed out: expected={expected:?}, current_mode={:?}, \
                     changed_events={}, changed_modes={observed:?}, rewrites={rewrites}, \
                     settings_path={}, settings_exists={}, settings_bytes={:?}, error={error}",
                    recovery.mode,
                    observed.len(),
                    settings_path.display(),
                    settings.is_some(),
                    settings.map(|metadata| metadata.len()),
                );
                panic!("Test text {error}");
            }
        }
    }
}

#[tokio::test]
async fn external_invalid_configuration_enters_and_leaves_recovery_mode() {
    let temp = TemporaryConfigRoot::new();
    let configuration = ConfigurationStore::initialize(&temp.0).unwrap();
    let service = ConfigurationChangeService::new(Arc::new(configuration.clone()));
    let mut changes = service.subscribe();
    let mut watcher =
        ConfigurationChangeWatcher::start(configuration.clone()).unwrap();

    let settings_path = temp.0.join("settings.toml");
    let corrupt = "schema_version = [\n";
    fs::write(&settings_path, corrupt).unwrap();
    wait_for_mode_retrying(
        &mut changes,
        ConfigurationMode::ReadOnlyRecovery,
        Instant::now() + MODE_WAIT_DEADLINE,
        &configuration,
        &settings_path,
        || fs::write(&settings_path, corrupt).unwrap(),
    )
    .await;
    let blocked = configuration
        .write(
            ConfigDocumentPath::Settings,
            "schema_version = 1\n".to_owned(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(blocked.public_code().as_str(), "configuration_corrupt");

    let repaired = "schema_version = 1\n";
    fs::write(&settings_path, repaired).unwrap();
    wait_for_mode_retrying(
        &mut changes,
        ConfigurationMode::ReadWrite,
        Instant::now() + MODE_WAIT_DEADLINE,
        &configuration,
        &settings_path,
        || fs::write(&settings_path, repaired).unwrap(),
    )
    .await;
    let current = configuration
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap();
    configuration
        .write(
            ConfigDocumentPath::Settings,
            "schema_version = 1\n".to_owned(),
            Some(current.revision),
        )
        .await
        .unwrap();

    watcher
        .shutdown_until(Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn snippet_read_access_does_not_loop_but_external_write_still_notifies() {
    let temp = TemporaryConfigRoot::new();
    let snippets = temp.0.join("snippets");
    fs::create_dir_all(&snippets).unwrap();
    let snippet_path = snippets.join("watcher-loop.toml");
    let original = "schema_version = 1\nid = \"watcher-loop\"\ntitle = \"Watcher loop\"\ncommand = \"echo one\"\nscope = \"any\"\nsort_order = 0\ncreated_at = \"2026-10-18T00:00:00Z\"\nupdated_at = \"2026-10-18T00:00:00Z\"\n";
    fs::write(&snippet_path, original).unwrap();
    let configuration = ConfigurationStore::initialize(&temp.0).unwrap();
    assert_eq!(
        configuration.recovery_state().mode,
        ConfigurationMode::ReadWrite,
    );

    let service = ConfigurationChangeService::new(Arc::new(configuration.clone()));
    let mut changes = service.subscribe();
    let mut watcher =
        ConfigurationChangeWatcher::start(configuration).unwrap();

    let verification: Result<(), String> = async {
        let entries = fs::read_dir(&snippets)
            .map_err(|_| "Test text 2".to_owned())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Test text 3".to_owned())?;
        if entries.len() != 1 {
            return Err("fixture".to_owned());
        }
        let contents =
            fs::read_to_string(&snippet_path).map_err(|_| "fixture 2".to_owned())?;
        if !contents.contains("echo one") {
            return Err("fixture 3".to_owned());
        }
        assert_configuration_watcher_quiet(&mut changes, Duration::from_millis(500)).await?;

        let updated = original.replace("echo one", "echo two");
        fs::write(&snippet_path, updated.as_bytes())
            .map_err(|_| "fixture 4".to_owned())?;
        wait_for_changed_configuration_path(&mut changes, "snippets/watcher-loop.toml").await?;

        assert_configuration_watcher_quiet(&mut changes, Duration::from_millis(500)).await?;

        let atomic_temp_path = snippets.join("watcher-loop.atomic-tmp");
        let replaced = updated.replace("echo two", "echo three");
        fs::write(&atomic_temp_path, replaced)
            .map_err(|_| "fixture 5".to_owned())?;
        fs::rename(&atomic_temp_path, &snippet_path)
            .map_err(|_| "fixture 6".to_owned())?;
        wait_for_changed_configuration_path(&mut changes, "snippets/watcher-loop.toml").await?;

        assert_configuration_watcher_quiet(&mut changes, Duration::from_millis(500)).await?;
        Ok(())
    }
    .await;

    watcher
        .shutdown_until(Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    verification.unwrap_or_else(|reason| panic!("{reason}"));
}

#[cfg(target_os = "linux")]
async fn assert_configuration_watcher_quiet(
    subscription: &mut dustterm_application::configuration_changes::ConfigurationChangeSubscription,
    duration: Duration,
) -> Result<(), String> {
    let cancellation = CancellationToken::new();
    match tokio::time::timeout(duration, subscription.recv(cancellation)).await {
        Err(_) => Ok(()),
        Ok(ConfigurationChangeMessage::Changed(_))
        | Ok(ConfigurationChangeMessage::RescanRequired) => {
            Err("Test text 4".to_owned())
        }
        Ok(ConfigurationChangeMessage::Cancelled) => Err("Test text 5".to_owned()),
        Ok(ConfigurationChangeMessage::Closed) => Err("Test text 6".to_owned()),
    }
}

#[cfg(target_os = "linux")]
async fn wait_for_changed_configuration_path(
    subscription: &mut dustterm_application::configuration_changes::ConfigurationChangeSubscription,
    expected_path: &str,
) -> Result<(), String> {
    let cancellation = CancellationToken::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match subscription.recv(cancellation.clone()).await {
                ConfigurationChangeMessage::Changed(event)
                    if event
                        .relative_paths
                        .iter()
                        .any(|path| path == expected_path) =>
                {
                    return Ok(());
                }
                ConfigurationChangeMessage::Changed(_)
                | ConfigurationChangeMessage::RescanRequired => {}
                ConfigurationChangeMessage::Cancelled => {
                    return Err("Test text 7".to_owned());
                }
                ConfigurationChangeMessage::Closed => {
                    return Err("Test text 8".to_owned());
                }
            }
        }
    })
    .await
    .map_err(|_| "Test text 9".to_owned())??;
    Ok(())
}
