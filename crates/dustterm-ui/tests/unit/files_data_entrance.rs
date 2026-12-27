
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

use async_trait::async_trait;
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use dustterm_application::{
    AppError, AppResult, ApplicationTaskExecutor, files::FileAccessProvider,
    sessions::UiSessionBinding,
};
use dustterm_domain::{
    files::{
        DeleteTargetKind, DirectoryListing, FileEndpoint, FileEntry, FilePreview, TextDocument,
        WriteTextRequest, WriteTextResult,
    },
    identity::{HostId, PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use tokio::{runtime::Runtime, sync::Notify};
use tokio_util::sync::CancellationToken;

use super::{FilesPane, action_test_support as support};

impl FilesPane {
    pub(crate) fn is_active_for_test(&self) -> bool {
        self.active
    }

    fn set_motion_allowed_for_test(&mut self, allowed: bool) {
        self.motion_allowed_for_test = Some(allowed);
    }
}

struct GatedListingProvider {
    gated_endpoint: FileEndpoint,
    listing: MutexOptionListing,
    gate: Arc<Notify>,
    started: AtomicUsize,
}

type MutexOptionListing = std::sync::Mutex<Option<DirectoryListing>>;

impl GatedListingProvider {
    fn new(
        gated_endpoint: FileEndpoint,
        listing: Option<DirectoryListing>,
    ) -> (Arc<Self>, Arc<Notify>) {
        let gate = Arc::new(Notify::new());
        (
            Arc::new(Self {
                gated_endpoint,
                listing: std::sync::Mutex::new(listing),
                gate: gate.clone(),
                started: AtomicUsize::new(0),
            }),
            gate,
        )
    }

    fn start_count(&self) -> usize {
        self.started.load(Ordering::Acquire)
    }
}

#[async_trait]
impl FileAccessProvider for GatedListingProvider {
    fn supports(&self, _: &FileEndpoint) -> bool {
        true
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        self.started.fetch_add(1, Ordering::AcqRel);
        if endpoint != self.gated_endpoint {
            return Err(AppError::unsupported("gated provider: other endpoint"));
        }
        tokio::select! {
            _ = self.gate.notified() => {}
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("gated provider cancelled"));
            }
        }
        self.listing
            .lock()
            .expect("listing mutex")
            .clone()
            .ok_or_else(|| AppError::unsupported("gated provider: no listing"))
    }

    async fn preview_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("gated provider: no preview"))
    }

    async fn read_text_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<TextDocument> {
        Err(AppError::unsupported("gated provider: no text"))
    }

    async fn write_text_file(
        &self,
        _: CancellationToken,
        _: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        Err(AppError::unsupported("gated provider: no write"))
    }

    async fn create_directory(&self, _: CancellationToken, _: FileEndpoint) -> AppResult<()> {
        Err(AppError::unsupported("gated provider: no create"))
    }

    async fn rename(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("gated provider: no rename"))
    }

    async fn chmod(&self, _: CancellationToken, _: FileEndpoint, _: u32) -> AppResult<()> {
        Err(AppError::unsupported("gated provider: no chmod"))
    }

    async fn delete(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: DeleteTargetKind,
    ) -> AppResult<()> {
        Err(AppError::unsupported("gated provider: no delete"))
    }
}

struct NoBookmarks;

#[async_trait]
impl dustterm_application::files::FileBookmarkRepository for NoBookmarks {
    async fn list(
        &self,
        _: CancellationToken,
        _: dustterm_domain::files::BookmarkTarget,
    ) -> AppResult<Vec<dustterm_domain::files::FileBookmark>> {
        Ok(Vec::new())
    }

    async fn set(
        &self,
        _: CancellationToken,
        _: dustterm_domain::files::FileBookmark,
        _: bool,
    ) -> AppResult<Vec<dustterm_domain::files::FileBookmark>> {
        Err(AppError::unsupported("gated provider: no bookmarks"))
    }
}

struct NoTransfers;

#[async_trait]
impl dustterm_application::transfers::TransferBackend for NoTransfers {
    fn supports(&self, _: &dustterm_domain::files::TransferRequest) -> bool {
        false
    }

