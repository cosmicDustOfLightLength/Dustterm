
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    files::{
        FileAccessProvider, FileService,
        drag_manifest::{build_drag_manifest, validate_prepared_drag_manifest},
        drag_out::DragOutSource,
    },
};
use dustterm_domain::{
    files::{
        DeleteTargetKind, DirectoryListing, FileEndpoint, FileEntry, FileEntryKind, FilePreview,
        TextDocument, TransferKind, WriteTextRequest, WriteTextResult,
    },
    identity::HostId,
};
use dustterm_infrastructure::files::{JsonFileBookmarkRepository, LocalFileProvider};
use tokio_util::sync::CancellationToken;

struct FixtureProvider {
    listings: HashMap<FileEndpoint, DirectoryListing>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl FileAccessProvider for FixtureProvider {
    fn supports(&self, endpoint: &FileEndpoint) -> bool {
        matches!(endpoint, FileEndpoint::Remote { .. })
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("fixture cancelled"));
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.listings
            .get(&endpoint)
            .cloned()
            .ok_or_else(|| AppError::not_found("fixture directory missing"))
    }

    async fn preview_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("fixture preview is unavailable"))
    }

    async fn read_text_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<TextDocument> {
        Err(AppError::unsupported("fixture read is unavailable"))
    }

    async fn write_text_file(
        &self,
        _: CancellationToken,
        _: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        Err(AppError::unsupported("fixture write is unavailable"))
    }

    async fn create_directory(&self, _: CancellationToken, _: FileEndpoint) -> AppResult<()> {
        Err(AppError::unsupported("fixture create is unavailable"))
    }

    async fn rename(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("fixture rename is unavailable"))
    }

    async fn chmod(&self, _: CancellationToken, _: FileEndpoint, _: u32) -> AppResult<()> {
        Err(AppError::unsupported("fixture chmod is unavailable"))
    }

    async fn delete(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: DeleteTargetKind,
    ) -> AppResult<()> {
        Err(AppError::unsupported("fixture delete is unavailable"))
    }
}

fn service(root: &Path, listings: Vec<(FileEndpoint, DirectoryListing)>) -> FileService {
    service_with_counter(root, listings, Arc::new(AtomicUsize::new(0)))
}

fn service_with_counter(
    root: &Path,
    listings: Vec<(FileEndpoint, DirectoryListing)>,
    calls: Arc<AtomicUsize>,
) -> FileService {
    FileService::new(
        vec![
            Arc::new(LocalFileProvider),
            Arc::new(FixtureProvider {
                listings: listings.into_iter().collect(),
                calls,
            }),
        ],
        Arc::new(JsonFileBookmarkRepository::new(root.join("config"))),
    )
    .expect("fixture providers have disjoint endpoints")
}

#[tokio::test]
async fn selected_roots_share_one_parent_directory_read() -> AppResult<()> {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    let calls = Arc::new(AtomicUsize::new(0));
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for index in 0..100 {
        let name = format!("file-{index:03}.txt");
        let path = format!("/fixture/{name}");
        entries.push(entry(&path, &name, FileEntryKind::File, Some(3)));
        sources.push(source(remote(&path), &name, TransferKind::File));
    }
    let service = service_with_counter(
        temp.path(),
        vec![listing("/fixture", entries)],
        calls.clone(),
    );
    let manifest = build_drag_manifest(service, CancellationToken::new(), sources).await?;
    assert_eq!(manifest.entries.len(), 100);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    Ok(())
}

fn remote(path: &str) -> FileEndpoint {
    FileEndpoint::remote(
        HostId::parse("manifest-test").expect("valid fixture host"),
        path,
    )
    .expect("valid remote path")
}

fn entry(path: &str, name: &str, kind: FileEntryKind, size: Option<u64>) -> FileEntry {
    FileEntry {
        endpoint: remote(path),
        name: name.to_owned(),
        kind,
        size,
        modified: None,
        permissions: None,
        is_hidden: false,
        raw: None,
    }
}

