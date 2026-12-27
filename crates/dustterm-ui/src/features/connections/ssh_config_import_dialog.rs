//! Wizard that imports an SSH config file.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
};

use gpui_kit::{
    Anchor, AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    FontWeight, Global, PathPromptOptions, ScrollHandle, Subscription, Task, WeakEntity, Window,
    WindowId,
    assets::IconName,
    component::{
        Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogEntrance,
        input::{InputEvent, InputState},
        notification::Notification,
        select::{SelectEvent, SelectState},
    },
    div,
    prelude::*,
    rems,
};
use dustterm_application::{
    AppError, ApplicationTaskExecutor, PublicErrorCode,
    connections::{
        SshConfigImportEntry, SshConfigImportPreview, SshConfigImportReport,
        SshConfigImportService,
        management::{HostGroup, HostManagementService},
    },
};

use super::{
    form::{HostGroupOption, group_select_options},
    host_navigation::HostNavigation,
    panel::ConnectionsPanel,
};
use crate::theme::ThemeTokens;

#[path = "ssh_config_import_render.rs"]
mod render;

struct SshConfigImportNotification;

#[derive(Default)]
struct WindowImports {
    panels: HashMap<WindowId, WeakEntity<ConnectionsPanel>>,
    navigation: HashMap<WindowId, WeakEntity<HostNavigation>>,
}
impl Global for WindowImports {}

pub(super) fn register_panel(window: &Window, cx: &mut Context<ConnectionsPanel>) {
    let id = window.window_handle().window_id();
    let panel = cx.weak_entity();
    if cx.try_global::<WindowImports>().is_none() {
        cx.set_global(WindowImports::default());
    }
    let registry = cx.global_mut::<WindowImports>();
    registry.panels.retain(|_, owner| owner.upgrade().is_some());
    registry.panels.insert(id, panel);
}

pub(super) fn register_navigation(window: &Window, cx: &mut Context<HostNavigation>) {
    let id = window.window_handle().window_id();
    let navigation = cx.weak_entity();
    if cx.try_global::<WindowImports>().is_none() {
        cx.set_global(WindowImports::default());
    }
    let registry = cx.global_mut::<WindowImports>();
    registry
        .navigation
        .retain(|_, owner| owner.upgrade().is_some());
    registry.navigation.insert(id, navigation);
}

pub(super) fn available(window: &Window, app: &App) -> bool {
    app.try_global::<WindowImports>()
        .and_then(|registry| registry.panels.get(&window.window_handle().window_id()))
        .and_then(WeakEntity::upgrade)
        .is_some_and(|panel| panel.read(app).ssh_config_import_available())
}

fn refresh_navigation(_window_id: WindowId, cx: &mut App) {
    let (navigations, panels) = cx
        .try_global::<WindowImports>()
        .map(|registry| {
            let navigations: Vec<_> = registry
                .navigation
                .values()
                .filter_map(WeakEntity::upgrade)
                .collect();
            let panels: Vec<_> = registry
                .panels
                .values()
                .filter_map(WeakEntity::upgrade)
                .collect();
            (navigations, panels)
        })
        .unwrap_or_default();
    for navigation in navigations {
        navigation.update(cx, |navigation, cx| navigation.reload(cx));
    }
    for panel in panels {
        panel.update(cx, |panel, cx| panel.sync_from_peer_window(cx));
    }
}

