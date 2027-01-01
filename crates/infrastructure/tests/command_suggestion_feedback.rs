
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use dustterm_application::commands::CommandSuggestionFeedbackRepository;
use dustterm_domain::commands::{
    CommandHistoryTarget, CommandSuggestionFeedbackAction, CommandSuggestionFeedbackRequest,
    SuggestionProviderKind,
};
use dustterm_infrastructure::{
    command_history::SqliteCommandHistoryRepository, storage::StorageCoordinator,
};
use rusqlite::{Connection, params};
use uuid::Uuid;

const DAY_MS: i64 = 86_400_000;

/// Commands are stored encrypted: version, public key, nonce and check sum come on top.
const ENCRYPTION: usize = 1 + 32 + 24 + 16;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "dustterm-suggestion-feedback-test-{}",
            Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&path).expect("create isolated test root");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn database_file(&self) -> PathBuf {
        self.0.join("data").join("command.sqlite")
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(
    action: CommandSuggestionFeedbackAction,
    provider: SuggestionProviderKind,
    input: &str,
    replacement_text: &str,
) -> CommandSuggestionFeedbackRequest {
    CommandSuggestionFeedbackRequest {
        action,
        provider,
        replacement_text: replacement_text.to_owned(),
        input: input.to_owned(),
        target: CommandHistoryTarget::Ssh,
        source_id: Some("candidate-01".to_owned()),
        session_id: Some("session-01".to_owned()),
        pane_id: Some("pane-01".to_owned()),
        profile_id: Some("profile-01".to_owned()),
        remote_host_id: Some("host-01".to_owned()),
        cwd: Some("/srv/app".to_owned()),
        shell: Some("bash".to_owned()),
    }
}

fn now_unix_millis() -> i64 {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after Unix epoch");
    i64::try_from(duration.as_millis()).expect("test clock fits SQLite integer")
}

#[tokio::test]
async fn accepted_and_dismissed_feedback_write_minimal_audit_pairs() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open command history database");

    repository
        .record_feedback(request(
            CommandSuggestionFeedbackAction::Accepted,
            SuggestionProviderKind::RemotePath,
            "/srv",
            "/srv/app",
        ))
        .await
        .expect("record accepted feedback");
    repository
        .record_feedback(request(
            CommandSuggestionFeedbackAction::Dismissed,
            SuggestionProviderKind::RemoteCommand,
            "git st",
            "git status",
        ))
        .await
        .expect("record dismissed feedback");

    let connection = Connection::open(root.database_file()).expect("read database");
    let feedback_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_feedback",
            [],
            |row| row.get(0),
        )
        .expect("count feedback rows");
    let audit_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_audit_events WHERE event_kind = 'feedback'",
            [],
            |row| row.get(0),
        )
        .expect("count feedback audit rows");
    assert_eq!(feedback_count, 2);
    assert_eq!(audit_count, 2, "each feedback has one atomic audit row");

    let accepted = connection
        .query_row(
            "SELECT action, provider, target, length(replacement_text), length(input), remote_host_id
             FROM command_suggestion_feedback WHERE action = 'accepted'",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u32>(3)? as usize,
                    row.get::<_, u32>(4)? as usize,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .expect("read accepted feedback");
    assert_eq!(
        accepted,
        (
            "accepted".to_owned(),
            "remotePath".to_owned(),
            "ssh".to_owned(),
            ENCRYPTION + "/srv/app".len(),
            ENCRYPTION + "/srv".len(),
            "host-01".to_owned(),
        )
    );

    let audit = connection
        .query_row(
            "SELECT provider, target, decision, reason, metadata_json, length(cwd), path
             FROM command_suggestion_audit_events WHERE event_kind = 'feedback' AND provider = 'remotePath'",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, u32>(5)? as usize,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .expect("read feedback audit");
    assert_eq!(audit.0, "remotePath");
    assert_eq!(audit.1, "ssh");
    assert_eq!(audit.2, "recorded");
    assert_eq!(audit.3, "feedback-recorded");
    assert_eq!(audit.4, r#"{"action":"accepted"}"#);
    assert_eq!(audit.5, ENCRYPTION + "/srv/app".len());
    assert_eq!(audit.6, None, "candidate text is not copied to audit path");
    let audit_json: String = connection
        .query_row(
            "SELECT group_concat(metadata_json, '') FROM command_suggestion_audit_events",
            [],
            |row| row.get(0),
        )
        .expect("read audit metadata");
    assert!(!audit_json.contains("git status"));
    assert!(!audit_json.contains("/srv/app"));
}

#[tokio::test]
async fn local_sources_keep_schema_three_feedback_compatible() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open database");
    for provider in [
        SuggestionProviderKind::LocalPath,
        SuggestionProviderKind::LocalCommand,
    ] {
        let mut feedback = request(
            CommandSuggestionFeedbackAction::Accepted,
            provider,
            "git",
            "git.exe",
        );
        feedback.target = CommandHistoryTarget::Local;
        feedback.remote_host_id = None;
        repository
            .record_feedback(feedback)
            .await
            .expect("record local feedback");
    }
    let connection = Connection::open(root.database_file()).unwrap();
    let schema: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(schema, 3);
    for provider in ["remotePath", "remoteCommand"] {
        let count: i64 = connection.query_row(
            "SELECT count(*) FROM command_suggestion_feedback WHERE provider = ?1 AND target = 'local' AND remote_host_id IS NULL",
            [provider], |row| row.get(0)).unwrap();
        assert_eq!(count, 1);
        let audit: i64 = connection.query_row(
            "SELECT count(*) FROM command_suggestion_audit_events WHERE provider = ?1 AND target = 'local' AND event_kind = 'feedback'",
            [provider], |row| row.get(0)).unwrap();
        assert_eq!(audit, 1);
    }
}

#[tokio::test]
async fn snippet_feedback_discards_expanded_command_text() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open command history database");
    let mut feedback = request(
        CommandSuggestionFeedbackAction::Accepted,
        SuggestionProviderKind::Snippet,
        "echo api_key=manual-secret",
        "echo api_key=manual-secret",
    );
    feedback.source_id = Some("snippet-01".to_owned());

    repository
        .record_feedback(feedback)
        .await
        .expect("record redacted snippet feedback");

    let connection = Connection::open(root.database_file()).expect("read database");
    let row = connection
        .query_row(
            "SELECT length(replacement_text), length(input), source_id FROM command_suggestion_feedback",
            [],
            |row| {
                Ok((
                    row.get::<_, u32>(0)? as usize,
                    row.get::<_, u32>(1)? as usize,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .expect("read snippet feedback");
    assert_eq!(row.0, ENCRYPTION + "@snippet:snippet-01".len());
    assert_eq!(row.1, ENCRYPTION + "@snippet".len());
    assert_eq!(row.2.as_deref(), Some("snippet-01"));
}

#[tokio::test]
async fn sensitive_non_snippet_feedback_is_rejected_without_persistence() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open command history database");
    let secret = "manual-api_key-marker";
    let error = repository
        .record_feedback(request(
            CommandSuggestionFeedbackAction::Accepted,
            SuggestionProviderKind::History,
            "echo ordinary",
            &format!("echo api_key={secret}"),
        ))
        .await
        .expect_err("sensitive candidate must be rejected");
    assert!(!format!("{error:?}").contains(secret));

    let connection = Connection::open(root.database_file()).expect("read database");
    for table in [
        "command_suggestion_feedback",
        "command_suggestion_audit_events",
    ] {
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count rows after rejected feedback");
        assert_eq!(count, 0, "sensitive feedback leaves no {table} row");
    }
}

#[tokio::test]
async fn audit_failure_rolls_back_feedback_insert() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open command history database");
    let connection = Connection::open(root.database_file()).expect("open database for trigger");
    connection
        .execute_batch(
            "CREATE TRIGGER reject_feedback_audit
             BEFORE INSERT ON command_suggestion_audit_events
             WHEN NEW.event_kind = 'feedback'
             BEGIN SELECT RAISE(ABORT, 'manual audit failure'); END;",
        )
        .expect("create deterministic audit failure");
    drop(connection);

    assert!(
        repository
            .record_feedback(request(
                CommandSuggestionFeedbackAction::Accepted,
                SuggestionProviderKind::History,
                "git st",
                "git status",
            ))
            .await
            .is_err()
    );

    let connection = Connection::open(root.database_file()).expect("verify rollback");
    let feedback_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_feedback",
            [],
            |row| row.get(0),
        )
        .expect("count rolled-back feedback");
    let audit_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_audit_events",
            [],
            |row| row.get(0),
        )
        .expect("count audit rows");
    assert_eq!(feedback_count, 0);
    assert_eq!(audit_count, 0);
}

