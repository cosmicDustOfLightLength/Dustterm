//! Short fade-in of the right panel: new data goes from 94% to full opacity. It holds no
//! application state and does not change the layout.

use std::time::Instant;

use crate::theme::UI_TRANSITION_DURATION as TRANSITION_DURATION;

pub(crate) const DATA_ENTRANCE_OPACITY: f32 = 0.94;

#[derive(Clone, Copy, Debug)]
pub(crate) struct TargetDataEntrance {
    epoch: u64,
    from: f32,
    pending_from: f32,
    started_at: Option<Instant>,
    armed: bool,
    initialized: bool,
    allow_motion: bool,
}

impl Default for TargetDataEntrance {
    fn default() -> Self {
        Self {
            epoch: 0,
            from: 1.0,
            pending_from: DATA_ENTRANCE_OPACITY,
            started_at: None,
            armed: false,
            initialized: false,
            allow_motion: false,
        }
    }
}

impl TargetDataEntrance {
    pub(crate) fn target_changed(
        &mut self,
        has_target: bool,
        allow_motion: bool,
        now: Instant,
    ) -> u64 {
        self.epoch = self.epoch.saturating_add(1);
        self.allow_motion = allow_motion;
        if self.initialized && has_target {
            self.pending_from = if self.is_running(now) {
                self.opacity(now)
            } else {
                DATA_ENTRANCE_OPACITY
            };
            self.armed = true;
        } else {
            self.pending_from = DATA_ENTRANCE_OPACITY;
            self.armed = false;
        }
        self.settle();
        self.epoch
    }

    pub(crate) fn ready(&mut self, epoch: u64, now: Instant, animate: bool) -> bool {
        if epoch != self.epoch {
            return false;
        }
        if !self.armed {
            self.initialized = true;
            return false;
        }
        self.armed = false;
        if !animate || !self.allow_motion {
            self.settle();
            return false;
        }
        self.from = self.pending_from.clamp(DATA_ENTRANCE_OPACITY, 1.0);
        self.started_at = Some(now);
        true
    }

    pub(crate) fn settle(&mut self) {
        self.from = 1.0;
        self.started_at = None;
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn allows_motion(&self) -> bool {
        self.allow_motion
    }

    pub(crate) fn awaiting_result(&self) -> bool {
        self.armed
    }

    pub(crate) fn opacity(&self, now: Instant) -> f32 {
        let Some(started_at) = self.started_at else {
            return self.from;
        };
        let elapsed = now.saturating_duration_since(started_at).as_secs_f32();
        let linear = (elapsed / TRANSITION_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - linear).powi(3);
        self.from + (1.0 - self.from) * eased
    }

    pub(crate) fn is_running(&self, now: Instant) -> bool {
        self.started_at
            .is_some_and(|started| now.saturating_duration_since(started) < TRANSITION_DURATION)
    }
}

pub(crate) fn motion_allowed(reduce_motion: bool) -> bool {
    !reduce_motion && system_allows_motion()
}

#[cfg(target_os = "windows")]
fn system_allows_motion() -> bool {
    const SPI_GETCLIENTAREAANIMATION: u32 = 4162;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SystemParametersInfoW(
            action: u32,
            parameter: u32,
            value: *mut core::ffi::c_void,
            flags: u32,
        ) -> i32;
    }
    let mut enabled: i32 = 0;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to this valid pointer and retains no reference.
    let success = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        )
    };
    success != 0 && enabled != 0
}

#[cfg(not(target_os = "windows"))]
fn system_allows_motion() -> bool {
    true
}

#[cfg(test)]
#[path = "../tests/unit/ui_motion.rs"]
mod tests;
