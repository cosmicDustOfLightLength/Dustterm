//! Phones with Android that the user's `adb` program sees. They are never saved to a file.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use async_trait::async_trait;
use dustterm_domain::{identity::HostId, sessions::LocalSessionTarget};
use tokio_util::sync::CancellationToken;

use super::serial_port_hosts::{device_host_id, device_name};
use crate::{AppError, AppResult, preferences::settings::AndroidSettings};

/// The dot keeps these identifiers apart from saved hosts, which are named by a UUID.
const PREFIX: &str = "android.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AndroidDeviceState {
    Ready,
    /// The phone asks its owner whether this computer may debug it.
    Unauthorized,
    /// Linux does not let this user open the USB device.
    NoPermission,
    Offline,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AndroidDevice {
    /// Serial number, or an address such as `192.168.1.20:5555` over Wi-Fi.
    pub serial: String,
    pub model: Option<String>,
    pub state: AndroidDeviceState,
}

impl AndroidDevice {
    /// The identifier is stable, so an open tab finds its phone after a restart.
    pub fn id(&self) -> Option<HostId> {
        device_host_id(PREFIX, &self.serial)
    }

    pub fn name(&self) -> &str {
        self.model.as_deref().unwrap_or(&self.serial)
    }
}

/// The phone behind an identifier, or `None` for a saved host.
pub fn android_device_serial(id: &str) -> Option<String> {
    device_name(PREFIX, id)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdbProgram {
    pub path: PathBuf,
    /// `None` when the file cannot be started or is something else.
    pub version: Option<String>,
}

#[async_trait]
pub trait AndroidDeviceRepository: Send + Sync {
    /// Finds `adb`; a path given by the user is the only place that counts then.
    fn find(&self, configured: &str) -> Option<PathBuf>;
    async fn version(&self, adb: &Path) -> Option<String>;
    async fn list(&self, adb: &Path, cancel: CancellationToken) -> AppResult<Vec<AndroidDevice>>;
}

pub struct AndroidDeviceService {
    repository: Arc<dyn AndroidDeviceRepository>,
    settings: RwLock<AndroidSettings>,
}

impl AndroidDeviceService {
    pub fn new(repository: Arc<dyn AndroidDeviceRepository>) -> Self {
        Self {
            repository,
            settings: RwLock::default(),
        }
    }

    pub fn set_settings(&self, settings: AndroidSettings) {
        *self
            .settings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
    }

    fn adb(&self) -> AppResult<PathBuf> {
        let settings = self
            .settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.repository.find(&settings.adb_path).ok_or_else(|| {
            AppError::unsupported("adb was not found; choose its path in the settings")
        })
    }

    pub async fn list(&self, cancel: CancellationToken) -> AppResult<Vec<AndroidDevice>> {
        let adb = self.adb()?;
        self.repository.list(&adb, cancel).await
    }

    /// Tells the settings page which program would be used with this path.
    pub async fn check(&self, configured: &str) -> Option<AdbProgram> {
        let path = self.repository.find(configured)?;
        let version = self.repository.version(&path).await;
        Some(AdbProgram { path, version })
    }

    pub fn shell_target(&self, serial: &str) -> AppResult<LocalSessionTarget> {
        Ok(LocalSessionTarget {
            program: self.adb()?.into_os_string(),
            args: ["-s", serial, "shell"].map(OsString::from).to_vec(),
            working_directory: None,
            environment: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;

    #[async_trait]
    impl AndroidDeviceRepository for Fake {
        fn find(&self, configured: &str) -> Option<PathBuf> {
            (configured != "wrong").then(|| PathBuf::from("/tools/adb"))
        }

        async fn version(&self, _: &Path) -> Option<String> {
            None
        }

        async fn list(&self, _: &Path, _: CancellationToken) -> AppResult<Vec<AndroidDevice>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn a_phone_and_its_identifier_lead_to_each_other() {
        for serial in [
            "R58M123ABC",
            "192.168.1.20:5555",
            "adb-R58M123ABC-x1Y2z3._adb-tls-connect._tcp",
        ] {
            let device = AndroidDevice {
                serial: serial.to_owned(),
                model: None,
                state: AndroidDeviceState::Ready,
            };
            let id = device.id().unwrap();
            assert_eq!(android_device_serial(id.as_str()).as_deref(), Some(serial));
            assert_eq!(device.name(), serial);
        }
        assert_eq!(android_device_serial(HostId::new().as_str()), None);
        assert_eq!(android_device_serial("serial-port.COM16"), None);
    }

    #[test]
    fn the_terminal_of_a_phone_is_adb_shell_on_that_phone() {
        let service = AndroidDeviceService::new(Arc::new(Fake));
        let target = service.shell_target("192.168.1.20:5555").unwrap();
        assert_eq!(target.program, "/tools/adb");
        assert_eq!(target.args, ["-s", "192.168.1.20:5555", "shell"]);

        service.set_settings(AndroidSettings {
            show_devices: true,
            adb_path: "wrong".to_owned(),
            ..AndroidSettings::default()
        });
        assert!(service.shell_target("R58M123ABC").is_err());
    }
}
