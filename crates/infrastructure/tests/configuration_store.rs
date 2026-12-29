
use std::{collections::BTreeMap, ffi::OsString, fs, path::PathBuf, sync::Arc};

use dustterm_application::{
    AppError, PreferencesService, PublicErrorCode,
    preferences::{
        AppColorScheme, BackgroundFit, CONFIG_GUIDE, CONFIG_GUIDE_REVISION,
        ConfigurationGuideStatus, ConfigurationRepository, ConfigurationValidationRepository,
        ConfigurationValidationScope, ConfigurationValidationService,
        ConfigurationValidationSeverity, DefaultLocalShellProvider, InterfaceLanguage,
        ProfileRepository, ProfileService, SettingsSnapshot, ThemeMode, ToolRailPanelPlacement,
        ToolRailToolId, ToolbarItemId, ToolbarZone, WorkbenchActionItemId,
    },
};
use dustterm_domain::{
    preferences::{ConfigDocumentPath, ConfigurationMode},
    sessions::LocalSessionTarget,
};
use dustterm_infrastructure::configuration::ConfigurationStore;
use sha2::Digest;

const LEGACY_SETTINGS: &str =
    include_str!("../../../tests/fixtures/configuration/settings-v0.3.45.toml");
const CONFIG_GUIDE_V2: &str = "# Old guide\nold text\n";

struct TemporaryConfigRoot(PathBuf);

impl TemporaryConfigRoot {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("dustterm-config-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
}

impl Drop for TemporaryConfigRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn guide_toml_example(name: &str) -> String {
    let marker = format!("<!-- example:{name} -->");
    let mut lines = CONFIG_GUIDE
        .split_once(&marker)
        .unwrap_or_else(|| panic!("Test text {name}"))
        .1
        .lines();
    let fence = lines
        .find(|line| !line.trim().is_empty())
        .unwrap();
    assert_eq!(fence.trim(), "```toml");
    let mut contents = Vec::new();
    for line in lines {
        if line.trim() == "```" {
            return contents.join("\n") + "\n";
        }
        contents.push(line);
    }
    panic!("Test text {name} 2");
}

#[tokio::test]
async fn first_run_preserves_raw_configuration_without_seeding() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
    assert!(!temp.0.join("settings.toml").exists());
    let guide = fs::read_to_string(temp.0.join("dustterm-config.md")).unwrap();
    assert!(guide.starts_with(&format!(
        "<!-- kerminal-generated-config-guide revision={CONFIG_GUIDE_REVISION} sha256="
    )));
    assert!(guide.ends_with(CONFIG_GUIDE));
    assert_eq!(
        store.configuration_guide_status(),
        ConfigurationGuideStatus::Created
    );

    let source = "schema_version = 1\n# caller-owned note\nunknown_extension = \"kept\"\n";
    store
        .write(ConfigDocumentPath::Settings, source.to_owned(), None)
        .await
        .unwrap();
    let read = store
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(read.source, source);
    assert_eq!(
        fs::read(temp.0.join("settings.toml")).unwrap(),
        source.as_bytes()
    );
}

