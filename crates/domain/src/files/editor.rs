//! State of an edited file and the rules for saving it.

use super::{
    FileEndpoint, FileRevision, LineEnding, TextDocument, WriteTextResult, WriteTextStrategy,
};

pub const MAX_EDITOR_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorPhase {
    Ready,
    Saving,
    Conflict,
    OutcomeUnknown,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveResolution {
    CompareRevision,
    OverwriteAfterConflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorSaveCommand {
    pub endpoint: FileEndpoint,
    pub content: String,
    pub strategy: WriteTextStrategy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorTransitionError {
    ReadOnly,
    ContentTooLarge,
    SaveInProgress,
    NothingToSave,
    ConflictResolutionRequired,
    OutcomeUnknownRequiresReload,
    OverwriteRequiresConflict,
    MissingPendingSave,
    ReloadWhileSaving,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEditorSession {
    endpoint: FileEndpoint,
    saved_content: String,
    revision: FileRevision,
    line_ending: LineEnding,
    readonly: bool,
    truncated: bool,
    phase: EditorPhase,
    pending_editor_content: Option<String>,
}

impl FileEditorSession {
    pub fn open(document: TextDocument) -> Self {
        Self {
            endpoint: document.endpoint,
            saved_content: document.content,
            revision: document.revision,
            line_ending: document.line_ending,
            readonly: document.readonly,
            truncated: document.truncated,
            phase: EditorPhase::Ready,
            pending_editor_content: None,
        }
    }

    pub fn is_dirty(&self, current_content: &str) -> bool {
        current_content != self.saved_content
    }

    pub fn saved_content(&self) -> &str {
        &self.saved_content
    }

    pub fn revision(&self) -> &FileRevision {
        &self.revision
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    pub fn endpoint(&self) -> &FileEndpoint {
        &self.endpoint
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly || self.truncated
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn phase(&self) -> EditorPhase {
        self.phase
    }

    pub fn begin_save(
        &mut self,
        current_content: &str,
        resolution: SaveResolution,
    ) -> Result<EditorSaveCommand, EditorTransitionError> {
        if self.phase == EditorPhase::Saving {
            return Err(EditorTransitionError::SaveInProgress);
        }
        if self.phase == EditorPhase::OutcomeUnknown {
            return Err(EditorTransitionError::OutcomeUnknownRequiresReload);
        }
        if self.is_readonly() {
            return Err(EditorTransitionError::ReadOnly);
        }
        match resolution {
            SaveResolution::CompareRevision if self.phase == EditorPhase::Conflict => {
                return Err(EditorTransitionError::ConflictResolutionRequired);
            }
            SaveResolution::OverwriteAfterConflict if self.phase != EditorPhase::Conflict => {
                return Err(EditorTransitionError::OverwriteRequiresConflict);
            }
            SaveResolution::CompareRevision if !self.is_dirty(current_content) => {
                return Err(EditorTransitionError::NothingToSave);
            }
            _ => {}
        }

        let strategy = match resolution {
            SaveResolution::CompareRevision => {
                WriteTextStrategy::CompareRevision(self.revision.clone())
            }
            SaveResolution::OverwriteAfterConflict => WriteTextStrategy::ExplicitOverwrite,
        };
        let serialized_content = encode_line_endings(current_content, self.line_ending);
        if serialized_content.len() > MAX_EDITOR_BYTES {
            return Err(EditorTransitionError::ContentTooLarge);
        }
        let command = EditorSaveCommand {
            endpoint: self.endpoint.clone(),
            content: serialized_content,
            strategy,
        };
        self.pending_editor_content = Some(current_content.to_owned());
        self.phase = EditorPhase::Saving;
        Ok(command)
    }

    pub fn save_succeeded(&mut self, result: WriteTextResult) -> Result<(), EditorTransitionError> {
        if self.phase != EditorPhase::Saving {
            return Err(EditorTransitionError::MissingPendingSave);
        }
        let content = self
            .pending_editor_content
            .take()
            .ok_or(EditorTransitionError::MissingPendingSave)?;
        self.saved_content = content;
        self.revision = result.revision;
        self.phase = EditorPhase::Ready;
        Ok(())
    }

    pub fn save_failed(&mut self, conflict: bool) -> Result<(), EditorTransitionError> {
        if self.phase != EditorPhase::Saving || self.pending_editor_content.take().is_none() {
            return Err(EditorTransitionError::MissingPendingSave);
        }
        self.phase = if conflict {
            EditorPhase::Conflict
        } else {
            EditorPhase::Failed
        };
        Ok(())
    }

    pub fn save_outcome_unknown(&mut self) -> Result<(), EditorTransitionError> {
        if self.phase != EditorPhase::Saving || self.pending_editor_content.take().is_none() {
            return Err(EditorTransitionError::MissingPendingSave);
        }
        self.phase = EditorPhase::OutcomeUnknown;
        Ok(())
    }

    pub fn reload(&mut self, document: TextDocument) -> Result<(), EditorTransitionError> {
        if self.phase == EditorPhase::Saving {
            return Err(EditorTransitionError::ReloadWhileSaving);
        }
        *self = Self::open(document);
        Ok(())
    }
}

fn encode_line_endings(content: &str, line_ending: LineEnding) -> String {
    match line_ending {
        LineEnding::Mixed => content.to_owned(),
        LineEnding::Lf => content.replace("\r\n", "\n"),
        LineEnding::Crlf => {
            let mut encoded = String::with_capacity(content.len());
            let mut characters = content.chars().peekable();
            while let Some(character) = characters.next() {
                match character {
                    '\r' if characters.peek() == Some(&'\n') => {
                        characters.next();
                        encoded.push_str("\r\n");
                    }
                    '\n' => encoded.push_str("\r\n"),
                    other => encoded.push(other),
                }
            }
            encoded
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    CloseNow,
    ConfirmUnsavedChanges,
    WaitForSave,
}

impl FileEditorSession {
    pub fn close_decision(&self, current_content: &str) -> CloseDecision {
        if self.phase == EditorPhase::Saving {
            CloseDecision::WaitForSave
        } else if self.is_dirty(current_content) {
            CloseDecision::ConfirmUnsavedChanges
        } else {
            CloseDecision::CloseNow
        }
    }
}
