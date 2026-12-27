//! File tree that loads folders when needed, with selection per endpoint.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui_kit::base::{TreeItem, TreeState};
use gpui_kit::{Context, Entity, Subscription};
use dustterm_domain::files::{DirectoryListing, FileEndpoint, FileEntry, FileEntryKind};
use tokio_util::sync::CancellationToken;

use super::selection::SelectionGesture;

#[derive(Default)]
pub(super) struct FileTreeBrowser {
    root: Option<FileEndpoint>,
    root_generation: u64,
    revision: u64,
    next_request_id: u64,
    next_node_id: u64,
    directories: HashMap<FileEndpoint, TreeDirectoryState>,
    expanded: HashSet<FileEndpoint>,
    selected: HashSet<FileEndpoint>,
    anchor: Option<FileEndpoint>,
    focused: Option<FileEndpoint>,
    node_ids: HashMap<TreeNodeKey, String>,
    node_by_id: HashMap<String, TreeNode>,
}

#[derive(Clone)]
enum TreeDirectoryState {
    Unloaded,
    Loading {
        request_id: u64,
        cancellation: Arc<TreeRequestCancellation>,
    },
    Loaded(Vec<FileEntry>),
    Failed(String),
}

#[derive(Clone, Debug)]
enum TreeDirectorySnapshot {
    Unloaded,
    Loaded(Vec<FileEntry>),
    Failed(String),
}

#[derive(Clone, Debug)]
pub(super) struct FileTreeContextSnapshot {
    root: FileEndpoint,
    directories: HashMap<FileEndpoint, TreeDirectorySnapshot>,
    expanded: HashSet<FileEndpoint>,
    selected: HashSet<FileEndpoint>,
    anchor: Option<FileEndpoint>,
    focused: Option<FileEndpoint>,
}

impl FileTreeContextSnapshot {
    pub(super) fn is_for_directory(&self, directory: &FileEndpoint) -> bool {
        self.root == *directory
            && self.directories.iter().all(|(endpoint, state)| {
                endpoint.same_filesystem(directory)
                    && match state {
                        TreeDirectorySnapshot::Loaded(entries) => entries
                            .iter()
                            .all(|entry| entry.endpoint.same_filesystem(directory)),
                        TreeDirectorySnapshot::Unloaded | TreeDirectorySnapshot::Failed(_) => true,
                    }
            })
    }

