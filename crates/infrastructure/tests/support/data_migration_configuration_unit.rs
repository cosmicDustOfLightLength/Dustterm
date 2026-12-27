
use std::fs;

use dustterm_application::preferences::CONFIG_GUIDE_REVISION;
use tempfile::tempdir;

use super::super::FileEdit;
use super::plan_configuration_migration_outcome;
use crate::configuration;

const HOST_V2_SERIAL: &str =
    include_str!("../../../../tests/fixtures/configuration/host-schema-v2-serial-migration.toml");
const HOST_V3_SERIAL: &str =
    include_str!("../../../../tests/fixtures/configuration/host-schema-v3-serial.toml");

#[test]
fn an_untouched_old_guide_is_updated_and_an_edited_one_is_kept() {
    let marked = |revision: u32, body: &str| {
        format!(
            "{}{revision} sha256={} -->\n{body}",
            configuration::CONFIG_GUIDE_MARKER_PREFIX,
            configuration::config_guide_digest(body)
        )
    };
    let old = marked(2, "# Old guide\nold text\n");
    let plan = |contents: &str| {
        let root = tempdir().unwrap();
        write_fixture(root.path(), "dustterm-config.md", contents);
        let current = super::plan_current_config_guide_edit(root.path()).unwrap();
        let edits = plan_configuration_migration(root.path()).unwrap();
        assert_eq!(edit(&edits, "dustterm-config.md").is_some(), current.is_some());
        current
    };
    for contents in [old.clone(), old.replace('\n', "\r\n")] {
        let planned = plan(&contents).expect("old guide is updated");
        assert_eq!(planned.before.as_deref(), Some(contents.as_bytes()));
        assert_eq!(planned.after, configuration::managed_config_guide());
    }
    for kept in [
        format!("{old}my notes\n"),
        "# My own file\n".to_owned(),
        marked(CONFIG_GUIDE_REVISION + 1, "# Newer guide\n"),
        String::from_utf8(configuration::managed_config_guide()).unwrap(),
    ] {
        assert!(plan(&kept).is_none());
    }
}

fn plan_configuration_migration(
    root: &std::path::Path,
) -> dustterm_application::AppResult<Vec<FileEdit>> {
    let mut outcome = plan_configuration_migration_outcome(root)?;
    if !outcome.quarantine.is_empty() || !outcome.issues.is_empty() {
        return Err(dustterm_application::AppError::configuration_corrupt(
            "configuration migration",
        ));
    }
    outcome
        .edits
        .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(outcome.edits)
}

fn write_fixture(root: &std::path::Path, relative_path: &str, contents: &str) {
    let path = root.join(relative_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn edit<'a>(edits: &'a [FileEdit], relative_path: &str) -> Option<&'a FileEdit> {
    edits
        .iter()
        .find(|edit| edit.relative_path == std::path::Path::new(relative_path))
}

#[test]
fn missing_documents_are_valid_and_planning_has_no_side_effects() {
    let parent = tempdir().unwrap();
    let root = parent.path().join("not-created");

    let edits = plan_configuration_migration(&root).unwrap();

    assert!(edits.is_empty());
    assert!(!root.exists());
}

#[test]
fn missing_schema_marker_is_rejected_without_editing_source() {
    let root = tempdir().unwrap();
    let original = "themeMode = \"dark\"\n";
    write_fixture(root.path(), "settings.toml", original);

    assert!(plan_configuration_migration(root.path()).is_err());
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn canonical_configuration_is_not_rewritten() {
    let root = tempdir().unwrap();
    let original =
        "schema_version = 1\r\n[sftp] # user note\r\nidleTimeoutSeconds = 240\r\n".as_bytes();
    fs::write(root.path().join("settings.toml"), original).unwrap();

    let edits = plan_configuration_migration(root.path()).unwrap();

    assert!(edits.is_empty());
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original
    );
}

