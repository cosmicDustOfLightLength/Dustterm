
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    files::editor::FileEditorService,
    files::{FileAccessProvider, FileBookmarkRepository, FileService},
};
use dustterm_domain::files::editor::{EditorPhase, EditorTransitionError, SaveResolution};
use dustterm_domain::files::{
    BookmarkTarget, DeleteTargetKind, DirectoryListing, FileBookmark, FileEndpoint, FilePreview,
    FileRevision, LineEnding, TextDocument, WriteTextRequest, WriteTextResult, WriteTextStrategy,
};
use tokio_util::sync::CancellationToken;

struct MemoryFileProvider {
    endpoint: FileEndpoint,
    state: Mutex<MemoryFileState>,
}

struct MemoryFileState {
    content: String,
    revision: FileRevision,
    version: u64,
    read_count: usize,
    write_count: usize,
    unknown_after_next_write: bool,
    last_strategy: Option<WriteTextStrategy>,
}

impl MemoryFileProvider {
    fn new(content: &str) -> Self {
        Self {
            endpoint: local_endpoint(),
            state: Mutex::new(MemoryFileState {
                content: content.to_owned(),
                revision: revision(content, 1),
                version: 1,
                read_count: 0,
                write_count: 0,
                unknown_after_next_write: false,
                last_strategy: None,
            }),
        }
    }

    fn external_write(&self, content: &str) {
        let mut state = self.state.lock().expect("memory file mutex is available");
        state.content = content.to_owned();
        state.version += 1;
        state.revision = revision(content, state.version);
    }

    fn snapshot(&self) -> (String, FileRevision, Option<WriteTextStrategy>) {
        let state = self.state.lock().expect("memory file mutex is available");
        (
            state.content.clone(),
            state.revision.clone(),
            state.last_strategy.clone(),
        )
    }

    fn read_count(&self) -> usize {
        self.state
            .lock()
            .expect("memory file mutex is available")
            .read_count
    }

    fn mark_next_write_unknown(&self) {
        self.state
            .lock()
            .expect("memory file mutex is available")
            .unknown_after_next_write = true;
    }

    fn write_count(&self) -> usize {
        self.state
            .lock()
            .expect("memory file mutex is available")
            .write_count
    }
}

#[async_trait]
impl FileAccessProvider for MemoryFileProvider {
    fn supports(&self, endpoint: &FileEndpoint) -> bool {
        endpoint == &self.endpoint
    }

    async fn list_directory(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        Err(AppError::unsupported("Test text"))
    }

    async fn preview_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("Test text 2"))
    }

    async fn read_text_file(
        &self,
        _: CancellationToken,
        endpoint: FileEndpoint,
        _: usize,
    ) -> AppResult<TextDocument> {
        let mut state = self.state.lock().expect("memory file mutex is available");
        state.read_count += 1;
        Ok(TextDocument {
            endpoint,
            content: state.content.clone(),
            line_ending: detected_line_ending(&state.content),
            revision: state.revision.clone(),
            readonly: false,
            truncated: false,
        })
    }

    async fn write_text_file(
        &self,
        _: CancellationToken,
        request: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        let mut state = self.state.lock().expect("memory file mutex is available");
        match &request.strategy {
            WriteTextStrategy::CompareRevision(expected) if expected != &state.revision => {
                return Err(AppError::conflict("revision"));
            }
            WriteTextStrategy::CreateNew => {
                return Err(AppError::unsupported("Test text 3"));
            }
            _ => {}
        }

        state.content = request.content;
        state.version += 1;
        state.revision = revision(&state.content, state.version);
        state.write_count += 1;
        state.last_strategy = Some(request.strategy);
        let result = WriteTextResult {
            bytes_written: state.content.len() as u64,
            revision: state.revision.clone(),
        };
        if std::mem::take(&mut state.unknown_after_next_write) {
            return Err(AppError::outcome_unknown(
                "Test text 4",
            ));
        }
        Ok(result)
    }

    async fn create_directory(&self, _: CancellationToken, _: FileEndpoint) -> AppResult<()> {
        Err(AppError::unsupported("Test text 5"))
    }

    async fn rename(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Test text 6"))
    }

    async fn chmod(&self, _: CancellationToken, _: FileEndpoint, _: u32) -> AppResult<()> {
        Err(AppError::unsupported("Test text 7"))
    }

    async fn delete(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: DeleteTargetKind,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Test text 8"))
    }
}

struct EmptyBookmarkRepository;

#[async_trait]
impl FileBookmarkRepository for EmptyBookmarkRepository {
    async fn list(&self, _: CancellationToken, _: BookmarkTarget) -> AppResult<Vec<FileBookmark>> {
        Ok(Vec::new())
    }

    async fn set(
        &self,
        _: CancellationToken,
        _: FileBookmark,
        _: bool,
    ) -> AppResult<Vec<FileBookmark>> {
        Ok(Vec::new())
    }
}

fn editor_service(provider: Arc<MemoryFileProvider>) -> FileEditorService {
    let provider_port: Arc<dyn FileAccessProvider> = provider;
    let files = FileService::new(vec![provider_port], Arc::new(EmptyBookmarkRepository))
        .expect("memory provider is registered");
    FileEditorService::new(files)
}

fn local_endpoint() -> FileEndpoint {
    FileEndpoint::Local {
        path: PathBuf::from("editor-flow-contract.txt"),
    }
}

