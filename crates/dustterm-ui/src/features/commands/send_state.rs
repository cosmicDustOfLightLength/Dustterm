//! One sending state for commands and broadcast; late answers for an old target are ignored.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SendOperationKind {
    Command,
    Broadcast,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SendOperationToken {
    generation: u64,
    pub(super) kind: SendOperationKind,
}

#[derive(Default)]
pub(super) struct SendOperationState {
    generation: u64,
    pub(super) active: Option<SendOperationToken>,
}

impl SendOperationState {
    pub(super) fn begin(&mut self, kind: SendOperationKind) -> Option<SendOperationToken> {
        if self.active.is_some() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1).max(1);
        let token = SendOperationToken {
            generation: self.generation,
            kind,
        };
        self.active = Some(token);
        Some(token)
    }

    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.active = None;
    }

    pub(super) fn finish(&mut self, token: SendOperationToken) -> bool {
        if self.active != Some(token) {
            return false;
        }
        self.active = None;
        true
    }
}
