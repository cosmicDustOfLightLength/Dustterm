//! Fixes the selection and prepares files for dragging out on Windows.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use futures::{channel::oneshot, executor::block_on};
use gpui_kit::{
    Context, DeferredFileDrag, DeferredFileDragProvider, ExternalDragPayload,
    ExternalFileDescriptor, ExternalFileDragOutcome, ExternalFileDragOwner, FileDragPaths,
    PreparedExternalFileDrag,
};
use dustterm_application::{
    ApplicationTaskExecutor, PublicErrorCode,
    files::{
        FileService,
        drag_manifest::{DragManifest, build_drag_manifest, validate_prepared_drag_manifest},
        drag_out::{DragOutSession, DragOutSource, prepare_drag_out_observed_for_origin},
    },
    transfers::{TransferOrigin, TransferService},
};
use dustterm_domain::files::{FileEndpoint, FileEntryKind, TransferKind};
use tokio_util::sync::CancellationToken;

use super::super::{FilesPane, endpoint_name, localized_error, valid_item_name};
use super::{
    DropDirectorySnapshot, FileTransferDrag, drop_directory_is_current,
    endpoint_is_same_or_descendant,
};
use crate::locale;

struct DragPreparation {
    files: FileService,
    transfers: TransferService,
    executor: ApplicationTaskExecutor,
    sources: Vec<DragOutSource>,
    origin: TransferOrigin,
}

struct DragProvider {
    preparation: DragPreparation,
    cancellation: CancellationToken,
    staging: Arc<Mutex<Option<Arc<DragOutSession>>>>,
    uncertain: Arc<AtomicBool>,
    manifest: OnceLock<Result<Arc<DragManifest>, String>>,
    completion: Mutex<Option<oneshot::Sender<DragCompletion>>>,
}

struct DragCompletion {
    outcome: ExternalFileDragOutcome,
    preserved_directory: Option<PathBuf>,
}

struct DragOwner(Arc<DragOutSession>);

impl ExternalFileDragOwner for DragOwner {
    fn preserve(&self) {
        self.0.preserve();
    }
}

impl DeferredFileDragProvider for DragProvider {
    fn describe(&self) -> Result<Vec<ExternalFileDescriptor>, String> {
        let manifest = self.manifest()?;
        Ok(manifest
            .entries
            .iter()
            .map(|entry| {
                ExternalFileDescriptor::new(
                    entry.relative_path.clone(),
                    entry.kind == TransferKind::Directory,
                    entry.size,
                    entry.root_index,
                )
            })
            .collect())
    }

    fn prepare(&self) -> Result<PreparedExternalFileDrag, String> {
        let DragPreparation {
            files,
            transfers,
            executor,
            sources,
            origin,
        } = &self.preparation;
        let manifest = self.manifest()?;
        let files = files.clone();
        let transfers = transfers.clone();
        let sources = sources.clone();
        let origin = origin.clone();
        let staging = self.staging.clone();
        let observed_staging = staging.clone();
        let uncertain = self.uncertain.clone();
        let observed_uncertain = uncertain.clone();
        let prepared = block_on(executor.run_cancellable(
            self.cancellation.clone(),
            move |cancellation| async move {
                let result = prepare_drag_out_observed_for_origin(
                    files.clone(),
                    transfers,
                    cancellation.clone(),
                    sources,
                    origin,
                    move |owner| {
                        if observed_uncertain.load(Ordering::Acquire) {
                            owner.preserve();
                        }
                        *staging.lock().unwrap_or_else(|error| error.into_inner()) = Some(owner);
                    },
                )
                .await;
                if uncertain.load(Ordering::Acquire) {
                    let session = observed_staging
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone();
                    if let Some(session) = session {
                        session.retain_unknown().await;
                    }
                }
                let prepared = result?;
                validate_prepared_drag_manifest(files, cancellation, &manifest, &prepared.paths)
                    .await?;
                Ok(prepared)
            },
        ))
        .map_err(|error| {
            if error.public_code() == PublicErrorCode::OutcomeUnknown
                && let Some(session) = self
                    .staging
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .as_ref()
            {
                session.preserve();
            }
            localized_error(&error)
        })?;
        Ok(PreparedExternalFileDrag::new(
            FileDragPaths::new(prepared.paths),
            Arc::new(DragOwner(prepared.session)),
        ))
    }