    async fn execute(
        &self,
        _: dustterm_application::transfers::TransferExecutionContext,
    ) -> Result<
        dustterm_application::transfers::TransferExecutionResult,
        dustterm_application::transfers::TransferExecutionError,
    > {
        panic!("gated entrance fixture must not execute transfers")
    }
}

fn gated_pane_fixture(
    app: &mut TestAppContext,
    gated_endpoint: FileEndpoint,
    listing: Option<DirectoryListing>,
) -> (
    Runtime,
    Entity<FilesPane>,
    Arc<GatedListingProvider>,
    Arc<Notify>,
) {
    app.update(gpui_kit::init);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let (provider, gate) = GatedListingProvider::new(gated_endpoint.clone(), listing);
    let files = dustterm_application::files::FileService::new(
        vec![provider.clone()],
        Arc::new(NoBookmarks),
    )
    .expect("gated file service");
    let transfers = dustterm_application::transfers::TransferService::new(
        vec![Arc::new(NoTransfers)],
        runtime.handle().clone(),
        dustterm_application::transfers::TransferQueueOptions::default(),
    )
    .expect("transfer service");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let pane = app.update(|cx| {
        cx.new(|_| {
            let mut pane = FilesPane::new(
                files,
                transfers,
                executor,
                crate::features::files::FileTargetNameLookup::default(),
                gated_endpoint.clone(),
            );
            pane.initialized = true;
            pane
        })
    });
    (runtime, pane, provider, gate)
}

fn binding() -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        session_generation: 1,
    }
}

fn pane_binding(tab_id: &TabId, session: &str, pane: &str) -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::parse(session).expect("valid session identity"),
        owner: SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: PaneId::parse(pane).expect("valid pane identity"),
        },
        session_generation: 1,
    }
}

fn assert_same_tab_different_panes(a: &UiSessionBinding, b: &UiSessionBinding) {
    let (
        SessionOwner::Ui {
            tab_id: tab_a,
            pane_id: pane_a,
        },
        SessionOwner::Ui {
            tab_id: tab_b,
            pane_id: pane_b,
        },
    ) = (&a.owner, &b.owner)
    else {
        panic!("pane switch fixtures must be UI-owned sessions");
    };
    assert_eq!(tab_a, tab_b, "pane switch must stay inside one Tab");
    assert_ne!(pane_a, pane_b, "pane switch must target different panes");
    assert_ne!(
        a.session_id, b.session_id,
        "different panes must carry different terminal sessions"
    );
}

fn seed_listing(
    fixture: &support::FilesPaneFixture,
    endpoint: &FileEndpoint,
    entries: Vec<FileEntry>,
) {
    *fixture
        .mutations
        .directory_listing
        .lock()
        .expect("listing mutex") = Some(DirectoryListing {
        directory: endpoint.clone(),
        entries,
    });
}

fn wait_for_listing(
    app: &mut TestAppContext,
    runtime: &Runtime,
    pane: &Entity<FilesPane>,
    endpoint: &FileEndpoint,
) {
    for _ in 0..4_000 {
        app.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
        let loaded = pane.read_with(app, |pane, _| {
            pane.panels[1]
                .listing
                .as_ref()
                .is_some_and(|listing| &listing.directory == endpoint)
                && !pane.panels[1].loading
        });
        if loaded {
            return;
        }
    }
    panic!("directory listing was not published: {endpoint:?}");
}

fn wait_for_error(app: &mut TestAppContext, runtime: &Runtime, pane: &Entity<FilesPane>) {
    for _ in 0..4_000 {
        app.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
        let failed = pane.read_with(app, |pane, _| {
            !pane.panels[1].loading && pane.panels[1].directory_error.is_some()
        });
        if failed {
            return;
        }
    }
    panic!("directory error was not published");
}

