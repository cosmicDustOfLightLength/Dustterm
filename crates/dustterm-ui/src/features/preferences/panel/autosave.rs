//! Delayed automatic saving, one write at a time.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SettingsSaveTicket {
    request_id: u64,
    edit_generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettingsSaveRequest {
    Started(SettingsSaveTicket),
    Queued,
    Stale,
}

#[derive(Debug, Default)]
pub(super) struct SettingsAutosaveState {
    edit_generation: u64,
    request_generation: u64,
    in_flight: Option<SettingsSaveTicket>,
    queued_generation: Option<u64>,
    debounce_generation: Option<u64>,
}

impl SettingsAutosaveState {
    pub(super) fn edited(&mut self) -> u64 {
        self.edit_generation = next_generation(self.edit_generation);
        self.queued_generation = None;
        self.debounce_generation = Some(self.edit_generation);
        self.edit_generation
    }

    pub(super) const fn current_generation(&self) -> u64 {
        self.edit_generation
    }

    pub(super) fn is_current(&self, generation: u64) -> bool {
        self.edit_generation == generation && self.debounce_generation == Some(generation)
    }

    pub(super) fn invalidate_pending(&mut self) {
        self.edit_generation = next_generation(self.edit_generation);
        self.queued_generation = None;
        self.debounce_generation = None;
    }

    pub(super) fn request_save(&mut self, generation: u64) -> SettingsSaveRequest {
        if generation != self.edit_generation {
            return SettingsSaveRequest::Stale;
        }
        if self.debounce_generation == Some(generation) {
            self.debounce_generation = None;
        }
        if let Some(active) = self.in_flight {
            if active.edit_generation != generation {
                self.queued_generation = Some(generation);
            }
            return SettingsSaveRequest::Queued;
        }

        self.request_generation = next_generation(self.request_generation);
        let ticket = SettingsSaveTicket {
            request_id: self.request_generation,
            edit_generation: generation,
        };
        self.in_flight = Some(ticket);
        SettingsSaveRequest::Started(ticket)
    }

    pub(super) fn is_active(&self, ticket: SettingsSaveTicket) -> bool {
        self.in_flight == Some(ticket)
    }

    pub(super) fn finish_save(
        &mut self,
        ticket: SettingsSaveTicket,
        allow_follow_up: bool,
    ) -> Option<u64> {
        if !self.is_active(ticket) {
            return None;
        }
        self.in_flight = None;
        let queued = self.queued_generation.take();
        if allow_follow_up
            && queued.is_some_and(|generation| {
                generation == self.edit_generation && generation != ticket.edit_generation
            })
        {
            queued
        } else {
            None
        }
    }

    pub(super) fn cancel_save(&mut self, ticket: SettingsSaveTicket) {
        if self.is_active(ticket) {
            self.in_flight = None;
            self.queued_generation = None;
        }
    }

    pub(super) fn reset(&mut self) {
        self.edit_generation = next_generation(self.edit_generation);
        self.debounce_generation = None;
        self.in_flight = None;
        self.queued_generation = None;
    }
}

fn next_generation(current: u64) -> u64 {
    current.wrapping_add(1).max(1)
}

#[cfg(test)]
#[path = "../../../../tests/unit/preferences_settings_autosave.rs"]
mod tests;
