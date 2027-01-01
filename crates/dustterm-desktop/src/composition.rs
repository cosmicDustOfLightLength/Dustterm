//! The only place that puts the services together, before a window opens.

use std::{
    error::Error,
    fmt,
    path::Path,
    sync::Arc,
};

use crate::session_log_runtime::SessionLogRuntime;
use dustterm_application::{
    AppError, AppResult, SessionService,
    commands::{
        CommandHistoryRepository, CommandSuggestionFeedbackRepository, CommandSuggestionProvider,
        CommandsService, CompositeCommandSuggestionProvider, HistoryCommandSuggestionProvider,
        SnippetPreferenceRepository, SnippetRepository, SnippetTransferFileService,
        WorkflowRepository,
    },
    configuration_changes::{ConfigurationChangeMessage, ConfigurationChangeService},
    configuration_directory::ConfigurationDirectoryService,
    connections::{
        CredentialResolver, HostConnectionRepository, KnownHostsRepository,
        RemoteConnectionService, SerialPortService,
        android::AndroidDeviceService,
        master_password::MasterPasswordPrompt,
        credentials::{
            CredentialService, CredentialVaultRepository, VaultKeyManagementService,
            VaultKeyRepository,
        },
        management::{CredentialCleanupStatus, HostManagementRepository, HostManagementService},
        probe::{ConnectionProbeBackend, ConnectionProbeService},
    },
    executor::ApplicationTaskExecutor,
    files::{
        FileAccessProvider, FileBookmarkRepository, FileService,
        clipboard_download::{FileClipboardDownloadService, FileClipboardPort},
    },
    operations::{
        OperationsCommandExecutor, OperationsService, PortForwardRuntime, ServerInfoCollector,
    },
    platform::{DesktopNotificationService, NotificationPayload, NotificationPort},
    preferences::{
        ConfigurationRepository, ConfigurationValidationService, PreferencesService,
        ProfileRepository, ProfileService,
        settings::{
            DesktopNotificationSettings, SftpPerformanceSettings,
            TerminalSettings,
        },
    },
    sessions::{SessionTransportFactory, logging::SessionLogService},
    transfers::{SftpTransferPolicyStore, TransferBackend, TransferQueueOptions, TransferService},
    workspace::{WorkspaceService, WorkspaceSessionRepository, WorkspaceSessionService},
};
use dustterm_domain::{files::FileEndpoint, preferences::ConfigurationMode};
use dustterm_infrastructure::{
    command_history::SqliteCommandHistoryRepository,
    commands::{
        FileCommandCatalogRepository, LocalCommandSuggestionProvider,
        RemoteCommandSuggestionProvider, RemoteSuggestionPolicy, StaticSpecSuggestionProvider,
        SystemSnippetTransferFileAdapter,
    },
    configuration::ConfigurationStore,
    configuration_changes::ConfigurationChangeWatcher,
    connections::{
        FileSshConfigImportService, KnownHostsStore,
        PooledRemoteConnectionService, RusshRemoteConnectionDependencies,
        RusshRemoteConnectionService, SshSessionTransportFactory,
        management::{AtomicHostCredentialCleanup, HostConfigurationRepository},
        probe::SystemConnectionProbe,
        reachability::NetworkReachability,
        android::AdbDeviceRepository,
        android_terminal::AndroidTerminalFactory,
        serial::{SerialRuntimeConfig, SerialSessionTransportFactory, TokioSerialPortRepository},
        telnet::{TelnetRuntimeConfig, TelnetSessionTransportFactory},
    },
    files::{
        JsonFileBookmarkRepository, JsonTransferRecoveryRepository, LocalFileProvider,
        SftpFileProvider, SftpTransferBackend,
    },
    local_pty::LocalPtySessionTransportFactory,
    operations::{
        ContainerFileProvider, ContainerSessionTransportFactory, ContainerTransferBackend,
        PortForwardDefinitionStore, SshPortForwardRuntime, StructuredOperationsCommandExecutor,
        SystemServerInfoCollector,
    },
    platform::{
        configuration_directory::SystemConfigurationDirectoryOpener,
        default_shell::SystemDefaultLocalShellProvider,
        file_clipboard::SystemFileClipboard,
        local_shells::SystemLocalShellDiscovery, notification::NotifyRustAdapter,
        security_key::system_security_key,
    },
    sessions::{
        CompositeSessionTransportFactory, SessionManager, SessionRuntimeConfig, SessionTargetKind,
    },
    storage::StorageCoordinator,
    vault::VaultStore,
    workspace::WorkspaceSessionStore,
};
use dustterm_ui::AppServices;
use tokio::{
    runtime::Handle,
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

#[path = "notification_bridge.rs"]
mod notification_bridge;
use notification_bridge::NotificationBridge;

fn powershell_literal_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn configuration_validator_command(executable: &Path, configuration_root: &Path) -> Option<String> {
    let executable = executable.to_str()?;
    let configuration_root = configuration_root.to_str()?;
    Some(format!(
        "& {} --validate-config {}",
        powershell_literal_argument(executable),
        powershell_literal_argument(configuration_root),
    ))
}

pub struct DesktopComposition {
    runtime: Handle,
    app_services: AppServices,
    configuration: ConfigurationStore,
    storage: dustterm_infrastructure::storage::StorageCoordinator,
    preferences: PreferencesService,
    notifications: Arc<DesktopNotificationService>,
    notification_bridge: Option<NotificationBridge>,
    configuration_changes: ConfigurationChangeService,
    watcher: Option<ConfigurationChangeWatcher>,
    settings_refresh_cancellation: CancellationToken,
    settings_refresh_task: Option<JoinHandle<AppResult<()>>>,
    task_executor: ApplicationTaskExecutor,
    sessions: Arc<SessionManager>,
    connection_probe_backend: Arc<SystemConnectionProbe>,
    remote_connection_backend: Arc<RusshRemoteConnectionService>,
    pooled_remote_connections: Arc<PooledRemoteConnectionService>,
    operations: Arc<OperationsService>,
    transfers: TransferService,
    session_logs: SessionLogRuntime,
    commands: Arc<CommandsService>,
    _vault: Arc<VaultStore>,
    remote_command_suggestions: Arc<RemoteCommandSuggestionProvider>,
    remote_suggestion_policy: RemoteSuggestionPolicy,
    sftp_transfer_policy: SftpTransferPolicyStore,
}

impl DesktopComposition {
    #[cfg(test)]
    pub async fn build(runtime: Handle, config_root: impl AsRef<Path>) -> AppResult<Self> {
        Self::build_with_storage(runtime, StorageCoordinator::new(config_root.as_ref())).await
    }

    pub async fn build_with_storage(
        runtime: Handle,
        storage: StorageCoordinator,
    ) -> AppResult<Self> {
        let config_root = storage.root().to_path_buf();
        let configuration = ConfigurationStore::initialize_with_storage(&config_root, storage)
        .map_err(|source| {
            AppError::infrastructure_with_source("Initializing the Dustterm configuration root failed", source)
        })?;
        let storage = configuration.storage_coordinator();
        if let Err(error) = storage.keep_private() {
            // Some disks have no permissions, and a folder of another user cannot be changed.
            tracing::warn!(event = "DATA_FOLDER_NOT_PRIVATE", %error);
        }
        let writable = configuration.recovery_state().mode == ConfigurationMode::ReadWrite;

        let configuration_repository: Arc<dyn ConfigurationRepository> =
            Arc::new(configuration.clone());
        let preferences = PreferencesService::new(configuration_repository);
        let profile_repository: Arc<dyn ProfileRepository> = Arc::new(configuration.clone());
        let profiles = ProfileService::new(
            profile_repository.clone(),
            Arc::new(SystemDefaultLocalShellProvider::new()),
        )
        .with_shell_discovery(Arc::new(SystemLocalShellDiscovery::new()));
        let configuration_changes =
            ConfigurationChangeService::new(Arc::new(configuration.clone()));

        let master_password = Arc::new(MasterPasswordPrompt::default());
        let vault = Arc::new(VaultStore::with_protection(
            storage.clone(),
            system_security_key(),
            Some(master_password.clone()),
        ));
        match vault.return_set_aside_entries() {
            Ok(0) => {}
            Ok(count) => tracing::info!(event = "VAULT_ENTRIES_RETURNED", count),
            Err(error) => tracing::warn!(event = "VAULT_ENTRIES_NOT_RETURNED", %error),
        }
        let vault_of_screen = vault.clone();
        dustterm_infrastructure::platform::screen_lock::watch(move || {
            vault_of_screen.screen_locked();
        });
        let vault_credential_resolver: Arc<dyn CredentialResolver> = vault.clone();
        let saved_host_repository =
            Arc::new(HostConfigurationRepository::new(configuration.clone()));
        let saved_hosts: Arc<dyn HostConnectionRepository> = saved_host_repository.clone();
        let known_hosts: Arc<dyn KnownHostsRepository> =
            Arc::new(KnownHostsStore::new(storage.clone(), writable));
        let remote_connection_backend = Arc::new(RusshRemoteConnectionService::new(
            RusshRemoteConnectionDependencies {
                hosts: saved_hosts.clone(),
                credentials: vault_credential_resolver.clone(),
                known_hosts: known_hosts.clone(),
            },
        ));
        let raw_remote_connections: Arc<dyn RemoteConnectionService> =
            remote_connection_backend.clone();
        let pooled_remote_connections = Arc::new(PooledRemoteConnectionService::new(
            raw_remote_connections.clone(),
            saved_hosts,
        ));
        let remote_connections: Arc<dyn RemoteConnectionService> =
            pooled_remote_connections.clone();

        let credential_vault: Arc<dyn CredentialVaultRepository> = vault.clone();
        let credential_service = CredentialService::new(credential_vault);
        let vault_key_repository: Arc<dyn VaultKeyRepository> = vault.clone();
        let vault_keys = VaultKeyManagementService::new(vault_key_repository);
        let host_management_repository: Arc<dyn HostManagementRepository> =
            saved_host_repository.clone();
        let android_devices = Arc::new(AndroidDeviceService::new(Arc::new(
            AdbDeviceRepository::default(),
        )));
        let host_management = HostManagementService::with_credentials(
            host_management_repository,
            credential_service.clone(),
        )
        .with_android_devices(android_devices.clone())
        .with_credential_cleanup(Arc::new(AtomicHostCredentialCleanup::new(
            configuration.clone(),
        )))
        .with_local_environment_resolver(vault_credential_resolver.clone());
        if writable {
            match host_management.recover_pending_local_host_save().await {
                Ok(CredentialCleanupStatus::Complete) => {}
                Ok(CredentialCleanupStatus::Deferred { remaining }) => {
                    tracing::warn!(event = "LOCAL_HOST_RECOVERY_DEFERRED", remaining);
                }
                Err(error) => {
                    tracing::warn!(
                        event = "LOCAL_HOST_RECOVERY_UNAVAILABLE",
                        code = error.public_code().as_str(),
                    );
                }
            }
        }

        let (
            notification_settings,
            terminal_notification_settings,
            remote_suggestion_policy,
            sftp_settings,
            auto_reconnect_enabled,
        ) = initial_runtime_settings(&preferences, writable).await?;
        // Terminals restored at start need the speeds before the window reads the settings.
        if let Ok(loaded) = preferences.load_settings().await {
            host_management.set_serial_port_settings(loaded.settings.serial_ports);
            android_devices.set_settings(loaded.settings.android);
            vault_keys.set_lock_settings(loaded.settings.vault);
            crate::logging::apply_settings(loaded.settings.program_log);
        }
        let sftp_transfer_policy = SftpTransferPolicyStore::new(sftp_settings)?;
        let notification_port: Arc<dyn NotificationPort> = Arc::new(NotifyRustAdapter);
        let notifications = Arc::new(build_notification_service(
            notification_port,
            notification_settings,
            terminal_notification_settings.as_ref(),
        )?);

        let session_logs = SessionLogRuntime::open(storage.clone());
        let session_recorder = session_logs.recorder();
        let local_transport: Arc<dyn SessionTransportFactory> =
            Arc::new(AndroidTerminalFactory::new(
                Arc::new(LocalPtySessionTransportFactory::new()),
                android_devices.clone(),
            ));
        let ssh_transport: Arc<dyn SessionTransportFactory> = Arc::new(
            SshSessionTransportFactory::new(raw_remote_connections.clone())
                .with_host_management(host_management.clone()),
        );
        let telnet_transport: Arc<dyn SessionTransportFactory> = Arc::new(
            TelnetSessionTransportFactory::new(TelnetRuntimeConfig::default())?,
        );
        let serial_factory = SerialSessionTransportFactory::new(SerialRuntimeConfig::default())?;
        let serial_debug: Arc<dyn dustterm_application::sessions::SerialDebugRegistry> =
            Arc::new(serial_factory.registry());
        let serial_ports = create_serial_port_service(&serial_factory);
        let serial_transport: Arc<dyn SessionTransportFactory> = Arc::new(serial_factory);
        let container_transport: Arc<dyn SessionTransportFactory> = Arc::new(
            ContainerSessionTransportFactory::new(raw_remote_connections.clone()),
        );
        let session_factory = Arc::new(
            CompositeSessionTransportFactory::new(local_transport)
                .with_provider(SessionTargetKind::Ssh, ssh_transport)
                .with_provider(SessionTargetKind::Telnet, telnet_transport)
                .with_provider(SessionTargetKind::Serial, serial_transport)
                .with_provider(SessionTargetKind::Container, container_transport),
        );
        let probe_transport_factory: Arc<dyn SessionTransportFactory> = session_factory.clone();
        let connection_probe_backend = Arc::new(SystemConnectionProbe::new(
            vault_credential_resolver,
            known_hosts.clone(),
            probe_transport_factory,
        ));
        let connection_probe_port: Arc<dyn ConnectionProbeBackend> =
            connection_probe_backend.clone();
        let connection_probe_service = Arc::new(ConnectionProbeService::new(connection_probe_port));
        let sessions = Arc::new(
            SessionManager::new(
                session_factory,
                runtime.clone(),
                SessionRuntimeConfig::default(),
            )
            .with_output_recorder(session_recorder),
        );
        let session_service: Arc<dyn SessionService> = sessions.clone();
        session_service
            .set_auto_reconnect_enabled(auto_reconnect_enabled)
            .await?;

        let command_history = Arc::new(SqliteCommandHistoryRepository::open_with_vault_or_unavailable(
            storage.clone(),
            vault.as_ref().clone(),
        ));
        let history_repository: Arc<dyn CommandHistoryRepository> = command_history.clone();
        let suggestion_feedback_repository: Arc<dyn CommandSuggestionFeedbackRepository> =
            command_history.clone();
        let snippet_preference_repository: Arc<dyn SnippetPreferenceRepository> =
            command_history.clone();
        let command_catalog =
            Arc::new(FileCommandCatalogRepository::new(storage.clone(), writable));
        let snippet_repository: Arc<dyn SnippetRepository> = command_catalog.clone();
        let workflow_repository: Arc<dyn WorkflowRepository> = command_catalog;
        let operations_command_executor: Arc<dyn OperationsCommandExecutor> = Arc::new(
            StructuredOperationsCommandExecutor::new(remote_connections.clone()),
        );
        let server_info_collector: Arc<dyn ServerInfoCollector> =
            Arc::new(SystemServerInfoCollector::without_local_lease_pool(
                operations_command_executor.clone(),
                remote_connections.clone(),
            ));
        let port_forward_runtime: Arc<dyn PortForwardRuntime> =
            Arc::new(SshPortForwardRuntime::new(raw_remote_connections.clone()));
        let bookmark_repository: Arc<dyn FileBookmarkRepository> =
            Arc::new(JsonFileBookmarkRepository::new(config_root.clone()));
        let local_files: Arc<dyn FileAccessProvider> = Arc::new(LocalFileProvider);
        let sftp_files: Arc<dyn FileAccessProvider> = Arc::new(
            SftpFileProvider::new(remote_connections.clone())
                .with_host_management(host_management.clone()),
        );
        let container_files: Arc<dyn FileAccessProvider> = Arc::new(ContainerFileProvider::new(
            operations_command_executor.clone(),
        ));
        let files = FileService::new(
            vec![local_files, sftp_files, container_files],
            bookmark_repository,
        )?;
        let remote_command_suggestions = Arc::new(
            RemoteCommandSuggestionProvider::new(
                files.clone(),
                remote_connections.clone(),
                remote_suggestion_policy.clone(),
            )
            .with_host_management(host_management.clone()),
        );
        let history_suggestions: Arc<dyn CommandSuggestionProvider> = Arc::new(
            HistoryCommandSuggestionProvider::new(
                history_repository.clone(),
                snippet_repository.clone(),
            ),
        );
        let spec_suggestions: Arc<dyn CommandSuggestionProvider> =
            Arc::new(StaticSpecSuggestionProvider::new()?);
        let local_suggestions: Arc<dyn CommandSuggestionProvider> =
            Arc::new(LocalCommandSuggestionProvider::new());
        let remote_suggestions: Arc<dyn CommandSuggestionProvider> =
            remote_command_suggestions.clone();
        let suggestions: Arc<dyn CommandSuggestionProvider> =
            Arc::new(CompositeCommandSuggestionProvider::new(vec![
                history_suggestions,
                spec_suggestions,
                local_suggestions,
                remote_suggestions,
            ])?);
        let commands = Arc::new(
            CommandsService::new(
                history_repository,
                snippet_repository,
                workflow_repository,
                suggestions,
                session_service.clone(),
            )
            .with_preferences(preferences.clone())
            .with_configuration_changes(configuration_changes.clone())
            .with_suggestion_feedback_repository(suggestion_feedback_repository)
            .with_snippet_preference_repository(snippet_preference_repository),
        );
        let operations = Arc::new(
            OperationsService::new(
                operations_command_executor.clone(),
                session_service.clone(),
                remote_connections.clone(),
                profile_repository,
                server_info_collector,
                port_forward_runtime,
            )
            .with_local_host_service(host_management.clone())
            .with_port_forward_definition_repository(Arc::new(PortForwardDefinitionStore::new(
                storage.clone(),
            ))),
        );
        let transfer_command_executor: Arc<dyn OperationsCommandExecutor> = Arc::new(
            StructuredOperationsCommandExecutor::new(raw_remote_connections.clone()),
        );
        let transfer_backends: Vec<Arc<dyn TransferBackend>> = vec![
            Arc::new(SftpTransferBackend::new(raw_remote_connections)),
            Arc::new(ContainerTransferBackend::new(transfer_command_executor)),
        ];
        let transfers = TransferService::new_with_recovery_repository(
            transfer_backends,
            runtime.clone(),
            TransferQueueOptions::default(),
            sftp_transfer_policy.clone(),
            Arc::new(JsonTransferRecoveryRepository::with_storage_coordinator(
                storage.clone(),
            )),
            Some(Arc::new(host_management.clone())),
        )?;
        let file_clipboard_download =
            available_file_clipboard(SystemFileClipboard::new()).map(|clipboard| {
                let file_clipboard_port: Arc<dyn FileClipboardPort> = Arc::new(clipboard);
                FileClipboardDownloadService::new(
                    files.clone(),
                    transfers.clone(),
                    file_clipboard_port,
                )
            });

        let workspace_storage = WorkspaceSessionStore::new(storage.clone(), writable);
        let workspace_repository: Arc<dyn WorkspaceSessionRepository> = Arc::new(workspace_storage);
        let workspace_sessions = WorkspaceSessionService::new(workspace_repository);
        let configuration_validation =
            ConfigurationValidationService::new(Arc::new(configuration.clone()));
        let configuration_directory = ConfigurationDirectoryService::new(Arc::new(
            SystemConfigurationDirectoryOpener::new(config_root.clone()),
        ));
        let snippet_transfer_files =
            SnippetTransferFileService::new(Arc::new(SystemSnippetTransferFileAdapter));

        let session_log_repository = session_logs.repository();
        let session_log_service = SessionLogService::new(session_log_repository);

        let task_executor = ApplicationTaskExecutor::new(runtime.clone());

        let initial_file_path = dirs::home_dir()
            .or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| AppError::unsupported("The local start directory of the file browser could not be determined"))?;
        let mut app_services = AppServices::new(
            WorkspaceService::new(),
            session_service.clone(),
            task_executor.clone(),
            preferences.clone(),
            profiles.clone(),
        )
        .with_vault_keys(vault_keys)
        .with_master_password(master_password)
        .with_host_reachability(Arc::new(NetworkReachability::default()))
        .with_screen_color_sampler(Arc::new(
            dustterm_infrastructure::platform::color_sampler::PlatformScreenColorSampler,
        ))
        .with_workspace_sessions(workspace_sessions)
        .with_files(
            files.clone(),
            transfers.clone(),
            FileEndpoint::Local {
                path: initial_file_path,
            },
        )
        .with_commands(commands.clone())
        .with_commands_configuration_actions(
            Some(config_root.join("snippets").to_string_lossy().into_owned()),
            std::env::current_exe()
                .ok()
                .and_then(|executable| configuration_validator_command(&executable, &config_root)),
        )
        .with_configuration_directory(configuration_directory)
        .with_snippet_transfer_files(snippet_transfer_files)
        .with_configuration_validation(configuration_validation.clone())
        .with_connections(
            host_management.clone(),
            remote_connections.clone(),
        )
        .with_connection_probe_service(connection_probe_service)
        .with_ssh_config_import(Arc::new(FileSshConfigImportService))
        .with_serial_ports(serial_ports)
        .with_updates(Arc::new(dustterm_infrastructure::updates::GithubUpdates::new(
            &config_root,
            crate::config_root::ConfigRoot::is_portable(),
        )))
        .with_serial_debug(serial_debug)
        .with_known_hosts(known_hosts)
        .with_notifications(notifications.clone())
        .with_operations(operations.clone())
        .with_session_logs(session_log_service.clone())
        .with_configuration_changes(configuration_changes.clone());
        if let Some(file_clipboard_download) = file_clipboard_download {
            app_services = app_services.with_file_clipboard_download(file_clipboard_download);
        }
        if let Some(locale) = sys_locale::get_locale() {
            app_services = app_services.with_system_locale(locale);
        }

        let notification_bridge = NotificationBridge::start(
            runtime.clone(),
            transfers.clone(),
            host_management.clone(),
            sessions.clone(),
            notifications.clone(),
        )
        .await;
        let mut composition = Self {
            runtime,
            app_services,
            configuration,
            storage,
            preferences,
            notifications,
            notification_bridge: Some(notification_bridge),
            configuration_changes,
            watcher: None,
            settings_refresh_cancellation: CancellationToken::new(),
            settings_refresh_task: None,
            task_executor,
            sessions,
            connection_probe_backend,
            remote_connection_backend,
            pooled_remote_connections,
            operations,
            transfers,
            session_logs,
            commands,
            _vault: vault,
            remote_command_suggestions,
            remote_suggestion_policy,
            sftp_transfer_policy,
        };

        composition.start_settings_refresh_worker();
        match ConfigurationChangeWatcher::start(composition.configuration.clone()) {
            Ok(watcher) => composition.watcher = Some(watcher),
            Err(error) => {
                tracing::warn!(
                    event = "CONFIGURATION_WATCHER_UNAVAILABLE",
                    code = error.public_code().as_str(),
                );
            }
        }
        composition.prune_old_suggestion_data().await;
        Ok(composition)
    }

    pub fn app_services(&self) -> AppServices {
        self.app_services.clone()
    }

    pub fn storage_coordinator(&self) -> dustterm_infrastructure::storage::StorageCoordinator {
        self.storage.clone()
    }

    pub async fn shutdown_until(&mut self, deadline: Instant) -> AppResult<()> {
        let settings_refresh_cancellation = &self.settings_refresh_cancellation;
        let notification_bridge = &mut self.notification_bridge;
        let task_executor = &self.task_executor;
        let operations = &self.operations;
        let transfers = &self.transfers;
        let watcher = &mut self.watcher;
        let settings_refresh_task = &mut self.settings_refresh_task;
        let remote_command_suggestions = &self.remote_command_suggestions;
        let remote_connection_backend = &self.remote_connection_backend;
        let pooled_remote_connections = &self.pooled_remote_connections;
        let connection_probe_backend = &self.connection_probe_backend;
        let sessions = &self.sessions;
        let session_logs = &self.session_logs;

        settings_refresh_cancellation.cancel();
        if let Some(bridge) = notification_bridge.as_ref() {
            bridge.begin_shutdown();
        }
        let mut core_failures = Vec::new();
        record_shutdown_result(
            &mut core_failures,
            "task_executor",
            task_executor.begin_shutdown(),
        );
        operations.begin_shutdown(deadline);

        let (
            operations_result,
            notification_result,
            transfer_result,
            watcher_result,
            suggestion_result,
            (ssh_pool_result, ssh_result),
            connection_probe_result,
            (task_executor_result, session_result),
        ) = tokio::join!(
            operations.shutdown_until(deadline),
            stop_notification_bridge(notification_bridge, deadline),
            transfers.shutdown_until(deadline),
            stop_configuration_watcher(watcher, settings_refresh_task, deadline),
            remote_command_suggestions.shutdown_until(deadline),
            async {
                let pool_result = pooled_remote_connections.shutdown_until(deadline).await;
                let backend_result =
                    remote_connection_backend.shutdown_until(deadline).await;
                (pool_result, backend_result)
            },
            connection_probe_backend.shutdown_until(deadline),
            async {
                tokio::join!(
                    task_executor.shutdown_until(deadline),
                    sessions.close_all_until(deadline),
                )
            },
        );
        for (resource, result) in [
            ("operations", operations_result),
            ("notifications", notification_result),
            ("transfer", transfer_result),
            ("configuration_watcher", watcher_result),
            ("command_suggestions", suggestion_result),
            ("ssh_pool", ssh_pool_result),
            ("ssh", ssh_result),
            ("connection_probe", connection_probe_result),
            ("task_executor", task_executor_result),
            ("terminal_sessions", session_result),
            (
                "session_logs",
                session_logs.shutdown_until(deadline.into_std()).await,
            ),
        ] {
            record_shutdown_result(&mut core_failures, resource, result);
        }
        if !core_failures.is_empty() {
            return Err(AppError::infrastructure_with_source(
                "Some resources did not finish cleaning up when the desktop exited",
                ShutdownFailures(core_failures),
            ));
        }

        Ok(())
    }

    fn start_settings_refresh_worker(&mut self) {
        let changes = self.configuration_changes.clone();
        let preferences = self.preferences.clone();
        let sessions: Arc<dyn SessionService> = self.sessions.clone();
        let notifications = self.notifications.clone();
        let remote_suggestion_policy = self.remote_suggestion_policy.clone();
        let sftp_transfer_policy = self.sftp_transfer_policy.clone();
        let cancellation = self.settings_refresh_cancellation.clone();
        self.settings_refresh_task = Some(self.runtime.spawn(async move {
            refresh_runtime_settings_on_changes(
                changes,
                RuntimeSettingsRefreshContext {
                    preferences,
                    sessions,
                    notifications,
                    remote_suggestion_policy,
                    sftp_transfer_policy,
                },
                cancellation,
            )
            .await;
            Ok(())
        }));
    }

    async fn prune_old_suggestion_data(&self) {
        let commands = self.commands.clone();
        if let Err(error) = self
            .task_executor
            .run(move |_| async move { commands.prune_suggestion_data().await.map(|_| ()) })
            .await
        {
            tracing::warn!(
                event = "COMMAND_SUGGESTION_RETENTION_CLEANUP_UNAVAILABLE",
                code = error.public_code().as_str()
            );
        }
    }
}

