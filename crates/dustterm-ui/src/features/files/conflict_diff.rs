//! What a transfer would change in a file that the target already has.

use std::time::Duration;

use dustterm_application::{
    AppResult, PublicErrorCode,
    files::{FileService, MAX_TEXT_FILE_READ_BYTES},
};
use dustterm_domain::files::{FileEndpoint, LineEnding, TransferKind};
use gpui_kit::{
    AppContext as _, Context, Entity,
    component::diff::{DiffFile, DiffMode, DiffState},
};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{FilesPane, PendingTransferConflict, TransferConflictKind, localized_error};
use crate::locale;

/// Very different files take long to compare; after this time the result is less exact.
const COMPARE_TIME: Duration = Duration::from_secs(2);
const UNCHANGED_LINES: usize = 3;

/// The open view. Dropping it stops the reading.
pub(super) struct ConflictDiff {
    /// Place among the conflicts that can be shown.
    pub(super) position: usize,
    pub(super) content: ConflictDiffContent,
    _stop: DropGuard,
}

pub(super) enum ConflictDiffContent {
    Loading,
    Changes {
        state: Entity<DiffState>,
        added: usize,
        removed: usize,
        line_endings_differ: bool,
    },
    /// Nothing to show, and why.
    Message(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Comparison {
    Identical,
    /// A Windows and a Linux copy of the same text.
    OnlyLineEndings,
    OnlyInvisible,
    TooLarge,
    Changes {
        patch: String,
        line_endings_differ: bool,
    },
}

impl PendingTransferConflict {
    /// Folders and names used twice in one batch have no two files to compare.
    pub(super) fn comparable(&self) -> Vec<(FileEndpoint, FileEndpoint)> {
        self.conflict_items()
            .filter(|(request, kind)| {
                *kind == TransferConflictKind::Existing && request.kind == TransferKind::File
            })
            .map(|(request, _)| (request.destination.clone(), request.source.clone()))
            .collect()
    }
}

impl FilesPane {
    pub(super) fn show_conflict_diff(&mut self, position: usize, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_transfer_conflict.as_mut() else {
            return;
        };
        let Some((target, source)) = pending.comparable().into_iter().nth(position) else {
            return;
        };
        let cancellation = CancellationToken::new();
        pending.diff = Some(ConflictDiff {
            position,
            content: ConflictDiffContent::Loading,
            _stop: cancellation.clone().drop_guard(),
        });
        let files = self.files.clone();
        let executor = self.executor.clone();
        let reading = cancellation.clone();
        let name = super::endpoint_name(&target).unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let texts = executor
                .run_cancellable(reading, move |cancellation| async move {
                    read_both(&files, cancellation, target, source).await
                })
                .await;
            let result = match texts {
                Ok(None) => Ok(Comparison::TooLarge),
                Ok(Some((old, new))) => Ok(cx
                    .background_spawn(async move { compare(&name, &old, &new) })
                    .await),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |pane, cx| {
                if cancellation.is_cancelled() {
                    return;
                }
                let content = content(result, cx);
                if let Some(diff) = pane
                    .pending_transfer_conflict
                    .as_mut()
                    .and_then(|pending| pending.diff.as_mut())
                {
                    diff.content = content;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Returns to the choice of what to do. False when no differences are shown.
    pub(super) fn close_conflict_diff(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = self
            .pending_transfer_conflict
            .as_mut()
            .is_some_and(|pending| pending.diff.take().is_some());
        if closed {
            cx.notify();
        }
        closed
    }
}

fn content(result: AppResult<Comparison>, cx: &mut Context<FilesPane>) -> ConflictDiffContent {
    let message = match result {
        Ok(Comparison::Identical) => locale::text("Both files are identical.").to_string(),
        Ok(Comparison::OnlyLineEndings) => locale::text(
            "The text is the same. Only the line endings differ (Windows CRLF and Linux LF).",
        )
        .to_string(),
        Ok(Comparison::TooLarge) => {
            locale::text("The file is too large to compare. The limit is 10 MiB.").to_string()
        }
        Ok(Comparison::OnlyInvisible) => {
            locale::text("Only invisible characters differ.").to_string()
        }
        Ok(Comparison::Changes {
            patch,
            line_endings_differ,
        }) => match DiffFile::parse(&patch) {
            Ok(files) => {
                let added = files.iter().map(DiffFile::additions).sum();
                let removed = files.iter().map(DiffFile::deletions).sum();
                return ConflictDiffContent::Changes {
                    state: cx.new(|cx| DiffState::new(files, cx).with_mode(DiffMode::Split)),
                    added,
                    removed,
                    line_endings_differ,
                };
            }
            Err(_) => locale::text("The differences cannot be shown.").to_string(),
        },
        // Reading text refuses everything that is not a plain UTF-8 file.
        Err(error) if error.public_code() == PublicErrorCode::Unsupported => {
            locale::text("Only ordinary text files (UTF-8) can be compared.").to_string()
        }
        Err(error) => {
            let error = localized_error(&error);
            locale::text(format!("These files cannot be compared: {error}")).to_string()
        }
    };
    ConflictDiffContent::Message(message)
}

async fn read_both(
    files: &FileService,
    cancellation: CancellationToken,
    target: FileEndpoint,
    source: FileEndpoint,
) -> AppResult<Option<((String, LineEnding), (String, LineEnding))>> {
    let mut texts = Vec::with_capacity(2);
    for endpoint in [target, source] {
        let document = files
            .read_text_file(
                cancellation.child_token(),
                endpoint,
                MAX_TEXT_FILE_READ_BYTES,
            )
            .await?;
        if document.truncated {
            return Ok(None);
        }
        texts.push((document.content, document.line_ending));
    }
    let source = texts.pop().expect("two files were read");
    let target = texts.pop().expect("two files were read");
    Ok(Some((target, source)))
}

pub(super) fn compare(
    name: &str,
    (old, old_ending): &(String, LineEnding),
    (new, new_ending): &(String, LineEnding),
) -> Comparison {
    if old == new {
        return Comparison::Identical;
    }
    let line_endings_differ = old.contains('\n') && new.contains('\n') && old_ending != new_ending;
    let (old, new) = (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
    if old == new {
        return Comparison::OnlyLineEndings;
    }
    let (old, new) = (visible(&old), visible(&new));
    if old == new {
        return Comparison::OnlyInvisible;
    }
    let file = patch_name(name);
    let patch = similar::TextDiff::configure()
        .timeout(COMPARE_TIME)
        .diff_lines(old.as_str(), new.as_str())
        .unified_diff()
        .context_radius(UNCHANGED_LINES)
        .header(&format!("a/{file}"), &format!("b/{file}"))
        .to_string();
    Comparison::Changes {
        patch,
        line_endings_differ,
    }
}

/// Control characters have pictures in Unicode, such as ␛ for ESC. As they are, they would not be
/// seen, and a lone CR would also break the lines of the patch.
fn visible(text: &str) -> String {
    text.chars()
        .map(|character| match character {
            '\n' | '\t' => character,
            '\0'..='\x1f' => char::from_u32(0x2400 + character as u32).unwrap_or(character),
            '\x7f' => '␡',
            _ => character,
        })
        .collect()
}

/// The patch only needs the ending, which gives the syntax colours. A real name could hold
/// characters with a meaning in a patch.
fn patch_name(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ending))
            if !ending.is_empty() && ending.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            format!("file.{ending}")
        }
        _ => "file".to_owned(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/files_conflict_diff.rs"]
mod tests;
