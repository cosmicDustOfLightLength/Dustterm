//! Application services used by the root view.

use dustterm_application::connections::master_password::MasterPasswordPrompt;
use std::sync::Arc;

use dustterm_application::{
    SessionService,
    commands::{CommandsService, SnippetTransferFileService},
    configuration_changes::ConfigurationChangeService,
    configuration_directory::ConfigurationDirectoryService,
    connections::{
        KnownHostsRepository, RemoteConnectionService,
        SerialPortService, SshConfigImportService,
        credentials::VaultKeyManagementService,
        management::HostManagementService,
        probe::ConnectionProbeService,
        reachability::HostReachability,
    },
    executor::ApplicationTaskExecutor,
    files::{
        FileService, clipboard_download::FileClipboardDownloadService, editor::FileEditorService,
    },
    operations::OperationsService,
    platform::{
        DesktopNotificationService,
    },
    preferences::{ConfigurationValidationService, PreferencesService, ProfileService},
    sessions::{SerialDebugRegistry, logging::SessionLogService},
    transfers::TransferService,
    updates::UpdateService,
    workspace::{WorkspaceService, WorkspaceSessionService},
};
use dustterm_domain::files::FileEndpoint;

use crate::features::commands::CommandsConfigurationActions;
use dustterm_application::preferences::ThemeImportFileLoader;

#[derive(Clone)]
pub struct AppServices {
    pub workspace: WorkspaceService,
    pub sessions: Arc<dyn SessionService>,
    pub executor: ApplicationTaskExecutor,
    pub preferences: PreferencesService,
    pub profiles: ProfileService,
    pub vault_keys: Option<VaultKeyManagementService>,
    pub screen_color_sampler:
        Option<Arc<dyn dustterm_application::preferences::color_sampler::ScreenColorSampler>>,
    pub theme_import_loader: Option<Arc<dyn ThemeImportFileLoader>>,
    pub files: Option<FileService>,
    pub transfers: Option<TransferService>,
    pub file_clipboard_download: Option<FileClipboardDownloadService>,
    pub workspace_sessions: Option<WorkspaceSessionService>,
    pub session_logs: Option<SessionLogService>,
    pub notifications: Option<Arc<DesktopNotificationService>>,
    pub file_editor: Option<FileEditorService>,
    pub initial_file_endpoint: Option<FileEndpoint>,
    pub commands: Option<Arc<CommandsService>>,
    pub(crate) commands_configuration_actions: CommandsConfigurationActions,
    pub configuration_directory: Option<ConfigurationDirectoryService>,
    pub snippet_transfer_files: Option<SnippetTransferFileService>,
    pub configuration_validation: Option<ConfigurationValidationService>,
    pub hosts: Option<HostManagementService>,
    pub remote_connections: Option<Arc<dyn RemoteConnectionService>>,
    pub connection_probe: Option<Arc<ConnectionProbeService>>,
    pub ssh_config_import: Option<Arc<dyn SshConfigImportService>>,
    pub serial_ports: Option<Arc<SerialPortService>>,
    pub updates: Option<Arc<dyn UpdateService>>,
    pub master_password: Option<Arc<MasterPasswordPrompt>>,
    pub serial_debug: Option<Arc<dyn SerialDebugRegistry>>,
    pub known_hosts: Option<Arc<dyn KnownHostsRepository>>,
    pub operations: Option<Arc<OperationsService>>,
    pub configuration_changes: Option<ConfigurationChangeService>,
    pub host_reachability: Option<Arc<dyn HostReachability>>,
    pub system_locale: Option<String>,
}

impl AppServices {
    pub fn with_serial_debug(mut self, service: Arc<dyn SerialDebugRegistry>) -> Self {
        self.serial_debug = Some(service);
        self
    }

    pub fn with_theme_import_loader(mut self, loader: Arc<dyn ThemeImportFileLoader>) -> Self {
        self.theme_import_loader = Some(loader);
        self
    }

    pub fn with_known_hosts(mut self, service: Arc<dyn KnownHostsRepository>) -> Self {
        self.known_hosts = Some(service);
        self
    }

    pub fn with_ssh_config_import(mut self, service: Arc<dyn SshConfigImportService>) -> Self {
        self.ssh_config_import = Some(service);
        self
    }

    pub fn with_screen_color_sampler(
        mut self,
        sampler: Arc<dyn dustterm_application::preferences::color_sampler::ScreenColorSampler>,
    ) -> Self {
        self.screen_color_sampler = Some(sampler);
        self
    }