fn revision(content: &str, version: u64) -> FileRevision {
    FileRevision {
        size: content.len() as u64,
        modified: Some(format!("revision-{version}")),
        permissions: Some(0o644),
        content_digest: Some(format!("{version:064x}")),
    }
}

fn detected_line_ending(content: &str) -> LineEnding {
    let crlf_count = content.matches("\r\n").count();
    let newline_count = content.matches('\n').count();
    let lf_count = newline_count.saturating_sub(crlf_count);
    match (crlf_count > 0, lf_count > 0) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        _ => LineEnding::Lf,
    }
}

#[tokio::test]
async fn open_save_conflict_and_explicit_overwrite_use_file_service() {
    let provider = Arc::new(MemoryFileProvider::new("before"));
    let service = editor_service(Arc::clone(&provider));
    let endpoint = local_endpoint();
    let mut session = service
        .open(endpoint, CancellationToken::new())
        .await
        .expect("file should open");

    let save = session
        .begin_save("mine", SaveResolution::CompareRevision)
        .expect("dirty content should create a compare-revision write");
    let result = service
        .save(save, CancellationToken::new())
        .await
        .expect("first save should succeed");
    session
        .save_succeeded(result)
        .expect("successful adapter result should advance the session");
    assert_eq!(session.phase(), EditorPhase::Ready);
    assert!(!session.is_dirty("mine"));
    assert_eq!(provider.snapshot().0, "mine");
    assert_eq!(
        provider.snapshot().2,
        Some(WriteTextStrategy::CompareRevision(revision("before", 1)))
    );

    let mut conflicted = service
        .open(local_endpoint(), CancellationToken::new())
        .await
        .expect("updated file should reopen");
    provider.external_write("theirs");
    let save = conflicted
        .begin_save("mine again", SaveResolution::CompareRevision)
        .expect("local edits should begin a guarded save");
    let error = service
        .save(save, CancellationToken::new())
        .await
        .expect_err("stale revision must not overwrite the external change");
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Conflict
    );
    conflicted
        .save_failed(true)
        .expect("conflict should be reflected in the aggregate");
    assert_eq!(conflicted.phase(), EditorPhase::Conflict);
    assert_eq!(provider.snapshot().0, "theirs");
    assert_eq!(
        conflicted.begin_save("mine again", SaveResolution::CompareRevision),
        Err(EditorTransitionError::ConflictResolutionRequired)
    );

    let overwrite = conflicted
        .begin_save("mine again", SaveResolution::OverwriteAfterConflict)
        .expect("explicit conflict resolution should produce overwrite intent");
    let result = service
        .save(overwrite, CancellationToken::new())
        .await
        .expect("explicit overwrite should succeed");
    conflicted
        .save_succeeded(result)
        .expect("overwrite result should advance the baseline");
    assert_eq!(provider.snapshot().0, "mine again");
    assert_eq!(
        provider.snapshot().2,
        Some(WriteTextStrategy::ExplicitOverwrite)
    );
}

#[tokio::test]
async fn file_editor_service_preserves_crlf_and_bom_when_saving() {
    let initial = "\u{feff}first\r\nsecond";
    let edited = "\u{feff}first\r\nsecond\nthird";
    let provider = Arc::new(MemoryFileProvider::new(initial));
    let service = editor_service(Arc::clone(&provider));
    let mut session = service
        .open(local_endpoint(), CancellationToken::new())
        .await
        .expect("UTF-8 with a BOM should open as a valid text document");
    let command = session
        .begin_save(edited, SaveResolution::CompareRevision)
        .expect("edited text should produce a revision-checked command");

    assert_eq!(command.content, "\u{feff}first\r\nsecond\r\nthird");
    let result = service
        .save(command, CancellationToken::new())
        .await
        .expect("the file service should receive the fully serialized text");
    session
        .save_succeeded(result)
        .expect("confirmed write should rebase the editor snapshot");

    assert_eq!(provider.snapshot().0, "\u{feff}first\r\nsecond\r\nthird");
    assert_eq!(
        detected_line_ending(&provider.snapshot().0),
        LineEnding::Crlf
    );
    assert!(!session.is_dirty(edited));
}

#[tokio::test]
async fn cancelled_open_returns_cancelled_error() {
    let provider = Arc::new(MemoryFileProvider::new("content"));
    let service = editor_service(Arc::clone(&provider));
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let result = service.open(local_endpoint(), cancellation).await;

    assert_eq!(
        result
            .expect_err("cancelled read should not open a document")
            .public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
    assert_eq!(provider.read_count(), 0);
}

#[tokio::test]
async fn unknown_save_result_requires_readback_and_is_not_retried() {
    let provider = Arc::new(MemoryFileProvider::new("before"));
    let service = editor_service(Arc::clone(&provider));
    provider.mark_next_write_unknown();
    let mut session = service
        .open(local_endpoint(), CancellationToken::new())
        .await
        .expect("file should open");
    let command = session
        .begin_save("committed but unconfirmed", SaveResolution::CompareRevision)
        .expect("dirty content should begin a guarded save");

    let error = service
        .save(command, CancellationToken::new())
        .await
        .expect_err("the simulated lost confirmation must remain unknown");
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::OutcomeUnknown
    );
    assert_eq!(provider.write_count(), 1);
    assert_eq!(provider.snapshot().0, "committed but unconfirmed");

    let readback = service
        .open(local_endpoint(), CancellationToken::new())
        .await
        .expect("the user-requested readback should reveal the committed text");
    assert_eq!(readback.saved_content(), "committed but unconfirmed");
    assert_eq!(provider.write_count(), 1);
}