#[tokio::test]
async fn concurrent_feedback_writes_keep_audit_pairs_complete() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open command history database");
    let left = request(
        CommandSuggestionFeedbackAction::Accepted,
        SuggestionProviderKind::History,
        "git st",
        "git status",
    );
    let right = request(
        CommandSuggestionFeedbackAction::Dismissed,
        SuggestionProviderKind::RemoteCommand,
        "cargo t",
        "cargo test",
    );

    let (left, right) = tokio::join!(
        repository.record_feedback(left),
        repository.record_feedback(right)
    );
    left.expect("commit accepted feedback");
    right.expect("commit dismissed feedback");

    let connection = Connection::open(root.database_file()).expect("verify concurrent writes");
    let feedback_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_feedback",
            [],
            |row| row.get(0),
        )
        .expect("count feedback rows");
    let audit_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_audit_events WHERE event_kind = 'feedback'",
            [],
            |row| row.get(0),
        )
        .expect("count feedback audit rows");
    assert_eq!(feedback_count, 2);
    assert_eq!(audit_count, 2);
}

#[tokio::test]
async fn retention_prunes_expired_rows_with_clamped_day_ranges() {
    let root = TestRoot::new();
    let repository =
        SqliteCommandHistoryRepository::open(StorageCoordinator::new(root.path().to_path_buf()))
            .expect("open command history database");
    let now = now_unix_millis();
    let connection = Connection::open(root.database_file()).expect("seed database");
    for (id, created_at) in [
        ("feedback-old", now - 2 * DAY_MS),
        ("feedback-new", now - 3_600_000),
    ] {
        connection
            .execute(
                "INSERT INTO command_suggestion_feedback (
                    id, action, provider, target, replacement_text, input, created_at_unix_ms
                 ) VALUES (?1, 'accepted', 'history', 'local', 'echo safe', 'echo', ?2)",
                params![id, created_at],
            )
            .expect("seed feedback row");
    }
    for (id, event_kind, created_at) in [
        ("audit-old", "feedback", now - 11 * 365 * DAY_MS),
        ("audit-new", "remoteProbeRefresh", now - DAY_MS),
    ] {
        connection
            .execute(
                "INSERT INTO command_suggestion_audit_events (
                    id, event_kind, target, decision, created_at_unix_ms
                 ) VALUES (?1, ?2, 'local', 'recorded', ?3)",
                params![id, event_kind, created_at],
            )
            .expect("seed audit row");
    }
    drop(connection);

    let result = repository
        .prune_expired(0, u32::MAX)
        .await
        .expect("prune with bounded retention");
    assert_eq!(result.feedback_deleted, 1, "zero days clamps to one day");
    assert_eq!(
        result.audit_deleted, 1,
        "audit retention clamps to 3650 days"
    );

    let connection = Connection::open(root.database_file()).expect("verify database");
    let remaining_feedback: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_feedback",
            [],
            |row| row.get(0),
        )
        .expect("count retained feedback");
    let remaining_audit: i64 = connection
        .query_row(
            "SELECT count(*) FROM command_suggestion_audit_events",
            [],
            |row| row.get(0),
        )
        .expect("count retained audit");
    assert_eq!(remaining_feedback, 1);
    assert_eq!(remaining_audit, 1);
}

#[tokio::test]
async fn unavailable_future_schema_rejects_feedback_and_retention() {
    let root = TestRoot::new();
    let database_file = root.database_file();
    fs::create_dir_all(database_file.parent().expect("database parent"))
        .expect("create database parent");
    let future = Connection::open(&database_file).expect("create future database");
    future
        .pragma_update(None, "user_version", 4_i64)
        .expect("set future schema");
    drop(future);

    let repository = SqliteCommandHistoryRepository::open_or_unavailable(StorageCoordinator::new(
        root.path().to_path_buf(),
    ));
    assert!(
        repository
            .record_feedback(request(
                CommandSuggestionFeedbackAction::Accepted,
                SuggestionProviderKind::History,
                "git st",
                "git status",
            ))
            .await
            .is_err()
    );
    assert!(repository.prune_expired(30, 365).await.is_err());
    let connection = Connection::open(database_file).expect("reopen future database");
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .expect("read unchanged version");
    assert_eq!(version, 4);
}
