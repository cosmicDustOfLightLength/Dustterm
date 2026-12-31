
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    preferences::{
        AppColorScheme, ConfigurationGuideStatus, ConfigurationRepository,
        ConfigurationValidationDiagnostic, ConfigurationValidationReport,
        ConfigurationValidationScope, ConfigurationValidationSeverity, KeybindingScope,
        PreferencesService, SettingsRepository, SettingsSnapshot, TerminalColorScheme, ThemeMode,
        ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId, ToolbarItemId, ToolbarZone,
        VersionedSettings, WorkbenchActionItemId,
    },
};

#[test]
fn app_color_scheme_snapshot_defaults_and_wire_values_are_stable() {
    let default = SettingsSnapshot::default();
    let terminal = default.terminal.clone();
    let mut legacy = serde_json::to_value(&default).unwrap();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("app_color_scheme");
    let restored: SettingsSnapshot = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.app_color_scheme, AppColorScheme::Dustterm);
    assert_eq!(restored.terminal, terminal);

    for scheme in AppColorScheme::ALL {
        let encoded = serde_json::to_string(&scheme).unwrap();
        assert_eq!(encoded, format!("\"{}\"", scheme.as_str()));
        assert_eq!(
            serde_json::from_str::<AppColorScheme>(&encoded).unwrap(),
            scheme
        );
    }
    assert!(serde_json::from_str::<AppColorScheme>("\"future-palette\"").is_err());
}

#[test]
fn legacy_terminal_scheme_resolves_once_without_serializing_source_marker() {
    for (dark, expected) in [
        (false, TerminalColorScheme::Github),
        (true, TerminalColorScheme::TokyoNight),
    ] {
        let mut terminal = SettingsSnapshot::default().terminal;
        terminal.light_color_scheme = TerminalColorScheme::Github;
        terminal.dark_color_scheme = TerminalColorScheme::TokyoNight;
        terminal.legacy_color_scheme_missing = true;
        let encoded = serde_json::to_value(&terminal).expect("encode terminal settings");
        assert!(encoded.get("legacyColorSchemeMissing").is_none());

        terminal.resolve_legacy_terminal_scheme(dark);
        assert_eq!(terminal.color_scheme, expected);
        assert_eq!(terminal.light_color_scheme, expected);
        assert_eq!(terminal.dark_color_scheme, expected);
        assert!(!terminal.legacy_color_scheme_missing);

        terminal.resolve_legacy_terminal_scheme(!dark);
        assert_eq!(terminal.color_scheme, expected);
    }
}
use dustterm_domain::preferences::{
    ConfigDocument, ConfigDocumentPath, ConfigRevision, ConfigurationMode,
    ConfigurationRecoveryState,
};

#[test]
fn validation_report_records_typed_error_and_warning_fields() {
    let mut report = ConfigurationValidationReport::new(ConfigurationValidationScope::All);
    let error = ConfigurationValidationDiagnostic {
        severity: ConfigurationValidationSeverity::Error,
        scope: ConfigurationValidationScope::Settings,
        path: "settings.toml".to_owned(),
        message: "unsupported schema".to_owned(),
        line: Some(4),
        column: Some(2),
        key: Some("schema_version".to_owned()),
        recovery: Some("restore a supported settings file".to_owned()),
    };
    let warning = ConfigurationValidationDiagnostic {
        severity: ConfigurationValidationSeverity::Warning,
        scope: ConfigurationValidationScope::Profiles,
        path: "profiles/work.toml".to_owned(),
        message: "optional setting uses a default".to_owned(),
        line: None,
        column: None,
        key: Some("shell".to_owned()),
        recovery: Some("set shell to an installed executable".to_owned()),
    };

    report.record(error.clone());
    report.record(warning.clone());

    assert!(!report.valid);
    assert_eq!(report.error_count, 1);
    assert_eq!(report.warning_count, 1);
    assert_eq!(report.diagnostics, vec![error, warning]);
}

