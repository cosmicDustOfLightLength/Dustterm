//! Quick Open: search, targets and cancelling.

mod model;
mod view;

pub use model::{
    QuickOpenEntry, QuickOpenEvent, QuickOpenOpenContext,
    QuickOpenSelection, QuickOpenTerminalTarget,
};
pub use view::QuickOpenView;

#[cfg(test)]
#[path = "../../../tests/unit/quick_open.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/quick_open_interaction.rs"]
mod interaction_tests;
