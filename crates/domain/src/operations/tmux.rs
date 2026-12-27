//! tmux targets and sessions; nothing is run here.

use serde::{Deserialize, Serialize};

use crate::identity::HostId;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxTarget {
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    pub socket_name: Option<String>,
    pub socket_path: Option<String>,
    pub tmux_path: Option<String>,
}

impl TmuxTarget {
    pub fn validate(&self) -> Result<(), TmuxTargetError> {
        if self.socket_name.is_some() && self.socket_path.is_some() {
            return Err(TmuxTargetError::ConflictingSocketOptions);
        }
        if self
            .socket_name
            .as_deref()
            .into_iter()
            .chain(self.socket_path.as_deref())
            .chain(self.tmux_path.as_deref())
            .any(|value| value.trim().is_empty() || value.chars().any(char::is_control))
        {
            return Err(TmuxTargetError::InvalidText);
        }
        if let Some(profile_id) = self.profile_id.as_deref() {
            if profile_id.trim().is_empty() || profile_id.chars().any(char::is_control) {
                return Err(TmuxTargetError::InvalidProfileId);
            }
            if self.host_id.is_some() {
                return Err(TmuxTargetError::ProfileRequiresLocalTarget);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxTargetError {
    ConflictingSocketOptions,
    InvalidText,
    InvalidProfileId,
    ProfileRequiresLocalTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxSession {
    pub id: String,
    pub name: String,
    pub attached: bool,
    pub clients: u32,
    pub windows: u32,
    pub current_path: Option<String>,
    pub created_at: Option<u64>,
    pub activity_at: Option<u64>,
    pub target_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxWindow {
    pub id: String,
    #[serde(default)]
    pub index: u32,
    pub name: String,
    pub active: bool,
    pub pane_count: u32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub layout: Option<String>,
    #[serde(default)]
    pub flags: Option<String>,
    pub current_path: Option<String>,
    pub target_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxPane {
    pub id: String,
    #[serde(default)]
    pub index: u32,
    pub session_id: String,
    pub window_id: String,
    pub title: String,
    pub current_command: String,
    pub current_path: Option<String>,
    pub width: u32,
    pub height: u32,
    pub active: bool,
    pub dead: bool,
    pub target_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxPaneCapture {
    pub pane_id: String,
    pub text: String,
    pub captured_lines: u32,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxAttachPlan {
    pub target: TmuxTarget,
    pub session_id: String,
    pub session_name: String,
    pub program: String,
    pub arguments: Vec<String>,
    pub working_directory: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmuxMutationReceipt {
    pub session: TmuxSession,
    pub refresh_required: bool,
}