    fn cancel(&self) {
        self.cancellation.cancel();
    }

    fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    fn finish(&self, outcome: ExternalFileDragOutcome) {
        if matches!(outcome, ExternalFileDragOutcome::OutcomeUnknown) {
            self.uncertain.store(true, Ordering::Release);
        }
        let session = self
            .staging
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let mut outcome = outcome;
        if let Some(session) = session.as_ref() {
            let session = session.clone();
            let unknown = matches!(outcome, ExternalFileDragOutcome::OutcomeUnknown)
                || session.is_uncertain();
            if unknown {
                session.preserve();
            }
            let result = block_on(self.preparation.executor.run(move |_| async move {
                if unknown {
                    session.retain_unknown().await;
                    Ok(())
                } else {
                    session.cleanup().await
                }
            }));
            if let Err(error) = result {
                outcome = ExternalFileDragOutcome::Failed(localized_error(&error));
            }
        }
        let preserved_directory = session
            .as_ref()
            .filter(|session| session.is_preserved())
            .map(|session| session.directory());
        if let Some(sender) = self
            .completion
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = sender.send(DragCompletion {
                outcome,
                preserved_directory,
            });
        }
    }
}

impl DragProvider {
    fn manifest(&self) -> Result<Arc<DragManifest>, String> {
        self.manifest
            .get_or_init(|| {
                let DragPreparation {
                    files,
                    executor,
                    sources,
                    ..
                } = &self.preparation;
                let files = files.clone();
                let sources = sources.clone();
                block_on(executor.run_cancellable(
                    self.cancellation.clone(),
                    move |cancellation| async move {
                        build_drag_manifest(files, cancellation, sources)
                            .await
                            .map(Arc::new)
                    },
                ))
                .map_err(|error| localized_error(&error))
            })
            .clone()
    }
}