#[derive(Clone, Debug)]
pub(super) enum SshConfigImportEvent {
    Finished {
        imported: Vec<dustterm_application::connections::management::ManagedHost>,
        unknown: bool,
    },
    Reconciled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Idle,
    Scanning,
    Importing,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ImportViewTab {
    #[default]
    Available,
    Issues,
}

pub(crate) struct SshConfigImportDialog {
    service: Arc<dyn SshConfigImportService>,
    hosts: HostManagementService,
    executor: ApplicationTaskExecutor,
    path: Entity<InputState>,
    filter: Entity<InputState>,
    group_select: Entity<SelectState<Vec<HostGroupOption>>>,
    target_group_id: Option<String>,
    list_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
    phase: Phase,
    picking: bool,
    suppress_path_invalidation: bool,
    generation: u64,
    scan_task: Option<Task<()>>,
    scanned_path: Option<Option<PathBuf>>,
    preview: Option<SshConfigImportPreview>,
    selected: BTreeSet<String>,
    active_tab: ImportViewTab,
    status: Option<String>,
    error: Option<String>,
    unknown: bool,
    unknown_targets: Vec<(String, dustterm_domain::identity::HostId)>,
    unknown_unidentified: bool,
    preview_skipped: usize,
    owner: WeakEntity<ConnectionsPanel>,
    window_id: WindowId,
    window_handle: AnyWindowHandle,
}
impl EventEmitter<SshConfigImportEvent> for SshConfigImportDialog {}

impl SshConfigImportDialog {
    fn new(
        service: Arc<dyn SshConfigImportService>,
        hosts: HostManagementService,
        executor: ApplicationTaskExecutor,
        groups: &[HostGroup],
        owner: WeakEntity<ConnectionsPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx).placeholder("~/.ssh/config"));
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Filter…")));
        let group_select =
            cx.new(|cx| SelectState::new(group_select_options(groups), None, window, cx));
        group_select.update(cx, |select, cx| {
            select.set_selected_value(&None, window, cx);
        });
        let path_subscription =
            cx.subscribe(&path, |dialog, _, event: &InputEvent, cx| match event {
                InputEvent::Change
                    if !dialog.suppress_path_invalidation
                        && dialog.phase != Phase::Importing
                        && !dialog.unknown =>
                {
                    dialog.invalidate_preview_for_path_edit(cx);
                }
                InputEvent::PressEnter { .. } => {
                    dialog.scan(cx);
                }
                _ => {}
            });
        let filter_subscription = cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let group_subscription = cx.subscribe(
            &group_select,
            |dialog, _, event: &SelectEvent<Vec<HostGroupOption>>, cx| {
                if let SelectEvent::Confirm(Some(group_id)) = event {
                    dialog.target_group_id = group_id.clone();
                    cx.notify();
                }
            },
        );
        let window_handle = window.window_handle();
        Self {
            service,
            hosts,
            executor,
            path,
            filter,
            group_select,
            target_group_id: None,
            list_scroll: ScrollHandle::new(),
            _subscriptions: vec![path_subscription, filter_subscription, group_subscription],
            phase: Phase::Idle,
            picking: false,
            suppress_path_invalidation: false,
            generation: 0,
            scan_task: None,
            scanned_path: None,
            preview: None,
            selected: BTreeSet::new(),
            active_tab: ImportViewTab::Available,
            status: None,
            error: None,
            unknown: false,
            unknown_targets: Vec::new(),
            unknown_unidentified: false,
            preview_skipped: 0,
            owner,
            window_id: window_handle.window_id(),
            window_handle,
        }
    }

    fn invalidate_preview_for_path_edit(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.scan_task = None;
        self.phase = Phase::Idle;
        self.scanned_path = None;
        self.preview = None;
        self.selected.clear();
        self.active_tab = ImportViewTab::Available;
        self.error = None;
        self.status = None;
        cx.notify();
    }

    fn selected_path(&self, cx: &App) -> Result<Option<PathBuf>, AppError> {
        let text = self.path.read(cx).value().to_string();
        resolve_import_path(&text)
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Importing || self.unknown {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.scan_task = None;
        self.error = None;
        self.status = None;
        let path = match self.selected_path(cx) {
            Ok(path) => path,
            Err(error) => {
                self.phase = Phase::Idle;
                self.error = Some(crate::locale::static_text(error.public_message()).to_owned());
                cx.notify();
                return;
            }
        };
        self.phase = Phase::Scanning;
        let service = self.service.clone();
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let target_path = path.clone();
        cx.notify();
        self.scan_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("Scanning the SSH config was cancelled"));
                    }
                    let existing = hosts.list_hosts().await?;
                    let groups = hosts.load_groups().await.ok().map(|snapshot| snapshot.groups);
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("Scanning the SSH config was cancelled"));
                    }
                    let preview = service.preview(path.as_deref(), &existing).await?;
                    Ok((preview, groups))
                })
                .await;
            let _ = this.update(cx, |dialog, cx| {
                if dialog.generation != generation || dialog.phase != Phase::Scanning {
                    return;
                }
                dialog.phase = Phase::Idle;
                dialog.scan_task = None;
                match result {
                    Ok((preview, groups)) => {
                        if let Some(groups) = groups {
                            dialog.sync_group_options(&groups, cx);
                        }
                        let mut seen = BTreeSet::new();
                        if preview
                            .candidates
                            .iter()
                            .any(|entry| !seen.insert(entry.name.clone()))
                        {
                            dialog.error = Some(
                                crate::locale::text(
                                    "The scan contains duplicate aliases and cannot be safely selected.",
                                )
                                .to_string(),
                            );
                        } else {
                            let same_source = dialog.scanned_path.as_ref() == Some(&target_path);
                            dialog.selected = merge_selection_after_scan(
                                dialog.preview.as_ref(),
                                &dialog.selected,
                                &preview,
                                same_source,
                            );
                            dialog.scanned_path = Some(target_path);
                            dialog.preview = Some(preview);
                            if dialog.active_tab == ImportViewTab::Issues
                                && dialog.issues_count() == 0
                            {
                                dialog.active_tab = ImportViewTab::Available;
                            }
                        }
                    }
                    Err(error) => dialog.error = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        }));
    }

    fn sync_group_options(&mut self, groups: &[HostGroup], cx: &mut Context<Self>) {
        if let Some(selected_id) = &self.target_group_id
            && !groups.iter().any(|group| &group.id == selected_id)
        {
            self.target_group_id = None;
        }
        let target_group = self.target_group_id.clone();
        let options = group_select_options(groups);
        let group_select = self.group_select.clone();
        let _ = self.window_handle.update(cx, |_, window, app| {
            group_select.update(app, |select, cx| {
                select.set_items(options, window, cx);
                select.set_selected_value(&target_group, window, cx);
            });
        });
    }

    fn issues_count(&self) -> usize {
        self.preview
            .as_ref()
            .map_or(0, |preview| preview.conflicts.len() + preview.skipped.len())
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        cx.notify();
    }

    fn toggle_candidate(&mut self, name: &str, checked: bool, cx: &mut Context<Self>) {
        if self.phase == Phase::Importing || self.unknown {
            return;
        }
        if checked {
            self.selected.insert(name.to_owned());
        } else {
            self.selected.remove(name);
        }
        cx.notify();
    }

    fn toggle_visible_selection(
        &mut self,
        visible_names: Vec<String>,
        select_all: bool,
        cx: &mut Context<Self>,
    ) {
        if self.phase == Phase::Importing || self.unknown || visible_names.is_empty() {
            return;
        }
        if select_all {
            for name in visible_names {
                self.selected.insert(name);
            }
        } else {
            for name in visible_names {
                self.selected.remove(&name);
            }
        }
        cx.notify();
    }

    fn switch_tab(&mut self, tab: ImportViewTab, cx: &mut Context<Self>) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        cx.notify();
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Importing || self.unknown || self.picking {
            return;
        }
        self.picking = true;
        let generation = self.generation;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(crate::locale::text("Choose an SSH Config file")),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = paths.await;
            let _ = this.update_in(cx, |dialog, window, cx| {
                dialog.picking = false;
                if dialog.generation != generation || dialog.phase == Phase::Importing {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            if let Some(path) = path.to_str() {
                                dialog.suppress_path_invalidation = true;
                                dialog.path.update(cx, |input, cx| {
                                    input.set_value(path.to_owned(), window, cx)
                                });
                                dialog.suppress_path_invalidation = false;
                                dialog.scan(cx);
                            } else {
                                dialog.error = Some(
                                    crate::locale::text(
                                        "The selected path cannot be represented as text.",
                                    )
                                    .to_string(),
                                );
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        dialog.error = Some(
                            crate::locale::text("The system file picker is unavailable.")
                                .to_string(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_selected(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Idle || self.unknown || self.picking {
            return;
        }
        let entries = self
            .preview
            .as_ref()
            .map(|preview| selected_entries(preview, &self.selected))
            .unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        self.preview_skipped = self.preview.as_ref().map_or(0, |preview| {
            preview.conflicts.len()
                + preview.skipped.len()
                + preview.candidates.len().saturating_sub(entries.len())
        });
        self.scan_task = None;
        self.phase = Phase::Importing;
        self.error = None;
        self.status = None;
        let service = self.service.clone();
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let group_id = self.target_group_id.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("SSH import was cancelled"));
                    }
                    service.import(entries, &hosts, group_id).await
                })
                .await;
            let _ = this.update(cx, |dialog, cx| {
                dialog.phase = Phase::Idle;
                match result {
                    Ok(report) => dialog.finish_report(report, cx),
                    Err(error) => {
                        dialog.unknown = error.public_code() == PublicErrorCode::OutcomeUnknown;
                        dialog.unknown_unidentified = dialog.unknown;
                        dialog.error = Some(if dialog.unknown {
                            crate::locale::text(
                                "The import outcome is unknown and no host ID is available. Check the host directory; further imports are paused.",
                            ).to_string()
                        } else {
                            crate::locale::static_text(error.public_message()).to_owned()
                        });
                        if dialog.unknown {
                            cx.emit(SshConfigImportEvent::Finished {
                                imported: Vec::new(),
                                unknown: true,
                            });
                            refresh_navigation(dialog.window_id, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_report(&mut self, report: SshConfigImportReport, cx: &mut Context<Self>) {
        let unknown = report
            .failed
            .iter()
            .any(|failure| failure.error.public_code() == PublicErrorCode::OutcomeUnknown);
        let succeeded = report.imported.len();
        let runtime_skipped = report.skipped.len();
        let skipped = runtime_skipped + self.preview_skipped;
        let failed = report.failed.len();
        let failure_details = report
            .failed
            .iter()
            .map(|failure| {
                let id = failure
                    .host_id
                    .as_ref()
                    .map(|id| format!(" · {id}"))
                    .unwrap_or_default();
                format!("{}{}: {}", failure.name, id, crate::locale::static_text(failure.error.public_message()))
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.unknown_unidentified = report.failed.iter().any(|failure| {
            failure.error.public_code() == PublicErrorCode::OutcomeUnknown
                && failure.host_id.is_none()
        });
        self.unknown_targets = report
            .failed
            .iter()
            .filter(|failure| failure.error.public_code() == PublicErrorCode::OutcomeUnknown)
            .filter_map(|failure| failure.host_id.clone().map(|id| (failure.name.clone(), id)))
            .collect();
        self.unknown = unknown;
        self.status = Some(
            crate::locale::text(format!(
                "Imported {succeeded} · Skipped {skipped} · Failed {failed}"
            ))
            .to_string(),
        );
        if unknown {
            let instruction = if self.unknown_unidentified {
                crate::locale::text(
                    "The write outcome is unknown and a host ID is missing. Check the host directory; further imports are paused.",
                )
            } else {
                crate::locale::text(
                    "The write outcome is unknown. Read back the host ID before importing again.",
                )
            };
            self.error = Some(format!("{}\n{}", instruction, failure_details));
        } else if !failure_details.is_empty() {
            self.error = Some(failure_details);
        }
        self.preview = None;
        self.scanned_path = None;
        self.selected.clear();
        cx.emit(SshConfigImportEvent::Finished {
            imported: report.imported,
            unknown,
        });
        refresh_navigation(self.window_id, cx);

        if !unknown && failed == 0 && runtime_skipped == 0 && succeeded > 0 {
            let summary = crate::locale::text(format!(
                "Imported {succeeded} {}",
                if succeeded == 1 { "host" } else { "hosts" }
            ));
            self.detach_from_owner(cx);
            let window_handle = self.window_handle;
            cx.defer(move |app| {
                let _ = window_handle.update(app, |_, window, cx| {
                    window.close_dialog(cx);
                    window.push_notification(
                        Notification::success(summary)
                            .id::<SshConfigImportNotification>()
                            .placement(Anchor::BottomRight),
                        cx,
                    );
                });
            });
        }
    }

    fn readback_unknown(&mut self, cx: &mut Context<Self>) {
        if !self.unknown
            || self.unknown_unidentified
            || self.unknown_targets.is_empty()
            || self.phase != Phase::Idle
        {
            return;
        }
        self.phase = Phase::Scanning;
        let targets = self.unknown_targets.clone();
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let mut facts = Vec::new();
                    for (name, id) in targets {
                        let exists = hosts.load_host(&id).await?.is_some();
                        facts.push((name, id, exists));
                    }
                    Ok(facts)
                })
                .await;
            let _ = this.update(cx, |dialog, cx| {
                dialog.phase = Phase::Idle;
                match result {
                    Ok(facts) => {
                        dialog.unknown = false;
                        dialog.unknown_targets.clear();
                        dialog.unknown_unidentified = false;
                        dialog.error = None;
                        dialog.status = Some(
                            facts
                                .into_iter()
                                .map(|(name, id, exists)| {
                                    format!(
                                        "{} · {}: {}",
                                        name,
                                        id,
                                        if exists {
                                            crate::locale::text("Present")
                                        } else {
                                            crate::locale::text("Not found")
                                        }
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                        );
                        cx.emit(SshConfigImportEvent::Reconciled);
                        refresh_navigation(dialog.window_id, cx);
                    }
                    Err(error) => dialog.error = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn detach_from_owner(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        self.scan_task = None;
        let keep = self.unknown;
        let id = cx.entity_id();
        if let Some(owner) = self.owner.upgrade() {
            owner.update(cx, |panel, _| {
                if !keep
                    && panel
                        .ssh_config_import_dialog
                        .as_ref()
                        .is_some_and(|current| current.entity_id() == id)
                {
                    panel.ssh_config_import_dialog = None;
                    panel.ssh_config_import_subscription = None;
                }
            });
        }
    }

    pub(super) fn close_blocked(&self) -> bool {
        self.phase == Phase::Importing || (self.unknown && self.phase == Phase::Scanning)
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_blocked() {
            return;
        }
        self.detach_from_owner(cx);
        window.close_dialog(cx);
    }
}

fn merge_selection_after_scan(
    previous_preview: Option<&SshConfigImportPreview>,
    previous_selected: &BTreeSet<String>,
    new_preview: &SshConfigImportPreview,
    same_source: bool,
) -> BTreeSet<String> {
    if !same_source {
        return new_preview
            .candidates
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
    }
    let Some(previous_preview) = previous_preview else {
        return new_preview
            .candidates
            .iter()
            .map(|entry| entry.name.clone())
            .collect();
    };
    let previous_names: BTreeSet<&str> = previous_preview
        .candidates
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    new_preview
        .candidates
        .iter()
        .filter(|entry| {
            let name = entry.name.as_str();
            if previous_names.contains(name) {
                previous_selected.contains(name)
            } else {
                true
            }
        })
        .map(|entry| entry.name.clone())
        .collect()
}

fn resolve_import_path(text: &str) -> Result<Option<PathBuf>, AppError> {
    let text = text.trim();
    if text.is_empty() || matches!(text, "~/.ssh/config" | "~\\.ssh\\config") {
        return Ok(None);
    }
    if let Some(relative) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        let home = if cfg!(windows) {
            std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
        } else {
            std::env::var_os("HOME")
        }
        .ok_or_else(|| AppError::invalid("The user's home directory could not be determined"))?;
        return Ok(Some(PathBuf::from(home).join(relative)));
    }
    if text.starts_with('~') {
        return Err(AppError::invalid("Other users' home directory paths are not supported"));
    }
    Ok(Some(PathBuf::from(text)))
}

fn selected_entries(
    preview: &SshConfigImportPreview,
    selected: &BTreeSet<String>,
) -> Vec<SshConfigImportEntry> {
    preview
        .candidates
        .iter()
        .filter(|entry| selected.contains(&entry.name))
        .cloned()
        .collect()
}

impl ConnectionsPanel {
    pub(crate) fn ssh_config_import_available(&self) -> bool {
        self.ssh_config_import_service.is_some()
            && self.recovery.mode
                != dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery
    }

    pub(crate) fn can_open_ssh_config_import(&self) -> bool {
        if !self.ssh_config_import_available()
            || self.configuration_mutation_busy
            || self.has_active_or_pending_deletion()
        {
            return false;
        }
        if self.ssh_config_import_unknown {
            self.ssh_config_import_dialog.is_some()
        } else {
            self.ssh_config_import_dialog.is_none()
        }
    }

    pub(crate) fn open_ssh_config_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = self.ssh_config_import_service.clone() else {
            self.status =
                Some(crate::locale::text("SSH Config import is unavailable.").to_string());
            cx.notify();
            return;
        };
        if self.recovery.mode == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text("Configuration is read-only. Hosts cannot be imported.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        if self.configuration_mutation_busy || self.has_active_or_pending_deletion() {
            self.status = Some(
                crate::locale::text(
                    "Finish or cancel the current configuration write or deletion before importing SSH Config.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let dialog = if self.ssh_config_import_unknown {
            let Some(dialog) = self.ssh_config_import_dialog.clone() else {
                self.status = Some(
                    crate::locale::text(
                        "The previous import is unresolved. Check the host directory first.",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            };
            dialog
        } else {
            if self.ssh_config_import_dialog.is_some() {
                return;
            }
            let owner = cx.weak_entity();
            let groups = self.groups.clone();
            let dialog = cx.new(|cx| {
                SshConfigImportDialog::new(
                    service,
                    self.hosts.clone(),
                    self.executor.clone(),
                    &groups,
                    owner,
                    window,
                    cx,
                )
            });
            let subscription = cx.subscribe(
                &dialog,
                |panel, _, event: &SshConfigImportEvent, cx| match event {
                    SshConfigImportEvent::Finished { imported, unknown } => {
                        panel.ssh_config_import_finished(imported.clone(), *unknown, cx)
                    }
                    SshConfigImportEvent::Reconciled => panel.ssh_config_import_reconciled(cx),
                },
            );
            self.ssh_config_import_dialog = Some(dialog.clone());
            self.ssh_config_import_subscription = Some(subscription);
            dialog.update(cx, |dialog, cx| dialog.scan(cx));
            dialog
        };
        let focus =
            (!dialog.read(cx).unknown).then(|| dialog.read(cx).path.read(cx).focus_handle(cx));
        let dialog_for_view = dialog.clone();
        let dialog_for_cancel = dialog.clone();
        let dialog_for_close = dialog.clone();
        window.open_dialog(cx, move |surface, window, app| {
            let dialog_for_cancel = dialog_for_cancel.clone();
            let dialog_for_close = dialog_for_close.clone();
            let theme = ThemeTokens::current(window, app);
            let rem = window.rem_size();
            let width = rems(44.).to_pixels(rem).min(
                (window.viewport_size().width - theme.metrics.dialog_padding * 2.)
                    .max(rems(22.).to_pixels(rem)),
            );
            let close_blocked = dialog_for_view.read(app).close_blocked();
            surface
                .centered()
                .entrance(DialogEntrance::Fade)
                .p_0()
                .gap_0()
                .width(width)
                .rounded(theme.radius_dialog)
                .bg(theme.floating_surface)
                .close_button(false)
                .overlay_closable(false)
                .title(
                    crate::ui_surface::panel_header(theme)
                        .w_full()
                        .min_h(theme.metrics.toolbar_height)
                        .px(theme.metrics.dialog_padding)
                        .py(theme.metrics.gap)
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_size(theme.text_heading)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child(crate::locale::text("Import SSH Config")),
                        )
                        .child(
                            Button::new("ssh-config-header-close")
                                .compact()
                                .ghost()
                                .w(theme.metrics.control_height)
                                .h(theme.metrics.control_height)
                                .flex_shrink_0()
                                .icon(IconName::X)
                                .disabled(close_blocked)
                                .accessibility_label(crate::locale::text("Close dialog"))
                                .on_click(move |_, window, app| {
                                    dialog_for_close.update(app, |dialog, cx| {
                                        dialog.dismiss(window, cx);
                                    });
                                }),
                        ),
                )
                .child(dialog_for_view.clone())
                .footer(render::render_dialog_footer(
                    dialog_for_view.clone(),
                    theme,
                    app,
                ))
                .on_cancel(move |_, _, app| {
                    dialog_for_cancel.update(app, |dialog, cx| {
                        if dialog.close_blocked() {
                            return false;
                        }
                        dialog.detach_from_owner(cx);
                        true
                    })
                })
        });
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/ssh_config_import_dialog_tests.rs"]
mod tests;
