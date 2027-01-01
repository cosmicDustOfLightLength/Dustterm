//! GPUI desktop composition root.

// MSVC prints "creating library dustterm.lib" while linking; it is not a problem.
#![allow(linker_messages)]
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

#[cfg(target_os = "macos")]
extern crate gpui_kit as gpui;

mod activation;
mod bootstrap;
mod composition;
mod config_root;
mod configuration_validation;
mod host_coordinator;
mod logging;
mod platform_lifecycle;
mod profile_import;
mod recovery_directory;
mod recovery_support;
mod recovery_text;
mod runtime;
mod session_log_runtime;
mod startup_coordinator;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    error::Error,
    future::Future,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui_kit::AppContext as _;
use gpui_kit::component::TitleBar;
#[cfg(target_os = "linux")]
use gpui::WindowDecorations;
use gpui::{
    App, Bounds, TitlebarOptions, WindowBackgroundAppearance, WindowBounds, WindowOptions, px, size,
};
use dustterm_application::{
    AppError, AppResult,
    data_migration::{DataMigrationInspection, DataMigrationReport, RecoveryAction},
    platform::window_state::{
        WindowStateLoad, WindowStateRepository, WindowStateUnavailableReason,
    },
};
use dustterm_infrastructure::platform::window_state::WindowStateStore;
use dustterm_ui::{
    AppServices, DetachedTabTransfer, QuitIntent, RootView, RootViewEvent,
    StartupRecoveryBusyState, StartupRecoveryEvent, StartupRecoveryFeedback,
    StartupRecoveryPresentation, WindowCoordinator, WindowRole,
    window_state::{WindowStateBinding, restored_window_bounds},
};
use sha2::{Digest, Sha256};
use single_application::{PrimaryInstance, SecondaryInstance, SingleApplication};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant as TokioInstant,
};

use crate::composition::DesktopComposition;
use crate::config_root::ConfigRoot;
use crate::activation::{
    ACTIVATE_MESSAGE, ActivationQueueSender, FocusRequest, activation_queue,
};
use crate::host_coordinator::{
    HostCommand, HostCoordinator, HostCoordinatorSender, HostResponse, PrimaryListener,
};
use crate::runtime::ApplicationRuntime;
use crate::startup_coordinator::{
    DesktopStartupCoordinator, DesktopStartupPhase, RecoveryOpenError, RecoveryWindow,
    StartupContext, busy_state_for, localized_app_error, open_directory_in_background,
    open_recovery_window, presentation_for_context, presentation_for_failure,
    presentation_with_error,
};
#[cfg(target_os = "macos")]
use gpui_kit::{
    KeyBinding, KeyBindingContextPredicate, Menu, MenuItem, NoAction, OsAction, SystemMenuType,
};

const APPLICATION_ID: &str = "io.github.cosmicdustoflightlength.dustterm";
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(12);
const WINDOW_STATE_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
const SINGLE_INSTANCE_SEND_TIMEOUT: Duration = Duration::from_secs(2);
const PENDING_ACTIVATION_CAPACITY: usize = 16;

type StartupError = Arc<Mutex<Option<String>>>;
type SharedLogGuard = Arc<Mutex<Option<logging::DesktopLogGuard>>>;
type SharedLaunchState = Rc<RefCell<DesktopLaunchState>>;
type CleanupTask = tokio::task::JoinHandle<AppResult<()>>;

struct DesktopLaunchState {
    instance_id: String,
    primary: Option<PrimaryInstance<String>>,
    activation_sender: ActivationQueueSender,
    activation_receiver: Option<mpsc::Receiver<FocusRequest>>,
    activation_target: Option<(gpui_kit::Entity<RootView>, gpui_kit::AnyWindowHandle)>,
    activation_listener_started: bool,
    pending_activations: Vec<FocusRequest>,
    host: Option<HostCoordinator>,
    cleanup_tasks: CleanupTaskQueue,
    cleanup_deadline: Option<TokioInstant>,
}

struct PreparedComposition {
    context: StartupContext,
    instance_id: String,
    report: DataMigrationReport,
    composition: DesktopComposition,
    window_state_repository: Arc<dyn WindowStateRepository>,
    window_state_load: WindowStateLoad,
    presentation: StartupRecoveryPresentation,
    reacquired_primary: Option<PrimaryInstance<String>>,
}

struct WorkbenchLaunch {
    context: StartupContext,
    instance_id: String,
    switch_instance: bool,
    report: DataMigrationReport,
    services: AppServices,
    host_sender: HostCoordinatorSender,
    runtime_handle: tokio::runtime::Handle,
    window_state_repository: Arc<dyn WindowStateRepository>,
    window_state_load: WindowStateLoad,
    presentation: StartupRecoveryPresentation,
}

struct PendingWorkbenchOpen {
    _window: gpui_kit::AnyWindowHandle,
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
    instance_id: String,
    switch_instance: bool,
    logging_task: tokio::task::JoinHandle<()>,
}

struct RecoveryStartup {
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
}

enum CoordinatedStartup {
    Ready(Box<PreparedComposition>),
    Recovery(Box<RecoveryStartup>),
}

struct StartupPreparationError {
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
    error: AppError,
}

struct RecoveryFailure {
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
    error: AppError,
    pending_primary_cleanup: Option<PrimaryInstance<String>>,
}

#[derive(Clone)]
struct UiShared {
    runtime_handle: tokio::runtime::Handle,
    launch_state: SharedLaunchState,
    logging: SharedLogGuard,
    startup_error: StartupError,
    coordinator: Rc<RefCell<DesktopStartupCoordinator>>,
    #[cfg(target_os = "macos")]
    reopen_window_handle: Arc<Mutex<Option<gpui_kit::AnyWindowHandle>>>,
}

struct RecoverySession {
    shared: UiShared,
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
    window: Option<RecoveryWindow>,
    generation: u64,
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.requestQuit", no_json, no_register)]
struct MacApplicationQuit;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.openSettings", no_json, no_register)]
struct MacOpenSettings;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.hide", no_json, no_register)]
struct MacHide;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.hideOthers", no_json, no_register)]
struct MacHideOthers;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.showAll", no_json, no_register)]
struct MacShowAll;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.minimizeWindow", no_json, no_register)]
struct MacMinimizeWindow;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.zoomWindow", no_json, no_register)]
struct MacZoomWindow;

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, gpui_kit::Action)]
#[action(name = "dustterm.toggleFullScreen", no_json, no_register)]
struct MacToggleFullScreen;