#[test]
fn effective_tool_rail_placement_preserves_each_tools_stored_choice() {
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(ToolRailToolId::Sftp, ToolRailPanelPlacement::Center);
    settings
        .panel_placements
        .insert(ToolRailToolId::Containers, ToolRailPanelPlacement::Left);
    settings
        .panel_placements
        .insert(ToolRailToolId::Ports, ToolRailPanelPlacement::Top);
    settings
        .panel_placements
        .insert(ToolRailToolId::Logs, ToolRailPanelPlacement::Bottom);
    let stored_placements = settings.panel_placements.clone();

    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Sftp),
        ToolRailPanelPlacement::Center
    );
    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Containers),
        ToolRailPanelPlacement::Left
    );
    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Ports),
        ToolRailPanelPlacement::Top
    );
    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Logs),
        ToolRailPanelPlacement::Bottom
    );
    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Snippets),
        ToolRailPanelPlacement::Attached
    );
    assert_eq!(settings.panel_placements, stored_placements);
    assert_eq!(
        serde_json::to_string(&ToolRailPanelPlacement::Top).expect("top placement serializes"),
        "\"top\""
    );
    assert_eq!(
        serde_json::from_str::<ToolRailPanelPlacement>("\"top\"")
            .expect("top placement deserializes"),
        ToolRailPanelPlacement::Top
    );
}

/// Settings saved by the original Kerminal still load; the removed agent tool and MCP keys vanish.
#[test]
fn settings_from_the_original_dustterm_drop_the_removed_agent_tool() -> AppResult<()> {
    let mut old: toml::Value =
        toml::from_str(&toml::to_string(&SettingsSnapshot::default()).expect("encode"))
            .expect("decode");
    let root = old.as_table_mut().expect("table");
    root.insert(
        "mcp".into(),
        toml::from_str::<toml::Value>("port = 37657\nbindMode = \"loopback\"").expect("mcp"),
    );
    root.insert(
        "pluginCatalogUrl".into(),
        "http://127.0.0.1:8080/catalog.json".into(),
    );
    let rail = root["tool_rail"].as_table_mut().expect("tool rail");
    rail["order"]
        .as_array_mut()
        .expect("order")
        .insert(0, "agentLauncher".into());
    rail["zones"]
        .as_table_mut()
        .expect("zones")
        .insert("agentLauncher".into(), "rightMain".into());
    rail["panelPlacements"]
        .as_table_mut()
        .expect("placements")
        .insert("agentLauncher".into(), "attached".into());
    // Extension tools from the same version are ignored the same way.
    rail["order"]
        .as_array_mut()
        .expect("order")
        .push("vendor.weather/panel".into());
    rail["zones"]
        .as_table_mut()
        .expect("zones")
        .insert("vendor.weather/panel".into(), "topRight".into());
    rail["panelPlacements"]
        .as_table_mut()
        .expect("placements")
        .insert("vendor.weather/panel".into(), "left".into());
    rail.insert(
        "hidden".into(),
        toml::Value::Array(vec!["vendor.weather/panel".into()]),
    );
    let loaded = old
        .try_into::<SettingsSnapshot>()
        .expect("old settings load")
        .validated()?;
    assert_eq!(loaded.tool_rail, ToolRailSettings::default());
    Ok(())
}

