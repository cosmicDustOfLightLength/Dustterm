
use std::{fs, path::PathBuf, sync::Arc};

use dustterm_application::{
    connections::{
        HostConnectionRepository,
        management::{
            HostAuthenticationMode, HostDraft, HostManagementRepository, HostManagementService,
            HostSftpOptions,
        },
    },
    data_migration::{DataMigrationOutcome, DataMigrationRepository},
};
use dustterm_domain::{
    connections::{HostEndpoint, RemoteProtocol, SshAuthentication, SshHostKeyPolicy},
    identity::HostId,
    preferences::ConfigurationMode,
    sessions::{
        SerialDataBits, SerialFlowControl, SerialParity, SerialSessionTarget, SerialStopBits,
    },
};
use dustterm_infrastructure::{
    configuration::ConfigurationStore, connections::management::HostConfigurationRepository,
    data_migration::FileDataMigrationRepository,
};
use tempfile::tempdir;

const LEGACY_SERIAL_HOST: &str =
    include_str!("../../../tests/fixtures/configuration/host-schema-v2-serial-migration.toml");
const CURRENT_SERIAL_HOST: &str =
    include_str!("../../../tests/fixtures/configuration/host-schema-v3-serial.toml");

#[tokio::test]
async fn host_advanced_options_round_trip_through_current_configuration() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let id = HostId::parse("host-options").unwrap();
    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    draft.connect_timeout_ms = 45_000;
    draft.keepalive_interval_ms = None;
    draft.terminal_options.term = Some("screen-256color".to_owned());
    draft.terminal_options.initial_working_directory = Some("/srv/work".to_owned());
    draft.note = Some("Test text \n:".to_owned());
    draft.sftp_options.local_start_directory = Some(root.path().to_path_buf());
    draft.sftp_options.remote_start_directory = Some("/srv/files".to_owned());
    draft.sftp_options.enabled = false;
    draft.sftp_options.preserve_mtime = false;
    draft.sftp_options.follow_source_symlinks = true;
    draft.sftp_options.concurrency = Some(3);
    let saved = service
        .save_host(draft.clone(), None)
        .await
        .unwrap();
    assert_eq!(saved.connect_timeout_ms, 45_000);
    assert_eq!(saved.keepalive_interval_ms, None);
    assert_eq!(saved.terminal_options, draft.terminal_options);
    assert_eq!(saved.sftp_options, draft.sftp_options);
    assert_eq!(saved.note, draft.note);
    let path = root.path().join("hosts/host-options.toml");
    let raw = fs::read_to_string(&path).unwrap();
    let parsed: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(
        parsed["ssh_options"]["terminal"]["connect_timeout_seconds"].as_integer(),
        Some(45)
    );
    assert_eq!(
        parsed["ssh_options"]["terminal"]["keepalive_seconds"].as_integer(),
        Some(0)
    );
    assert_eq!(
        parsed["ssh_options"]["sftp"]["concurrency"].as_integer(),
        Some(3)
    );
    assert_eq!(parsed["note"].as_str(), draft.note.as_deref());
    draft.name = "Renamed without losing options".to_owned();
    let updated = service
        .save_host(draft, Some(saved.revision.clone()))
        .await
        .unwrap();
    let readback = repository
        .load_host(&id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(readback, updated);

    for broken in [
        raw.replace("concurrency = 3", "concurrency = 0"),
        raw.replace("keepalive_seconds = 0", "keepalive_seconds = 601"),
    ] {
        fs::write(&path, &broken).unwrap();
        let invalid = ConfigurationStore::initialize(root.path()).unwrap();
        assert_eq!(
            invalid.recovery_state().mode,
            ConfigurationMode::ReadOnlyRecovery
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }
}

#[tokio::test]
async fn ssh_terminal_security_options_roundtrip_and_legacy_defaults() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let id = HostId::parse("ssh-options-contract").unwrap();
    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "example.invalid".into(),
        port: 22,
        username: "user".into(),
    };
    draft.terminal_options.forward_agent = true;
    draft.terminal_options.host_key_policy = SshHostKeyPolicy::Strict;
    let saved = service
        .save_host(draft.clone(), None)
        .await
        .unwrap();
    let profile = repository.load(&id).await.unwrap();
    assert!(profile.forward_agent);
    assert_eq!(profile.host_key_policy, SshHostKeyPolicy::Strict);
    let path = root.path().join("hosts/ssh-options-contract.toml");
    let raw = fs::read_to_string(&path).unwrap();
    let parsed: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(
        parsed["ssh_options"]["terminal"]["forward_agent"].as_bool(),
        Some(true)
    );
    assert_eq!(
        parsed["ssh_options"]["terminal"]["host_key_policy"].as_str(),
        Some("strict")
    );
    draft.name = "Keep option".into();
    let updated = service
        .save_host(draft.clone(), Some(saved.revision))
        .await
        .unwrap();
    assert!(updated.terminal_options.forward_agent);
    assert_eq!(
        updated.terminal_options.host_key_policy,
        SshHostKeyPolicy::Strict
    );

    let legacy = raw
        .replace("forward_agent = true\n", "")
        .replace("host_key_policy = \"strict\"\n", "");
    assert_ne!(legacy, raw);
    fs::write(&path, &legacy).unwrap();
    let reopened = ConfigurationStore::initialize(root.path()).unwrap();
    assert_eq!(reopened.recovery_state().mode, ConfigurationMode::ReadWrite);
    let old_repository = HostConfigurationRepository::new(reopened);
    let old_profile = old_repository.load(&id).await.unwrap();
    assert!(!old_profile.forward_agent);
    assert_eq!(old_profile.host_key_policy, SshHostKeyPolicy::AutoTrust);
    assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
    let old_host = old_repository
        .load_host(&id)
        .await
        .unwrap()
        .unwrap();
    draft.terminal_options.forward_agent = false;
    draft.terminal_options.host_key_policy = SshHostKeyPolicy::AutoTrust;
    HostManagementService::new(Arc::new(old_repository))
        .save_host(draft, Some(old_host.revision))
        .await
        .unwrap();
    let defaults: toml::Value =
        toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        defaults["ssh_options"]["terminal"]["forward_agent"].as_bool(),
        Some(false)
    );
    assert_eq!(
        defaults["ssh_options"]["terminal"]["host_key_policy"].as_str(),
        Some("autoTrust")
    );

    for broken in [
        raw.replace("forward_agent = true", "forward_agent = 1"),
        raw.replace(
            "host_key_policy = \"strict\"",
            "host_key_policy = \"unknown\"",
        ),
        raw.replace("host_key_policy = \"strict\"", "host_key_policy = true"),
    ] {
        assert_ne!(broken, raw);
        fs::write(&path, &broken).unwrap();
        let invalid = ConfigurationStore::initialize(root.path()).unwrap();
        assert_eq!(
            invalid.recovery_state().mode,
            ConfigurationMode::ReadOnlyRecovery
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }
}

