//! Serial ports: list and transport.

#[path = "serial_line_feeds.rs"]
mod serial_line_feeds;

use std::{
    collections::{BTreeMap, BTreeSet},
    future::poll_fn,
    path::Path,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{SerialPortDescriptor, SerialPortRepository},
    sessions::{
        SerialDebugControl, SerialDebugRegistry, SerialDebugSnapshot, SerialTraffic,
        SessionOpenCleanupOwner, SessionTransport, SessionTransportControl, SessionTransportFactory,
        SessionTransportOpenError,
    },
};
use dustterm_domain::{
    identity::SessionId,
    sessions::{
        SerialDataBits, SerialDisplayOptions, SerialFlowControl, SerialLineControl,
        SerialLineEnding, SerialParity, SerialSessionTarget, SerialStopBits, SessionExitStatus,
        SessionTarget, TerminalSize,
    },
};
use tokio::{
    io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::{Mutex, mpsc, oneshot, watch},
    task::JoinHandle,
};
use tokio_serial::{
    DataBits, FlowControl, Parity, SerialPort, SerialPortBuilderExt, SerialStream, StopBits,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use serial_line_feeds::LineFeeds;

pub fn parse_hex_payload(input: &str) -> AppResult<Vec<u8>> {
    parse_hex_payload_bounded(input, usize::MAX)
}

fn parse_hex_payload_bounded(input: &str, limit: usize) -> AppResult<Vec<u8>> {
    let mut result = Vec::new();
    for token in input
        .as_bytes()
        .split(|byte| matches!(*byte, b' ' | b'\t' | b'\r' | b'\n' | b','))
    {
        if token.is_empty() {
            continue;
        }
        let digits = if token.starts_with(b"0x") || token.starts_with(b"0X") {
            &token[2..]
        } else {
            token
        };
        if digits.is_empty() || digits.len() % 2 != 0 {
            return Err(AppError::invalid("The hexadecimal input must contain complete bytes"));
        }
        for &[high, low] in digits.as_chunks::<2>().0 {
            let high =
                hex_digit(high).ok_or_else(|| AppError::invalid("The hexadecimal input contains invalid characters"))?;
            let low =
                hex_digit(low).ok_or_else(|| AppError::invalid("The hexadecimal input contains invalid characters"))?;
            if result.len() >= limit {
                return Err(AppError::invalid("The hexadecimal input exceeds the serial buffer capacity"));
            }
            result.push((high << 4) | low);
        }
    }
    Ok(result)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn format_hex_dump(bytes: &[u8], timestamp: Option<&str>) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut result = Vec::new();
    for chunk in bytes.chunks(16) {
        if let Some(timestamp) = timestamp {
            result.push(b'[');
            result.extend_from_slice(timestamp.as_bytes());
            result.extend_from_slice(b"] ");
        }
        for index in 0..16 {
            if index == 8 {
                result.push(b' ');
            }
            if let Some(byte) = chunk.get(index) {
                result.push(HEX[usize::from(byte >> 4)]);
                result.push(HEX[usize::from(byte & 0x0f)]);
                result.push(b' ');
            } else {
                result.extend_from_slice(b"   ");
            }
        }
        result.extend_from_slice(b" |");
        for byte in chunk {
            result.push(if (0x20..=0x7e).contains(byte) {
                *byte
            } else {
                b'.'
            });
        }
        result.extend_from_slice(b"|\r\n");
    }
    result
}

pub fn apply_line_ending(bytes: &[u8], ending: SerialLineEnding) -> Vec<u8> {
    normalize_line_endings(bytes, ending, &mut false)
}

pub fn prepend_line_timestamps(bytes: &[u8], at_line_start: &mut bool, timestamp: &str) -> Vec<u8> {
    let mut result = Vec::new();
    for &byte in bytes {
        if *at_line_start {
            result.push(b'[');
            result.extend_from_slice(timestamp.as_bytes());
            result.extend_from_slice(b"] ");
            *at_line_start = false;
        }
        result.push(byte);
        if byte == b'\n' {
            *at_line_start = true;
        }
    }
    result
}

fn normalize_line_endings(
    bytes: &[u8],
    ending: SerialLineEnding,
    previous_cr: &mut bool,
) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        if *previous_cr {
            *previous_cr = false;
            if byte == b'\n' {
                continue;
            }
        }
        if byte == b'\r' || byte == b'\n' {
            match ending {
                SerialLineEnding::Lf => result.push(b'\n'),
                SerialLineEnding::Cr => result.push(b'\r'),
                SerialLineEnding::CrLf => result.extend_from_slice(b"\r\n"),
            }
            *previous_cr = byte == b'\r';
        } else {
            result.push(byte);
        }
    }
    result
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SerialLineControlState {
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
    pub baud_rate: u32,
}

#[derive(Clone)]
pub struct SerialSessionControlHandle {
    id: Uuid,
    device: Arc<str>,
    commands: mpsc::Sender<SerialSendCommand>,
    line_commands: mpsc::Sender<SerialLineCommand>,
    display: watch::Sender<DisplayState>,
    alive: Arc<AtomicBool>,
    line_state: Arc<StdMutex<SerialLineControlState>>,
    traffic: Arc<TrafficCounters>,
    cancellation: CancellationToken,
    buffer_capacity: usize,
}

#[derive(Default)]
struct TrafficCounters {
    received: AtomicU64,
    sent: AtomicU64,
}

impl SerialSessionControlHandle {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn set_display_options(&self, options: SerialDisplayOptions) -> AppResult<()> {
        self.update_display(options, true)
    }

    pub fn reset_display_options(&self) -> AppResult<()> {
        self.update_display(SerialDisplayOptions::default(), false)
    }

    pub fn is_line_ending_normalization_enabled(&self) -> bool {
        self.display.borrow().normalize_lines
    }