#[test]
fn tool_rail_default_order_and_legacy_completion_are_stable() -> AppResult<()> {
    let default = ToolRailSettings::default();
    assert_eq!(
        default.order,
        vec![
            ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar),
            ToolbarItemId::Action(WorkbenchActionItemId::KeyVault),
            ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench),
            ToolbarItemId::Action(WorkbenchActionItemId::Settings),
            ToolbarItemId::Action(WorkbenchActionItemId::CreateHost),
            ToolbarItemId::Tool(ToolRailToolId::Sftp),
            ToolbarItemId::Tool(ToolRailToolId::Snippets),
            ToolbarItemId::Tool(ToolRailToolId::Tmux),
            ToolbarItemId::Tool(ToolRailToolId::Ports),
            ToolbarItemId::Tool(ToolRailToolId::System),
            ToolbarItemId::Tool(ToolRailToolId::Logs),
            ToolbarItemId::Tool(ToolRailToolId::Containers),
        ]
    );
    assert!(default.hidden.is_empty());
    assert!(default.bottom.is_empty());
    assert_eq!(default.zones.len(), 12);
    assert_eq!(
        default.effective_zone(ToolbarItemId::Action(
            WorkbenchActionItemId::ToggleHostSidebar
        )),
        ToolbarZone::TopLeft
    );
    for action in [
        WorkbenchActionItemId::KeyVault,
        WorkbenchActionItemId::SftpWorkbench,
    ] {
        assert_eq!(
            default.effective_zone(ToolbarItemId::Action(action)),
            ToolbarZone::TopRight
        );
    }
    assert_eq!(
        default.effective_zone(ToolbarItemId::Action(WorkbenchActionItemId::Settings)),
        ToolbarZone::LeftBottom
    );
    assert_eq!(
        default.effective_zone(ToolbarItemId::Action(WorkbenchActionItemId::CreateHost)),
        ToolbarZone::LeftBottomRight
    );
    assert_eq!(
        default.effective_zone(ToolbarItemId::Tool(ToolRailToolId::Logs)),
        ToolbarZone::RightBottom
    );
    for tool in [
        ToolRailToolId::Sftp,
        ToolRailToolId::Snippets,
        ToolRailToolId::Tmux,
        ToolRailToolId::Ports,
        ToolRailToolId::System,
        ToolRailToolId::Containers,
    ] {
        assert_eq!(
            default.effective_zone(ToolbarItemId::Tool(tool)),
            ToolbarZone::RightMain
        );
    }
    assert_eq!(
        serde_json::to_string(&ToolRailToolId::Containers).expect("container tool serializes"),
        "\"containers\""
    );
    for (zone, wire) in [
        (ToolbarZone::TopLeft, "\"topLeft\""),
        (ToolbarZone::TopRight, "\"topRight\""),
        (ToolbarZone::LeftBottom, "\"leftBottom\""),
        (ToolbarZone::LeftBottomRight, "\"leftBottomRight\""),
        (ToolbarZone::RightMain, "\"rightMain\""),
        (ToolbarZone::RightBottom, "\"rightBottom\""),
    ] {
        assert_eq!(serde_json::to_string(&zone).expect("zone serializes"), wire);
        assert_eq!(
            serde_json::from_str::<ToolbarZone>(wire).expect("zone deserializes"),
            zone
        );
    }
    for (action, wire) in [
        (
            WorkbenchActionItemId::ToggleHostSidebar,
            "toggleHostSidebar",
        ),
        (WorkbenchActionItemId::Settings, "settings"),
        (WorkbenchActionItemId::CreateHost, "createHost"),
        (WorkbenchActionItemId::SftpWorkbench, "sftpWorkbench"),
        (WorkbenchActionItemId::KeyVault, "keyVault"),
    ] {
        let item = ToolbarItemId::Action(action);
        assert_eq!(ToolbarItemId::from_id(wire).expect("valid action id"), item);
        assert_eq!(item.as_str(), wire);
    }

    let mut legacy = SettingsSnapshot::default();
    legacy
        .tool_rail
        .order
        .retain(|item| *item != ToolbarItemId::Tool(ToolRailToolId::Containers));
    legacy
        .tool_rail
        .panel_placements
        .remove(&ToolRailToolId::Containers);
    legacy
        .tool_rail
        .panel_placements
        .insert(ToolRailToolId::Context, ToolRailPanelPlacement::Bottom);
    let mut expected_order = legacy.tool_rail.order.clone();
    expected_order.push(ToolbarItemId::Tool(ToolRailToolId::Containers));

    let validated = legacy.validated()?;
    assert_eq!(validated.tool_rail.order, expected_order);
    assert_eq!(
        validated
            .tool_rail
            .effective_panel_placement(ToolRailToolId::Containers),
        ToolRailPanelPlacement::Attached
    );
    assert_eq!(
        validated
            .tool_rail
            .effective_panel_placement(ToolRailToolId::Context),
        ToolRailPanelPlacement::Bottom
    );
    Ok(())
}

#[test]
fn tool_rail_enforces_toggle_sidebar_zone_guard_and_allows_hiding_all_items() -> AppResult<()> {
    let toggle = ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar);
    for forbidden in [ToolbarZone::LeftBottom, ToolbarZone::LeftBottomRight] {
        assert!(!toggle.allows_zone(forbidden));
        assert!(ToolbarItemId::Action(WorkbenchActionItemId::Settings).allows_zone(forbidden));
        assert!(ToolbarItemId::Tool(ToolRailToolId::Sftp).allows_zone(forbidden));
    }
    for zone in [
        ToolbarZone::TopLeft,
        ToolbarZone::TopRight,
        ToolbarZone::RightMain,
        ToolbarZone::RightBottom,
    ] {
        assert!(toggle.allows_zone(zone));
    }

    for forbidden in [ToolbarZone::LeftBottom, ToolbarZone::LeftBottomRight] {
        let mut snapshot = SettingsSnapshot::default();
        snapshot.tool_rail.zones.insert(toggle, forbidden);
        assert_eq!(
            snapshot.tool_rail.effective_zone(toggle),
            ToolbarZone::TopLeft
        );
        snapshot.tool_rail.hidden = ToolbarItemId::default_toolbar_order();

        let validated = snapshot.validated()?;
        assert_eq!(
            validated.tool_rail.zones.get(&toggle),
            Some(&ToolbarZone::TopLeft)
        );
        assert_eq!(
            validated.tool_rail.hidden,
            ToolbarItemId::default_toolbar_order()
        );
        for item in ToolbarItemId::default_toolbar_order() {
            assert!(validated.tool_rail.is_hidden(item));
        }
    }
    Ok(())
}