#[test]
fn configuration_guide_runtime_preserves_old_custom_and_future_content() {
    let old = TemporaryConfigRoot::new();
    fs::write(old.0.join("dustterm-config.md"), CONFIG_GUIDE_V2).unwrap();
    let old_store = ConfigurationStore::initialize(&old.0).unwrap();
    assert_eq!(
        old_store.configuration_guide_status(),
        ConfigurationGuideStatus::UserModified
    );
    assert_eq!(
        fs::read(old.0.join("dustterm-config.md")).unwrap(),
        CONFIG_GUIDE_V2.as_bytes()
    );

    let custom = TemporaryConfigRoot::new();
    let custom_contents = "# User-owned Dustterm notes\nkeep this file\n";
    fs::write(custom.0.join("dustterm-config.md"), custom_contents).unwrap();
    let custom_store = ConfigurationStore::initialize(&custom.0).unwrap();
    assert_eq!(
        custom_store.configuration_guide_status(),
        ConfigurationGuideStatus::UserModified
    );
    assert_eq!(
        fs::read_to_string(custom.0.join("dustterm-config.md")).unwrap(),
        custom_contents
    );

    let future = TemporaryConfigRoot::new();
    let future_body = "# Guide from a future application\n";
    let digest = sha2::Sha256::digest(future_body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let future_contents = format!(
        "<!-- kerminal-generated-config-guide revision={} sha256={digest} -->\n{future_body}",
        CONFIG_GUIDE_REVISION + 1
    );
    fs::write(future.0.join("dustterm-config.md"), &future_contents).unwrap();
    let future_store = ConfigurationStore::initialize(&future.0).unwrap();
    assert_eq!(
        future_store.configuration_guide_status(),
        ConfigurationGuideStatus::FutureRevision {
            revision: CONFIG_GUIDE_REVISION + 1
        }
    );
    assert_eq!(
        fs::read_to_string(future.0.join("dustterm-config.md")).unwrap(),
        future_contents
    );
}

#[tokio::test]
async fn corrupt_configuration_enters_read_only_recovery() {
    let temp = TemporaryConfigRoot::new();
    let original = "schema_version = 99\nprivate_extension = \"untouched\"\n";
    fs::write(temp.0.join("settings.toml"), original).unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();

    let recovery = store.recovery_state();
    assert_eq!(recovery.mode, ConfigurationMode::ReadOnlyRecovery);
    assert_eq!(recovery.issues[0].relative_path, "settings.toml");
    assert!(matches!(
        store
            .write(
                ConfigDocumentPath::Settings,
                "schema_version = 1\n".to_owned(),
                None,
            )
            .await,
        Err(error) if error.public_code() == PublicErrorCode::ConfigurationCorrupt
    ));
    let service = PreferencesService::new(Arc::new(store.clone()));
    assert!(matches!(
        service.load_settings().await,
        Err(error) if error.public_code() == PublicErrorCode::ConfigurationCorrupt
    ));
    assert!(matches!(
        service
            .save_settings(SettingsSnapshot::default(), None)
            .await,
        Err(error) if error.public_code() == PublicErrorCode::ConfigurationCorrupt
    ));
    assert_eq!(
        fs::read(temp.0.join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[tokio::test]
async fn stale_configuration_revision_cannot_overwrite_external_edit() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let original = "schema_version = 1\nmarker = \"original\"\n";
    store
        .write(ConfigDocumentPath::Settings, original.to_owned(), None)
        .await
        .unwrap();
    let opened = store
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap();
    let external = "schema_version = 1\nmarker = \"external\"\n";
    fs::write(temp.0.join("settings.toml"), external).unwrap();

    let error = store
        .write(
            ConfigDocumentPath::Settings,
            "schema_version = 1\nmarker = \"stale\"\n".to_owned(),
            Some(opened.revision),
        )
        .await
        .unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(
        fs::read_to_string(temp.0.join("settings.toml")).unwrap(),
        external
    );
}

#[tokio::test]
async fn profile_service_resolves_configured_default_target() {
    let temp = TemporaryConfigRoot::new();
    let profiles = temp.0.join("profiles");
    fs::create_dir_all(&profiles).unwrap();
    fs::write(
        profiles.join("default.toml"),
        concat!(
            "schema_version = 1\n",
            "id = \"default\"\n",
            "name = \"Configured shell\"\n",
            "shell = \"fixture-shell\"\n",
            "args = [\"--login\"]\n",
            "cwd = \"C:/fixture\"\n",
            "env = { FIXTURE_MODE = \"preserved\" }\n",
            "is_default = true\n",
            "sort_order = 10\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "unknown_extension = \"preserved on disk\"\n",
        ),
    )
    .unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let repository: Arc<dyn ProfileRepository> = Arc::new(store);
    let shell = Arc::new(FixtureShellProvider);
    let service = ProfileService::new(repository, shell);

    let target = service
        .default_local_session_target()
        .await
        .unwrap();
    assert_eq!(target.program, OsString::from("fixture-shell"));
    assert_eq!(target.args, vec![OsString::from("--login")]);
    assert_eq!(target.working_directory, Some(PathBuf::from("C:/fixture")));
    assert_eq!(
        target.environment,
        BTreeMap::from([(OsString::from("FIXTURE_MODE"), OsString::from("preserved"))])
    );
}

#[tokio::test]
async fn local_host_preassigned_id_creates_and_survives_reopen_without_clobbering() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let service = ProfileService::new(Arc::new(store), Arc::new(FixtureShellProvider));
    let default_target = service
        .default_local_session_target()
        .await
        .unwrap();
    let draft = dustterm_application::preferences::ProfileDraft {
        icon: None,
        id: Some("local-host-stable-id".to_owned()),
        name: "Local host".to_owned(),
        shell: default_target.program.to_string_lossy().into_owned(),
        args: Vec::new(),
        cwd: None,
        env: BTreeMap::new(),
        sidebar_group_id: None,
        sort_order: 0,
    };
    let saved = service
        .save_profile(draft.clone(), None)
        .await
        .unwrap();
    assert_eq!(saved.profile.id, "local-host-stable-id");
    drop(service);

    let reopened = ConfigurationStore::initialize(&temp.0).unwrap();
    let service = ProfileService::new(Arc::new(reopened), Arc::new(FixtureShellProvider));
    let restored = service
        .get_profile("local-host-stable-id")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.revision, saved.revision);
    assert_eq!(restored.profile.name, "Local host");
    assert_eq!(restored.profile.shell, "fallback-shell");
    let failure = service
        .save_profile(draft, None)
        .await
        .unwrap_err();
    assert_eq!(failure.public_code(), PublicErrorCode::Conflict);
    let unchanged = service
        .get_profile("local-host-stable-id")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.revision, saved.revision);
}

#[test]
fn startup_accepts_supported_documents_across_configuration_tree() {
    let temp = TemporaryConfigRoot::new();
    for directory in ["profiles", "hosts", "snippets", "workflows"] {
        fs::create_dir_all(temp.0.join(directory)).unwrap();
    }
    fs::write(temp.0.join("settings.toml"), "schema_version = 1\n").unwrap();
    fs::write(
        temp.0.join("hosts/groups.toml"),
        "schema_version = 1\ngroups = []\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("hosts/host-a.toml"),
        concat!(
            "schema_version = 3\n",
            "protocol = \"ssh\"\n",
            "id = \"host-a\"\n",
            "name = \"Host A\"\n",
            "host = \"host-a.internal\"\n",
            "port = 22\n",
            "username = \"deploy\"\n",
            "auth_type = \"agent\"\n",
            "production = true\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
        ),
    )
    .unwrap();
    fs::write(
        temp.0.join("snippets/inspect.toml"),
        concat!(
            "schema_version = 1\n",
            "id = \"inspect\"\n",
            "title = \"Inspect\"\n",
            "command = \"pwd\"\n",
            "scope = \"any\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
        ),
    )
    .unwrap();
    fs::write(
        temp.0.join("workflows/deploy.toml"),
        concat!(
            "schema_version = 1\n",
            "id = \"deploy\"\n",
            "title = \"Deploy\"\n",
            "scope = \"ssh\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
        ),
    )
    .unwrap();

    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
    assert!(store.recovery_state().issues.is_empty());
}