    fn update_display(
        &self,
        options: SerialDisplayOptions,
        normalize_lines: bool,
    ) -> AppResult<()> {
        if !self.alive.load(Ordering::Acquire) || self.cancellation.is_cancelled() {
            return Err(AppError::conflict("The serial session is closed"));
        }
        if self.display.receiver_count() == 0 {
            return Err(AppError::conflict("The serial session is closed"));
        }
        self.display.send_modify(|state| {
            if state.options.hex_send != options.hex_send {
                state.hex_generation = state.hex_generation.wrapping_add(1);
            }
            if state.normalize_lines != normalize_lines
                || state.options.line_ending != options.line_ending
            {
                state.line_generation = state.line_generation.wrapping_add(1);
            }
            state.options = options;
            state.normalize_lines = normalize_lines;
        });
        Ok(())
    }

    pub fn display_options(&self) -> SerialDisplayOptions {
        self.display.borrow().options.clone()
    }

    pub async fn set_line_control(
        &self,
        control: SerialLineControl,
    ) -> AppResult<SerialLineControlState> {
        if self.cancellation.is_cancelled() {
            return Err(AppError::conflict("The serial session is closed"));
        }
        let (reply, response) = oneshot::channel();
        let request_cancel = CancellationToken::new();
        let _cancel_on_drop = request_cancel.clone().drop_guard();
        let command = SerialLineCommand {
            control,
            reply,
            request_cancel,
        };
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Err(AppError::conflict("The serial session is closed")),
            result = self.line_commands.send(command) => {
                result.map_err(|_| AppError::conflict("The serial session is closed"))?;
            }
        }
        response
            .await
            .map_err(|_| AppError::conflict("The serial session is closed"))?
    }

    pub async fn send_hex(&self, input: &str) -> AppResult<usize> {
        if self.cancellation.is_cancelled() {
            return Err(AppError::conflict("The serial session is closed"));
        }
        let permit = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Err(AppError::conflict("The serial session is closed")),
            result = self.commands.reserve() => {
                result.map_err(|_| AppError::conflict("The serial session is closed"))?
            }
        };
        let bytes = parse_hex_payload_bounded(input, self.buffer_capacity)?;
        let (reply, response) = oneshot::channel();
        let request_cancel = CancellationToken::new();
        let _cancel_on_drop = request_cancel.clone().drop_guard();
        permit.send(SerialSendCommand {
            bytes,
            reply,
            request_cancel,
        });
        response
            .await
            .map_err(|_| AppError::conflict("The serial session is closed"))?
    }
}

#[derive(Clone, Default)]
pub struct SerialControlRegistry {
    entries: Arc<StdMutex<BTreeMap<Uuid, SerialSessionControlHandle>>>,
    bindings: Arc<StdMutex<BTreeMap<SessionId, (u64, Uuid)>>>,
    lost_speeds: Arc<StdMutex<BTreeMap<String, ChangedSpeed>>>,
    /// Ports that could not be opened although they are in the system: another program has them.
    refused: Arc<StdMutex<BTreeSet<String>>>,
}

/// A speed changed in the terminal, kept for reconnecting after the device was unplugged.
#[derive(Clone, Copy)]
struct ChangedSpeed {
    configured: u32,
    current: u32,
}

impl SerialControlRegistry {
    fn remember_refusal(&self, device: &str, refused: bool) {
        let mut ports = self
            .refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let device = plain_port_name(device);
        if refused {
            ports.insert(device);
        } else {
            ports.remove(&device);
        }
    }

    /// Which of the present ports refused last time. An unplugged one is forgotten.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn refused_ports(&self, present: &BTreeSet<String>) -> BTreeSet<String> {
        let mut ports = self
            .refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ports.retain(|port| present.contains(port));
        ports.clone()
    }

    fn speed_after_reconnect(&self, device: &str, configured: u32) -> u32 {
        self.lost_speeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(device)
            .filter(|speed| speed.configured == configured)
            .map_or(configured, |speed| speed.current)
    }

    fn remember_lost_speed(&self, device: String, speed: Option<ChangedSpeed>) {
        let mut speeds = self
            .lost_speeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match speed {
            Some(speed) if speed.current != speed.configured => speeds.insert(device, speed),
            _ => speeds.remove(&device),
        };
    }

    pub fn sessions(&self) -> Vec<SerialSessionControlHandle> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn get(&self, id: Uuid) -> Option<SerialSessionControlHandle> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .cloned()
    }

    fn bind(&self, session_id: &SessionId, generation: u64, id: Uuid) {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.get(&id).is_some_and(|handle| {
            handle.alive.load(Ordering::Acquire) && !handle.cancellation.is_cancelled()
        }) {
            self.bindings
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(session_id.clone(), (generation, id));
        }
    }

    fn register(
        &self,
        device: String,
        baud_rate: u32,
        buffer_capacity: usize,
        cancellation: CancellationToken,
    ) -> (
        SerialRegistration,
        mpsc::Receiver<SerialSendCommand>,
        mpsc::Receiver<SerialLineCommand>,
        watch::Receiver<DisplayState>,
    ) {
        let id = Uuid::new_v4();
        let alive = Arc::new(AtomicBool::new(true));
        let line_state = Arc::new(StdMutex::new(SerialLineControlState {
            baud_rate,
            ..SerialLineControlState::default()
        }));
        let traffic = Arc::new(TrafficCounters::default());
        let (commands, receiver) = mpsc::channel(16);
        let (line_commands, line_receiver) = mpsc::channel(16);
        let (display, display_receiver) = watch::channel(DisplayState::default());
        let handle = SerialSessionControlHandle {
            id,
            device: Arc::from(device),
            commands,
            line_commands,
            display,
            alive: Arc::clone(&alive),
            line_state: Arc::clone(&line_state),
            traffic: Arc::clone(&traffic),
            cancellation,
            buffer_capacity,
        };
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, handle);
        (
            SerialRegistration {
                registry: self.clone(),
                id,
                alive,
                line_state,
                traffic,
            },
            receiver,
            line_receiver,
            display_receiver,
        )
    }
}

struct SerialRegistration {
    registry: SerialControlRegistry,
    id: Uuid,
    alive: Arc<AtomicBool>,
    line_state: Arc<StdMutex<SerialLineControlState>>,
    traffic: Arc<TrafficCounters>,
}

impl Drop for SerialRegistration {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.registry
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.id);
        self.registry
            .bindings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|_, (_, bound_id)| *bound_id != self.id);
    }
}

