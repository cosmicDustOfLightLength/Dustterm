//! Broadcast to split panes: headers and toolbar.

mod toolbar;

pub(crate) fn broadcast_draft_error(draft: &str) -> Option<gpui_kit::SharedString> {
    if draft.len() > 16 * 1024 {
        Some(crate::locale::text(
            "Command exceeds 16 KiB. Shorten it before sending; the draft is preserved.",
        ))
    } else if draft.contains('\0') {
        Some(crate::locale::text(
            "Command contains a null character. Remove it before sending.",
        ))
    } else {
        None
    }
}

pub(crate) use toolbar::{
    WorkspaceBroadcastBar, WorkspaceBroadcastBarEvent, WorkspaceBroadcastBarProjection,
    WorkspaceBroadcastDeliveryProjection, WorkspaceBroadcastTargetProjection,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PaneBroadcastProjection {
    pub visible: bool,
    pub selected: bool,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WorkspaceBroadcastTargetMode {
    #[default]
    All,
    Current,
    Custom,
}