#[tokio::test]
async fn omitted_sftp_options_read_as_current_defaults() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let host_id = HostId::parse("sftp-defaults").unwrap();
    let mut draft = serial_draft(host_id.clone(), Vec::new());
    draft.name = "Synthetic SSH host".to_owned();
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    draft.sftp_options = HostSftpOptions {
        local_start_directory: Some(root.path().join("initial-local")),
        remote_start_directory: Some("/srv/initial-remote".to_owned()),
        preserve_mtime: false,
        follow_source_symlinks: true,
        concurrency: Some(3),
        ..HostSftpOptions::default()
    };
    service
        .save_host(draft, None)
        .await
        .unwrap();

    let path = root.path().join("hosts/sftp-defaults.toml");
    let source = fs::read_to_string(&path).unwrap();
    let mut parsed: toml::Value = toml::from_str(&source).unwrap();
    let sftp = parsed
        .get_mut("ssh_options")
        .and_then(toml::Value::as_table_mut)
        .and_then(|ssh| ssh.get_mut("sftp"))
        .and_then(toml::Value::as_table_mut)
        .unwrap();
    for field in [
        "local_start_directory",
        "remote_start_directory",
        "preserve_mtime",
        "follow_source_symlinks",
        "concurrency",
    ] {
        assert!(
            sftp.remove(field).is_some(),
            "writer fixture must contain {field} before omission"
        );
    }
    let source_without_options = toml::to_string(&parsed).unwrap();
    assert!(source_without_options.contains("auth_type = \"agent\""));
    assert!(!source_without_options.contains("password ="));
    assert!(!source_without_options.contains("secret_ref"));
    assert!(!source_without_options.contains("inline_private_key"));
    fs::write(&path, source_without_options).unwrap();

    let reloaded = ConfigurationStore::initialize(root.path()).unwrap();
    assert_eq!(reloaded.recovery_state().mode, ConfigurationMode::ReadWrite);
    let reloaded_repository = HostConfigurationRepository::new(reloaded);
    let host = reloaded_repository
        .load_host(&host_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(host.sftp_options, HostSftpOptions::default());
    assert_eq!(host.authentication_mode, HostAuthenticationMode::Agent);
    assert_eq!(host.note, None);
}