#[cfg(unix)]
#[test]
fn migration_rejects_symlinked_configuration_without_touching_target() {
    use std::os::unix::fs::symlink;

    let root = tempdir().unwrap();
    let target = root.path().join("linked-settings.toml");
    let link = root.path().join("settings.toml");
    let original = "schema_version = 1\n[sftp]\ntimeoutSeconds = 240\n";
    fs::write(&target, original).unwrap();
    symlink(&target, &link).unwrap();

    assert!(plan_configuration_migration(root.path()).is_err());
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn settings_alias_is_moved_without_default_expansion_or_comment_loss() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 1\n",
        "[sftp]\n",
        "timeoutSeconds = 240 # user note\n",
        "vendor_window = 17\n",
    );
    write_fixture(root.path(), "settings.toml", original);

    let edits = plan_configuration_migration(root.path()).unwrap();
    let planned = edit(&edits, "settings.toml").unwrap();
    let after = String::from_utf8(planned.after.clone()).unwrap();

    assert!(after.contains("idleTimeoutSeconds = 240 # user note"));
    assert!(after.contains("vendor_window = 17"));
    assert!(!after.contains("timeoutSeconds"));
    assert!(!after.contains("globalTransfers"));
    assert_eq!(planned.before.as_deref(), Some(original.as_bytes()));
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn settings_migration_adds_missing_actions_without_rewriting_existing_rows() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 1\n",
        "keybindings = [{ action = \"settings.open\", label = \"Open settings\", description = \"\", binding = \"Ctrl+V\", windowsBinding = \"Ctrl+V\", windowsAlternateBinding = \"Ctrl+Shift+V\", linuxBinding = \"Ctrl+Shift+V\", macBinding = \"Cmd+V\", scope = \"global\", editable = true, vendorMetadata = \"keep\" }]\n",
    );
    write_fixture(root.path(), "settings.toml", original);

    let edits = plan_configuration_migration(root.path()).unwrap();
    let settings = String::from_utf8(
        edit(&edits, "settings.toml")
            .unwrap()
            .after
            .clone(),
    )
    .unwrap();
    let parsed = toml::from_str::<toml::Value>(&settings).unwrap();
    let rows = parsed
        .get("keybindings")
        .and_then(toml::Value::as_array)
        .unwrap();
    let row = rows
        .iter()
        .find(|row| row.get("action").and_then(toml::Value::as_str) == Some("settings.open"))
        .unwrap();
    assert_eq!(
        row.get("windowsBinding").and_then(toml::Value::as_str),
        Some("Ctrl+V")
    );
    assert_eq!(
        row.get("linuxBinding").and_then(toml::Value::as_str),
        Some("Ctrl+Shift+V")
    );
    assert_eq!(
        row.get("vendorMetadata").and_then(toml::Value::as_str),
        Some("keep")
    );
    let paste = rows
        .iter()
        .find(|row| row.get("action").and_then(toml::Value::as_str) == Some("terminal.paste"))
        .unwrap();
    assert_eq!(
        paste.get("windowsBinding").and_then(toml::Value::as_str),
        Some("")
    );
    assert_eq!(
        paste.get("linuxBinding").and_then(toml::Value::as_str),
        Some("")
    );
    assert_eq!(
        paste.get("macBinding").and_then(toml::Value::as_str),
        Some("")
    );
    assert!(
        rows.iter()
            .any(|row| row.get("action").and_then(toml::Value::as_str) == Some("application.quit"))
    );
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn settings_migration_preserves_existing_chord_prefixes() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 1\n",
        "keybindings = [{ action = \"settings.open\", label = \"Open settings\", binding = \"Ctrl+V X\", windowsBinding = \"Ctrl+V X\", windowsAlternateBinding = \"Ctrl+Shift+V X\", linuxBinding = \"Ctrl+Shift+V X\", macBinding = \"Cmd+V X\", scope = \"global\", editable = true }]\n",
    );
    write_fixture(root.path(), "settings.toml", original);

    let edits = plan_configuration_migration(root.path()).unwrap();
    let settings = String::from_utf8(
        edit(&edits, "settings.toml")
            .unwrap()
            .after
            .clone(),
    )
    .unwrap();
    let parsed = toml::from_str::<toml::Value>(&settings).unwrap();
    let rows = parsed
        .get("keybindings")
        .and_then(toml::Value::as_array)
        .unwrap();
    let paste = rows
        .iter()
        .find(|row| row.get("action").and_then(toml::Value::as_str) == Some("terminal.paste"))
        .unwrap();
    let settings_open = rows
        .iter()
        .find(|row| row.get("action").and_then(toml::Value::as_str) == Some("settings.open"))
        .unwrap();

    for field in ["windowsBinding", "linuxBinding", "macBinding"] {
        assert_eq!(paste.get(field).and_then(toml::Value::as_str), Some(""));
    }
    assert_eq!(
        settings_open
            .get("windowsBinding")
            .and_then(toml::Value::as_str),
        Some("Ctrl+V X")
    );
}