fn listing(path: &str, entries: Vec<FileEntry>) -> (FileEndpoint, DirectoryListing) {
    let directory = remote(path);
    (directory.clone(), DirectoryListing { directory, entries })
}

fn source(endpoint: FileEndpoint, name: &str, kind: TransferKind) -> DragOutSource {
    DragOutSource {
        endpoint,
        name: name.to_owned(),
        kind,
        external_target_lease: None,
    }
}

#[tokio::test]
async fn manifest_preserves_selected_roots_nested_files_and_empty_directories() -> AppResult<()> {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    let service = service(
        temp.path(),
        vec![
            listing(
                "/fixture",
                vec![
                    entry("/fixture/folder", "folder", FileEntryKind::Directory, None),
                    entry("/fixture/one.txt", "one.txt", FileEntryKind::File, Some(3)),
                ],
            ),
            listing(
                "/fixture/folder",
                vec![
                    entry(
                        "/fixture/folder/empty",
                        "empty",
                        FileEntryKind::Directory,
                        None,
                    ),
                    entry(
                        "/fixture/folder/z.txt",
                        "z.txt",
                        FileEntryKind::File,
                        Some(7),
                    ),
                    entry(
                        "/fixture/folder/A.txt",
                        "A.txt",
                        FileEntryKind::File,
                        Some(2),
                    ),
                ],
            ),
            listing("/fixture/folder/empty", vec![]),
        ],
    );
    let manifest = build_drag_manifest(
        service,
        CancellationToken::new(),
        vec![
            source(remote("/fixture/one.txt"), "one.txt", TransferKind::File),
            source(remote("/fixture/folder"), "folder", TransferKind::Directory),
        ],
    )
    .await?;
    let actual = manifest
        .entries
        .iter()
        .map(|item| {
            (
                item.relative_path.as_str(),
                item.root_index,
                item.kind,
                item.size,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            ("one.txt", 0, TransferKind::File, Some(3)),
            ("folder", 1, TransferKind::Directory, None),
            ("folder/A.txt", 1, TransferKind::File, Some(2)),
            ("folder/empty", 1, TransferKind::Directory, None),
            ("folder/z.txt", 1, TransferKind::File, Some(7)),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn prepared_tree_is_checked_for_missing_extra_or_changed_entries() -> AppResult<()> {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    let source_root = temp.path().join("source").join("folder");
    let prepared_root = temp.path().join("prepared").join("folder");
    for root in [&source_root, &prepared_root] {
        std::fs::create_dir_all(root.join("empty")).expect("create empty fixture directory");
        std::fs::write(root.join("file.txt"), b"abc").expect("create fixture file");
    }
    let service = service(temp.path(), vec![]);
    let manifest = build_drag_manifest(
        service.clone(),
        CancellationToken::new(),
        vec![source(
            FileEndpoint::Local {
                path: source_root.clone(),
            },
            "folder",
            TransferKind::Directory,
        )],
    )
    .await?;
    let paths = vec![(prepared_root.clone(), true)];
    validate_prepared_drag_manifest(service.clone(), CancellationToken::new(), &manifest, &paths)
        .await?;

    std::fs::write(prepared_root.join("file.txt"), b"changed").expect("change size");
    assert!(
        validate_prepared_drag_manifest(
            service.clone(),
            CancellationToken::new(),
            &manifest,
            &paths,
        )
        .await
        .is_err()
    );
    std::fs::write(prepared_root.join("file.txt"), b"abc").expect("restore size");
    std::fs::remove_file(prepared_root.join("file.txt")).expect("remove file fixture");
    std::fs::create_dir(prepared_root.join("file.txt")).expect("replace file with directory");
    assert!(
        validate_prepared_drag_manifest(
            service.clone(),
            CancellationToken::new(),
            &manifest,
            &paths,
        )
        .await
        .is_err()
    );
    std::fs::remove_dir(prepared_root.join("file.txt")).expect("remove changed fixture type");
    std::fs::write(prepared_root.join("file.txt"), b"abc").expect("restore fixture file");
    std::fs::write(prepared_root.join("added.txt"), b"new").expect("add extra file");
    assert!(
        validate_prepared_drag_manifest(
            service.clone(),
            CancellationToken::new(),
            &manifest,
            &paths,
        )
        .await
        .is_err()
    );
    std::fs::remove_file(prepared_root.join("added.txt")).expect("remove extra test file");
    std::fs::remove_dir(prepared_root.join("empty")).expect("remove empty test directory");
    assert!(
        validate_prepared_drag_manifest(
            service.clone(),
            CancellationToken::new(),
            &manifest,
            &paths,
        )
        .await
        .is_err()
    );
    assert!(
        validate_prepared_drag_manifest(
            service,
            CancellationToken::new(),
            &manifest,
            &[(prepared_root, false)],
        )
        .await
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn rejects_windows_reserved_and_unrepresentable_names() {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    for invalid in [
        "CON.txt",
        "CON .txt",
        "conin$",
        "CONOUT$",
        "CLOCK$.txt",
        "LPT¹.log",
        "COM²",
        "COM³.txt",
        "AUX.",
        "trailing ",
        "data:stream",
        "a?b",
        "x\u{0007}",
    ] {
        let service = service(
            temp.path(),
            vec![
                listing(
                    "/fixture",
                    vec![entry(
                        "/fixture/folder",
                        "folder",
                        FileEntryKind::Directory,
                        None,
                    )],
                ),
                listing(
                    "/fixture/folder",
                    vec![entry(
                        "/fixture/folder/placeholder",
                        invalid,
                        FileEntryKind::File,
                        Some(0),
                    )],
                ),
            ],
        );
        assert!(
            build_drag_manifest(
                service,
                CancellationToken::new(),
                vec![source(
                    remote("/fixture/folder"),
                    "folder",
                    TransferKind::Directory
                )],
            )
            .await
            .is_err(),
            "invalid name must fail: {invalid:?}"
        );
    }
}

#[tokio::test]
async fn rejects_collision_special_files_and_wrong_child_identity() {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    let cases = [
        vec![
            entry(
                "/fixture/folder/A.txt",
                "A.txt",
                FileEntryKind::File,
                Some(1),
            ),
            entry(
                "/fixture/folder/a.txt",
                "a.txt",
                FileEntryKind::File,
                Some(1),
            ),
        ],
        vec![
            entry("/fixture/folder/K", "K", FileEntryKind::File, Some(1)),
            entry("/fixture/folder/K", "K", FileEntryKind::File, Some(1)),
        ],
        vec![
            entry("/fixture/folder/Σ", "Σ", FileEntryKind::File, Some(1)),
            entry("/fixture/folder/ς", "ς", FileEntryKind::File, Some(1)),
        ],
        vec![entry(
            "/fixture/folder/link",
            "link",
            FileEntryKind::Symlink,
            None,
        )],
        vec![entry(
            "/fixture/folder/device",
            "device",
            FileEntryKind::Other,
            None,
        )],
        vec![entry(
            "/fixture/folder/other/file",
            "file",
            FileEntryKind::File,
            Some(1),
        )],
    ];
    for children in cases {
        let service = service(
            temp.path(),
            vec![
                listing(
                    "/fixture",
                    vec![entry(
                        "/fixture/folder",
                        "folder",
                        FileEntryKind::Directory,
                        None,
                    )],
                ),
                listing("/fixture/folder", children),
            ],
        );
        assert!(
            build_drag_manifest(
                service,
                CancellationToken::new(),
                vec![source(
                    remote("/fixture/folder"),
                    "folder",
                    TransferKind::Directory
                )],
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
async fn checks_file_descriptor_utf16_path_limit() {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    for (length, is_valid) in [(252, true), (253, false)] {
        let name = "a".repeat(length);
        let path = format!("/fixture/folder/{name}");
        let service = service(
            temp.path(),
            vec![
                listing(
                    "/fixture",
                    vec![entry(
                        "/fixture/folder",
                        "folder",
                        FileEntryKind::Directory,
                        None,
                    )],
                ),
                listing(
                    "/fixture/folder",
                    vec![entry(&path, &name, FileEntryKind::File, Some(0))],
                ),
            ],
        );
        assert_eq!(
            build_drag_manifest(
                service,
                CancellationToken::new(),
                vec![source(
                    remote("/fixture/folder"),
                    "folder",
                    TransferKind::Directory
                )],
            )
            .await
            .is_ok(),
            is_valid
        );
    }
}

#[tokio::test]
async fn directory_depth_and_entry_limits_are_enforced() {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    for (child_depth, is_valid) in [(63, true), (64, false)] {
        let mut listings = vec![listing(
            "/fixture",
            vec![entry(
                "/fixture/root",
                "root",
                FileEntryKind::Directory,
                None,
            )],
        )];
        let mut parent = "/fixture/root".to_owned();
        for _ in 0..child_depth {
            let child = format!("{parent}/d");
            listings.push(listing(
                &parent,
                vec![entry(&child, "d", FileEntryKind::Directory, None)],
            ));
            parent = child;
        }
        listings.push(listing(&parent, vec![]));
        let service = service(temp.path(), listings);
        assert_eq!(
            build_drag_manifest(
                service,
                CancellationToken::new(),
                vec![source(
                    remote("/fixture/root"),
                    "root",
                    TransferKind::Directory
                )],
            )
            .await
            .is_ok(),
            is_valid
        );
    }

    for (child_count, is_valid) in [(9_999, true), (10_000, false)] {
        let children = (0..child_count)
            .map(|index| {
                let name = format!("file-{index:05}");
                entry(
                    &format!("/fixture/root/{name}"),
                    &name,
                    FileEntryKind::File,
                    Some(0),
                )
            })
            .collect();
        let service = service(
            temp.path(),
            vec![
                listing(
                    "/fixture",
                    vec![entry(
                        "/fixture/root",
                        "root",
                        FileEntryKind::Directory,
                        None,
                    )],
                ),
                listing("/fixture/root", children),
            ],
        );
        assert_eq!(
            build_drag_manifest(
                service,
                CancellationToken::new(),
                vec![source(
                    remote("/fixture/root"),
                    "root",
                    TransferKind::Directory
                )],
            )
            .await
            .is_ok(),
            is_valid
        );
    }
}

#[tokio::test]
async fn rejects_stale_root_wrong_listing_and_cancelled_request() {
    let temp = tempfile::tempdir().expect("isolated fixture directory");
    let root_listing = listing(
        "/fixture",
        vec![entry(
            "/fixture/folder",
            "folder",
            FileEntryKind::Directory,
            None,
        )],
    );
    let wrong_listing = (
        remote("/fixture/folder"),
        DirectoryListing {
            directory: remote("/different"),
            entries: vec![],
        },
    );
    let service = service(temp.path(), vec![root_listing, wrong_listing]);
    assert!(
        build_drag_manifest(
            service.clone(),
            CancellationToken::new(),
            vec![source(
                remote("/fixture/folder"),
                "folder",
                TransferKind::File
            )],
        )
        .await
        .is_err()
    );
    assert!(
        build_drag_manifest(
            service.clone(),
            CancellationToken::new(),
            vec![source(
                remote("/fixture/folder"),
                "folder",
                TransferKind::Directory
            )],
        )
        .await
        .is_err()
    );
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(
        build_drag_manifest(
            service,
            cancellation,
            vec![source(
                remote("/fixture/folder"),
                "folder",
                TransferKind::Directory
            )],
        )
        .await
        .is_err()
    );
}