#[tokio::test]
async fn sftp_only_legacy_disabled_flag_is_normalized_on_read_and_explicit_save() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let host_id = HostId::parse("sftp-legacy-disabled").unwrap();
    let mut draft = serial_draft(host_id.clone(), Vec::new());
    draft.name = "SFTP only host".to_owned();
    draft.protocol = RemoteProtocol::Sftp;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "sftp.example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    let created = service
        .save_host(draft.clone(), None)
        .await
        .expect("save SFTP-only host");
    assert!(created.sftp_options.enabled);
    drop(service);
    drop(repository);

    let path = root.path().join("hosts/sftp-legacy-disabled.toml");
    let source = fs::read_to_string(&path).expect("read saved host");
    let mut document: toml::Value = toml::from_str(&source).expect("parse saved host");
    document["ssh_options"]["sftp"]["enabled"] = toml::Value::Boolean(false);
    let legacy_source = toml::to_string(&document).expect("serialize legacy host");
    fs::write(&path, &legacy_source).expect("write legacy configuration flag");

    let reopened = ConfigurationStore::initialize(root.path()).expect("legacy config is readable");
    let repository = HostConfigurationRepository::new(reopened);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let loaded = repository
        .load_host(&host_id)
        .await
        .expect("load legacy SFTP-only host")
        .expect("host exists");
    assert!(HostSftpOptions::enabled_for(
        loaded.protocol,
        loaded.sftp_options.enabled
    ));
    let on_disk = fs::read_to_string(&path).expect("read source without automatic rewrite");
    assert_eq!(
        toml::from_str::<toml::Value>(&on_disk).expect("valid legacy TOML")["ssh_options"]["sftp"]
            ["enabled"]
            .as_bool(),
        Some(false)
    );

    draft.id = Some(host_id);
    draft.sftp_options.enabled = false;
    let updated = service
        .save_host(draft, Some(loaded.revision))
        .await
        .expect("explicit save normalizes SFTP-only capability");
    assert!(updated.sftp_options.enabled);
    let saved = fs::read_to_string(path).expect("read normalized host");
    assert_eq!(
        toml::from_str::<toml::Value>(&saved).expect("valid normalized TOML")["ssh_options"]["sftp"]["enabled"]
            .as_bool(),
        Some(true)
    );
}

#[tokio::test]
async fn host_note_round_trips_and_invalid_notes_enter_read_only_recovery() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let host_id = HostId::parse("host-note").unwrap();
    let mut draft = serial_draft(host_id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    let expected_note = "Build node \n: \t";
    draft.note = Some(expected_note.to_owned());

    let saved = service
        .save_host(draft.clone(), None)
        .await
        .unwrap();
    assert_eq!(saved.note.as_deref(), Some(expected_note));
    let path = root.path().join("hosts/host-note.toml");
    let raw = fs::read_to_string(&path).unwrap();
    let parsed: toml::Value = toml::from_str(&raw).unwrap();
    assert_eq!(parsed["note"].as_str(), Some(expected_note));
    assert_eq!(
        repository
            .load_host(&host_id)
            .await
            .unwrap()
            .unwrap()
            .note
            .as_deref(),
        Some(expected_note)
    );

    let mut blank_note = draft;
    blank_note.name = "renamed host".to_owned();
    blank_note.note = Some(" \n\t ".to_owned());
    let updated = service
        .save_host(blank_note, Some(saved.revision.clone()))
        .await
        .unwrap();
    assert_eq!(updated.note, None);
    let blank_raw = fs::read_to_string(&path).unwrap();
    let blank_parsed: toml::Value = toml::from_str(&blank_raw).unwrap();
    assert!(blank_parsed.get("note").is_none());

    for invalid_note in [
        "Medium".repeat(dustterm_application::connections::management::HOST_NOTE_MAX_CHARS + 1),
        "Test text \0".to_owned(),
    ] {
        let mut document: toml::Value = toml::from_str(&blank_raw).unwrap();
        document
            .as_table_mut()
            .unwrap()
            .insert("note".to_owned(), toml::Value::String(invalid_note));
        let invalid_source = toml::to_string(&document).unwrap();
        fs::write(&path, &invalid_source).unwrap();
        let invalid = ConfigurationStore::initialize(root.path()).unwrap();
        assert_eq!(
            invalid.recovery_state().mode,
            ConfigurationMode::ReadOnlyRecovery
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            invalid_source
        );
    }
}

