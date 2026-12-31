
use std::{collections::HashMap, sync::Mutex};

use async_trait::async_trait;
use dustterm_domain::commands::{
    SnippetCatalogItem, SnippetCatalogOrigin, SnippetDefaultAction, SnippetPreference,
    SnippetPreferenceKey, SnippetRisk, SnippetScope, SnippetUsageAction, SnippetUsageClearResult,
    SnippetUsageReceipt, SnippetUsageRecordRequest,
};

use super::{
    SnippetCatalogPage, SnippetCatalogPageOutcome, SnippetCatalogPageRequest,
    SnippetCatalogSection, build_catalog_page, decorate_with_repository,
};
use crate::{
    AppError, AppResult,
    commands::{SnippetPreferenceAvailability, SnippetPreferenceRepository},
};

#[derive(Default)]
struct RecordingPreferences {
    batches: Mutex<Vec<usize>>,
    values: Mutex<HashMap<SnippetPreferenceKey, SnippetPreference>>,
}

impl RecordingPreferences {
    fn with_preference(self, preference: SnippetPreference) -> Self {
        self.values
            .lock()
            .expect("preference test mutex should not be poisoned")
            .insert(preference.key.clone(), preference);
        self
    }

    fn batch_sizes(&self) -> Vec<usize> {
        self.batches
            .lock()
            .expect("preference test mutex should not be poisoned")
            .clone()
    }
}

#[async_trait]
impl SnippetPreferenceRepository for RecordingPreferences {
    fn availability(&self) -> SnippetPreferenceAvailability {
        SnippetPreferenceAvailability::Available
    }

    async fn list(&self, keys: Vec<SnippetPreferenceKey>) -> AppResult<Vec<SnippetPreference>> {
        self.batches
            .lock()
            .expect("preference test mutex should not be poisoned")
            .push(keys.len());
        let values = self
            .values
            .lock()
            .expect("preference test mutex should not be poisoned");
        Ok(keys
            .iter()
            .filter_map(|key| values.get(key).cloned())
            .collect())
    }

    async fn set_favorite(
        &self,
        _key: SnippetPreferenceKey,
        _favorite: bool,
    ) -> AppResult<SnippetPreference> {
        Err(AppError::unsupported(
            "catalog page test does not write favorites",
        ))
    }

    async fn record_usage(
        &self,
        _request: SnippetUsageRecordRequest,
    ) -> AppResult<SnippetUsageReceipt> {
        Err(AppError::unsupported(
            "catalog page test does not record usage",
        ))
    }

    async fn clear_usage(&self) -> AppResult<SnippetUsageClearResult> {
        Err(AppError::unsupported(
            "catalog page test does not clear usage",
        ))
    }
}

#[tokio::test]
async fn full_catalog_pages_and_preferences_cross_legacy_limits() {
    let catalog = (0..1_001)
        .map(|index| {
            item(
                &format!("builtin-{index}"),
                SnippetCatalogOrigin::Builtin,
                "core",
            )
        })
        .collect::<Vec<_>>();
    let first_key = key(SnippetCatalogOrigin::Builtin, "builtin-0");
    let preferences = RecordingPreferences::default().with_preference(SnippetPreference {
        key: first_key,
        favorite: true,
        use_count: 7,
        last_action: Some(SnippetUsageAction::Run),
        last_used_at_unix_ms: Some(42),
    });
    let catalog = decorate_with_repository(Some(&preferences), catalog)
        .await
        .unwrap();

    assert_eq!(catalog.len(), 1_001);
    assert_eq!(preferences.batch_sizes(), vec![500, 500, 1]);
    assert!(catalog[0].favorite);
    let mut request = page_request(SnippetCatalogSection::Library, 100);
    let mut visited = Vec::new();
    loop {
        let page = match build_catalog_page(catalog.clone(), &request, 100, str::to_owned) {
            SnippetCatalogPageOutcome::Page(page) => page,
            SnippetCatalogPageOutcome::StaleCursor => panic!("cursor"),
        };
        assert_eq!(page.total, 1_001);
        visited.extend(page.items.iter().map(|item| item.id.clone()));
        let Some(cursor) = page.next_cursor else {
            break;
        };
        request.cursor = Some(cursor);
    }
    assert_eq!(visited.len(), 1_001);
    assert_eq!(visited.first().map(String::as_str), Some("builtin-0"));
    assert_eq!(visited.last().map(String::as_str), Some("builtin-1000"));
}

#[test]
fn common_is_global_and_orders_favorites_then_usage_stably() {
    let mut catalog = vec![
        item("tie-first", SnippetCatalogOrigin::User, "mine"),
        item("favorite-old", SnippetCatalogOrigin::Builtin, "core"),
        item("tie-second", SnippetCatalogOrigin::Builtin, "network"),
        item("favorite-new", SnippetCatalogOrigin::User, "mine"),
        item("unused", SnippetCatalogOrigin::Builtin, "core"),
    ];
    catalog[0].use_count = 3;
    catalog[0].last_used_at_unix_ms = Some(200);
    catalog[1].favorite = true;
    catalog[1].last_used_at_unix_ms = Some(100);
    catalog[2].use_count = 3;
    catalog[2].last_used_at_unix_ms = Some(200);
    catalog[3].favorite = true;
    catalog[3].last_used_at_unix_ms = Some(300);

    let page = expect_page(build_catalog_page(
        catalog,
        &page_request(SnippetCatalogSection::Common, 20),
        20,
        str::to_owned,
    ));

    assert_eq!(page.total, 4);
    assert_eq!(
        page.items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        vec!["favorite-new", "favorite-old", "tie-first", "tie-second"]
    );
}