#[cfg(target_os = "macos")]
fn configure_macos_file_descriptor_limit() {
    #[repr(C)]
    struct RLimit {
        rlim_cur: u64,
        rlim_max: u64,
    }
    const RLIMIT_NOFILE: i32 = 8;
    const TARGET_NOFILE: u64 = 8192;

    unsafe extern "C" {
        fn getrlimit(resource: i32, rlp: *mut RLimit) -> i32;
        fn setrlimit(resource: i32, rlp: *const RLimit) -> i32;
    }

    let mut limit = RLimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` and `setrlimit` are POSIX calls; `limit` stays valid, and only one thread
    // runs this early.
    unsafe {
        if getrlimit(RLIMIT_NOFILE, &mut limit) == 0 && limit.rlim_cur < TARGET_NOFILE {
            let desired = TARGET_NOFILE.min(limit.rlim_max);
            if desired > limit.rlim_cur {
                limit.rlim_cur = desired;
                let _ = setrlimit(RLIMIT_NOFILE, &limit);
            }
        }
    }
}

/// Opens a window whose content sits in the root of the component library.
pub(crate) fn open_window<V: gpui::Render>(
    options: gpui::WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut gpui::Window, &mut App) -> gpui::Entity<V>,
) -> gpui::Result<(gpui::AnyWindowHandle, gpui::Entity<V>)> {
    let mut built = None;
    let window = cx.open_window_sync(options, |window, cx| {
        let view = build(window, cx);
        built = Some(view.clone());
        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx))
    })?;
    let Some(view) = built else {
        unreachable!("an open window always has its content built");
    };
    Ok((window.into(), view))
}

fn dustterm_title_bar_options(title: impl Into<gpui::SharedString>) -> TitlebarOptions {
    TitlebarOptions {
        title: Some(title.into()),
        #[cfg(target_os = "macos")]
        traffic_light_position: Some(gpui::point(px(12.0), px(12.0))),
        ..TitleBar::title_bar_options()
    }
}

#[cfg(windows)]
fn configure_windows_process_error_mode() {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
    };
    // SAFETY: `SetErrorMode` only sets a flag of the process; it runs early and keeps the existing
    // flags.
    unsafe {
        let current = SetErrorMode(0);
        SetErrorMode(current | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
}

/// Command-line tools run first; the normal start is still guarded by the migration check.
fn main() {
    #[cfg(windows)]
    configure_windows_process_error_mode();
    #[cfg(target_os = "macos")]
    configure_macos_file_descriptor_limit();
    if let Some(exit_code) = dustterm_infrastructure::updates::run_from_args(std::env::args_os().skip(1)) {
        std::process::exit(exit_code);
    }
    if let Some(exit_code) = configuration_validation::run_from_args(std::env::args_os().skip(1)) {
        std::process::exit(exit_code);
    }
    if let Some(exit_code) = profile_import::run_from_args(std::env::args_os().skip(1)) {
        std::process::exit(exit_code);
    }
    let config_root = match config_root::ConfigRoot::resolve() {
        Ok(config_root) => config_root,
        Err(error) => {
            report_fatal_startup_error(&format!("Dustterm could not resolve the data folder: {error}"));
            std::process::exit(1);
        }
    };
    run_desktop(config_root);
}

fn run_desktop(config_root: config_root::ConfigRoot) {
    let runtime = match ApplicationRuntime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            report_fatal_startup_error(&format!("Dustterm could not create the application runtime: {error}"));
            std::process::exit(1);
        }
    };
    let mut log_guard = None;
    let result = catch_unwind(AssertUnwindSafe(|| {
        run_application(&runtime, config_root, &mut log_guard)
    }));
    tracing::info!(event = "DESKTOP_APPLICATION_RETURNED");
    tracing::info!(event = "DESKTOP_RUNTIME_STOP_BEGIN");
    runtime.shutdown();
    tracing::info!(event = "DESKTOP_RUNTIME_STOP_COMPLETE");

    let failure_message = match result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(format!("Dustterm failed to start or exit: {error}")),
        Err(_) => Some("The Dustterm desktop event loop ended unexpectedly".to_owned()),
    };
    if failure_message.is_some() && log_guard.is_some() {
        tracing::error!(event = "DESKTOP_APPLICATION_STOPPED_AFTER_ERROR");
    }
    dustterm_infrastructure::updates::start_waiting_installation();
    if let Some(log_guard) = log_guard.take() {
        log_guard.flush();
    }
    if let Some(message) = failure_message {
        report_fatal_startup_error(&message);
        std::process::exit(1);
    }
}

fn report_fatal_startup_error(message: &str) {
    eprintln!("{message}");

    #[cfg(windows)]
    {
        use std::{iter::once, os::windows::ffi::OsStrExt};
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let body = std::ffi::OsStr::new(message)
            .encode_wide()
            .chain(once(0))
            .collect::<Vec<_>>();
        let title = std::ffi::OsStr::new("Dustterm failed to start")
            .encode_wide()
            .chain(once(0))
            .collect::<Vec<_>>();
        // SAFETY: both texts end with zero and live longer than the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    #[cfg(not(windows))]
    {
        let _ = rfd::MessageDialog::new()
            .set_title("Dustterm failed to start")
            .set_description(message)
            .set_level(rfd::MessageLevel::Error)
            .show();
    }
}

fn source_raw_os_error(error: &(dyn Error + 'static)) -> Option<i32> {
    let mut source = Some(error);
    while let Some(current) = source {
        if let Some(io_error) = current.downcast_ref::<io::Error>() {
            return io_error.raw_os_error();
        }
        source = current.source();
    }
    None
}

fn run_application(
    runtime: &ApplicationRuntime,
    config_root: config_root::ConfigRoot,
    log_guard: &mut Option<logging::DesktopLogGuard>,
) -> Result<(), Box<dyn Error>> {
    let instance_id = single_instance_id(config_root.as_path())?;
    match acquire_single_instance(runtime, &instance_id)? {
        SingleApplication::SecondaryInstance(secondary) => {
            activate_existing_instance(runtime, secondary)?;
            Ok(())
        }
        SingleApplication::PrimaryInstance(primary) => {
            dustterm_infrastructure::kerminal_import::import_once(
                &config_root::ConfigRoot::kerminal_roots(),
                config_root.as_path(),
            )
            .map_err(|error| {
                format!(
                    "The Kerminal data could not be copied: {error}. Close Kerminal and start Dustterm again. To start without the old data, create an empty folder: {}",
                    config_root.as_path().display()
                )
            })?;
            dustterm_infrastructure::data_migration::adopt_present_names(config_root.as_path())
                .map_err(|error| {
                    format!(
                        "The data folder could not be updated: {error}. Close programs that use it and start Dustterm again: {}",
                        config_root.as_path().display()
                    )
                })?;
            let legacy_window_state = bootstrap::legacy_window_state_path(false);
            let prepared_migration = bootstrap::prepare_migration_service(
                config_root.as_path(),
                legacy_window_state.as_deref(),
            )?;
            let initial_inspection = prepared_migration.inspection.clone();
            let initial_inspection_error = prepared_migration.inspection_error.clone();
            let mut context = StartupContext::new(
                config_root,
                prepared_migration.service,
                legacy_window_state,
            );
            if let Some(inspection) = initial_inspection.as_ref() {
                context.recovery_state.observe_inspection(inspection);
            }
            if initial_inspection_error.is_some() {
                context.recovery_state.read_only_failure = true;
            }
            let migration_result = match initial_inspection_error {
                Some(error) => Err(Box::new(bootstrap::StartupMigrationError {
                    inspection: initial_inspection,
                    error,
                })),
                None => bootstrap::run_startup_migration(&context.migration),
            };
            let (activation_sender, activation_receiver) = activation_queue();
            let launch_state = Rc::new(RefCell::new(DesktopLaunchState {
                instance_id: instance_id.clone(),
                primary: Some(primary),
                activation_sender,
                activation_receiver: Some(activation_receiver),
                activation_target: None,
                activation_listener_started: false,
                pending_activations: Vec::new(),
                host: None,
                cleanup_tasks: CleanupTaskQueue::default(),
                cleanup_deadline: None,
            }));
            let shared_logging = Arc::new(Mutex::new(None));
            let startup = match migration_result {
                Ok(report) => {
                    match runtime.block_on(prepare_composition(
                        runtime.handle(),
                        context.clone(),
                        report,
                        instance_id.clone(),
                    )) {
                        Ok(prepared) => CoordinatedStartup::Ready(Box::new(prepared)),
                        Err(failure) => CoordinatedStartup::Recovery(Box::new(RecoveryStartup {
                            context: failure.context,
                            presentation: failure.presentation,
                        })),
                    }
                }
                Err(failure) => {
                    let presentation = presentation_for_failure(&mut context, &failure);
                    CoordinatedStartup::Recovery(Box::new(RecoveryStartup {
                        context,
                        presentation,
                    }))
                }
            };
            let result = run_native_ui(runtime, startup, launch_state, shared_logging.clone());
            *log_guard = shared_logging
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            result
        }
    }
}

fn acquire_single_instance(
    runtime: &ApplicationRuntime,
    instance_id: &str,
) -> Result<SingleApplication<String>, io::Error> {
    acquire_single_instance_on_handle(&runtime.handle(), instance_id)
}

fn acquire_single_instance_on_handle(
    runtime: &tokio::runtime::Handle,
    instance_id: &str,
) -> Result<SingleApplication<String>, io::Error> {
    catch_unwind(AssertUnwindSafe(|| {
        runtime.block_on(async { SingleApplication::<String>::new(instance_id) })
    }))
    .map_err(|_| io::Error::other("The Dustterm single-instance listener could not be obtained"))
}

fn single_instance_id(config_root: &Path) -> Result<String, io::Error> {
    let absolute_root = if config_root.is_absolute() {
        config_root.to_path_buf()
    } else {
        std::env::current_dir()?.join(config_root)
    };
    let current_dir = std::env::current_dir().ok();
    let absolute_root =
        config_root::resolved_instance_identity(&absolute_root, current_dir.as_deref())
            .unwrap_or(absolute_root);
    let normalized_root = config_root::normalize_instance_identity(absolute_root);
    let digest = Sha256::digest(normalized_root.to_string_lossy().as_bytes());
    let suffix = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("{APPLICATION_ID}.dev-{suffix}"))
}

fn activate_existing_instance(
    runtime: &ApplicationRuntime,
    secondary: SecondaryInstance<String>,
) -> Result<(), Box<dyn Error>> {
    let message = ACTIVATE_MESSAGE.to_owned();
    match runtime.block_on(async {
        tokio::time::timeout(
            SINGLE_INSTANCE_SEND_TIMEOUT,
            secondary.try_send_message(message),
        )
        .await
    }) {
        Ok(result) => result?,
        Err(_) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Sending the request to the primary Dustterm instance timed out; it may have been accepted, so check that instance before retrying",
            )
            .into());
        }
    }
    Ok(())
}

async fn prepare_composition(
    runtime: tokio::runtime::Handle,
    context: StartupContext,
    report: DataMigrationReport,
    instance_id: String,
) -> Result<PreparedComposition, Box<StartupPreparationError>> {
    let mut context = context;
    context.observe_report(&report);
    let failure_context = context.clone();
    prepare_composition_inner(runtime, context, report, instance_id)
        .await
        .map_err(|error| {
            let inspection = failure_context.migration.inspect().ok();
            let presentation =
                presentation_for_context(&failure_context, inspection.clone(), error.clone());
            Box::new(StartupPreparationError {
                context: failure_context,
                presentation,
                error,
            })
        })
}

async fn prepare_composition_inner(
    runtime: tokio::runtime::Handle,
    context: StartupContext,
    report: DataMigrationReport,
    instance_id: String,
) -> AppResult<PreparedComposition> {
    let storage = dustterm_infrastructure::storage::StorageCoordinator::new(context.root.as_path());
    let composition =
        DesktopComposition::build_with_storage(runtime.clone(), storage).await?;
    let window_state_repository: Arc<dyn WindowStateRepository> =
        Arc::new(WindowStateStore::new(composition.storage_coordinator()));
    let window_state_load = match window_state_repository.load().await {
        Ok(load) => load,
        Err(error) => {
            if let Some(raw_os_error) = source_raw_os_error(&error) {
                tracing::warn!(
                    event = "WINDOW_STATE_LOAD_FAILED",
                    code = error.public_code().as_str(),
                    raw_os_error,
                );
            } else {
                tracing::warn!(
                    event = "WINDOW_STATE_LOAD_FAILED",
                    code = error.public_code().as_str(),
                );
            }
            WindowStateLoad::Unavailable {
                reason: WindowStateUnavailableReason::StorageUnavailable,
            }
        }
    };
    let inspection = context.migration.inspect().ok();
    let presentation =
        presentation_for_context(&context, inspection, AppError::conflict("Data folder needs confirmation"));
    Ok(PreparedComposition {
        context,
        instance_id,
        report,
        composition,
        window_state_repository,
        window_state_load,
        presentation,
        reacquired_primary: None,
    })
}

fn initialize_logging_once(root: &Path, logging: &SharedLogGuard) -> bool {
    let mut slot = match logging.lock() {
        Ok(slot) => slot,
        Err(poisoned) => poisoned.into_inner(),
    };
    if slot.is_some() {
        return true;
    }
    match logging::initialize(root) {
        Ok(guard) => {
            *slot = Some(guard);
            true
        }
        Err(_) => {
            eprintln!("Dustterm could not initialize its file log; falling back to stderr.");
            tracing::warn!(
                event = "DESKTOP_FILE_LOGGING_UNAVAILABLE",
                code = "infrastructure"
            );
            match logging::initialize_stderr() {
                Ok(()) => true,
                Err(_) => {
                    eprintln!("Dustterm could not initialize its stderr log; using stderr directly.");
                    false
                }
            }
        }
    }
}

struct CompositionCleanupGuard {
    composition: Option<DesktopComposition>,
    shared: UiShared,
}

impl CompositionCleanupGuard {
    fn new(composition: DesktopComposition, shared: &UiShared) -> Self {
        Self {
            composition: Some(composition),
            shared: shared.clone(),
        }
    }

    fn take(&mut self) -> DesktopComposition {
        self.composition
            .take()
            .expect("composition cleanup guard must contain composition")
    }
}

impl Drop for CompositionCleanupGuard {
    fn drop(&mut self) {
        let Some(composition) = self.composition.take() else {
            return;
        };
        let task = spawn_composition_cleanup(
            composition,
            self.shared.runtime_handle.clone(),
            TokioInstant::now() + SHUTDOWN_TIMEOUT,
        );
        self.shared
            .launch_state
            .borrow_mut()
            .cleanup_tasks
            .push(task);
    }
}

fn launch_workbench(
    mut prepared: PreparedComposition,
    shared: &UiShared,
) -> Result<WorkbenchLaunch, Box<StartupPreparationError>> {
    let failure_context = prepared.context.clone();
    let failure_presentation = prepared.presentation.clone();
    let mut reacquired_primary = prepared.reacquired_primary.take();
    match launch_workbench_inner(prepared, shared, &mut reacquired_primary) {
        Ok(launch) => Ok(launch),
        Err(error) => {
            if let Some(primary) = reacquired_primary.take() {
                track_primary_cleanup(shared, primary, "Shutting down the restored primary listener failed");
            }
            let presentation = presentation_with_error(&failure_presentation, &error);
            Err(Box::new(StartupPreparationError {
                context: failure_context,
                presentation,
                error,
            }))
        }
    }
}

fn launch_workbench_inner(
    prepared: PreparedComposition,
    shared: &UiShared,
    reacquired_primary: &mut Option<PrimaryInstance<String>>,
) -> AppResult<WorkbenchLaunch> {
    let PreparedComposition {
        context,
        report,
        composition,
        window_state_repository,
        window_state_load,
        presentation,
        instance_id,
        reacquired_primary: _,
    } = prepared;
    let mut composition_guard = CompositionCleanupGuard::new(composition, shared);
    let composition = composition_guard
        .composition
        .as_mut()
        .expect("composition cleanup guard must contain composition");
    shared.launch_state.borrow_mut().cleanup_deadline = None;
    let services = composition.app_services();
    let (activation_sender, state_instance_id) = {
        let state = shared.launch_state.borrow_mut();
        let activation_sender = state.activation_sender.clone();
        (activation_sender, state.instance_id.clone())
    };
    let switch_instance = state_instance_id != instance_id;
    let primary = {
        let mut state = shared.launch_state.borrow_mut();
        if let Some(primary) = reacquired_primary.take() {
            primary
        } else {
            state
                .primary
                .take()
                .ok_or_else(|| AppError::conflict("The single-instance listener is not ready; check the startup state again"))?
        }
    };
    let composition = composition_guard.take();
    let composition = Arc::new(tokio::sync::Mutex::new(composition));
    let listener = PrimaryListener::new(
        activation_sender,
        shared.runtime_handle.clone(),
        primary,
    );
    let host = HostCoordinator::start(
        shared.runtime_handle.clone(),
        composition,
        listener,
    );
    let host_sender = host.sender();
    shared.launch_state.borrow_mut().host = Some(host);
    Ok(WorkbenchLaunch {
        context,
        instance_id,
        switch_instance,
        report,
        services,
        host_sender,
        runtime_handle: shared.runtime_handle.clone(),
        window_state_repository,
        window_state_load,
        presentation,
    })
}

#[allow(dead_code)]
fn spawn_composition_cleanup(
    mut composition: DesktopComposition,
    runtime: tokio::runtime::Handle,
    deadline: TokioInstant,
) -> tokio::task::JoinHandle<AppResult<()>> {
    let block_on_runtime = runtime.clone();
    runtime.spawn_blocking(move || {
        let result = block_on_runtime.block_on(composition.shutdown_until(deadline));
        if let Err(error) = &result {
            tracing::error!(
                event = "DESKTOP_COMPOSITION_CLEANUP_FAILED",
                code = error.public_code().as_str()
            );
        }
        result
    })
}

fn spawn_prepared_cleanup(
    prepared: PreparedComposition,
    shared: &UiShared,
) -> tokio::task::JoinHandle<AppResult<()>> {
    let runtime = shared.runtime_handle.clone();
    let worker_runtime = runtime.clone();
    let deadline = TokioInstant::now() + SHUTDOWN_TIMEOUT;
    runtime.spawn_blocking(move || {
        let PreparedComposition {
            composition,
            reacquired_primary,
            ..
        } = prepared;
        let mut composition = composition;
        let mut first_error: Option<AppError> = None;
        if let Some(primary) = reacquired_primary
            && let Err(error) =
                worker_runtime.block_on(primary.shutdown_handle().shutdown_until(deadline))
        {
            tracing::warn!(event = "STALE_RECOVERY_PRIMARY_CLEANUP_FAILED", error = %error);
            first_error = Some(AppError::infrastructure_with_source(
                "Shutting down the expired recovery instance failed",
                error,
            ));
        }
        if let Err(error) = worker_runtime.block_on(composition.shutdown_until(deadline)) {
            tracing::warn!(
                event = "STALE_RECOVERY_COMPOSITION_CLEANUP_FAILED",
                code = error.public_code().as_str()
            );
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    })
}

fn first_run_window_bounds(cx: &App) -> Option<WindowBounds> {
    const INITIAL_WIDTH: f32 = 1280.0;
    const INITIAL_HEIGHT: f32 = 800.0;
    const MAX_MARGIN: f32 = 24.0;

    let visible = cx.primary_display()?.visible_bounds();
    let visible_width = visible.size.width.as_f32();
    let visible_height = visible.size.height.as_f32();
    if !visible_width.is_finite()
        || !visible_height.is_finite()
        || visible_width <= 0.0
        || visible_height <= 0.0
    {
        return None;
    }

    let horizontal_margin = MAX_MARGIN.min(visible_width * 0.05);
    let vertical_margin = MAX_MARGIN.min(visible_height * 0.05);
    let width = INITIAL_WIDTH.min((visible_width - horizontal_margin * 2.0).max(1.0));
    let height = INITIAL_HEIGHT.min((visible_height - vertical_margin * 2.0).max(1.0));
    Some(WindowBounds::Windowed(Bounds::centered_at(
        visible.center(),
        size(px(width), px(height)),
    )))
}

struct DesktopWindows {
    coordinator: Rc<RefCell<WindowCoordinator>>,
    primary: Option<(gpui_kit::WeakEntity<RootView>, gpui_kit::AnyWindowHandle)>,
    secondary: BTreeMap<u64, (gpui_kit::WeakEntity<RootView>, gpui_kit::AnyWindowHandle)>,
    pending_quit: Option<DesktopWindowQuit>,
}

struct DesktopWindowQuit {
    round_id: u64,
    intent: QuitIntent,
}

#[derive(Debug, PartialEq, Eq)]
enum WindowCloseStep {
    Confirm { round_id: u64, window_id: u64 },
    Finish { round_id: u64 },
}

impl DesktopWindows {
    fn next_close_step(&self) -> Option<WindowCloseStep> {
        let round_id = self.pending_quit.as_ref()?.round_id;
        let coordinator = self.coordinator.borrow();
        if let Some(window_id) = coordinator.next_secondary_to_close(round_id) {
            Some(WindowCloseStep::Confirm {
                round_id,
                window_id,
            })
        } else {
            coordinator
                .global_close_ready(round_id)
                .then_some(WindowCloseStep::Finish { round_id })
        }
    }
}

fn update_window_root(
    root: &gpui_kit::Entity<RootView>,
    handle: gpui_kit::AnyWindowHandle,
    app: &mut App,
    update: impl FnOnce(&mut RootView, &mut gpui_kit::Window, &mut gpui_kit::Context<RootView>) -> bool,
) -> bool {
    handle
        .update(app, |_, window, app| {
            root.update(app, |root, cx| update(root, window, cx))
        })
        .unwrap_or(false)
}

fn secondary_window_options(
    app: &mut App,
    window_background: WindowBackgroundAppearance,
) -> WindowOptions {
    WindowOptions {
        window_background,
        window_bounds: first_run_window_bounds(app),
        titlebar: Some(dustterm_title_bar_options("Dustterm")),
        // The name of the .desktop file: the desktop takes the icon from there.
        #[cfg(target_os = "linux")]
        app_id: Some("dustterm".to_owned()),
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..TitleBar::window_options()
    }
}

fn open_secondary_window(
    windows: Rc<RefCell<DesktopWindows>>,
    services: AppServices,
    source: gpui_kit::Entity<RootView>,
    source_handle: gpui_kit::AnyWindowHandle,
    transfer: Option<DetachedTabTransfer>,
    app: &mut App,
) {
    let coordinator = windows.borrow().coordinator.clone();
    let reserved = coordinator.borrow_mut().reserve_secondary();
    let Some(window_id) = reserved else {
        if let Some(transfer) = &transfer {
            let restored = update_window_root(&source, source_handle, app, |root, window, cx| {
                root.rollback_window_transfer(transfer, window, cx)
            });
            if !restored {
                source.update(app, |root, cx| {
                    root.report_host_status("The window move did not finish; keep this window open and check the terminal.", cx)
                });
            }
        } else {
            source.update(app, |root, cx| {
                root.report_host_status("Dustterm is exiting; a new window cannot be opened.", cx)
            });
        }
        return;
    };
    let (initial_theme, initial_settings) = windows
        .borrow()
        .primary
        .as_ref()
        .and_then(|(root, _)| root.upgrade())
        .map(|root| {
            let root = root.read(app);
            (
                Some(root.window_theme_mode()),
                root.window_settings_snapshot(),
            )
        })
        .unwrap_or((None, None));
    let options = secondary_window_options(
        app,
        dustterm_ui::window_background_for_settings(initial_settings.as_ref()),
    );
    let factory_windows = windows.clone();
    let factory_services = services.clone();
    let result = crate::open_window(options, app, move |window, app| {
        let root = app.new(|cx| {
            RootView::new_for_window(
                factory_services.clone(),
                WindowRole::Secondary { window_id },
                initial_theme,
                initial_settings.clone(),
                window,
                cx,
            )
        });
        root.update(app, |root, _| {
            root.set_window_coordinator(factory_windows.borrow().coordinator.clone())
        });
        let handle = window.window_handle();
        let event_windows = factory_windows.clone();
        let event_services = factory_services.clone();
        app.subscribe(&root, move |root, event, app| {
            route_secondary_window_event(
                event_windows.clone(),
                event_services.clone(),
                root.clone(),
                handle,
                event.clone(),
                app,
            );
        })
        .detach();
        app.observe(&root, |root, app| {
            if root.read(app).host_lifecycle() == dustterm_ui::RootHostLifecycle::StopFailed {
                root.update(app, |root, cx| root.cancel_failed_secondary_close(cx));
            }
        })
        .detach();
        root
    });
    let (handle, root) = match result {
        Ok(opened) => opened,
        Err(error) => {
            coordinator.borrow_mut().remove_secondary(window_id);
            tracing::warn!(%error, "could not open secondary window");
            if let Some(transfer) = &transfer {
                let restored =
                    update_window_root(&source, source_handle, app, |root, window, cx| {
                        root.rollback_window_transfer(transfer, window, cx)
                    });
                if !restored {
                    source.update(app, |root, cx| {
                        root.report_host_status(
                            "Creating the window failed and the terminal is not restored yet; keep the current window open.",
                            cx,
                        )
                    });
                }
            } else {
                source.update(app, |root, cx| {
                    root.report_host_status("Creating the new window failed; try again.", cx)
                });
            }
            return;
        }
    };
    windows
        .borrow_mut()
        .secondary
        .insert(window_id, (root.downgrade(), handle));
    if let Some(transfer) = transfer {
        let accepted = update_window_root(&root, handle, app, |root, window, cx| {
            root.accept_window_transfer(&transfer, window, cx)
        });
        if accepted {
            let finalized = update_window_root(&source, source_handle, app, |root, window, cx| {
                root.finish_window_transfer(&transfer, window, cx)
            });
            if !finalized {
                source.update(app, |root, cx| {
                    root.report_host_status(
                        "The terminal moved to the new window, but the source window's move did not finish; try again.",
                        cx,
                    )
                });
            }
        } else {
            if !close_secondary_window(&windows, window_id, app) {
                root.update(app, |root, cx| {
                    root.report_host_status("The new window could not be closed; close it manually.", cx)
                });
            }
            let restored = update_window_root(&source, source_handle, app, |root, window, cx| {
                root.rollback_window_transfer(&transfer, window, cx)
            });
            if !restored {
                tracing::error!(event = "WINDOW_TRANSFER_ROLLBACK_FAILED");
                source.update(app, |root, cx| {
                    root.report_host_status("The terminal is not restored yet; keep the current window open.", cx)
                });
            }
        }
    }
}

fn route_secondary_window_event(
    windows: Rc<RefCell<DesktopWindows>>,
    services: AppServices,
    source: gpui_kit::Entity<RootView>,
    source_handle: gpui_kit::AnyWindowHandle,
    event: RootViewEvent,
    app: &mut App,
) {
    match event {
        RootViewEvent::OpenNewWindow => {
            open_secondary_window(windows, services, source, source_handle, None, app)
        }
        RootViewEvent::MergeTabToPrimaryWindow(transfer) => {
            let primary = windows.borrow().primary.clone();
            let accepted = primary.as_ref().is_some_and(|(root, handle)| {
                root.upgrade().is_some_and(|root| {
                    update_window_root(&root, *handle, app, |root, window, cx| {
                        let accepted = root.accept_window_transfer(&transfer, window, cx);
                        if accepted {
                            show_and_activate_window(window, cx);
                        }
                        accepted
                    })
                })
            });
            if accepted {
                let finalized =
                    update_window_root(&source, source_handle, app, |root, window, cx| {
                        root.finish_window_transfer(&transfer, window, cx)
                    });
                if !finalized {
                    source.update(app, |root, cx| {
                        root.report_host_status(
                            "The terminal moved back to the main window, but the source window's move did not finish; try again.",
                            cx,
                        )
                    });
                }
            } else {
                let restored =
                    update_window_root(&source, source_handle, app, |root, window, cx| {
                        root.rollback_window_transfer(&transfer, window, cx)
                    });
                if !restored {
                    tracing::error!(event = "WINDOW_TRANSFER_ROLLBACK_FAILED");
                    source.update(app, |root, cx| {
                        root.report_host_status("The terminal is not restored yet; keep the current window open.", cx)
                    });
                }
            }
        }
        RootViewEvent::QuitReady { deadline, .. } => {
            source.update(app, |root, cx| {
                root.begin_secondary_session_shutdown(deadline, cx)
            });
        }
        RootViewEvent::SecondaryWindowCloseReady { window_id } => {
            let active = matches!(windows.borrow().next_close_step(), Some(WindowCloseStep::Confirm { window_id: active, .. }) if active == window_id);
            if close_secondary_window(&windows, window_id, app) {
                if active {
                    drive_global_window_close(windows, app);
                }
            } else {
                source.update(app, |root, cx| {
                    root.report_quit_failure(QuitIntent::Exit, "The window could not be closed; try again.", cx)
                });
            }
        }
        RootViewEvent::SecondaryWindowCloseReadyForRound {
            window_id,
            round_id,
        } => {
            let accepted = {
                let state = windows.borrow();
                let mut coordinator = state.coordinator.borrow_mut();
                coordinator.secondary_close_ready(round_id, window_id)
            };
            if accepted {
                if close_secondary_window(&windows, window_id, app) {
                    drive_global_window_close(windows, app);
                } else {
                    source.update(app, |root, cx| {
                        root.report_quit_failure(QuitIntent::Exit, "The window could not be closed; try again.", cx)
                    });
                    cancel_global_window_close(&windows, round_id, app);
                }
            }
        }
        RootViewEvent::SecondaryWindowCloseCancelledForRound {
            window_id,
            round_id,
        } => {
            if windows.borrow().next_close_step()
                == Some(WindowCloseStep::Confirm {
                    round_id,
                    window_id,
                })
            {
                cancel_global_window_close(&windows, round_id, app);
            }
        }
        RootViewEvent::CoordinateGlobalQuit { intent } => {
            let primary = windows.borrow().primary.clone();
            let accepted = primary
                .and_then(|(root, _)| root.upgrade())
                .is_some_and(|root| {
                    root.update(app, |root, cx| {
                        root.request_coordinated_quit(intent, cx)
                    })
                });
            source.update(app, |root, cx| {
                root.finish_forwarded_quit(accepted, cx)
            });
        }
        RootViewEvent::PreferencesCommitted => {
            broadcast_peer_window_sync(&windows, source_handle, true, app);
        }
        RootViewEvent::HostDirectoryCommitted => {
            broadcast_peer_window_sync(&windows, source_handle, false, app);
        }
        RootViewEvent::SecondaryWindowCloseCancelled { .. } => {}
        _ => tracing::warn!(event = "SECONDARY_UNEXPECTED_WINDOW_EVENT"),
    }
}

fn broadcast_peer_window_sync(
    windows: &Rc<RefCell<DesktopWindows>>,
    origin: gpui_kit::AnyWindowHandle,
    preferences: bool,
    app: &mut App,
) {
    let targets = {
        let state = windows.borrow();
        let mut list = Vec::new();
        if let Some((root, handle)) = state.primary.as_ref()
            && *handle != origin
            && let Some(root) = root.upgrade()
        {
            list.push(root);
        }
        for (root, handle) in state.secondary.values() {
            if *handle != origin
                && let Some(root) = root.upgrade()
            {
                list.push(root);
            }
        }
        list
    };
    for root in targets {
        root.update(app, |root, cx| {
            if preferences {
                root.sync_external_preferences(cx);
            } else {
                root.sync_external_host_directory(cx);
            }
        });
    }
}

fn close_secondary_window(
    windows: &Rc<RefCell<DesktopWindows>>,
    window_id: u64,
    app: &mut App,
) -> bool {
    let entry = windows.borrow().secondary.get(&window_id).cloned();
    let Some((_, handle)) = entry else {
        return false;
    };
    if handle
        .update(app, |_, window, _| window.remove_window())
        .is_err()
    {
        return false;
    }
    let coordinator = {
        let mut state = windows.borrow_mut();
        state.secondary.remove(&window_id);
        state.coordinator.clone()
    };
    coordinator.borrow_mut().remove_secondary(window_id);
    true
}

fn cancel_global_window_close(windows: &Rc<RefCell<DesktopWindows>>, round_id: u64, app: &mut App) {
    let primary = {
        let mut state = windows.borrow_mut();
        if !state
            .pending_quit
            .as_ref()
            .is_some_and(|pending| pending.round_id == round_id)
        {
            return;
        }
        state.pending_quit = None;
        state.coordinator.borrow_mut().cancel_global_close(round_id);
        state.primary.clone()
    };
    if let Some(root) = primary.and_then(|(root, _)| root.upgrade()) {
        root.update(app, |root, cx| root.cancel_coordinated_quit(cx));
    }
}

fn drive_global_window_close(windows: Rc<RefCell<DesktopWindows>>, app: &mut App) {
    let Some(step) = windows.borrow().next_close_step() else {
        return;
    };
    if let WindowCloseStep::Confirm {
        round_id,
        window_id,
    } = step
    {
        let target = windows.borrow().secondary.get(&window_id).cloned();
        let Some((root, handle)) =
            target.and_then(|(root, handle)| root.upgrade().map(|root| (root, handle)))
        else {
            cancel_global_window_close(&windows, round_id, app);
            return;
        };
        let accepted = update_window_root(&root, handle, app, |root, window, cx| {
            root.request_secondary_window_close(Some(round_id), window, cx);
            true
        });
        if !accepted {
            cancel_global_window_close(&windows, round_id, app);
        }
        return;
    }
    let WindowCloseStep::Finish { round_id } = step else {
        return;
    };
    let completion = {
        let mut state = windows.borrow_mut();
        let pending = state.pending_quit.take();
        state.coordinator.borrow_mut().cancel_global_close(round_id);
        pending.zip(state.primary.clone())
    };
    if let Some((pending, (root, _))) = completion
        && let Some(root) = root.upgrade()
    {
        root.update(app, |root, cx| {
            root.request_quit(pending.intent, cx);
        });
    }
}

fn begin_global_window_close(
    windows: Rc<RefCell<DesktopWindows>>,
    intent: QuitIntent,
    app: &mut App,
) {
    let coordinator = windows.borrow().coordinator.clone();
    let Some((round_id, _)) = coordinator.borrow_mut().begin_global_close() else {
        return;
    };
    windows.borrow_mut().pending_quit = Some(DesktopWindowQuit { round_id, intent });
    drive_global_window_close(windows, app);
}

fn run_native_ui(
    runtime: &ApplicationRuntime,
    startup: CoordinatedStartup,
    launch_state: SharedLaunchState,
    logging: SharedLogGuard,
) -> Result<(), Box<dyn Error>> {
    let application = gpui_kit::application().with_assets(gpui_kit::assets::AllAssets);
    let startup_error = Arc::new(Mutex::new(None));
    #[cfg(target_os = "macos")]
    let reopen_window_handle = Arc::new(Mutex::new(None::<gpui_kit::AnyWindowHandle>));
    let shared = UiShared {
        runtime_handle: runtime.handle(),
        launch_state: launch_state.clone(),
        logging,
        startup_error: startup_error.clone(),
        coordinator: Rc::new(RefCell::new(DesktopStartupCoordinator::new())),
        #[cfg(target_os = "macos")]
        reopen_window_handle,
    };
    #[cfg(target_os = "macos")]
    {
        let reopen_window_handle = shared.reopen_window_handle.clone();
        application.on_reopen(move |cx| {
            let window_handle = *reopen_window_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(window_handle) = window_handle else {
                tracing::warn!(event = "MACOS_DOCK_REOPEN_WINDOW_NOT_READY");
                return;
            };
            match window_handle.update(cx, |_, window, app| show_and_activate_window(window, app)) {
                Ok(true) => tracing::info!(event = "MACOS_DOCK_REOPENED_EXISTING_WINDOW"),
                Ok(false) => tracing::warn!(event = "MACOS_DOCK_REOPEN_VISIBILITY_FAILED"),
                Err(_) => tracing::warn!(event = "MACOS_DOCK_REOPEN_WINDOW_INVALIDATED"),
            }
        });
    }
    let final_shared = shared.clone();
    application.run(move |cx| {
        dustterm_ui::init(cx);
        set_startup_phase(&shared, DesktopStartupPhase::Maintaining);
        match startup {
            CoordinatedStartup::Ready(prepared) => {
                let prepared = *prepared;
                set_startup_phase(&shared, DesktopStartupPhase::Composing);
                match launch_workbench(prepared, &shared) {
                    Ok(launch) => {
                        let context = launch.context.clone();
                        let presentation = launch.presentation.clone();
                        set_startup_phase(&shared, DesktopStartupPhase::Composing);
                        match open_workbench(launch, &shared, cx) {
                            Ok(pending) => complete_workbench_open(pending, &shared, None, cx),
                            Err(open_error) => {
                                set_startup_phase(&shared, DesktopStartupPhase::Recovering);
                                track_host_cleanup(&shared);
                                let message =
                                    open_error.localized_with(presentation.preferred_language);
                                let error = AppError::infrastructure("Could not open the workbench window");
                                let presentation = presentation_with_error(&presentation, &error);
                                match show_recovery_session(&shared, context, presentation, cx) {
                                    Ok(session) => set_recovery_feedback(
                                        &session,
                                        StartupRecoveryFeedback::error(message),
                                        cx,
                                    ),
                                    Err(error) => {
                                        record_startup_error(&shared.startup_error, error);
                                        cx.quit();
                                    }
                                }
                            }
                        }
                    }
                    Err(failure) => {
                        set_startup_phase(&shared, DesktopStartupPhase::Recovering);
                        let message = recovery_error_message(&failure.error, &failure.presentation);
                        match show_recovery_session(
                            &shared,
                            failure.context,
                            failure.presentation,
                            cx,
                        ) {
                            Ok(session) => set_recovery_feedback(
                                &session,
                                StartupRecoveryFeedback::error(message),
                                cx,
                            ),
                            Err(error) => {
                                record_startup_error(&shared.startup_error, error);
                                cx.quit();
                            }
                        }
                    }
                }
            }
            CoordinatedStartup::Recovery(recovery) => {
                let RecoveryStartup {
                    context,
                    presentation,
                } = *recovery;
                set_startup_phase(&shared, DesktopStartupPhase::Recovering);
                let feedback = presentation.headline_error.clone();
                match show_recovery_session(&shared, context, presentation, cx) {
                    Ok(session) => {
                        if let Some(message) = feedback {
                            set_recovery_feedback(
                                &session,
                                StartupRecoveryFeedback::error(message),
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        record_startup_error(&shared.startup_error, error);
                        cx.quit();
                    }
                }
            }
        }
    });
    tracing::info!(event = "DESKTOP_NATIVE_UI_RETURNED");
    set_startup_phase(&final_shared, DesktopStartupPhase::Closing);
    tracing::info!(
        event = "DESKTOP_STARTUP_FINAL_PHASE",
        phase = ?final_shared.coordinator.borrow().phase()
    );
    finalize_desktop_launch(&final_shared, runtime)?;
    if let Some(error) = take_startup_error(&startup_error) {
        return Err(io::Error::other(error).into());
    }
    Ok(())
}

fn set_startup_phase(shared: &UiShared, phase: DesktopStartupPhase) {
    shared.coordinator.borrow_mut().transition(phase);
}

fn show_recovery_session(
    shared: &UiShared,
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
    cx: &mut App,
) -> Result<Rc<RefCell<RecoverySession>>, String> {
    let session = Rc::new(RefCell::new(RecoverySession {
        shared: shared.clone(),
        context,
        presentation: presentation.clone(),
        window: None,
        generation: 0,
    }));
    let event_session = session.clone();
    let window = open_recovery_window(cx, presentation, move |event, cx| {
        handle_recovery_event(&event_session, event, cx);
    })?;
    session.borrow_mut().window = Some(window);
    Ok(session)
}

fn handle_recovery_event(
    session: &Rc<RefCell<RecoverySession>>,
    event: StartupRecoveryEvent,
    cx: &mut App,
) {
    match event {
        StartupRecoveryEvent::OpenDirectoryRequested => {
            handle_recovery_open_directory(session, cx);
        }
        StartupRecoveryEvent::ActionRequested(RecoveryAction::Exit) => {
            let shared = session.borrow().shared.clone();
            set_startup_phase(&shared, DesktopStartupPhase::Closing);
            cx.quit();
        }
        StartupRecoveryEvent::ActionRequested(RecoveryAction::OpenDataDirectory) => {
            handle_recovery_open_directory(session, cx);
        }
        StartupRecoveryEvent::ActionRequested(RecoveryAction::CopyDiagnostics) => {}
        StartupRecoveryEvent::ActionRequested(action) => {
            let (shared, context, window, generation, reacquire_primary, instance_id) = {
                let mut session = session.borrow_mut();
                let Some(window) = session.window.clone() else {
                    return;
                };
                if window.busy_state(cx) != Some(StartupRecoveryBusyState::Idle) {
                    return;
                }
                session.generation = session.generation.wrapping_add(1);
                let generation = session.generation;
                let shared = session.shared.clone();
                let reacquire_primary = shared.launch_state.borrow().primary.is_none();
                let instance_id = shared.launch_state.borrow().instance_id.clone();
                (
                    shared,
                    session.context.clone(),
                    window,
                    generation,
                    reacquire_primary,
                    instance_id,
                )
            };
            window.set_busy(busy_state_for(action), cx);
            set_startup_phase(&shared, DesktopStartupPhase::Maintaining);
            let runtime = shared.runtime_handle.clone();
            let logging = shared.logging.clone();
            let task_session = session.clone();
            let cleanup_queue = shared.launch_state.borrow().cleanup_tasks.clone();
            let cleanup_deadline = TokioInstant::now() + SHUTDOWN_TIMEOUT;
            let (cleanup_receiver, cleanup_gate_id) = spawn_cleanup_gate(
                &shared.runtime_handle,
                cleanup_queue.clone(),
                cleanup_deadline,
            );
            cx.spawn(async move |cx| {
                let cleanup_failure = match cleanup_receiver.await {
                    Ok(failure) => failure,
                    Err(_) => Some(AppError::infrastructure("The desktop cleanup task returned no result")),
                };
                if let Some(error) = cleanup_failure.as_ref() {
                    cleanup_queue.record_failure(error.clone());
                }
                cleanup_queue.reap(cleanup_gate_id);
                if let Some(error) = cleanup_failure {
                    cx.update(|cx| {
                        if task_session.borrow().generation == generation {
                            let (context, presentation) = {
                                let session = task_session.borrow();
                                (session.context.clone(), session.presentation.clone())
                            };
                            let message = recovery_error_message(&error, &presentation);
                            apply_recovery_failure(
                                &task_session,
                                context,
                                presentation_with_error(&presentation, &error),
                                message,
                                cx,
                            );
                        }
                    });
                    return;
                }
                let task_runtime = runtime.clone();
                let task = runtime.spawn_blocking(move || {
                    perform_recovery_action(
                        task_runtime.clone(),
                        context,
                        action,
                        logging,
                        reacquire_primary,
                        instance_id,
                    )
                });
                let result = task.await;
                cx.update(|cx| {
                    handle_recovery_result(&task_session, generation, result, cx);
                });
            })
            .detach();
        }
    }
}

fn handle_recovery_open_directory(session: &Rc<RefCell<RecoverySession>>, cx: &mut App) {
    let (runtime, root, generation) = {
        let session = session.borrow();
        (
            session.shared.runtime_handle.clone(),
            session.context.root.as_path().to_path_buf(),
            session.generation,
        )
    };
    let task_session = session.clone();
    let task = open_directory_in_background(&runtime, root);
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if task_session.borrow().generation != generation {
                return;
            }
            let feedback = match result {
                Ok(Ok(())) => StartupRecoveryFeedback::info(
                    dustterm_ui::locale::text(
                        "The system file manager was asked to open the data folder.",
                    )
                    .to_string(),
                ),
                Ok(Err(error)) => StartupRecoveryFeedback::error(error.localized()),
                Err(_) => StartupRecoveryFeedback::error(
                    dustterm_ui::locale::text(
                        "The folder-open task stopped unexpectedly. Please retry.",
                    )
                    .to_string(),
                ),
            };
            set_recovery_feedback(&task_session, feedback, cx);
        });
    })
    .detach();
}

fn perform_recovery_action(
    runtime: tokio::runtime::Handle,
    context: StartupContext,
    action: RecoveryAction,
    logging: SharedLogGuard,
    reacquire_primary: bool,
    instance_id: String,
) -> Result<PreparedComposition, Box<RecoveryFailure>> {
    let original_context = context.clone();
    let mut context = context;
    let mut reacquired_primary = None;
    let mut action_instance_id = instance_id.clone();
    let mut switch_instance = false;

    let mutates_original_root = matches!(
        action,
        RecoveryAction::Retry
            | RecoveryAction::ResumeTransaction
            | RecoveryAction::BackupAndInitialize
    );
    if mutates_original_root {
        if action == RecoveryAction::BackupAndInitialize
            && let Err(error) = ensure_no_open_log_guard(&logging)
        {
            return Err(recovery_action_failure(
                &runtime,
                &mut reacquired_primary,
                &original_context,
                None,
                error,
            ));
        }
        if reacquire_primary {
            match acquire_recovery_primary(&runtime, &instance_id) {
                Ok(primary) => reacquired_primary = Some(primary),
                Err(error) => {
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &original_context,
                        None,
                        error,
                    ));
                }
            }
        }
    }

    let (context, report) = match action {
        RecoveryAction::Retry | RecoveryAction::ResumeTransaction => {
            let inspection = match context.migration.inspect() {
                Ok(inspection) => inspection,
                Err(error) => {
                    context.recovery_state.read_only_failure = true;
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &context,
                        None,
                        error,
                    ));
                }
            };
            context.recovery_state.read_only_failure = false;
            context.recovery_state.observe_inspection(&inspection);
            if inspection.is_blocked() && !inspection.recovery_pending {
                return Err(recovery_action_failure(
                    &runtime,
                    &mut reacquired_primary,
                    &context,
                    Some(inspection),
                    AppError::conflict("The data migration precheck found blockers"),
                ));
            }
            context.recovery_state.mutation_attempted = true;
            let report = match bootstrap::run_startup_migration(&context.migration) {
                Ok(report) => report,
                Err(failure) => {
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &context,
                        failure.inspection,
                        failure.error,
                    ));
                }
            };
            (context.clone(), report)
        }
        RecoveryAction::OpenIsolatedWorkspace => {
            let isolated = match context.migration.create_isolated_workspace() {
                Ok(report) => report,
                Err(error) => {
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &original_context,
                        original_context.migration.inspect().ok(),
                        error,
                    ));
                }
            };
            let new_instance_id = match single_instance_id(&isolated.isolated_root) {
                Ok(instance_id) => instance_id,
                Err(error) => {
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &original_context,
                        None,
                        AppError::infrastructure_with_source("The single-instance identity of the isolated workspace could not be calculated", error),
                    ));
                }
            };
            match acquire_recovery_primary(&runtime, &new_instance_id) {
                Ok(primary) => reacquired_primary = Some(primary),
                Err(error) => {
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &original_context,
                        None,
                        error,
                    ));
                }
            }
            action_instance_id = new_instance_id;
            switch_instance = true;
            let prepared_migration =
                match bootstrap::prepare_migration_service(&isolated.isolated_root, None) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        return Err(recovery_action_failure(
                            &runtime,
                            &mut reacquired_primary,
                            &original_context,
                            None,
                            error,
                        ));
                    }
                };
            let next_context = StartupContext::new(
                ConfigRoot::from_path(isolated.isolated_root.clone()),
                prepared_migration.service,
                None,
            );
            (next_context, isolated.migration_report)
        }
        RecoveryAction::BackupAndInitialize => {
            context.recovery_state.backup_attempted = true;
            let backup = match context.migration.backup_and_initialize() {
                Ok(report) => report,
                Err(error) => {
                    return Err(recovery_action_failure(
                        &runtime,
                        &mut reacquired_primary,
                        &context,
                        context.migration.inspect().ok(),
                        error,
                    ));
                }
            };
            let migration = bootstrap::migration_service(
                context.root.as_path(),
                context.legacy_window_state.as_deref(),
            );
            let mut next_context = StartupContext::new(
                context.root.clone(),
                migration,
                context.legacy_window_state.clone(),
            );
            next_context.recovery_state = context.recovery_state.clone();
            next_context.recovery_state.previous_root_backup_name =
                Some(backup.backup_directory_name.clone());
            next_context.recovery_state.mutation_attempted = true;
            next_context.recovery_state.backup_attempted = false;
            (next_context, backup.migration_report)
        }
        RecoveryAction::OpenDataDirectory
        | RecoveryAction::CopyDiagnostics
        | RecoveryAction::Exit => {
            return Err(recovery_action_failure(
                &runtime,
                &mut reacquired_primary,
                &context,
                None,
                AppError::invalid("This recovery action does not need a background migration"),
            ));
        }
    };

    let mut prepared = match runtime.block_on(prepare_composition(
        runtime.clone(),
        context.clone(),
        report,
        action_instance_id,
    )) {
        Ok(prepared) => prepared,
        Err(failure) => {
            if switch_instance {
                return Err(recovery_action_failure(
                    &runtime,
                    &mut reacquired_primary,
                    &original_context,
                    original_context.migration.inspect().ok(),
                    failure.error,
                ));
            }
            return Err(Box::new(RecoveryFailure {
                context: failure.context,
                presentation: failure.presentation,
                error: failure.error,
                pending_primary_cleanup: reacquired_primary.take(),
            }));
        }
    };
    prepared.reacquired_primary = reacquired_primary;
    Ok(prepared)
}

fn ensure_no_open_log_guard(logging: &SharedLogGuard) -> AppResult<()> {
    let guard = logging
        .lock()
        .map_err(|_| AppError::infrastructure("The desktop log state is unavailable"))?;
    if guard.is_some() {
        return Err(AppError::conflict(
            "The old workbench log still holds the data root; finish the cleanup and try again",
        ));
    }
    Ok(())
}

fn acquire_recovery_primary(
    runtime: &tokio::runtime::Handle,
    instance_id: &str,
) -> AppResult<PrimaryInstance<String>> {
    match acquire_single_instance_on_handle(runtime, instance_id) {
        Ok(SingleApplication::PrimaryInstance(primary)) => Ok(primary),
        Ok(SingleApplication::SecondaryInstance(_)) => Err(AppError::conflict(
            "Another Dustterm instance is using this data folder; switch to that instance first",
        )),
        Err(error) => Err(AppError::infrastructure_with_source(
            "Could not restore the single-instance listener",
            error,
        )),
    }
}

fn recovery_action_failure(
    _runtime: &tokio::runtime::Handle,
    primary: &mut Option<PrimaryInstance<String>>,
    context: &StartupContext,
    inspection: Option<DataMigrationInspection>,
    error: AppError,
) -> Box<RecoveryFailure> {
    let mut context = context.clone();
    context
        .recovery_state
        .observe_error(inspection.as_ref(), &error);
    let presentation = presentation_for_context(&context, inspection, error.clone());
    Box::new(RecoveryFailure {
        context,
        presentation,
        error,
        pending_primary_cleanup: primary.take(),
    })
}

fn track_recovery_failure_primary(shared: &UiShared, failure: &mut RecoveryFailure) {
    if let Some(primary) = failure.pending_primary_cleanup.take() {
        track_primary_cleanup(shared, primary, "Shutting down the restored primary listener failed");
    }
}

fn spawn_primary_cleanup(
    runtime: &tokio::runtime::Handle,
    primary: PrimaryInstance<String>,
    context: &'static str,
) -> CleanupTask {
    let deadline = TokioInstant::now() + SHUTDOWN_TIMEOUT;
    let worker_runtime = runtime.clone();
    runtime.spawn_blocking(move || {
        let result = worker_runtime
            .block_on(primary.shutdown_handle().shutdown_until(deadline))
            .map_err(|error| AppError::infrastructure_with_source(context, error));
        if let Err(error) = &result {
            tracing::warn!(event = "PRIMARY_INSTANCE_CLEANUP_FAILED", error = %error);
        }
        result
    })
}

fn track_primary_cleanup(
    shared: &UiShared,
    primary: PrimaryInstance<String>,
    context: &'static str,
) {
    let task = spawn_primary_cleanup(&shared.runtime_handle, primary, context);
    shared.launch_state.borrow_mut().cleanup_tasks.push(task);
}

fn commit_workbench_instance(shared: &UiShared, instance_id: &str, switch_instance: bool) {
    if !switch_instance {
        return;
    }
    let previous = {
        let mut state = shared.launch_state.borrow_mut();
        state.instance_id = instance_id.to_owned();
        state.primary.take()
    };
    let Some(primary) = previous else {
        return;
    };
    track_primary_cleanup(shared, primary, "Shutting down the old single-instance listener failed");
}

fn handle_recovery_result(
    session: &Rc<RefCell<RecoverySession>>,
    generation: u64,
    result: Result<Result<PreparedComposition, Box<RecoveryFailure>>, tokio::task::JoinError>,
    cx: &mut App,
) {
    if session.borrow().generation != generation {
        let shared = session.borrow().shared.clone();
        match result {
            Ok(Ok(prepared)) => {
                let task = spawn_prepared_cleanup(prepared, &shared);
                shared.launch_state.borrow_mut().cleanup_tasks.push(task);
            }
            Ok(Err(mut failure)) => track_recovery_failure_primary(&shared, &mut failure),
            Err(_) => {}
        }
        return;
    }
    match result {
        Err(_) => {
            let (context, presentation) = {
                let session = session.borrow();
                (session.context.clone(), session.presentation.clone())
            };
            let error = AppError::infrastructure("The recovery background task ended unexpectedly");
            let message = recovery_error_message(&error, &presentation);
            apply_recovery_failure(
                session,
                context,
                presentation_with_error(&presentation, &error),
                message,
                cx,
            );
        }
        Ok(Err(failure)) => {
            let mut failure = *failure;
            let shared = session.borrow().shared.clone();
            track_recovery_failure_primary(&shared, &mut failure);
            let message = recovery_error_message(&failure.error, &failure.presentation);
            apply_recovery_failure(session, failure.context, failure.presentation, message, cx);
        }
        Ok(Ok(prepared)) => {
            let shared = session.borrow().shared.clone();
            let (previous_context, previous_presentation, switching_instance) = {
                let session = session.borrow();
                let switching_instance =
                    prepared.instance_id != session.shared.launch_state.borrow().instance_id;
                (
                    session.context.clone(),
                    session.presentation.clone(),
                    switching_instance,
                )
            };
            session.borrow_mut().context = prepared.context.clone();
            set_startup_phase(&shared, DesktopStartupPhase::Composing);
            match launch_workbench(prepared, &shared) {
                Err(failure) => {
                    if switching_instance {
                        let message =
                            recovery_error_message(&failure.error, &previous_presentation);
                        apply_recovery_failure(
                            session,
                            previous_context,
                            presentation_with_error(&previous_presentation, &failure.error),
                            message,
                            cx,
                        );
                    } else {
                        let message = recovery_error_message(&failure.error, &failure.presentation);
                        apply_recovery_failure(
                            session,
                            failure.context,
                            failure.presentation,
                            message,
                            cx,
                        );
                    }
                }
                Ok(launch) => {
                    let switch_instance = launch.switch_instance;
                    let context = launch.context.clone();
                    let presentation = launch.presentation.clone();
                    set_startup_phase(&shared, DesktopStartupPhase::Composing);
                    match open_workbench(launch, &shared, cx) {
                        Ok(pending) => {
                            complete_workbench_open(pending, &shared, Some(session.clone()), cx);
                        }
                        Err(open_error) => {
                            set_startup_phase(&shared, DesktopStartupPhase::Recovering);
                            track_host_cleanup(&shared);
                            let error = AppError::infrastructure("Could not open the workbench window");
                            if switch_instance {
                                let message = open_error
                                    .localized_with(previous_presentation.preferred_language);
                                apply_recovery_failure(
                                    session,
                                    previous_context,
                                    presentation_with_error(&previous_presentation, &error),
                                    message,
                                    cx,
                                );
                            } else {
                                let message =
                                    open_error.localized_with(presentation.preferred_language);
                                apply_recovery_failure(
                                    session,
                                    context,
                                    presentation_with_error(&presentation, &error),
                                    message,
                                    cx,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn recovery_error_message(error: &AppError, presentation: &StartupRecoveryPresentation) -> String {
    localized_app_error(error, presentation.preferred_language)
}

fn apply_recovery_failure(
    session: &Rc<RefCell<RecoverySession>>,
    context: StartupContext,
    presentation: StartupRecoveryPresentation,
    message: String,
    cx: &mut App,
) {
    let (shared, window) = {
        let mut session = session.borrow_mut();
        session.context = context;
        session.presentation = presentation.clone();
        (session.shared.clone(), session.window.clone())
    };
    set_startup_phase(&shared, DesktopStartupPhase::Recovering);
    if let Some(window) = window {
        window.set_busy(StartupRecoveryBusyState::Idle, cx);
        window.update_presentation(presentation, cx);
        window.set_feedback(Some(StartupRecoveryFeedback::error(message)), cx);
    }
}

fn set_recovery_feedback(
    session: &Rc<RefCell<RecoverySession>>,
    feedback: StartupRecoveryFeedback,
    cx: &mut App,
) {
    let window = session.borrow().window.clone();
    if let Some(window) = window {
        window.set_feedback(Some(feedback), cx);
    }
}

fn shared_cleanup_deadline(shared: &UiShared) -> TokioInstant {
    let mut state = shared.launch_state.borrow_mut();
    *state
        .cleanup_deadline
        .get_or_insert_with(|| TokioInstant::now() + SHUTDOWN_TIMEOUT)
}

#[derive(Clone, Default)]
struct CleanupTaskQueue {
    tasks: Arc<Mutex<Vec<CleanupTask>>>,
    failures: Arc<Mutex<Vec<AppError>>>,
}

impl CleanupTaskQueue {
    fn push(&self, task: CleanupTask) {
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(task);
    }

    fn take(&self, exclude: Option<tokio::task::Id>) -> Vec<CleanupTask> {
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(exclude) = exclude else {
            return std::mem::take(&mut *tasks);
        };
        let mut taken = Vec::new();
        let mut index = 0;
        while index < tasks.len() {
            if tasks[index].id() == exclude {
                index += 1;
            } else {
                taken.push(tasks.remove(index));
            }
        }
        taken
    }

    fn requeue(&self, tasks: Vec<CleanupTask>) {
        if tasks.is_empty() {
            return;
        }
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(tasks);
    }

    fn record_failure(&self, error: AppError) {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if failures.is_empty() {
            failures.push(error);
        }
    }

    fn take_failures(&self) -> Vec<AppError> {
        std::mem::take(
            &mut *self
                .failures
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn reap(&self, gate_id: tokio::task::Id) {
        self.tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|task| task.id() != gate_id);
    }
}

struct CleanupJoinOutcome {
    tasks: Vec<CleanupTask>,
    failure: Option<AppError>,
}

async fn join_cleanup_tasks_inner(
    tasks: &mut Vec<CleanupTask>,
    deadline: TokioInstant,
) -> Option<AppError> {
    let mut failure = None;
    let mut index = 0;
    while index < tasks.len() {
        match tokio::time::timeout_at(deadline, &mut tasks[index]).await {
            Ok(Ok(Ok(()))) => {
                tasks.remove(index);
            }
            Ok(Ok(Err(error))) => {
                tasks.remove(index);
                if failure.is_none() {
                    failure = Some(error);
                }
            }
            Ok(Err(error)) => {
                tasks.remove(index);
                if failure.is_none() {
                    failure = Some(AppError::infrastructure_with_source(
                        "The desktop background cleanup task failed",
                        error,
                    ));
                }
            }
            Err(_) => {
                if failure.is_none() {
                    failure = Some(AppError::timeout("Desktop background cleanup task"));
                }
                index += 1;
            }
        }
    }
    failure
}

async fn join_cleanup_queue(
    queue: &CleanupTaskQueue,
    mut tasks: Vec<CleanupTask>,
    own_gate: Option<tokio::task::Id>,
    deadline: TokioInstant,
) -> CleanupJoinOutcome {
    let mut failure = None;
    loop {
        tasks.extend(queue.take(own_gate));
        if tasks.is_empty() {
            break;
        }
        let next_failure = join_cleanup_tasks_inner(&mut tasks, deadline).await;
        if failure.is_none() {
            failure = next_failure;
        }
        if !tasks.is_empty() {
            break;
        }
    }
    CleanupJoinOutcome { tasks, failure }
}

fn join_cleanup_tasks(
    runtime: &tokio::runtime::Handle,
    queue: CleanupTaskQueue,
    tasks: Vec<CleanupTask>,
    own_gate: Option<tokio::task::Id>,
    deadline: TokioInstant,
) -> tokio::task::JoinHandle<CleanupJoinOutcome> {
    runtime.spawn(async move { join_cleanup_queue(&queue, tasks, own_gate, deadline).await })
}

fn spawn_cleanup_gate(
    runtime: &tokio::runtime::Handle,
    queue: CleanupTaskQueue,
    deadline: TokioInstant,
) -> (oneshot::Receiver<Option<AppError>>, tokio::task::Id) {
    let tasks = queue.take(None);
    let (sender, receiver) = oneshot::channel();
    let gate_queue = queue.clone();
    let gate = runtime.spawn(async move {
        let own_gate = tokio::task::id();
        let outcome = join_cleanup_queue(&gate_queue, tasks, Some(own_gate), deadline).await;
        gate_queue.requeue(outcome.tasks);
        let failure = outcome.failure;
        let result = match failure.clone() {
            Some(error) => Err(error),
            None => Ok(()),
        };
        let _ = sender.send(failure);
        result
    });
    let gate_id = gate.id();
    queue.push(gate);
    (receiver, gate_id)
}

fn finalize_desktop_launch(shared: &UiShared, runtime: &ApplicationRuntime) -> AppResult<()> {
    let deadline = shared_cleanup_deadline(shared);
    let queue = shared.launch_state.borrow().cleanup_tasks.clone();
    let (host, primary) = {
        let mut state = shared.launch_state.borrow_mut();
        state.activation_target = None;
        (state.host.take(), state.primary.take())
    };
    let tasks = queue.take(None);
    let cleanup_runtime = runtime.handle();
    let failure = runtime.block_on(async move {
        let mut failure = None;
        if let Some(mut host) = host {
            tracing::info!(event = "DESKTOP_HOST_FINALIZE_BEGIN");
            if let Err(error) = host.finalize(deadline).await {
                failure = Some(error);
            }
            tracing::info!(event = "DESKTOP_HOST_FINALIZE_COMPLETE");
        } else if let Some(primary) = primary
            && let Err(error) = primary.shutdown_handle().shutdown_until(deadline).await
        {
            failure = Some(AppError::infrastructure_with_source(
                "Shutting down the recovery window's single-instance listener failed",
                error,
            ));
        }
        match join_cleanup_tasks(&cleanup_runtime, queue.clone(), tasks, None, deadline).await {
            Ok(outcome) => {
                queue.requeue(outcome.tasks);
                if failure.is_none() {
                    failure = outcome.failure;
                }
            }
            Err(error) => {
                if failure.is_none() {
                    failure = Some(AppError::infrastructure_with_source(
                        "Waiting for the desktop cleanup task failed",
                        error,
                    ));
                }
            }
        }
        if failure.is_none() {
            failure = queue.take_failures().into_iter().next();
        }
        failure
    });
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn spawn_host_cleanup(shared: &UiShared) -> tokio::task::JoinHandle<AppResult<()>> {
    shared.launch_state.borrow_mut().activation_target = None;
    let host = shared.launch_state.borrow_mut().host.take();
    let runtime = shared.runtime_handle.clone();
    let Some(mut host) = host else {
        return runtime.spawn_blocking(|| Ok(()));
    };
    let deadline = shared_cleanup_deadline(shared);
    let block_on_runtime = runtime.clone();
    runtime.spawn_blocking(move || {
        let result = block_on_runtime.block_on(host.finalize(deadline));
        if let Err(error) = &result {
            tracing::error!(
                event = "DESKTOP_HOST_CLEANUP_FAILED",
                code = error.public_code().as_str()
            );
        }
        result
    })
}

fn track_host_cleanup(shared: &UiShared) {
    let task = spawn_host_cleanup(shared);
    shared.launch_state.borrow_mut().cleanup_tasks.push(task);
}

fn open_workbench(
    launch: WorkbenchLaunch,
    shared: &UiShared,
    cx: &mut App,
) -> Result<PendingWorkbenchOpen, RecoveryOpenError> {
    let WorkbenchLaunch {
        context,
        instance_id,
        switch_instance,
        report,
        services,
        host_sender,
        runtime_handle,
        window_state_repository,
        window_state_load,
        presentation,
    } = launch;
    let startup_error = shared.startup_error.clone();
    let _ = &startup_error;
    #[cfg(target_os = "macos")]
    let reopen_window_handle = shared.reopen_window_handle.clone();

    let window_title = "Dustterm";
    let desktop_windows = Rc::new(RefCell::new(DesktopWindows {
        coordinator: Rc::new(RefCell::new(WindowCoordinator::default())),
        primary: None,
        secondary: BTreeMap::new(),
        pending_quit: None,
    }));
    let window_options = WindowOptions {
        window_background: WindowBackgroundAppearance::Opaque,
        window_bounds: restored_window_bounds(&window_state_load, cx)
            .or_else(|| first_run_window_bounds(cx)),
        titlebar: Some(dustterm_title_bar_options(window_title)),
        // The name of the .desktop file: the desktop takes the icon from there.
        #[cfg(target_os = "linux")]
        app_id: Some("dustterm".to_owned()),
        #[cfg(target_os = "linux")]
        window_decorations: Some(WindowDecorations::Client),
        ..TitleBar::window_options()
    };
    let pending_context = context.clone();
    let pending_presentation = presentation.clone();
    let opened = crate::open_window(window_options, cx, |window, cx| {
        let root = cx.new(|cx| RootView::new(services.clone(), window, cx));
        root.update(cx, |root, _| {
            root.set_window_coordinator(desktop_windows.borrow().coordinator.clone())
        });
        desktop_windows.borrow_mut().primary = Some((root.downgrade(), window.window_handle()));
        #[cfg(target_os = "macos")]
        {
            *reopen_window_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(window.window_handle());

            install_macos_menus(desktop_windows.clone(), root.clone(), cx);
        }
        let window_state_binding = root.update(cx, |root_view, root_cx| {
            WindowStateBinding::install(
                root_view,
                window,
                services.executor.clone(),
                window_state_repository.clone(),
                window_state_load.clone(),
                services.notifications.clone(),
                root_cx,
            )
        });
        let window_state_handle = window_state_binding.handle();
        cx.set_global(window_state_binding);
        register_workbench_activation_target(shared, &root, window.window_handle(), cx);
        let completion_signal = host_sender.clone();
        let routing_windows = desktop_windows.clone();
        let routing_services = services.clone();
        let primary_handle = window.window_handle();
        let completion_subscription = cx.subscribe(&root, move |root_entity, event, app| {
            let event = event.clone();
            match &event {
                RootViewEvent::OpenNewWindow => {
                    open_secondary_window(
                        routing_windows.clone(),
                        routing_services.clone(),
                        root_entity.clone(),
                        primary_handle,
                        None,
                        app,
                    );
                    return;
                }
                RootViewEvent::DetachTabToNewWindow(transfer) => {
                    open_secondary_window(
                        routing_windows.clone(),
                        routing_services.clone(),
                        root_entity.clone(),
                        primary_handle,
                        Some(transfer.clone()),
                        app,
                    );
                    return;
                }
                RootViewEvent::PreferencesCommitted => {
                    broadcast_peer_window_sync(&routing_windows, primary_handle, true, app);
                    return;
                }
                RootViewEvent::HostDirectoryCommitted => {
                    broadcast_peer_window_sync(&routing_windows, primary_handle, false, app);
                    return;
                }
                RootViewEvent::CoordinateGlobalQuit { intent } => {
                    begin_global_window_close(routing_windows.clone(), intent.clone(), app);
                    return;
                }
                RootViewEvent::QuitReady { .. } => {}
                _ => {
                    tracing::warn!(event = "PRIMARY_UNEXPECTED_WINDOW_EVENT");
                    return;
                }
            }
            let Some((command, deadline)) = try_host_command_from_root_event(&event) else {
                return;
            };
            let root_entity = root_entity.clone();
            let request_sender = completion_signal.clone();
            let flush_handle = window_state_handle.clone();
            root_entity.update(app, |root, cx| flush_handle.capture_navigation(root, cx));
            let flush_receipt = spawn_window_state_flush(
                runtime_handle.clone(),
                async move { flush_handle.flush().await },
                deadline,
            );
            app.spawn(async move |app| {
                let failure_message = match flush_receipt.await {
                    Ok(message) => message,
                    Err(_) => Some(
                        "The task saving the window state before closing ended unexpectedly; closing continues with the previous state.".to_owned(),
                    ),
                };
                if let Some(message) = failure_message {
                    app.update(|app| {
                        root_entity.update(app, |root, cx| {
                            root.report_host_status(message, cx);
                        });
                    });
                }
                let response = request_sender.submit(command).await;
                if response.is_ok() {
                    tracing::info!(event = "DESKTOP_HOST_RESPONSE_RECEIVED");
                }
                app.update(|app| {
                    apply_host_response(root_entity, event, response, app);
                });
            })
            .detach();
        });
        completion_subscription.detach();
        let tray_owner_installed =
            match platform_lifecycle::install(cx, root.clone(), window.window_handle()) {
                Ok(receipt) => {
                    let event = match receipt.availability {
                        dustterm_application::platform::PlatformAvailability::Available => {
                            "NATIVE_TRAY_SETUP_FINISHED"
                        }
                        dustterm_application::platform::PlatformAvailability::Conditional {
                            ..
                        } => "NATIVE_TRAY_CONDITIONAL",
                        dustterm_application::platform::PlatformAvailability::Unsupported {
                            ..
                        } => "NATIVE_TRAY_UNSUPPORTED",
                    };
                    tracing::info!(event = event);
                    receipt.owner_installed
                }
                Err(error) => {
                    if let Some(raw_os_error) = source_raw_os_error(&error) {
                        tracing::warn!(
                            event = "NATIVE_TRAY_INSTALL_FAILED",
                            code = error.public_code().as_str(),
                            raw_os_error,
                        );
                    } else {
                        tracing::warn!(
                            event = "NATIVE_TRAY_INSTALL_FAILED",
                            code = error.public_code().as_str(),
                        );
                    }
                    false
                }
            };
        root.update(cx, |root_view, root_cx| {
            root_view.set_tray_owner_installed(tray_owner_installed, root_cx);
        });
        root
    });
    let (window, _) = match opened {
        Ok(opened) => opened,
        Err(_) => {
            return Err(RecoveryOpenError::from_message(
                "Could not open the main Dustterm window; try again.".to_owned(),
            ));
        }
    };
    let log_state = shared.logging.clone();
    let root = pending_context.root.clone();
    let logging_task = shared.runtime_handle.spawn_blocking(move || {
        let tracing_ready = initialize_logging_once(root.as_path(), &log_state);
        logging::report_migration(&report, tracing_ready);
    });
    Ok(PendingWorkbenchOpen {
        _window: window,
        context: pending_context,
        presentation: pending_presentation,
        instance_id,
        switch_instance,
        logging_task,
    })
}

fn complete_workbench_open(
    pending: PendingWorkbenchOpen,
    shared: &UiShared,
    recovery: Option<Rc<RefCell<RecoverySession>>>,
    cx: &mut App,
) {
    let shared = shared.clone();
    cx.spawn(async move |cx| {
        let PendingWorkbenchOpen {
            _window,
            context,
            presentation,
            instance_id,
            switch_instance,
            logging_task,
        } = pending;
        let logging_result = logging_task.await;
        cx.update(|cx| {
            if logging_result.is_err() {
                eprintln!("The Dustterm startup log task ended unexpectedly; the workbench keeps running.");
            }
            commit_workbench_instance(&shared, &instance_id, switch_instance);
            if let Some(session) = recovery {
                session.borrow_mut().context = context;
                session.borrow_mut().presentation = presentation;
                let window = session.borrow_mut().window.take();
                if let Some(window) = window {
                    window.close(cx);
                }
            }
            set_startup_phase(&shared, DesktopStartupPhase::Running);
        });
    })
    .detach();
}

fn try_host_command_from_root_event(event: &RootViewEvent) -> Option<(HostCommand, TokioInstant)> {
    let RootViewEvent::QuitReady { intent, deadline } = event else {
        return None;
    };
    let deadline = TokioInstant::from_std(*deadline);
    let command = HostCommand::Quit {
        intent: intent.clone(),
        deadline,
    };
    Some((command, deadline))
}

fn spawn_window_state_flush<Flush>(
    runtime: tokio::runtime::Handle,
    flush: Flush,
    host_deadline: TokioInstant,
) -> oneshot::Receiver<Option<String>>
where
    Flush: Future<Output = dustterm_application::AppResult<()>> + Send + 'static,
{
    let (sender, receiver) = oneshot::channel();
    runtime.spawn(async move {
        let flush_deadline = host_deadline.min(TokioInstant::now() + WINDOW_STATE_FLUSH_TIMEOUT);
        let failure_message = match tokio::time::timeout_at(flush_deadline, flush).await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.public_message().to_owned()),
            Err(_) => Some("Saving the window position before closing timed out; closing continues with the previous state.".to_owned()),
        };
        let _ = sender.send(failure_message);
    });
    receiver
}

fn show_and_activate_window(window: &gpui_kit::Window, app: &App) -> bool {
    if window.supports_visibility_control() && window.set_window_visibility(true).is_err() {
        return false;
    }
    window.activate_window();
    app.activate(true);
    true
}

#[cfg(target_os = "macos")]
fn install_macos_menus(
    desktop_windows: Rc<RefCell<DesktopWindows>>,
    primary_root: gpui_kit::Entity<RootView>,
    cx: &mut App,
) {
    let quit_root = primary_root.clone();
    cx.on_action(move |_: &MacApplicationQuit, app| {
        quit_root.update(app, |root, cx| {
            root.request_quit(QuitIntent::Exit, cx);
        });
    });

    let settings_windows = desktop_windows.clone();
    cx.on_action(move |_: &MacOpenSettings, app| {
        let target = {
            let state = settings_windows.borrow();
            let active = app.active_window();
            active
                .and_then(|active_handle| {
                    if state
                        .primary
                        .as_ref()
                        .is_some_and(|(_, handle)| *handle == active_handle)
                    {
                        return state.primary.clone();
                    }
                    state
                        .secondary
                        .values()
                        .find(|(_, handle)| *handle == active_handle)
                        .cloned()
                })
                .or_else(|| state.primary.clone())
        };
        if let Some((root, handle)) = target
            && let Some(root) = root.upgrade()
        {
            app.spawn(async move |cx| {
                let _ = handle.update(cx, |_, window, app| {
                    let _ = show_and_activate_window(window, app);
                    root.update(app, |root, cx| {
                        root.open_preferences_tab(window, cx);
                    });
                });
            })
            .detach();
        }
    });

    cx.on_action(|_: &MacHide, app| app.hide());
    cx.on_action(|_: &MacHideOthers, app| app.hide_other_apps());
    cx.on_action(|_: &MacShowAll, app| app.unhide_other_apps());
    cx.on_action(|_: &MacMinimizeWindow, app| {
        if let Some(handle) = app.active_window() {
            app.spawn(async move |cx| {
                let _ = handle.update(cx, |_, window, _| window.minimize_window());
            })
            .detach();
        }
    });
    cx.on_action(|_: &MacZoomWindow, app| {
        if let Some(handle) = app.active_window() {
            app.spawn(async move |cx| {
                let _ = handle.update(cx, |_, window, _| window.zoom_window());
            })
            .detach();
        }
    });
    cx.on_action(|_: &MacToggleFullScreen, app| {
        if let Some(handle) = app.active_window() {
            app.spawn(async move |cx| {
                let _ = handle.update(cx, |_, window, _| window.toggle_fullscreen());
            })
            .detach();
        }
    });

    cx.bind_keys([
        KeyBinding::new("cmd-h", MacHide, None),
        KeyBinding::new("cmd-alt-h", MacHideOthers, None),
        KeyBinding::new("cmd-m", MacMinimizeWindow, None),
        KeyBinding::new("ctrl-cmd-f", MacToggleFullScreen, None),
    ]);

    let applied_menu_bindings: Rc<RefCell<(Option<String>, Option<String>)>> =
        Rc::new(RefCell::new((None, None)));
    let fallback_predicate = KeyBindingContextPredicate::parse("!DusttermApp")
        .ok()
        .map(Rc::new);
    let sync_menu_bindings = {
        let applied_menu_bindings = applied_menu_bindings.clone();
        move |desired: (Option<String>, Option<String>), app: &mut App| {
            let mut applied = applied_menu_bindings.borrow_mut();
            if *applied == desired {
                return;
            }
            let (old_settings, old_quit) = applied.clone();
            let (new_settings, new_quit) = desired.clone();
            let mut updates = Vec::new();
            if let Some(old_key) = old_settings
                && let Ok(binding) = KeyBinding::load(
                    &old_key,
                    Box::new(NoAction),
                    fallback_predicate.clone(),
                    false,
                    None,
                    app,
                )
            {
                updates.push(binding);
            }
            if let Some(old_key) = old_quit
                && let Ok(binding) = KeyBinding::load(
                    &old_key,
                    Box::new(NoAction),
                    fallback_predicate.clone(),
                    false,
                    None,
                    app,
                )
            {
                updates.push(binding);
            }
            if let Some(new_key) = new_settings
                && let Ok(binding) = KeyBinding::load(
                    &new_key,
                    Box::new(MacOpenSettings),
                    fallback_predicate.clone(),
                    false,
                    None,
                    app,
                )
            {
                updates.push(binding);
            }
            if let Some(new_key) = new_quit
                && let Ok(binding) = KeyBinding::load(
                    &new_key,
                    Box::new(MacApplicationQuit),
                    fallback_predicate.clone(),
                    false,
                    None,
                    app,
                )
            {
                updates.push(binding);
            }
            if !updates.is_empty() {
                app.bind_keys(updates);
            }
            *applied = desired;
            app.set_menus(build_macos_menus());
        }
    };

    cx.set_menus(build_macos_menus());
    let initial = primary_root.read(cx).macos_menu_keybindings();
    sync_menu_bindings(initial, cx);

    cx.observe(&primary_root, move |root, app| {
        let desired = root.read(app).macos_menu_keybindings();
        sync_menu_bindings(desired, app);
    })
    .detach();
}

#[cfg(target_os = "macos")]
fn build_macos_menus() -> [Menu; 3] {
    [
        Menu::new("Dustterm").items([
            MenuItem::action("Settings…", MacOpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Dustterm", MacHide),
            MenuItem::action("Hide Others", MacHideOthers),
            MenuItem::action("Show All", MacShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Dustterm", MacApplicationQuit),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", gpui_kit::component::input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", gpui_kit::component::input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", gpui_kit::component::input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", gpui_kit::component::input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", gpui_kit::component::input::Paste, OsAction::Paste),
            MenuItem::os_action(
                "Select All",
                gpui_kit::component::input::SelectAll,
                OsAction::SelectAll,
            ),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", MacMinimizeWindow),
            MenuItem::action("Zoom", MacZoomWindow),
        ]),
    ]
}

fn register_workbench_activation_target(
    shared: &UiShared,
    root: &gpui_kit::Entity<RootView>,
    window: gpui_kit::AnyWindowHandle,
    cx: &mut App,
) {
    let (pending, sender) = {
        let mut state = shared.launch_state.borrow_mut();
        state.activation_target = Some((root.clone(), window));
        (
            std::mem::take(&mut state.pending_activations),
            state.activation_sender.clone(),
        )
    };
    for request in pending {
        if let Err(error) = sender.try_submit(request) {
            tracing::warn!(
                event = "ACTIVATION_REPLAY_REJECTED",
                code = error.public_code().as_str()
            );
        }
    }
    install_activation_listener(shared.launch_state.clone(), cx);
}

fn install_activation_listener(launch_state: SharedLaunchState, cx: &mut App) {
    let receiver = {
        let mut state = launch_state.borrow_mut();
        if state.activation_listener_started {
            return;
        }
        state.activation_listener_started = true;
        state.activation_receiver.take()
    };
    let Some(mut receiver) = receiver else {
        launch_state.borrow_mut().activation_listener_started = false;
        tracing::warn!(event = "ACTIVATION_LISTENER_RECEIVER_UNAVAILABLE");
        return;
    };
    cx.spawn(async move |cx| {
        while let Some(request) = receiver.recv().await {
            let target = launch_state.borrow().activation_target.clone();
            let Some((_, window)) = target else {
                let mut state = launch_state.borrow_mut();
                if state.pending_activations.len() < PENDING_ACTIVATION_CAPACITY {
                    state.pending_activations.push(request);
                } else {
                    tracing::warn!(event = "ACTIVATION_PENDING_QUEUE_FULL");
                }
                continue;
            };
            match window.update(cx, |_, window, app| show_and_activate_window(window, app)) {
                Ok(true) => {}
                Ok(false) | Err(_) => {
                    tracing::warn!(event = "SINGLE_INSTANCE_ACTIVATION_FAILED");
                }
            }
        }
    })
    .detach();
}

fn apply_host_response(
    root_entity: gpui_kit::Entity<RootView>,
    event: RootViewEvent,
    response: dustterm_application::AppResult<HostResponse>,
    app: &mut App,
) {
    match response {
        Ok(HostResponse::Quit { intent, result }) => match result {
            Ok(()) => {
                tracing::info!(event = "DESKTOP_NATIVE_QUIT_BEGIN");
                app.quit();
                tracing::info!(event = "DESKTOP_NATIVE_QUIT_REQUEST_QUEUED");
            }
            Err(message) => {
                root_entity.update(app, |root, cx| {
                    root.report_quit_failure(intent, message, cx);
                });
            }
        },
        Ok(HostResponse::Finalized(_)) => {
            let _ = event;
        }
        Err(error) => {
            let message = error.public_message().to_owned();
            root_entity.update(app, |root, cx| match event {
                RootViewEvent::QuitReady { intent, .. } => {
                    root.report_quit_failure(intent, message, cx)
                }
                _ => tracing::error!(event = "UNEXPECTED_HOST_RESPONSE_EVENT"),
            });
        }
    }
}

fn record_startup_error(error: &StartupError, message: String) {
    if let Ok(mut error) = error.lock() {
        *error = Some(message);
    }
}

fn take_startup_error(error: &StartupError) -> Option<String> {
    match error.lock() {
        Ok(mut error) => error.take(),
        Err(_) => Some("The desktop startup diagnostics are unavailable".to_owned()),
    }
}

#[cfg(test)]
#[path = "../tests/support/instance_identity_unit.rs"]
mod tests;
