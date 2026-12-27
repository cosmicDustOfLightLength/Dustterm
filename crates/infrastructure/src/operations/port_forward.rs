//! The four kinds of port forwarding: local, remote and SOCKS5 in both directions.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use async_trait::async_trait;
use fast_socks5::{
    ReplyError, Socks5Command, server::Socks5ServerProtocol, util::target_addr::TargetAddr,
};
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{
        ConnectionIntent, RemoteConnectionLease, RemoteConnectionService, RemoteForwardHandle,
        RemoteForwardRequest, TunnelChannelHandle, TunnelRequest,
    },
    operations::{PortForwardRuntime, PortForwardRuntimeHandle},
};
use dustterm_domain::{
    connections::TunnelEndpoint,
    operations::{ForwardEndpoint, ForwardKind, PortForwardConfig},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::timeout_at,
};
use tokio_util::sync::CancellationToken;

const SOCKS5_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKS5_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

pub struct SshPortForwardRuntime {
    connections: Arc<dyn RemoteConnectionService>,
}

impl SshPortForwardRuntime {
    pub fn new(connections: Arc<dyn RemoteConnectionService>) -> Self {
        Self { connections }
    }
}

#[async_trait]
impl PortForwardRuntime for SshPortForwardRuntime {
    async fn start(
        &self,
        _id: String,
        config: PortForwardConfig,
        cancel: CancellationToken,
    ) -> AppResult<Arc<dyn PortForwardRuntimeHandle>> {
        let lease = self
            .connections
            .connect(
                config.host_id.clone(),
                ConnectionIntent::Tunnel,
                cancel.clone(),
            )
            .await?;
        let runtime_cancel = CancellationToken::new();
        let (shutdown_deadline, shutdown_deadline_rx) = tokio::sync::watch::channel(None);
        let setup = async {
            match config.kind {
                ForwardKind::Local | ForwardKind::Dynamic => {
                    let listener =
                        TcpListener::bind((config.bind.host.as_str(), config.bind.port.get()))
                            .await
                            .map_err(|error| {
                                AppError::infrastructure_with_source("The local port forward could not listen", error)
                            })?;
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("Starting the port forward was cancelled"));
                    }
                    let local_addr = listener.local_addr().map_err(|error| {
                        AppError::infrastructure_with_source("Reading the local forward endpoint failed", error)
                    })?;
                    let actual_bind = endpoint_from_socket(local_addr)?;
                    let (task, failure) = spawn_local_forward(
                        listener,
                        lease.clone(),
                        config.clone(),
                        runtime_cancel.clone(),
                        shutdown_deadline_rx.clone(),
                    );
                    Ok((actual_bind, task, failure))
                }
                ForwardKind::Remote | ForwardKind::RemoteDynamic => {
                    let mut listener = lease
                        .request_remote_forward(
                            RemoteForwardRequest {
                                bind_host: config.bind.host.clone(),
                                bind_port: config.bind.port.get(),
                            },
                            cancel.clone(),
                        )
                        .await?;
                    if cancel.is_cancelled() {
                        return match listener.close().await {
                            Ok(()) => Err(AppError::cancelled("Starting the port forward was cancelled")),
                            Err(close_error) => {
                                Err(AppError::cancelled("Starting the port forward was cancelled")
                                    .with_source(close_error))
                            }
                        };
                    }
                    let (host, port) = listener.bind_endpoint();
                    let actual_bind = match ForwardEndpoint::new(host.to_owned(), port) {
                        Ok(endpoint) => endpoint,
                        Err(_) => {
                            let error =
                                AppError::infrastructure("The forward listener endpoint returned by the SSH server is invalid");
                            return match listener.close().await {
                                Ok(()) => Err(error),
                                Err(close_error) => Err(error.with_source(close_error)),
                            };
                        }
                    };
                    let (task, failure) = spawn_remote_forward(
                        listener,
                        lease.clone(),
                        config.clone(),
                        runtime_cancel.clone(),
                        shutdown_deadline_rx.clone(),
                    );
                    Ok((actual_bind, task, failure))
                }
            }
        }
        .await;
        let (actual_bind, task, failure) = match setup {
            Ok(resources) => resources,
            Err(error) => {
                return match lease
                    .close_until(
                        tokio::time::Instant::now() + Duration::from_secs(5),
                        "Starting the port forward failed",
                    )
                    .await
                {
                    Ok(()) => Err(error),
                    Err(close_error) => Err(error.with_source(close_error)),
                };
            }
        };
        Ok(Arc::new(TokioPortForwardHandle::new(
            actual_bind,
            runtime_cancel,
            shutdown_deadline,
            task,
            failure,
        )))
    }
}

