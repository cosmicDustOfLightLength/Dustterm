
use std::{fs, path::Path};

use crate::storage::CommitMode;
use dustterm_application::PublicErrorCode;
use dustterm_application::connections::management::HostDocumentRevision;
use dustterm_domain::{
    identity::HostId,
    preferences::{ConfigRevision, ConfigurationMode},
};

use super::*;

fn groups_source() -> String {
    concat!(
        "schema_version = 1\n",
        "\n[[groups]]\n",
        "id = \"old\"\nname = \"Old\"\nsort_order = 0\n",
        "created_at = \"1\"\nupdated_at = \"1\"\n",
        "\n[[groups]]\n",
        "id = \"dest\"\nname = \"Destination\"\nsort_order = 1\n",
        "created_at = \"1\"\nupdated_at = \"1\"\n",
    )
    .to_owned()
}

fn host_source(id: &str, group_id: Option<&str>) -> String {
    let group = group_id
        .map(|group_id| format!("group_id = \"{group_id}\"\n"))
        .unwrap_or_default();
    format!(
        "schema_version = 3\nprotocol = \"ssh\"\nid = \"{id}\"\n{group}name = \"Synthetic\"\nhost = \"example.invalid\"\nport = 22\nusername = \"tester\"\nauth_type = \"agent\"\nsort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n# retained extension\ncustom_field = \"preserve-me\"\n"
    )
}

fn initialized_store() -> (tempfile::TempDir, ConfigurationStore) {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("hosts")).unwrap();
    fs::write(temp.path().join("hosts/groups.toml"), groups_source())
        .unwrap();
    fs::write(
        temp.path().join("hosts/server-a.toml"),
        host_source("server-a", Some("old")),
    )
    .unwrap();
    let store = ConfigurationStore::initialize(temp.path()).unwrap();
    (temp, store)
}

fn expected_host_revisions(root: &Path) -> Vec<HostDocumentRevision> {
    let source = fs::read_to_string(root.join("hosts/server-a.toml")).unwrap();
    vec![HostDocumentRevision {
        host_id: HostId::parse("server-a").unwrap(),
        revision: revision_for(&source),
    }]
}

#[test]
fn group_delete_reassigns_hosts_and_preserves_extensions() {
    let (temp, store) = initialized_store();
    let groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let hosts = expected_host_revisions(temp.path());

    let receipt = store
        .delete_host_group_and_reassign(
            "old".to_owned(),
            Some("dest".to_owned()),
            groups.revision,
            hosts,
        )
        .unwrap();

    let updated_host =
        fs::read_to_string(temp.path().join("hosts/server-a.toml")).unwrap();
    assert!(updated_host.contains("group_id = \"dest\""));
    assert!(updated_host.contains("custom_field = \"preserve-me\""));
    let remaining_groups = parse_group_ids(&receipt.groups.source).unwrap();
    assert!(!remaining_groups.contains("old"));
    assert!(remaining_groups.contains("dest"));
    assert_eq!(receipt.reassigned_hosts, 1);
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
}

#[test]
fn group_delete_rejects_incomplete_host_snapshot() {
    let (temp, store) = initialized_store();
    let groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let host_before = fs::read(temp.path().join("hosts/server-a.toml")).unwrap();

    let error = store
        .delete_host_group_and_reassign("old".to_owned(), None, groups.revision, Vec::new())
        .unwrap_err();

    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(
        fs::read(temp.path().join("hosts/server-a.toml")).unwrap(),
        host_before
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/groups.toml")).unwrap(),
        groups_source()
    );
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
}

#[test]
fn group_delete_checks_and_reassigns_local_host_revisions() {
    let (temp, store) = initialized_store();
    let groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let hosts = expected_host_revisions(temp.path());
    let local = concat!(
        "schema_version = 3\nprotocol = \"local\"\nid = \"local-a\"\n",
        "group_id = \"old\"\nname = \"Local A\"\nsort_order = 0\n",
        "created_at = \"1\"\nupdated_at = \"1\"\n",
        "[local]\nshell = \"fixture-shell\"\nargs = []\n",
    );
    fs::write(temp.path().join("hosts/local-a.toml"), local).unwrap();
    let before = [
        "hosts/groups.toml",
        "hosts/server-a.toml",
        "hosts/local-a.toml",
    ]
    .map(|path| {
        (
            path,
            fs::read(temp.path().join(path)).unwrap(),
        )
    });

    for destination in [None, Some("dest".to_owned())] {
        let error = store
            .delete_host_group_and_reassign(
                "old".to_owned(),
                destination,
                groups.revision.clone(),
                hosts.clone(),
            )
            .unwrap_err();
        assert_eq!(error.public_code(), PublicErrorCode::Conflict);
        for (path, bytes) in &before {
            assert_eq!(&fs::read(temp.path().join(path)).unwrap(), bytes);
        }
        assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
    }

    let mut hosts = hosts;
    hosts.push(HostDocumentRevision {
        host_id: HostId::parse("local-a").unwrap(),
        revision: revision_for(local),
    });
    let receipt = store
        .delete_host_group_and_reassign(
            "old".to_owned(),
            Some("dest".to_owned()),
            groups.revision,
            hosts,
        )
        .unwrap();
    assert_eq!(receipt.reassigned_hosts, 2);
    assert!(
        !parse_group_ids(&receipt.groups.source)
            .unwrap()
            .contains("old")
    );
    let local = fs::read_to_string(temp.path().join("hosts/local-a.toml")).unwrap();
    assert!(local.contains("group_id = \"dest\""));
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
}