    pub fn new(
        workspace: WorkspaceService,
        sessions: Arc<dyn SessionService>,
        executor: ApplicationTaskExecutor,
        preferences: PreferencesService,
        profiles: ProfileService,
    ) -> Self {
        Self {
            workspace,
            sessions,
            executor,
            preferences,
            profiles,
            vault_keys: None,
            screen_color_sampler: None,
            theme_import_loader: None,
            files: None,
            transfers: None,
            file_clipboard_download: None,
            workspace_sessions: None,
            session_logs: None,
            notifications: None,
            file_editor: None,
            initial_file_endpoint: None,
            commands: None,
            commands_configuration_actions: CommandsConfigurationActions::default(),
            configuration_directory: None,
            snippet_transfer_files: None,
            configuration_validation: None,
            hosts: None,
            remote_connections: None,
            connection_probe: None,
            ssh_config_import: None,
            serial_ports: None,
            master_password: None,
            updates: None,
            serial_debug: None,
            known_hosts: None,
            operations: None,
            configuration_changes: None,
            host_reachability: None,
            system_locale: None,
        }
    }

    pub fn with_files(
        mut self,
        files: FileService,
        transfers: TransferService,
        initial_file_endpoint: FileEndpoint,
    ) -> Self {
        self.file_editor = Some(FileEditorService::new(files.clone()));
        self.files = Some(files);
        self.transfers = Some(transfers);
        self.initial_file_endpoint = Some(initial_file_endpoint);
        self
    }

    pub fn with_file_clipboard_download(mut self, service: FileClipboardDownloadService) -> Self {
        self.file_clipboard_download = Some(service);
        self
    }

    pub fn with_commands_configuration_actions(
        mut self,
        directory: Option<String>,
        validator_command: Option<String>,
    ) -> Self {
        self.commands_configuration_actions =
            CommandsConfigurationActions::new(directory, validator_command);
        self
    }

    pub(crate) fn commands_configuration_actions(&self) -> CommandsConfigurationActions {
        self.commands_configuration_actions.clone()
    }

    pub fn with_workspace_sessions(mut self, service: WorkspaceSessionService) -> Self {
        self.workspace_sessions = Some(service);
        self
    }

    pub fn with_session_logs(mut self, service: SessionLogService) -> Self {
        self.session_logs = Some(service);
        self
    }

    pub fn with_notifications(mut self, service: Arc<DesktopNotificationService>) -> Self {
        self.notifications = Some(service);
        self
    }

    pub fn with_commands(mut self, commands: Arc<CommandsService>) -> Self {
        self.commands = Some(commands);
        self
    }

    pub fn with_configuration_directory(mut self, service: ConfigurationDirectoryService) -> Self {
        self.configuration_directory = Some(service);
        self
    }

    pub fn with_snippet_transfer_files(mut self, service: SnippetTransferFileService) -> Self {
        self.snippet_transfer_files = Some(service);
        self
    }

    pub fn with_configuration_validation(
        mut self,
        service: ConfigurationValidationService,
    ) -> Self {
        self.configuration_validation = Some(service);
        self
    }

    pub fn with_vault_keys(mut self, vault_keys: VaultKeyManagementService) -> Self {
        self.vault_keys = Some(vault_keys);
        self
    }

    pub fn with_connections(
        mut self,
        hosts: HostManagementService,
        remote_connections: Arc<dyn RemoteConnectionService>,
    ) -> Self {
        self.hosts = Some(hosts);
        self.remote_connections = Some(remote_connections);
        self
    }

    pub fn with_connection_probe_service(mut self, service: Arc<ConnectionProbeService>) -> Self {
        self.connection_probe = Some(service);
        self
    }

    pub fn with_serial_ports(mut self, service: Arc<SerialPortService>) -> Self {
        self.serial_ports = Some(service);
        self
    }

    /// The window asks for the master password when the vault needs it.
    pub fn with_master_password(mut self, prompt: Arc<MasterPasswordPrompt>) -> Self {
        self.master_password = Some(prompt);
        self
    }

    pub fn with_updates(mut self, service: Arc<dyn UpdateService>) -> Self {
        self.updates = Some(service);
        self
    }

    pub fn with_operations(mut self, operations: Arc<OperationsService>) -> Self {
        self.operations = Some(operations);
        self
    }

    pub fn with_host_reachability(mut self, service: Arc<dyn HostReachability>) -> Self {
        self.host_reachability = Some(service);
        self
    }

    pub fn with_configuration_changes(mut self, changes: ConfigurationChangeService) -> Self {
        self.configuration_changes = Some(changes);
        self
    }

    pub fn with_system_locale(mut self, locale: String) -> Self {
        self.system_locale = Some(locale);
        self
    }
}