impl SerialDebugRegistry for SerialControlRegistry {
    fn for_session(
        &self,
        session_id: &SessionId,
        session_generation: u64,
    ) -> Option<Arc<dyn SerialDebugControl>> {
        let (generation, id) = *self
            .bindings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)?;
        if generation != session_generation {
            return None;
        }
        let handle = self.get(id)?;
        (handle.alive.load(Ordering::Acquire) && !handle.cancellation.is_cancelled())
            .then(|| Arc::new(handle) as Arc<dyn SerialDebugControl>)
    }

    fn traffic(&self, device: &str) -> Option<SerialTraffic> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let handle = entries.values().find(|handle| &*handle.device == device)?;
        Some(SerialTraffic {
            received: handle.traffic.received.load(Ordering::Relaxed),
            sent: handle.traffic.sent.load(Ordering::Relaxed),
        })
    }
}

#[async_trait]
impl SerialDebugControl for SerialSessionControlHandle {
    fn snapshot(&self) -> AppResult<SerialDebugSnapshot> {
        if !self.alive.load(Ordering::Acquire) || self.cancellation.is_cancelled() {
            return Err(AppError::conflict("The serial session is closed"));
        }
        let lines = *self
            .line_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(SerialDebugSnapshot {
            display: self.display_options(),
            dtr: lines.dtr,
            rts: lines.rts,
            baud_rate: lines.baud_rate,
        })
    }

    fn update_display(&self, options: SerialDisplayOptions) -> AppResult<()> {
        self.set_display_options(options)
    }

    async fn send_hex(&self, text: &str) -> AppResult<usize> {
        SerialSessionControlHandle::send_hex(self, text).await
    }

    async fn set_line_control(&self, control: SerialLineControl) -> AppResult<SerialDebugSnapshot> {
        SerialSessionControlHandle::set_line_control(self, control).await?;
        self.snapshot()
    }
}

#[derive(Clone, Default)]
struct DisplayState {
    options: SerialDisplayOptions,
    normalize_lines: bool,
    hex_generation: u64,
    line_generation: u64,
}

struct SerialLineCommand {
    control: SerialLineControl,
    reply: oneshot::Sender<AppResult<SerialLineControlState>>,
    request_cancel: CancellationToken,
}

struct SerialSendCommand {
    bytes: Vec<u8>,
    reply: oneshot::Sender<AppResult<usize>>,
    request_cancel: CancellationToken,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SerialRuntimeConfig {
    pub channel_buffer_bytes: usize,
}

impl Default for SerialRuntimeConfig {
    fn default() -> Self {
        Self {
            channel_buffer_bytes: 256 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SerialSettings {
    baud_rate: u32,
    data_bits: DataBits,
    stop_bits: StopBits,
    parity: Parity,
    flow_control: FlowControl,
}

impl SerialSettings {
    fn from_target(target: &SerialSessionTarget) -> AppResult<Self> {
        validate_baud_rate(target.baud_rate)?;
        Ok(Self {
            baud_rate: target.baud_rate,
            data_bits: match target.data_bits {
                SerialDataBits::Five => DataBits::Five,
                SerialDataBits::Six => DataBits::Six,
                SerialDataBits::Seven => DataBits::Seven,
                SerialDataBits::Eight => DataBits::Eight,
            },
            stop_bits: match target.stop_bits {
                SerialStopBits::One => StopBits::One,
                SerialStopBits::Two => StopBits::Two,
            },
            parity: match target.parity {
                SerialParity::None => Parity::None,
                SerialParity::Even => Parity::Even,
                SerialParity::Odd => Parity::Odd,
            },
            flow_control: match target.flow_control {
                SerialFlowControl::None => FlowControl::None,
                SerialFlowControl::Software => FlowControl::Software,
                SerialFlowControl::Hardware => FlowControl::Hardware,
            },
        })
    }
}

fn validate_baud_rate(baud_rate: u32) -> AppResult<()> {
    if !(300..=4_000_000).contains(&baud_rate) {
        return Err(AppError::invalid("The serial baud rate must be between 300 and 4000000"));
    }
    Ok(())
}

pub struct SerialSessionTransportFactory {
    config: SerialRuntimeConfig,
    registry: SerialControlRegistry,
}

impl SerialSessionTransportFactory {
    pub fn new(config: SerialRuntimeConfig) -> AppResult<Self> {
        if config.channel_buffer_bytes == 0 {
            return Err(AppError::invalid("The serial channel buffer capacity must be greater than zero"));
        }
        Ok(Self {
            config,
            registry: SerialControlRegistry::default(),
        })
    }

    pub fn registry(&self) -> SerialControlRegistry {
        self.registry.clone()
    }

    pub fn with_registry(
        config: SerialRuntimeConfig,
        registry: SerialControlRegistry,
    ) -> AppResult<Self> {
        let mut factory = Self::new(config)?;
        factory.registry = registry;
        Ok(factory)
    }
}

#[async_trait]
impl SessionTransportFactory for SerialSessionTransportFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        _size: TerminalSize,
        cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let SessionTarget::Serial(target) = target else {
            return Err(AppError::invalid("The serial transport received a non-serial target").into());
        };
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Opening the serial port was cancelled").into());
        }
        let device = serial_device_name(&target.device)?;
        let registry_device = device.clone();
        let configured_speed = target.baud_rate;
        let mut settings = SerialSettings::from_target(target)?;
        settings.baud_rate = self.registry.speed_after_reconnect(&device, configured_speed);
        let mut open = tokio::task::spawn_blocking(move || {
            tokio_serial::new(device, settings.baud_rate)
                .data_bits(settings.data_bits)
                .stop_bits(settings.stop_bits)
                .parity(settings.parity)
                .flow_control(settings.flow_control)
                .timeout(Duration::from_millis(100))
                .open_native_async()
        });
        let stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let cleanup = SerialOpenCleanupOwner::new(open);
                return Err(SessionTransportOpenError::with_cleanup(
                    AppError::cancelled("Opening the serial port was cancelled"),
                    Arc::new(cleanup),
                ));
            }
            result = &mut open => {
                let result = result
                    .map_err(|error| AppError::infrastructure_with_source("The serial open task ended unexpectedly", error))?;
                // The same answer comes for a port that is gone; the listing tells them apart.
                let refused = result
                    .as_ref()
                    .is_err_and(|error| error.kind == tokio_serial::ErrorKind::NoDevice);
                self.registry.remember_refusal(&registry_device, refused);
                result
                    .map_err(|error| AppError::infrastructure_with_source("Could not open the serial device", error))?
            }
        };
        if cancel.is_cancelled() {
            drop(stream);
            return Err(AppError::cancelled("Opening the serial port was cancelled").into());
        }
        Ok(make_serial_transport(
            stream,
            self.config.channel_buffer_bytes,
            registry_device,
            settings.baud_rate,
            configured_speed,
            self.registry.clone(),
        ))
    }
}