#[tokio::test]
async fn startup_locates_invalid_configuration_documents_outside_settings_and_profiles() {
    let temp = TemporaryConfigRoot::new();
    for directory in ["hosts", "snippets", "workflows"] {
        fs::create_dir_all(temp.0.join(directory)).unwrap();
    }
    fs::write(
        temp.0.join("hosts/groups.toml"),
        "schema_version = 1\ngroups = \"invalid\"\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("hosts/legacy.toml"),
        "schema_version = 1\nid = \"legacy\"\n",
    )
    .unwrap();
    fs::write(
        temp.0.join("snippets/unsafe.toml"),
        concat!(
            "schema_version = 1\n",
            "id = \"unsafe\"\n",
            "title = \"Unsafe\"\n",
            "command = \"echo test\"\n",
            "scope = \"any\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "[[variables]]\n",
            "name = \"token\"\n",
            "label = \"Token\"\n",
            "description = \"Sensitive value\"\n",
            "kind = \"secret\"\n",
            "required = true\n",
            "default_value = \"synthetic-only\"\n",
            "render_strategy = \"shellArg\"\n",
        ),
    )
    .unwrap();
    fs::write(
        temp.0.join("workflows/unknown-scope.toml"),
        concat!(
            "schema_version = 1\n",
            "id = \"unknown-scope\"\n",
            "title = \"Unknown\"\n",
            "scope = \"everywhere\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
        ),
    )
    .unwrap();

    let original_documents = [
        PathBuf::from("hosts/groups.toml"),
        PathBuf::from("hosts/legacy.toml"),
        PathBuf::from("snippets/unsafe.toml"),
        PathBuf::from("workflows/unknown-scope.toml"),
    ]
    .into_iter()
    .map(|relative_path| {
        let contents = fs::read(temp.0.join(&relative_path)).unwrap();
        (relative_path, contents)
    })
    .collect::<Vec<_>>();

    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let recovery = store.recovery_state();
    assert_eq!(recovery.mode, ConfigurationMode::ReadOnlyRecovery);
    assert!(matches!(
        store
            .write(
                ConfigDocumentPath::Settings,
                "schema_version = 1\n".to_owned(),
                None,
            )
            .await,
        Err(error) if error.public_code() == PublicErrorCode::ConfigurationCorrupt
    ));
    assert!(!temp.0.join("settings.toml").exists());
    for (relative_path, original_contents) in &original_documents {
        assert_eq!(
            fs::read(temp.0.join(relative_path)).unwrap(),
            *original_contents,
        );
    }
    let paths = recovery
        .issues
        .iter()
        .map(|issue| issue.relative_path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        vec![
            "hosts/groups.toml",
            "hosts/legacy.toml",
            "snippets/unsafe.toml",
            "workflows/unknown-scope.toml",
        ]
    );
    assert!(paths.iter().all(|path| !PathBuf::from(path).is_absolute()));
    assert!(
        paths
            .iter()
            .all(|path| !path.contains("dustterm-config-test-"))
    );
}

#[tokio::test]
async fn configuration_validator_returns_read_only_report_with_stable_wire_shape() {
    let temp = TemporaryConfigRoot::new();
    fs::write(
        temp.0.join(".gitignore"),
        "secrets/vault-key.toml\nsecrets/vault-key.toml.bak.*\n",
    )
    .unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let repository: Arc<dyn ConfigurationValidationRepository> = Arc::new(store.clone());
    let service = ConfigurationValidationService::new(repository);

    let before = fs::read(temp.0.join(".gitignore")).unwrap();
    let report = service
        .validate(ConfigurationValidationScope::All)
        .await
        .unwrap();
    let encoded = serde_json::to_value(&report).unwrap();

    assert!(report.valid);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
    assert!(report.diagnostics.is_empty());
    assert_eq!(encoded["scope"], "all");
    assert_eq!(encoded["errorCount"], 0);
    assert_eq!(encoded["warningCount"], 0);
    assert!(encoded["diagnostics"].is_array());
    assert_eq!(fs::read(temp.0.join(".gitignore")).unwrap(), before);
}

#[test]
fn standalone_configuration_validator_does_not_initialize_missing_root() {
    let temp = TemporaryConfigRoot::new();
    let root = temp.0.join("not-initialized");

    let report = ConfigurationStore::validate_root(&root, ConfigurationValidationScope::All)
        .unwrap();

    assert!(report.valid);
    assert!(!root.exists());
}

#[test]
fn standalone_configuration_validator_reports_schema_errors_without_writes() {
    let temp = TemporaryConfigRoot::new();
    let root = temp.0.join("offline-validation");
    fs::create_dir_all(&root).unwrap();
    let source = b"schema_version = 99\n";
    fs::write(root.join("settings.toml"), source).unwrap();

    let report = ConfigurationStore::validate_root(&root, ConfigurationValidationScope::Settings)
        .unwrap();

    assert!(!report.valid);
    assert_eq!(report.error_count, 1);
    assert_eq!(fs::read(root.join("settings.toml")).unwrap(), source);
    assert!(!root.join(".storage.lock").exists());
    assert!(!root.join("dustterm-config.md").exists());
}

#[test]
fn standalone_configuration_validator_rejects_pending_transaction_without_recovery() {
    let temp = TemporaryConfigRoot::new();
    let root = temp.0.join("pending-transaction");
    let transaction_directory = root.join(".storage-transactions");
    fs::create_dir_all(&transaction_directory).unwrap();
    let journal = transaction_directory.join("profile-default.json");
    let source = br#"{"schema_version":1}"#;
    fs::write(&journal, source).unwrap();

    let result = ConfigurationStore::validate_root(&root, ConfigurationValidationScope::All);

    assert!(result.is_err());
    assert_eq!(fs::read(&journal).unwrap(), source);
    assert!(!root.join(".storage.lock").exists());
    assert!(!root.join("dustterm-config.md").exists());
}