#[test]
fn tool_rail_reorder_drop_onto_supports_same_zone_swap_and_cross_zone_drop() {
    let toggle = ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar);
    let sftp_wb = ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench);
    let padlock = ToolbarItemId::Action(WorkbenchActionItemId::KeyVault);
    let settings_btn = ToolbarItemId::Action(WorkbenchActionItemId::Settings);
    let create_host = ToolbarItemId::Action(WorkbenchActionItemId::CreateHost);
    let sftp = ToolbarItemId::Tool(ToolRailToolId::Sftp);
    let snippets = ToolbarItemId::Tool(ToolRailToolId::Snippets);
    let tmux = ToolbarItemId::Tool(ToolRailToolId::Tmux);
    let context = ToolbarItemId::Tool(ToolRailToolId::Context);

    let zone_items = |rail: &ToolRailSettings, zone: ToolbarZone| -> Vec<ToolbarItemId> {
        rail.order
            .iter()
            .copied()
            .filter(|item| !rail.is_hidden(*item) && rail.effective_zone(*item) == zone)
            .collect()
    };

    let mut rail = ToolRailSettings::default();
    // The padlock after SFTP.
    rail.order.swap(1, 2);
    assert_eq!(
        zone_items(&rail, ToolbarZone::TopRight),
        vec![sftp_wb, padlock]
    );

    assert!(rail.reorder_drop_onto(sftp_wb, padlock, ToolbarZone::TopRight));
    assert_eq!(
        zone_items(&rail, ToolbarZone::TopRight),
        vec![padlock, sftp_wb]
    );

    assert!(rail.reorder_drop_onto(sftp_wb, padlock, ToolbarZone::TopRight));
    assert_eq!(
        zone_items(&rail, ToolbarZone::TopRight),
        vec![sftp_wb, padlock]
    );

    assert!(rail.reorder_drop_onto(sftp, tmux, ToolbarZone::RightMain));
    let right_main = zone_items(&rail, ToolbarZone::RightMain);
    let snippets_pos = right_main
        .iter()
        .position(|item| *item == snippets)
        .expect("snippets visible");
    let tmux_pos = right_main
        .iter()
        .position(|item| *item == tmux)
        .expect("tmux visible");
    let sftp_pos = right_main
        .iter()
        .position(|item| *item == sftp)
        .expect("sftp visible");
    assert!(snippets_pos < tmux_pos && tmux_pos < sftp_pos);

    assert!(rail.reorder_drop_onto(settings_btn, padlock, ToolbarZone::TopRight));
    assert_eq!(rail.effective_zone(settings_btn), ToolbarZone::TopRight);
    assert_eq!(
        zone_items(&rail, ToolbarZone::TopRight),
        vec![sftp_wb, settings_btn, padlock]
    );

    assert!(rail.reorder_drop_onto(sftp_wb, create_host, ToolbarZone::LeftBottomRight));
    assert_eq!(rail.effective_zone(sftp_wb), ToolbarZone::LeftBottomRight);
    assert_eq!(
        zone_items(&rail, ToolbarZone::LeftBottomRight),
        vec![sftp_wb, create_host]
    );

    rail.hidden.push(settings_btn);
    assert!(rail.is_hidden(settings_btn));
    assert!(rail.reorder_drop_onto(settings_btn, padlock, ToolbarZone::TopRight));
    assert!(!rail.is_hidden(settings_btn));
    assert_eq!(
        zone_items(&rail, ToolbarZone::TopRight),
        vec![settings_btn, padlock]
    );

    let snapshot = rail.clone();
    assert!(!rail.reorder_drop_onto(padlock, padlock, ToolbarZone::TopRight));
    assert!(!rail.reorder_drop_onto(context, padlock, ToolbarZone::TopRight));
    assert!(!rail.reorder_drop_onto(toggle, settings_btn, ToolbarZone::LeftBottom));
    assert!(!rail.reorder_drop_onto(toggle, create_host, ToolbarZone::LeftBottomRight));
    assert_eq!(rail, snapshot);
}