#[test]
fn common_fallback_and_cross_section_search_keep_catalog_semantics() {
    let catalog = (0..10)
        .map(|index| {
            item(
                &format!("core-{index}"),
                SnippetCatalogOrigin::Builtin,
                "core",
            )
        })
        .chain(std::iter::once(item(
            "other-pack-hit",
            SnippetCatalogOrigin::Builtin,
            "network",
        )))
        .collect::<Vec<_>>();
    let common = expect_page(build_catalog_page(
        catalog.clone(),
        &page_request(SnippetCatalogSection::Common, 20),
        20,
        str::to_owned,
    ));
    assert_eq!(common.total, 8);
    assert_eq!(
        common.items.first().map(|item| item.id.as_str()),
        Some("core-0")
    );
    assert_eq!(
        common.items.last().map(|item| item.id.as_str()),
        Some("core-7")
    );

    let mut search = page_request(SnippetCatalogSection::Mine, 20);
    search.query = Some("other-pack-hit".to_owned());
    let results = expect_page(build_catalog_page(catalog, &search, 20, str::to_owned));
    assert_eq!(results.total, 1);
    assert_eq!(results.items[0].origin, SnippetCatalogOrigin::Builtin);
}

#[test]
fn search_finds_the_shown_text_of_a_built_in_snippet_only() {
    let catalog = vec![
        item("files", SnippetCatalogOrigin::Builtin, "core"),
        item("files", SnippetCatalogOrigin::User, "mine"),
    ];
    let mut search = page_request(SnippetCatalogSection::Library, 20);
    search.query = Some("PLIKI".to_owned());
    let shown = |text: &str| text.replace("files", "Duże pliki");
    let results = expect_page(build_catalog_page(catalog, &search, 20, shown));
    assert_eq!(results.total, 1);
    assert_eq!(results.items[0].origin, SnippetCatalogOrigin::Builtin);
}

#[test]
fn cursor_rejects_catalog_preference_and_filter_changes() {
    let catalog = vec![
        item("first", SnippetCatalogOrigin::Builtin, "core"),
        item("second", SnippetCatalogOrigin::Builtin, "core"),
    ];
    let request = page_request(SnippetCatalogSection::Library, 1);
    let first = expect_page(build_catalog_page(catalog.clone(), &request, 1, str::to_owned));
    let cursor = first.next_cursor.unwrap();

    let mut catalog_changed = catalog.clone();
    catalog_changed[1].title.push_str(" changed");
    let mut stale_request = request.clone();
    stale_request.cursor = Some(cursor.clone());
    assert!(matches!(
        build_catalog_page(catalog_changed, &stale_request, 1, str::to_owned),
        SnippetCatalogPageOutcome::StaleCursor
    ));

    let mut preference_changed = catalog.clone();
    preference_changed[0].favorite = true;
    stale_request.cursor = Some(cursor.clone());
    assert!(matches!(
        build_catalog_page(preference_changed, &stale_request, 1, str::to_owned),
        SnippetCatalogPageOutcome::StaleCursor
    ));

    stale_request.section = SnippetCatalogSection::Mine;
    assert!(matches!(
        build_catalog_page(catalog, &stale_request, 1, str::to_owned),
        SnippetCatalogPageOutcome::StaleCursor
    ));
}

fn page_request(section: SnippetCatalogSection, page_size: usize) -> SnippetCatalogPageRequest {
    SnippetCatalogPageRequest {
        section,
        query: None,
        scope: None,
        page_size,
        cursor: None,
    }
}

fn expect_page(outcome: SnippetCatalogPageOutcome) -> SnippetCatalogPage {
    match outcome {
        SnippetCatalogPageOutcome::Page(page) => page,
        SnippetCatalogPageOutcome::StaleCursor => panic!("stale cursor"),
    }
}

fn item(id: &str, origin: SnippetCatalogOrigin, pack: &str) -> SnippetCatalogItem {
    SnippetCatalogItem {
        id: id.to_owned(),
        origin,
        title: id.to_owned(),
        description: String::new(),
        template: "printf ok".to_owned(),
        category: "test".to_owned(),
        pack: pack.to_owned(),
        tags: Vec::new(),
        scope: SnippetScope::Any,
        platforms: Vec::new(),
        shells: Vec::new(),
        capabilities: Vec::new(),
        risk: SnippetRisk::Inspect,
        sensitive: false,
        duration: String::new(),
        default_action: SnippetDefaultAction::Insert,
        variables: Vec::new(),
        context_bindings: Vec::new(),
        derived_from: None,
        catalog_version: None,
        command_spec: None,
        owner: None,
        tested_version: None,
        source_name: None,
        source_url: None,
        deprecated: false,
        favorite: false,
        use_count: 0,
        last_used_at_unix_ms: None,
        sort_order: 0,
        updated_at: String::new(),
    }
}

fn key(origin: SnippetCatalogOrigin, snippet_id: &str) -> SnippetPreferenceKey {
    SnippetPreferenceKey {
        origin,
        snippet_id: snippet_id.to_owned(),
    }
}