#[test]
fn group_delete_preserves_inline_table_array_encoding() {
    let source = concat!(
        "schema_version = 1\n",
        "groups = [\n",
        "  { id = \"old\", name = \"Old\", sort_order = 0, created_at = \"1\", updated_at = \"1\" },\n",
        "  { id = \"dest\", name = \"Destination\", sort_order = 1, created_at = \"1\", updated_at = \"1\" },\n",
        "]\n",
    );

    let updated = remove_group_from_source(source, "old").unwrap();
    let ids = parse_group_ids(&updated).unwrap();

    assert!(!ids.contains("old"));
    assert!(ids.contains("dest"));
    assert!(updated.contains("groups = ["));
}

#[test]
fn host_delete_uses_compare_and_swap_revision() {
    let (temp, store) = initialized_store();
    let host_id = HostId::parse("server-a").unwrap();
    let original = fs::read_to_string(temp.path().join("hosts/server-a.toml")).unwrap();
    let stale = ConfigRevision::from_sha256("0".repeat(64));

    let error = store
        .delete_host_document(&host_id, &stale)
        .unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/server-a.toml")).unwrap(),
        original
    );

    assert!(
        store
            .delete_host_document(&host_id, &revision_for(&original))
            .unwrap()
    );
    assert!(!temp.path().join("hosts/server-a.toml").exists());
}

#[test]
fn startup_replays_partially_applied_group_journal() {
    let (temp, store) = initialized_store();
    let original_groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let original_host =
        fs::read_to_string(temp.path().join("hosts/server-a.toml")).unwrap();
    let after_host = rewrite_host_group(&original_host, Some("dest")).unwrap();
    let after_groups = remove_group_from_source(&original_groups.source, "old").unwrap();
    let journal = HostGroupJournal {
        schema_version: 1,
        operation: HostGroupOperation {
            deleted_group_id: "old".to_owned(),
            destination_group_id: Some("dest".to_owned()),
            delete_hosts: false,
        },
        entries: vec![
            HostGroupJournalEntry {
                relative_path: "hosts/server-a.toml".to_owned(),
                before_revision: revision_for(&original_host).as_str().to_owned(),
                after_source: Some(after_host.clone()),
            },
            HostGroupJournalEntry {
                relative_path: "hosts/groups.toml".to_owned(),
                before_revision: original_groups.revision.as_str().to_owned(),
                after_source: Some(after_groups.clone()),
            },
        ],
    };
    write_host_group_journal(temp.path(), &journal).unwrap();
    crate::configuration::atomic_replace(
        temp.path(),
        Path::new("hosts/server-a.toml"),
        after_host.as_bytes(),
        || Ok(CommitMode::ReplaceExisting),
    )
    .unwrap();

    recover_host_group_transaction(temp.path(), &store.inner.storage)
        .unwrap();

    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/server-a.toml")).unwrap(),
        after_host
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/groups.toml")).unwrap(),
        after_groups
    );
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
}

#[test]
fn future_group_journal_is_preserved_and_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let marker = temp.path().join(HOST_GROUP_JOURNAL);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let original = b"{\"schema_version\":99,\"future\":\"keep\"}";
    fs::write(&marker, original).unwrap();

    let store = ConfigurationStore::initialize(temp.path()).unwrap();

    assert_eq!(
        store.recovery_state().mode,
        ConfigurationMode::ReadOnlyRecovery
    );
    assert!(
        store
            .recovery_state()
            .issues
            .iter()
            .any(|issue| issue.relative_path == HOST_GROUP_JOURNAL)
    );
    assert_eq!(fs::read(&marker).unwrap(), original);
    let error = store
        .ensure_configuration_transactions_absent()
        .unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::ConfigurationCorrupt);
}

