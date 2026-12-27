#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SurfaceMapping {
    Mapped,
    Hidden,
    Remapping,
}

impl SurfaceMapping {
    pub(super) fn hide(&mut self) -> bool {
        if *self == Self::Hidden {
            return false;
        }
        *self = Self::Hidden;
        true
    }

    pub(super) fn show(&mut self) -> bool {
        if *self != Self::Hidden {
            return false;
        }
        *self = Self::Remapping;
        true
    }

    pub(super) fn can_render(self, compositor_visible: bool) -> bool {
        match self {
            Self::Mapped => true,
            Self::Hidden => false,
            Self::Remapping => compositor_visible,
        }
    }

    pub(super) fn presented(&mut self, compositor_visible: bool) -> bool {
        if *self != Self::Remapping || !compositor_visible {
            return false;
        }
        *self = Self::Mapped;
        true
    }
}

#[cfg(test)]
#[path = "../../../tests/wayland_visibility.rs"]
mod tests;
