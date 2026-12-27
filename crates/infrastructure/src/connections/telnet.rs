//! Telnet (RFC 854).

use std::time::Duration;

use async_trait::async_trait;
use justelnet_core::{Core, Event, OptionPolicy};
use dustterm_application::{
    AppError, AppResult,
    sessions::{
        SessionTransport, SessionTransportControl, SessionTransportFactory,
        SessionTransportOpenError,
    },
};
use dustterm_domain::sessions::{
    SessionExitStatus, SessionTarget, TelnetSessionTarget, TerminalSize,
};
use tokio::{
    io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, tcp::OwnedWriteHalf},
    sync::{Mutex, watch},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const TELNET_READ_BUFFER_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TelnetRuntimeConfig {
    pub connect_timeout: Duration,
    pub channel_buffer_bytes: usize,
}

impl Default for TelnetRuntimeConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            channel_buffer_bytes: 256 * 1024,
        }
    }
}

pub struct TelnetSessionTransportFactory {
    config: TelnetRuntimeConfig,
}

impl TelnetSessionTransportFactory {
    pub fn new(config: TelnetRuntimeConfig) -> AppResult<Self> {
        if config.connect_timeout.is_zero() {
            return Err(AppError::invalid("The Telnet connection timeout must be greater than zero"));
        }
        if config.channel_buffer_bytes == 0 {
            return Err(AppError::invalid("The Telnet channel buffer capacity must be greater than zero"));
        }
        Ok(Self { config })
    }
}

#[async_trait]
impl SessionTransportFactory for TelnetSessionTransportFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        size: TerminalSize,
        cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let SessionTarget::Telnet(target) = target else {
            return Err(AppError::invalid("The Telnet transport received a non-Telnet target").into());
        };
        validate_telnet_target(target)?;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("The Telnet connection was cancelled").into());
        }

        let address = (target.host.as_str(), target.port);
        let stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::cancelled("The Telnet connection was cancelled").into()),
            result = timeout(self.config.connect_timeout, TcpStream::connect(address)) => {
                match result {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        return Err(AppError::infrastructure_with_source("The Telnet TCP connection failed", error).into());
                    }
                    Err(_) => return Err(AppError::timeout("Telnet connect").into()),
                }
            }
        };
        if cancel.is_cancelled() {
            drop(stream);
            return Err(AppError::cancelled("The Telnet connection was cancelled").into());
        }
        Ok(make_telnet_transport(
            stream,
            size,
            self.config.channel_buffer_bytes,
        ))
    }
}

fn validate_telnet_target(target: &TelnetSessionTarget) -> AppResult<()> {
    if target.host.trim().is_empty()
        || target
            .host
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(AppError::invalid("The Telnet host address is invalid"));
    }
    if target.port == 0 {
        return Err(AppError::invalid("The Telnet port must be greater than zero"));
    }
    Ok(())
}

fn make_telnet_transport(
    stream: TcpStream,
    initial_size: TerminalSize,
    channel_buffer_bytes: usize,
) -> SessionTransport {
    let (terminal, bridge) = io::duplex(channel_buffer_bytes);
    let (reader, writer) = io::split(terminal);
    let (mut bridge_reader, mut bridge_writer) = io::split(bridge);
    let (size_sender, size_receiver) = watch::channel(initial_size);
    let cancellation = CancellationToken::new();
    let task_cancellation = cancellation.clone();
    let task = tokio::spawn(async move {
        run_telnet_actor(
            stream,
            &mut bridge_reader,
            &mut bridge_writer,
            size_receiver,
            task_cancellation,
            initial_size,
        )
        .await
    });
    let control = TelnetSessionTransportControl {
        cancellation,
        size_sender,
        state: Mutex::new(TelnetControlState {
            task: Some(task),
            finished: None,
        }),
    };
    SessionTransport::new(reader, writer, control)
}

async fn run_telnet_actor(
    stream: TcpStream,
    bridge_reader: &mut (impl AsyncRead + Unpin),
    bridge_writer: &mut (impl AsyncWrite + Unpin),
    mut size_receiver: watch::Receiver<TerminalSize>,
    cancellation: CancellationToken,
    initial_size: TerminalSize,
) -> AppResult<SessionExitStatus> {
    let (mut socket_reader, mut socket_writer) = stream.into_split();
    let mut protocol = TelnetProtocol::new(initial_size);
    if !write_protocol_output(&mut socket_writer, protocol.take_transmit(), &cancellation).await? {
        return Ok(closed_status());
    }

    let mut socket_buffer = [0_u8; TELNET_READ_BUFFER_BYTES];
    let mut input_buffer = [0_u8; TELNET_READ_BUFFER_BYTES];
    let mut input_closed = false;
    loop {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                let _ = socket_writer.shutdown().await;
                let _ = bridge_writer.shutdown().await;
                return Ok(closed_status());
            }
            changed = size_receiver.changed() => {
                if changed.is_err() {
                    return Err(AppError::infrastructure("The Telnet resize channel closed early"));
                }
                let size = *size_receiver.borrow_and_update();
                protocol.set_window_size(size);
                if !write_protocol_output(&mut socket_writer, protocol.take_transmit(), &cancellation).await? {
                    return Ok(closed_status());
                }
            }
            result = socket_reader.read(&mut socket_buffer) => {
                let count = result.map_err(|error| {
                    AppError::infrastructure_with_source("Reading from Telnet TCP failed", error)
                })?;
                if count == 0 {
                    let _ = bridge_writer.shutdown().await;
                    return Ok(peer_closed_status());
                }
                let terminal_data = protocol.receive(&socket_buffer[..count]);
                if !write_terminal_output(bridge_writer, &terminal_data, &cancellation).await? {
                    return Ok(closed_status());
                }
                if !write_protocol_output(&mut socket_writer, protocol.take_transmit(), &cancellation).await? {
                    return Ok(closed_status());
                }
            }
            result = bridge_reader.read(&mut input_buffer), if !input_closed => {
                let count = result.map_err(|error| {
                    AppError::infrastructure_with_source("Reading the Telnet terminal input failed", error)
                })?;
                if count == 0 {
                    socket_writer.shutdown().await.map_err(|error| {
                        AppError::infrastructure_with_source("Half-closing the Telnet TCP input failed", error)
                    })?;
                    input_closed = true;
                } else {
                    protocol.send_data(&input_buffer[..count]);
                    if !write_protocol_output(&mut socket_writer, protocol.take_transmit(), &cancellation).await? {
                        return Ok(closed_status());
                    }
                }
            }
        }
    }
}