fn available_file_clipboard(
    clipboard: AppResult<SystemFileClipboard>,
) -> Option<SystemFileClipboard> {
    match clipboard {
        Ok(clipboard) => Some(clipboard),
        Err(error) => {
            tracing::warn!(
                event = "FILE_CLIPBOARD_UNAVAILABLE",
                code = error.public_code().as_str(),
            );
            None
        }
    }
}

fn create_serial_port_service(serial: &SerialSessionTransportFactory) -> Arc<SerialPortService> {
    Arc::new(SerialPortService::new(Arc::new(
        TokioSerialPortRepository::new(serial.registry()),
    )))
}

async fn initial_runtime_settings(
    preferences: &PreferencesService,
    writable: bool,
) -> AppResult<(
    DesktopNotificationSettings,
    Option<TerminalSettings>,
    RemoteSuggestionPolicy,
    SftpPerformanceSettings,
    bool,
)> {
    if !writable {
        return Ok((
            disabled_notification_settings(),
            None,
            disabled_remote_suggestion_policy(),
            SftpPerformanceSettings::default(),
            false,
        ));
    }
    let settings = match preferences.load_settings().await {
        Ok(loaded) => loaded.settings,
        Err(error) => {
            tracing::warn!(
                event = "DESKTOP_SETTINGS_LOAD_FALLBACK",
                code = error.public_code().as_str(),
            );
            return Ok((
                disabled_notification_settings(),
                None,
                disabled_remote_suggestion_policy(),
                SftpPerformanceSettings::default(),
                false,
            ));
        }
    };
    let remote_suggestion_policy = RemoteSuggestionPolicy::new(true);
    let sftp_settings = settings.sftp;
    let auto_reconnect_enabled = settings.terminal.auto_reconnect;
    Ok((
        settings.desktop_notifications,
        Some(settings.terminal),
        remote_suggestion_policy,
        sftp_settings,
        auto_reconnect_enabled,
    ))
}

