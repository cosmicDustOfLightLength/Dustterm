
use std::{fs, path::PathBuf};

use dustterm_application::commands::SnippetRepository;
use dustterm_domain::commands::{
    SnippetCatalogListRequest, SnippetCatalogOrigin, SnippetDefaultAction, SnippetDefinition,
    SnippetRisk, SnippetScope,
};
use dustterm_infrastructure::{
    commands::FileCommandCatalogRepository, storage::StorageCoordinator,
};

struct TemporaryConfigRoot(PathBuf);

impl TemporaryConfigRoot {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "dustterm-builtin-snippets-{}",
            uuid::Uuid::new_v4()
        ));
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
async fn frozen_v2_resources_project_complete_catalog_metadata() {
    let repository = TemporaryConfigRoot::new().repository();
    let catalog = repository
        .list(SnippetCatalogListRequest {
            origin: Some(SnippetCatalogOrigin::Builtin),
            limit: Some(500),
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(catalog.len(), 34);

    let mut ids = catalog
        .iter()
        .map(|item| item.id.as_str())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 34);
    let mut commands = catalog.iter().map(|item| item.template.as_str()).collect::<Vec<_>>();
    commands.sort_unstable();
    commands.dedup();
    assert_eq!(commands.len(), 34, "the same command is listed twice");
    assert!(
        commands.iter().all(|command| !command.contains('\n')),
        "a command of many lines cannot be inserted into the prompt"
    );
    assert!(catalog.iter().all(|item| {
        item.origin == SnippetCatalogOrigin::Builtin
            && item.command_spec.is_some()
            && item.owner.is_some()
            && item.tested_version.is_some()
            && item.catalog_version.is_some()
            && item.source_name.is_some()
            && item.source_url.is_some()
    }));
}

#[tokio::test]
async fn list_merges_builtin_and_user_catalog_with_legacy_filters() {
    let temporary = TemporaryConfigRoot::new();
    let repository = temporary.repository();
    repository
        .save_user(user_definition())
        .await
        .unwrap();

    let all = repository
        .list(SnippetCatalogListRequest {
            limit: Some(500),
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 35);
    assert_eq!(
        all.iter()
            .filter(|item| item.origin == SnippetCatalogOrigin::Builtin)
            .count(),
        34
    );
    assert_eq!(
        all.iter()
            .find(|item| item.id == "snippet.user.catalog-test")
            .map(|item| item.pack.as_str()),
        Some("mine")
    );

    let builtin_only = repository
        .list(SnippetCatalogListRequest {
            origin: Some(SnippetCatalogOrigin::Builtin),
            limit: Some(500),
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert_eq!(builtin_only.len(), 34);
    assert!(
        builtin_only
            .iter()
            .all(|item| item.origin == SnippetCatalogOrigin::Builtin)
    );

    let local = repository
        .list(SnippetCatalogListRequest {
            scope: Some(SnippetScope::Local),
            limit: Some(500),
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert!(
        local.iter().any(|item| {
            item.id == "snippet.user.catalog-test" && item.scope == SnippetScope::Any
        })
    );

    let any_scope = repository
        .list(SnippetCatalogListRequest {
            scope: Some(SnippetScope::Any),
            limit: Some(500),
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap();
    assert!(any_scope.iter().all(|item| item.scope == SnippetScope::Any));
}

#[tokio::test]
async fn exact_lookup_keeps_origin_identity_when_ids_collide() {
    let temporary = TemporaryConfigRoot::new();
    let repository = temporary.repository();
    let builtin = repository
        .list(SnippetCatalogListRequest {
            origin: Some(SnippetCatalogOrigin::Builtin),
            limit: None,
            ..SnippetCatalogListRequest::default()
        })
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let mut user = user_definition();
    user.id = builtin.id.clone();
    user.title = "same ID user entry".to_owned();
    repository
        .save_user(user)
        .await
        .unwrap();

    let user_item = repository
        .get_catalog_item(SnippetCatalogOrigin::User, builtin.id.clone())
        .await
        .unwrap()
        .unwrap();
    let builtin_item = repository
        .get_catalog_item(SnippetCatalogOrigin::Builtin, builtin.id.clone())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(user_item.origin, SnippetCatalogOrigin::User);
    assert_eq!(user_item.title, "same ID user entry");
    assert_eq!(builtin_item.origin, SnippetCatalogOrigin::Builtin);
    assert_eq!(builtin_item.title, builtin.title);
    assert!(
        repository
            .get_catalog_item(
                SnippetCatalogOrigin::Builtin,
                "missing-user-only".to_owned()
            )
            .await
            .unwrap()
            .is_none()
    );
}

fn user_definition() -> SnippetDefinition {
    SnippetDefinition {
        id: "snippet.user.catalog-test".to_owned(),
        title: "Catalog test".to_owned(),
        command: "printf ok".to_owned(),
        description: Some("isolated catalog fixture".to_owned()),
        tags: vec!["fixture".to_owned()],
        sort_order: 0,
        scope: SnippetScope::Any,
        category: Some("test".to_owned()),
        risk: SnippetRisk::Inspect,
        default_action: SnippetDefaultAction::Insert,
        variables: Vec::new(),
        context_bindings: Vec::new(),
        derived_from: None,
    }
}
