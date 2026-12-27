
use std::fs;

use serde_json::json;

use super::*;

fn legacy_summary(id: &str) -> Value {
    json!({
        "id": id,
        "hostId": "host-a",
        "hostName": "Test host",
        "name": "Database",
        "kind": "local",
        "origin": "user",
        "bindHost": "127.0.0.1",
        "localBindHost": "127.0.0.1",
        "sourcePort": 15432,
        "targetHost": "127.0.0.1",
        "targetPort": 5432,
        "pid": 98765,
        "status": "running",
        "createdAt": "123",
        "runtime": {
            "mode": "managedSshRuntime",
            "backend": "native-russh",
            "managedSessionId": "obsolete-session",
            "managedTunnelId": "obsolete-tunnel",
            "cleanupStatus": "active"
        }
    })
}

fn write_legacy(root: &Path, value: Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(&value).unwrap();
    let path = root.join(LEGACY_FORWARDS);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

#[test]
fn legacy_running_forward_becomes_a_stable_definition_with_original_source_cas() {
    let root = tempfile::tempdir().unwrap();
    let original = write_legacy(
        root.path(),
        json!({
            "schema_version": 1,
            "sessions": [legacy_summary("forward-a")]
        }),
    );
    let edits = plan_operational_state_migration_outcome(root.path())
        .unwrap()
        .edits;
    assert_eq!(edits.len(), 2);
    let source = edits
        .iter()
        .find(|edit| edit.relative_path == Path::new(LEGACY_FORWARDS))
        .unwrap();
    assert_eq!(source.before.as_deref(), Some(original.as_slice()));
    assert_eq!(source.after, original);
    let current = edits
        .iter()
        .find(|edit| edit.relative_path == Path::new(CURRENT_FORWARDS))
        .unwrap();
    let value: Value = serde_json::from_slice(&current.after).unwrap();
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["definitions"][0]["id"], "forward-a");
    assert_eq!(value["definitions"][0]["config"]["hostId"], "host-a");
    assert_eq!(value["definitions"][0]["config"]["bind"]["port"], 15432);
    for field in ["pid", "status", "runtime", "actualBind", "createdAt"] {
        assert!(value["definitions"][0].get(field).is_none());
        assert!(value["definitions"][0]["config"].get(field).is_none());
    }
    assert_eq!(
        fs::read(root.path().join(LEGACY_FORWARDS)).unwrap(),
        source.after
    );
    assert!(!root.path().join(CURRENT_FORWARDS).exists());
}

#[test]
fn legacy_remote_dynamic_is_explicit_and_http_requires_manual_recovery() {
    let root = tempfile::tempdir().unwrap();
    let mut summary = legacy_summary("forward-a");
    summary["kind"] = json!("remote");
    summary["proxyProtocol"] = json!("socks5");
    summary["targetHost"] = Value::Null;
    summary["targetPort"] = Value::Null;
    write_legacy(
        root.path(),
        json!({"schema_version":1,"sessions":[summary.clone()]}),
    );
    let edits = plan_operational_state_migration_outcome(root.path())
        .unwrap()
        .edits;
    let value: Value = serde_json::from_slice(
        &edits
            .iter()
            .find(|edit| edit.relative_path == Path::new(CURRENT_FORWARDS))
            .unwrap()
            .after,
    )
    .unwrap();
    assert_eq!(value["definitions"][0]["config"]["kind"], "remoteDynamic");
    summary["proxyProtocol"] = json!("http");
    let original = write_legacy(
        root.path(),
        json!({"schema_version":1,"sessions":[summary]}),
    );
    let edits = plan_operational_state_migration_outcome(root.path())
        .unwrap()
        .edits;
    assert!(
        edits
            .iter()
            .all(|edit| edit.relative_path != Path::new(CURRENT_FORWARDS))
    );
    let outcome = plan_operational_state_migration_outcome(root.path()).unwrap();
    assert!(outcome.quarantine.is_empty());
    assert!(
        outcome
            .issues
            .iter()
            .any(|issue| issue.code == "legacy_port_forwards_skipped")
    );
    assert_eq!(
        fs::read(root.path().join(LEGACY_FORWARDS)).unwrap(),
        original
    );
}

#[test]
fn conflicting_or_future_forward_documents_remain_untouched() {
    let root = tempfile::tempdir().unwrap();
    let original = write_legacy(
        root.path(),
        json!({
            "schema_version":1,"sessions":[legacy_summary("forward-a")]
        }),
    );
    let edits = plan_operational_state_migration_outcome(root.path())
        .unwrap()
        .edits;
    let current = edits
        .iter()
        .find(|edit| edit.relative_path == Path::new(CURRENT_FORWARDS))
        .unwrap()
        .after
        .clone();
    let mut value: Value = serde_json::from_slice(&current).unwrap();
    value["definitions"][0]["config"]["name"] = json!("User changed name");
    let conflict = serde_json::to_vec(&value).unwrap();
    fs::write(root.path().join(CURRENT_FORWARDS), &conflict).unwrap();
    let edits = plan_operational_state_migration_outcome(root.path())
        .unwrap()
        .edits;
    assert!(
        edits
            .iter()
            .all(|edit| edit.relative_path != Path::new(CURRENT_FORWARDS))
    );
    assert_eq!(
        fs::read(root.path().join(CURRENT_FORWARDS)).unwrap(),
        conflict
    );
    assert_eq!(
        fs::read(root.path().join(LEGACY_FORWARDS)).unwrap(),
        original
    );
    value["schema_version"] = json!(2);
    assert!(
        validate_forward_definitions(&serde_json::to_vec(&value).unwrap()).is_err()
    );
    value["schema_version"] = json!(1);
    value["definitions"][0]["config"]["futureOption"] = json!(true);
    assert!(
        validate_forward_definitions(&serde_json::to_vec(&value).unwrap()).is_err()
    );
    value["definitions"][0]["config"]
        .as_object_mut()
        .unwrap()
        .remove("futureOption");
    let duplicate = value["definitions"][0].clone();
    value["definitions"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(
        validate_forward_definitions(&serde_json::to_vec(&value).unwrap()).is_err()
    );
}

#[test]
fn recovery_preflight_validates_current_format_without_inventing_old_tasks() {
    let root = tempfile::tempdir().unwrap();
    assert!(
        plan_current_operational_state_outcome(root.path())
            .unwrap()
            .quarantine
            .is_empty()
    );
    fs::create_dir(root.path().join("data")).unwrap();
    for schema_version in [1, 2, 3] {
        fs::write(
            root.path().join(TRANSFER_RECOVERY),
            serde_json::to_vec(&json!({ "schemaVersion": schema_version, "records": [] }))
                .unwrap(),
        )
        .unwrap();
        assert!(
            plan_current_operational_state_outcome(root.path())
                .unwrap()
                .quarantine
                .is_empty()
        );
    }
    let original = serde_json::to_vec(&json!({ "schemaVersion": u32::MAX, "records": [] }))
        .unwrap();
    fs::write(root.path().join(TRANSFER_RECOVERY), &original).unwrap();
    let outcome =
        plan_current_operational_state_outcome(root.path()).unwrap();
    assert_eq!(outcome.quarantine.len(), 1);
    assert_eq!(
        outcome.quarantine[0].relative_path,
        Path::new(TRANSFER_RECOVERY)
    );
    assert_eq!(
        outcome.quarantine[0].reason_code,
        "corrupt_transfer_recovery"
    );
    assert!(outcome.quarantine[0].remove_after_backup);
    assert_eq!(
        fs::read(root.path().join(TRANSFER_RECOVERY)).unwrap(),
        original
    );
}
