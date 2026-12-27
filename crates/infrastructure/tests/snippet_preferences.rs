
use std::{fs, path::PathBuf};

use dustterm_application::{
    AppError,
    commands::{
        SnippetPreferenceAvailability, SnippetPreferenceRepository,
        SnippetPreferenceUnavailableReason,
    },
};
use dustterm_domain::commands::{
    SnippetCatalogOrigin, SnippetPreferenceKey, SnippetUsageAction, SnippetUsageRecordRequest,
};
use dustterm_infrastructure::{
    command_history::SqliteCommandHistoryRepository, storage::StorageCoordinator,
};

struct TemporaryDatabase(PathBuf);

impl TemporaryDatabase {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "dustterm-snippet-preferences-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn repository(&self) -> SqliteCommandHistoryRepository {
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(self.0.clone()))
            .unwrap()
    }
}

impl Drop for TemporaryDatabase {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn usage_receipt_is_idempotent_and_origin_scoped() {
    let temporary = TemporaryDatabase::new();
    let repository = temporary.repository();
    assert_eq!(
        repository.availability(),
        SnippetPreferenceAvailability::Available
    );
    let user_key = key(SnippetCatalogOrigin::User, "snippet.same-id");
    let builtin_key = key(SnippetCatalogOrigin::Builtin, "snippet.same-id");

    repository
        .set_favorite(user_key.clone(), true)
        .await
        .unwrap();
    repository
        .set_favorite(builtin_key.clone(), false)
        .await
        .unwrap();
    let request = SnippetUsageRecordRequest {
        receipt_id: "receipt-1".to_owned(),
        key: user_key.clone(),
        action: SnippetUsageAction::Run,
    };
    let first = repository
        .record_usage(request.clone())
        .await
        .unwrap();
    let retry = repository.record_usage(request).await.unwrap();
    assert_eq!(retry, first);

    let preferences = repository
        .list(vec![user_key.clone(), builtin_key.clone()])
        .await
        .unwrap();
    assert_eq!(preferences.len(), 2);
    let user = preferences
        .iter()
        .find(|preference| preference.key == user_key)
        .unwrap();
    assert!(user.favorite);
    assert_eq!(user.use_count, 1);
    assert_eq!(user.last_action, Some(SnippetUsageAction::Run));
    assert_eq!(user.last_used_at_unix_ms, Some(first.occurred_at_unix_ms));

    let conflicting_retry = repository
        .record_usage(SnippetUsageRecordRequest {
            receipt_id: "receipt-1".to_owned(),
            key: builtin_key,
            action: SnippetUsageAction::Insert,
        })
        .await;
    assert!(matches!(conflicting_retry, Err(AppError::Conflict { .. })));
}

#[tokio::test]
async fn clear_usage_preserves_favorites_and_resets_statistics() {
    let temporary = TemporaryDatabase::new();
    let repository = temporary.repository();
    let key = key(SnippetCatalogOrigin::Builtin, "snippet.keep-favorite");
    repository
        .set_favorite(key.clone(), true)
        .await
        .unwrap();
    repository
        .record_usage(SnippetUsageRecordRequest {
            receipt_id: "receipt-clear".to_owned(),
            key: key.clone(),
            action: SnippetUsageAction::CopyRendered,
        })
        .await
        .unwrap();

    let cleared = repository.clear_usage().await.unwrap();
    assert_eq!(cleared.receipts_removed, 1);
    assert_eq!(cleared.preferences_reset, 1);
    let preference = repository
        .list(vec![key])
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert!(preference.favorite);
    assert_eq!(preference.use_count, 0);
    assert_eq!(preference.last_action, None);
    assert_eq!(preference.last_used_at_unix_ms, None);
}

#[tokio::test]
async fn future_database_schema_is_reported_without_preference_fallback() {
    let temporary = TemporaryDatabase::new();
    fs::create_dir_all(temporary.0.join("data")).unwrap();
    let path = temporary.0.join("data").join("command.sqlite");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .pragma_update(None, "user_version", 88)
        .unwrap();
    drop(connection);

    let repository = SqliteCommandHistoryRepository::open_or_unavailable(StorageCoordinator::new(
        temporary.0.clone(),
    ));
    assert_eq!(
        repository.availability(),
        SnippetPreferenceAvailability::Unavailable {
            reason: SnippetPreferenceUnavailableReason::UnsupportedSchemaVersion(88),
        }
    );
    assert!(
        repository
            .list(vec![key(SnippetCatalogOrigin::User, "snippet.any")])
            .await
            .is_err()
    );

    let verify = rusqlite::Connection::open(path).unwrap();
    let version: u32 = verify
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 88);
}

fn key(origin: SnippetCatalogOrigin, snippet_id: &str) -> SnippetPreferenceKey {
    SnippetPreferenceKey {
        origin,
        snippet_id: snippet_id.to_owned(),
    }
}
