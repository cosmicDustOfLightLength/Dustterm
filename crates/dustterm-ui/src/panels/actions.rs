//! Content entries use the normal GPUI actions.

#[derive(Clone, Debug, PartialEq)]
pub struct OpenContentTab {
    pub content_id: String,
    pub title: String,
    pub state_version: u32,
    pub state: serde_json::Value,
}
