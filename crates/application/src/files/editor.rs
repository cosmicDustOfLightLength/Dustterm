//! File editing: read limits, revisions and line endings.

use dustterm_domain::files::editor::{EditorSaveCommand, FileEditorSession};
use dustterm_domain::files::{FileEndpoint, WriteTextResult};
use tokio_util::sync::CancellationToken;

use super::{FileService, MAX_TEXT_FILE_READ_BYTES};
use crate::AppResult;

#[derive(Clone)]
pub struct FileEditorService {
    files: FileService,
}

impl FileEditorService {
    pub fn new(files: FileService) -> Self {
        Self { files }
    }

    pub async fn open(
        &self,
        endpoint: FileEndpoint,
        cancellation: CancellationToken,
    ) -> AppResult<FileEditorSession> {
        let document = self
            .files
            .read_text_file(cancellation, endpoint, MAX_TEXT_FILE_READ_BYTES)
            .await?;
        Ok(FileEditorSession::open(document))
    }

    pub async fn save(
        &self,
        command: EditorSaveCommand,
        cancellation: CancellationToken,
    ) -> AppResult<WriteTextResult> {
        self.files
            .write_text_file(
                cancellation,
                dustterm_domain::files::WriteTextRequest {
                    endpoint: command.endpoint,
                    content: command.content,
                    strategy: command.strategy,
                },
            )
            .await
    }
}
