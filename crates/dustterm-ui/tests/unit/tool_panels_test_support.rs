
use super::{ToolPanels, ProjectionTicket};

impl ProjectionTicket {
    pub(crate) fn generation(self) -> u64 {
        self.generation
    }
}

impl ToolPanels {
    pub(crate) fn attempted_projection_generations_for_test(&self) -> Vec<u64> {
        self.attempted_projection_generations.clone()
    }

}