#[gpui_kit::test]
fn new_host_first_success_consumes_entrance_without_refresh_or_follow_replay(
    app: &mut TestAppContext,
) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host_a = HostId::new();
    let host_b = HostId::new();
    let a = support::remote_endpoint(&host_a, "/a");
    let b = support::remote_endpoint(&host_b, "/b");
    let b_other = support::remote_endpoint(&host_b, "/b/other");
    let b_follow = support::remote_endpoint(&host_b, "/b/follow");
    let bind = binding();

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });

    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(bind.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    assert_eq!(
        fixture
            .mutations
            .list_directory
            .load(std::sync::atomic::Ordering::Acquire),
        1,
        "establishing the baseline must perform exactly one directory read"
    );
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(
                pane.data_entrance.opacity(Instant::now()),
                1.0,
                "initial target establishment must not animate"
            );
        })
    });

    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(bind.clone()), cx);
            assert!(
                pane.data_entrance.awaiting_result(),
                "a new SSH host must arm exactly one entrance before its first result"
            );
        })
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(
                !pane.data_entrance.awaiting_result(),
                "a new SSH host's first success must consume the entrance"
            );
        })
    });

    app.update(|cx| {
        pane.update(cx, |pane, cx| pane.load_panel(1, cx));
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
        })
    });

    let reads_before_preserve = fixture
        .mutations
        .list_directory
        .load(std::sync::atomic::Ordering::Acquire);
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b_other), None, Some(bind.clone()), cx);
        })
    });
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
        })
    });
    assert_eq!(
        fixture
            .mutations
            .list_directory
            .load(std::sync::atomic::Ordering::Acquire),
        reads_before_preserve,
        "preserving a manual path must not issue another directory read"
    );

    seed_listing(&fixture, &b_follow, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_follow_terminal_directory(true, cx);
            pane.set_current_terminal_target(Some(b_follow.clone()), None, Some(bind), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &b_follow);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
        })
    });
}

#[gpui_kit::test]
fn pane_switch_changed_directory_arms_once_without_same_path_replay(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host = HostId::new();
    let a = support::remote_endpoint(&host, "/a");
    let b = support::remote_endpoint(&host, "/b");
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-pane-a", "pane-a");
    let binding_b = pane_binding(&tab_id, "session-pane-b", "pane-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_a.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    app.update(|cx| pane.update(cx, |pane, cx| pane.set_follow_terminal_directory(true, cx)));

    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(binding_b.clone()), cx);
            assert!(
                pane.data_entrance.awaiting_result(),
                "a pane switch with a different cwd must arm one entrance"
            );
        })
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(
                !pane.data_entrance.awaiting_result(),
                "the new pane directory's first success must consume the entrance"
            );
        })
    });

    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_a), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
        })
    });

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_b), cx);
            assert!(
                !pane.data_entrance.awaiting_result(),
                "a pane switch at the same cwd must not replay the data entrance"
            );
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
}

#[gpui_kit::test]
fn same_pane_follow_cancels_pending_pane_switch_entrance(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host = HostId::new();
    let a = support::remote_endpoint(&host, "/a");
    let b = support::remote_endpoint(&host, "/b");
    let c = support::remote_endpoint(&host, "/c");
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-follow-a", "pane-follow-a");
    let binding_b = pane_binding(&tab_id, "session-follow-b", "pane-follow-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_a), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    app.update(|cx| pane.update(cx, |pane, cx| pane.set_follow_terminal_directory(true, cx)));

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(binding_b.clone()), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });

    seed_listing(&fixture, &c, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(c.clone()), None, Some(binding_b), cx);
            assert!(
                !pane.data_entrance.awaiting_result(),
                "a normal same-pane cwd follow must cancel the pending pane-switch entrance"
            );
        })
    });
    wait_for_listing(app, runtime, &pane, &c);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });
}

#[gpui_kit::test]
fn hidden_success_consumes_entrance_without_replay_on_reshow(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host_a = HostId::new();
    let host_b = HostId::new();
    let a = support::remote_endpoint(&host_a, "/a");
    let b = support::remote_endpoint(&host_b, "/b");
    let bind = binding();

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(bind.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);

    app.update(|cx| pane.update(cx, |pane, cx| pane.set_active(false, cx)));
    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(bind), cx);
            assert!(
                pane.data_entrance.awaiting_result(),
                "hidden target change still keeps the entrance waiting for its own result"
            );
        })
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.active);
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(
                pane.data_entrance.opacity(Instant::now()),
                1.0,
                "hidden success must consume the entrance without starting a frame loop"
            );
        })
    });

    app.update(|cx| pane.update(cx, |pane, cx| pane.set_active(true, cx)));
    app.update(|cx| pane.update(cx, |pane, cx| pane.load_panel(1, cx)));
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(pane.active);
            assert_eq!(
                pane.data_entrance.opacity(Instant::now()),
                1.0,
                "reshow refresh must not replay data already consumed while hidden"
            );
        })
    });
}