/// Shows system notifications in the language of the interface.
struct InterfaceLanguagePort(Arc<dyn NotificationPort>);

#[async_trait::async_trait]
impl NotificationPort for InterfaceLanguagePort {
    async fn send(&self, payload: NotificationPayload) -> AppResult<()> {
        self.0
            .send(NotificationPayload {
                title: dustterm_ui::locale::text(payload.title).to_string(),
                body: dustterm_ui::locale::text(payload.body).to_string(),
            })
            .await
    }
}

fn build_notification_service(
    port: Arc<dyn NotificationPort>,
    settings: DesktopNotificationSettings,
    terminal: Option<&TerminalSettings>,
) -> AppResult<DesktopNotificationService> {
    let notifications =
        DesktopNotificationService::new(Arc::new(InterfaceLanguagePort(port)), settings);
    if let Some(terminal) = terminal {
        notifications.update_terminal_settings(terminal)?;
    }
    Ok(notifications)
}

fn disabled_notification_settings() -> DesktopNotificationSettings {
    DesktopNotificationSettings::default()
}

fn disabled_remote_suggestion_policy() -> RemoteSuggestionPolicy {
    RemoteSuggestionPolicy::new(false)
}

struct RuntimeSettingsRefreshContext {
    preferences: PreferencesService,
    sessions: Arc<dyn SessionService>,
    notifications: Arc<DesktopNotificationService>,
    remote_suggestion_policy: RemoteSuggestionPolicy,
    sftp_transfer_policy: SftpTransferPolicyStore,
}

