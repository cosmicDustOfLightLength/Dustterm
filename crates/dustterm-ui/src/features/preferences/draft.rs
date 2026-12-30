//! Life of an edited draft; revisions come from the use cases.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftSnapshot<T, R> {
    pub value: T,
    pub revision: R,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftStatus {
    Ready,
    Saving,
    Failed,
    ExternalConflict,
    OutcomeUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseRequest {
    CloseNow,
    ConfirmDiscard,
    WaitForSave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftTransitionError {
    SaveAlreadyRunning,
    NoChanges,
    SaveNotRunning,
    ReloadRequired,
    ReadBackRequired,
    NoCloseConfirmation,
    CannotEditWhileSaving,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDraft<T, R> {
    baseline: T,
    value: T,
    revision: R,
    status: DraftStatus,
    pending_save: Option<T>,
    close_confirmation_open: bool,
}

impl<T: Clone + PartialEq, R: Clone> ConfigDraft<T, R> {
    pub fn new(snapshot: DraftSnapshot<T, R>) -> Self {
        Self {
            baseline: snapshot.value.clone(),
            value: snapshot.value,
            revision: snapshot.revision,
            status: DraftStatus::Ready,
            pending_save: None,
            close_confirmation_open: false,
        }
    }

    pub fn value(&self) -> &T {
        &self.value
    }

    pub fn baseline_value(&self) -> &T {
        &self.baseline
    }

    pub fn revision(&self) -> &R {
        &self.revision
    }

    pub const fn status(&self) -> DraftStatus {
        self.status
    }

    pub fn is_dirty(&self) -> bool {
        self.value != self.baseline
    }

    pub fn replace_value(&mut self, value: T) -> Result<(), DraftTransitionError> {
        match self.status {
            DraftStatus::Saving => return Err(DraftTransitionError::CannotEditWhileSaving),
            DraftStatus::ExternalConflict => return Err(DraftTransitionError::ReloadRequired),
            DraftStatus::OutcomeUnknown => return Err(DraftTransitionError::ReadBackRequired),
            DraftStatus::Failed | DraftStatus::Ready => self.status = DraftStatus::Ready,
        }
        self.value = value;
        Ok(())
    }

    pub fn replace_value_during_save(&mut self, value: T) -> Result<(), DraftTransitionError> {
        match self.status {
            DraftStatus::Saving => {
                self.value = value;
                Ok(())
            }
            DraftStatus::ExternalConflict => Err(DraftTransitionError::ReloadRequired),
            DraftStatus::OutcomeUnknown => Err(DraftTransitionError::ReadBackRequired),
            DraftStatus::Ready | DraftStatus::Failed => Err(DraftTransitionError::SaveNotRunning),
        }
    }

    pub fn pending_save_value(&self) -> Option<&T> {
        self.pending_save.as_ref()
    }

    pub fn begin_save(&mut self) -> Result<(), DraftTransitionError> {
        match self.status {
            DraftStatus::Saving => return Err(DraftTransitionError::SaveAlreadyRunning),
            DraftStatus::ExternalConflict => return Err(DraftTransitionError::ReloadRequired),
            DraftStatus::OutcomeUnknown => return Err(DraftTransitionError::ReadBackRequired),
            DraftStatus::Ready | DraftStatus::Failed => {}
        }
        if !self.is_dirty() {
            return Err(DraftTransitionError::NoChanges);
        }
        self.pending_save = Some(self.value.clone());
        self.status = DraftStatus::Saving;
        Ok(())
    }

    pub fn save_succeeded(
        &mut self,
        snapshot: DraftSnapshot<T, R>,
    ) -> Result<(), DraftTransitionError> {
        self.require_saving()?;
        let submitted = self
            .pending_save
            .take()
            .ok_or(DraftTransitionError::SaveNotRunning)?;
        let edited_during_save = self.value != submitted;
        let current_value = edited_during_save.then(|| self.value.clone());
        self.baseline.clone_from(&snapshot.value);
        self.value = current_value.unwrap_or(snapshot.value);
        self.revision = snapshot.revision;
        self.status = DraftStatus::Ready;
        Ok(())
    }

    pub fn save_failed(&mut self) -> Result<(), DraftTransitionError> {
        self.require_saving()?;
        self.pending_save = None;
        self.status = DraftStatus::Failed;
        Ok(())
    }

    pub fn save_conflicted(&mut self) -> Result<(), DraftTransitionError> {
        self.require_saving()?;
        self.pending_save = None;
        self.status = DraftStatus::ExternalConflict;
        Ok(())
    }

    pub fn save_outcome_unknown(&mut self) -> Result<(), DraftTransitionError> {
        self.require_saving()?;
        self.status = DraftStatus::OutcomeUnknown;
        Ok(())
    }

    pub fn confirm_outcome_unknown(
        &mut self,
        snapshot: DraftSnapshot<T, R>,
    ) -> Result<(), DraftTransitionError> {
        if self.status != DraftStatus::OutcomeUnknown {
            return Err(DraftTransitionError::SaveNotRunning);
        }
        let submitted = self
            .pending_save
            .take()
            .ok_or(DraftTransitionError::ReadBackRequired)?;
        let edited_after_submission = self.value != submitted;
        let current_value = edited_after_submission.then(|| self.value.clone());
        self.baseline.clone_from(&snapshot.value);
        self.value = current_value.unwrap_or(snapshot.value);
        self.revision = snapshot.revision;
        self.status = DraftStatus::Ready;
        self.close_confirmation_open = false;
        Ok(())
    }

    /// The file was read and does not hold the submitted value, so it can be saved again.
    pub fn confirm_not_saved(&mut self) -> Result<(), DraftTransitionError> {
        if self.status != DraftStatus::OutcomeUnknown {
            return Err(DraftTransitionError::SaveNotRunning);
        }
        self.pending_save = None;
        self.status = if self.is_dirty() {
            DraftStatus::Failed
        } else {
            DraftStatus::Ready
        };
        Ok(())
    }

    pub fn rebase(
        &mut self,
        snapshot: DraftSnapshot<T, R>,
        merged_value: T,
    ) -> Result<(), DraftTransitionError> {
        if self.status == DraftStatus::Saving {
            return Err(DraftTransitionError::CannotEditWhileSaving);
        }
        if self.status == DraftStatus::OutcomeUnknown {
            return Err(DraftTransitionError::ReadBackRequired);
        }
        self.baseline = snapshot.value;
        self.value = merged_value;
        self.revision = snapshot.revision;
        self.pending_save = None;
        self.status = DraftStatus::Ready;
        self.close_confirmation_open = false;
        Ok(())
    }

    pub fn mark_outcome_unknown(&mut self) {
        self.pending_save = None;
        self.status = DraftStatus::OutcomeUnknown;
    }

    pub fn mark_external_change(&mut self) -> bool {
        if !self.is_dirty() || !matches!(self.status, DraftStatus::Ready | DraftStatus::Failed) {
            return false;
        }
        self.status = DraftStatus::ExternalConflict;
        true
    }

    pub fn reload(&mut self, snapshot: DraftSnapshot<T, R>) -> Result<(), DraftTransitionError> {
        if self.status == DraftStatus::Saving {
            return Err(DraftTransitionError::CannotEditWhileSaving);
        }
        self.replace_snapshot(snapshot);
        self.status = DraftStatus::Ready;
        self.close_confirmation_open = false;
        Ok(())
    }

    pub fn discard_changes(&mut self) -> Result<(), DraftTransitionError> {
        if self.status == DraftStatus::Saving {
            return Err(DraftTransitionError::CannotEditWhileSaving);
        }
        if self.status == DraftStatus::OutcomeUnknown {
            return Err(DraftTransitionError::ReadBackRequired);
        }
        self.value.clone_from(&self.baseline);
        if self.status != DraftStatus::ExternalConflict {
            self.status = DraftStatus::Ready;
        }
        Ok(())
    }

    pub fn request_close(&mut self) -> CloseRequest {
        if matches!(
            self.status,
            DraftStatus::Saving | DraftStatus::OutcomeUnknown
        ) {
            return CloseRequest::WaitForSave;
        }
        if self.is_dirty() {
            self.close_confirmation_open = true;
            CloseRequest::ConfirmDiscard
        } else {
            CloseRequest::CloseNow
        }
    }

    pub fn cancel_close(&mut self) -> Result<(), DraftTransitionError> {
        if !self.close_confirmation_open {
            return Err(DraftTransitionError::NoCloseConfirmation);
        }
        self.close_confirmation_open = false;
        Ok(())
    }

    pub fn discard_and_close(&mut self) -> Result<(), DraftTransitionError> {
        if !self.close_confirmation_open {
            return Err(DraftTransitionError::NoCloseConfirmation);
        }
        self.discard_changes()?;
        self.close_confirmation_open = false;
        Ok(())
    }

    pub const fn close_confirmation_open(&self) -> bool {
        self.close_confirmation_open
    }

    fn require_saving(&self) -> Result<(), DraftTransitionError> {
        if self.status == DraftStatus::Saving {
            Ok(())
        } else {
            Err(DraftTransitionError::SaveNotRunning)
        }
    }

    fn replace_snapshot(&mut self, snapshot: DraftSnapshot<T, R>) {
        self.baseline.clone_from(&snapshot.value);
        self.value = snapshot.value;
        self.revision = snapshot.revision;
        self.pending_save = None;
    }
}
