//! Tabs and tab groups; the view only sends events to Root.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, EventEmitter, ParentElement as _, Pixels, Point,
    ScrollHandle, SharedString, Styled as _, Subscription, Task, Window,
    component::{
        Disableable as _, FocusableExt as _, Sizable as _, WindowExt as _,
        button::ButtonVariant,
        checkbox::Checkbox,
        input::{InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use dustterm_application::workspace::{WorkspaceTabGroupColor, WorkspaceTargetRef};
use dustterm_domain::{identity::TabId, workspace::TerminalLayoutNode};

use crate::{features::connections::HostNavigation, theme::ThemeTokens};

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceTabProjection {
    pub id: TabId,
    pub title: SharedString,
    pub group_id: Option<String>,
    pub active: bool,
    pub kind: WorkspaceTabKind,
    pub layout: Option<TerminalLayoutNode>,
    /// The icon of the connection type; only terminals have one.
    pub icon: Option<gpui_kit::assets::IconName>,
    /// The saved host, whose chosen icon goes before the one above.
    pub host: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTabGroupProjection {
    pub id: String,
    pub title: SharedString,
    pub color: Option<WorkspaceTabGroupColor>,
    pub collapsed: bool,
    pub order: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceTabKind {
    Terminal,
    SftpTransfer,
    SftpWorkbench,
    FileWorkspace,
    WorkspaceFile,
    Preferences,
    Extension(SharedString),
    Unsupported(SharedString),
}

impl WorkspaceTabKind {
    pub(crate) fn is_transient(&self) -> bool {
        matches!(self, Self::SftpWorkbench | Self::Preferences)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum WorkspaceTabDragSource {
    Tab(TabId),
    Group(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabDropPlacement {
    Before,
    After,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceFileTabAction {
    CopyFullPath,
    Reload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceTabEvent {
    FileAction {
        tab_id: TabId,
        action: WorkspaceFileTabAction,
    },
    Activate(TabId),
    TransferWindow(TabId),
    Duplicate(TabId),
    Disconnect(TabId),
    Close(TabId),
    CloseBatch(WorkspaceCloseBatchIntent),
    Reorder {
        tab_id: TabId,
        target_index: usize,
    },
    DropOnTab {
        tab_id: TabId,
        target_tab_id: TabId,
        placement: TabDropPlacement,
    },
    MoveToUngroupedEnd(TabId),
    MoveWithinGroup {
        tab_id: TabId,
        group_id: String,
        direction: GroupTabMoveDirection,
    },
    MoveToGroup {
        tab_id: TabId,
        group_id: Option<String>,
    },
    CreateGroupForTab {
        tab_id: TabId,
        title: String,
    },
    RenameTab {
        tab_id: TabId,
        title: String,
    },
    RenameGroup {
        group_id: String,
        title: String,
    },
    SetGroupColor {
        group_id: String,
        color: Option<WorkspaceTabGroupColor>,
    },
    SetGroupCollapsed {
        group_id: String,
        collapsed: bool,
    },
    MoveGroup {
        group_id: String,
        before_group_id: Option<String>,
    },
    MoveGroupStep {
        group_id: String,
        direction: GroupTabMoveDirection,
    },
    DropGroupOnTab {
        group_id: String,
        target_tab_id: TabId,
        placement: TabDropPlacement,
    },
    Ungroup(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkspaceTabCloseConfirmationFocusPhase {
    Requested,
    Confirmed,
    Cancelled,
}

/// Close confirmation binds focus capture to either one tab or the batch's frozen target list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WorkspaceTabCloseConfirmationFocusTarget {
    Tab(TabId),
    Batch(WorkspaceCloseBatchIntent),
}

pub(crate) type WorkspaceTabCloseConfirmationFocusHook = Rc<
    dyn Fn(
        WorkspaceTabCloseConfirmationFocusPhase,
        &WorkspaceTabCloseConfirmationFocusTarget,
        u64,
        &mut Window,
        &mut Context<WorkspaceTabs>,
    ),
>;

#[derive(Clone)]
pub(crate) struct WorkspaceTabCloseConfirmationPreferenceHook {
    pub(crate) can_disable: Rc<dyn Fn(&gpui_kit::App) -> bool>,
    pub(crate) disable: Rc<dyn Fn(&mut gpui_kit::App)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ActiveCloseConfirmation {
    request_id: u64,
    target: Option<WorkspaceTabCloseConfirmationFocusTarget>,
    dont_ask_again: bool,
}

fn append_transient_tab_projection(
    projections: &mut Vec<WorkspaceTabProjection>,
    tab_id: &TabId,
    title: SharedString,
    kind: WorkspaceTabKind,
    active: bool,
) -> bool {
    if projections.iter().any(|tab| &tab.id == tab_id) {
        return false;
    }
    if active {
        for tab in projections.iter_mut() {
            tab.active = false;
        }
    }
    projections.push(WorkspaceTabProjection {
        id: tab_id.clone(),
        title,
        group_id: None,
        active,
        kind,
        layout: None,
        icon: None,
        host: None,
    });
    true
}

pub(crate) fn append_shared_sftp_workbench_projection(
    projections: &mut Vec<WorkspaceTabProjection>,
    tab_id: &TabId,
    active: bool,
) -> bool {
    append_transient_tab_projection(
        projections,
        tab_id,
        crate::locale::text("SFTP Workbench"),
        WorkspaceTabKind::SftpWorkbench,
        active,
    )
}

pub(crate) fn append_preferences_tab_projection(
    projections: &mut Vec<WorkspaceTabProjection>,
    tab_id: &TabId,
    active: bool,
) -> bool {
    append_transient_tab_projection(
        projections,
        tab_id,
        crate::locale::text("Settings"),
        WorkspaceTabKind::Preferences,
        active,
    )
}

pub(crate) fn partition_transient_tabs_close_batch(
    intent: &WorkspaceCloseBatchIntent,
    transient_ids: &[&TabId],
) -> Option<(Vec<TabId>, WorkspaceCloseBatchIntent)> {
    if transient_ids.is_empty() {
        return Some((Vec::new(), intent.clone()));
    }
    let is_transient_id = |candidate: &TabId| transient_ids.contains(&candidate);
    let invalid_anchor = match intent {
        WorkspaceCloseBatchIntent::Group { .. } => false,
        WorkspaceCloseBatchIntent::ToRight { anchor_tab_id, .. } => is_transient_id(anchor_tab_id),
        WorkspaceCloseBatchIntent::Others { keep_tab_id, .. }
        | WorkspaceCloseBatchIntent::GroupOthers { keep_tab_id, .. } => {
            is_transient_id(keep_tab_id)
        }
        WorkspaceCloseBatchIntent::OutsideGroup { keep_tab_ids, .. } => {
            keep_tab_ids.iter().any(is_transient_id)
        }
    };
    let mut removed_transient_ids = Vec::new();
    for tab_id in intent.tab_ids() {
        if is_transient_id(tab_id) && !removed_transient_ids.contains(tab_id) {
            removed_transient_ids.push(tab_id.clone());
        }
    }
    if invalid_anchor
        || (!removed_transient_ids.is_empty()
            && matches!(
                intent,
                WorkspaceCloseBatchIntent::Group { .. }
                    | WorkspaceCloseBatchIntent::GroupOthers { .. }
            ))
    {
        return None;
    }
    if removed_transient_ids.is_empty() {
        return Some((Vec::new(), intent.clone()));
    }

    let remaining = intent
        .tab_ids()
        .iter()
        .filter(|tab_id| !is_transient_id(tab_id))
        .cloned()
        .collect::<Vec<_>>();
    let filtered = match intent {
        WorkspaceCloseBatchIntent::Group { group_id, .. } => WorkspaceCloseBatchIntent::Group {
            group_id: group_id.clone(),
            tab_ids: remaining,
        },
        WorkspaceCloseBatchIntent::ToRight { anchor_tab_id, .. } => {
            WorkspaceCloseBatchIntent::ToRight {
                anchor_tab_id: anchor_tab_id.clone(),
                tab_ids: remaining,
            }
        }
        WorkspaceCloseBatchIntent::Others { keep_tab_id, .. } => {
            WorkspaceCloseBatchIntent::Others {
                keep_tab_id: keep_tab_id.clone(),
                tab_ids: remaining,
            }
        }
        WorkspaceCloseBatchIntent::GroupOthers {
            group_id,
            keep_tab_id,
            ..
        } => WorkspaceCloseBatchIntent::GroupOthers {
            group_id: group_id.clone(),
            keep_tab_id: keep_tab_id.clone(),
            tab_ids: remaining,
        },
        WorkspaceCloseBatchIntent::OutsideGroup {
            group_id,
            keep_tab_ids,
            ..
        } => WorkspaceCloseBatchIntent::OutsideGroup {
            group_id: group_id.clone(),
            keep_tab_ids: keep_tab_ids.clone(),
            tab_ids: remaining,
        },
    };
    Some((removed_transient_ids, filtered))
}

#[allow(dead_code)]
pub(crate) fn partition_shared_sftp_workbench_close_batch(
    intent: &WorkspaceCloseBatchIntent,
    workbench_tab_id: &TabId,
) -> Option<(bool, WorkspaceCloseBatchIntent)> {
    let (removed, filtered) = partition_transient_tabs_close_batch(intent, &[workbench_tab_id])?;
    Some((!removed.is_empty(), filtered))
}

pub(crate) fn workspace_tab_event_targets(event: &WorkspaceTabEvent, tab_id: &TabId) -> bool {
    match event {
        WorkspaceTabEvent::FileAction { tab_id: target, .. }
        | WorkspaceTabEvent::Activate(target)
        | WorkspaceTabEvent::TransferWindow(target)
        | WorkspaceTabEvent::Duplicate(target)
        | WorkspaceTabEvent::Disconnect(target)
        | WorkspaceTabEvent::Close(target)
        | WorkspaceTabEvent::Reorder { tab_id: target, .. }
        | WorkspaceTabEvent::MoveWithinGroup { tab_id: target, .. }
        | WorkspaceTabEvent::MoveToGroup { tab_id: target, .. }
        | WorkspaceTabEvent::MoveToUngroupedEnd(target)
        | WorkspaceTabEvent::CreateGroupForTab { tab_id: target, .. }
        | WorkspaceTabEvent::RenameTab { tab_id: target, .. } => target == tab_id,
        WorkspaceTabEvent::DropOnTab {
            tab_id: source,
            target_tab_id,
            ..
        } => source == tab_id || target_tab_id == tab_id,
        WorkspaceTabEvent::CloseBatch(intent) => {
            intent.tab_ids().contains(tab_id)
                || match intent {
                    WorkspaceCloseBatchIntent::ToRight { anchor_tab_id, .. } => {
                        anchor_tab_id == tab_id
                    }
                    WorkspaceCloseBatchIntent::Others { keep_tab_id, .. }
                    | WorkspaceCloseBatchIntent::GroupOthers { keep_tab_id, .. } => {
                        keep_tab_id == tab_id
                    }
                    WorkspaceCloseBatchIntent::OutsideGroup { keep_tab_ids, .. } => {
                        keep_tab_ids.contains(tab_id)
                    }
                    WorkspaceCloseBatchIntent::Group { .. } => false,
                }
        }
        WorkspaceTabEvent::DropGroupOnTab { target_tab_id, .. } => target_tab_id == tab_id,
        WorkspaceTabEvent::RenameGroup { .. }
        | WorkspaceTabEvent::SetGroupColor { .. }
        | WorkspaceTabEvent::SetGroupCollapsed { .. }
        | WorkspaceTabEvent::MoveGroup { .. }
        | WorkspaceTabEvent::MoveGroupStep { .. }
        | WorkspaceTabEvent::Ungroup(_) => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceTabsCreateEvent {
    Local,
    Target(WorkspaceTargetRef),
}

pub(super) fn workspace_file_context_action_events(
    kind: &WorkspaceTabKind,
    tab_id: &TabId,
) -> Vec<WorkspaceTabEvent> {
    if !matches!(kind, WorkspaceTabKind::WorkspaceFile) {
        return Vec::new();
    }

    [
        WorkspaceFileTabAction::CopyFullPath,
        WorkspaceFileTabAction::Reload,
    ]
    .into_iter()
    .map(|action| WorkspaceTabEvent::FileAction {
        tab_id: tab_id.clone(),
        action,
    })
    .collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupTabMoveDirection {
    Earlier,
    Later,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceCloseBatchIntent {
    Group {
        group_id: String,
        tab_ids: Vec<TabId>,
    },
    ToRight {
        anchor_tab_id: TabId,
        tab_ids: Vec<TabId>,
    },
    Others {
        keep_tab_id: TabId,
        tab_ids: Vec<TabId>,
    },
    GroupOthers {
        group_id: String,
        keep_tab_id: TabId,
        tab_ids: Vec<TabId>,
    },
    OutsideGroup {
        group_id: String,
        keep_tab_ids: Vec<TabId>,
        tab_ids: Vec<TabId>,
    },
}

impl WorkspaceCloseBatchIntent {
    pub fn tab_ids(&self) -> &[TabId] {
        match self {
            Self::Group { tab_ids, .. }
            | Self::ToRight { tab_ids, .. }
            | Self::Others { tab_ids, .. }
            | Self::GroupOthers { tab_ids, .. }
            | Self::OutsideGroup { tab_ids, .. } => tab_ids,
        }
    }
}

pub struct WorkspaceTabs {
    projection: Vec<WorkspaceTabProjection>,
    attention_tabs: HashSet<TabId>,
    /// Tabs with a remote terminal or a serial port, and whether any of them is connected.
    connections: HashMap<TabId, bool>,
    groups: Vec<WorkspaceTabGroupProjection>,
    host_navigation: Option<Entity<HostNavigation>>,
    create_target_picker_open: bool,
    create_target_query: String,
    create_target_search_input: Option<Entity<InputState>>,
    create_target_search_subscription: Option<Subscription>,
    show_tab_numbers: bool,
    name_input: Option<Entity<InputState>>,
    name_subscription: Option<Subscription>,
    name_key_subscription: Option<Subscription>,
    name_key_snapshot: Rc<Cell<Option<WorkspaceNameEditKeySnapshot>>>,
    name_error: Option<SharedString>,
    name_edit_target: Option<WorkspaceNameEditTarget>,
    name_edit_generation: u64,
    confirm_terminal_close: bool,
    secondary_window: bool,
    active_close_confirmation: Option<ActiveCloseConfirmation>,
    close_confirmation_generation: u64,
    close_confirmation_focus_hook: Option<WorkspaceTabCloseConfirmationFocusHook>,
    close_confirmation_preference_hook: Option<WorkspaceTabCloseConfirmationPreferenceHook>,
    tab_focus_handles: HashMap<TabId, gpui_kit::FocusHandle>,
    group_focus_handles: HashMap<String, gpui_kit::FocusHandle>,
    roving_focus_tab_id: Option<TabId>,
    hovered_tab_id: Option<TabId>,
    drag_scroll_task: Option<Task<()>>,
    drag_scroll_generation: u64,
    drag_scroll_source: Option<WorkspaceTabDragSource>,
    scroll_handle: ScrollHandle,
    show_tab_picker: bool,
    tab_reveal_generation: u64,
    pending_tab_reveal: Option<PendingTabReveal>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TabRevealReason {
    ActiveSelection,
    KeyboardFocus,
}

#[derive(Clone)]
struct PendingTabReveal {
    tab_id: TabId,
    generation: u64,
    expected_offset: Point<Pixels>,
    reason: TabRevealReason,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum WorkspaceNameEditTarget {
    CreateGroup { tab_id: TabId },
    RenameTab { tab_id: TabId },
    RenameGroup { group_id: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WorkspaceNameEditKeySnapshot {
    generation: u64,
    action: WorkspaceNameEditKeyAction,
    was_composing: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorkspaceNameEditKeyAction {
    Submit,
    Cancel,
}

fn workspace_name_edit_key_action(key: &str) -> Option<WorkspaceNameEditKeyAction> {
    match key.to_ascii_lowercase().as_str() {
        "enter" => Some(WorkspaceNameEditKeyAction::Submit),
        "escape" => Some(WorkspaceNameEditKeyAction::Cancel),
        _ => None,
    }
}

fn capture_workspace_name_edit_key(
    snapshot: &Cell<Option<WorkspaceNameEditKeySnapshot>>,
    generation: u64,
    key: &str,
    input_is_focused: bool,
    was_composing: bool,
) {
    let Some(action) = workspace_name_edit_key_action(key) else {
        snapshot.set(None);
        return;
    };
    snapshot.set(input_is_focused.then_some(WorkspaceNameEditKeySnapshot {
        generation,
        action,
        was_composing,
    }));
}

fn take_workspace_name_edit_key_action(
    snapshot: &Cell<Option<WorkspaceNameEditKeySnapshot>>,
    generation: u64,
    key: &str,
) -> Option<WorkspaceNameEditKeyAction> {
    let captured = snapshot.take()?;
    let action = workspace_name_edit_key_action(key)?;
    (captured.generation == generation && captured.action == action && !captured.was_composing)
        .then_some(action)
}

fn workspace_name_edit_event(target: WorkspaceNameEditTarget, title: String) -> WorkspaceTabEvent {
    match target {
        WorkspaceNameEditTarget::CreateGroup { tab_id } => {
            WorkspaceTabEvent::CreateGroupForTab { tab_id, title }
        }
        WorkspaceNameEditTarget::RenameTab { tab_id } => {
            WorkspaceTabEvent::RenameTab { tab_id, title }
        }
        WorkspaceNameEditTarget::RenameGroup { group_id } => {
            WorkspaceTabEvent::RenameGroup { group_id, title }
        }
    }
}

fn tab_drop_event(
    tab_id: TabId,
    target_tab_id: TabId,
    placement: TabDropPlacement,
) -> WorkspaceTabEvent {
    WorkspaceTabEvent::DropOnTab {
        tab_id,
        target_tab_id,
        placement,
    }
}

pub(super) fn trailing_tab_drop_event(
    tab_id: &TabId,
    projection: &[WorkspaceTabProjection],
) -> Option<WorkspaceTabEvent> {
    if !projection
        .iter()
        .any(|tab| &tab.id == tab_id && !tab.kind.is_transient())
    {
        return None;
    }
    if projection
        .last()
        .is_some_and(|last| &last.id == tab_id && last.group_id.is_none())
    {
        return None;
    }
    Some(WorkspaceTabEvent::MoveToUngroupedEnd(tab_id.clone()))
}

pub(super) fn tab_drop_placement(
    position: Point<Pixels>,
    bounds: Bounds<Pixels>,
) -> TabDropPlacement {
    if position.x < bounds.left() + bounds.size.width / 2. {
        TabDropPlacement::Before
    } else {
        TabDropPlacement::After
    }
}

pub(super) fn group_header_drop_event(
    dragged_group_id: &str,
    target_group_id: &str,
    target_first_tab_id: Option<&TabId>,
    target_last_tab_id: Option<&TabId>,
    placement: TabDropPlacement,
) -> Option<WorkspaceTabEvent> {
    if dragged_group_id == target_group_id {
        return None;
    }
    let target_tab_id = match placement {
        TabDropPlacement::Before => target_first_tab_id?,
        TabDropPlacement::After => target_last_tab_id?,
    };
    Some(WorkspaceTabEvent::DropGroupOnTab {
        group_id: dragged_group_id.to_owned(),
        target_tab_id: target_tab_id.clone(),
        placement,
    })
}

pub(super) fn workspace_tab_keyboard_target_index(
    ordered_tab_ids: &[TabId],
    current_tab_id: &TabId,
    key: &str,
) -> Option<usize> {
    if ordered_tab_ids.is_empty() {
        return None;
    }
    let current = ordered_tab_ids
        .iter()
        .position(|tab_id| tab_id == current_tab_id)?;
    match key.to_ascii_lowercase().as_str() {
        "left" | "arrowleft" => Some(if current == 0 {
            ordered_tab_ids.len() - 1
        } else {
            current - 1
        }),
        "right" | "arrowright" => Some((current + 1) % ordered_tab_ids.len()),
        "home" => Some(0),
        "end" => Some(ordered_tab_ids.len() - 1),
        _ => None,
    }
}

pub(super) fn next_tab_drag_scroll_offset(
    pointer: Point<Pixels>,
    viewport: Bounds<Pixels>,
    current_offset: Point<Pixels>,
    max_offset: Point<Pixels>,
) -> Option<Point<Pixels>> {
    const EDGE_ZONE: f32 = 28.;
    const MAX_STEP: f32 = 8.;

    if !viewport.contains(&pointer) {
        return None;
    }
    let pointer_x = pointer.x;
    let distance_from_left = (pointer_x - viewport.left()).as_f32();
    let distance_from_right = (viewport.right() - pointer_x).as_f32();
    let mut next = current_offset;
    if (0.0..EDGE_ZONE).contains(&distance_from_left) {
        let proximity = 1.0 - distance_from_left / EDGE_ZONE;
        next.x += px(MAX_STEP * proximity);
    } else if (0.0..EDGE_ZONE).contains(&distance_from_right) {
        let proximity = 1.0 - distance_from_right / EDGE_ZONE;
        next.x -= px(MAX_STEP * proximity);
    } else {
        return None;
    }

    next.x = next.x.clamp(-max_offset.x, px(0.));
    (next != current_offset).then_some(next)
}

fn minimal_active_tab_reveal_offset(
    current_offset: Point<Pixels>,
    viewport: Bounds<Pixels>,
    tab: Bounds<Pixels>,
) -> Point<Pixels> {
    let delta = if tab.size.width > viewport.size.width || tab.left() < viewport.left() {
        viewport.left() - tab.left()
    } else if tab.right() > viewport.right() {
        viewport.right() - tab.right()
    } else {
        px(0.)
    };
    gpui_kit::point(current_offset.x + delta, current_offset.y)
}

fn reconcile_active_tab_reveal_projection(
    current_projection: &[WorkspaceTabProjection],
    next_projection: &[WorkspaceTabProjection],
    generation: &mut u64,
    pending: &mut Option<PendingTabReveal>,
    expected_offset: Point<Pixels>,
) {
    if current_projection == next_projection {
        return;
    }

    let same_tab_topology = current_projection.len() == next_projection.len()
        && current_projection
            .iter()
            .zip(next_projection)
            .all(|(current, next)| {
                current.id == next.id
                    && current.group_id == next.group_id
                    && current.active == next.active
            });
    if same_tab_topology {
        if let Some(pending) = pending.as_mut() {
            *generation = (*generation).wrapping_add(1);
            pending.generation = *generation;
        }
        return;
    }

    let previous_active = current_projection
        .iter()
        .find(|tab| tab.active)
        .map(|tab| &tab.id);
    let next_active = next_projection
        .iter()
        .find(|tab| tab.active)
        .map(|tab| &tab.id);

    invalidate_tab_reveal(generation, pending);
    if previous_active != next_active {
        *pending = next_active.map(|tab_id| PendingTabReveal {
            tab_id: tab_id.clone(),
            generation: *generation,
            expected_offset,
            reason: TabRevealReason::ActiveSelection,
        });
    }
}

fn invalidate_tab_reveal_for_group_change(
    current_groups: &[WorkspaceTabGroupProjection],
    next_groups: &[WorkspaceTabGroupProjection],
    generation: &mut u64,
    pending: &mut Option<PendingTabReveal>,
) {
    if current_groups != next_groups {
        invalidate_tab_reveal(generation, pending);
    }
}

fn invalidate_tab_reveal(generation: &mut u64, pending: &mut Option<PendingTabReveal>) {
    *generation = (*generation).wrapping_add(1);
    *pending = None;
}

impl EventEmitter<WorkspaceTabEvent> for WorkspaceTabs {}

impl EventEmitter<WorkspaceTabsCreateEvent> for WorkspaceTabs {}

mod render;

impl WorkspaceTabs {
    pub fn new(projection: Vec<WorkspaceTabProjection>) -> Self {
        Self {
            projection,
            attention_tabs: HashSet::new(),
            connections: HashMap::new(),
            groups: Vec::new(),
            host_navigation: None,
            create_target_picker_open: false,
            create_target_query: String::new(),
            create_target_search_input: None,
            create_target_search_subscription: None,
            show_tab_numbers: false,
            name_input: None,
            name_subscription: None,
            name_key_subscription: None,
            name_key_snapshot: Rc::new(Cell::new(None)),
            name_error: None,
            name_edit_target: None,
            name_edit_generation: 0,
            confirm_terminal_close: true,
            secondary_window: false,
            active_close_confirmation: None,
            close_confirmation_generation: 0,
            close_confirmation_focus_hook: None,
            close_confirmation_preference_hook: None,
            tab_focus_handles: HashMap::new(),
            group_focus_handles: HashMap::new(),
            roving_focus_tab_id: None,
            hovered_tab_id: None,
            drag_scroll_task: None,
            drag_scroll_generation: 0,
            drag_scroll_source: None,
            scroll_handle: ScrollHandle::new(),
            show_tab_picker: false,
            tab_reveal_generation: 0,
            pending_tab_reveal: None,
        }
    }

    pub(crate) fn set_secondary_window(&mut self, secondary: bool) {
        self.secondary_window = secondary;
    }

    pub(crate) fn set_connections(&mut self, connections: HashMap<TabId, bool>) {
        self.connections = connections;
    }

    pub fn set_projection(
        &mut self,
        projection: Vec<WorkspaceTabProjection>,
        cx: &mut Context<Self>,
    ) {
        reconcile_active_tab_reveal_projection(
            &self.projection,
            &projection,
            &mut self.tab_reveal_generation,
            &mut self.pending_tab_reveal,
            self.scroll_handle.offset(),
        );
        self.attention_tabs
            .retain(|id| projection.iter().any(|tab| &tab.id == id && !tab.active));
        self.projection = projection;
        cx.notify();
    }

    pub(crate) fn mark_background_attention(&mut self, tab_id: &TabId, cx: &mut Context<Self>) {
        if self
            .projection
            .iter()
            .any(|tab| &tab.id == tab_id && !tab.active)
            && self.attention_tabs.insert(tab_id.clone())
        {
            cx.notify();
        }
    }

    pub fn set_groups(&mut self, groups: Vec<WorkspaceTabGroupProjection>, cx: &mut Context<Self>) {
        invalidate_tab_reveal_for_group_change(
            &self.groups,
            &groups,
            &mut self.tab_reveal_generation,
            &mut self.pending_tab_reveal,
        );
        self.groups = groups;
        cx.notify();
    }

    fn request_keyboard_tab_reveal(&mut self, tab_id: TabId) {
        invalidate_tab_reveal(
            &mut self.tab_reveal_generation,
            &mut self.pending_tab_reveal,
        );
        self.pending_tab_reveal = Some(PendingTabReveal {
            tab_id,
            generation: self.tab_reveal_generation,
            expected_offset: self.scroll_handle.offset(),
            reason: TabRevealReason::KeyboardFocus,
        });
    }

    pub fn set_host_navigation(
        &mut self,
        host_navigation: Option<Entity<HostNavigation>>,
        cx: &mut Context<Self>,
    ) {
        self.host_navigation = host_navigation;
        cx.notify();
    }

    pub(super) fn ensure_create_target_search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = self.create_target_search_input.as_ref() {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text(
                "Search names, addresses, protocols, or groups",
            ))
        });
        self.create_target_search_subscription =
            Some(cx.subscribe(&input, |tabs, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    tabs.create_target_query = input.read(cx).value().to_string();
                    cx.notify();
                }
            }));
        self.create_target_search_input = Some(input.clone());
        input
    }

    pub(super) fn set_create_target_picker_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.create_target_picker_open == open {
            return;
        }
        self.create_target_picker_open = open;
        self.create_target_query.clear();
        let input = if open {
            Some(self.ensure_create_target_search_input(window, cx))
        } else {
            self.create_target_search_input.clone()
        };
        if let Some(input) = input {
            input.update(cx, |input, cx| {
                input.set_value(String::new(), window, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn is_create_target_picker_open(&self) -> bool {
        self.create_target_picker_open
    }

    pub fn set_confirm_terminal_close(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.confirm_terminal_close != enabled {
            self.confirm_terminal_close = enabled;
            cx.notify();
        }
    }

    pub(crate) fn set_close_confirmation_focus_hook(
        &mut self,
        hook: Option<WorkspaceTabCloseConfirmationFocusHook>,
        cx: &mut Context<Self>,
    ) {
        self.close_confirmation_focus_hook = hook;
        cx.notify();
    }

    pub(crate) fn set_close_confirmation_preference_hook(
        &mut self,
        hook: Option<WorkspaceTabCloseConfirmationPreferenceHook>,
        cx: &mut Context<Self>,
    ) {
        self.close_confirmation_preference_hook = hook;
        cx.notify();
    }

    pub fn set_show_tab_numbers(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.show_tab_numbers != enabled {
            self.show_tab_numbers = enabled;
            cx.notify();
        }
    }

    fn grouped_indices(&self) -> Vec<(Option<String>, Vec<usize>)> {
        let mut sections: Vec<(Option<String>, Vec<usize>)> = Vec::new();
        for (index, tab) in self.projection.iter().enumerate() {
            match tab.group_id.as_ref() {
                Some(group_id) => {
                    if let Some((_, indices)) = sections
                        .iter_mut()
                        .find(|(existing, _)| existing.as_ref() == Some(group_id))
                    {
                        indices.push(index);
                    } else {
                        sections.push((Some(group_id.clone()), vec![index]));
                    }
                }
                None => {
                    if let Some((None, indices)) = sections.last_mut() {
                        indices.push(index);
                    } else {
                        sections.push((None, vec![index]));
                    }
                }
            }
        }
        let mut ordered_groups = self.groups.iter().collect::<Vec<_>>();
        ordered_groups.sort_by_key(|group| group.order);
        for group in ordered_groups {
            if !sections
                .iter()
                .any(|(existing, _)| existing.as_deref() == Some(group.id.as_str()))
            {
                sections.push((Some(group.id.clone()), Vec::new()));
            }
        }
        sections
    }

    fn can_move_group_step(&self, group_id: &str) -> (bool, bool) {
        let mut blocks: Vec<Option<&str>> = Vec::new();
        for (section_group_id, indices) in self.grouped_indices() {
            match section_group_id {
                Some(id) if !indices.is_empty() => {
                    let group_ref = self
                        .groups
                        .iter()
                        .find(|group| group.id == id)
                        .map(|group| group.id.as_str());
                    if let Some(group_ref) = group_ref {
                        blocks.push(Some(group_ref));
                    }
                }
                None => {
                    for index in indices {
                        if !self.projection[index].kind.is_transient() {
                            blocks.push(None);
                        }
                    }
                }
                _ => {}
            }
        }
        let Some(position) = blocks.iter().position(|block| *block == Some(group_id)) else {
            return (false, false);
        };
        (position > 0, position + 1 < blocks.len())
    }

    fn display_title(&self, index: usize) -> SharedString {
        let title = &self.projection[index].title;
        if self.show_tab_numbers {
            SharedString::from(format!("{}  {}", index + 1, title))
        } else {
            title.clone()
        }
    }

    pub(super) fn tab_picker_entries_with_groups(
        &self,
    ) -> Vec<(
        TabId,
        SharedString,
        bool,
        Option<Option<WorkspaceTabGroupColor>>,
    )> {
        self.grouped_indices()
            .into_iter()
            .flat_map(|(_, indices)| indices)
            .map(|index| {
                let tab = &self.projection[index];
                let group_color = tab.group_id.as_deref().map(|group_id| {
                    self.groups
                        .iter()
                        .find(|group| group.id == group_id)
                        .and_then(|group| group.color.clone())
                });
                (
                    tab.id.clone(),
                    self.display_title(index),
                    tab.active,
                    group_color,
                )
            })
            .collect()
    }

    fn begin_tab_rename(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.projection.iter().find(|tab| tab.id == tab_id) else {
            self.name_error = Some(crate::locale::text(
                "The tab is no longer available to rename.",
            ));
            cx.notify();
            return;
        };
        if tab.kind.is_transient() {
            return;
        }
        let title = tab.title.to_string();
        self.begin_name_edit(
            WorkspaceNameEditTarget::RenameTab { tab_id },
            title,
            crate::locale::text("Tab name"),
            window,
            cx,
        );
    }

    fn begin_group_rename(
        &mut self,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self
            .groups
            .iter()
            .find(|group| group.id == group_id)
            .map(|group| group.title.to_string())
        else {
            self.name_error = Some(crate::locale::text("The group no longer exists to rename."));
            cx.notify();
            return;
        };
        self.begin_name_edit(
            WorkspaceNameEditTarget::RenameGroup { group_id },
            title,
            crate::locale::text("Group name"),
            window,
            cx,
        );
    }

    fn begin_name_edit(
        &mut self,
        target: WorkspaceNameEditTarget,
        initial: String,
        placeholder: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.name_edit_generation = self.name_edit_generation.wrapping_add(1);
        let generation = self.name_edit_generation;
        self.name_subscription = None;
        self.name_key_subscription = None;
        self.name_key_snapshot.set(None);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(initial)
                .placeholder(placeholder)
        });
        self.name_input = Some(input.clone());
        self.name_subscription = Some(cx.subscribe(&input, |tabs, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && tabs.name_error.take().is_some() {
                cx.notify();
            }
        }));
        self.name_edit_target = Some(target);
        self.name_error = None;

        let input_focus_handle = input.read(cx).presentation().focus_handle().clone();
        let input_for_key_snapshot = input.clone();
        let tabs_for_key_snapshot = cx.weak_entity();
        let key_snapshot = self.name_key_snapshot.clone();
        self.name_key_subscription = Some(cx.intercept_keystrokes(move |event, window, cx| {
            let focused = input_focus_handle.is_focused(window)
                && tabs_for_key_snapshot.upgrade().is_some_and(|tabs| {
                    let tabs = tabs.read(cx);
                    tabs.name_edit_generation == generation && tabs.name_edit_target.is_some()
                });
            let was_composing = focused && input_for_key_snapshot.read(cx).is_composing();
            capture_workspace_name_edit_key(
                &key_snapshot,
                generation,
                &event.keystroke.key,
                focused,
                was_composing,
            );
        }));
        cx.notify();

        let tabs_entity = cx.entity().clone();
        window.on_next_frame(move |window, app| {
            tabs_entity.update(app, |tabs, cx| {
                if tabs.name_edit_generation != generation || tabs.name_edit_target.is_none() {
                    return;
                }
                input.update(cx, |state, cx| state.focus(window, cx));
            });
        });
    }

    fn submit_name_edit(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.name_input.as_ref() else {
            return;
        };
        let title = input.read(cx).value().to_string();
        let Some(target) = self.name_edit_target.clone() else {
            return;
        };
        let validation = match &target {
            WorkspaceNameEditTarget::CreateGroup { .. } => {
                validate_group_title(&title, &self.groups, None)
            }
            WorkspaceNameEditTarget::RenameGroup { group_id } => {
                validate_group_title(&title, &self.groups, Some(group_id))
            }
            WorkspaceNameEditTarget::RenameTab { .. } => validate_workspace_title(&title),
        };
        let title = match validation {
            Ok(title) => title,
            Err(error) => {
                self.name_error = Some(workspace_name_error_text(error));
                cx.notify();
                return;
            }
        };
        let event = workspace_name_edit_event(target, title);
        self.name_input = None;
        self.name_subscription = None;
        self.name_key_subscription = None;
        self.name_key_snapshot.set(None);
        self.name_edit_target = None;
        self.name_error = None;
        self.name_edit_generation = self.name_edit_generation.wrapping_add(1);
        cx.emit(event);
        cx.notify();
    }

    fn cancel_name_edit(&mut self, cx: &mut Context<Self>) {
        self.name_input = None;
        self.name_subscription = None;
        self.name_key_subscription = None;
        self.name_key_snapshot.set(None);
        self.name_edit_target = None;
        self.name_error = None;
        self.name_edit_generation = self.name_edit_generation.wrapping_add(1);
        cx.notify();
    }

    fn reconcile_stale_close_confirmation(
        &mut self,
        notify_focus_hook: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_close_confirmation.is_none() || window.has_active_dialog(cx) {
            return;
        }
        let Some(stale) = self.active_close_confirmation.take() else {
            return;
        };
        if notify_focus_hook
            && let (Some(target), Some(hook)) = (
                stale.target.as_ref(),
                self.close_confirmation_focus_hook.clone(),
            )
        {
            hook(
                WorkspaceTabCloseConfirmationFocusPhase::Cancelled,
                target,
                stale.request_id,
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn settle_close_confirmation(&mut self, request_id: u64) -> Option<ActiveCloseConfirmation> {
        if self
            .active_close_confirmation
            .as_ref()
            .is_some_and(|active| active.request_id == request_id)
        {
            self.active_close_confirmation.take()
        } else {
            None
        }
    }

    fn set_active_close_confirmation_dont_ask_again(
        &mut self,
        request_id: u64,
        dont_ask_again: bool,
    ) {
        if let Some(active) = self.active_close_confirmation.as_mut()
            && active.request_id == request_id
        {
            active.dont_ask_again = dont_ask_again;
        }
    }

    fn can_disable_confirm_terminal_close(&self, app: &gpui_kit::App) -> bool {
        self.close_confirmation_preference_hook
            .as_ref()
            .is_some_and(|hook| (hook.can_disable)(app))
    }

    fn request_close_event(
        &mut self,
        event: WorkspaceTabEvent,
        tab_ids: Vec<TabId>,
        capture_focus_before_dialog: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.reconcile_stale_close_confirmation(capture_focus_before_dialog, window, cx);
        let focus_target = match &event {
            WorkspaceTabEvent::Close(tab_id) if tab_ids.len() == 1 => Some(
                WorkspaceTabCloseConfirmationFocusTarget::Tab(tab_id.clone()),
            ),
            WorkspaceTabEvent::CloseBatch(intent) => Some(
                WorkspaceTabCloseConfirmationFocusTarget::Batch(intent.clone()),
            ),
            _ => None,
        };
        let terminal_count = tab_ids
            .iter()
            .filter(|tab_id| {
                self.projection.iter().any(|tab| {
                    &tab.id == *tab_id && matches!(&tab.kind, WorkspaceTabKind::Terminal)
                })
            })
            .count();
        if !self.confirm_terminal_close || terminal_count == 0 {
            // A batch still needs its original focus intent when close confirmation is disabled;
            // synthesize the same one-shot acceptance before publishing the event.
            if !self.confirm_terminal_close
                && terminal_count > 0
                && capture_focus_before_dialog
                && let (
                    Some(target @ WorkspaceTabCloseConfirmationFocusTarget::Batch(_)),
                    Some(hook),
                ) = (
                    focus_target.as_ref(),
                    self.close_confirmation_focus_hook.clone(),
                )
            {
                self.close_confirmation_generation =
                    self.close_confirmation_generation.wrapping_add(1);
                let request_id = self.close_confirmation_generation;
                hook(
                    WorkspaceTabCloseConfirmationFocusPhase::Requested,
                    target,
                    request_id,
                    window,
                    cx,
                );
                hook(
                    WorkspaceTabCloseConfirmationFocusPhase::Confirmed,
                    target,
                    request_id,
                    window,
                    cx,
                );
            }
            cx.emit(event);
            return None;
        }
        if self.active_close_confirmation.is_some() {
            return None;
        }

        self.close_confirmation_generation = self.close_confirmation_generation.wrapping_add(1);
        let request_id = self.close_confirmation_generation;
        self.active_close_confirmation = Some(ActiveCloseConfirmation {
            request_id,
            target: focus_target.clone(),
            dont_ask_again: false,
        });
        let focus_hook = self.close_confirmation_focus_hook.clone();
        let show_dont_ask_again = self.can_disable_confirm_terminal_close(cx);
        if capture_focus_before_dialog
            && let (Some(target), Some(hook)) = (&focus_target, &focus_hook)
        {
            // Run directly before open_alert_dialog moves focus to its confirmation button.
            hook(
                WorkspaceTabCloseConfirmationFocusPhase::Requested,
                target,
                request_id,
                window,
                cx,
            );
        }
        cx.notify();
        let entity = cx.entity().clone();
        let total = tab_ids.len();
        let title = if total == 1 {
            crate::locale::text("Close terminal tab?")
        } else {
            crate::locale::text("Close selected tabs?")
        };
        let ok_text = if total == 1 {
            crate::locale::text("Close tab")
        } else {
            crate::locale::text("Close tabs")
        };
        let cancel_text = crate::locale::text("Cancel");
        let en_description = self.close_confirmation_description(&tab_ids, terminal_count);
        let description = crate::locale::text(en_description);
        let focus = crate::dialog_focus::DialogFocus::new(cx);
        window.open_alert_dialog(cx, move |alert, window, app| {
            let theme = ThemeTokens::current(window, app);
            let read_tabs = entity.read(app);
            let dont_ask_again = read_tabs
                .active_close_confirmation
                .as_ref()
                .is_some_and(|active| active.request_id == request_id && active.dont_ask_again);
            let can_disable_now = read_tabs.can_disable_confirm_terminal_close(app);
            let checkbox_entity = entity.clone();
            let confirm_entity = entity.clone();
            let cancel_entity = entity.clone();
            let close_entity = entity.clone();
            let confirmed_event = event.clone();
            let confirm_focus_hook = focus_hook.clone();
            let cancel_focus_hook = focus_hook.clone();
            let close_focus_hook = focus_hook.clone();
            alert
                .centered()
                .title(title.clone())
                .description(focus.hold(description.clone(), window, app))
                .confirm()
                .ok_text(ok_text.clone())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(cancel_text.clone())
                .when(show_dont_ask_again, |alert| {
                    alert.child(
                        Checkbox::new("workspace-tab-close-dont-ask-again")
                            .w_full()
                            .small()
                            .focus_ring(true)
                            .checked(dont_ask_again)
                            .disabled(!can_disable_now)
                            .label(crate::locale::text(
                                "Don't ask again when closing",
                            ))
                            .child(
                                div()
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .child(crate::locale::text(
                                        "Re-enable anytime in Settings → Terminal → Interaction and connections.",
                                    )),
                            )
                            .on_change(move |checked, window, app| {
                                let next = *checked;
                                checkbox_entity.update(app, |tabs, cx| {
                                    tabs.set_active_close_confirmation_dont_ask_again(
                                        request_id, next,
                                    );
                                    cx.notify();
                                });
                                window.refresh();
                            }),
                    )
                })
                .on_ok(move |_, window, app| {
                    // Close synchronously before publishing the resource operation: Kit otherwise
                    // restores this dialog's old focus after 250ms and can overwrite the ACK handoff.
                    window.close_dialog(app);
                    let disable_preference = confirm_entity.update(app, |tabs, cx| {
                        let settled = tabs.settle_close_confirmation(request_id)?;
                        if let (Some(target), Some(hook)) =
                            (settled.target.as_ref(), &confirm_focus_hook)
                        {
                            hook(
                                WorkspaceTabCloseConfirmationFocusPhase::Confirmed,
                                target,
                                request_id,
                                window,
                                cx,
                            );
                        }
                        let disable = settled
                            .dont_ask_again
                            .then(|| {
                                tabs.close_confirmation_preference_hook
                                    .as_ref()
                                    .map(|hook| hook.disable.clone())
                            })
                            .flatten();
                        cx.emit(confirmed_event.clone());
                        cx.notify();
                        disable
                    });
                    if let Some(disable) = disable_preference {
                        disable(app);
                    }
                    // This callback owns dismissal; returning true would pop a second dialog.
                    false
                })
                .on_cancel(move |_, window, app| {
                    cancel_entity.update(app, |tabs, cx| {
                        let Some(settled) = tabs.settle_close_confirmation(request_id) else {
                            return;
                        };
                        if let (Some(target), Some(hook)) =
                            (settled.target.as_ref(), &cancel_focus_hook)
                        {
                            hook(
                                WorkspaceTabCloseConfirmationFocusPhase::Cancelled,
                                target,
                                request_id,
                                window,
                                cx,
                            );
                        }
                        cx.notify();
                    });
                    true
                })
                .on_close(move |_, window, app| {
                    close_entity.update(app, |tabs, cx| {
                        let Some(settled) = tabs.settle_close_confirmation(request_id) else {
                            return;
                        };
                        if let (Some(target), Some(hook)) =
                            (settled.target.as_ref(), &close_focus_hook)
                        {
                            hook(
                                WorkspaceTabCloseConfirmationFocusPhase::Cancelled,
                                target,
                                request_id,
                                window,
                                cx,
                            );
                        }
                        cx.notify();
                    });
                })
        });
        Some(request_id)
    }

    fn close_confirmation_description(&self, tab_ids: &[TabId], terminal_count: usize) -> String {
        let total = tab_ids.len();
        if total == 1 {
            if self
                .projection
                .iter()
                .any(|tab| tab.id == tab_ids[0] && tab.kind == WorkspaceTabKind::SftpWorkbench)
            {
                return "This closes the shared SFTP workbench view; existing transfers keep running."
                        .to_owned();
            }
            if self
                .projection
                .iter()
                .any(|tab| tab.id == tab_ids[0] && tab.kind == WorkspaceTabKind::Preferences)
            {
                return "This closes the settings tab; saved settings are not affected.".to_owned();
            }
            return "This terminal tab will close. If closing fails, the tab will stay open."
                .to_owned();
        }
        if total == terminal_count {
            return format!(
                "This will close {terminal_count} terminal tabs. Tabs that fail to close will stay open."
            );
        }
        let file_count = tab_ids
            .iter()
            .filter(|tab_id| {
                self.projection.iter().any(|tab| {
                    &tab.id == *tab_id && matches!(&tab.kind, WorkspaceTabKind::WorkspaceFile)
                })
            })
            .count();
        let workbench_count = tab_ids
            .iter()
            .filter(|tab_id| {
                self.projection.iter().any(|tab| {
                    &tab.id == *tab_id && matches!(&tab.kind, WorkspaceTabKind::SftpWorkbench)
                })
            })
            .count();
        let terminal_label = if terminal_count == 1 {
            "terminal"
        } else {
            "terminals"
        };
        if workbench_count > 0 && terminal_count == 0 && file_count == 0 {
            return format!(
                "This will close {total} tabs, including {workbench_count} shared SFTP workbench view(s); existing transfers keep running."
            );
        }
        if file_count == 0 {
            let workbench_note_en = if workbench_count > 0 {
                " The workbench closes only after the other tabs close successfully; existing transfers keep running."
            } else {
                ""
            };
            return format!(
                "This will close {total} tabs, including {terminal_count} {terminal_label}. Terminal tabs that fail to close will stay open.{workbench_note_en}"
            );
        }
        let file_label = if file_count == 1 { "file" } else { "files" };
        format!(
            "This will close {total} tabs, including {terminal_count} {terminal_label} and {file_count} {file_label}. You'll be prompted about unsaved files. Terminal tabs that fail to close will stay open.{}",
            if workbench_count > 0 {
                " The workbench closes only after the other tabs close successfully; existing transfers keep running."
            } else {
                ""
            }
        )
    }

    pub(crate) fn request_close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.request_close_event(
            WorkspaceTabEvent::Close(tab_id.clone()),
            vec![tab_id],
            true,
            window,
            cx,
        );
    }

    pub(crate) fn request_close_tab_from_root_with_prepared_focus(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.request_close_event(
            WorkspaceTabEvent::Close(tab_id.clone()),
            vec![tab_id],
            false,
            window,
            cx,
        )
    }

    fn request_close_batch(
        &mut self,
        intent: WorkspaceCloseBatchIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_ids = intent.tab_ids().to_vec();
        let _ = self.request_close_event(
            WorkspaceTabEvent::CloseBatch(intent),
            tab_ids,
            true,
            window,
            cx,
        );
    }

    fn displayed_tab_ids(&self) -> Vec<TabId> {
        self.grouped_indices()
            .into_iter()
            .flat_map(|(_, indices)| {
                indices
                    .into_iter()
                    .map(|index| self.projection[index].id.clone())
            })
            .collect()
    }

    fn close_group_intent(&self, group_id: &str) -> Option<WorkspaceCloseBatchIntent> {
        let indices = self
            .grouped_indices()
            .into_iter()
            .find(|(candidate, _)| candidate.as_deref() == Some(group_id))?
            .1;
        Some(WorkspaceCloseBatchIntent::Group {
            group_id: group_id.to_owned(),
            tab_ids: indices
                .into_iter()
                .map(|index| self.projection[index].id.clone())
                .collect(),
        })
    }

    fn close_group_others_intent(&self, keep_tab_id: &TabId) -> Option<WorkspaceCloseBatchIntent> {
        let anchor_tab = self.projection.iter().find(|tab| &tab.id == keep_tab_id)?;
        if anchor_tab.kind.is_transient() {
            return None;
        }
        let group_id = anchor_tab.group_id.clone()?;
        if !self.groups.iter().any(|group| group.id == group_id) {
            return None;
        }
        Some(WorkspaceCloseBatchIntent::GroupOthers {
            group_id: group_id.clone(),
            keep_tab_id: keep_tab_id.clone(),
            tab_ids: self
                .projection
                .iter()
                .filter(|tab| tab.group_id.as_deref() == Some(group_id.as_str()))
                .map(|tab| tab.id.clone())
                .filter(|tab_id| tab_id != keep_tab_id)
                .collect(),
        })
    }

    fn close_outside_group_intent(&self, group_id: &str) -> Option<WorkspaceCloseBatchIntent> {
        if !self.groups.iter().any(|group| group.id == group_id) {
            return None;
        }
        let keep_tab_ids = self
            .projection
            .iter()
            .filter(|tab| tab.group_id.as_deref() == Some(group_id))
            .map(|tab| tab.id.clone())
            .collect::<Vec<_>>();
        let displayed = self.displayed_tab_ids();
        Some(WorkspaceCloseBatchIntent::OutsideGroup {
            group_id: group_id.to_owned(),
            tab_ids: displayed
                .into_iter()
                .filter(|tab_id| !keep_tab_ids.contains(tab_id))
                .collect(),
            keep_tab_ids,
        })
    }

    fn close_right_intent(&self, anchor_tab_id: &TabId) -> Option<WorkspaceCloseBatchIntent> {
        if self
            .projection
            .iter()
            .any(|tab| &tab.id == anchor_tab_id && tab.kind.is_transient())
        {
            return None;
        }
        let displayed = self.displayed_tab_ids();
        let anchor_index = displayed
            .iter()
            .position(|tab_id| tab_id == anchor_tab_id)?;
        Some(WorkspaceCloseBatchIntent::ToRight {
            anchor_tab_id: anchor_tab_id.clone(),
            tab_ids: displayed.into_iter().skip(anchor_index + 1).collect(),
        })
    }

    fn close_others_intent(&self, keep_tab_id: &TabId) -> Option<WorkspaceCloseBatchIntent> {
        if self
            .projection
            .iter()
            .any(|tab| &tab.id == keep_tab_id && tab.kind.is_transient())
        {
            return None;
        }
        let displayed = self.displayed_tab_ids();
        displayed
            .iter()
            .any(|tab_id| tab_id == keep_tab_id)
            .then(|| WorkspaceCloseBatchIntent::Others {
                keep_tab_id: keep_tab_id.clone(),
                tab_ids: displayed
                    .into_iter()
                    .filter(|tab_id| tab_id != keep_tab_id)
                    .collect(),
            })
    }
}

fn validate_group_title(
    raw_title: &str,
    groups: &[WorkspaceTabGroupProjection],
    excluded_group_id: Option<&str>,
) -> Result<String, GroupTitleError> {
    let title = validate_workspace_title(raw_title)?;
    let normalized = title.to_lowercase();
    if groups.iter().any(|group| {
        Some(group.id.as_str()) != excluded_group_id
            && group.title.to_string().trim().to_lowercase() == normalized
    }) {
        return Err(GroupTitleError::Duplicate);
    }
    Ok(title)
}

fn validate_workspace_title(raw_title: &str) -> Result<String, GroupTitleError> {
    let title = raw_title.trim();
    if title.is_empty() {
        return Err(GroupTitleError::Empty);
    }
    if title.chars().any(char::is_control) {
        return Err(GroupTitleError::ControlCharacter);
    }
    Ok(title.to_owned())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GroupTitleError {
    Empty,
    ControlCharacter,
    Duplicate,
}

fn workspace_name_error_text(error: GroupTitleError) -> SharedString {
    match error {
        GroupTitleError::Empty => crate::locale::text("Enter a name."),
        GroupTitleError::ControlCharacter => {
            crate::locale::text("Names cannot contain control characters.")
        }
        GroupTitleError::Duplicate => crate::locale::text("A group with that name already exists."),
    }
}

fn tab_group_color_tint(
    color: Option<&WorkspaceTabGroupColor>,
    theme: ThemeTokens,
) -> gpui_kit::Hsla {
    match color {
        Some(WorkspaceTabGroupColor::Blue) => gpui_kit::rgb(0x3b82f6).into(),
        Some(WorkspaceTabGroupColor::Pink) => gpui_kit::rgb(0xec4899).into(),
        Some(WorkspaceTabGroupColor::Purple) => gpui_kit::rgb(0x8b5cf6).into(),
        Some(WorkspaceTabGroupColor::Mint) => gpui_kit::rgb(0x10b981).into(),
        Some(WorkspaceTabGroupColor::Amber) => gpui_kit::rgb(0xf59e0b).into(),
        Some(WorkspaceTabGroupColor::Teal) => gpui_kit::rgb(0x14b8a6).into(),
        Some(WorkspaceTabGroupColor::Orange) => gpui_kit::rgb(0xf97316).into(),
        Some(custom @ WorkspaceTabGroupColor::Custom(_)) => custom
            .custom_rgb()
            .map(gpui_kit::rgb)
            .map(Into::into)
            .unwrap_or(theme.muted),
        Some(WorkspaceTabGroupColor::Gray | WorkspaceTabGroupColor::Unsupported(_)) | None => {
            theme.muted
        }
    }
}

pub(super) fn hsla_to_custom_hex(color: gpui_kit::Hsla) -> String {
    let rgba = gpui_kit::Rgba::from(color);
    let r = (rgba.r.clamp(0., 1.) * 255.).round() as u8;
    let g = (rgba.g.clamp(0., 1.) * 255.).round() as u8;
    let b = (rgba.b.clamp(0., 1.) * 255.).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub(super) fn group_color_presets() -> [(&'static str, Option<WorkspaceTabGroupColor>); 9] {
    [
        ("Default", None),
        ("Blue", Some(WorkspaceTabGroupColor::Blue)),
        ("Pink", Some(WorkspaceTabGroupColor::Pink)),
        ("Purple", Some(WorkspaceTabGroupColor::Purple)),
        ("Mint", Some(WorkspaceTabGroupColor::Mint)),
        ("Amber", Some(WorkspaceTabGroupColor::Amber)),
        ("Teal", Some(WorkspaceTabGroupColor::Teal)),
        ("Orange", Some(WorkspaceTabGroupColor::Orange)),
        ("Gray", Some(WorkspaceTabGroupColor::Gray)),
    ]
}

fn should_show_workspace_group_header(
    group_id: Option<&str>,
    _has_groups: bool,
    _has_tabs: bool,
    _has_active_drag: bool,
) -> bool {
    group_id.is_some()
}

fn should_enable_ungrouped_drop_target(has_groups: bool, has_active_drag: bool) -> bool {
    has_groups && has_active_drag
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WorkspaceTabTrackSection {
    pub(super) header_text_units: Option<usize>,
    pub(super) collapsed_header: bool,
    pub(super) visible_tab_count: usize,
    pub(super) is_ungrouped_drop_target: bool,
}

pub(super) fn workspace_tab_track_width_budget(sections: &[WorkspaceTabTrackSection]) -> f32 {
    const TAB_WIDTH: usize = 180;
    const TAB_GAP: usize = 1;
    const SECTION_GAP: usize = 4;
    const HEADER_GAP: usize = 4;
    const HEADER_CHROME: usize = 72;
    const COLLAPSED_HEADER_STATUS_WIDTH: usize = 24;
    const HEADER_CHAR_WIDTH: usize = 16;
    const DROP_TARGET_WIDTH: usize = 72;

    let mut track_width = 0usize;
    let mut rendered_sections = 0usize;
    for section in sections {
        let header_width = section.header_text_units.map_or(0, |text_units| {
            HEADER_CHROME
                .saturating_add(if section.collapsed_header {
                    COLLAPSED_HEADER_STATUS_WIDTH
                } else {
                    0
                })
                .saturating_add(text_units.saturating_mul(HEADER_CHAR_WIDTH))
        });
        let tabs_width = if section.visible_tab_count == 0 {
            0
        } else {
            section
                .visible_tab_count
                .saturating_mul(TAB_WIDTH)
                .saturating_add(
                    section
                        .visible_tab_count
                        .saturating_sub(1)
                        .saturating_mul(TAB_GAP),
                )
        };
        let mut section_width = header_width.saturating_add(tabs_width);
        if header_width > 0 && tabs_width > 0 {
            section_width = section_width.saturating_add(HEADER_GAP);
        }
        if section.is_ungrouped_drop_target {
            section_width = section_width.saturating_add(DROP_TARGET_WIDTH);
        }
        if section_width > 0 {
            if rendered_sections > 0 {
                track_width = track_width.saturating_add(SECTION_GAP);
            }
            track_width = track_width.saturating_add(section_width);
            rendered_sections += 1;
        }
    }
    track_width as f32
}

#[cfg(test)]
#[path = "../../tests/unit/workspace_tabs.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/workspace_tabs_drag.rs"]
mod drag_tests;