#[tokio::test]
async fn configuration_guide_examples_pass_the_configuration_validator() {
    let temp = TemporaryConfigRoot::new();
    for directory in ["profiles", "hosts", "snippets", "workflows"] {
        fs::create_dir_all(temp.0.join(directory)).unwrap();
    }
    fs::write(
        temp.0.join(".gitignore"),
        "secrets/vault-key.toml\nsecrets/vault-key.toml.bak.*\n",
    )
    .unwrap();
    fs::write(temp.0.join("settings.toml"), guide_toml_example("settings")).unwrap();
    fs::write(
        temp.0.join("profiles/work.toml"),
        guide_toml_example("profile"),
    )
    .unwrap();
    fs::write(
        temp.0.join("hosts/groups.toml"),
        guide_toml_example("groups"),
    )
    .unwrap();
    let host = guide_toml_example("host");
    let reference = host
        .lines()
        .find_map(|line| line.strip_prefix("secret_ref = \""))
        .and_then(|line| line.strip_suffix('\"'))
        .unwrap();
    let segments = reference.split(':').collect::<Vec<_>>();
    assert_eq!(
        segments,
        [
            "credential",
            "kerminal",
            "ssh",
            "build-host",
            "target",
            "password",
            "v1"
        ]
    );
    fs::write(temp.0.join("hosts/build-host.toml"), host).unwrap();
    fs::write(
        temp.0.join("hosts/anonymous-sftp.toml"),
        guide_toml_example("no-auth-host"),
    )
    .unwrap();
    fs::write(
        temp.0.join("hosts/local-work.toml"),
        guide_toml_example("local-host"),
    )
    .unwrap();
    fs::write(
        temp.0.join("snippets/inspect-host.toml"),
        guide_toml_example("snippet"),
    )
    .unwrap();
    fs::write(
        temp.0.join("workflows/inspect-release.toml"),
        guide_toml_example("workflow"),
    )
    .unwrap();

    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let repository: Arc<dyn ConfigurationValidationRepository> = Arc::new(store);
    let report = ConfigurationValidationService::new(repository)
        .validate(ConfigurationValidationScope::All)
        .await
        .unwrap();
    assert!(report.valid, "guide examples should validate: {report:?}");
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
}

#[tokio::test]
async fn settings_guide_example_decodes_appearance_and_workbench_layout_fields() {
    let mut example =
        toml::from_str::<toml::Value>(&guide_toml_example("settings")).unwrap();
    let root = example.as_table().unwrap();
    let workbench_layout = root
        .get("workbenchLayout")
        .and_then(toml::Value::as_table)
        .unwrap();
    assert_eq!(
        workbench_layout["hostSidebarCollapsed"].as_bool(),
        Some(false)
    );
    assert_eq!(workbench_layout["hostSidebarWidth"].as_integer(), Some(220));
    assert!(
        workbench_layout["dockPanelWidths"]
            .as_table()
            .unwrap()
            .is_empty()
    );
    assert_eq!(workbench_layout["topPanelHeight"].as_integer(), Some(240));
    assert_eq!(
        workbench_layout["bottomPanelHeight"].as_integer(),
        Some(240)
    );
    let tool_rail = root
        .get("toolRail")
        .and_then(toml::Value::as_table)
        .unwrap();
    assert!(!tool_rail.contains_key("bottom"));
    let tool_rail_zones = tool_rail
        .get("zones")
        .and_then(toml::Value::as_table)
        .unwrap();
    assert_eq!(
        tool_rail_zones["toggleHostSidebar"].as_str(),
        Some("topLeft")
    );
    assert_eq!(tool_rail_zones["sftpWorkbench"].as_str(), Some("topRight"));
    assert_eq!(tool_rail_zones["commandPalette"].as_str(), Some("topRight"));
    assert_eq!(tool_rail_zones["settings"].as_str(), Some("leftBottom"));
    assert_eq!(
        tool_rail_zones["createHost"].as_str(),
        Some("leftBottomRight")
    );
    assert_eq!(tool_rail_zones["logs"].as_str(), Some("rightBottom"));
    let appearance = root
        .get("appearance")
        .and_then(toml::Value::as_table)
        .unwrap();
    for key in [
        "colorScheme",
        "interfaceLanguage",
        "backgroundEnabled",
        "backgroundFit",
        "backgroundImagePath",
        "backgroundOpacity",
        "windowOpacity",
        "windowBackdrop",
    ] {
        assert!(appearance.contains_key(key));
        assert!(!root.contains_key(key));
    }
    assert!(root.contains_key("keybindings"));
    assert!(root.contains_key("themeMode"));
    assert!(root.contains_key("interfaceDensity"));
    assert!(!root.contains_key("mcp"));

    let appearance = example
        .as_table_mut()
        .and_then(|root| root.get_mut("appearance"))
        .and_then(toml::Value::as_table_mut)
        .unwrap();
    appearance.insert(
        "colorScheme".to_owned(),
        toml::Value::String("jetbrains".to_owned()),
    );
    appearance.insert(
        "interfaceLanguage".to_owned(),
        toml::Value::String("zhCn".to_owned()),
    );
    appearance.insert("backgroundEnabled".to_owned(), toml::Value::Boolean(true));
    appearance.insert(
        "backgroundFit".to_owned(),
        toml::Value::String("contain".to_owned()),
    );
    appearance.insert(
        "backgroundImagePath".to_owned(),
        toml::Value::String("C:/Users/tester/Pictures/terminal.png".to_owned()),
    );
    appearance.insert("backgroundOpacity".to_owned(), toml::Value::Integer(67));
    appearance.insert("windowOpacity".to_owned(), toml::Value::Integer(82));
    appearance.insert(
        "windowBackdrop".to_owned(),
        toml::Value::String("transparent".to_owned()),
    );

    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    store
        .write(
            ConfigDocumentPath::Settings,
            toml::to_string(&example).unwrap(),
            None,
        )
        .await
        .unwrap();
    let loaded = PreferencesService::new(Arc::new(store))
        .load_settings()
        .await
        .unwrap();

    assert_eq!(loaded.settings.app_color_scheme, AppColorScheme::JetBrains);
    assert_eq!(loaded.settings.interface_language, InterfaceLanguage::System);
    assert!(loaded.settings.background_enabled);
    assert_eq!(loaded.settings.background_fit, BackgroundFit::Contain);
    assert_eq!(
        loaded.settings.background_image_path,
        "C:/Users/tester/Pictures/terminal.png"
    );
    assert_eq!(loaded.settings.background_opacity, 67);
    assert_eq!(loaded.settings.window_opacity, 82);
    assert_eq!(
        loaded.settings.window_backdrop,
        dustterm_application::preferences::WindowBackdrop::Transparent
    );
    assert!(!loaded.settings.workbench_layout.host_sidebar_collapsed);
    assert_eq!(loaded.settings.workbench_layout.host_sidebar_width, 220);
    assert!(
        loaded
            .settings
            .workbench_layout
            .dock_panel_widths
            .is_empty()
    );
    assert_eq!(loaded.settings.workbench_layout.top_panel_height, 240);
    assert_eq!(loaded.settings.workbench_layout.bottom_panel_height, 240);
}