#[gpui_kit::test]
fn failure_keeps_entrance_armed_for_retry_success(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host_a = HostId::new();
    let host_b = HostId::new();
    let a = support::remote_endpoint(&host_a, "/a");
    let b = support::remote_endpoint(&host_b, "/b");
    let bind = binding();

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(bind.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(bind), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    wait_for_error(app, runtime, &pane);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(
                pane.data_entrance.awaiting_result(),
                "a failed read must not consume the target's entrance"
            );
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });

    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| pane.update(cx, |pane, cx| pane.retry_panel_load(1, cx)));
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(
                !pane.data_entrance.awaiting_result(),
                "retry success must consume the still-current target entrance"
            );
        })
    });
}

#[gpui_kit::test]
fn stale_epoch_and_unavailable_target_do_not_start_entrance(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host_a = HostId::new();
    let host_b = HostId::new();
    let a = support::remote_endpoint(&host_a, "/a");
    let b = support::remote_endpoint(&host_b, "/b");
    let bind = binding();

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(bind.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);

    let stale_epoch = app.update(|cx| pane.update(cx, |pane, _| pane.data_entrance.epoch()));
    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(bind), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.ready(stale_epoch, Instant::now(), true));
            assert!(pane.data_entrance.awaiting_result());
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(None, None, None, cx);
        })
    });
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });
}

#[gpui_kit::test]
fn pane_switch_to_displayed_directory_skips_reread_and_entrance(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host = HostId::new();
    let manual = support::remote_endpoint(&host, "/manual");
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-display-a", "pane-display-a");
    let binding_b = pane_binding(&tab_id, "session-display-b", "pane-display-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    seed_listing(&fixture, &manual, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(manual.clone()), None, Some(binding_a), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &manual);
    let reads_after_display = fixture
        .mutations
        .list_directory
        .load(std::sync::atomic::Ordering::Acquire);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_follow_terminal_directory(true, cx);
            pane.set_current_terminal_target(Some(manual.clone()), None, Some(binding_b), cx);
            assert!(
                !pane.data_entrance.awaiting_result(),
                "switching to an already displayed directory must not arm an entrance"
            );
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });
    assert_eq!(
        fixture
            .mutations
            .list_directory
            .load(std::sync::atomic::Ordering::Acquire),
        reads_after_display,
        "the displayed directory must not be read again on a same-path pane switch"
    );
    assert_eq!(
        pane.read_with(app, |pane, _| pane.panels[1].endpoint.clone()),
        manual
    );
}

#[gpui_kit::test]
fn manual_drill_cancels_armed_entrance_before_its_own_success(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host = HostId::new();
    let a = support::remote_endpoint(&host, "/a");
    let b = support::remote_endpoint(&host, "/b");
    let manual = support::remote_endpoint(&host, "/manual");
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-drill-a", "pane-drill-a");
    let binding_b = pane_binding(&tab_id, "session-drill-b", "pane-drill-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
            pane.set_motion_allowed_for_test(true);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_a), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    app.update(|cx| pane.update(cx, |pane, cx| pane.set_follow_terminal_directory(true, cx)));

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(binding_b.clone()), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    seed_listing(&fixture, &manual, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.open_endpoint_on_side(1, manual.clone(), cx);
            assert!(
                !pane.data_entrance.awaiting_result(),
                "a manual drill must disarm the pending pane-switch entrance"
            );
        })
    });
    wait_for_listing(app, runtime, &pane, &manual);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert_eq!(
                pane.data_entrance.opacity(Instant::now()),
                1.0,
                "the manual drill's own success must not animate"
            );
        })
    });

    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.open_endpoint_on_side(1, b.clone(), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });
}