pub(crate) struct SerialOpenCleanupOwner {
    state: Mutex<SerialOpenCleanupState>,
}

struct SerialOpenCleanupState {
    task: Option<JoinHandle<tokio_serial::Result<SerialStream>>>,
    finished: bool,
}

impl SerialOpenCleanupOwner {
    pub(crate) fn new(task: JoinHandle<tokio_serial::Result<SerialStream>>) -> Self {
        Self {
            state: Mutex::new(SerialOpenCleanupState {
                task: Some(task),
                finished: false,
            }),
        }
    }
}

#[async_trait]
impl SessionOpenCleanupOwner for SerialOpenCleanupOwner {
    async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        let mut state = tokio::time::timeout_at(deadline, self.state.lock())
            .await
            .map_err(|_| AppError::timeout("Serial cancel-open resource cleanup lock"))?;
        if state.finished {
            return Ok(());
        }
        let Some(task) = state.task.as_mut() else {
            return Err(AppError::infrastructure("Serial cancel-open has no resource cleanup task"));
        };
        let joined = tokio::time::timeout_at(deadline, task)
            .await
            .map_err(|_| AppError::timeout("Serial cancel-open waits for the device release"))?;
        state.task.take();
        state.finished = true;
        match joined {
            Ok(Ok(stream)) => drop(stream),
            Ok(Err(_)) => {}
            Err(error) => {
                return Err(AppError::infrastructure_with_source(
                    "The serial cancel-open task ended unexpectedly",
                    error,
                ));
            }
        }
        Ok(())
    }
}

fn serial_device_name(device: &Path) -> AppResult<String> {
    let value = device
        .to_str()
        .ok_or(AppError::invalid("The serial device path must be valid text"))?;
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(AppError::invalid("The serial device path cannot be empty or contain control characters"));
    }
    Ok(value.to_owned())
}

pub(crate) trait SerialDevice: AsyncRead + AsyncWrite + Unpin + Send + 'static {
    fn write_dtr(&mut self, level: bool) -> AppResult<()>;
    fn write_rts(&mut self, level: bool) -> AppResult<()>;
    fn write_baud_rate(&mut self, baud_rate: u32) -> AppResult<()>;
    fn read_eof_is_disconnect(&self) -> bool {
        true
    }
}

impl SerialDevice for SerialStream {
    fn write_dtr(&mut self, level: bool) -> AppResult<()> {
        self.write_data_terminal_ready(level)
            .map_err(|error| AppError::infrastructure_with_source("Setting the serial DTR failed", error))
    }

    fn write_rts(&mut self, level: bool) -> AppResult<()> {
        self.write_request_to_send(level)
            .map_err(|error| AppError::infrastructure_with_source("Setting the serial RTS failed", error))
    }

    fn write_baud_rate(&mut self, baud_rate: u32) -> AppResult<()> {
        self.set_baud_rate(baud_rate)
            .map_err(|error| AppError::infrastructure_with_source("Setting the serial speed failed", error))
    }
}

pub(crate) fn make_serial_transport<D: SerialDevice>(
    serial: D,
    channel_buffer_bytes: usize,
    device: String,
    baud_rate: u32,
    configured_speed: u32,
    registry: SerialControlRegistry,
) -> SessionTransport {
    let (terminal, bridge) = io::duplex(channel_buffer_bytes);
    let (reader, writer) = io::split(terminal);
    let cancellation = CancellationToken::new();
    let task_cancellation = cancellation.clone();
    let (registration, commands, line_commands, display) =
        registry.register(device.clone(), baud_rate, channel_buffer_bytes, cancellation.clone());
    let id = registration.id;
    let line_state = Arc::clone(&registration.line_state);
    let final_state = Arc::clone(&line_state);
    let traffic = Arc::clone(&registration.traffic);
    let ended = cancellation.clone();
    let task = tokio::spawn(async move {
        let registration = registration;
        let result = run_serial_actor(
            serial,
            bridge,
            channel_buffer_bytes,
            task_cancellation,
            SerialActorInputs {
                commands,
                line_commands,
                display,
                shared_line_state: line_state,
                traffic,
            },
        )
        .await;
        // Closing the terminal ends the change; losing the device does not.
        let speed = (!ended.is_cancelled()).then(|| ChangedSpeed {
            configured: configured_speed,
            current: final_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .baud_rate,
        });
        registration.registry.remember_lost_speed(device, speed);
        result
    });
    let control = SerialSessionTransportControl {
        registry,
        id,
        cancellation,
        state: Mutex::new(SerialControlState {
            task: Some(task),
            finished: None,
        }),
    };
    SessionTransport::new(reader, writer, control)
}

struct PendingSerialSend {
    bytes: Vec<u8>,
    offset: usize,
    echo: Option<SerialDisplayOptions>,
    reply: Option<oneshot::Sender<AppResult<usize>>>,
    request_cancel: Option<CancellationToken>,
}

#[derive(Default)]
struct HexInputState {
    line: Vec<u8>,
    overflow: bool,
    previous_cr: bool,
}

enum SerialIoEvent {
    Read(io::Result<usize>),
    Write(io::Result<usize>),
    Shutdown(io::Result<()>),
    SendCancelled,
}