#[tokio::test]
async fn configuration_validator_rejects_future_schema_without_rewriting_it() {
    let temp = TemporaryConfigRoot::new();
    let original = "schema_version = 99\nfuture_extension = \"preserve\"\n";
    fs::write(temp.0.join("settings.toml"), original).unwrap();
    fs::write(
        temp.0.join(".gitignore"),
        "secrets/vault-key.toml\nsecrets/vault-key.toml.bak.*\n",
    )
    .unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let repository: Arc<dyn ConfigurationValidationRepository> = Arc::new(store);
    let report = ConfigurationValidationService::new(repository)
        .validate(ConfigurationValidationScope::Settings)
        .await
        .unwrap();

    assert!(!report.valid);
    assert_eq!(report.error_count, 1);
    assert_eq!(report.warning_count, 0);
    assert_eq!(
        report.diagnostics[0].severity,
        ConfigurationValidationSeverity::Error
    );
    assert_eq!(report.diagnostics[0].path, "settings.toml");
    assert_eq!(
        fs::read_to_string(temp.0.join("settings.toml")).unwrap(),
        original
    );
}

#[tokio::test]
async fn unknown_workbench_tool_ids_are_ignored_without_rewriting_the_file() {
    let temp = TemporaryConfigRoot::new();
    let original = concat!(
        "schema_version = 1\n",
        "[workbenchLayout]\n",
        "dockPanelWidths = { \"vendor.weather/panel\" = 320 } # preserve\n",
        "[toolRail]\n",
        "order = [\"sftp\", \"vendor.weather/panel\"]\n",
        "hidden = [\"vendor.weather/panel\"]\n",
        "bottom = [\"vendor.weather/panel\"]\n",
        "panelPlacements = { \"vendor.weather/panel\" = \"left\" }\n",
    );
    fs::write(temp.0.join("settings.toml"), original).unwrap();
    fs::write(
        temp.0.join(".gitignore"),
        "secrets/vault-key.toml\nsecrets/vault-key.toml.bak.*\n",
    )
    .unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
    let repository: Arc<dyn ConfigurationValidationRepository> = Arc::new(store.clone());
    let report = ConfigurationValidationService::new(repository)
        .validate(ConfigurationValidationScope::Settings)
        .await
        .unwrap();

    assert!(report.valid);
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
    let settings = PreferencesService::new(Arc::new(store))
        .load_settings()
        .await
        .unwrap()
        .settings;
    assert!(settings.workbench_layout.dock_panel_widths.is_empty());
    assert!(settings.tool_rail.hidden.is_empty());
    assert!(
        settings
            .tool_rail
            .order
            .contains(&ToolbarItemId::Tool(ToolRailToolId::Sftp))
    );
    assert_eq!(
        fs::read(temp.0.join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[tokio::test]
async fn unified_toolbar_zones_and_top_panel_roundtrip_through_configuration_store() {
    let temp = TemporaryConfigRoot::new();
    let original = concat!(
        "schema_version = 1\n",
        "[workbenchLayout]\n",
        "bottomPanelHeight = 280\n",
        "[toolRail]\n",
        "order = [\"sftp\", \"ports\", \"toggleHostSidebar\"]\n",
        "hidden = [\"sftp\", \"ports\"]\n",
        "bottom = [\"ports\"]\n",
        "[toolRail.zones]\n",
        "toggleHostSidebar = \"leftBottomRight\"\n",
        "commandPalette = \"topLeft\"\n",
        "sftp = \"leftBottomRight\"\n",
        "[toolRail.panelPlacements]\n",
        "sftp = \"top\"\n",
        "context = \"center\"\n",
    );
    fs::write(temp.0.join("settings.toml"), original).unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));

    let loaded = service.load_settings().await.unwrap();
    assert_eq!(loaded.settings.workbench_layout.top_panel_height, 240);
    assert_eq!(loaded.settings.workbench_layout.bottom_panel_height, 280);
    assert!(loaded.settings.tool_rail.bottom.is_empty());
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Ports)),
        ToolbarZone::RightBottom
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_zone(ToolbarItemId::Action(
                WorkbenchActionItemId::ToggleHostSidebar
            )),
        ToolbarZone::TopLeft
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_zone(ToolbarItemId::Action(WorkbenchActionItemId::CommandPalette)),
        ToolbarZone::TopLeft
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_zone(ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench)),
        ToolbarZone::TopRight
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_zone(ToolbarItemId::Action(WorkbenchActionItemId::CreateHost)),
        ToolbarZone::LeftBottomRight
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Sftp)),
        ToolbarZone::LeftBottomRight
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_panel_placement(ToolRailToolId::Sftp),
        ToolRailPanelPlacement::Top
    );
    assert_eq!(
        loaded
            .settings
            .tool_rail
            .effective_panel_placement(ToolRailToolId::Context),
        ToolRailPanelPlacement::Center
    );

    let mut changed = loaded.settings.clone();
    changed.workbench_layout.top_panel_height = 320;
    changed.tool_rail.hidden = ToolbarItemId::default_toolbar_order();
    service
        .save_settings(changed.clone(), loaded.revision)
        .await
        .unwrap();

    let raw = fs::read_to_string(temp.0.join("settings.toml")).unwrap();
    let parsed: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(
        parsed["workbenchLayout"]["topPanelHeight"].as_integer(),
        Some(320)
    );
    let saved_tool_rail = parsed["toolRail"].as_table().unwrap();
    assert!(
        !saved_tool_rail.contains_key("bottom"),
    );
    assert_eq!(
        saved_tool_rail["zones"]["ports"].as_str(),
        Some("rightBottom")
    );
    assert_eq!(
        saved_tool_rail["zones"]["toggleHostSidebar"].as_str(),
        Some("topLeft")
    );
    assert_eq!(
        saved_tool_rail["zones"]["sftpWorkbench"].as_str(),
        Some("topRight")
    );
    assert_eq!(
        saved_tool_rail["zones"]["createHost"].as_str(),
        Some("leftBottomRight")
    );
    assert_eq!(
        saved_tool_rail["zones"]["sftp"].as_str(),
        Some("leftBottomRight")
    );
    assert_eq!(
        saved_tool_rail["panelPlacements"]["sftp"].as_str(),
        Some("top")
    );
    assert_eq!(
        saved_tool_rail["panelPlacements"]["context"].as_str(),
        Some("center")
    );

    let reloaded = service.load_settings().await.unwrap();
    assert_eq!(reloaded.settings.workbench_layout.top_panel_height, 320);
    assert_eq!(reloaded.settings.tool_rail, changed.tool_rail);
}