struct TokioPortForwardHandle {
    actual_bind: ForwardEndpoint,
    cancel: CancellationToken,
    shutdown_deadline: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
    task: tokio::sync::Mutex<Option<JoinHandle<AppResult<()>>>>,
    failure: tokio::sync::watch::Receiver<Option<PublicErrorCode>>,
}

impl TokioPortForwardHandle {
    fn new(
        actual_bind: ForwardEndpoint,
        cancel: CancellationToken,
        shutdown_deadline: tokio::sync::watch::Sender<Option<tokio::time::Instant>>,
        task: JoinHandle<AppResult<()>>,
        failure: tokio::sync::watch::Receiver<Option<PublicErrorCode>>,
    ) -> Self {
        Self {
            actual_bind,
            cancel,
            shutdown_deadline,
            task: tokio::sync::Mutex::new(Some(task)),
            failure,
        }
    }
}

#[async_trait]
impl PortForwardRuntimeHandle for TokioPortForwardHandle {
    fn actual_bind(&self) -> ForwardEndpoint {
        self.actual_bind.clone()
    }

    fn subscribe_failure(&self) -> tokio::sync::watch::Receiver<Option<PublicErrorCode>> {
        self.failure.clone()
    }

    async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.shutdown_deadline.send_replace(Some(deadline));
        self.cancel.cancel();
        let Some(mut task) = self.task.lock().await.take() else {
            return Ok(());
        };
        match timeout_at(deadline, &mut task).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => Err(AppError::infrastructure_with_source(
                "The port forward task ended unexpectedly",
                error,
            )),
            Err(error) => {
                *self.task.lock().await = Some(task);
                Err(AppError::infrastructure_with_source(
                    "Releasing the port forward resources timed out",
                    error,
                ))
            }
        }
    }
}

fn monitored_task<F>(
    cancel: CancellationToken,
    failure: tokio::sync::watch::Sender<Option<PublicErrorCode>>,
    operation: F,
) -> JoinHandle<AppResult<()>>
where
    F: std::future::Future<Output = AppResult<()>> + Send + 'static,
{
    tokio::spawn(async move {
        let result = operation.await;
        if result.is_err() && !cancel.is_cancelled() {
            let _ = failure.send(Some(PublicErrorCode::Infrastructure));
        }
        result
    })
}

