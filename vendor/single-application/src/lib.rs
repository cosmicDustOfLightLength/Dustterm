use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::ErrorKind,
    marker::PhantomData,
    ops::{Deref, DerefMut},
};

const MAX_TOKIO_MESSAGE_BYTES: usize = 128 * 1024;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
const STALE_SOCKET_OVERWRITE_SPIN_LIMIT: std::time::Duration =
    std::time::Duration::from_millis(200);
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
const SECONDARY_CONNECT_RETRY_ATTEMPTS: usize = 5;
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
const SECONDARY_CONNECT_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(20);

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
struct InstanceLockGuard {
    _file: std::fs::File,
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
impl InstanceLockGuard {
    fn try_acquire(id: &str) -> std::io::Result<Option<Self>> {
        use std::os::unix::fs::OpenOptionsExt;

        let sanitized: String = id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let lock_dir = std::path::Path::new("/tmp");
        let path = if lock_dir.is_dir() {
            lock_dir.join(format!("{sanitized}.lock"))
        } else {
            std::env::temp_dir().join(format!("{sanitized}.lock"))
        };
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

#[cfg(not(all(unix, not(any(target_os = "linux", target_os = "android")))))]
struct InstanceLockGuard;

#[cfg(feature = "tokio")]
use std::sync::Arc;

#[cfg(not(feature = "tokio"))]
use std::sync::mpsc::Receiver;

#[cfg(feature = "tokio")]
use tokio::sync::mpsc::Receiver;

/// Primary-instance handle,can receive messages from the Secondary instance.
pub struct PrimaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    receiver: Receiver<T>,
    #[cfg(feature = "tokio")]
    shutdown: PrimaryInstanceShutdownHandle,
}

#[cfg(feature = "tokio")]
#[derive(Debug)]
pub enum PrimaryInstanceShutdownError {
    TimedOut,
    Join(tokio::task::JoinError),
}

#[derive(Debug)]
pub enum SecondaryInstanceSendError {
    Name(std::io::Error),
    Connect(std::io::Error),
    Serialize(serde_json::Error),
    Oversized,
    Write(std::io::Error),
}

impl std::fmt::Display for SecondaryInstanceSendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::Name(_) => "could not build the single-instance socket name",
            Self::Connect(_) => "could not connect to the running instance",
            Self::Serialize(_) => "could not encode the single-instance message",
            Self::Oversized => "the single-instance message is too large",
            Self::Write(_) => "could not send the single-instance message",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SecondaryInstanceSendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Name(error) | Self::Connect(error) | Self::Write(error) => Some(error),
            Self::Serialize(error) => Some(error),
            Self::Oversized => None,
        }
    }
}

#[cfg(feature = "tokio")]
impl std::fmt::Display for PrimaryInstanceShutdownError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => formatter.write_str("timed out waiting for the single-instance listener to stop"),
            Self::Join(_) => formatter.write_str("the single-instance listener ended unexpectedly"),
        }
    }
}

#[cfg(feature = "tokio")]
impl std::error::Error for PrimaryInstanceShutdownError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TimedOut => None,
            Self::Join(error) => Some(error),
        }
    }
}

#[cfg(feature = "tokio")]
#[derive(Clone)]
pub struct PrimaryInstanceShutdownHandle {
    cancellation: tokio::sync::watch::Sender<bool>,
    listener_task: Arc<tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

#[cfg(feature = "tokio")]
impl PrimaryInstanceShutdownHandle {
    pub async fn shutdown_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(), PrimaryInstanceShutdownError> {
        self.cancellation.send_replace(true);
        let mut task_owner = tokio::time::timeout_at(deadline, self.listener_task.lock())
            .await
            .map_err(|_| PrimaryInstanceShutdownError::TimedOut)?;
        let join_result = if let Some(task) = task_owner.as_mut() {
            tokio::time::timeout_at(deadline, task).await
        } else {
            return Ok(());
        };
        match join_result {
            Ok(Ok(())) => {
                task_owner.take();
                Ok(())
            }
            Ok(Err(error)) => {
                task_owner.take();
                Err(PrimaryInstanceShutdownError::Join(error))
            }
            Err(_) => Err(PrimaryInstanceShutdownError::TimedOut),
        }
    }
}

#[cfg(feature = "tokio")]
impl<T> PrimaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    pub fn shutdown_handle(&self) -> PrimaryInstanceShutdownHandle {
        self.shutdown.clone()
    }
}