#[tokio::test]
async fn unknown_app_color_scheme_is_reported_without_rewriting_configuration() {
    let temp = TemporaryConfigRoot::new();
    let original = "schema_version = 1\n[appearance]\ncolorScheme = \"future\" # preserve\n";
    fs::write(temp.0.join("settings.toml"), original).unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    assert_eq!(
        store.recovery_state().mode,
        ConfigurationMode::ReadOnlyRecovery
    );
    let report = ConfigurationValidationService::new(Arc::new(store.clone()))
        .validate(ConfigurationValidationScope::Settings)
        .await
        .unwrap();
    assert!(!report.valid);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|item| item.path == "settings.toml")
    );
    assert!(
        PreferencesService::new(Arc::new(store))
            .load_settings()
            .await
            .is_err()
    );
    assert_eq!(
        fs::read(temp.0.join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[tokio::test]
async fn configuration_validator_rejects_profile_group_without_writing() {
    let temp = TemporaryConfigRoot::new();
    let profiles = temp.0.join("profiles");
    let hosts = temp.0.join("hosts");
    fs::create_dir_all(&profiles).unwrap();
    fs::create_dir_all(&hosts).unwrap();
    fs::write(
        temp.0.join(".gitignore"),
        "secrets/vault-key.toml\nsecrets/vault-key.toml.bak.*\n",
    )
    .unwrap();
    fs::write(
        hosts.join("groups.toml"),
        "schema_version = 1\ngroups = [{ id = \"existing-group\", name = \"Existing\", sort_order = 0, created_at = \"1\", updated_at = \"1\" }]\n",
    )
    .unwrap();
    let profile = concat!(
        "schema_version = 1\n",
        "id = \"launch\"\n",
        "name = \"Launch\"\n",
        "shell = \"fixture-shell\"\n",
        "is_default = true\n",
        "sidebar_group_id = \"existing-group\"\n",
        "sort_order = 10\n",
        "created_at = \"1\"\n",
        "updated_at = \"1\"\n",
    );
    fs::write(profiles.join("launch.toml"), profile).unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let repository: Arc<dyn ConfigurationValidationRepository> = Arc::new(store);
    let service = ConfigurationValidationService::new(repository);

    let report = service
        .validate(ConfigurationValidationScope::Profiles)
        .await
        .unwrap();
    let after = fs::read(profiles.join("launch.toml")).unwrap();

    assert!(!report.valid);
    assert_eq!(report.error_count, 1);
    assert_eq!(report.warning_count, 0);
    assert_eq!(
        report.diagnostics[0].severity,
        ConfigurationValidationSeverity::Error
    );
    assert_eq!(report.diagnostics[0].path, "profiles/launch.toml");
    assert_eq!(report.diagnostics[0].key, None);
    assert_eq!(report.diagnostics[0].message, "Profiles do not support host groups");
    assert!(!report.diagnostics[0].message.contains("existing-group"));
    assert_eq!(after, profile.as_bytes());
}

#[tokio::test]
async fn typed_settings_roundtrip_preserves_supported_fields_and_unknown_fields() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let current_settings =
        LEGACY_SETTINGS.replace("timeoutSeconds = 240", "idleTimeoutSeconds = 240");
    store
        .write(ConfigDocumentPath::Settings, current_settings, None)
        .await
        .unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));

    let loaded = service
        .load_settings()
        .await
        .unwrap();
    assert_eq!(
        loaded.settings.workbench_layout,
        dustterm_application::preferences::WorkbenchLayoutSettings::default()
    );
    assert_eq!(loaded.settings.interface_language, InterfaceLanguage::System);
    assert!(loaded.settings.background_enabled);
    assert_eq!(
        loaded.settings.background_image_path,
        "C:/Users/tester/Pictures/terminal.png"
    );
    assert_eq!(loaded.settings.window_opacity, 82);
    assert_eq!(loaded.settings.terminal.font_size, 16);
    assert_eq!(loaded.settings.terminal.scrollback, 12_000);
    assert!(loaded.settings.desktop_notifications.enabled);
    assert_eq!(loaded.settings.sftp.global_transfers, 6);
    assert_eq!(loaded.settings.sftp.idle_timeout_seconds, 240);
    assert!(
        loaded
            .settings
            .keybindings
            .iter()
            .any(|binding| binding.action == "terminal.newTab")
    );
    assert!(
        loaded
            .settings
            .keybindings
            .iter()
            .all(|binding| binding.action != "application.quit")
    );
    assert!(
        loaded
            .settings
            .keybindings
            .iter()
            .all(|binding| binding.action != "terminal.paste")
    );

    let mut changed = loaded.settings.clone();
    changed.theme_mode = ThemeMode::Light;
    changed.window_opacity = 91;
    changed.terminal.font_size = 18;
    changed.sftp.global_transfers = 8;
    changed.workbench_layout.host_sidebar_collapsed = true;
    changed.workbench_layout.host_sidebar_width = 304;
    changed
        .workbench_layout
        .dock_panel_widths
        .insert(ToolRailToolId::Sftp, 372);
    changed
        .workbench_layout
        .dock_panel_widths
        .insert(ToolRailToolId::Logs, 296);
    changed.workbench_layout.top_panel_height = 296;
    changed.workbench_layout.bottom_panel_height = 312;
    changed
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.newTab")
        .unwrap()
        .binding = "Ctrl+Alt+T".to_owned();
    service
        .save_settings(changed.clone(), loaded.revision)
        .await
        .unwrap();
    assert_eq!(
        service
            .load_settings()
            .await
            .unwrap()
            .settings,
        changed
    );

    let source = store
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap()
        .source;
    assert!(source.contains("[appearance]\n"));
    assert!(source.contains("windowOpacity = 91 # retain this user-owned inline comment"));
    assert!(source.contains("rendererType = \"gpu\""));
    assert!(source.contains("idleTimeoutSeconds = 240"));
    assert!(!source.contains("timeoutSeconds = 240"));
    assert!(source.contains("binding = \"Ctrl+Alt+T\""));
    let parsed = toml::from_str::<toml::Value>(&source).unwrap();
    let layout = parsed
        .get("workbenchLayout")
        .and_then(toml::Value::as_table)
        .unwrap();
    assert_eq!(layout["hostSidebarCollapsed"].as_bool(), Some(true));
    assert_eq!(layout["hostSidebarWidth"].as_integer(), Some(304));
    assert_eq!(layout["topPanelHeight"].as_integer(), Some(296));
    assert_eq!(layout["bottomPanelHeight"].as_integer(), Some(312));
    let dock_widths = layout["dockPanelWidths"]
        .as_table()
        .unwrap();
    assert_eq!(dock_widths["sftp"].as_integer(), Some(372));
    assert_eq!(dock_widths["logs"].as_integer(), Some(296));
    let vendor_metadata = parsed
        .get("keybindings")
        .and_then(toml::Value::as_array)
        .and_then(|rows| {
            rows.iter().find(|row| {
                row.get("action").and_then(toml::Value::as_str) == Some("terminal.newTab")
            })
        })
        .and_then(|row| row.get("vendorMetadata"))
        .and_then(toml::Value::as_str);
    assert_eq!(vendor_metadata, Some("keep-me"));
}