fn spawn_local_forward(
    listener: TcpListener,
    lease: RemoteConnectionLease,
    config: PortForwardConfig,
    parent_cancel: CancellationToken,
    shutdown_deadline: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> (
    JoinHandle<AppResult<()>>,
    tokio::sync::watch::Receiver<Option<PublicErrorCode>>,
) {
    let cancel = parent_cancel;
    let (failure_tx, failure_rx) = tokio::sync::watch::channel(None);
    let operation_cancel = cancel.clone();
    let task = monitored_task(cancel, failure_tx, async move {
        let destination = config.destination;
        let dynamic = config.kind == ForwardKind::Dynamic;
        run_local_listener(
            listener,
            lease,
            destination,
            dynamic,
            operation_cancel,
            shutdown_deadline,
        )
        .await
    });
    (task, failure_rx)
}

fn spawn_remote_forward(
    listener: RemoteForwardHandle,
    lease: RemoteConnectionLease,
    config: PortForwardConfig,
    parent_cancel: CancellationToken,
    shutdown_deadline: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> (
    JoinHandle<AppResult<()>>,
    tokio::sync::watch::Receiver<Option<PublicErrorCode>>,
) {
    let cancel = parent_cancel;
    let (failure_tx, failure_rx) = tokio::sync::watch::channel(None);
    let operation_cancel = cancel.clone();
    let task = monitored_task(cancel, failure_tx, async move {
        let destination = config.destination;
        let dynamic = config.kind == ForwardKind::RemoteDynamic;
        run_remote_listener(
            listener,
            lease,
            destination,
            dynamic,
            operation_cancel,
            shutdown_deadline,
        )
        .await
    });
    (task, failure_rx)
}

async fn run_local_listener(
    listener: TcpListener,
    lease: RemoteConnectionLease,
    destination: Option<ForwardEndpoint>,
    dynamic: bool,
    cancel: CancellationToken,
    shutdown_deadline: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> AppResult<()> {
    let mut clients = JoinSet::new();
    let clients_cancel = cancel.child_token();
    let result = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Ok(()),
            Some(_) = clients.join_next(), if !clients.is_empty() => {},
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                let lease = lease.clone();
                let destination = destination.clone();
                let client_cancel = clients_cancel.child_token();
                clients.spawn(async move {
                    let result = match (dynamic, destination) {
                        (true, _) => {
                            proxy_socks(socket, client_cancel, move |destination, cancel| async move {
                                open_tunnel(&lease, &destination, &cancel).await
                            }).await
                        },
                        (false, Some(destination)) => {
                            proxy_fixed_tcp(socket, lease, destination, client_cancel).await
                        }
                        (false, None) => Err(AppError::invalid("The fixed forward has no target endpoint")),
                    };
                    if let Err(error) = result {
                        tracing::debug!(error_code = error.public_code().as_str(), "Single local port forward connection end");
                    }
                });
                }
                Err(error) => break Err(AppError::infrastructure_with_source("The local forward listener failed", error)),
            }
        }
    };
    if result.is_err() {
        clients_cancel.cancel();
    }
    let deadline = current_shutdown_deadline(shutdown_deadline);
    let clients_result = join_clients_until(&mut clients, deadline).await;
    let lease_result = lease.close_until(deadline, "The local port forward stopped").await;
    combine_cleanup(combine_cleanup(result, clients_result), lease_result)
}

async fn run_remote_listener(
    mut listener: RemoteForwardHandle,
    lease: RemoteConnectionLease,
    destination: Option<ForwardEndpoint>,
    dynamic: bool,
    cancel: CancellationToken,
    shutdown_deadline: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> AppResult<()> {
    let mut clients = JoinSet::new();
    let clients_cancel = cancel.child_token();
    let result = loop {
        tokio::select! {
            _ = cancel.cancelled() => break Ok(()),
            Some(_) = clients.join_next(), if !clients.is_empty() => {},
            accepted = listener.accept(cancel.child_token()) => match accepted {
                Ok(Some(channel)) => {
                    let destination = destination.clone();
                    let client_cancel = clients_cancel.child_token();
                    clients.spawn(async move {
                        let result = match (dynamic, destination) {
                            (true, _) => {
                                proxy_socks(channel, client_cancel, move |destination, _| async move {
                                    TcpStream::connect((destination.host.as_str(), destination.port.get()))
                                        .await
                                        .map_err(|error| AppError::infrastructure_with_source("The local SOCKS5 target connection failed", error))
                                }).await
                            },
                            (false, Some(destination)) => {
                                proxy_fixed_channel(channel, destination, client_cancel).await
                            }
                            (false, None) => Err(AppError::invalid("The fixed forward has no target endpoint")),
                        };
                        if let Err(error) = result {
                            tracing::debug!(error_code = error.public_code().as_str(), "Single SSH forward connection end");
                        }
                    });
                }
                Ok(None) if cancel.is_cancelled() => break Ok(()),
                Ok(None) => break Err(AppError::infrastructure("The SSH remote forward listener ended unexpectedly")),
                Err(_) if cancel.is_cancelled() => break Ok(()),
                Err(error) => break Err(error),
            }
        }
    };
    if result.is_err() {
        clients_cancel.cancel();
    }
    let deadline = current_shutdown_deadline(shutdown_deadline);
    let close_result = match timeout_at(deadline, listener.close()).await {
        Ok(result) => result,
        Err(error) => Err(AppError::infrastructure_with_source(
            "Removing the SSH remote forward listener exceeded the shared cleanup deadline",
            error,
        )),
    };
    let clients_result = join_clients_until(&mut clients, deadline).await;
    let lease_result = lease.close_until(deadline, "The remote port forward stopped").await;
    combine_cleanup(
        combine_cleanup(combine_cleanup(result, close_result), clients_result),
        lease_result,
    )
}

async fn join_clients(clients: &mut JoinSet<()>) -> AppResult<()> {
    let mut result = Ok(());
    while let Some(joined) = clients.join_next().await {
        if let Err(error) = joined {
            result = combine_cleanup(
                result,
                Err(AppError::infrastructure_with_source(
                    "The port forward connection task did not exit normally",
                    error,
                )),
            );
        }
    }
    result
}

fn current_shutdown_deadline(
    deadline: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
) -> tokio::time::Instant {
    deadline
        .borrow()
        .as_ref()
        .copied()
        .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(5))
}