#[test]
fn tool_rail_reorder_drop_at_zone_end_appends_to_empty_and_non_empty_zones() {
    let toggle = ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar);
    let sftp_wb = ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench);
    let padlock = ToolbarItemId::Action(WorkbenchActionItemId::KeyVault);
    let create_host = ToolbarItemId::Action(WorkbenchActionItemId::CreateHost);
    let logs = ToolbarItemId::Tool(ToolRailToolId::Logs);
    let ports = ToolbarItemId::Tool(ToolRailToolId::Ports);
    let context = ToolbarItemId::Tool(ToolRailToolId::Context);

    let zone_items = |rail: &ToolRailSettings, zone: ToolbarZone| -> Vec<ToolbarItemId> {
        rail.order
            .iter()
            .copied()
            .filter(|item| !rail.is_hidden(*item) && rail.effective_zone(*item) == zone)
            .collect()
    };

    let mut rail = ToolRailSettings::default();
    // The padlock after SFTP.
    rail.order.swap(1, 2);

    assert!(rail.reorder_drop_at_zone_end(sftp_wb, ToolbarZone::TopRight));
    assert_eq!(
        zone_items(&rail, ToolbarZone::TopRight),
        vec![padlock, sftp_wb]
    );

    let before_noop = rail.clone();
    assert!(!rail.reorder_drop_at_zone_end(sftp_wb, ToolbarZone::TopRight));
    assert!(!rail.reorder_drop_at_zone_end(toggle, ToolbarZone::TopLeft));
    assert_eq!(rail, before_noop);

    assert!(rail.reorder_drop_at_zone_end(logs, ToolbarZone::LeftBottomRight));
    assert_eq!(rail.effective_zone(logs), ToolbarZone::LeftBottomRight);
    assert_eq!(
        zone_items(&rail, ToolbarZone::LeftBottomRight),
        vec![create_host, logs]
    );

    assert!(zone_items(&rail, ToolbarZone::RightBottom).is_empty());
    assert!(rail.reorder_drop_at_zone_end(ports, ToolbarZone::RightBottom));
    assert_eq!(rail.effective_zone(ports), ToolbarZone::RightBottom);
    assert_eq!(zone_items(&rail, ToolbarZone::RightBottom), vec![ports]);
    assert_eq!(rail.order.last(), Some(&ports));

    rail.hidden.push(ports);
    assert!(rail.reorder_drop_at_zone_end(ports, ToolbarZone::RightBottom));
    assert!(!rail.is_hidden(ports));
    assert_eq!(zone_items(&rail, ToolbarZone::RightBottom), vec![ports]);

    let snapshot = rail.clone();
    assert!(!rail.reorder_drop_at_zone_end(context, ToolbarZone::RightMain));
    assert!(!rail.reorder_drop_at_zone_end(toggle, ToolbarZone::LeftBottom));
    assert!(!rail.reorder_drop_at_zone_end(toggle, ToolbarZone::LeftBottomRight));
    assert_eq!(rail, snapshot);
}

#[test]
fn legacy_tool_rail_bottom_maps_into_zones_and_clears_bottom_field() -> AppResult<()> {
    let decoded: ToolRailSettings = toml::from_str(
        r#"
        order = ["sftp", "ports", "logs"]
        bottom = ["ports"]
        "#,
    )
    .expect("legacy toolRail TOML decodes");
    let snapshot = SettingsSnapshot {
        tool_rail: decoded,
        ..SettingsSnapshot::default()
    };
    let validated = snapshot.validated()?;

    assert!(validated.tool_rail.bottom.is_empty());
    assert_eq!(
        validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Ports)),
        ToolbarZone::RightBottom
    );
    assert_eq!(
        validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Logs)),
        ToolbarZone::RightMain
    );
    assert_eq!(
        validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Sftp)),
        ToolbarZone::RightMain
    );
    let encoded = toml::to_string(&validated.tool_rail).expect("encode normalized toolRail");
    assert!(!encoded.contains("bottom ="));
    Ok(())
}

