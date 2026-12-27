//! Lets the application log what the user activated. Only element IDs and action names are
//! reported, never typed text.

use std::sync::OnceLock;

static OBSERVER: OnceLock<fn(kind: &'static str, name: &str)> = OnceLock::new();

/// Installs the process-wide observer of clicks and actions; later calls have no effect.
pub fn set_ui_trace(observer: fn(kind: &'static str, name: &str)) {
    let _ = OBSERVER.set(observer);
}

pub(crate) fn report(kind: &'static str, name: impl FnOnce() -> String) {
    if let Some(observer) = OBSERVER.get() {
        observer(kind, &name());
    }
}

/// The last own names are enough to recognize a control; Rust type names add nothing.
pub(crate) fn element_name(id: Option<&crate::GlobalElementId>) -> String {
    let names: Vec<String> = id
        .into_iter()
        .flat_map(|id| id.iter())
        .map(ToString::to_string)
        .filter(|name| !name.contains("::"))
        .collect();
    names[names.len().saturating_sub(2)..].join(" / ")
}