#[test]
fn explicit_empty_keybindings_are_not_populated_by_migration() {
    let root = tempdir().unwrap();
    let original = "schema_version = 1\nkeybindings = []\n";
    write_fixture(root.path(), "settings.toml", original);

    let edits = plan_configuration_migration(root.path()).unwrap();

    assert!(edit(&edits, "settings.toml").is_none());
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn existing_disabled_keybinding_actions_are_not_overwritten() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 1\n",
        "keybindings = [{ action = \"application.quit\", label = \"Exit\", binding = \"\", windowsBinding = \"\", macBinding = \"\", scope = \"global\", editable = true }]\n",
    );
    write_fixture(root.path(), "settings.toml", original);

    let edits = plan_configuration_migration(root.path()).unwrap();
    let settings = String::from_utf8(
        edit(&edits, "settings.toml")
            .unwrap()
            .after
            .clone(),
    )
    .unwrap();
    let parsed = toml::from_str::<toml::Value>(&settings).unwrap();
    let quit = parsed
        .get("keybindings")
        .and_then(toml::Value::as_array)
        .and_then(|rows| {
            rows.iter().find(|row| {
                row.get("action").and_then(toml::Value::as_str) == Some("application.quit")
            })
        })
        .unwrap();

    assert_eq!(quit.get("binding").and_then(toml::Value::as_str), Some(""));
    assert_eq!(
        quit.get("windowsBinding").and_then(toml::Value::as_str),
        Some("")
    );
    assert_eq!(
        quit.get("macBinding").and_then(toml::Value::as_str),
        Some("")
    );
    assert_eq!(
        quit.get("label").and_then(toml::Value::as_str),
        Some("Exit")
    );
}

#[test]
fn settings_migration_appends_actions_to_array_of_tables() {
    let root = tempdir().unwrap();
    write_fixture(
        root.path(),
        "settings.toml",
        concat!(
            "schema_version = 1\n",
            "[[keybindings]] # user note\n",
            "action = \"settings.open\"\n",
            "label = \"Open settings\"\n",
            "binding = \"Ctrl+Alt+S\"\n",
            "windowsBinding = \"Ctrl+Alt+S\"\n",
            "macBinding = \"Cmd+,\"\n",
            "scope = \"global\"\n",
            "editable = true\n",
        ),
    );

    let edits = plan_configuration_migration(root.path()).unwrap();
    let settings = String::from_utf8(
        edit(&edits, "settings.toml")
            .unwrap()
            .after
            .clone(),
    )
    .unwrap();

    assert!(settings.contains("[[keybindings]] # user note"));
    assert!(settings.contains("action = \"application.quit\""));
    assert!(settings.contains("action = \"terminal.paste\""));
}

