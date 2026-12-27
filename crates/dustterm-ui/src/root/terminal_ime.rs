//! Ties input composition to one terminal.

use dustterm_application::sessions::UiSessionBinding;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImeCompositionBinding {
    session: UiSessionBinding,
    generation: u64,
}

impl ImeCompositionBinding {
    pub fn session(&self) -> &UiSessionBinding {
        &self.session
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImeBoundText {
    pub session: UiSessionBinding,
    pub text: String,
    pub source: ImeTextSource,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImeTextSource {
    Plain,
    Composition { generation: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImeInputDecision {
    Accepted(ImeBoundText),
    Stale { expected: UiSessionBinding },
    Unbound,
    CompositionActive,
}

#[derive(Debug)]
pub struct TerminalImeState {
    handler_session: UiSessionBinding,
    next_generation: u64,
    active: Option<ImeCompositionBinding>,
}

impl TerminalImeState {
    pub fn new(handler_session: UiSessionBinding) -> Self {
        Self {
            handler_session,
            next_generation: 0,
            active: None,
        }
    }

    pub fn handler_session(&self) -> &UiSessionBinding {
        &self.handler_session
    }

    pub fn begin_or_update_composition(&mut self) -> ImeCompositionBinding {
        if let Some(active) = &self.active {
            return active.clone();
        }

        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let binding = ImeCompositionBinding {
            session: self.handler_session.clone(),
            generation: self.next_generation,
        };
        self.active = Some(binding.clone());
        binding
    }

    pub fn commit_composition(
        &mut self,
        token: Option<&ImeCompositionBinding>,
        current_session: Option<&UiSessionBinding>,
        text: &str,
    ) -> ImeInputDecision {
        let Some(token) = token else {
            return ImeInputDecision::Unbound;
        };

        let is_current_composition = self.active.as_ref() == Some(token);
        let targets_current_session = token.session() == self.handler_session()
            && current_session == Some(&self.handler_session);
        if !is_current_composition || !targets_current_session {
            if is_current_composition {
                self.active = None;
            }
            return ImeInputDecision::Stale {
                expected: token.session().clone(),
            };
        }

        self.active = None;
        ImeInputDecision::Accepted(ImeBoundText {
            session: token.session().clone(),
            text: text.to_owned(),
            source: ImeTextSource::Composition {
                generation: token.generation,
            },
        })
    }

    pub fn accept_plain_text(
        &self,
        current_session: Option<&UiSessionBinding>,
        text: &str,
    ) -> ImeInputDecision {
        if current_session != Some(&self.handler_session) {
            return ImeInputDecision::Stale {
                expected: self.handler_session.clone(),
            };
        }
        if self.active.is_some() {
            return ImeInputDecision::CompositionActive;
        }

        ImeInputDecision::Accepted(ImeBoundText {
            session: self.handler_session.clone(),
            text: text.to_owned(),
            source: ImeTextSource::Plain,
        })
    }

    pub fn cancel_for_focus_loss(&mut self) -> Option<ImeCompositionBinding> {
        self.active.take()
    }

    pub fn cancel_for_close(&mut self) -> Option<ImeCompositionBinding> {
        self.active.take()
    }
}