#[gpui_kit::test]
fn follow_failure_then_disable_disarms_before_plain_refresh(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host = HostId::new();
    let a = support::remote_endpoint(&host, "/a");
    let b = support::remote_endpoint(&host, "/b");
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-fail-a", "pane-fail-a");
    let binding_b = pane_binding(&tab_id, "session-fail-b", "pane-fail-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
            pane.set_motion_allowed_for_test(true);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_a), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    app.update(|cx| pane.update(cx, |pane, cx| pane.set_follow_terminal_directory(true, cx)));

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(binding_b), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    wait_for_error(app, runtime, &pane);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(
                pane.data_entrance.awaiting_result(),
                "a failed follow read must not consume the entrance"
            );
            assert!(pane.terminal_directory_follow_generation.is_none());
        })
    });

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_follow_terminal_directory(false, cx);
            assert!(
                !pane.data_entrance.awaiting_result(),
                "disabling follow must disarm even after the request receipt already cleared it"
            );
        })
    });

    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| pane.update(cx, |pane, cx| pane.retry_panel_load(1, cx)));
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert_eq!(
                pane.data_entrance.opacity(Instant::now()),
                1.0,
                "a plain refresh after disarm must not replay the entrance"
            );
        })
    });
}

#[gpui_kit::test]
fn tree_mode_entrance_fades_data_layer_too(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |_| {});
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host_a = HostId::new();
    let host_b = HostId::new();
    let a = support::remote_endpoint(&host_a, "/a");
    let b = support::remote_endpoint(&host_b, "/b");
    let bind = binding();

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
            pane.set_motion_allowed_for_test(true);
        })
    });
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(bind.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    app.update(|cx| pane.update(cx, |pane, cx| pane.toggle_tree_view(cx)));

    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(bind), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(
                pane.started_entrances_for_test == 1,
                "tree mode must play the same entrance as the list mode, got {}",
                pane.started_entrances_for_test
            );
        })
    });
}

fn pump_until(
    app: &mut TestAppContext,
    runtime: &Runtime,
    pane: &Entity<FilesPane>,
    until: impl Fn(&FilesPane) -> bool,
    what: &str,
) {
    for _ in 0..4_000 {
        app.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
        if pane.read_with(app, |pane, _| until(pane)) {
            return;
        }
    }
    panic!("timed out waiting for: {what}");
}

#[gpui_kit::test]
fn disabling_follow_never_cancels_in_flight_manual_same_directory_refresh(
    app: &mut TestAppContext,
) {
    let host = HostId::new();
    let dir = support::remote_endpoint(&host, "/shared");
    let (runtime, pane, provider, gate) = gated_pane_fixture(
        app,
        dir.clone(),
        Some(DirectoryListing {
            directory: dir.clone(),
            entries: Vec::new(),
        }),
    );
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-manual-a", "pane-manual-a");
    let binding_b = pane_binding(&tab_id, "session-manual-b", "pane-manual-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(dir.clone()), None, Some(binding_a), cx);
        })
    });
    gate.notify_one();
    pump_until(
        app,
        &runtime,
        &pane,
        |pane| {
            pane.panels[1]
                .listing
                .as_ref()
                .is_some_and(|listing| listing.directory == dir)
                && !pane.panels[1].loading
        },
        "initial /shared listing",
    );
    let reads_after_baseline = provider.start_count();

    app.update(|cx| pane.update(cx, |pane, cx| pane.load_panel(1, cx)));
    pump_until(
        app,
        &runtime,
        &pane,
        |pane| pane.panels[1].loading && pane.panels[1].requested_endpoint.as_ref() == Some(&dir),
        "manual refresh in flight",
    );
    assert_eq!(
        provider.start_count(),
        reads_after_baseline + 1,
        "the manual refresh must issue exactly one new read"
    );

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_follow_terminal_directory(true, cx);
            pane.set_current_terminal_target(Some(dir.clone()), None, Some(binding_b), cx);
            assert!(
                !pane.data_entrance.awaiting_result(),
                "switching to the displayed directory must not arm an entrance"
            );
        })
    });
    assert_eq!(
        provider.start_count(),
        reads_after_baseline + 1,
        "the displayed directory must not be read again on a same-path pane switch"
    );

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_follow_terminal_directory(false, cx);
            assert!(
                pane.panels[1].loading,
                "disabling follow must not cancel the user's in-flight manual refresh"
            );
            assert_eq!(
                pane.panels[1].requested_endpoint.as_ref(),
                Some(&dir),
                "the manual refresh keeps its request identity"
            );
        })
    });

    gate.notify_one();
    pump_until(
        app,
        &runtime,
        &pane,
        |pane| {
            !pane.panels[1].loading
                && pane.panels[1]
                    .listing
                    .as_ref()
                    .is_some_and(|listing| listing.directory == dir)
        },
        "manual refresh completion after follow disabled",
    );
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
            assert_eq!(provider.start_count(), reads_after_baseline + 1);
        })
    });
}

