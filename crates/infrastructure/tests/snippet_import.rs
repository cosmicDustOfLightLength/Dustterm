
use std::{collections::BTreeSet, fs, path::PathBuf};

use dustterm_application::commands::{
    MAX_SNIPPET_TRANSFER_ITEMS, SnippetImportBatchRequest, SnippetImportBatchState,
    SnippetRepository,
};
use dustterm_domain::commands::{
    SnippetCatalogListRequest, SnippetCatalogOrigin, SnippetDefaultAction, SnippetDefinition,
    SnippetRisk, SnippetScope,
};
use dustterm_infrastructure::{
    commands::FileCommandCatalogRepository, storage::StorageCoordinator,
};
use uuid::Uuid;

struct TemporaryConfigRoot(PathBuf);

impl TemporaryConfigRoot {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("snippet-import-roundtrip-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn repository(&self) -> FileCommandCatalogRepository {
        FileCommandCatalogRepository::new(StorageCoordinator::new(self.0.clone()), true)
    }
}

impl Drop for TemporaryConfigRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn five_hundred_one_snippets_round_trip_as_one_batch() {
    let temporary = TemporaryConfigRoot::new();
    let repository = temporary.repository();
    let definitions = (0..501).map(snippet_definition).collect::<Vec<_>>();
    let expected_ids = definitions
        .iter()
        .map(|definition| definition.id.clone())
        .collect::<BTreeSet<_>>();
    let request = SnippetImportBatchRequest {
        batch_id: "batch-501-roundtrip".to_owned(),
        definitions,
    };

    let committed = repository
        .commit_import_batch(request.clone())
        .await
        .unwrap();
    let SnippetImportBatchState::Committed(receipt) = committed.clone() else {
        panic!("Test text");
    };
    assert_eq!(receipt.batch_id, request.batch_id);
    assert_eq!(receipt.imported_ids.len(), 501);
    assert_eq!(
        receipt
            .imported_ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>(),
        expected_ids
    );

    assert_eq!(
        repository
            .commit_import_batch(request.clone())
            .await
            .unwrap(),
        committed
    );
    assert_eq!(
        repository
            .import_batch_status(request.batch_id)
            .await
            .unwrap(),
        committed
    );

    let all = repository
        .list(SnippetCatalogListRequest {
            origin: Some(SnippetCatalogOrigin::User),
            limit: None,
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 501);
    assert_eq!(
        all.iter()
            .map(|item| item.id.clone())
            .collect::<BTreeSet<_>>(),
        expected_ids
    );
    let requested_limit = repository
        .list(SnippetCatalogListRequest {
            origin: Some(SnippetCatalogOrigin::User),
            limit: Some(MAX_SNIPPET_TRANSFER_ITEMS),
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(requested_limit.len(), 501);

    let last = repository
        .get_user("imported-0500".to_owned())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last.title, "Fixture 500");
    assert_eq!(last.command, "printf 'fixture-500'");
    assert_eq!(last.sort_order, 500);
}

fn snippet_definition(index: usize) -> SnippetDefinition {
    SnippetDefinition {
        id: format!("imported-{index:04}"),
        title: format!("Fixture {index}"),
        command: format!("printf 'fixture-{index}'"),
        description: Some("bounded integration fixture".to_owned()),
        tags: vec!["fixture".to_owned()],
        sort_order: index as i64,
        scope: SnippetScope::Any,
        category: Some("roundtrip".to_owned()),
        risk: SnippetRisk::Inspect,
        default_action: SnippetDefaultAction::Insert,
        variables: Vec::new(),
        context_bindings: Vec::new(),
        derived_from: None,
    }
}