async fn refresh_runtime_settings_on_changes(
    changes: ConfigurationChangeService,
    context: RuntimeSettingsRefreshContext,
    cancellation: CancellationToken,
) {
    let RuntimeSettingsRefreshContext {
        preferences,
        sessions,
        notifications,
        remote_suggestion_policy,
        sftp_transfer_policy,
    } = context;
    let mut subscription = changes.subscribe();
    let mut current_mode = changes.recovery_state().mode;
    loop {
        let message = subscription.recv(cancellation.child_token()).await;
        match message {
            ConfigurationChangeMessage::Changed(event) => {
                let mode_changed = event.recovery_state.mode != current_mode;
                current_mode = event.recovery_state.mode;
                let settings_changed = event.full_rescan_required
                    || event
                        .relative_paths
                        .iter()
                        .any(|path| path.replace('\\', "/") == "settings.toml");
                if current_mode != ConfigurationMode::ReadWrite {
                    update_auto_reconnect_safely(sessions.as_ref(), false).await;
                    update_notification_settings_safely(
                        &notifications,
                        disabled_notification_settings(),
                        None,
                    );
                    update_remote_suggestion_policy_safely(
                        &remote_suggestion_policy,
                        disabled_remote_suggestion_policy(),
                    );
                } else if mode_changed || settings_changed {
                    reload_runtime_settings(
                        &preferences,
                        sessions.as_ref(),
                        &notifications,
                        &remote_suggestion_policy,
                        &sftp_transfer_policy,
                    )
                    .await;
                }
            }
            ConfigurationChangeMessage::RescanRequired => {
                current_mode = changes.recovery_state().mode;
                if current_mode == ConfigurationMode::ReadWrite {
                    reload_runtime_settings(
                        &preferences,
                        sessions.as_ref(),
                        &notifications,
                        &remote_suggestion_policy,
                        &sftp_transfer_policy,
                    )
                    .await;
                } else {
                    update_auto_reconnect_safely(sessions.as_ref(), false).await;
                    update_notification_settings_safely(
                        &notifications,
                        disabled_notification_settings(),
                        None,
                    );
                    update_remote_suggestion_policy_safely(
                        &remote_suggestion_policy,
                        disabled_remote_suggestion_policy(),
                    );
                }
            }
            ConfigurationChangeMessage::Cancelled | ConfigurationChangeMessage::Closed => return,
        }
    }
}