#[test]
fn legacy_tool_rail_bottom_replaces_default_right_bottom_without_pulling_logs_back() -> AppResult<()>
{
    let decoded: ToolRailSettings = toml::from_str(
        r#"
        bottom = ["sftp"]
        "#,
    )
    .expect("legacy bottom-only toolRail TOML decodes");
    assert!(decoded.zones.is_empty());
    let snapshot = SettingsSnapshot {
        tool_rail: decoded,
        ..SettingsSnapshot::default()
    };
    let validated = snapshot.validated()?;

    assert!(validated.tool_rail.bottom.is_empty());
    assert_eq!(
        validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Sftp)),
        ToolbarZone::RightBottom
    );
    assert_eq!(
        validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Logs)),
        ToolbarZone::RightMain
    );

    let fresh_empty: ToolRailSettings = toml::from_str("").expect("empty toolRail TOML decodes");
    assert!(fresh_empty.zones.is_empty());
    assert!(fresh_empty.bottom.is_empty());
    let fresh_snapshot = SettingsSnapshot {
        tool_rail: fresh_empty,
        ..SettingsSnapshot::default()
    };
    let fresh_validated = fresh_snapshot.validated()?;
    assert!(fresh_validated.tool_rail.bottom.is_empty());
    assert_eq!(
        fresh_validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Logs)),
        ToolbarZone::RightBottom
    );
    assert_eq!(
        fresh_validated
            .tool_rail
            .effective_zone(ToolbarItemId::Tool(ToolRailToolId::Sftp)),
        ToolbarZone::RightMain
    );
    Ok(())
}

#[derive(Clone)]
struct SettingsState {
    settings: SettingsSnapshot,
    revision: Option<ConfigRevision>,
    next_revision: u64,
    saves: usize,
}

#[derive(Clone)]
struct MemoryConfigurationRepository {
    state: Arc<Mutex<SettingsState>>,
}

/// The palette was removed, but settings saved before still name it.
#[test]
fn settings_that_name_the_removed_command_palette_still_load() {
    let mut saved = serde_json::to_value(SettingsSnapshot::default()).expect("settings");
    let mut row = saved["keybindings"][0].clone();
    row["action"] = "workspace.commandPalette".into();
    saved["keybindings"].as_array_mut().expect("shortcuts").push(row);
    let rail = &mut saved["tool_rail"];
    rail["order"].as_array_mut().expect("order").insert(0, "commandPalette".into());
    rail["hidden"] = serde_json::json!(["commandPalette"]);
    rail["zones"]["commandPalette"] = "topRight".into();

    let loaded = serde_json::from_value::<SettingsSnapshot>(saved)
        .expect("old settings load")
        .validated()
        .expect("old settings are valid");
    assert_eq!(loaded, SettingsSnapshot::default().validated().expect("defaults"));
}

#[test]
fn defaults_include_quick_open_and_terminal_bindings() {
    let settings = SettingsSnapshot::default();
    let quick_open = settings
        .keybindings
        .iter()
        .find(|binding| binding.action == "workspace.quickOpen")
        .expect("Quick Open default exists");
    let terminal_search = settings
        .keybindings
        .iter()
        .find(|binding| binding.action == "terminal.search")
        .expect("Terminal Search default exists");
    let terminal_clear_scrollback = settings
        .keybindings
        .iter()
        .find(|binding| binding.action == "terminal.clearScrollback")
        .expect("Terminal Clear Scrollback default exists");
    let application_quit = settings
        .keybindings
        .iter()
        .find(|binding| binding.action == "application.quit")
        .expect("application quit default exists");

    assert_eq!(quick_open.scope, KeybindingScope::Workspace);
    assert_eq!(quick_open.windows_binding, "Ctrl+P");
    assert_eq!(quick_open.mac_binding, "Cmd+P");
    assert_eq!(terminal_search.scope, KeybindingScope::Terminal);
    assert_eq!(terminal_search.windows_binding, "Ctrl+F");
    assert_eq!(terminal_search.mac_binding, "Cmd+F");
    assert_eq!(terminal_clear_scrollback.scope, KeybindingScope::Terminal);
    assert_eq!(terminal_clear_scrollback.binding, "Ctrl+Shift+X");
    assert_eq!(terminal_clear_scrollback.windows_binding, "Ctrl+Shift+X");
    assert_eq!(terminal_clear_scrollback.mac_binding, "Cmd+K");
    assert_eq!(application_quit.scope, KeybindingScope::Global);
    assert_eq!(application_quit.windows_binding, "Ctrl+Shift+Q");
    assert_eq!(application_quit.mac_binding, "Cmd+Q");

    let terminal_paste = settings
        .keybindings
        .iter()
        .find(|binding| binding.action == "terminal.paste")
        .expect("terminal paste default exists");
    assert_eq!(terminal_paste.binding, "");
    assert_eq!(terminal_paste.windows_binding, "Ctrl+V");
    assert_eq!(
        terminal_paste.linux_binding.as_deref(),
        Some("Ctrl+Shift+V")
    );
    assert_eq!(terminal_paste.mac_binding, "Cmd+V");
    assert_eq!(terminal_paste.scope, KeybindingScope::Terminal);
}