async fn join_clients_until(
    clients: &mut JoinSet<()>,
    deadline: tokio::time::Instant,
) -> AppResult<()> {
    match timeout_at(deadline, join_clients(clients)).await {
        Ok(result) => result,
        Err(error) => {
            clients.abort_all();
            let joined = join_clients(clients).await;
            let timeout = Err(AppError::infrastructure_with_source(
                "The active port forward connections exceeded the shared cleanup deadline",
                error,
            ));
            combine_cleanup(timeout, joined)
        }
    }
}

fn combine_cleanup<T>(result: AppResult<T>, cleanup: AppResult<()>) -> AppResult<T> {
    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(error), Err(cleanup_error)) => Err(error.with_source(cleanup_error)),
    }
}

async fn proxy_fixed_tcp(
    mut socket: TcpStream,
    lease: RemoteConnectionLease,
    destination: ForwardEndpoint,
    cancel: CancellationToken,
) -> AppResult<()> {
    let mut tunnel = open_tunnel(&lease, &destination, &cancel).await?;
    bridge(&mut socket, &mut tunnel, cancel).await
}

async fn proxy_fixed_channel(
    mut channel: TunnelChannelHandle,
    destination: ForwardEndpoint,
    cancel: CancellationToken,
) -> AppResult<()> {
    let connection = TcpStream::connect((destination.host.as_str(), destination.port.get()));
    let mut socket = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::cancelled("The forward target connection was cancelled")),
        result = tokio::time::timeout(SOCKS5_CONNECT_TIMEOUT, connection) => match result {
            Ok(Ok(socket)) => socket,
            Ok(Err(error)) => return Err(AppError::infrastructure_with_source("The forward target connection failed", error)),
            Err(_) => return Err(AppError::timeout("Forward target connection")),
        },
    };
    bridge(&mut channel, &mut socket, cancel).await
}