async fn reload_runtime_settings(
    preferences: &PreferencesService,
    sessions: &dyn SessionService,
    notifications: &DesktopNotificationService,
    remote_suggestion_policy: &RemoteSuggestionPolicy,
    sftp_transfer_policy: &SftpTransferPolicyStore,
) {
    match preferences.load_settings().await {
        Ok(snapshot) => {
            crate::logging::apply_settings(snapshot.settings.program_log);
            let writable = preferences.recovery_state().mode == ConfigurationMode::ReadWrite;
            update_auto_reconnect_safely(
                sessions,
                writable && snapshot.settings.terminal.auto_reconnect,
            )
            .await;
            let writable =
                writable && preferences.recovery_state().mode == ConfigurationMode::ReadWrite;
            update_notification_settings_safely(
                notifications,
                if writable {
                    snapshot.settings.desktop_notifications
                } else {
                    disabled_notification_settings()
                },
                writable.then_some(&snapshot.settings.terminal),
            );
            update_remote_suggestion_policy_safely(
                remote_suggestion_policy,
                RemoteSuggestionPolicy::new(writable),
            );
            if writable {
                update_sftp_transfer_policy_safely(sftp_transfer_policy, snapshot.settings.sftp);
            }
        }
        Err(error) => {
            update_auto_reconnect_safely(sessions, false).await;
            tracing::warn!(
                event = "DESKTOP_SETTINGS_RELOAD_FAILED",
                code = error.public_code().as_str()
            );
            tracing::warn!(
                event = "SFTP_POLICY_REMAINS_LAST_VALID",
                code = error.public_code().as_str()
            );
            update_notification_settings_safely(
                notifications,
                disabled_notification_settings(),
                None,
            );
            update_remote_suggestion_policy_safely(
                remote_suggestion_policy,
                disabled_remote_suggestion_policy(),
            );
        }
    }
}