    pub(super) fn contains_entry(&self, selected: &FileEntry) -> bool {
        self.directories.values().any(|state| matches!(state, TreeDirectorySnapshot::Loaded(entries) if entries.contains(selected)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TreeNode {
    Entry(FileEndpoint),
    Retry(FileEndpoint),
    Placeholder,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum TreeNodeKey {
    Entry(FileEndpoint),
    Placeholder {
        directory: FileEndpoint,
        kind: PlaceholderKind,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PlaceholderKind {
    Unloaded,
    Loading,
    Empty,
    Failed,
}

#[derive(Clone, Default)]
pub(super) struct TreeNodeMap {
    pub(super) entries: HashMap<FileEndpoint, FileEntry>,
    pub(super) nodes: HashMap<String, TreeNode>,
    pub(super) visible_endpoints: Vec<FileEndpoint>,
    pub(super) selected: HashSet<FileEndpoint>,
}

pub(super) struct TreeProjection {
    pub(super) items: Vec<TreeItem>,
    pub(super) nodes: TreeNodeMap,
    pub(super) focused_id: Option<String>,
    pub(super) revision: u64,
}

pub(super) struct TreeTransferSelectionPlan {
    pub(super) roots: Vec<FileEntry>,
    pub(super) included_descendants: usize,
}

pub(super) struct TreeWidget {
    pub(super) state: Entity<TreeState>,
    pub(super) node_map: TreeNodeMap,
    pub(super) projected_revision: u64,
    _event_subscription: Subscription,
    _observer_subscription: Subscription,
}

impl TreeWidget {
    pub(super) fn new(
        side: usize,
        state: Entity<TreeState>,
        cx: &mut Context<super::FilesPane>,
    ) -> Self {
        let event_subscription = cx.subscribe(&state, move |pane, tree, event, cx| {
            pane.handle_tree_event(side, tree, event.clone(), cx);
        });
        let observer_subscription = cx.observe(&state, move |pane, tree, cx| {
            pane.handle_tree_focus_changed(side, tree, cx);
        });
        Self {
            state,
            node_map: TreeNodeMap::default(),
            projected_revision: u64::MAX,
            _event_subscription: event_subscription,
            _observer_subscription: observer_subscription,
        }
    }
}

#[derive(Default)]
pub(super) struct TreeRequestCancellation {
    cancelled: AtomicBool,
    task_token: Mutex<Option<CancellationToken>>,
}

impl TreeRequestCancellation {
    pub(super) fn bind_task_token(&self, token: CancellationToken) {
        let cancel_now = {
            let mut task_token = self
                .task_token
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.cancelled.load(Ordering::Acquire) {
                true
            } else {
                *task_token = Some(token.clone());
                false
            }
        };
        if cancel_now {
            token.cancel();
        }
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let task_token = self
            .task_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(token) = task_token {
            token.cancel();
        }
    }
}

impl FileTreeBrowser {
    pub(super) fn capture_context(&self) -> Option<FileTreeContextSnapshot> {
        let root = self.root.clone()?;
        let directories = self
            .directories
            .iter()
            .map(|(endpoint, state)| {
                let state = match state {
                    TreeDirectoryState::Loading { .. } => return None,
                    TreeDirectoryState::Unloaded => TreeDirectorySnapshot::Unloaded,
                    TreeDirectoryState::Loaded(entries) => {
                        TreeDirectorySnapshot::Loaded(entries.clone())
                    }
                    TreeDirectoryState::Failed(error) => {
                        TreeDirectorySnapshot::Failed(error.clone())
                    }
                };
                Some((endpoint.clone(), state))
            })
            .collect::<Option<HashMap<_, _>>>()?;
        Some(FileTreeContextSnapshot {
            root,
            directories,
            expanded: self.expanded.clone(),
            selected: self.selected.clone(),
            anchor: self.anchor.clone(),
            focused: self.focused.clone(),
        })
    }

    pub(super) fn from_context(snapshot: FileTreeContextSnapshot, generation: u64) -> Self {
        Self {
            root: Some(snapshot.root),
            root_generation: generation,
            revision: 1,
            directories: snapshot
                .directories
                .into_iter()
                .map(|(endpoint, state)| {
                    let state = match state {
                        TreeDirectorySnapshot::Unloaded => TreeDirectoryState::Unloaded,
                        TreeDirectorySnapshot::Loaded(entries) => {
                            TreeDirectoryState::Loaded(entries)
                        }
                        TreeDirectorySnapshot::Failed(error) => TreeDirectoryState::Failed(error),
                    };
                    (endpoint, state)
                })
                .collect(),
            expanded: snapshot.expanded,
            selected: snapshot.selected,
            anchor: snapshot.anchor,
            focused: snapshot.focused,
            ..Self::default()
        }
    }

    pub(super) fn rebind_generation(&mut self, generation: u64) {
        self.cancel_pending_requests();
        self.root_generation = generation;
    }

    pub(super) fn begin_root_request(&mut self, _endpoint: &FileEndpoint, generation: u64) {
        self.cancel_pending_requests();
        self.root_generation = generation;
        self.touch();
    }

    pub(super) fn set_root_listing(
        &mut self,
        directory: FileEndpoint,
        generation: u64,
        entries: Vec<FileEntry>,
        show_hidden: bool,
    ) -> usize {
        if self.root_generation != generation {
            return 0;
        }

        let same_root = self.root.as_ref() == Some(&directory);
        let selected_before = self.selected.len();
        if !same_root {
            self.clear_cached_tree();
            self.root = Some(directory.clone());
        } else {
            let root_directories = entries
                .iter()
                .filter(|entry| entry.kind == FileEntryKind::Directory)
                .map(|entry| entry.endpoint.clone())
                .collect::<HashSet<_>>();
            self.expanded.retain(|expanded| {
                root_directories.contains(expanded)
                    || root_directories
                        .iter()
                        .any(|root_dir| is_descendant_endpoint(expanded, root_dir))
            });
            self.directories
                .retain(|cached_directory, _| cached_directory == &directory);
        }

        self.root = Some(directory.clone());
        self.root_generation = generation;
        self.directories
            .insert(directory, TreeDirectoryState::Loaded(entries));
        self.prune_selection_preserving_pending_expanded(show_hidden);
        self.touch();
        selected_before.saturating_sub(self.selected.len())
    }

    pub(super) fn invalidate_directory_for_refresh(&mut self, endpoint: &FileEndpoint) -> bool {
        if self.root.as_ref() == Some(endpoint) || !self.is_directory_entry(endpoint) {
            return false;
        }
        if let Some(TreeDirectoryState::Loading { cancellation, .. }) =
            self.directories.get(endpoint)
        {
            cancellation.cancel();
        }
        self.directories
            .insert(endpoint.clone(), TreeDirectoryState::Unloaded);
        self.touch();
        true
    }

    pub(super) fn expanded_unloaded_children(&self, parent: &FileEndpoint) -> Vec<FileEndpoint> {
        let Some(TreeDirectoryState::Loaded(entries)) = self.directories.get(parent) else {
            return Vec::new();
        };
        entries
            .iter()
            .filter(|entry| {
                entry.kind == FileEntryKind::Directory
                    && self.expanded.contains(&entry.endpoint)
                    && matches!(
                        self.directories.get(&entry.endpoint),
                        None | Some(TreeDirectoryState::Unloaded)
                    )
            })
            .map(|entry| entry.endpoint.clone())
            .collect()
    }

    pub(super) fn begin_directory_request(
        &mut self,
        endpoint: &FileEndpoint,
        generation: u64,
    ) -> Option<(u64, Arc<TreeRequestCancellation>)> {
        if self.root_generation != generation || !self.is_directory_entry(endpoint) {
            return None;
        }
        match self.directories.get(endpoint) {
            Some(TreeDirectoryState::Loading { .. } | TreeDirectoryState::Loaded(_)) => {
                return None;
            }
            Some(TreeDirectoryState::Unloaded | TreeDirectoryState::Failed(_)) | None => {}
        }

        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        let request_id = self.next_request_id;
        let cancellation = Arc::new(TreeRequestCancellation::default());
        self.directories.insert(
            endpoint.clone(),
            TreeDirectoryState::Loading {
                request_id,
                cancellation: Arc::clone(&cancellation),
            },
        );
        self.touch();
        Some((request_id, cancellation))
    }

    pub(super) fn complete_directory_request(
        &mut self,
        endpoint: &FileEndpoint,
        generation: u64,
        request_id: u64,
        show_hidden: bool,
        result: Result<DirectoryListing, String>,
    ) -> bool {
        if self.root_generation != generation
            || !matches!(
                self.directories.get(endpoint),
                Some(TreeDirectoryState::Loading {
                    request_id: current,
                    ..
                }) if *current == request_id
            )
        {
            return false;
        }

        let state = match result {
            Ok(listing)
                if listing.directory == *endpoint
                    && listing.entries.iter().all(|entry| {
                        super::parent_endpoint(&entry.endpoint).as_ref() == Some(endpoint)
                            && super::endpoint_name(&entry.endpoint).as_deref()
                                == Some(entry.name.as_str())
                    }) =>
            {
                let child_directories = listing
                    .entries
                    .iter()
                    .filter(|entry| entry.kind == FileEntryKind::Directory)
                    .map(|entry| entry.endpoint.clone())
                    .collect::<HashSet<_>>();
                self.expanded.retain(|expanded| {
                    !is_descendant_endpoint(expanded, endpoint)
                        || child_directories.contains(expanded)
                        || child_directories
                            .iter()
                            .any(|child| is_descendant_endpoint(expanded, child))
                });
                let stale_directories = self
                    .directories
                    .keys()
                    .filter(|cached| {
                        is_descendant_endpoint(cached, endpoint)
                            && !child_directories.contains(*cached)
                            && !child_directories
                                .iter()
                                .any(|child| is_descendant_endpoint(cached, child))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                for stale in stale_directories {
                    if let Some(TreeDirectoryState::Loading { cancellation, .. }) =
                        self.directories.remove(&stale)
                    {
                        cancellation.cancel();
                    }
                }
                TreeDirectoryState::Loaded(listing.entries)
            }
            Ok(_) => TreeDirectoryState::Failed(
                locale::text("The file service returned a different directory. Click to retry.")
                    .to_string(),
            ),
            Err(message) => TreeDirectoryState::Failed(message),
        };
        self.directories.insert(endpoint.clone(), state);
        self.prune_selection_preserving_pending_expanded(show_hidden);
        self.touch();
        true
    }

    pub(super) fn collapse(&mut self, endpoint: &FileEndpoint) -> usize {
        self.expanded.remove(endpoint);
        self.expanded
            .retain(|candidate| !is_descendant_endpoint(candidate, endpoint));
        for (directory, state) in &mut self.directories {
            if (directory == endpoint || is_descendant_endpoint(directory, endpoint))
                && let TreeDirectoryState::Loading { cancellation, .. } = state
            {
                cancellation.cancel();
                *state = TreeDirectoryState::Unloaded;
            }
        }
        let before = self.selected.len();
        self.selected.retain(|candidate| {
            candidate == endpoint || !is_descendant_endpoint(candidate, endpoint)
        });
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| is_descendant_endpoint(anchor, endpoint))
        {
            self.anchor = None;
        }
        if self
            .focused
            .as_ref()
            .is_some_and(|focused| is_descendant_endpoint(focused, endpoint))
        {
            self.focused = Some(endpoint.clone());
        }
        self.touch();
        before.saturating_sub(self.selected.len())
    }

    pub(super) fn expand(&mut self, endpoint: &FileEndpoint) {
        if self.expanded.insert(endpoint.clone()) {
            self.touch();
        }
    }

    pub(super) fn set_focused(&mut self, endpoint: Option<FileEndpoint>) {
        self.focused = endpoint;
    }

    pub(super) fn entry(&self, endpoint: &FileEndpoint) -> Option<FileEntry> {
        self.directories.values().find_map(|state| match state {
            TreeDirectoryState::Loaded(entries) => entries
                .iter()
                .find(|entry| &entry.endpoint == endpoint)
                .cloned(),
            _ => None,
        })
    }

    pub(super) fn visible_endpoints(&self, show_hidden: bool) -> Vec<FileEndpoint> {
        let Some(root) = self.root.as_ref() else {
            return Vec::new();
        };
        let Some(TreeDirectoryState::Loaded(entries)) = self.directories.get(root) else {
            return Vec::new();
        };
        let mut visible = Vec::new();
        let mut visited = HashSet::new();
        self.collect_visible(entries, show_hidden, &mut visible, &mut visited);
        visible
    }

    pub(super) fn selected_entries(&self, show_hidden: bool) -> Vec<FileEntry> {
        self.visible_endpoints(show_hidden)
            .into_iter()
            .filter(|endpoint| self.selected.contains(endpoint))
            .filter_map(|endpoint| self.entry(&endpoint))
            .collect()
    }

    pub(super) fn transfer_selection_plan(&self, show_hidden: bool) -> TreeTransferSelectionPlan {
        let selected = self.selected_entries(show_hidden);
        let selected_count = selected.len();
        let selected_directories = selected
            .iter()
            .filter(|entry| entry.kind == FileEntryKind::Directory)
            .map(|entry| entry.endpoint.clone())
            .collect::<HashSet<_>>();
        let roots = selected
            .into_iter()
            .filter(|entry| {
                !has_selected_directory_ancestor(&entry.endpoint, &selected_directories)
            })
            .collect::<Vec<_>>();

        TreeTransferSelectionPlan {
            included_descendants: selected_count.saturating_sub(roots.len()),
            roots,
        }
    }

    pub(super) fn selected_entries_postorder(&self, show_hidden: bool) -> Vec<FileEntry> {
        selected_entries_in_postorder(self.selected_entries(show_hidden))
    }

    pub(super) fn root_entries(&self, show_hidden: bool) -> Vec<FileEntry> {
        let Some(root) = self.root.as_ref() else {
            return Vec::new();
        };
        let Some(TreeDirectoryState::Loaded(entries)) = self.directories.get(root) else {
            return Vec::new();
        };
        sorted_visible_entries(entries, show_hidden)
    }

    pub(super) fn is_selected(&self, endpoint: &FileEndpoint) -> bool {
        self.selected.contains(endpoint)
    }

    pub(super) fn apply_selection(
        &mut self,
        endpoint: &FileEndpoint,
        visible: &[FileEndpoint],
        gesture: SelectionGesture,
    ) {
        if !visible.iter().any(|candidate| candidate == endpoint) {
            return;
        }
        match gesture {
            SelectionGesture::Replace => {
                self.selected.clear();
                self.selected.insert(endpoint.clone());
                self.anchor = Some(endpoint.clone());
            }
            SelectionGesture::Toggle => {
                if !self.selected.remove(endpoint) {
                    self.selected.insert(endpoint.clone());
                }
                self.anchor = Some(endpoint.clone());
            }
            SelectionGesture::Extend | SelectionGesture::AddRange => {
                let Some(target) = visible.iter().position(|candidate| candidate == endpoint)
                else {
                    return;
                };
                let anchor = self
                    .anchor
                    .as_ref()
                    .and_then(|anchor| visible.iter().position(|candidate| candidate == anchor))
                    .unwrap_or(target);
                if gesture == SelectionGesture::Extend {
                    self.selected.clear();
                }
                for candidate in &visible[anchor.min(target)..=anchor.max(target)] {
                    self.selected.insert(candidate.clone());
                }
                self.anchor = Some(visible[anchor].clone());
            }
        }
        self.touch();
    }

    pub(super) fn toggle_select_all(&mut self, visible: &[FileEndpoint]) {
        if !visible.is_empty()
            && visible
                .iter()
                .all(|endpoint| self.selected.contains(endpoint))
        {
            self.selected.clear();
            self.anchor = None;
            self.touch();
            return;
        }
        self.selected = visible.iter().cloned().collect();
        self.anchor = visible.first().cloned();
        self.touch();
    }

    pub(super) fn select_only(&mut self, endpoint: &FileEndpoint) {
        self.selected.clear();
        self.selected.insert(endpoint.clone());
        self.anchor = Some(endpoint.clone());
        self.focused = Some(endpoint.clone());
        self.touch();
    }

    pub(super) fn select_endpoints(&mut self, endpoints: impl IntoIterator<Item = FileEndpoint>) {
        let endpoints = endpoints.into_iter().collect::<Vec<_>>();
        self.anchor = endpoints.first().cloned();
        self.selected = endpoints.into_iter().collect();
        if self
            .focused
            .as_ref()
            .is_none_or(|focused| !self.selected.contains(focused))
        {
            self.focused = self.anchor.clone();
        }
        self.touch();
    }

    pub(super) fn retain_visible_selection(&mut self, show_hidden: bool) -> usize {
        let visible = self
            .visible_endpoints(show_hidden)
            .into_iter()
            .collect::<HashSet<_>>();
        let before = self.selected.len();
        self.selected.retain(|endpoint| visible.contains(endpoint));
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| !visible.contains(anchor))
        {
            self.anchor = None;
        }
        self.touch();
        before.saturating_sub(self.selected.len())
    }

    pub(super) fn projection(&mut self, show_hidden: bool) -> TreeProjection {
        let root_entries = self
            .root
            .as_ref()
            .and_then(|root| self.directories.get(root))
            .and_then(|state| match state {
                TreeDirectoryState::Loaded(entries) => Some(entries.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let mut nodes = TreeNodeMap::default();
        let mut items = Vec::new();
        for entry in sorted_visible_entries(&root_entries, show_hidden) {
            items.push(self.build_entry_item(entry, show_hidden, &mut nodes));
        }
        nodes.visible_endpoints = self.visible_endpoints(show_hidden);
        let visible = nodes
            .visible_endpoints
            .iter()
            .cloned()
            .collect::<HashSet<_>>();
        nodes.selected = self.selected.intersection(&visible).cloned().collect();
        let focused_id = self
            .focused
            .as_ref()
            .and_then(|focused| self.node_ids.get(&TreeNodeKey::Entry(focused.clone())))
            .cloned();
        self.node_by_id = nodes.nodes.clone();
        TreeProjection {
            items,
            nodes,
            focused_id,
            revision: self.revision,
        }
    }

    pub(super) fn cancel_pending_requests(&mut self) {
        let mut changed = false;
        for state in self.directories.values_mut() {
            if let TreeDirectoryState::Loading { cancellation, .. } = state {
                cancellation.cancel();
                *state = TreeDirectoryState::Unloaded;
                changed = true;
            }
        }
        if changed {
            self.touch();
        }
    }

    fn build_entry_item(
        &mut self,
        entry: FileEntry,
        show_hidden: bool,
        nodes: &mut TreeNodeMap,
    ) -> TreeItem {
        let endpoint = entry.endpoint.clone();
        let node_id = self.node_id(TreeNodeKey::Entry(endpoint.clone()));
        self.node_by_id
            .insert(node_id.clone(), TreeNode::Entry(endpoint.clone()));
        nodes
            .nodes
            .insert(node_id.clone(), TreeNode::Entry(endpoint.clone()));
        nodes.entries.insert(endpoint.clone(), entry.clone());

        let children =
            if entry.kind == FileEntryKind::Directory {
                let state = self
                    .directories
                    .get(&endpoint)
                    .cloned()
                    .unwrap_or(TreeDirectoryState::Unloaded);
                match state {
                    TreeDirectoryState::Loaded(entries) => {
                        let visible = sorted_visible_entries(&entries, show_hidden);
                        if visible.is_empty() {
                            vec![self.placeholder_item(
                                &endpoint,
                                PlaceholderKind::Empty,
                                locale::text("Empty directory").to_string(),
                                true,
                                nodes,
                            )]
                        } else {
                            visible
                                .into_iter()
                                .map(|entry| self.build_entry_item(entry, show_hidden, nodes))
                                .collect()
                        }
                    }
                    TreeDirectoryState::Loading { .. } => vec![self.placeholder_item(
                        &endpoint,
                        PlaceholderKind::Loading,
                        locale::text("Loading…").to_string(),
                        true,
                        nodes,
                    )],
                    TreeDirectoryState::Failed(message) => vec![
                        self.placeholder_item(
                            &endpoint,
                            PlaceholderKind::Failed,
                            locale::text(format!("Load failed · {message} · click to retry"))
                                .to_string(),
                            false,
                            nodes,
                        ),
                    ],
                    TreeDirectoryState::Unloaded => vec![self.placeholder_item(
                        &endpoint,
                        PlaceholderKind::Unloaded,
                        locale::text("Expand to read directory").to_string(),
                        true,
                        nodes,
                    )],
                }
            } else {
                Vec::new()
            };

        let accessible_label = if self.selected.contains(&endpoint) {
            locale::text(format!("{}, selected", entry.name)).to_string()
        } else {
            entry.name
        };
        TreeItem::new(node_id, accessible_label)
            .children(children)
            .expanded(self.expanded.contains(&endpoint))
    }

    fn placeholder_item(
        &mut self,
        directory: &FileEndpoint,
        kind: PlaceholderKind,
        label: String,
        disabled: bool,
        nodes: &mut TreeNodeMap,
    ) -> TreeItem {
        let id = self.node_id(TreeNodeKey::Placeholder {
            directory: directory.clone(),
            kind,
        });
        nodes.nodes.insert(
            id.clone(),
            if kind == PlaceholderKind::Failed {
                TreeNode::Retry(directory.clone())
            } else {
                TreeNode::Placeholder
            },
        );
        TreeItem::new(id, label).disabled(disabled)
    }

    fn node_id(&mut self, key: TreeNodeKey) -> String {
        if let Some(id) = self.node_ids.get(&key) {
            return id.clone();
        }
        self.next_node_id = self.next_node_id.wrapping_add(1).max(1);
        let id = format!("file-tree-node-{}", self.next_node_id);
        self.node_ids.insert(key, id.clone());
        id
    }

    fn collect_visible(
        &self,
        entries: &[FileEntry],
        show_hidden: bool,
        output: &mut Vec<FileEndpoint>,
        visited: &mut HashSet<FileEndpoint>,
    ) {
        for entry in sorted_visible_entries(entries, show_hidden) {
            if !visited.insert(entry.endpoint.clone()) {
                continue;
            }
            output.push(entry.endpoint.clone());
            if entry.kind != FileEntryKind::Directory || !self.expanded.contains(&entry.endpoint) {
                continue;
            }
            if let Some(TreeDirectoryState::Loaded(children)) =
                self.directories.get(&entry.endpoint)
            {
                self.collect_visible(children, show_hidden, output, visited);
            }
        }
    }

    fn is_directory_entry(&self, endpoint: &FileEndpoint) -> bool {
        self.directories.values().any(|state| {
            matches!(state, TreeDirectoryState::Loaded(entries) if entries.iter().any(|entry| {
                &entry.endpoint == endpoint && entry.kind == FileEntryKind::Directory
            }))
        })
    }

    fn prune_selection_preserving_pending_expanded(&mut self, show_hidden: bool) {
        let visible = self
            .visible_endpoints(show_hidden)
            .into_iter()
            .collect::<HashSet<_>>();
        let pending_expanded = self
            .expanded
            .iter()
            .filter(|dir| {
                matches!(
                    self.directories.get(*dir),
                    None | Some(TreeDirectoryState::Unloaded | TreeDirectoryState::Loading { .. })
                )
            })
            .cloned()
            .collect::<Vec<_>>();
        let keep = |endpoint: &FileEndpoint| {
            visible.contains(endpoint)
                || pending_expanded
                    .iter()
                    .any(|dir| is_descendant_endpoint(endpoint, dir))
        };
        self.selected.retain(keep);
        if self.anchor.as_ref().is_some_and(|anchor| !keep(anchor)) {
            self.anchor = None;
        }
        if self.focused.as_ref().is_some_and(|focused| !keep(focused)) {
            self.focused = None;
        }
    }

    fn clear_cached_tree(&mut self) {
        self.cancel_pending_requests();
        self.root = None;
        self.directories.clear();
        self.expanded.clear();
        self.selected.clear();
        self.anchor = None;
        self.focused = None;
        self.node_ids.clear();
        self.node_by_id.clear();
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

fn sorted_visible_entries(entries: &[FileEntry], show_hidden: bool) -> Vec<FileEntry> {
    let mut visible = entries
        .iter()
        .filter(|entry| show_hidden || !super::render::browser::is_hidden_entry(entry))
        .cloned()
        .collect::<Vec<_>>();
    visible.sort_by(|left, right| {
        super::render::browser::entry_sort_key(left)
            .cmp(&super::render::browser::entry_sort_key(right))
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    visible
}

pub(super) fn is_descendant_endpoint(candidate: &FileEndpoint, ancestor: &FileEndpoint) -> bool {
    let mut current = candidate.clone();
    while let Some(parent) = super::parent_endpoint(&current) {
        if &parent == ancestor {
            return true;
        }
        if parent == current {
            return false;
        }
        current = parent;
    }
    false
}

fn has_selected_directory_ancestor(
    candidate: &FileEndpoint,
    selected_directories: &HashSet<FileEndpoint>,
) -> bool {
    let mut current = candidate.clone();
    while let Some(parent) = super::parent_endpoint(&current) {
        if parent == current {
            return false;
        }
        if selected_directories.contains(&parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn selected_entries_in_postorder(entries: Vec<FileEntry>) -> Vec<FileEntry> {
    let mut ordered = Vec::with_capacity(entries.len());
    let mut directories = Vec::<FileEntry>::new();

    for entry in entries {
        while directories
            .last()
            .is_some_and(|directory| !is_descendant_endpoint(&entry.endpoint, &directory.endpoint))
        {
            if let Some(directory) = directories.pop() {
                ordered.push(directory);
            }
        }

        if entry.kind == FileEntryKind::Directory {
            directories.push(entry);
        } else {
            ordered.push(entry);
        }
    }

    ordered.extend(directories.into_iter().rev());
    ordered
}

use crate::locale;

#[cfg(test)]
#[path = "../../../tests/unit/files_tree.rs"]
mod tests;