fn serial_draft(id: HostId, tags: Vec<String>) -> HostDraft {
    HostDraft {
        icon: None,
        id: Some(id),
        group_id: None,
        name: "Synthetic serial console".to_owned(),
        note: None,
        protocol: RemoteProtocol::Serial,
        endpoint: HostEndpoint {
            host: "COM8".to_owned(),
            port: 0,
            username: String::new(),
        },
        authentication: None,
        authentication_mode: HostAuthenticationMode::Agent,
        serial: Some(SerialSessionTarget {
            device: PathBuf::from("COM8"),
            baud_rate: 57_600,
            data_bits: SerialDataBits::Seven,
            stop_bits: SerialStopBits::Two,
            parity: SerialParity::Even,
            flow_control: SerialFlowControl::Software,
        }),
        tags,
        sort_order: 3,
        alive_check: None,
        connect_timeout_ms: 30_000,
        keepalive_interval_ms: Some(60_000),
        terminal_options: Default::default(),
        sftp_options: Default::default(),
    }
}

#[tokio::test]
async fn current_writer_and_reader_keep_serial_data_in_the_typed_table() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store.clone());
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let host_id = HostId::parse("serial-writer").unwrap();

    let mut mismatched_endpoint = serial_draft(host_id.clone(), Vec::new());
    mismatched_endpoint.endpoint.host = "COM99".to_owned();
    assert!(
        service.save_host(mismatched_endpoint, None).await.is_err(),
    );

    assert!(
        service
            .save_host(
                serial_draft(host_id.clone(), vec!["serial-baud:9600".to_owned()]),
                None,
            )
            .await
            .is_err()
    );
    let host_path = root.path().join("hosts/serial-writer.toml");
    assert!(!host_path.exists());

    let saved = service
        .save_host(
            serial_draft(
                host_id.clone(),
                vec![
                    "lab".to_owned(),
                    "favorite".to_owned(),
                    "FAVORITE".to_owned(),
                ],
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(saved.protocol, RemoteProtocol::Serial);
    assert_eq!(saved.endpoint.host, "COM8");
    assert_eq!(saved.endpoint.port, 0);
    assert!(saved.endpoint.username.is_empty());
    assert_eq!(
        saved.serial.as_ref().map(|serial| serial.baud_rate),
        Some(57_600)
    );

    let source = fs::read_to_string(&host_path).unwrap();
    let parsed: toml::Value = toml::from_str(&source).unwrap();
    assert_eq!(
        parsed
            .get("schema_version")
            .and_then(toml::Value::as_integer),
        Some(3)
    );
    assert!(parsed.get("host").is_none());
    assert!(parsed.get("port").is_none());
    assert!(parsed.get("username").is_none());
    assert_eq!(
        parsed
            .get("tags")
            .and_then(toml::Value::as_array)
            .unwrap()
            .iter()
            .filter_map(toml::Value::as_str)
            .collect::<Vec<_>>(),
        ["lab", "favorite", "FAVORITE"]
    );
    let readback = repository
        .load_host(&host_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(readback.serial, saved.serial);
    assert_eq!(readback.tags, ["lab", "favorite", "FAVORITE"]);
}

#[tokio::test]
async fn current_serial_fixture_reads_without_endpoint_duplication() {
    let root = tempdir().unwrap();
    fs::create_dir_all(root.path().join("hosts")).unwrap();
    let path = root.path().join("hosts/serial-current.toml");
    fs::write(&path, CURRENT_SERIAL_HOST).unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);

    let repository = HostConfigurationRepository::new(store);
    let host = repository
        .load_host(&HostId::parse("serial-current").unwrap())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(host.endpoint.host, "COM7");
    assert_eq!(host.endpoint.port, 0);
    assert!(host.endpoint.username.is_empty());
    assert_eq!(
        host.serial.as_ref().map(|serial| serial.device.clone()),
        Some(PathBuf::from("COM7"))
    );
    assert_eq!(host.tags, ["lab"]);
}

#[tokio::test]
async fn legacy_serial_migration_applies_and_current_reader_reads_back() {
    let root = tempdir().unwrap();
    fs::create_dir_all(root.path().join("hosts")).unwrap();
    let path = root.path().join("hosts/serial-legacy.toml");
    fs::write(&path, LEGACY_SERIAL_HOST).unwrap();

    let report = FileDataMigrationRepository::new(root.path().to_path_buf())
        .migrate()
        .unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    let migrated = fs::read_to_string(&path).unwrap();
    let parsed: toml::Value = toml::from_str(&migrated).unwrap();
    assert_eq!(
        parsed
            .get("schema_version")
            .and_then(toml::Value::as_integer),
        Some(3)
    );
    assert!(parsed.get("host").is_none());
    assert!(parsed.get("port").is_none());
    assert!(parsed.get("username").is_none());
    assert!(!migrated.contains("serial-flow:"));

    let store = ConfigurationStore::initialize(root.path()).unwrap();
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
    let repository = HostConfigurationRepository::new(store);
    let host = repository
        .load_host(&HostId::parse("serial-legacy").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(host.protocol, RemoteProtocol::Serial);
    assert_eq!(host.endpoint.host, "COM11");
    assert_eq!(
        host.serial.as_ref().map(|serial| serial.baud_rate),
        Some(115_200)
    );
    assert_eq!(
        host.serial.as_ref().map(|serial| serial.parity),
        Some(SerialParity::Even)
    );
    assert_eq!(host.tags, ["lab"]);
}

#[tokio::test]
async fn current_reader_rejects_legacy_serial_without_rewriting_it() {
    let root = tempdir().unwrap();
    fs::create_dir_all(root.path().join("hosts")).unwrap();
    let path = root.path().join("hosts/serial-legacy.toml");
    fs::write(&path, LEGACY_SERIAL_HOST).unwrap();
    let original = fs::read(&path).unwrap();

    let store = ConfigurationStore::initialize(root.path()).unwrap();

    assert_eq!(
        store.recovery_state().mode,
        ConfigurationMode::ReadOnlyRecovery
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let repository = HostConfigurationRepository::new(store);
    assert!(
        repository.list_hosts().await.is_err(),
    );
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[tokio::test]
async fn current_reader_rejects_serial_aliases_and_missing_fields() {
    let cases = [
        (
            "alias",
            CURRENT_SERIAL_HOST.replace("parity = \"none\"", "parity = \"N\""),
        ),
        (
            "missing",
            CURRENT_SERIAL_HOST.replace("flow_control = \"none\"", ""),
        ),
        (
            "reserved_tag",
            CURRENT_SERIAL_HOST.replace("tags = [\"lab\"]", "tags = [\"serial-parity:E\"]"),
        ),
        (
            "duplicate_endpoint",
            CURRENT_SERIAL_HOST.replace(
                "protocol = \"serial\"",
                "protocol = \"serial\"\nhost = \"COM7\"",
            ),
        ),
    ];

    for (name, source) in cases {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("hosts")).unwrap();
        let path = root.path().join("hosts/serial-current.toml");
        fs::write(&path, &source).unwrap();

        let store = ConfigurationStore::initialize(root.path()).unwrap();
        assert_eq!(
            store.recovery_state().mode,
            ConfigurationMode::ReadOnlyRecovery,
            "{name} current serial must block configuration writes"
        );
        let repository = HostConfigurationRepository::new(store);
        assert!(
            repository
                .load_host(&HostId::parse("serial-current").unwrap())
                .await
                .is_err(),
            "{name} current serial must fail closed"
        );
        assert_eq!(fs::read(&path).unwrap(), source.as_bytes());
    }
}

#[tokio::test]
async fn current_nonserial_host_rejects_serial_table() {
    let root = tempdir().unwrap();
    fs::create_dir_all(root.path().join("hosts")).unwrap();
    let path = root.path().join("hosts/ssh-invalid.toml");
    let source = concat!(
        "schema_version = 3\nprotocol = \"ssh\"\nid = \"ssh-invalid\"\n",
        "name = \"Invalid SSH\"\nhost = \"example.test\"\nport = 22\n",
        "username = \"user\"\nauth_type = \"agent\"\ntags = []\n",
        "sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n",
        "[serial]\ndevice = \"COM7\"\nbaud_rate = 9600\n",
        "data_bits = 8\nstop_bits = 1\nparity = \"none\"\nflow_control = \"none\"\n",
    );
    fs::write(&path, source).unwrap();

    let store = ConfigurationStore::initialize(root.path()).unwrap();
    assert_eq!(
        store.recovery_state().mode,
        ConfigurationMode::ReadOnlyRecovery
    );
    let repository = HostConfigurationRepository::new(store);
    assert!(
        repository
            .load_host(&HostId::parse("ssh-invalid").unwrap())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), source.as_bytes());
}

#[tokio::test]
async fn no_auth_host_round_trip_without_credential_references() {
    let root = tempdir().expect("isolated root");
    let store = ConfigurationStore::initialize(root.path()).expect("store");
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let host_id = HostId::parse("no-auth-host").expect("valid id");
    let mut draft = serial_draft(host_id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.name = "No auth host".to_owned();
    draft.endpoint = HostEndpoint {
        host: "files.example.invalid".to_owned(),
        port: 22,
        username: "anonymous".to_owned(),
    };
    draft.authentication = Some(SshAuthentication::NoAuth);
    draft.authentication_mode = HostAuthenticationMode::NoAuth;

    let saved = service
        .save_host(draft, None)
        .await
        .expect("save no-auth host");
    assert_eq!(saved.authentication_mode, HostAuthenticationMode::NoAuth);
    assert_eq!(saved.authentication, Some(SshAuthentication::NoAuth));
    let path = root.path().join("hosts/no-auth-host.toml");
    let source = fs::read_to_string(&path).expect("read saved host");
    assert_eq!(
        source.matches("auth_type = \"none\"").count(),
        1,
        "{source}"
    );
    for forbidden in ["credential_ref", "secret_ref", "key_passphrase_ref"] {
        assert!(
            !source.contains(forbidden),
            "no-auth host must not write {forbidden}"
        );
    }
    let reloaded = repository
        .load_host(&host_id)
        .await
        .expect("reload no-auth host")
        .expect("host exists");
    assert_eq!(reloaded.authentication_mode, HostAuthenticationMode::NoAuth);
    assert_eq!(reloaded.authentication, Some(SshAuthentication::NoAuth));
}

#[tokio::test]
async fn invalid_no_auth_and_auth_type_values_are_rejected_without_rewrite() {
    let cases = [
        (
            "ssh",
            22,
            "auth_type = \"none\"\nsecret_ref = \"credential:kerminal:ssh:invalid-none:target:password:v1\"\n",
        ),
        (
            "ssh",
            22,
            "auth_type = \"none\"\ncredential_ref = \"/tmp/key\"\n",
        ),
        (
            "ssh",
            22,
            "auth_type = \"none\"\nkey_passphrase_ref = \"credential:kerminal:ssh:invalid-none:target:key-passphrase:v1\"\n",
        ),
        ("telnet", 23, "auth_type = \"none\"\n"),
        ("ssh", 22, "auth_type = \"bogus\"\n"),
    ];
    for (protocol, port, auth_fields) in cases {
        let root = tempdir().expect("isolated root");
        fs::create_dir_all(root.path().join("hosts")).expect("hosts dir");
        let path = root.path().join("hosts/invalid-none.toml");
        let source = format!(
            "schema_version = 3\nprotocol = \"{protocol}\"\nid = \"invalid-none\"\nname = \"Invalid\"\nhost = \"example.invalid\"\nport = {port}\nusername = \"user\"\n{auth_fields}sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n"
        );
        fs::write(&path, &source).expect("write invalid host");
        let store = ConfigurationStore::initialize(root.path()).expect("initialize recovery store");
        assert_eq!(
            store.recovery_state().mode,
            ConfigurationMode::ReadOnlyRecovery,
            "{protocol} case must be rejected"
        );
        let repository = HostConfigurationRepository::new(store);
        assert!(
            repository
                .load_host(&HostId::parse("invalid-none").expect("id"))
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).expect("read unchanged"), source);
    }
}

#[tokio::test]
async fn invalid_private_key_paths_are_rejected_without_rewrite() {
    let host_cases = [
        (
            "auth_type = \"key\"\ncredential_ref = \"   \"\n",
            "host blank path",
        ),
        (
            "auth_type = \"key\"\ncredential_ref = \"/tmp/\\u0001key\"\n",
            "host control character path",
        ),
    ];
    for (auth_fields, reason) in host_cases {
        let root = tempdir().expect("isolated root");
        fs::create_dir_all(root.path().join("hosts")).expect("hosts dir");
        let path = root.path().join("hosts/invalid-key-path.toml");
        let source = format!(
            "schema_version = 3\nprotocol = \"ssh\"\nid = \"invalid-key-path\"\nname = \"Invalid Key Path\"\nhost = \"example.invalid\"\nport = 22\nusername = \"user\"\n{auth_fields}sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n"
        );
        fs::write(&path, &source).expect("write invalid host");
        let store = ConfigurationStore::initialize(root.path()).expect("initialize recovery store");
        assert_eq!(
            store.recovery_state().mode,
            ConfigurationMode::ReadOnlyRecovery,
            "{reason}"
        );
        let repository = HostConfigurationRepository::new(store);
        assert!(
            repository
                .load_host(&HostId::parse("invalid-key-path").expect("id"))
                .await
                .is_err(),
            "{reason}"
        );
        assert_eq!(fs::read_to_string(&path).expect("read unchanged"), source);
    }
}

#[tokio::test]
async fn key_host_without_private_key_material_remains_editable() {
    let root = tempdir().expect("isolated root");
    let store = ConfigurationStore::initialize(root.path()).expect("store");
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let id = HostId::parse("empty-key-material").expect("valid id");
    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.name = "Empty Key Material".to_owned();
    draft.endpoint = HostEndpoint {
        host: "key.example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    draft.authentication = Some(SshAuthentication::PrivateKey {
        path: None,
        secret: None,
        passphrase: None,
    });
    draft.authentication_mode = HostAuthenticationMode::PrivateKey;
    let saved = service
        .save_host(draft.clone(), None)
        .await
        .expect("save empty key material host");
    assert_eq!(
        saved.authentication_mode,
        HostAuthenticationMode::PrivateKey
    );
    assert_eq!(
        saved.authentication,
        Some(SshAuthentication::PrivateKey {
            path: None,
            secret: None,
            passphrase: None,
        })
    );
    let path = root.path().join("hosts/empty-key-material.toml");
    let source = fs::read_to_string(&path).expect("read saved host");
    assert!(source.contains("auth_type = \"key\""));
    for absent in ["credential_ref", "secret_ref", "key_passphrase_ref"] {
        assert!(!source.contains(absent), "{absent} must stay absent");
    }
    let loaded = repository
        .load_host(&id)
        .await
        .expect("reload empty key host")
        .expect("host exists");
    assert_eq!(
        loaded.authentication,
        Some(SshAuthentication::PrivateKey {
            path: None,
            secret: None,
            passphrase: None,
        })
    );
    draft.name = "Edited Empty Key Material".to_owned();
    let edited = service
        .save_host(draft, Some(loaded.revision))
        .await
        .expect("edit empty key material host");
    assert_eq!(edited.name, "Edited Empty Key Material");
    assert_eq!(
        edited.authentication,
        Some(SshAuthentication::PrivateKey {
            path: None,
            secret: None,
            passphrase: None,
        })
    );
}

/// Hosts saved with a proxy or jump hosts still open; the next save drops the unused sections.
#[tokio::test]
async fn old_proxy_and_jump_hosts_are_ignored_and_removed_on_save() {
    let root = tempdir().expect("isolated root");
    let store = ConfigurationStore::initialize(root.path()).expect("store");
    let repository = HostConfigurationRepository::new(store.clone());
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let id = HostId::parse("old-jump").expect("valid id");
    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "files.example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    draft.authentication = Some(SshAuthentication::Agent);
    draft.authentication_mode = HostAuthenticationMode::Agent;
    service.save_host(draft.clone(), None).await.expect("save");

    let path = root.path().join("hosts/old-jump.toml");
    let source = fs::read_to_string(&path).expect("saved host");
    assert!(!source.contains("jump_hosts") && !source.contains("proxy"), "{source}");
    fs::write(
        &path,
        format!("{source}\n[ssh_options.proxy]\nprotocol = \"socks5\"\nhost = \"proxy.invalid\"\nport = 1080\nusername = \"old\"\n\n[[ssh_options.jump_hosts]]\nname = \"relay\"\nhost = \"relay.invalid\"\nauth_type = \"agent\"\n"),
    )
    .expect("add an old jump host");

    let store = ConfigurationStore::initialize(root.path()).expect("reopen");
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
    let service =
        HostManagementService::new(Arc::new(HostConfigurationRepository::new(store)));
    let loaded = service.load_host(&id).await.expect("load").expect("host exists");
    assert_eq!(loaded.endpoint.host, "files.example.invalid");
    service
        .save_host(draft, Some(loaded.revision))
        .await
        .expect("save again");
    let source = fs::read_to_string(&path).expect("saved host");
    assert!(!source.contains("jump_hosts") && !source.contains("proxy"), "{source}");
}

/// Remote desktop hosts from older versions are left out of the lists, their files stay as they
/// were, and the unused options disappear from other hosts on the next save.
#[tokio::test]
async fn old_remote_desktop_hosts_are_skipped_and_kept_on_disk() {
    let root = tempdir().expect("isolated root");
    let store = ConfigurationStore::initialize(root.path()).expect("store");
    let service =
        HostManagementService::new(Arc::new(HostConfigurationRepository::new(store.clone())));
    let id = HostId::parse("shell").expect("valid id");
    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.protocol = RemoteProtocol::Ssh;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "files.example.invalid".to_owned(),
        port: 22,
        username: "user".to_owned(),
    };
    draft.authentication = Some(SshAuthentication::Agent);
    draft.authentication_mode = HostAuthenticationMode::Agent;
    service.save_host(draft.clone(), None).await.expect("save");

    let ssh_path = root.path().join("hosts/shell.toml");
    let source = fs::read_to_string(&ssh_path).expect("saved host");
    let options = "\n[rdp_options]\nclient_mode = \"embedded\"\nfullscreen = true\n";
    let desktop = source
        .replace("\"shell\"", "\"desktop\"")
        .replace("protocol = \"ssh\"", "protocol = \"rdp\"")
        + options;
    assert!(desktop.contains("\"desktop\"") && desktop.contains("\"rdp\""));
    let desktop_path = root.path().join("hosts/desktop.toml");
    fs::write(&desktop_path, &desktop).expect("old remote desktop host");
    fs::write(&ssh_path, source + options).expect("old options");

    let store = ConfigurationStore::initialize(root.path()).expect("reopen");
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
    let service =
        HostManagementService::new(Arc::new(HostConfigurationRepository::new(store)));
    let hosts = service.list_hosts().await.expect("list");
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].id, id);
    let desktop_id = HostId::parse("desktop").expect("valid id");
    assert!(service.load_host(&desktop_id).await.expect("load").is_none());

    service
        .save_host(draft, Some(hosts[0].revision.clone()))
        .await
        .expect("save again");
    assert!(!fs::read_to_string(&ssh_path).expect("host").contains("rdp_options"));
    assert_eq!(fs::read_to_string(&desktop_path).expect("kept"), desktop);
}