#[cfg(feature = "tokio")]
impl<T> Drop for PrimaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    fn drop(&mut self) {
        self.shutdown.cancellation.send_replace(true);
    }
}

// Listener-lifecycle patch for Dustterm.

impl<T> Deref for PrimaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    type Target = Receiver<T>;

    fn deref(&self) -> &Self::Target {
        &self.receiver
    }
}

impl<T> DerefMut for PrimaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.receiver
    }
}

/// Secondary-instance handle, can send messages to the primary instance
pub struct SecondaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    id: String,
    _phantom: PhantomData<T>,
}

impl<T> SecondaryInstance<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    #[cfg(not(feature = "tokio"))]
    pub fn try_send_message(&self, message: T) -> Result<(), SecondaryInstanceSendError> {
        use interprocess::local_socket::traits::Stream as _;

        let id = <String as AsRef<str>>::as_ref(&self.id);
        let stream = {
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
            {
                let mut attempt = 0;
                loop {
                    let name = id
                        .to_ns_name::<GenericNamespaced>()
                        .map_err(SecondaryInstanceSendError::Name)?;
                    match interprocess::local_socket::Stream::connect(name) {
                        Ok(stream) => break stream,
                        Err(error)
                            if attempt + 1 < SECONDARY_CONNECT_RETRY_ATTEMPTS
                                && matches!(
                                    error.kind(),
                                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                                ) =>
                        {
                            attempt += 1;
                            std::thread::sleep(SECONDARY_CONNECT_RETRY_DELAY);
                        }
                        Err(error) => return Err(SecondaryInstanceSendError::Connect(error)),
                    }
                }
            }
            #[cfg(not(all(unix, not(any(target_os = "linux", target_os = "android")))))]
            {
                let name = id
                    .to_ns_name::<GenericNamespaced>()
                    .map_err(SecondaryInstanceSendError::Name)?;
                interprocess::local_socket::Stream::connect(name)
                    .map_err(SecondaryInstanceSendError::Connect)?
            }
        };
        serde_json::to_writer(stream, &message).map_err(SecondaryInstanceSendError::Serialize)
    }

    #[cfg(not(feature = "tokio"))]
    pub fn send_message(&self, message: T) {
        if self.try_send_message(message).is_err() {
            tracing::error!("Single-instance message could not be sent");
        }
    }

    #[cfg(feature = "tokio")]
    pub async fn try_send_message(&self, message: T) -> Result<(), SecondaryInstanceSendError> {
        use interprocess::local_socket::traits::tokio::Stream;
        use tokio::io::AsyncWriteExt;

        let id = <String as AsRef<str>>::as_ref(&self.id);
        let encoded =
            serde_json::to_vec(&message).map_err(SecondaryInstanceSendError::Serialize)?;
        if encoded.len() > MAX_TOKIO_MESSAGE_BYTES {
            return Err(SecondaryInstanceSendError::Oversized);
        }
        let mut stream = {
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
            {
                let mut attempt = 0;
                loop {
                    let name = id
                        .to_ns_name::<GenericNamespaced>()
                        .map_err(SecondaryInstanceSendError::Name)?;
                    match interprocess::local_socket::tokio::Stream::connect(name).await {
                        Ok(stream) => break stream,
                        Err(error)
                            if attempt + 1 < SECONDARY_CONNECT_RETRY_ATTEMPTS
                                && matches!(
                                    error.kind(),
                                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                                ) =>
                        {
                            attempt += 1;
                            tokio::time::sleep(SECONDARY_CONNECT_RETRY_DELAY).await;
                        }
                        Err(error) => return Err(SecondaryInstanceSendError::Connect(error)),
                    }
                }
            }
            #[cfg(not(all(unix, not(any(target_os = "linux", target_os = "android")))))]
            {
                let name = id
                    .to_ns_name::<GenericNamespaced>()
                    .map_err(SecondaryInstanceSendError::Name)?;
                interprocess::local_socket::tokio::Stream::connect(name)
                    .await
                    .map_err(SecondaryInstanceSendError::Connect)?
            }
        };
        stream
            .write_all(&encoded)
            .await
            .map_err(SecondaryInstanceSendError::Write)
    }

    /// Sends a message to the primary instance.
    #[cfg(feature = "tokio")]
    pub async fn send_message(&self, message: T) {
        if self.try_send_message(message).await.is_err() {
            tracing::error!("Single-instance message could not be sent");
        }
    }
}