#[gpui_kit::test]
fn disabling_follow_still_cancels_follow_initiated_same_directory_read(app: &mut TestAppContext) {
    let host = HostId::new();
    let a = support::remote_endpoint(&host, "/a");
    let b = support::remote_endpoint(&host, "/b");
    let (runtime, pane, provider, gate) = gated_pane_fixture(
        app,
        a.clone(),
        Some(DirectoryListing {
            directory: a.clone(),
            entries: Vec::new(),
        }),
    );
    let tab_id = TabId::new();
    let binding_a = pane_binding(&tab_id, "session-follow-a", "pane-follow-a");
    let binding_b = pane_binding(&tab_id, "session-follow-b", "pane-follow-b");
    assert_same_tab_different_panes(&binding_a, &binding_b);

    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_compact_layout(true, cx);
            pane.set_active(true, cx);
        })
    });
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(binding_a), cx);
        })
    });
    gate.notify_one();
    pump_until(
        app,
        &runtime,
        &pane,
        |pane| {
            pane.panels[1]
                .listing
                .as_ref()
                .is_some_and(|listing| listing.directory == a)
                && !pane.panels[1].loading
        },
        "initial /a listing",
    );

    app.update(|cx| pane.update(cx, |pane, cx| pane.set_follow_terminal_directory(true, cx)));
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(binding_b), cx);
            assert!(pane.data_entrance.awaiting_result());
        })
    });
    pump_until(
        app,
        &runtime,
        &pane,
        |pane| pane.panels[1].loading && pane.panels[1].requested_endpoint.as_ref() == Some(&b),
        "follow read to /b in flight",
    );
    let token = pane.read_with(app, |pane, _| {
        pane.panels[1]
            .root_request_cancellation
            .as_ref()
            .expect("in-flight read owns a token")
            .cancellation
            .clone()
    });
    assert!(!token.is_cancelled());

    app.update(|cx| pane.update(cx, |pane, cx| pane.set_follow_terminal_directory(false, cx)));
    assert!(
        token.is_cancelled(),
        "disabling follow must cancel the follow-initiated read"
    );
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.panels[1].loading);
            assert!(pane.terminal_directory_follow_generation.is_none());
            assert_eq!(pane.panels[1].endpoint, a, "committed listing is preserved");
            assert!(
                !pane.data_entrance.awaiting_result(),
                "disarm accompanies the cancellation"
            );
        })
    });
    pump_until(
        app,
        &runtime,
        &pane,
        |_pane| provider.start_count() > 1,
        "cancelled provider call observed",
    );
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert_eq!(
                pane.panels[1]
                    .listing
                    .as_ref()
                    .map(|listing| listing.directory.clone()),
                Some(a.clone()),
                "late cancelled receipt must not change the directory"
            );
        })
    });
}

#[gpui_kit::test]
fn central_file_workspace_never_arms_compact_entrance(app: &mut TestAppContext) {
    let local = FileEndpoint::Local {
        path: PathBuf::from("C:\\work"),
    };
    let fixture = support::entity_fixture(app, local, |pane| {
        pane.file_workspace_layout = true;
        pane.compact_layout = false;
    });
    let runtime = &fixture.runtime;
    let pane = fixture.pane.clone();
    let host_a = HostId::new();
    let host_b = HostId::new();
    let a = support::remote_endpoint(&host_a, "/a");
    let b = support::remote_endpoint(&host_b, "/b");
    let bind = binding();

    app.update(|cx| pane.update(cx, |pane, cx| pane.set_active(true, cx)));
    seed_listing(&fixture, &a, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(a.clone()), None, Some(bind.clone()), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &a);
    seed_listing(&fixture, &b, Vec::new());
    app.update(|cx| {
        pane.update(cx, |pane, cx| {
            pane.set_current_terminal_target(Some(b.clone()), None, Some(bind), cx);
        })
    });
    wait_for_listing(app, runtime, &pane, &b);
    app.update(|cx| {
        pane.update(cx, |pane, _| {
            assert!(!pane.data_entrance.awaiting_result());
            assert_eq!(pane.data_entrance.opacity(Instant::now()), 1.0);
        })
    });
}