fn update_sftp_transfer_policy_safely(
    policy: &SftpTransferPolicyStore,
    settings: SftpPerformanceSettings,
) {
    if let Err(error) = policy.update(settings) {
        tracing::error!(
            event = "SFTP_TRANSFER_POLICY_UPDATE_FAILED",
            code = error.public_code().as_str()
        );
    }
}

async fn update_auto_reconnect_safely(sessions: &dyn SessionService, enabled: bool) {
    if let Err(error) = sessions.set_auto_reconnect_enabled(enabled).await {
        tracing::error!(
            event = "TERMINAL_AUTO_RECONNECT_POLICY_UPDATE_FAILED",
            code = error.public_code().as_str()
        );
    }
}

fn update_remote_suggestion_policy_safely(
    policy: &RemoteSuggestionPolicy,
    updated: RemoteSuggestionPolicy,
) {
    policy.set_runtime_available(updated.runtime_available());
}

fn update_notification_settings_safely(
    notifications: &DesktopNotificationService,
    settings: DesktopNotificationSettings,
    terminal: Option<&TerminalSettings>,
) {
    let terminal_result = match terminal {
        Some(terminal) => notifications.update_terminal_settings(terminal),
        None => notifications.clear_terminal_settings(),
    };
    let settings = if let Err(error) = terminal_result {
        tracing::error!(
            event = "TERMINAL_NOTIFICATION_SETTINGS_UPDATE_FAILED",
            code = error.public_code().as_str()
        );
        disabled_notification_settings()
    } else {
        settings
    };
    if let Err(error) = notifications.update_settings(settings) {
        tracing::error!(
            event = "DESKTOP_NOTIFICATION_SETTINGS_UPDATE_FAILED",
            code = error.public_code().as_str()
        );
    }
}

