//! Short transitions that change opacity only, never the layout.

use std::time::Instant;

use gpui_kit::{Context, IntoElement, Render, Window, div, prelude::*, px};

use crate::theme::UI_TRANSITION_DURATION as TRANSITION_DURATION;
use crate::ui_motion::motion_allowed;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct MotionTargets {
    pub(super) sidebar: bool,
    pub(super) dock: bool,
    pub(super) host_drawer: bool,
    pub(super) tool_drawer: bool,
    pub(super) compact_width: bool,
    pub(super) compact_panels: bool,
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    visible: bool,
    from: f32,
    started_at: Option<Instant>,
}

impl Transition {
    fn settled(visible: bool) -> Self {
        Self {
            visible,
            from: if visible { 1.0 } else { 0.0 },
            started_at: None,
        }
    }

    fn set_visible(&mut self, visible: bool, now: Instant, animate: bool) {
        if !animate {
            *self = Self::settled(visible);
        } else if self.visible != visible {
            self.from = self.value(now);
            self.visible = visible;
            self.started_at = Some(now);
        }
    }

    fn value(self, now: Instant) -> f32 {
        let target = if self.visible { 1.0 } else { 0.0 };
        let Some(started_at) = self.started_at else {
            return target;
        };
        let elapsed = now.saturating_duration_since(started_at).as_secs_f32();
        let linear = (elapsed / TRANSITION_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - linear).powi(3);
        self.from + (target - self.from) * eased
    }

    fn is_running(self, now: Instant) -> bool {
        self.started_at
            .is_some_and(|started| now.saturating_duration_since(started) < TRANSITION_DURATION)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct MotionFrame {
    pub(super) sidebar: f32,
    pub(super) dock: f32,
    pub(super) host_drawer: f32,
    pub(super) tool_drawer: f32,
}

#[derive(Default)]
pub(super) struct WorkbenchMotion {
    targets: Option<MotionTargets>,
    transitions: Option<[Transition; 4]>,
    allow_motion: bool,
}

impl WorkbenchMotion {
    pub(super) fn update_targets(
        &mut self,
        targets: MotionTargets,
        reduce_motion: bool,
    ) -> MotionFrame {
        if self.targets != Some(targets) {
            self.allow_motion = motion_allowed(reduce_motion);
        }
        self.update_at(targets, Instant::now(), self.allow_motion && !reduce_motion)
    }

    fn update_at(
        &mut self,
        targets: MotionTargets,
        now: Instant,
        allow_motion: bool,
    ) -> MotionFrame {
        let values = [
            targets.sidebar,
            targets.dock,
            targets.host_drawer,
            targets.tool_drawer,
        ];
        let responsive_change = self.targets.is_some_and(|previous| {
            previous.compact_width != targets.compact_width
                || previous.compact_panels != targets.compact_panels
        });
        let transitions = self
            .transitions
            .get_or_insert_with(|| values.map(Transition::settled));
        for (transition, visible) in transitions.iter_mut().zip(values) {
            transition.set_visible(visible, now, allow_motion && !responsive_change);
        }
        self.targets = Some(targets);
        MotionFrame {
            sidebar: transitions[0].value(now),
            dock: transitions[1].value(now),
            host_drawer: transitions[2].value(now),
            tool_drawer: transitions[3].value(now),
        }
    }
}

impl Render for WorkbenchMotion {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.reduce_motion()
            && self.transitions.is_some_and(|transitions| {
                transitions
                    .into_iter()
                    .any(|state| state.is_running(Instant::now()))
            })
        {
            window.request_animation_frame();
        }
        div().absolute().top_0().left_0().w(px(0.)).h(px(0.))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/workbench_motion.rs"]
mod tests;
