
use std::{fs, path::PathBuf, sync::Arc};

use dustterm_application::commands::{
    CommandHistoryDraft, CommandHistoryRepository, CommandSuggestionProvider,
    HistoryCommandSuggestionProvider,
};
use dustterm_domain::{
    commands::{
        CommandHistorySource, CommandHistoryTarget, CommandSuggestionRequest,
        SuggestionProviderKind, SuggestionQueryMode,
    },
    identity::{HostId, PaneId, SessionId},
};
use dustterm_infrastructure::{
    command_history::SqliteCommandHistoryRepository, commands::FileCommandCatalogRepository,
    storage::StorageCoordinator,
};
use tokio_util::sync::CancellationToken;

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "dustterm-suggestion-scope-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn draft(
    command: &str,
    target: CommandHistoryTarget,
    session: &str,
    host: Option<&str>,
    cwd: &str,
) -> CommandHistoryDraft {
    CommandHistoryDraft {
        command: command.to_owned(),
        source: CommandHistorySource::User,
        target,
        session_id: Some(SessionId::parse(session).unwrap()),
        pane_id: Some(PaneId::parse("pane-old").unwrap()),
        tab_id: None,
        profile_id: None,
        remote_host_id: host.map(|host| HostId::parse(host).unwrap()),
        cwd: Some(cwd.to_owned()),
        shell: Some("bash".to_owned()),
    }
}

fn request(target: CommandHistoryTarget, host: Option<&str>) -> CommandSuggestionRequest {
    CommandSuggestionRequest {
        input: "git ".to_owned(),
        cursor: 4,
        target,
        session_id: Some("session-new".to_owned()),
        pane_id: Some("pane-new".to_owned()),
        profile_id: None,
        remote_host_id: host.map(str::to_owned),
        cwd: Some("/same".to_owned()),
        shell: Some("bash".to_owned()),
        providers: Some(vec![SuggestionProviderKind::History]),
        limit: Some(20),
        mode: SuggestionQueryMode::Inline,
        generation: Some(1),
        context_key: None,
    }
}

#[tokio::test]
async fn history_reuses_sessions_without_crossing_target_or_ssh_host() {
    let root = TestRoot::new();
    let storage = StorageCoordinator::new(root.0.clone());
    let history = Arc::new(SqliteCommandHistoryRepository::open(storage.clone()).unwrap());
    for entry in [
        draft(
            "git local-old",
            CommandHistoryTarget::Local,
            "session-old",
            None,
            "/same",
        ),
        draft(
            "git local-new",
            CommandHistoryTarget::Local,
            "session-new",
            None,
            "/other",
        ),
        draft(
            "git remote-old",
            CommandHistoryTarget::Ssh,
            "session-old",
            Some("host-a"),
            "/same",
        ),
        draft(
            "git remote-new",
            CommandHistoryTarget::Ssh,
            "session-new",
            Some("host-a"),
            "/other",
        ),
        draft(
            "git foreign",
            CommandHistoryTarget::Ssh,
            "session-new",
            Some("host-b"),
            "/same",
        ),
    ] {
        history.append(entry).await.unwrap();
    }
    let provider = HistoryCommandSuggestionProvider::new(
        history,
        Arc::new(FileCommandCatalogRepository::new(storage, true)),
    );

    let local = provider
        .suggest(
            request(CommandHistoryTarget::Local, None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(local.len(), 2);
    assert_eq!(local[0].replacement_text, "git local-old");
    assert!(
        local
            .iter()
            .any(|item| item.replacement_text == "git local-new")
    );

    let remote = provider
        .suggest(
            request(CommandHistoryTarget::Ssh, Some("host-a")),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(remote.len(), 2);
    assert_eq!(remote[0].replacement_text, "git remote-old");
    assert!(
        remote
            .iter()
            .any(|item| item.replacement_text == "git remote-new")
    );
    assert!(
        !remote
            .iter()
            .any(|item| item.replacement_text == "git foreign")
    );

    let missing_host = provider
        .suggest(
            request(CommandHistoryTarget::Ssh, None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(missing_host.is_empty());
}

#[tokio::test]
async fn history_prefix_filter_precedes_recall_limit() {
    let root = TestRoot::new();
    let storage = StorageCoordinator::new(root.0.clone());
    let history = Arc::new(SqliteCommandHistoryRepository::open(storage.clone()).unwrap());
    history
        .append(draft(
            "git status",
            CommandHistoryTarget::Local,
            "session-old",
            None,
            "/same",
        ))
        .await
        .unwrap();
    for index in 0..101 {
        history
            .append(draft(
                &format!("echo git {index}"),
                CommandHistoryTarget::Local,
                "session-new",
                None,
                "/same",
            ))
            .await
            .unwrap();
    }
    let provider = HistoryCommandSuggestionProvider::new(
        history,
        Arc::new(FileCommandCatalogRepository::new(storage, true)),
    );

    let candidates = provider
        .suggest(
            request(CommandHistoryTarget::Local, None),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].replacement_text, "git status");
    assert_eq!(candidates[0].suffix, "status");
}

#[tokio::test]
async fn history_recall_preserves_exact_unicode_prefixes() {
    let root = TestRoot::new();
    let storage = StorageCoordinator::new(root.0.clone());
    let history = Arc::new(SqliteCommandHistoryRepository::open(storage.clone()).unwrap());
    for command in [
        "Éclair",
        "éclair",
        "e\u{301}clair",
        "eclair",
        "\u{1d11e} tool",
        "printf_%done",
        "printf_Xdone",
    ] {
        history
            .append(draft(
                command,
                CommandHistoryTarget::Local,
                "session-old",
                None,
                "/same",
            ))
            .await
            .unwrap();
    }
    let provider = HistoryCommandSuggestionProvider::new(
        history,
        Arc::new(FileCommandCatalogRepository::new(storage, true)),
    );

    for (prefix, expected) in [
        ("Éc", "Éclair"),
        ("e\u{301}c", "e\u{301}clair"),
        ("\u{1d11e} ", "\u{1d11e} tool"),
        ("printf_%", "printf_%done"),
    ] {
        let mut query = request(CommandHistoryTarget::Local, None);
        query.input = prefix.to_owned();
        query.cursor = prefix.chars().count();
        let candidates = provider
            .suggest(query, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1, "prefix: {prefix:?}");
        assert_eq!(candidates[0].replacement_text, expected);
        assert_eq!(candidates[0].suffix, &expected[prefix.len()..]);
    }
}