#[test]
fn group_delete_cascade_removes_remote_and_local_hosts_atomically() {
    let (temp, store) = initialized_store();
    let local = concat!(
        "schema_version = 3\nprotocol = \"local\"\nid = \"local-old\"\n",
        "group_id = \"old\"\nname = \"Local Old\"\nsort_order = 0\n",
        "created_at = \"1\"\nupdated_at = \"1\"\n",
        "[local]\nshell = \"fixture-shell\"\nargs = []\n",
    );
    let survivor = host_source("server-dest", Some("dest"));
    let ungrouped = host_source("server-root", None);
    fs::write(temp.path().join("hosts/local-old.toml"), local).unwrap();
    fs::write(temp.path().join("hosts/server-dest.toml"), &survivor).unwrap();
    fs::write(temp.path().join("hosts/server-root.toml"), &ungrouped).unwrap();

    let groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let mut expected_hosts = expected_host_revisions(temp.path());
    for (id, source) in [
        ("local-old", local),
        ("server-dest", survivor.as_str()),
        ("server-root", ungrouped.as_str()),
    ] {
        expected_hosts.push(HostDocumentRevision {
            host_id: HostId::parse(id).unwrap(),
            revision: revision_for(source),
        });
    }

    let receipt = store
        .delete_host_group_and_hosts("old".to_owned(), groups.revision, expected_hosts)
        .unwrap();

    assert_eq!(receipt.deleted_hosts.len(), 2);
    assert!(!temp.path().join("hosts/server-a.toml").exists());
    assert!(!temp.path().join("hosts/local-old.toml").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/server-dest.toml")).unwrap(),
        survivor
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/server-root.toml")).unwrap(),
        ungrouped
    );
    let remaining_groups = parse_group_ids(&receipt.groups.source).unwrap();
    assert!(!remaining_groups.contains("old"));
    assert!(remaining_groups.contains("dest"));
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
}

#[test]
fn group_delete_cascade_rejects_incomplete_host_snapshot() {
    let (temp, store) = initialized_store();
    let groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let host_before = fs::read(temp.path().join("hosts/server-a.toml")).unwrap();

    let error = store
        .delete_host_group_and_hosts("old".to_owned(), groups.revision, Vec::new())
        .unwrap_err();

    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(
        fs::read(temp.path().join("hosts/server-a.toml")).unwrap(),
        host_before
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/groups.toml")).unwrap(),
        groups_source()
    );
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
}

#[test]
fn startup_replays_partially_applied_cascade_group_journal() {
    let (temp, store) = initialized_store();
    let second_host = host_source("server-b", Some("old"));
    fs::write(temp.path().join("hosts/server-b.toml"), &second_host).unwrap();
    let original_groups = read_groups_document(temp.path())
        .unwrap()
        .unwrap();
    let original_first =
        fs::read_to_string(temp.path().join("hosts/server-a.toml")).unwrap();
    let after_groups = remove_group_from_source(&original_groups.source, "old").unwrap();
    let journal = HostGroupJournal {
        schema_version: 1,
        operation: HostGroupOperation {
            deleted_group_id: "old".to_owned(),
            destination_group_id: None,
            delete_hosts: true,
        },
        entries: vec![
            HostGroupJournalEntry {
                relative_path: "hosts/server-a.toml".to_owned(),
                before_revision: revision_for(&original_first).as_str().to_owned(),
                after_source: None,
            },
            HostGroupJournalEntry {
                relative_path: "hosts/server-b.toml".to_owned(),
                before_revision: revision_for(&second_host).as_str().to_owned(),
                after_source: None,
            },
            HostGroupJournalEntry {
                relative_path: "hosts/groups.toml".to_owned(),
                before_revision: original_groups.revision.as_str().to_owned(),
                after_source: Some(after_groups.clone()),
            },
        ],
    };
    write_host_group_journal(temp.path(), &journal).unwrap();
    fs::remove_file(temp.path().join("hosts/server-a.toml")).unwrap();

    recover_host_group_transaction(temp.path(), &store.inner.storage)
        .unwrap();

    assert!(!temp.path().join("hosts/server-a.toml").exists());
    assert!(!temp.path().join("hosts/server-b.toml").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join("hosts/groups.toml")).unwrap(),
        after_groups
    );
    assert!(!temp.path().join(HOST_GROUP_JOURNAL).exists());
    assert_eq!(store.recovery_state().mode, ConfigurationMode::ReadWrite);
}

#[test]
fn validate_rejects_malformed_cascade_group_journal() {
    let valid_rev = "a".repeat(64);
    let after_groups = remove_group_from_source(&groups_source(), "old").unwrap();
    let malformed = HostGroupJournal {
        schema_version: 1,
        operation: HostGroupOperation {
            deleted_group_id: "old".to_owned(),
            destination_group_id: Some("dest".to_owned()),
            delete_hosts: true,
        },
        entries: vec![HostGroupJournalEntry {
            relative_path: "hosts/groups.toml".to_owned(),
            before_revision: valid_rev,
            after_source: Some(after_groups),
        }],
    };
    let error = validate_host_group_journal(&malformed)
        .unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::ConfigurationCorrupt);
}