async fn write_terminal_output(
    writer: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> AppResult<bool> {
    if bytes.is_empty() {
        return Ok(true);
    }
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Ok(false),
        result = writer.write_all(bytes) => result
            .map(|()| true)
            .map_err(|error| AppError::infrastructure_with_source("Writing the Telnet terminal output failed", error)),
    }
}

async fn write_protocol_output(
    writer: &mut OwnedWriteHalf,
    bytes: Vec<u8>,
    cancellation: &CancellationToken,
) -> AppResult<bool> {
    if bytes.is_empty() {
        return Ok(true);
    }
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Ok(false),
        result = writer.write_all(&bytes) => result
            .map(|()| true)
            .map_err(|error| AppError::infrastructure_with_source("Writing to Telnet TCP failed", error)),
    }
}

struct TelnetProtocol {
    core: Core,
}

impl TelnetProtocol {
    fn new(size: TerminalSize) -> Self {
        let policy = OptionPolicy::builder()
            .terminal_types(["xterm-256color", "xterm"])
            .window_size(size.columns(), size.rows())
            .build();
        Self {
            core: Core::with_policy(policy),
        }
    }

    fn receive(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.core.receive(bytes);
        let mut terminal_data = Vec::new();
        while let Some(event) = self.core.poll_event() {
            if let Event::Data(data) = event {
                terminal_data.extend_from_slice(&data);
            }
        }
        terminal_data
    }

    fn send_data(&mut self, bytes: &[u8]) {
        self.core.send_data(bytes);
    }

    fn set_window_size(&mut self, size: TerminalSize) {
        self.core.set_window_size(size.columns(), size.rows());
    }

    fn take_transmit(&mut self) -> Vec<u8> {
        let mut bytes = Vec::new();
        self.core.poll_transmit(&mut bytes);
        bytes
    }
}

struct TelnetSessionTransportControl {
    cancellation: CancellationToken,
    size_sender: watch::Sender<TerminalSize>,
    state: Mutex<TelnetControlState>,
}

struct TelnetControlState {
    task: Option<JoinHandle<AppResult<SessionExitStatus>>>,
    finished: Option<AppResult<SessionExitStatus>>,
}

#[async_trait]
impl SessionTransportControl for TelnetSessionTransportControl {
    async fn resize(&self, size: TerminalSize) -> AppResult<()> {
        if self.cancellation.is_cancelled() || self.size_sender.is_closed() {
            return Err(AppError::conflict("The Telnet session is closed"));
        }
        self.size_sender
            .send(size)
            .map_err(|_| AppError::conflict("The Telnet session is closed"))
    }

    async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.cancellation.cancel();
        self.finish_until(Some(deadline)).await.map(|_| ())
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        self.finish().await
    }
}

impl TelnetSessionTransportControl {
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
                .map_err(|_| AppError::timeout("Telnet shutdown waits for the state lock"))?,
            None => self.state.lock().await,
        };
        if let Some(result) = &state.finished {
            return result.clone();
        }
        let Some(mut task) = state.task.take() else {
            let result = Err(AppError::infrastructure("The Telnet actor has no exit result"));
            state.finished = Some(result.clone());
            return result;
        };
        let joined = match deadline {
            Some(deadline) => match tokio::time::timeout_at(deadline, &mut task).await {
                Ok(joined) => joined,
                Err(_) => {
                    state.task = Some(task);
                    return Err(AppError::timeout("Telnet TCP transport release"));
                }
            },
            None => task.await,
        };
        let result = match joined {
            Ok(result) => result,
            Err(error) => Err(AppError::infrastructure_with_source(
                "The Telnet actor ended unexpectedly",
                error,
            )),
        };
        state.finished = Some(result.clone());
        result
    }
}

fn closed_status() -> SessionExitStatus {
    SessionExitStatus {
        code: None,
        signal: Some("telnet session closed".to_owned()),
        success: true,
    }
}

fn peer_closed_status() -> SessionExitStatus {
    SessionExitStatus {
        code: None,
        signal: Some("telnet peer closed".to_owned()),
        success: true,
    }
}

#[cfg(test)]
#[path = "../../tests/support/telnet_protocol.rs"]
mod tests;