async fn stop_notification_bridge(
    bridge: &mut Option<NotificationBridge>,
    deadline: Instant,
) -> AppResult<()> {
    match bridge.as_mut() {
        Some(bridge) => bridge.shutdown_until(deadline).await,
        None => Ok(()),
    }
}

async fn stop_configuration_watcher(
    watcher: &mut Option<ConfigurationChangeWatcher>,
    settings_task: &mut Option<JoinHandle<AppResult<()>>>,
    deadline: Instant,
) -> AppResult<()> {
    let (watcher_result, task_result) = tokio::join!(
        stop_watcher(watcher, deadline),
        join_settings_refresh_task(settings_task, deadline),
    );
    let mut failures = Vec::new();
    append_failure(&mut failures, watcher_result);
    append_failure(&mut failures, task_result);
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::infrastructure_with_source(
            "Not all configuration change listeners exited",
            ShutdownFailures(failures),
        ))
    }
}

async fn stop_watcher(
    watcher: &mut Option<ConfigurationChangeWatcher>,
    deadline: Instant,
) -> AppResult<()> {
    let Some(active) = watcher.as_mut() else {
        return Ok(());
    };
    active.shutdown_until(deadline.into_std()).await?;
    *watcher = None;
    Ok(())
}

async fn join_settings_refresh_task(
    task: &mut Option<JoinHandle<AppResult<()>>>,
    deadline: Instant,
) -> AppResult<()> {
    let Some(active) = task.as_mut() else {
        return Ok(());
    };
    let result = match timeout_at(deadline, active).await {
        Ok(result) => result,
        Err(_) => return Err(AppError::timeout("Wait for the configuration refresh task to exit")),
    };
    *task = None;
    result.map_err(|source| {
        AppError::infrastructure_with_source("The configuration refresh task ended unexpectedly", source)
    })?
}

