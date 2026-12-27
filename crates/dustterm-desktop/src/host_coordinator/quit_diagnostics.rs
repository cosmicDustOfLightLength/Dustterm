//! Limited timing samples of quitting for acceptance builds; no user data.

use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use gpui::profiler::{ActiveTiming, GuardedTaskTimings, THREAD_TIMINGS};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
static MAIN_THREAD_TIMINGS: OnceLock<Arc<GuardedTaskTimings>> = OnceLock::new();
static SAMPLING_STARTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn register_main_thread() {
    let timings = THREAD_TIMINGS.with(|timings| Arc::clone(timings));
    let _ = MAIN_THREAD_TIMINGS.set(timings);
}

pub(crate) fn sample_after_successful_quit() {
    if MAIN_THREAD_TIMINGS.get().is_none() || SAMPLING_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    drop(tokio::spawn(async {
        let mut previous = None;
        for sequence in 1..=2 {
            tokio::time::sleep(SAMPLE_INTERVAL).await;
            previous = sample_main_thread(sequence, previous);
        }
    }));
}

fn sample_main_thread(sequence: u64, previous: Option<ActiveTiming>) -> Option<ActiveTiming> {
    let timings = MAIN_THREAD_TIMINGS.get()?;
    let Some(guard) = timings.try_lock() else {
        tracing::info!(event = "DESKTOP_QUIT_MAIN_TASK_SAMPLE", sequence, phase = 2);
        return None;
    };
    let running = guard.running;
    drop(guard);
    let Some(running) = running else {
        tracing::info!(event = "DESKTOP_QUIT_MAIN_TASK_SAMPLE", sequence, phase = 0);
        return None;
    };
    tracing::info!(
        event = "DESKTOP_QUIT_MAIN_TASK_SAMPLE",
        sequence,
        phase = 1,
        task_source = source_basename(running.location.file()),
        source_line = u64::from(running.location.line()),
        duration_ms = running.start.elapsed().as_millis(),
        same_poll = u64::from(is_same_poll(previous, &running)),
    );
    Some(running)
}

fn is_same_poll(previous: Option<ActiveTiming>, current: &ActiveTiming) -> bool {
    previous.is_some_and(|previous| {
        previous.start == current.start && previous.location == current.location
    })
}

fn source_basename(source: &'static str) -> &'static str {
    source.rsplit(['/', '\\']).next().unwrap_or("unknown.rs")
}

#[cfg(test)]
#[path = "../../tests/support/quit_diagnostics_unit.rs"]
mod tests;