async fn serial_io_event<D: SerialDevice>(
    serial: &mut D,
    read_buffer: &mut [u8],
    can_read: bool,
    write_bytes: Option<&[u8]>,
    write_cancel: Option<&CancellationToken>,
    needs_shutdown: bool,
) -> SerialIoEvent {
    poll_fn(|cx| {
        if write_cancel.is_some_and(CancellationToken::is_cancelled) {
            return Poll::Ready(SerialIoEvent::SendCancelled);
        }
        if let Some(bytes) = write_bytes
            && let Poll::Ready(result) = Pin::new(&mut *serial).poll_write(cx, bytes)
        {
            return Poll::Ready(SerialIoEvent::Write(result));
        }
        if needs_shutdown && let Poll::Ready(result) = Pin::new(&mut *serial).poll_shutdown(cx) {
            return Poll::Ready(SerialIoEvent::Shutdown(result));
        }
        if can_read {
            let mut buffer = ReadBuf::new(read_buffer);
            if let Poll::Ready(result) = Pin::new(&mut *serial).poll_read(cx, &mut buffer) {
                return Poll::Ready(SerialIoEvent::Read(result.map(|()| buffer.filled().len())));
            }
        }
        Poll::Pending
    })
    .await
}

struct SerialActorInputs {
    commands: mpsc::Receiver<SerialSendCommand>,
    line_commands: mpsc::Receiver<SerialLineCommand>,
    display: watch::Receiver<DisplayState>,
    shared_line_state: Arc<StdMutex<SerialLineControlState>>,
    traffic: Arc<TrafficCounters>,
}