#[test]
fn validated_settings_preserves_missing_actions_and_empty_keybindings() {
    let mut settings = SettingsSnapshot::default();
    settings.keybindings.retain(|binding| {
        !matches!(
            binding.action.as_str(),
            "application.quit" | "terminal.paste"
        )
    });
    let validated = settings.validated().expect("partial settings validate");
    assert!(validated.keybindings.iter().all(|binding| !matches!(
        binding.action.as_str(),
        "application.quit" | "terminal.paste"
    )));

    let mut intentionally_empty = SettingsSnapshot::default();
    intentionally_empty.keybindings.clear();
    assert!(
        intentionally_empty
            .validated()
            .expect("empty keybindings remain valid")
            .keybindings
            .is_empty()
    );
}

#[test]
fn validated_settings_preserves_explicitly_disabled_paste_bindings() {
    let mut settings = SettingsSnapshot::default();
    let paste = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.paste")
        .expect("paste default exists");
    paste.binding.clear();
    paste.windows_binding.clear();
    paste.linux_binding = Some(String::new());
    paste.mac_binding.clear();

    let validated = settings.validated().expect("explicit disable validates");
    let paste = validated
        .keybindings
        .iter()
        .find(|binding| binding.action == "terminal.paste")
        .expect("explicit paste row remains");

    assert!(paste.binding.is_empty());
    assert!(paste.windows_binding.is_empty());
    assert_eq!(paste.linux_binding.as_deref(), Some(""));
    assert!(paste.mac_binding.is_empty());
}

#[test]
fn optional_platform_bindings_obey_the_existing_length_limit() {
    let mut settings = SettingsSnapshot::default();
    let paste = settings
        .keybindings
        .iter_mut()
        .find(|binding| binding.action == "terminal.paste")
        .expect("paste default exists");
    paste.linux_binding = Some("x".repeat(129));
    assert!(settings.validated().is_err());
}

#[test]
fn validated_workbench_layout_bounds_logical_content_dimensions() {
    let mut settings = SettingsSnapshot::default();
    assert_eq!(settings.workbench_layout.top_panel_height, 240);
    assert_eq!(settings.workbench_layout.bottom_panel_height, 240);
    settings.workbench_layout.host_sidebar_width = 1;
    settings
        .workbench_layout
        .dock_panel_widths
        .insert(ToolRailToolId::Sftp, u16::MAX);
    settings
        .workbench_layout
        .dock_panel_widths
        .insert(ToolRailToolId::Containers, 1);
    settings.workbench_layout.top_panel_height = u16::MAX;
    settings.workbench_layout.bottom_panel_height = 0;

    let validated = settings.validated().unwrap();
    assert_eq!(validated.workbench_layout.host_sidebar_width, 168);
    assert_eq!(
        validated.workbench_layout.dock_panel_widths[&ToolRailToolId::Sftp],
        1_360
    );
    assert_eq!(
        validated.workbench_layout.dock_panel_widths[&ToolRailToolId::Containers],
        130
    );
    assert_eq!(validated.workbench_layout.top_panel_height, 4_000);
    assert_eq!(validated.workbench_layout.bottom_panel_height, 180);
    assert!(!validated.workbench_layout.host_sidebar_collapsed);
}

impl MemoryConfigurationRepository {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SettingsState {
                settings: SettingsSnapshot::default(),
                revision: None,
                next_revision: 1,
                saves: 0,
            })),
        }
    }

    fn replace_externally(&self, settings: SettingsSnapshot) {
        let mut state = self.state.lock().expect("settings state is not poisoned");
        state.settings = settings;
        state.revision = Some(ConfigRevision::from_sha256("external-revision".to_owned()));
    }
}

#[async_trait]
impl SettingsRepository for MemoryConfigurationRepository {
    async fn load_settings(&self) -> AppResult<VersionedSettings> {
        let state = self.state.lock().expect("settings state is not poisoned");
        Ok(VersionedSettings {
            settings: state.settings.clone(),
            revision: state.revision.clone(),
        })
    }

    async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        let mut state = self.state.lock().expect("settings state is not poisoned");
        if state.revision != expected_revision {
            return Err(AppError::conflict("revision"));
        }
        let revision =
            ConfigRevision::from_sha256(format!("typed-settings-{}", state.next_revision));
        state.next_revision += 1;
        state.saves += 1;
        state.settings = settings.clone();
        state.revision = Some(revision.clone());
        Ok(VersionedSettings {
            settings,
            revision: Some(revision),
        })
    }
}

