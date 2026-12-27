//! Watches the configuration files and asks for a new scan.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dustterm_application::{AppError, AppResult};
use notify::event::{AccessKind, AccessMode};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::configuration::ConfigurationStore;

const EVENT_QUEUE_CAPACITY: usize = 256;
const DEBOUNCE_WINDOW: Duration = Duration::from_millis(120);
const MAX_REPORTED_PATHS: usize = 128;

enum WatchInput {
    Paths(Vec<PathBuf>),
    Rescan,
}

pub struct ConfigurationChangeWatcher {
    stop: Arc<AtomicBool>,
    watcher: Option<RecommendedWatcher>,
    worker: Option<JoinHandle<()>>,
}

impl ConfigurationChangeWatcher {
    pub fn start(configuration: ConfigurationStore) -> AppResult<Self> {
        let root = configuration.root().to_path_buf();
        let canonical_root = root.canonicalize().ok();
        let (sender, receiver) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let overflowed = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let callback_sender = sender.clone();
        let callback_overflow = Arc::clone(&overflowed);
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<Event>| match result {
                Ok(event) => enqueue_event(&callback_sender, &callback_overflow, event),
                Err(_) => enqueue_rescan(&callback_sender, &callback_overflow),
            },
            Config::default(),
        )
        .map_err(|source| AppError::infrastructure_with_source("Could not create the configuration change watcher", source))?;
        watcher
            .watch(&root, RecursiveMode::Recursive)
            .map_err(|source| AppError::infrastructure_with_source("Could not watch the configuration directory", source))?;

        let worker_stop = Arc::clone(&stop);
        let worker_overflow = Arc::clone(&overflowed);
        let worker = thread::Builder::new()
            .name("dustterm-configuration-watch".to_owned())
            .spawn(move || {
                run_worker(
                    configuration,
                    root,
                    canonical_root,
                    receiver,
                    worker_stop,
                    worker_overflow,
                )
            })
            .map_err(|source| {
                AppError::infrastructure_with_source("Could not start the configuration change thread", source)
            })?;

        Ok(Self {
            stop,
            watcher: Some(watcher),
            worker: Some(worker),
        })
    }

    pub async fn shutdown_until(&mut self, deadline: Instant) -> AppResult<()> {
        self.stop.store(true, Ordering::Release);
        self.watcher.take();
        loop {
            let Some(worker) = self.worker.as_ref() else {
                return Ok(());
            };
            if worker.is_finished() {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(AppError::timeout("Waiting for the configuration change thread to exit timed out"));
            }
            let next_check = deadline.min(now + Duration::from_millis(10));
            tokio::time::sleep_until(tokio::time::Instant::from_std(next_check)).await;
        }
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        worker.join().map_err(|_| {
            AppError::infrastructure_with_source(
                "The configuration change thread ended unexpectedly",
                io::Error::other("configuration watcher worker panicked"),
            )
        })?;
        Ok(())
    }
}

fn enqueue_event(sender: &SyncSender<WatchInput>, overflowed: &AtomicBool, event: Event) {
    if event.need_rescan() {
        enqueue_rescan(sender, overflowed);
        return;
    }
    if matches!(
        &event.kind,
        EventKind::Access(
            AccessKind::Open(_) | AccessKind::Read | AccessKind::Close(AccessMode::Read)
        )
    ) {
        return;
    }

    match sender.try_send(WatchInput::Paths(event.paths)) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => overflowed.store(true, Ordering::Release),
        Err(TrySendError::Disconnected(_)) => {}
    }
}

fn enqueue_rescan(sender: &SyncSender<WatchInput>, overflowed: &AtomicBool) {
    match sender.try_send(WatchInput::Rescan) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => overflowed.store(true, Ordering::Release),
        Err(TrySendError::Disconnected(_)) => {}
    }
}

fn run_worker(
    configuration: ConfigurationStore,
    root: PathBuf,
    canonical_root: Option<PathBuf>,
    receiver: Receiver<WatchInput>,
    stop: Arc<AtomicBool>,
    overflowed: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        let first = match receiver.recv_timeout(DEBOUNCE_WINDOW) {
            Ok(input) => input,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let mut paths = BTreeSet::new();
        let mut full_rescan = false;
        merge_input(
            first,
            &root,
            canonical_root.as_deref(),
            &mut paths,
            &mut full_rescan,
        );
        let deadline = Instant::now() + DEBOUNCE_WINDOW;
        while Instant::now() < deadline {
            let timeout = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(timeout) {
                Ok(input) => merge_input(
                    input,
                    &root,
                    canonical_root.as_deref(),
                    &mut paths,
                    &mut full_rescan,
                ),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if overflowed.swap(false, Ordering::AcqRel) {
            full_rescan = true;
        }
        if paths.is_empty() && !full_rescan {
            continue;
        }
        if paths.len() > MAX_REPORTED_PATHS {
            full_rescan = true;
        }
        let paths = paths
            .into_iter()
            .take(MAX_REPORTED_PATHS)
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        if configuration
            .refresh_external_changes(paths, full_rescan)
            .is_err()
        {
            let _ = configuration.refresh_external_changes(Vec::new(), true);
        }
    }
}

fn merge_input(
    input: WatchInput,
    root: &Path,
    canonical_root: Option<&Path>,
    paths: &mut BTreeSet<PathBuf>,
    full_rescan: &mut bool,
) {
    match input {
        WatchInput::Rescan => *full_rescan = true,
        WatchInput::Paths(event_paths) => {
            for absolute in event_paths {
                let relative = absolute.strip_prefix(root).ok().or_else(|| {
                    canonical_root.and_then(|canonical| absolute.strip_prefix(canonical).ok())
                });
                let Some(relative) = relative else {
                    continue;
                };
                if is_relevant_path(relative, full_rescan) {
                    paths.insert(relative.to_path_buf());
                }
            }
        }
    }
}

fn is_relevant_path(relative: &Path, full_rescan: &mut bool) -> bool {
    let components = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>();
    match components.as_slice() {
        ["settings.toml"] | ["hosts", "groups.toml"] => true,
        [".storage-transactions", "profile-default.json"] => true,
        [directory] if is_configuration_directory(directory) => {
            *full_rescan = true;
            true
        }
        [directory, file]
            if is_configuration_directory(directory)
                && Path::new(file)
                    .extension()
                    .is_some_and(|extension| extension == "toml") =>
        {
            true
        }
        _ => false,
    }
}

fn is_configuration_directory(directory: &str) -> bool {
    matches!(directory, "profiles" | "hosts" | "snippets" | "workflows")
}
