//! Quick Open and the command palette: search, targets and cancelling.

mod model;
mod view;

pub use model::{
    QuickOpenEntry, QuickOpenEvent, QuickOpenMode, QuickOpenOpenContext,
    QuickOpenSelection, QuickOpenTerminalTarget,
};
pub use view::QuickOpenView;

#[cfg(test)]
#[path = "../../../tests/unit/quick_open.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/quick_open_interaction.rs"]
mod interaction_tests;
