//! Port for the size and position of the main window.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::AppResult;

const MIN_WINDOW_WIDTH: u32 = 640;
const MIN_WINDOW_HEIGHT: u32 = 420;
const MAX_WINDOW_DIMENSION: u32 = 16_384;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WindowRect {
    pub fn is_valid(self) -> bool {
        (MIN_WINDOW_WIDTH..=MAX_WINDOW_DIMENSION).contains(&self.width)
            && (MIN_WINDOW_HEIGHT..=MAX_WINDOW_DIMENSION).contains(&self.height)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowStateSnapshot {
    pub normal_bounds: WindowRect,
    pub maximized: bool,
    pub fullscreen: bool,
    pub host_navigation: Option<HostNavigationWindowState>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostNavigationWindowState {
    pub expanded_group_ids: Vec<String>,
    pub scroll_offset: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowStateSource {
    Current,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowStateLoad {
    Missing,
    Restored {
        snapshot: WindowStateSnapshot,
        revision: Option<u64>,
        source: WindowStateSource,
    },
    Unavailable {
        reason: WindowStateUnavailableReason,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowStateUnavailableReason {
    Corrupt,
    UnsupportedSchemaVersion(u32),
    StorageUnavailable,
    StorageLockUnavailable,
}

impl WindowStateUnavailableReason {
    pub fn safe_message(&self) -> String {
        match self {
            Self::Corrupt => "The window state file is damaged; the original was kept and will not be written this time.".to_owned(),
            Self::UnsupportedSchemaVersion(version) => {
                format!("Window state version {version} is not supported; the original file was kept and will not be written.")
            }
            Self::StorageUnavailable => "The window state store is unavailable; the default window layout is used this time.".to_owned(),
            Self::StorageLockUnavailable => {
                "Another process is updating the window state store; it will not be overwritten this time.".to_owned()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosePolicy {
    HideToTray,
    RequestQuit,
}

pub fn close_policy(tray_installed: bool) -> ClosePolicy {
    if tray_installed {
        ClosePolicy::HideToTray
    } else {
        ClosePolicy::RequestQuit
    }
}

#[async_trait]
pub trait WindowStateRepository: Send + Sync + 'static {
    async fn load(&self) -> AppResult<WindowStateLoad>;

    async fn compare_and_swap(
        &self,
        expected_revision: Option<u64>,
        snapshot: WindowStateSnapshot,
    ) -> AppResult<u64>;
}