fn record_shutdown_result(
    failures: &mut Vec<AppError>,
    resource: &'static str,
    result: AppResult<()>,
) {
    if let Err(error) = &result {
        log_shutdown_failure(resource, error);
    }
    append_failure(failures, result);
}

fn log_shutdown_failure(resource: &'static str, error: &AppError) {
    tracing::warn!(
        event = "HOST_RESOURCE_STOP_FAILED",
        shutdown_resource = resource,
        code = error.public_code().as_str(),
    );
}

fn append_failure(failures: &mut Vec<AppError>, result: AppResult<()>) {
    if let Err(error) = result {
        failures.push(error);
    }
}

#[derive(Debug)]
struct ShutdownFailures(Vec<AppError>);

impl fmt::Display for ShutdownFailures {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} desktop cleanup steps failed", self.0.len())
    }
}

impl Error for ShutdownFailures {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.first().map(|error| error as &(dyn Error + 'static))
    }
}

#[cfg(test)]
#[path = "../tests/support/terminal_notification_settings.rs"]
mod terminal_notification_settings_tests;

#[cfg(test)]
#[path = "../tests/support/composition_shutdown_unit.rs"]
mod shutdown_ordering_tests;

#[cfg(test)]
#[path = "../tests/support/serial_port_composition_unit.rs"]
mod serial_port_composition_tests;

#[cfg(test)]
#[path = "../tests/support/composition_startup_unit.rs"]
mod composition_startup_unit;