#[tokio::test]
async fn the_chosen_icon_is_saved_copied_and_removed() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let service = HostManagementService::new(Arc::new(HostConfigurationRepository::new(store)));
    let id = HostId::parse("with-icon").unwrap();
    let path = root.path().join("hosts/with-icon.toml");

    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.icon = Some("../router".to_owned());
    assert!(service.save_host(draft.clone(), None).await.is_err());

    draft.icon = Some("radio-tower".to_owned());
    let saved = service.save_host(draft.clone(), None).await.unwrap();
    assert!(fs::read_to_string(&path).unwrap().contains("icon = \"radio-tower\""));
    let loaded = service.load_host(&id).await.unwrap().unwrap();
    assert_eq!(loaded.icon.as_deref(), Some("radio-tower"));
    let copy = service.draft_for_copy(&id, "Copy".to_owned()).await.unwrap();
    assert_eq!(copy.icon, loaded.icon);

    draft.icon = None;
    let saved = service.save_host(draft, Some(saved.revision)).await.unwrap();
    assert_eq!(saved.icon, None);
    assert!(!fs::read_to_string(&path).unwrap().contains("icon = "));
}

#[tokio::test]
async fn the_alive_check_is_off_until_it_is_chosen_for_a_host() {
    use dustterm_application::connections::reachability::{AliveCheck, AliveCheckMethod};

    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let service = HostManagementService::new(Arc::new(HostConfigurationRepository::new(store)));
    let id = HostId::parse("watched").unwrap();
    let path = root.path().join("hosts/watched.toml");

    let mut draft = serial_draft(id.clone(), Vec::new());
    draft.alive_check = Some(AliveCheck::new(AliveCheckMethod::Ping));
    assert!(service.save_host(draft.clone(), None).await.is_err());

    draft.protocol = RemoteProtocol::Telnet;
    draft.serial = None;
    draft.endpoint = HostEndpoint {
        host: "192.0.2.1".to_owned(),
        port: 23,
        username: String::new(),
    };
    draft.alive_check = None;
    let mut revision = service.save_host(draft.clone(), None).await.unwrap().revision;
    assert!(!fs::read_to_string(&path).unwrap().contains("alive_check"));
    for method in [
        AliveCheckMethod::Ping,
        AliveCheckMethod::Port,
        AliveCheckMethod::PingOrPort,
    ] {
        draft.alive_check = Some(AliveCheck {
            method,
            interval_seconds: 300,
        });
        revision = service
            .save_host(draft.clone(), Some(revision))
            .await
            .unwrap()
            .revision;
        let loaded = service.load_host(&id).await.unwrap().unwrap();
        assert_eq!(loaded.alive_check, draft.alive_check);
    }
    draft.alive_check = Some(AliveCheck {
        method: AliveCheckMethod::Ping,
        interval_seconds: 1,
    });
    assert!(service.save_host(draft.clone(), Some(revision.clone())).await.is_err());
    draft.alive_check = None;
    service.save_host(draft, Some(revision)).await.unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("alive_check"));
}
