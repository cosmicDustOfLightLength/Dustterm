//! Selection inside a folder; it is trimmed after a refresh.

use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SelectionGesture {
    Replace,
    Toggle,
    Extend,
    AddRange,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct FileSelection {
    names: BTreeSet<String>,
    anchor: Option<String>,
}

impl FileSelection {
    pub(super) fn select_only(&mut self, name: &str) {
        self.names.clear();
        self.names.insert(name.to_owned());
        self.anchor = Some(name.to_owned());
    }

    pub(super) fn apply(
        &mut self,
        name: &str,
        ordered_names: &[String],
        gesture: SelectionGesture,
    ) {
        if !ordered_names.iter().any(|visible| visible == name) {
            return;
        }

        match gesture {
            SelectionGesture::Replace => {
                self.names.clear();
                self.names.insert(name.to_owned());
                self.anchor = Some(name.to_owned());
            }
            SelectionGesture::Toggle => {
                if !self.names.remove(name) {
                    self.names.insert(name.to_owned());
                }
                self.anchor = Some(name.to_owned());
            }
            SelectionGesture::Extend | SelectionGesture::AddRange => {
                let Some(target) = ordered_names.iter().position(|visible| visible == name) else {
                    return;
                };
                let anchor_name = self
                    .anchor
                    .as_deref()
                    .filter(|anchor| ordered_names.iter().any(|visible| visible == anchor))
                    .unwrap_or(name);
                let Some(anchor) = ordered_names
                    .iter()
                    .position(|visible| visible == anchor_name)
                else {
                    return;
                };
                if gesture == SelectionGesture::Extend {
                    self.names.clear();
                }
                for visible in &ordered_names[anchor.min(target)..=anchor.max(target)] {
                    self.names.insert(visible.clone());
                }
                self.anchor = Some(anchor_name.to_owned());
            }
        }
    }

    pub(super) fn select_all(&mut self, ordered_names: &[String]) {
        self.names = ordered_names.iter().cloned().collect();
        if self
            .anchor
            .as_ref()
            .is_none_or(|anchor| !self.names.contains(anchor))
        {
            self.anchor = ordered_names.first().cloned();
        }
    }

    pub(super) fn retain_visible(&mut self, ordered_names: &[String]) {
        self.names
            .retain(|name| ordered_names.iter().any(|visible| visible == name));
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| !ordered_names.iter().any(|visible| visible == anchor))
        {
            self.anchor = None;
        }
    }

    pub(super) fn clear(&mut self) {
        self.names.clear();
        self.anchor = None;
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/files_selection.rs"]
mod tests;