#[tokio::test]
async fn app_color_schemes_roundtrip_without_changing_terminal_or_unknown_fields() {
    let temp = TemporaryConfigRoot::new();
    let original = concat!(
        "schema_version = 1\n",
        "[appearance]\n",
        "interfaceLanguage = \"system\" # user note\n",
        "vendorAppearance = \"keep\"\n",
        "[terminal]\n",
        "colorScheme = \"tokyoNight\"\n",
        "lightColorScheme = \"github\"\n",
        "darkColorScheme = \"solarized\"\n",
    );
    fs::write(temp.0.join("settings.toml"), original).unwrap();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));
    let mut current = service.load_settings().await.unwrap();
    assert_eq!(current.settings.app_color_scheme, AppColorScheme::Dustterm);
    assert_eq!(
        fs::read(temp.0.join("settings.toml")).unwrap(),
        original.as_bytes()
    );
    let terminal = current.settings.terminal.clone();

    for scheme in AppColorScheme::ALL {
        current.settings.app_color_scheme = scheme;
        let saved = service
            .save_settings(current.settings, current.revision)
            .await
            .unwrap();
        assert_eq!(saved.settings.app_color_scheme, scheme);
        let reloaded = service.load_settings().await.unwrap();
        assert_eq!(reloaded.settings.app_color_scheme, scheme);
        assert_eq!(reloaded.settings.terminal, terminal);
        let raw = fs::read_to_string(temp.0.join("settings.toml")).unwrap();
        assert!(raw.contains("interfaceLanguage = \"system\" # user note"));
        assert!(raw.contains("vendorAppearance = \"keep\""));
        let parsed: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(
            parsed["appearance"]["colorScheme"].as_str(),
            Some(scheme.as_str())
        );
        assert_eq!(
            parsed["terminal"]["colorScheme"].as_str(),
            Some("tokyoNight")
        );
        assert_eq!(
            parsed["terminal"]["lightColorScheme"].as_str(),
            Some("github")
        );
        assert_eq!(
            parsed["terminal"]["darkColorScheme"].as_str(),
            Some("solarized")
        );
        current = reloaded;
    }

    let reopened = ConfigurationStore::initialize(&temp.0).unwrap();
    let restored = PreferencesService::new(Arc::new(reopened))
        .load_settings()
        .await
        .unwrap();
    assert_eq!(
        restored.settings.app_color_scheme,
        current.settings.app_color_scheme
    );
    assert_eq!(restored.settings.terminal, terminal);
}