/// Two-state handle for a single-instance application.
pub enum SingleApplication<T = String>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    /// Primary instance
    PrimaryInstance(PrimaryInstance<T>),
    /// Secondary instance
    SecondaryInstance(SecondaryInstance<T>),
}

impl<T> SingleApplication<T>
where
    T: Send + Serialize + DeserializeOwned + 'static,
{
    /// Creates a single-instance application handle.
    ///
    /// # Parameters
    /// - `id`: the single-instance identifier
    ///
    /// # Panics
    /// - Panics if the name conversion fails
    /// - Panics on any other creation failure
    pub fn new(id: &str) -> SingleApplication<T> {
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        let lock_guard = match InstanceLockGuard::try_acquire(id) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                return SingleApplication::SecondaryInstance(SecondaryInstance {
                    id: id.to_string(),
                    _phantom: PhantomData,
                });
            }
            Err(err) => panic!("Acquire single-instance lock failed: {}", err),
        };
        #[cfg(not(all(unix, not(any(target_os = "linux", target_os = "android")))))]
        let lock_guard = InstanceLockGuard;

        let name = match id.to_ns_name::<GenericNamespaced>() {
            Ok(name) => name,
            Err(err) => panic!("Convert to namespaced name failed: {}", err),
        };

        #[cfg(not(feature = "tokio"))]
        let listener_result = ListenerOptions::new().name(name).create_sync();

        #[cfg(feature = "tokio")]
        let listener_result = ListenerOptions::new().name(name).create_tokio();

        match listener_result {
            Ok(listener) => SingleApplication::PrimaryInstance(Self::create_single_instance(
                listener, lock_guard,
            )),
            #[cfg(target_os = "windows")]
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                drop(lock_guard);
                SingleApplication::SecondaryInstance(SecondaryInstance {
                    id: id.to_string(),
                    _phantom: PhantomData,
                })
            }
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
            Err(err) if err.kind() == ErrorKind::AddrInUse => {
                use interprocess::local_socket::traits::Stream as _;

                let probe_name = match id.to_ns_name::<GenericNamespaced>() {
                    Ok(name) => name,
                    Err(err) => panic!("Convert to namespaced name failed: {}", err),
                };
                match interprocess::local_socket::Stream::connect(probe_name) {
                    Ok(_) => {
                        drop(lock_guard);
                        SingleApplication::SecondaryInstance(SecondaryInstance {
                            id: id.to_string(),
                            _phantom: PhantomData,
                        })
                    }
                    Err(connect_err)
                        if matches!(
                            connect_err.kind(),
                            ErrorKind::ConnectionRefused | ErrorKind::NotFound
                        ) =>
                    {
                        let overwrite_name = match id.to_ns_name::<GenericNamespaced>() {
                            Ok(name) => name,
                            Err(err) => panic!("Convert to namespaced name failed: {}", err),
                        };
                        #[cfg(not(feature = "tokio"))]
                        let reclaimed = ListenerOptions::new()
                            .name(overwrite_name)
                            .try_overwrite(true)
                            .max_spin_time(STALE_SOCKET_OVERWRITE_SPIN_LIMIT)
                            .create_sync();
                        #[cfg(feature = "tokio")]
                        let reclaimed = ListenerOptions::new()
                            .name(overwrite_name)
                            .try_overwrite(true)
                            .max_spin_time(STALE_SOCKET_OVERWRITE_SPIN_LIMIT)
                            .create_tokio();
                        match reclaimed {
                            Ok(listener) => SingleApplication::PrimaryInstance(
                                Self::create_single_instance(listener, lock_guard),
                            ),
                            Err(reclaim_err) if reclaim_err.kind() == ErrorKind::AddrInUse => {
                                drop(lock_guard);
                                SingleApplication::SecondaryInstance(SecondaryInstance {
                                    id: id.to_string(),
                                    _phantom: PhantomData,
                                })
                            }
                            Err(reclaim_err) => {
                                panic!("Reclaim stale local socket failed: {}", reclaim_err)
                            }
                        }
                    }
                    Err(_) => {
                        drop(lock_guard);
                        SingleApplication::SecondaryInstance(SecondaryInstance {
                            id: id.to_string(),
                            _phantom: PhantomData,
                        })
                    }
                }
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Err(err) if err.kind() == ErrorKind::AddrInUse => {
                drop(lock_guard);
                SingleApplication::SecondaryInstance(SecondaryInstance {
                    id: id.to_string(),
                    _phantom: PhantomData,
                })
            }
            Err(err) => panic!("Create local socket failed: {}", err),
        }
    }

    #[cfg(not(feature = "tokio"))]
    fn create_single_instance(
        listener: interprocess::local_socket::Listener,
        lock_guard: InstanceLockGuard,
    ) -> PrimaryInstance<T> {
        let (sender, receiver) = std::sync::mpsc::channel::<T>();
        let _ = std::thread::spawn(move || {
            let _lock_guard = lock_guard;
            loop {
                use interprocess::local_socket::traits::ListenerExt as _;
                use std::io::Read as _;

                for mut conn in listener.incoming().filter_map(|conn| {
                    conn.map_err(|err| tracing::error!("Incoming connection failed: {err}"))
                        .ok()
                }) {
                    let mut buffer = Vec::new();
                    if let Err(err) = conn.read_to_end(&mut buffer) {
                        tracing::error!("Read data failed: {err}");
                        continue;
                    }
                    if buffer.is_empty() {
                        continue;
                    }
                    let data = match serde_json::from_slice::<T>(&buffer) {
                        Ok(data) => data,
                        Err(err) => {
                            tracing::error!("Deserialize data failed: {err}");
                            continue;
                        }
                    };
                    if let Err(err) = sender.send(data) {
                        tracing::error!("Send data failed: {err}");
                    }
                }
            }
        });
        PrimaryInstance { receiver }
    }

    #[cfg(feature = "tokio")]
    fn create_single_instance(
        listener: interprocess::local_socket::tokio::Listener,
        lock_guard: InstanceLockGuard,
    ) -> PrimaryInstance<T> {
        let (sender, receiver) = tokio::sync::mpsc::channel::<T>(16);
        let (cancellation, mut cancelled) = tokio::sync::watch::channel(false);
        let listener_task = tokio::spawn(async move {
            const MAX_ACTIVE_CONNECTIONS: usize = 16;
            let mut connections = tokio::task::JoinSet::new();
            loop {
                use interprocess::local_socket::traits::tokio::Listener as _;

                tokio::select! {
                    biased;
                    change = cancelled.changed() => {
                        if change.is_err() || *cancelled.borrow() {
                            break;
                        }
                    }
                    joined = connections.join_next(), if !connections.is_empty() => {
                        if let Some(Err(_)) = joined {
                            tracing::warn!("Single-instance message task ended unexpectedly");
                        }
                    }
                    accepted = listener.accept(), if connections.len() < MAX_ACTIVE_CONNECTIONS => {
                        let conn = match accepted {
                            Ok(conn) => conn,
                            Err(error) => {
                                tracing::error!("There was an error with an incoming connection: {error}");
                                break;
                            }
                        };
                        let sender = sender.clone();
                        connections.spawn(async move {
                            use tokio::io::AsyncReadExt;
                            let mut buffer = Vec::new();
                            let mut conn = conn.take((MAX_TOKIO_MESSAGE_BYTES + 1) as u64);

                            if let Err(error) = conn.read_to_end(&mut buffer).await {
                                tracing::error!("Read data failed: {error}");
                                return;
                            };
                            if buffer.is_empty() {
                                return;
                            }
                            if buffer.len() > MAX_TOKIO_MESSAGE_BYTES {
                                tracing::warn!("Rejected oversized single-instance message");
                                return;
                            }

                            let data = match serde_json::from_slice::<T>(&buffer) {
                                Ok(data) => data,
                                Err(error) => {
                                    tracing::error!("Deserialize data failed: {error}");
                                    return;
                                }
                            };

                            if let Err(error) = sender.send(data).await {
                                tracing::error!("Send data failed: {error}");
                            }
                        });
                    }
                }
            }

            connections.abort_all();
            while connections.join_next().await.is_some() {}
            drop(listener);
            drop(lock_guard);
        });

        PrimaryInstance {
            receiver,
            shutdown: PrimaryInstanceShutdownHandle {
                cancellation,
                listener_task: Arc::new(tokio::sync::Mutex::new(Some(listener_task))),
            },
        }
    }
}
