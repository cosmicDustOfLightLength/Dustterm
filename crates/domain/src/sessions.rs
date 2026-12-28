//! Terminal sessions: identity, target, owner and life cycle, without windows, PTY or SSH
//! resources.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::identity::{HostId, PaneId, SessionId, TabId};

pub use crate::files::ContainerRuntime;
pub mod lifecycle;
pub mod ssh_command;
pub use lifecycle::{SessionLifecycleEvent, SessionLifecycleTransitionError};
pub use ssh_command::SshInitialCommand;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TerminalSize {
    columns: u16,
    rows: u16,
    pixel_width: u16,
    pixel_height: u16,
}

impl TerminalSize {
    pub fn new(
        columns: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> Result<Self, TerminalSizeError> {
        if columns == 0 || rows == 0 {
            return Err(TerminalSizeError);
        }
        Ok(Self {
            columns,
            rows,
            pixel_width,
            pixel_height,
        })
    }

    pub const fn columns(self) -> u16 {
        self.columns
    }

    pub const fn rows(self) -> u16 {
        self.rows
    }

    pub const fn pixel_width(self) -> u16 {
        self.pixel_width
    }

    pub const fn pixel_height(self) -> u16 {
        self.pixel_height
    }
}

impl Default for TerminalSize {
    fn default() -> Self {
        Self {
            columns: 80,
            rows: 24,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalSizeError;

impl fmt::Display for TerminalSizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("terminal columns and rows must be non-zero")
    }
}

impl std::error::Error for TerminalSizeError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionOwner {
    Ui { tab_id: TabId, pane_id: PaneId },
    Service { name: String },
}

#[derive(Clone, Eq, PartialEq)]
pub struct LocalSessionTarget {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub working_directory: Option<PathBuf>,
    pub environment: BTreeMap<OsString, OsString>,
}

impl fmt::Debug for LocalSessionTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalSessionTarget")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("working_directory", &self.working_directory)
            .field("environment_entries", &self.environment.len())
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshSessionTarget {
    pub host_id: HostId,
    pub working_directory: Option<PathBuf>,
    pub command: Option<SshInitialCommand>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TelnetSessionTarget {
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SerialDataBits {
    Five,
    Six,
    Seven,
    #[default]
    Eight,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SerialStopBits {
    #[default]
    One,
    Two,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SerialParity {
    #[default]
    None,
    Even,
    Odd,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SerialFlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SerialLineEnding {
    #[default]
    Lf,
    Cr,
    CrLf,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SerialDisplayOptions {
    pub hex_view: bool,
    pub hex_send: bool,
    pub show_timestamps: bool,
    pub local_echo: bool,
    pub line_ending: SerialLineEnding,
    /// Leaves a line feed without a carriage return as it came. Otherwise it starts a new line,
    /// because many devices end lines with it alone.
    pub raw_line_feeds: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SerialLineControl {
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
    /// New speed of the open port.
    pub baud_rate: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialSessionTarget {
    pub device: PathBuf,
    pub baud_rate: u32,
    pub data_bits: SerialDataBits,
    pub stop_bits: SerialStopBits,
    pub parity: SerialParity,
    pub flow_control: SerialFlowControl,
}

impl SerialSessionTarget {
    pub fn new(device: PathBuf) -> Self {
        Self {
            device,
            baud_rate: 9600,
            data_bits: SerialDataBits::Eight,
            stop_bits: SerialStopBits::One,
            parity: SerialParity::None,
            flow_control: SerialFlowControl::None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerSessionTarget {
    pub host_id: Option<HostId>,
    pub runtime: ContainerRuntime,
    pub container_id: String,
    pub command: Vec<OsString>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionTarget {
    Local(LocalSessionTarget),
    Ssh(SshSessionTarget),
    Telnet(TelnetSessionTarget),
    Serial(SerialSessionTarget),
    Container(ContainerSessionTarget),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionExitStatus {
    pub code: Option<i32>,
    pub signal: Option<String>,
    pub success: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLifecycle {
    Starting,
    Running,
    Closing,
    Exited,
    Closed,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionInfo {
    pub session_id: SessionId,
    pub target: SessionTarget,
    pub owner: SessionOwner,
    pub size: TerminalSize,
    pub lifecycle: SessionLifecycle,
    pub exit_status: Option<SessionExitStatus>,
}