#[async_trait]
impl ConfigurationRepository for MemoryConfigurationRepository {
    fn recovery_state(&self) -> ConfigurationRecoveryState {
        ConfigurationRecoveryState {
            mode: ConfigurationMode::ReadWrite,
            issues: Vec::new(),
        }
    }

    async fn read(&self, _path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        Err(AppError::unsupported("typed"))
    }

    async fn write(
        &self,
        _path: ConfigDocumentPath,
        _source: String,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        Err(AppError::unsupported("typed"))
    }

    fn configuration_guide_status(&self) -> ConfigurationGuideStatus {
        ConfigurationGuideStatus::Current
    }
}

#[tokio::test]
async fn settings_use_case_saves_typed_projection_with_revision() {
    let repository = MemoryConfigurationRepository::new();
    let service = PreferencesService::new(Arc::new(repository.clone()));
    let initial = service
        .load_settings()
        .await
        .expect("typed default settings load");
    let mut changed = initial.settings;
    changed.theme_mode = ThemeMode::Light;

    let saved = service
        .save_settings(changed.clone(), initial.revision)
        .await
        .expect("typed settings save succeeds");
    let reloaded = service
        .load_settings()
        .await
        .expect("typed settings reload succeeds");

    assert_eq!(saved.settings, changed);
    assert_eq!(reloaded.settings, changed);
    assert!(saved.revision.is_some());
}

#[tokio::test]
async fn invalid_settings_are_rejected_before_repository_write() {
    let repository = MemoryConfigurationRepository::new();
    let service = PreferencesService::new(Arc::new(repository.clone()));
    let loaded = service
        .load_settings()
        .await
        .expect("typed default settings load");
    let mut invalid = loaded.settings.clone();
    invalid.terminal.font_size = 9;

    assert!(
        service
            .save_settings(invalid, loaded.revision)
            .await
            .is_err()
    );
    assert_eq!(
        repository
            .state
            .lock()
            .expect("settings state is not poisoned")
            .saves,
        0
    );
}

#[tokio::test]
async fn stale_settings_revision_is_returned_without_overwriting_external_change() {
    let repository = MemoryConfigurationRepository::new();
    let service = PreferencesService::new(Arc::new(repository.clone()));
    let loaded = service
        .load_settings()
        .await
        .expect("typed default settings load");
    let mut external = loaded.settings.clone();
    external.theme_mode = ThemeMode::Light;
    repository.replace_externally(external.clone());

    service
        .save_settings(loaded.settings, loaded.revision)
        .await
        .expect_err("stale settings revision must conflict");
    assert_eq!(
        service
            .load_settings()
            .await
            .expect("external typed value remains readable")
            .settings,
        external
    );
}

#[test]
fn settings_without_the_padlock_get_it_next_to_its_neighbour() -> AppResult<()> {
    let padlock = ToolbarItemId::Action(WorkbenchActionItemId::KeyVault);
    let neighbour = ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench);
    let mut older = SettingsSnapshot::default();
    older.tool_rail.order.retain(|item| *item != padlock);
    older.tool_rail.order.reverse();
    older.tool_rail.zones.remove(&padlock);

    let rail = older.validated()?.tool_rail;
    let position = |wanted| rail.order.iter().position(|item| *item == wanted).expect("item");
    assert_eq!(position(padlock) + 1, position(neighbour));
    assert_eq!(rail.effective_zone(padlock), ToolbarZone::TopRight);
    Ok(())
}

#[test]
fn groups_of_the_program_keep_a_chosen_name_and_icon() -> AppResult<()> {
    let mut settings = SettingsSnapshot::default();
    assert_eq!(settings.serial_ports.group_icon, "cable");
    assert_eq!(settings.android.group_icon, "smartphone");
    settings.serial_ports.group_name = "Płytki ".to_owned();
    settings.serial_ports.group_icon = String::new();
    settings.android.group_name = "x".repeat(65);
    settings.android.group_icon = "../Phone".to_owned();
    let settings = settings.validated()?;
    assert_eq!(settings.serial_ports.group_name, "Płytki ");
    assert_eq!(settings.serial_ports.group_icon, "");
    assert_eq!(settings.android.group_name, "");
    assert_eq!(settings.android.group_icon, "");
    Ok(())
}