async fn run_serial_actor<D: SerialDevice>(
    mut serial: D,
    bridge: io::DuplexStream,
    buffer_capacity: usize,
    cancellation: CancellationToken,
    inputs: SerialActorInputs,
) -> AppResult<SessionExitStatus> {
    let SerialActorInputs {
        mut commands,
        mut line_commands,
        mut display,
        shared_line_state,
        traffic,
    } = inputs;
    let (mut terminal_reader, mut terminal_writer) = io::split(bridge);
    let mut terminal_buffer = vec![0; buffer_capacity.min(8192)];
    let mut serial_buffer = vec![0; buffer_capacity.min(8192)];
    let mut output = Vec::new();
    let mut output_offset = 0;
    let mut pending: Option<PendingSerialSend> = None;
    let mut staged_input: Option<Vec<u8>> = None;
    let mut staged_command: Option<SerialSendCommand> = None;
    let mut line_state = *shared_line_state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut hex_input = HexInputState::default();
    let mut previous_cr = false;
    let mut input_closed = false;
    let mut serial_write_shutdown = false;
    let mut device_read_closed = false;
    let mut at_line_start = true;
    let mut line_feeds = LineFeeds::default();
    let mut active_display = display.borrow_and_update().clone();

    loop {
        if cancellation.is_cancelled() {
            fail_pending(&mut pending, &AppError::conflict("The serial session is closed"));
            return Ok(serial_exit("serial session closed"));
        }
        if device_read_closed && serial_write_shutdown && output_offset == output.len() {
            return Ok(serial_exit("serial device disconnected"));
        }
        if pending.as_ref().is_some_and(|send| {
            send.offset == 0 && send.reply.as_ref().is_some_and(|reply| reply.is_closed())
        }) {
            pending = None;
        }
        if staged_command
            .as_ref()
            .is_some_and(|command| command.reply.is_closed())
        {
            staged_command = None;
        }
        refresh_serial_display(
            &mut display,
            &mut active_display,
            &mut hex_input,
            &mut previous_cr,
            &mut output,
            &mut at_line_start,
        );
        let output_ready = output_offset == output.len();
        let can_stage_input = pending.is_none()
            && (output_ready
                || (!active_display.options.hex_send && !active_display.options.local_echo));
        if can_stage_input && staged_input.is_some() {
            if let Some(bytes) = staged_input.take() {
                let send = if active_display.options.hex_send {
                    let (bytes, invalid) =
                        collect_hex_input(&bytes, &mut hex_input, buffer_capacity);
                    if invalid {
                        output.extend_from_slice(
                            "\r\n[The hexadecimal input is invalid or exceeds the buffer]\r\n".as_bytes(),
                        );
                        at_line_start = true;
                    }
                    bytes
                } else if active_display.normalize_lines {
                    normalize_line_endings(
                        &bytes,
                        active_display.options.line_ending,
                        &mut previous_cr,
                    )
                } else {
                    bytes
                };
                if !send.is_empty() {
                    pending = Some(PendingSerialSend {
                        bytes: send,
                        offset: 0,
                        echo: active_display
                            .options
                            .local_echo
                            .then(|| active_display.options.clone()),
                        reply: None,
                        request_cancel: None,
                    });
                }
            }
            continue;
        }
        let can_stage_command =
            pending.is_none() && (output_ready || !active_display.options.local_echo);
        if can_stage_command && staged_command.is_some() {
            if let Some(SerialSendCommand {
                bytes,
                reply,
                request_cancel,
            }) = staged_command.take()
                && !reply.is_closed()
            {
                if input_closed {
                    let _ = reply.send(Err(AppError::conflict("The serial write direction is closed")));
                } else if bytes.is_empty() {
                    let _ = reply.send(Ok(0));
                } else {
                    pending = Some(PendingSerialSend {
                        bytes,
                        offset: 0,
                        echo: active_display
                            .options
                            .local_echo
                            .then(|| active_display.options.clone()),
                        reply: Some(reply),
                        request_cancel: Some(request_cancel),
                    });
                }
            }
            continue;
        }
        let can_read_input = !input_closed && staged_input.is_none() && can_stage_input;
        let can_receive_command = staged_command.is_none() && can_stage_command;
        tokio::select! {
            _ = cancellation.cancelled() => {
                fail_pending(&mut pending, &AppError::conflict("The serial session is closed"));
                return Ok(serial_exit("serial session closed"));
            },
            changed = display.changed() => {
                if changed.is_ok() {
                    apply_serial_display(
                        display.borrow_and_update().clone(),
                        &mut active_display,
                        &mut hex_input,
                        &mut previous_cr,
                        &mut output,
                        &mut at_line_start,
                    );
                }
            }
            event = serial_io_event(
                &mut serial,
                &mut serial_buffer,
                output_ready && !device_read_closed,
                pending.as_ref().map(|send| &send.bytes[send.offset..]),
                pending.as_ref().filter(|send| send.offset == 0).and_then(|send| send.request_cancel.as_ref()),
                input_closed && !serial_write_shutdown && pending.is_none(),
            ) => {
                refresh_serial_display(
                    &mut display, &mut active_display, &mut hex_input,
                    &mut previous_cr, &mut output, &mut at_line_start,
                );
                match event {
                    SerialIoEvent::Read(Ok(0)) if serial.read_eof_is_disconnect() => {
                        fail_pending(&mut pending, &AppError::infrastructure("The serial device was disconnected"));
                        return Ok(serial_exit("serial device disconnected"));
                    }
                    SerialIoEvent::Read(Ok(0)) => {
                        device_read_closed = true;
                    }
                    SerialIoEvent::Read(Ok(count)) => {
                        traffic.received.fetch_add(count as u64, Ordering::Relaxed);
                        append_serial_output(
                            &mut output,
                            &serial_buffer[..count],
                            &active_display.options,
                            &mut at_line_start,
                            &mut line_feeds,
                        );
                    }
                    SerialIoEvent::Read(Err(error)) => {
                        let error = AppError::infrastructure_with_source("Reading from the serial session failed", error);
                        fail_pending(&mut pending, &error);
                        return Err(error);
                    }
                    SerialIoEvent::Write(Ok(0)) => {
                        let error = AppError::infrastructure_with_source(
                            "Writing to the serial session failed",
                            io::Error::new(io::ErrorKind::WriteZero, "serial write returned zero"),
                        );
                        fail_pending(&mut pending, &error);
                        return Err(error);
                    }
                    SerialIoEvent::Write(Ok(count)) => {
                        traffic.sent.fetch_add(count as u64, Ordering::Relaxed);
                        if let Some(send) = pending.as_mut() {
                            send.offset += count;
                            if send.offset == send.bytes.len()
                                && let Some(mut send) = pending.take()
                            {
                                if let Some(options) = &send.echo {
                                    append_serial_output(&mut output, &send.bytes, options, &mut at_line_start, &mut line_feeds);
                                }
                                if let Some(reply) = send.reply.take() {
                                    let _ = reply.send(Ok(send.bytes.len()));
                                }
                            }
                        }
                    }
                    SerialIoEvent::SendCancelled => pending = None,
                    SerialIoEvent::Shutdown(Ok(())) => serial_write_shutdown = true,
                    SerialIoEvent::Shutdown(Err(error)) => {
                        return Err(AppError::infrastructure_with_source("Closing the serial write direction failed", error));
                    }
                    SerialIoEvent::Write(Err(error)) => {
                        let error = AppError::infrastructure_with_source("Writing to the serial session failed", error);
                        fail_pending(&mut pending, &error);
                        return Err(error);
                    }
                }
            }
            _ = async {
                if let Some(token) = pending.as_ref().and_then(|send| send.request_cancel.as_ref()) {
                    token.cancelled().await;
                }
            }, if pending.as_ref().is_some_and(|send| send.offset == 0 && send.request_cancel.is_some()) => {
                pending = None;
            }
            result = terminal_writer.write(&output[output_offset..]), if output_offset < output.len() => {
                let count = match result {
                    Ok(count) => count,
                    Err(error) => {
                        let error = AppError::infrastructure_with_source("The serial terminal output failed", error);
                        fail_pending(&mut pending, &error);
                        return Err(error);
                    }
                };
                if count == 0 {
                    let error = AppError::infrastructure("The serial terminal output is closed");
                    fail_pending(&mut pending, &error);
                    return Err(error);
                }
                output_offset += count;
                if output_offset == output.len() {
                    output.clear();
                    output_offset = 0;
                }
            }
            result = terminal_reader.read(&mut terminal_buffer), if can_read_input => {
                refresh_serial_display(
                    &mut display, &mut active_display, &mut hex_input,
                    &mut previous_cr, &mut output, &mut at_line_start,
                );
                let count = result.map_err(|error| AppError::infrastructure_with_source("The serial terminal input failed", error))?;
                if count == 0 {
                    if !hex_input.line.is_empty() || hex_input.overflow {
                        output.extend_from_slice("\r\n[Uncommitted hexadecimal input was cancelled]\r\n".as_bytes());
                        at_line_start = true;
                        hex_input = HexInputState::default();
                    }
                    input_closed = true;
                    continue;
                }
                staged_input = Some(terminal_buffer[..count].to_vec());
            }
            command = commands.recv(), if can_receive_command => {
                refresh_serial_display(
                    &mut display, &mut active_display, &mut hex_input,
                    &mut previous_cr, &mut output, &mut at_line_start,
                );
                match command {
                    Some(command) => staged_command = Some(command),
                    None => return Ok(serial_exit("serial send channel closed")),
                }
            }
            command = line_commands.recv() => {
                match command {
                    Some(SerialLineCommand { control, reply, request_cancel }) => {
                        if reply.is_closed() {
                            continue;
                        }
                        let worker_cancellation = cancellation.clone();
                        let worker = tokio::task::spawn_blocking(move || {
                            let mut state = line_state;
                            let result = if request_cancel.is_cancelled() || worker_cancellation.is_cancelled() {
                                Err(AppError::cancelled("The serial line control was cancelled"))
                            } else {
                                apply_serial_line_control(&mut serial, &mut state, control)
                            };
                            (serial, state, result)
                        });
                        match worker.await {
                            Ok((device, state, result)) => {
                                serial = device;
                                line_state = state;
                                *shared_line_state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
                                let _ = reply.send(result);
                            }
                            Err(error) => {
                                let error = AppError::infrastructure_with_source("The serial line control task ended unexpectedly", error);
                                let _ = reply.send(Err(error.clone()));
                                return Err(error);
                            }
                        }
                    }
                    None => return Ok(serial_exit("serial control channel closed")),
                }
            }
        }
    }
}