#[test]
fn conflicting_settings_alias_values_are_rejected() {
    let root = tempdir().unwrap();
    let original = "schema_version = 1\n[sftp]\ntimeoutSeconds = 240\nidleTimeoutSeconds = 180\n";
    write_fixture(root.path(), "settings.toml", original);

    assert!(plan_configuration_migration(root.path()).is_err());
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn equal_settings_alias_values_collapse_to_canonical_key() {
    let root = tempdir().unwrap();
    write_fixture(
        root.path(),
        "settings.toml",
        "schema_version = 1\n[sftp]\ntimeoutSeconds = 240\nidleTimeoutSeconds = 240\n",
    );

    let edits = plan_configuration_migration(root.path()).unwrap();
    let settings = String::from_utf8(edit(&edits, "settings.toml").unwrap().after.clone())
        .unwrap();
    assert_eq!(settings.matches("idleTimeoutSeconds").count(), 1);
    assert!(!settings.contains("timeoutSeconds"));
}

#[test]
fn snippet_aliases_are_moved_in_table_and_inline_table_arrays() {
    let root = tempdir().unwrap();
    write_fixture(
        root.path(),
        "snippets/table.toml",
        concat!(
            "schema_version = 1\n",
            "id = \"table\"\n",
            "title = \"Table\"\n",
            "command = \"echo {{path}}\"\n",
            "scope = \"any\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "vendor_note = \"keep\"\n",
            "[[variables]]\n",
            "name = \"path\"\n",
            "label = \"Path\"\n",
            "description = \"\"\n",
            "kind = \"path\"\n",
            "required = true\n",
            "defaultValue = \"src\"\n",
            "renderStrategy = \"shellArg\"\n",
            "[[context_bindings]]\n",
            "kind = \"host\"\n",
            "targetId = \"build\"\n",
        ),
    );
    write_fixture(
        root.path(),
        "snippets/inline.toml",
        concat!(
            "schema_version = 1\n",
            "id = \"inline\"\n",
            "title = \"Inline\"\n",
            "command = \"echo {{path}}\"\n",
            "scope = \"any\"\n",
            "sort_order = 2\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "variables = [{ name = \"path\", label = \"Path\", description = \"\", kind = \"path\", required = true, defaultValue = \"src\", renderStrategy = \"shellArg\", vendor = \"keep\" }]\n",
            "context_bindings = [{ kind = \"host\", targetId = \"build\" }]\n",
        ),
    );

    let edits = plan_configuration_migration(root.path()).unwrap();
    let table = String::from_utf8(edit(&edits, "snippets/table.toml").unwrap().after.clone())
        .unwrap();
    let inline = String::from_utf8(edit(&edits, "snippets/inline.toml").unwrap().after.clone())
        .unwrap();

    for result in [&table, &inline] {
        assert!(result.contains("default_value = \"src\""));
        assert!(result.contains("render_strategy = \"shellArg\""));
        assert!(result.contains("target_id = \"build\""));
        assert!(!result.contains("defaultValue"));
        assert!(!result.contains("renderStrategy"));
        assert!(!result.contains("targetId"));
    }
    assert!(table.contains("vendor_note = \"keep\""));
    assert!(inline.contains("vendor = \"keep\""));
}

#[test]
fn snippet_migration_materializes_missing_variable_semantics() {
    let root = tempdir().unwrap();
    write_fixture(
        root.path(),
        "snippets/table.toml",
        concat!(
            "schema_version = 1\n",
            "id = \"table\"\n",
            "title = \"Table\"\n",
            "command = \"echo {{path}}\"\n",
            "scope = \"any\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "[[variables]]\n",
            "name = \"path\"\n",
            "label = \"Path\"\n",
            "description = \"\"\n",
            "required = true\n",
        ),
    );
    write_fixture(
        root.path(),
        "snippets/inline.toml",
        concat!(
            "schema_version = 1\n",
            "id = \"inline\"\n",
            "title = \"Inline\"\n",
            "command = \"echo {{path}}\"\n",
            "scope = \"any\"\n",
            "sort_order = 2\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "variables = [{ name = \"path\", label = \"Path\", description = \"\", kind = \"path\", required = true, vendor = \"keep\" }]\n",
        ),
    );

    let edits = plan_configuration_migration(root.path()).unwrap();
    let table = String::from_utf8(edit(&edits, "snippets/table.toml").unwrap().after.clone())
        .unwrap();
    let inline = String::from_utf8(edit(&edits, "snippets/inline.toml").unwrap().after.clone())
        .unwrap();

    assert!(table.contains("kind = \"text\""));
    assert!(table.contains("render_strategy = \"shellArg\""));
    assert!(inline.contains("kind = \"path\""));
    assert!(inline.contains("render_strategy = \"shellArg\""));
    assert!(inline.contains("vendor = \"keep\""));
}

#[test]
fn snippet_migration_visits_every_variable_after_earlier_defaults_are_added() {
    let root = tempdir().unwrap();
    write_fixture(
        root.path(),
        "snippets/table.toml",
        concat!(
            "schema_version = 1\n",
            "id = \"table\"\n",
            "title = \"Table\"\n",
            "command = \"echo {{first}} {{second}}\"\n",
            "scope = \"any\"\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "[[variables]]\n",
            "name = \"first\"\n",
            "label = \"First\"\n",
            "description = \"\"\n",
            "render_strategy = \"literal\"\n",
            "required = true\n",
            "vendor = \"table-first\"\n",
            "[[variables]]\n",
            "name = \"second\"\n",
            "label = \"Second\"\n",
            "description = \"\"\n",
            "kind = \"path\"\n",
            "required = true\n",
            "vendor = \"table-second\"\n",
        ),
    );
    write_fixture(
        root.path(),
        "snippets/inline.toml",
        concat!(
            "schema_version = 1\n",
            "id = \"inline\"\n",
            "title = \"Inline\"\n",
            "command = \"echo {{first}} {{second}}\"\n",
            "scope = \"any\"\n",
            "sort_order = 2\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "variables = [{ name = \"first\", label = \"First\", description = \"\", render_strategy = \"literal\", required = true, vendor = \"inline-first\" }, { name = \"second\", label = \"Second\", description = \"\", kind = \"url\", required = true, vendor = \"inline-second\" }]\n",
        ),
    );

    let edits = plan_configuration_migration(root.path()).unwrap();
    let table = String::from_utf8(edit(&edits, "snippets/table.toml").unwrap().after.clone())
        .unwrap();
    let inline = String::from_utf8(edit(&edits, "snippets/inline.toml").unwrap().after.clone())
        .unwrap();

    assert!(table.contains("kind = \"text\""));
    assert!(table.contains("render_strategy = \"literal\""));
    assert!(table.contains("vendor = \"table-first\""));
    assert!(table.contains("kind = \"path\""));
    assert!(table.contains("render_strategy = \"shellArg\""));
    assert!(table.contains("vendor = \"table-second\""));

    assert!(inline.contains("kind = \"text\""));
    assert!(inline.contains("render_strategy = \"literal\""));
    assert!(inline.contains("vendor = \"inline-first\""));
    assert!(inline.contains("kind = \"url\""));
    assert!(inline.contains("render_strategy = \"shellArg\""));
    assert!(inline.contains("vendor = \"inline-second\""));
}

#[test]
fn conflicting_snippet_alias_values_are_rejected() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 1\n",
        "id = \"conflict\"\n",
        "title = \"Conflict\"\n",
        "command = \"echo {{path}}\"\n",
        "scope = \"any\"\n",
        "sort_order = 1\n",
        "created_at = \"1\"\n",
        "updated_at = \"1\"\n",
        "[[variables]]\n",
        "name = \"path\"\n",
        "label = \"Path\"\n",
        "description = \"\"\n",
        "kind = \"path\"\n",
        "required = true\n",
        "defaultValue = \"old\"\n",
        "default_value = \"new\"\n",
        "renderStrategy = \"shellArg\"\n",
    );
    write_fixture(root.path(), "snippets/conflict.toml", original);

    assert!(plan_configuration_migration(root.path()).is_err());
    assert_eq!(
        fs::read(root.path().join("snippets/conflict.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn host_v1_is_upgraded_and_retired_production_is_removed() {
    let root = tempdir().unwrap();
    write_fixture(
        root.path(),
        "hosts/legacy.toml",
        concat!(
            "schema_version = 1 # schema note\n",
            "id = \"legacy\"\n",
            "name = \"Legacy\"\n",
            "host = \"legacy.example.invalid\"\n",
            "port = 3389\n",
            "username = \"user\"\n",
            "auth_type = \"agent\"\n",
            "tags = [\"RDP\", \"serial\", \"telnet\"]\n",
            "production = true\n",
            "sort_order = 1\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
            "vendor_extension = \"preserve\"\n",
        ),
    );
    write_fixture(
        root.path(),
        "hosts/current.toml",
        concat!(
            "schema_version = 2\n",
            "protocol = \"ssh\"\n",
            "id = \"current\"\n",
            "name = \"Current\"\n",
            "host = \"current.example.invalid\"\n",
            "port = 22\n",
            "username = \"user\"\n",
            "auth_type = \"agent\"\n",
            "production = true\n",
            "vendor_extension = \"preserve\"\n",
            "sort_order = 2\n",
            "created_at = \"1\"\n",
            "updated_at = \"1\"\n",
        ),
    );

    let edits = plan_configuration_migration(root.path()).unwrap();
    let host = edit(&edits, "hosts/legacy.toml").unwrap();
    let after = String::from_utf8(host.after.clone()).unwrap();

    assert!(after.contains("schema_version = 3 # schema note"));
    assert!(after.contains("protocol = \"serial\""));
    assert!(after.contains("[serial]"));
    assert!(after.contains("device = \"legacy.example.invalid\""));
    assert!(after.contains("baud_rate = 9600"));
    assert!(after.contains("data_bits = 8"));
    assert!(after.contains("parity = \"none\""));
    assert!(after.contains("flow_control = \"none\""));
    assert!(after.contains("vendor_extension = \"preserve\""));
    assert!(!after.contains("host = \"legacy.example.invalid\""));
    assert!(!after.contains("production"));
    assert!(!after.contains("serial-port:"));
    assert!(after.contains("tags = [\"RDP\", \"telnet\"]"));
    assert!(!after.contains("connect_timeout_seconds"));
    let current = String::from_utf8(edit(&edits, "hosts/current.toml").unwrap().after.clone())
        .unwrap();
    assert!(current.contains("schema_version = 3"));
    assert!(!current.contains("production"));
    assert!(current.contains("vendor_extension = \"preserve\""));
}

#[test]
fn host_v2_serial_tags_are_migrated_to_typed_schema_v3() {
    let root = tempdir().unwrap();
    write_fixture(root.path(), "hosts/serial-legacy.toml", HOST_V2_SERIAL);

    let edits = plan_configuration_migration(root.path()).unwrap();
    let edit = edit(&edits, "hosts/serial-legacy.toml").unwrap();
    let after = String::from_utf8(edit.after.clone()).unwrap();
    let parsed: toml::Value = toml::from_str(&after).unwrap();
    let serial = parsed
        .get("serial")
        .and_then(toml::Value::as_table)
        .unwrap();
    assert_eq!(
        parsed
            .get("schema_version")
            .and_then(toml::Value::as_integer),
        Some(3)
    );
    assert_eq!(
        serial.get("device").and_then(toml::Value::as_str),
        Some("COM11")
    );
    assert_eq!(
        serial.get("baud_rate").and_then(toml::Value::as_integer),
        Some(115_200)
    );
    assert_eq!(
        serial.get("data_bits").and_then(toml::Value::as_integer),
        Some(7)
    );
    assert_eq!(
        serial.get("stop_bits").and_then(toml::Value::as_integer),
        Some(2)
    );
    assert_eq!(
        serial.get("parity").and_then(toml::Value::as_str),
        Some("even")
    );
    assert_eq!(
        serial.get("flow_control").and_then(toml::Value::as_str),
        Some("xonxoff")
    );
    assert!(parsed.get("host").is_none());
    assert!(parsed.get("port").is_none());
    assert!(parsed.get("username").is_none());
    assert_eq!(
        parsed.get("vendor_extension").and_then(toml::Value::as_str),
        Some("preserve-me")
    );
    let tags = parsed
        .get("tags")
        .and_then(toml::Value::as_array)
        .unwrap()
        .iter()
        .filter_map(toml::Value::as_str)
        .collect::<Vec<_>>();
    assert_eq!(tags, ["lab"]);
    assert!(after.contains("schema_version = 3 # keep migration note"));
    assert!(!after.contains("serial-flow:"));
}

#[test]
fn current_serial_host_is_not_repaired_or_rewritten() {
    let root = tempdir().unwrap();
    write_fixture(root.path(), "hosts/serial-current.toml", HOST_V3_SERIAL);

    let edits = plan_configuration_migration(root.path()).unwrap();

    assert!(edits.is_empty());
    assert_eq!(
        fs::read(root.path().join("hosts/serial-current.toml")).unwrap(),
        HOST_V3_SERIAL.as_bytes()
    );
}

#[test]
fn invalid_legacy_serial_value_blocks_migration_without_editing_source() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 2\nprotocol = \"serial\"\nid = \"invalid-serial\"\n",
        "name = \"Invalid console\"\nhost = \"COM4\"\nport = 22\nusername = \"\"\n",
        "auth_type = \"agent\"\ntags = [\"serial\", \"serial-baud:fast\"]\n",
        "sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n",
    );
    write_fixture(root.path(), "hosts/invalid-serial.toml", original);

    assert!(plan_configuration_migration(root.path()).is_err());
    assert_eq!(
        fs::read(root.path().join("hosts/invalid-serial.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn invalid_legacy_serial_endpoint_blocks_migration_without_editing_source() {
    let invalid_fields = [
        ("host type", "host = \"COM4\"\n", "host = 4\n"),
        ("port type", "port = 22\n", "port = \"22\"\n"),
        ("port below range", "port = 22\n", "port = -1\n"),
        ("port above range", "port = 22\n", "port = 65536\n"),
        ("username type", "username = \"\"\n", "username = false\n"),
        ("missing host", "host = \"COM4\"\n", ""),
        ("missing port", "port = 22\n", ""),
        ("missing username", "username = \"\"\n", ""),
    ];

    for schema_version in [1, 2] {
        let protocol = if schema_version == 1 {
            ""
        } else {
            "protocol = \"serial\"\n"
        };
        let template = format!(
            concat!(
                "schema_version = {schema_version}\n{protocol}",
                "id = \"invalid-serial\"\nname = \"Invalid console\"\n",
                "host = \"COM4\"\nport = 22\nusername = \"\"\n",
                "auth_type = \"agent\"\ntags = [\"serial\", \"serial-port:COM5\"]\n",
                "sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n",
            ),
            schema_version = schema_version,
            protocol = protocol,
        );

        for (case, old_field, replacement) in invalid_fields {
            let original = template.replace(old_field, replacement);
            assert_ne!(original, template, "{case} fixture must alter source");
            let root = tempdir().unwrap();
            write_fixture(root.path(), "hosts/invalid-serial.toml", &original);

            assert!(
                plan_configuration_migration(root.path()).is_err(),
                "schema v{schema_version} must reject {case}"
            );
            assert_eq!(
                fs::read(root.path().join("hosts/invalid-serial.toml")).unwrap(),
                original.as_bytes(),
                "schema v{schema_version} must preserve source for {case}"
            );
        }
    }
}

#[test]
fn nonserial_legacy_host_with_serial_tags_is_rejected_without_editing_source() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 2\nprotocol = \"ssh\"\nid = \"ssh-legacy\"\n",
        "name = \"Legacy SSH\"\nhost = \"example.test\"\nport = 22\n",
        "username = \"user\"\nauth_type = \"agent\"\ntags = [\"serial-baud:9600\"]\n",
        "sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n",
    );
    write_fixture(root.path(), "hosts/ssh-legacy.toml", original);

    assert!(plan_configuration_migration(root.path()).is_err());
    assert_eq!(
        fs::read(root.path().join("hosts/ssh-legacy.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn partially_migrated_host_is_rejected_without_editing_source() {
    let root = tempdir().unwrap();
    let original = concat!(
        "schema_version = 1\n",
        "protocol = \"ssh\"\n",
        "id = \"partial\"\n",
        "name = \"Partial\"\n",
        "host = \"partial.example.invalid\"\n",
        "port = 22\n",
        "username = \"user\"\n",
        "auth_type = \"agent\"\n",
        "sort_order = 1\n",
        "created_at = \"1\"\n",
        "updated_at = \"1\"\n",
    );
    write_fixture(root.path(), "hosts/partial.toml", original);

    assert!(plan_configuration_migration(root.path()).is_err());
    assert_eq!(
        fs::read(root.path().join("hosts/partial.toml")).unwrap(),
        original.as_bytes()
    );
}

fn legacy_ssh_options_host(options: &str) -> String {
    format!(
        concat!(
            "schema_version = 2\nprotocol = \"ssh\"\nid = \"legacy-options\"\n",
            "name = \"Legacy options\"\nhost = \"example.invalid\"\nport = 22\n",
            "username = \"tester\"\nauth_type = \"agent\"\ntags = []\n",
            "sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"1\"\n{}",
        ),
        options,
    )
}

#[test]
fn old_saved_terminal_and_transfer_options_are_migrated_to_current_fields() {
    let root = tempdir().unwrap();
    let original = legacy_ssh_options_host(concat!(
        "[ssh_options.terminal]\n",
        "terminalType = \"screen-256color\" # saved TERM\n",
        "connectTimeoutSeconds = 45\nkeepaliveSeconds = 0\n",
        "startupCommand = \"legacy-not-automatically-executed\"\n",
        "[ssh_options.transfer]\n",
        "enabled = true\nlocalStartDirectory = \"\"\nremoteStartDirectory = \"/var/tmp\"\n",
        "preserveTimestamps = false\nfollowSymlinks = true\nmaxConcurrentTransfers = 4\n",
    ));
    write_fixture(root.path(), "hosts/legacy-options.toml", &original);
    let edits = plan_configuration_migration(root.path()).unwrap();
    let planned = edit(&edits, "hosts/legacy-options.toml").unwrap();
    let after = std::str::from_utf8(&planned.after).unwrap();
    let value: toml::Value = toml::from_str(after).unwrap();
    let terminal = &value["ssh_options"]["terminal"];
    assert_eq!(terminal["term"].as_str(), Some("screen-256color"));
    assert_eq!(terminal["connect_timeout_seconds"].as_integer(), Some(45));
    assert_eq!(terminal["keepalive_seconds"].as_integer(), Some(0));
    assert_eq!(
        terminal["startupCommand"].as_str(),
        Some("legacy-not-automatically-executed")
    );
    let sftp = &value["ssh_options"]["sftp"];
    assert_eq!(sftp["remote_start_directory"].as_str(), Some("/var/tmp"));
    assert_eq!(sftp["preserve_mtime"].as_bool(), Some(false));
    assert_eq!(sftp["follow_source_symlinks"].as_bool(), Some(true));
    assert_eq!(sftp["concurrency"].as_integer(), Some(4));
    assert!(sftp.get("local_start_directory").is_none());
    assert!(value["ssh_options"].get("transfer").is_none());
    assert!(after.contains("# saved TERM"));
    assert_eq!(planned.before.as_deref(), Some(original.as_bytes()));
    assert_eq!(
        fs::read(root.path().join("hosts/legacy-options.toml")).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn schema_three_with_saved_legacy_option_names_still_receives_explicit_upgrade() {
    let root = tempdir().unwrap();
    let original = legacy_ssh_options_host("[ssh_options.terminal]\nterminalType = \"vt100\"\n")
        .replacen("schema_version = 2", "schema_version = 3", 1);
    write_fixture(root.path(), "hosts/legacy-options.toml", &original);
    let edits = plan_configuration_migration(root.path()).unwrap();
    let after = std::str::from_utf8(
        &edit(&edits, "hosts/legacy-options.toml")
            .unwrap()
            .after,
    )
    .unwrap();
    assert!(after.contains("term = \"vt100\""));
    assert!(!after.contains("terminalType"));
}

#[test]
fn conflicting_or_invalid_saved_host_options_are_not_silently_normalized() {
    for options in [
        "[ssh_options.terminal]\nterminalType = \"vt100\"\nterm = \"xterm\"\n",
        "[ssh_options.transfer]\nenabled = false\n[ssh_options.sftp]\nenabled = true\n",
        "[ssh_options.transfer]\nmaxConcurrentTransfers = 99\n",
    ] {
        let root = tempdir().unwrap();
        let original = legacy_ssh_options_host(options);
        write_fixture(root.path(), "hosts/legacy-options.toml", &original);
        assert!(plan_configuration_migration(root.path()).is_err());
        assert_eq!(
            fs::read(root.path().join("hosts/legacy-options.toml")).unwrap(),
            original.as_bytes()
        );
    }
}