#[tokio::test]
async fn runtime_settings_do_not_interpret_or_strip_retired_sftp_alias() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let old_alias = "schema_version = 1\n[sftp]\ntimeoutSeconds = 240 # pre-migration note\n";
    store
        .write(ConfigDocumentPath::Settings, old_alias.to_owned(), None)
        .await
        .unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));

    let loaded = service.load_settings().await.unwrap();
    assert_eq!(loaded.settings.sftp.idle_timeout_seconds, 180);
    service
        .save_settings(loaded.settings, loaded.revision)
        .await
        .unwrap();
    let source = store
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap()
        .source;

    assert!(source.contains("timeoutSeconds = 240 # pre-migration note"));
    assert!(source.contains("idleTimeoutSeconds = 180"));
}

#[tokio::test]
async fn typed_settings_patch_preserves_unknown_inline_keybinding_fields() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let source = r#"
schema_version = 1
themeMode = "dark"
interfaceDensity = "compact"
keybindings = [{ action = "terminal.newTab", label = "New terminal", description = "", binding = "Ctrl+Shift+T", windowsBinding = "Ctrl+Shift+T", macBinding = "Cmd+Shift+T", scope = "workspace", editable = true, vendorMetadata = "keep-me" }]
"#;
    store
        .write(ConfigDocumentPath::Settings, source.to_owned(), None)
        .await
        .unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));
    let loaded = service
        .load_settings()
        .await
        .unwrap();
    let mut changed = loaded.settings;
    changed.keybindings[0].binding = "Ctrl+Alt+T".to_owned();
    service
        .save_settings(changed, loaded.revision)
        .await
        .unwrap();

    let saved = store
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap();
    let parsed =
        toml::from_str::<toml::Value>(&saved.source).unwrap();
    let row = parsed
        .get("keybindings")
        .and_then(toml::Value::as_array)
        .and_then(|rows| rows.first())
        .unwrap();
    assert_eq!(
        row.get("binding").and_then(toml::Value::as_str),
        Some("Ctrl+Alt+T")
    );
    assert_eq!(
        row.get("vendorMetadata").and_then(toml::Value::as_str),
        Some("keep-me")
    );
    assert!(row.get("linuxBinding").is_none());
}

#[tokio::test]
async fn optional_keybinding_fields_roundtrip_explicit_empty_values() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let source = r#"
schema_version = 1
themeMode = "dark"
interfaceDensity = "compact"
keybindings = [{ action = "terminal.paste", label = "Paste", description = "", binding = "", windowsBinding = "Ctrl+V", macBinding = "Cmd+V", scope = "terminal", editable = true }]
"#;
    store
        .write(ConfigDocumentPath::Settings, source.to_owned(), None)
        .await
        .unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));
    let loaded = service.load_settings().await.unwrap();
    assert_eq!(loaded.settings.keybindings[0].linux_binding, None);

    let mut changed = loaded.settings.clone();
    changed.keybindings[0].linux_binding = Some(String::new());
    service
        .save_settings(changed, loaded.revision)
        .await
        .unwrap();

    let saved = store
        .read(ConfigDocumentPath::Settings)
        .await
        .unwrap()
        .unwrap();
    let parsed = toml::from_str::<toml::Value>(&saved.source).unwrap();
    let row = parsed
        .get("keybindings")
        .and_then(toml::Value::as_array)
        .and_then(|rows| rows.first())
        .unwrap();
    assert_eq!(
        row.get("linuxBinding").and_then(toml::Value::as_str),
        Some("")
    );
    let reloaded = service.load_settings().await.unwrap();
    assert_eq!(
        reloaded.settings.keybindings[0].linux_binding.as_deref(),
        Some("")
    );
}

#[tokio::test]
async fn typed_settings_save_rejects_stale_revision_without_overwrite() {
    let temp = TemporaryConfigRoot::new();
    let store = ConfigurationStore::initialize(&temp.0).unwrap();
    let service = PreferencesService::new(Arc::new(store.clone()));
    let initial = service.load_settings().await.unwrap();
    let mut first = initial.settings.clone();
    first.theme_mode = ThemeMode::Dark;
    let saved = service
        .save_settings(first, initial.revision)
        .await
        .unwrap();
    let external_source =
        "schema_version = 1\nthemeMode = \"light\"\ninterfaceDensity = \"compact\"\n";
    store
        .write(
            ConfigDocumentPath::Settings,
            external_source.to_owned(),
            saved.revision.clone(),
        )
        .await
        .unwrap();

    assert!(
        service
            .save_settings(SettingsSnapshot::default(), saved.revision)
            .await
            .is_err()
    );
    let source = fs::read_to_string(temp.0.join("settings.toml")).unwrap();
    assert_eq!(source, external_source);
}

struct FixtureShellProvider;

impl DefaultLocalShellProvider for FixtureShellProvider {
    fn resolve_default(&self) -> Result<LocalSessionTarget, AppError> {
        Ok(LocalSessionTarget {
            program: OsString::from("fallback-shell"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        })
    }
}
