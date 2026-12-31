//! Phones with Android that the user's `adb` program sees. They are never saved to a file.

use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use dustterm_domain::{identity::HostId, sessions::LocalSessionTarget};
use tokio_util::sync::CancellationToken;

use super::serial_port_hosts::{device_host_id, device_name};
use crate::{
    AppError, AppResult, preferences::settings::AndroidSettings, sessions::SerialTraffic,
};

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

/// Bytes of all terminals of one phone since the program started.
#[derive(Debug, Default)]
struct PhoneTraffic {
    received: AtomicU64,
    sent: AtomicU64,
    terminals: AtomicUsize,
}

/// Counts the bytes of one open terminal; the phone has no traffic after the last one is dropped.
#[derive(Debug)]
pub struct AndroidTerminal(Arc<PhoneTraffic>);

impl AndroidTerminal {
    fn new(phone: Arc<PhoneTraffic>) -> Self {
        phone.terminals.fetch_add(1, Ordering::Relaxed);
        Self(phone)
    }

    pub fn received(&self, bytes: usize) {
        self.0.received.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn sent(&self, bytes: usize) {
        self.0.sent.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

impl Drop for AndroidTerminal {
    fn drop(&mut self) {
        self.0.terminals.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct AndroidDeviceService {
    repository: Arc<dyn AndroidDeviceRepository>,
    settings: RwLock<AndroidSettings>,
    /// By the serial number.
    traffic: Mutex<HashMap<String, Arc<PhoneTraffic>>>,
}

impl AndroidDeviceService {
    pub fn new(repository: Arc<dyn AndroidDeviceRepository>) -> Self {
        Self {
            repository,
            settings: RwLock::default(),
            traffic: Mutex::default(),
        }
    }

    /// The counter for a new terminal, when the target is the one from `shell_target`.
    pub fn terminal(&self, target: &LocalSessionTarget) -> Option<AndroidTerminal> {
        let [option, serial, command] = target.args.as_slice() else {
            return None;
        };
        let adb = Path::new(&target.program).file_stem()? == "adb";
        if !adb || option != "-s" || command != "shell" {
            return None;
        }
        let mut phones = self
            .traffic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let phone = phones.entry(serial.to_str()?.to_owned()).or_default();
        Some(AndroidTerminal::new(phone.clone()))
    }

    /// Traffic of the terminals of a phone, or `None` when none is open.
    pub fn traffic(&self, serial: &str) -> Option<SerialTraffic> {
        let phones = self
            .traffic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let phone = phones.get(serial)?;
        (phone.terminals.load(Ordering::Relaxed) > 0).then(|| SerialTraffic {
            received: phone.received.load(Ordering::Relaxed),
            sent: phone.sent.load(Ordering::Relaxed),
        })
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

        // Its bytes are counted while it is open.
        assert_eq!(service.traffic("192.168.1.20:5555"), None);
        let first = service.terminal(&target).unwrap();
        let second = service.terminal(&target).unwrap();
        first.received(5);
        second.sent(2);
        drop(first);
        let traffic = SerialTraffic { received: 5, sent: 2 };
        assert_eq!(service.traffic("192.168.1.20:5555"), Some(traffic));
        assert_eq!(service.traffic("R58M123ABC"), None);
        drop(second);
        assert_eq!(service.traffic("192.168.1.20:5555"), None);
        let mut shell = target;
        shell.program = "/bin/bash".into();
        assert!(service.terminal(&shell).is_none());

        service.set_settings(AndroidSettings {
            show_devices: true,
            adb_path: "wrong".to_owned(),
            ..AndroidSettings::default()
        });
        assert!(service.shell_target("R58M123ABC").is_err());
    }
}
