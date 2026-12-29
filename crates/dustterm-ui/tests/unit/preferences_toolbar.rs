
use dustterm_application::preferences::{
    ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId, ToolbarItemId, ToolbarZone,
    WorkbenchActionItemId,
};

use super::{
    ToolbarBucket, apply_drop_item_onto, apply_restore_default_editable, apply_set_item_visible,
    apply_set_item_zone, apply_set_tool_placement, apply_show_all_editable, bucket_items,
};

#[test]
fn toolbar_settings_zone_switch_enforces_toggle_sidebar_constraint() {
    let editable = ToolbarItemId::default_toolbar_order();
    let mut settings = ToolRailSettings::default();
    let toggle = ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar);
    let settings_action = ToolbarItemId::Action(WorkbenchActionItemId::Settings);
    let logs = ToolbarItemId::Tool(ToolRailToolId::Logs);

    assert!(!apply_set_item_zone(
        &mut settings,
        &editable,
        toggle,
        ToolbarZone::LeftBottom
    ));
    assert!(!apply_set_item_zone(
        &mut settings,
        &editable,
        toggle,
        ToolbarZone::LeftBottomRight
    ));
    assert_eq!(settings.effective_zone(toggle), ToolbarZone::TopLeft);

    assert!(apply_set_item_zone(
        &mut settings,
        &editable,
        settings_action,
        ToolbarZone::LeftBottomRight
    ));
    assert_eq!(
        settings.effective_zone(settings_action),
        ToolbarZone::LeftBottomRight
    );

    assert!(apply_set_item_zone(
        &mut settings,
        &editable,
        logs,
        ToolbarZone::LeftBottom
    ));
    assert_eq!(settings.effective_zone(logs), ToolbarZone::LeftBottom);
}

#[test]
fn toolbar_settings_drop_onto_swaps_two_items_forward_and_supports_hidden_bucket() {
    let editable = ToolbarItemId::default_toolbar_order()
        .into_iter()
        .filter(|item| *item != ToolbarItemId::Action(WorkbenchActionItemId::KeyVault))
        .collect::<Vec<_>>();
    let mut settings = ToolRailSettings::default();
    let sftp = ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench);
    let palette = ToolbarItemId::Action(WorkbenchActionItemId::CommandPalette);
    let top_right = ToolbarBucket::Zone(ToolbarZone::TopRight);

    assert_eq!(
        bucket_items(&settings, &editable, top_right),
        [sftp, palette]
    );
    assert!(apply_drop_item_onto(
        &mut settings,
        &editable,
        sftp,
        palette,
        top_right
    ));
    assert_eq!(
        bucket_items(&settings, &editable, top_right),
        [palette, sftp]
    );

    assert!(apply_drop_item_onto(
        &mut settings,
        &editable,
        sftp,
        palette,
        top_right
    ));
    assert_eq!(
        bucket_items(&settings, &editable, top_right),
        [sftp, palette]
    );

    assert!(apply_set_item_visible(
        &mut settings,
        &editable,
        sftp,
        false
    ));
    assert!(apply_set_item_visible(
        &mut settings,
        &editable,
        palette,
        false
    ));
    assert_eq!(
        bucket_items(&settings, &editable, ToolbarBucket::Hidden),
        [sftp, palette]
    );
    assert!(apply_drop_item_onto(
        &mut settings,
        &editable,
        sftp,
        palette,
        ToolbarBucket::Hidden
    ));
    assert_eq!(
        bucket_items(&settings, &editable, ToolbarBucket::Hidden),
        [palette, sftp]
    );
}

#[test]
fn toolbar_settings_supports_all_five_panel_placements() {
    let editable = ToolbarItemId::default_toolbar_order();
    let mut settings = ToolRailSettings::default();
    for placement in [
        ToolRailPanelPlacement::Top,
        ToolRailPanelPlacement::Bottom,
        ToolRailPanelPlacement::Left,
        ToolRailPanelPlacement::Center,
        ToolRailPanelPlacement::Attached,
    ] {
        assert!(apply_set_tool_placement(
            &mut settings,
            &editable,
            ToolRailToolId::Logs,
            placement
        ));
        assert_eq!(
            settings.effective_panel_placement(ToolRailToolId::Logs),
            placement
        );
    }
}

#[test]
fn toolbar_settings_visibility_show_all_and_restore_default() {
    let editable = ToolbarItemId::default_toolbar_order();
    let mut settings = ToolRailSettings::default();
    let sftp = ToolbarItemId::Tool(ToolRailToolId::Sftp);
    let palette = ToolbarItemId::Action(WorkbenchActionItemId::CommandPalette);

    assert!(apply_set_item_visible(
        &mut settings,
        &editable,
        sftp,
        false
    ));
    assert!(apply_set_item_visible(
        &mut settings,
        &editable,
        palette,
        false
    ));
    assert!(settings.is_hidden(sftp));
    assert!(settings.is_hidden(palette));

    assert!(apply_set_item_zone(
        &mut settings,
        &editable,
        sftp,
        ToolbarZone::TopLeft
    ));
    assert!(apply_set_tool_placement(
        &mut settings,
        &editable,
        ToolRailToolId::Sftp,
        ToolRailPanelPlacement::Top
    ));

    assert!(apply_show_all_editable(&mut settings, &editable));
    assert!(!settings.is_hidden(sftp));
    assert!(!settings.is_hidden(palette));
    assert_eq!(settings.effective_zone(sftp), ToolbarZone::TopLeft);
    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Sftp),
        ToolRailPanelPlacement::Top
    );

    assert!(apply_restore_default_editable(&mut settings, &editable));
    assert_eq!(settings.effective_zone(sftp), ToolbarZone::RightMain);
    assert_eq!(
        settings.effective_panel_placement(ToolRailToolId::Sftp),
        ToolRailPanelPlacement::Attached
    );
    assert!(settings.hidden.is_empty());
}