fn refresh_serial_display(
    display: &mut watch::Receiver<DisplayState>,
    active: &mut DisplayState,
    hex_input: &mut HexInputState,
    previous_cr: &mut bool,
    output: &mut Vec<u8>,
    at_line_start: &mut bool,
) {
    if matches!(display.has_changed(), Ok(true)) {
        apply_serial_display(
            display.borrow_and_update().clone(),
            active,
            hex_input,
            previous_cr,
            output,
            at_line_start,
        );
    }
}

fn apply_serial_display(
    next: DisplayState,
    active: &mut DisplayState,
    hex_input: &mut HexInputState,
    previous_cr: &mut bool,
    output: &mut Vec<u8>,
    at_line_start: &mut bool,
) {
    if active.hex_generation != next.hex_generation {
        *previous_cr = false;
        if !hex_input.line.is_empty() || hex_input.overflow {
            output.extend_from_slice("\r\n[Uncommitted hexadecimal input was cancelled]\r\n".as_bytes());
            *at_line_start = true;
        }
        *hex_input = HexInputState::default();
    }
    if active.line_generation != next.line_generation {
        *previous_cr = false;
    }
    *active = next;
}

fn apply_serial_line_control<D: SerialDevice>(
    serial: &mut D,
    state: &mut SerialLineControlState,
    control: SerialLineControl,
) -> AppResult<SerialLineControlState> {
    if let Some(level) = control.dtr {
        serial.write_dtr(level)?;
        state.dtr = Some(level);
    }
    if let Some(level) = control.rts {
        serial.write_rts(level)?;
        state.rts = Some(level);
    }
    if let Some(baud_rate) = control.baud_rate {
        validate_baud_rate(baud_rate)?;
        serial.write_baud_rate(baud_rate)?;
        state.baud_rate = baud_rate;
    }
    Ok(*state)
}

fn collect_hex_input(bytes: &[u8], state: &mut HexInputState, limit: usize) -> (Vec<u8>, bool) {
    let mut output = Vec::new();
    let mut invalid = false;
    for &byte in bytes {
        if state.previous_cr {
            state.previous_cr = false;
            if byte == b'\n' {
                continue;
            }
        }
        match byte {
            b'\r' | b'\n' => {
                if state.overflow {
                    invalid = true;
                } else {
                    match std::str::from_utf8(&state.line)
                        .ok()
                        .and_then(|line| parse_hex_payload(line).ok())
                    {
                        Some(bytes) => output.extend_from_slice(&bytes),
                        None => invalid = true,
                    }
                }
                state.line.clear();
                state.overflow = false;
                state.previous_cr = byte == b'\r';
            }
            8 | 127 if !state.overflow => {
                state.line.pop();
            }
            _ if state.overflow => {}
            _ if state.line.len() >= limit => state.overflow = true,
            _ => state.line.push(byte),
        }
    }
    (output, invalid)
}

fn append_serial_output(
    output: &mut Vec<u8>,
    bytes: &[u8],
    options: &SerialDisplayOptions,
    at_line_start: &mut bool,
    line_feeds: &mut LineFeeds,
) {
    if bytes.is_empty() {
        return;
    }
    let completed;
    let bytes = if options.raw_line_feeds || options.hex_view {
        bytes
    } else {
        completed = line_feeds.complete(bytes);
        &completed
    };
    let timestamp = options.show_timestamps.then(current_timestamp);
    if options.hex_view {
        output.extend_from_slice(&format_hex_dump(bytes, timestamp.as_deref()));
        *at_line_start = true;
    } else if let Some(timestamp) = timestamp {
        output.extend_from_slice(&prepend_line_timestamps(bytes, at_line_start, &timestamp));
    } else {
        output.extend_from_slice(bytes);
        *at_line_start = bytes.last() == Some(&b'\n');
    }
}

fn current_timestamp() -> String {
    let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
    now.format("%H:%M:%S%.3f").to_string()
}

fn serial_exit(reason: &str) -> SessionExitStatus {
    SessionExitStatus {
        code: None,
        signal: Some(reason.to_owned()),
        success: true,
    }
}

fn fail_pending(pending: &mut Option<PendingSerialSend>, error: &AppError) {
    if let Some(mut send) = pending.take()
        && let Some(reply) = send.reply.take()
    {
        let result = if send.offset == 0 {
            error.clone()
        } else {
            AppError::outcome_unknown("The serial data was partly sent; check the device state first")
        };
        let _ = reply.send(Err(result));
    }
}

struct SerialSessionTransportControl {
    registry: SerialControlRegistry,
    id: Uuid,
    cancellation: CancellationToken,
    state: Mutex<SerialControlState>,
}

impl Drop for SerialSessionTransportControl {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

struct SerialControlState {
    task: Option<JoinHandle<AppResult<SessionExitStatus>>>,
    finished: Option<AppResult<SessionExitStatus>>,
}

#[async_trait]
impl SessionTransportControl for SerialSessionTransportControl {
    fn bind_session(&self, session_id: &SessionId, session_generation: u64) {
        self.registry.bind(session_id, session_generation, self.id);
    }

    async fn resize(&self, _size: TerminalSize) -> AppResult<()> {
        if self.cancellation.is_cancelled() {
            return Err(AppError::conflict("The serial session is closed"));
        }
        Ok(())
    }

    async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.cancellation.cancel();
        let Err(error) = self.finish_until(Some(deadline)).await else {
            return Ok(());
        };
        let mut state = tokio::time::timeout_at(deadline, self.state.lock())
            .await
            .map_err(|_| AppError::timeout("Serial shutdown waits for the state lock"))?;
        if state.finished.is_none() {
            return Err(error);
        }
        // Windows reports an unplugged device as a read error. The port is released all the
        // same, so the old error must not stop a new connection.
        state.finished = Some(Ok(serial_exit("serial session closed")));
        Ok(())
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        self.finish().await
    }
}

impl SerialSessionTransportControl {
    async fn finish(&self) -> AppResult<SessionExitStatus> {
        self.finish_until(None).await
    }