async fn proxy_socks<S, F, Fut, T>(
    incoming: S,
    cancel: CancellationToken,
    connect: F,
) -> AppResult<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce(ForwardEndpoint, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = AppResult<T>>,
    T: AsyncRead + AsyncWrite + Unpin,
{
    let negotiation = tokio::time::timeout(SOCKS5_HANDSHAKE_TIMEOUT, async {
        let protocol = Socks5ServerProtocol::accept_no_auth(incoming)
            .await
            .map_err(|error| AppError::infrastructure_with_source("The SOCKS5 handshake failed", error))?;
        protocol
            .read_command()
            .await
            .map_err(|error| AppError::infrastructure_with_source("Parsing the SOCKS5 request failed", error))
    });
    let (protocol, command, target) = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::cancelled("The SOCKS5 handshake was cancelled")),
        result = negotiation => match result {
            Ok(Ok(parsed)) => parsed,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(AppError::timeout("SOCKS5 handshake")),
        }
    };

    if command != Socks5Command::TCPConnect {
        protocol
            .reply_error(&ReplyError::CommandNotSupported)
            .await
            .map_err(|error| {
                AppError::infrastructure_with_source("Refusing an unsupported SOCKS5 command failed", error)
            })?;
        return Err(AppError::unsupported("SOCKS5 supports only CONNECT"));
    }

    let destination = match socks_target_endpoint(target) {
        Ok(destination) => destination,
        Err(error) => {
            protocol
                .reply_error(&ReplyError::AddressTypeNotSupported)
                .await
                .map_err(|reply_error| {
                    AppError::infrastructure_with_source("Returning the target error over SOCKS5 failed", reply_error)
                })?;
            return Err(error);
        }
    };

    let mut tunnel = tokio::select! {
        _ = cancel.cancelled() => {
            protocol.reply_error(&ReplyError::GeneralFailure).await.map_err(|error| {
                AppError::infrastructure_with_source("Returning the cancelled status over SOCKS5 failed", error)
            })?;
            return Err(AppError::cancelled("The SOCKS5 target connection was cancelled"));
        },
        result = tokio::time::timeout(SOCKS5_CONNECT_TIMEOUT, connect(destination, cancel.clone())) => {
            match result {
                Ok(Ok(tunnel)) => tunnel,
                Ok(Err(error)) => {
                    protocol.reply_error(&ReplyError::GeneralFailure).await.map_err(|reply_error| {
                        AppError::infrastructure_with_source("Returning the connection failure status over SOCKS5 failed", reply_error)
                    })?;
                    return Err(error);
                }
                Err(_) => {
                    protocol.reply_error(&ReplyError::ConnectionTimeout).await.map_err(|error| {
                        AppError::infrastructure_with_source("Returning the timeout status over SOCKS5 failed", error)
                    })?;
                    return Err(AppError::timeout("SOCKS5 target connection"));
                }
            }
        }
    };
    let mut incoming = protocol
        .reply_success(SocketAddr::from(([0, 0, 0, 0], 0)))
        .await
        .map_err(|error| AppError::infrastructure_with_source("Returning the success status over SOCKS5 failed", error))?;
    bridge(&mut incoming, &mut tunnel, cancel).await
}

fn socks_target_endpoint(target: TargetAddr) -> AppResult<ForwardEndpoint> {
    let (host, port) = match target {
        TargetAddr::Ip(address) => (address.ip().to_string(), address.port()),
        TargetAddr::Domain(domain, port) => (domain, port),
    };
    ForwardEndpoint::new(host, port).map_err(|_| AppError::invalid("The SOCKS5 target endpoint is invalid"))
}

async fn open_tunnel(
    lease: &RemoteConnectionLease,
    destination: &ForwardEndpoint,
    cancel: &CancellationToken,
) -> AppResult<TunnelChannelHandle> {
    lease
        .open_tunnel(
            TunnelRequest {
                destination: TunnelEndpoint {
                    host: destination.host.clone(),
                    port: destination.port.get(),
                },
            },
            cancel.clone(),
        )
        .await
}

async fn bridge<A, B>(left: &mut A, right: &mut B, cancel: CancellationToken) -> AppResult<()>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let copy_result = tokio::select! {
        result = copy_bidirectional(left, right) => result
            .map(|_| ())
            .map_err(io_failure),
        _ = cancel.cancelled() => Ok(()),
    };
    let (left_close, right_close) = tokio::join!(left.shutdown(), right.shutdown());
    let left_close = left_close.map_err(io_failure);
    let right_close = right_close.map_err(io_failure);
    combine_cleanup(combine_cleanup(copy_result, left_close), right_close)
}

fn endpoint_from_socket(address: SocketAddr) -> AppResult<ForwardEndpoint> {
    ForwardEndpoint::new(address.ip().to_string(), address.port())
        .map_err(|_| AppError::infrastructure("The local bind endpoint returned by the operating system is invalid"))
}

fn io_failure(error: std::io::Error) -> AppError {
    AppError::infrastructure_with_source("The port forward data channel failed", error)
}
