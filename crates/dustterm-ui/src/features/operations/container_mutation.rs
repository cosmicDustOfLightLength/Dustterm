//! State between changing a container and the refreshed list.

use dustterm_domain::{
    identity::HostId,
    operations::{
        ComposeAction, ComposeProjectTarget, ContainerAction, ContainerRuntime, ContainerTarget,
    },
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ContainerOperation {
    Container {
        target: ContainerTarget,
        action: ContainerAction,
    },
    Compose {
        target: ComposeProjectTarget,
        action: ComposeAction,
    },
}

impl ContainerOperation {
    fn matches_scope(&self, host: &Option<HostId>, runtime: ContainerRuntime) -> bool {
        match self {
            Self::Container { target, .. } => &target.host_id == host && target.runtime == runtime,
            Self::Compose { target, .. } => &target.host_id == host && target.runtime == runtime,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ContainerOperationOutcome {
    Applied,
    NoChange,
    Failed(String),
    Unknown(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OperationPhase {
    Executing,
    Refreshing,
    NeedsRefresh,
}

#[derive(Clone, Debug)]
struct PendingOperation {
    operation: ContainerOperation,
    phase: OperationPhase,
    outcome: Option<ContainerOperationOutcome>,
}

#[derive(Default)]
pub(super) struct ContainerMutationTracker {
    pending: Vec<PendingOperation>,
}

impl ContainerMutationTracker {
    pub(super) fn begin(&mut self, operation: ContainerOperation) -> bool {
        let blocked = match &operation {
            ContainerOperation::Container { target, .. } => {
                self.blocks_scope(&target.host_id, target.runtime)
            }
            ContainerOperation::Compose { target, .. } => {
                self.blocks_scope(&target.host_id, target.runtime)
            }
        };
        if blocked {
            return false;
        }
        self.pending.push(PendingOperation {
            operation,
            phase: OperationPhase::Executing,
            outcome: None,
        });
        true
    }

    pub(super) fn complete(
        &mut self,
        operation: &ContainerOperation,
        outcome: ContainerOperationOutcome,
    ) {
        if let Some(pending) = self
            .pending
            .iter_mut()
            .find(|pending| &pending.operation == operation)
        {
            pending.phase = OperationPhase::Refreshing;
            pending.outcome = Some(outcome);
        }
    }

    pub(super) fn blocks_scope(&self, host: &Option<HostId>, runtime: ContainerRuntime) -> bool {
        self.pending
            .iter()
            .any(|pending| pending.operation.matches_scope(host, runtime))
    }

    pub(super) fn needs_refresh(&self, host: &Option<HostId>, runtime: ContainerRuntime) -> bool {
        self.pending.iter().any(|pending| {
            pending.phase != OperationPhase::Executing
                && pending.operation.matches_scope(host, runtime)
        })
    }

    pub(super) fn container_loading(&self, target: &ContainerTarget) -> bool {
        self.pending.iter().any(|pending| {
            pending.phase != OperationPhase::NeedsRefresh
                && matches!(&pending.operation, ContainerOperation::Container { target: current, .. } if current == target)
        })
    }

    pub(super) fn container_executing(&self, target: &ContainerTarget) -> bool {
        self.pending.iter().any(|pending| {
            pending.phase == OperationPhase::Executing
                && matches!(&pending.operation, ContainerOperation::Container { target: current, .. } if current == target)
        })
    }

    pub(super) fn compose_loading(&self, target: &ComposeProjectTarget) -> bool {
        self.pending.iter().any(|pending| {
            pending.phase != OperationPhase::NeedsRefresh
                && matches!(&pending.operation, ContainerOperation::Compose { target: current, .. } if current == target)
        })
    }

    pub(super) fn compose_executing(&self, target: &ComposeProjectTarget) -> bool {
        self.pending.iter().any(|pending| {
            pending.phase == OperationPhase::Executing
                && matches!(&pending.operation, ContainerOperation::Compose { target: current, .. } if current == target)
        })
    }

    pub(super) fn finish_refresh(
        &mut self,
        host: &Option<HostId>,
        runtime: ContainerRuntime,
        success: bool,
    ) -> Option<(ContainerOperationOutcome, bool)> {
        let index = self.pending.iter().position(|pending| {
            pending.phase != OperationPhase::Executing
                && pending.operation.matches_scope(host, runtime)
        })?;
        if success {
            let pending = self.pending.remove(index);
            pending.outcome.map(|outcome| (outcome, true))
        } else {
            let pending = &mut self.pending[index];
            pending.phase = OperationPhase::NeedsRefresh;
            pending.outcome.clone().map(|outcome| (outcome, false))
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_container_mutation.rs"]
mod tests;