impl FilesPane {
    pub(in crate::features::files) fn external_drag_payload(
        &mut self,
        drag: &FileTransferDrag,
        cx: &mut Context<Self>,
    ) -> Option<ExternalDragPayload> {
        if std::env::var_os("DUSTTERM_EXTERNAL_DRAG_DIAGNOSTICS").is_some_and(|value| value == "1")
        {
            eprintln!("DUSTTERM_EXTERNAL_DRAG payload_requested");
        }
        let panel = self.panels.get(drag.source_side)?;
        if self.transfer_submission_busy
            || !drop_directory_is_current(
                &drag.source_directory,
                drag.source_generation,
                DropDirectorySnapshot {
                    endpoint: &panel.endpoint,
                    generation: panel.generation,
                    loading: panel.loading,
                    listing_directory: panel.listing.as_ref().map(|listing| &listing.directory),
                },
            )
        {
            self.status =
                Some(locale::text("The source folder changed. Refresh and try again.").to_string());
            cx.notify();
            return None;
        }
        let mut sources = Vec::with_capacity(drag.entries().len());
        let mut local_paths = Vec::with_capacity(drag.entries().len());
        let source_is_local = matches!(drag.source_directory, FileEndpoint::Local { .. });
        for entry in drag.entries() {
            let kind = match entry.kind {
                FileEntryKind::File => TransferKind::File,
                FileEntryKind::Directory => TransferKind::Directory,
                _ => {
                    self.status = Some(
                        locale::text("Only regular files and folders can be dragged out.")
                            .to_string(),
                    );
                    cx.notify();
                    return None;
                }
            };
            if !valid_item_name(&entry.name)
                || endpoint_name(&entry.endpoint).as_deref() != Some(entry.name.as_str())
                || !endpoint_is_same_or_descendant(&entry.endpoint, &drag.source_directory)
            {
                self.status = Some(
                    locale::text("The dragged item changed. Refresh and try again.").to_string(),
                );
                cx.notify();
                return None;
            }
            if source_is_local {
                let FileEndpoint::Local { path } = &entry.endpoint else {
                    return None;
                };
                if !path.is_absolute() {
                    return None;
                }
                local_paths.push((path.clone(), kind == TransferKind::Directory));
            } else {
                sources.push(DragOutSource {
                    endpoint: entry.endpoint.clone(),
                    name: entry.name.clone(),
                    kind,
                    external_target_lease: self.external_target_lease_for_endpoint(&entry.endpoint),
                });
            }
        }
        if drag.entries().is_empty() {
            return None;
        }
        let origin = self.transfer_origin.clone();
        if !source_is_local && origin.is_none() {
            return None;
        }
        if std::env::var_os("DUSTTERM_EXTERNAL_DRAG_DIAGNOSTICS").is_some_and(|value| value == "1")
        {
            eprintln!("DUSTTERM_EXTERNAL_DRAG payload_ready");
        }
        self.drag_out_generation = self.drag_out_generation.wrapping_add(1);
        let generation = self.drag_out_generation;
        let completion_origin = origin.clone();
        let waiting = if source_is_local {
            None
        } else {
            self.queue.history_expanded = true;
            let message = locale::text("Preparing files…").to_string();
            self.status = Some(message.clone());
            Some(message)
        };
        let (sender, receiver) = oneshot::channel::<DragCompletion>();
        cx.spawn(async move |this, cx| {
            if let Ok(completion) = receiver.await {
                let _ = cx.update(|app| this.update(app, |pane, cx| {
                    if pane.drag_out_generation != generation || pane.transfer_origin != completion_origin { return; }
                    match completion.outcome {
                        ExternalFileDragOutcome::Cancelled => {
                            if let Some(path) = completion.preserved_directory {
                                pane.status = Some(locale::text(format!("Drag cancelled. Staged files are retained at {}", path.display())).to_string());
                            } else if waiting.is_some() && pane.status == waiting { pane.status = None; }
                        }
                        ExternalFileDragOutcome::Completed => {
                            if waiting.is_some() && pane.status == waiting { pane.status = None; }
                        }
                        ExternalFileDragOutcome::OutcomeUnknown => pane.status = Some(match completion.preserved_directory {
                            Some(path) => locale::text(format!("The target did not confirm completion. Staged files are retained at {}", path.display())).to_string(),
                            None => locale::text("The target did not confirm completion.").to_string(),
                        }),
                        ExternalFileDragOutcome::Failed(error) => pane.status = Some(match completion.preserved_directory {
                            Some(path) => locale::text(format!("{error}. Staged files are retained at {}", path.display())).to_string(),
                            None => error,
                        }),
                    }
                    cx.notify();
                }));
            }
        }).detach();
        cx.notify();
        if source_is_local {
            return Some(ExternalDragPayload::Files(
                FileDragPaths::new(local_paths).on_finished(move |outcome| {
                    let _ = sender.send(DragCompletion {
                        outcome,
                        preserved_directory: None,
                    });
                }),
            ));
        }
        let provider = Arc::new(DragProvider {
            preparation: DragPreparation {
                files: self.files.clone(),
                transfers: self.transfers.clone(),
                executor: self.executor.clone(),
                sources,
                origin: origin?,
            },
            cancellation: CancellationToken::new(),
            staging: Arc::new(Mutex::new(None)),
            uncertain: Arc::new(AtomicBool::new(false)),
            manifest: OnceLock::new(),
            completion: Mutex::new(Some(sender)),
        });
        Some(ExternalDragPayload::DeferredFiles(DeferredFileDrag(
            provider,
        )))
    }
}