    async fn finish_until(
        &self,
        deadline: Option<tokio::time::Instant>,
    ) -> AppResult<SessionExitStatus> {
        let mut state = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, self.state.lock())
                .await
                .map_err(|_| AppError::timeout("Serial shutdown waits for the state lock"))?,
            None => self.state.lock().await,
        };
        if let Some(result) = &state.finished {
            return result.clone();
        }
        let Some(task) = state.task.as_mut() else {
            let result = Err(AppError::infrastructure("The serial session has no final state"));
            state.finished = Some(result.clone());
            return result;
        };
        let joined = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, task)
                .await
                .map_err(|_| AppError::timeout("Serial device handle release"))?,
            None => task.await,
        };
        state.task.take();
        let result = match joined {
            Ok(result) => result,
            Err(error) => Err(AppError::infrastructure_with_source(
                "The serial session task ended unexpectedly",
                error,
            )),
        };
        state.finished = Some(result.clone());
        result
    }
}

/// Windows ignores the case and also takes the long form `\\.\COM16`.
fn plain_port_name(name: &str) -> String {
    name.trim_start_matches(r"\\.\").to_uppercase()
}

/// Looks into the open files of other processes; the ports themselves are not touched. Processes
/// of other users stay hidden.
#[cfg(target_os = "linux")]
fn ports_open_elsewhere(names: &[String]) -> BTreeSet<String> {
    let wanted: BTreeMap<_, _> = names
        .iter()
        .map(|name| {
            let path = std::fs::canonicalize(name).unwrap_or_else(|_| name.into());
            (path, plain_port_name(name))
        })
        .collect();
    let own = std::process::id().to_string();
    let mut open = BTreeSet::new();
    for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let id = process.file_name();
        let id = id.to_string_lossy();
        if id == own.as_str() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let files = std::fs::read_dir(process.path().join("fd"));
        for file in files.into_iter().flatten().flatten() {
            if let Ok(path) = std::fs::read_link(file.path())
                && let Some(name) = wanted.get(&path)
            {
                open.insert(name.clone());
            }
        }
    }
    open
}

/// The ports are listed every second; looking through all processes that often is not needed.
#[cfg(target_os = "linux")]
const BUSY_CHECK_PAUSE: Duration = Duration::from_secs(3);

#[derive(Clone, Default)]
pub struct TokioSerialPortRepository {
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    registry: SerialControlRegistry,
    #[cfg(target_os = "linux")]
    open_elsewhere: Arc<StdMutex<Option<(std::time::Instant, BTreeSet<String>)>>>,
}

impl TokioSerialPortRepository {
    pub fn new(registry: SerialControlRegistry) -> Self {
        Self {
            registry,
            ..Self::default()
        }
    }

    #[cfg(target_os = "linux")]
    fn busy_ports(&self, names: &[String]) -> BTreeSet<String> {
        let mut last = self
            .open_elsewhere
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((checked, open)) = last.as_ref()
            && checked.elapsed() < BUSY_CHECK_PAUSE
        {
            return open.clone();
        }
        let open = if names.is_empty() {
            BTreeSet::new()
        } else {
            ports_open_elsewhere(names)
        };
        *last = Some((std::time::Instant::now(), open.clone()));
        open
    }

    /// Windows tells it only to a program that tries to open the port, so the last own try counts.
    #[cfg(not(target_os = "linux"))]
    fn busy_ports(&self, names: &[String]) -> BTreeSet<String> {
        let present = names.iter().map(|name| plain_port_name(name)).collect();
        self.registry.refused_ports(&present)
    }
}

#[async_trait]
impl SerialPortRepository for TokioSerialPortRepository {
    async fn list(&self, cancel: CancellationToken) -> AppResult<Vec<SerialPortDescriptor>> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Listing serial devices was cancelled"));
        }
        let repository = self.clone();
        let (ports, busy) = tokio::task::spawn_blocking(move || {
            let ports = tokio_serial::available_ports()?;
            let names: Vec<_> = ports.iter().map(|port| port.port_name.clone()).collect();
            let busy = repository.busy_ports(&names);
            Ok::<_, tokio_serial::Error>((ports, busy))
        })
            .await
            .map_err(|error| {
                AppError::infrastructure_with_source("The serial device listing task ended unexpectedly", error)
            })?
            .map_err(|error| AppError::infrastructure_with_source("Could not list the serial devices", error))?;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Listing serial devices was cancelled"));
        }
        Ok(ports
            .into_iter()
            .map(|port| {
                let (manufacturer, product, vendor_id, product_id) = match port.port_type {
                    tokio_serial::SerialPortType::UsbPort(info) => (
                        info.manufacturer,
                        info.product,
                        Some(info.vid),
                        Some(info.pid),
                    ),
                    _ => (None, None, None, None),
                };
                SerialPortDescriptor {
                    busy: busy.contains(&plain_port_name(&port.port_name)),
                    name: port.port_name,
                    manufacturer,
                    product,
                    vendor_id,
                    product_id,
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;

    #[test]
    fn a_refused_port_is_busy_until_it_opens_or_is_unplugged() {
        let registry = SerialControlRegistry::default();
        let present = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        registry.remember_refusal(r"\\.\com16", true);
        registry.remember_refusal("COM3", true);
        assert_eq!(
            registry.refused_ports(&present(&["COM3", "COM16", "COM5"])),
            present(&["COM3", "COM16"])
        );
        registry.remember_refusal("COM3", false);
        assert_eq!(registry.refused_ports(&present(&["COM3", "COM16"])), present(&["COM16"]));
        assert!(registry.refused_ports(&present(&["COM3"])).is_empty());
        assert!(registry.refused_ports(&present(&["COM16"])).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_port_of_another_program_is_found_without_opening_it() {
        let directory = tempfile::tempdir().unwrap();
        let port = directory.path().join("ttyTEST0");
        std::fs::write(&port, "").unwrap();
        let names = [port.to_str().unwrap().to_owned()];
        // Our own sessions do not count.
        let own = std::fs::File::open(&port).unwrap();
        assert!(ports_open_elsewhere(&names).is_empty());
        drop(own);
        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .stdin(std::fs::File::open(&port).unwrap())
            .spawn()
            .unwrap();
        let found = ports_open_elsewhere(&names);
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(found, BTreeSet::from([plain_port_name(&names[0])]));
    }
}

#[cfg(test)]
#[path = "../../tests/support/serial_options.rs"]
mod tests;
