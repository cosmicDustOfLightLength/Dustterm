//! Turns wheel movement into rows and keeps the remainder of a touchpad.

use gpui_kit::{Pixels, ScrollDelta, TouchPhase};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct TerminalWheelSteps {
    pub vertical: i32,
    pub horizontal: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TerminalWheelAccumulator {
    vertical_fraction: f64,
    horizontal_fraction: f64,
}

impl TerminalWheelAccumulator {
    pub(crate) fn reset(&mut self) {
        self.vertical_fraction = 0.0;
        self.horizontal_fraction = 0.0;
    }

    pub(crate) fn push(
        &mut self,
        delta: &ScrollDelta,
        phase: TouchPhase,
        line_height: Pixels,
    ) -> TerminalWheelSteps {
        match phase {
            TouchPhase::Started => self.reset(),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.reset();
                return TerminalWheelSteps::default();
            }
            TouchPhase::Moved => {}
        }

        let line_height = line_height.as_f32();
        if !line_height.is_finite() || line_height <= 0.0 {
            return TerminalWheelSteps::default();
        }

        let (horizontal, vertical) = match delta {
            ScrollDelta::Lines(lines) => (lines.x, lines.y),
            ScrollDelta::Pixels(pixels) => (
                pixels.x.as_f32() / line_height,
                pixels.y.as_f32() / line_height,
            ),
        };

        TerminalWheelSteps {
            vertical: take_whole_steps(&mut self.vertical_fraction, vertical),
            horizontal: take_whole_steps(&mut self.horizontal_fraction, horizontal),
        }
    }
}

fn take_whole_steps(remainder: &mut f64, delta: f32) -> i32 {
    if !delta.is_finite() {
        return 0;
    }

    let total = *remainder + f64::from(delta);
    let whole = total.trunc();
    if whole > f64::from(i32::MAX) {
        *remainder = 0.0;
        return i32::MAX;
    }
    if whole < f64::from(i32::MIN) {
        *remainder = 0.0;
        return i32::MIN;
    }

    let steps = whole as i32;
    *remainder = total - f64::from(steps);
    steps
}

#[cfg(test)]
#[path = "../tests/unit/terminal_wheel.rs"]
mod tests;
