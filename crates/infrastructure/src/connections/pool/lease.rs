//! Leases of the connection pool. Counters keep a used connection from being closed as idle; a lost
//! one is rebuilt once.

use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{
        CommandStreamHandle, ConnectionIntent, ExecRequest, OpenSftpRequest,
        RemoteConnectionHandle, RemoteConnectionLease, RemoteForwardHandle, RemoteForwardRequest,
        RemoteShellKind, SftpChannelHandle, ShellScriptRequest, TerminalOpenRequest,
        TunnelChannelHandle, TunnelRequest,
    },
    sessions::SessionTransport,
};
use dustterm_domain::{
    connections::{ConnectionCapabilities, RemoteShellDialect},
    identity::HostId,
};
use tokio::{sync::OwnedSemaphorePermit, time::Instant};
use tokio_util::sync::CancellationToken;

use super::{
    AcquireOutcome, PoolInner, PooledHostEntry,
    channels::{
        PooledCommandStream, PooledSftpChannel, UnpooledCommandStream, UnpooledSftpChannel,
    },
};

pub(super) struct LeaseSlotGuard {
    entry: Option<Arc<PooledHostEntry>>,
}

impl LeaseSlotGuard {
    pub(super) fn acquire(entry: Arc<PooledHostEntry>) -> Self {
        entry.active_leases.fetch_add(1, Ordering::AcqRel);
        entry.touch();
        Self { entry: Some(entry) }
    }

    pub(super) fn into_entry(mut self) -> Arc<PooledHostEntry> {
        self.entry
            .take()
            .expect("LeaseSlotGuard entry must be present before into_entry")
    }
}

impl Drop for LeaseSlotGuard {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            entry.active_leases.fetch_sub(1, Ordering::AcqRel);
            entry.touch();
        }
    }
}

pub(super) struct ActiveChannelGuard {
    _permit: OwnedSemaphorePermit,
    entry: Arc<PooledHostEntry>,
    pool: Arc<PoolInner>,
}

impl ActiveChannelGuard {
    pub(super) fn new(
        permit: OwnedSemaphorePermit,
        entry: Arc<PooledHostEntry>,
        pool: Arc<PoolInner>,
    ) -> Self {
        entry.active_channels.fetch_add(1, Ordering::AcqRel);
        entry.touch();
        Self {
            _permit: permit,
            entry,
            pool,
        }
    }

    pub(super) fn entry(&self) -> &Arc<PooledHostEntry> {
        &self.entry
    }
}

impl Drop for ActiveChannelGuard {
    fn drop(&mut self) {
        self.entry.active_channels.fetch_sub(1, Ordering::AcqRel);
        self.entry.touch();
        if self.entry.broken.load(Ordering::Acquire) || !self.entry.lease.is_alive() {
            self.pool.evict_entry_sync(&self.entry);
        }
    }
}

pub(super) struct PooledLeaseHandle {
    pool: Arc<PoolInner>,
    host_id: HostId,
    intent: ConnectionIntent,
    entry: StdMutex<Arc<PooledHostEntry>>,
    reused: AtomicBool,
    released: AtomicBool,
}

impl PooledLeaseHandle {
    pub(super) fn new(
        pool: Arc<PoolInner>,
        intent: ConnectionIntent,
        lease_guard: LeaseSlotGuard,
        reused: bool,
    ) -> Self {
        let entry = lease_guard.into_entry();
        let host_id = entry.host_id.clone();
        Self {
            pool,
            host_id,
            intent,
            entry: StdMutex::new(entry),
            reused: AtomicBool::new(reused),
            released: AtomicBool::new(false),
        }
    }

    fn current_entry(&self) -> Arc<PooledHostEntry> {
        Arc::clone(
            &self
                .entry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn replace_entry(&self, fresh_guard: LeaseSlotGuard) -> Arc<PooledHostEntry> {
        if self.released.load(Ordering::Acquire) {
            let entry = fresh_guard.into_entry();
            entry.active_leases.fetch_sub(1, Ordering::AcqRel);
            entry.touch();
            return entry;
        }
        let fresh_entry = fresh_guard.into_entry();
        let old_entry = {
            let mut slot = self
                .entry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::replace(&mut *slot, Arc::clone(&fresh_entry))
        };
        old_entry.active_leases.fetch_sub(1, Ordering::AcqRel);
        old_entry.touch();
        fresh_entry
    }

    fn release_lease_slot(&self) -> Option<Arc<PooledHostEntry>> {
        if self.released.swap(true, Ordering::AcqRel) {
            return None;
        }
        let entry = self.current_entry();
        entry.active_leases.fetch_sub(1, Ordering::AcqRel);
        entry.touch();
        Some(entry)
    }

    fn ensure_open(&self) -> AppResult<()> {
        if self.released.load(Ordering::Acquire) {
            Err(AppError::conflict("SSH connection lease is closed"))
        } else {
            Ok(())
        }
    }

    async fn acquire_channel_permit(
        &self,
        entry: &Arc<PooledHostEntry>,
        cancel: &CancellationToken,
    ) -> AppResult<OwnedSemaphorePermit> {
        let slots = Arc::clone(&entry.channel_slots);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AppError::cancelled("The shared SSH channel request was cancelled")),
            _ = self.pool.shutdown.cancelled() => Err(AppError::cancelled("The SSH connection pool is closing")),
            permit = slots.acquire_owned() => permit
                .map_err(|_| AppError::conflict("SSH connection lease is closed")),
        }
    }

    async fn open_sftp_on(
        &self,
        entry: &Arc<PooledHostEntry>,
        request: OpenSftpRequest,
        cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        let permit = self.acquire_channel_permit(entry, &cancel).await?;
        let guard = ActiveChannelGuard::new(permit, Arc::clone(entry), Arc::clone(&self.pool));
        let channel = entry.lease.open_sftp(request, cancel).await?;
        Ok(SftpChannelHandle::new(Box::new(PooledSftpChannel {
            inner: channel,
            guard,
        })))
    }

    async fn open_command_channel<F, Fut>(
        &self,
        cancel: CancellationToken,
        open: F,
    ) -> AppResult<CommandStreamHandle>
    where
        F: Fn(RemoteConnectionLease, CancellationToken) -> Fut,
        Fut: std::future::Future<Output = AppResult<CommandStreamHandle>>,
    {
        self.ensure_open()?;
        let entry = self.current_entry();
        let permit = if entry.is_unhealthy() {
            Err(AppError::conflict("SSH connection lease is closed"))
        } else {
            self.acquire_channel_permit(&entry, &cancel).await
        };

        let (active_entry, permit) = match permit {
            Ok(permit) => (entry, permit),
            Err(error)
                if error.public_code() == PublicErrorCode::Conflict
                    && !cancel.is_cancelled()
                    && !self.pool.is_shutting_down() =>
            {
                let evicted_generation = entry.generation;
                self.pool.evict_entry(&entry).await;
                if !self.reused.swap(false, Ordering::AcqRel) {
                    return Err(error);
                }
                match self
                    .pool
                    .acquire_entry(
                        self.host_id.clone(),
                        self.intent,
                        cancel.clone(),
                        evicted_generation,
                    )
                    .await?
                {
                    AcquireOutcome::Pooled { lease_guard, .. } => {
                        let fresh_entry = self.replace_entry(lease_guard);
                        let fresh_permit =
                            self.acquire_channel_permit(&fresh_entry, &cancel).await?;
                        (fresh_entry, fresh_permit)
                    }
                    AcquireOutcome::Unpooled(fresh_lease) => {
                        let stream = open(fresh_lease.clone(), cancel).await?;
                        return Ok(CommandStreamHandle::new(Box::new(
                            UnpooledCommandStream::new(stream, fresh_lease),
                        )));
                    }
                }
            }
            Err(error) => return Err(error),
        };

        let guard =
            ActiveChannelGuard::new(permit, Arc::clone(&active_entry), Arc::clone(&self.pool));
        match open(active_entry.lease.clone(), cancel).await {
            Ok(stream) => Ok(CommandStreamHandle::new(Box::new(PooledCommandStream {
                inner: stream,
                guard: Some(guard),
            }))),
            Err(error) => {
                drop(guard);
                if should_evict_entry(&active_entry, &error) {
                    self.pool.evict_entry(&active_entry).await;
                }
                Err(error)
            }
        }
    }
}

impl Drop for PooledLeaseHandle {
    fn drop(&mut self) {
        if let Some(entry) = self.release_lease_slot()
            && (entry.broken.load(Ordering::Acquire) || !entry.lease.is_alive())
        {
            self.pool.evict_entry_sync(&entry);
        }
    }
}

#[async_trait]
impl RemoteConnectionHandle for PooledLeaseHandle {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        self.current_entry().lease.capabilities()
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        self.current_entry().lease.shell_dialect()
    }

    fn shell_kind(&self) -> RemoteShellKind {
        self.current_entry().lease.shell_kind()
    }

    fn is_alive(&self) -> bool {
        if self.released.load(Ordering::Acquire) {
            return false;
        }
        !self.current_entry().is_unhealthy()
    }

    async fn open_terminal(
        &self,
        _request: TerminalOpenRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        Err(AppError::unsupported("The shared SSH connection pool does not carry interactive terminals"))
    }

    async fn exec_stream(
        &self,
        request: ExecRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        self.open_command_channel(cancel, move |lease, cancel| {
            let request = request.clone();
            async move { lease.exec_stream(request, cancel).await }
        })
        .await
    }

    async fn exec_shell(
        &self,
        request: ShellScriptRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        self.open_command_channel(cancel, move |lease, cancel| {
            let request = request.clone();
            async move { lease.exec_shell(request, cancel).await }
        })
        .await
    }

    async fn open_sftp(
        &self,
        request: OpenSftpRequest,
        cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        self.ensure_open()?;
        let entry = self.current_entry();
        match self.open_sftp_on(&entry, request, cancel.clone()).await {
            Ok(channel) => Ok(channel),
            Err(error) => {
                if should_evict_entry(&entry, &error) {
                    let evicted_generation = entry.generation;
                    self.pool.evict_entry(&entry).await;
                    if self.reused.swap(false, Ordering::AcqRel)
                        && !cancel.is_cancelled()
                        && !self.pool.is_shutting_down()
                    {
                        match self
                            .pool
                            .acquire_entry(
                                self.host_id.clone(),
                                self.intent,
                                cancel.clone(),
                                evicted_generation,
                            )
                            .await
                        {
                            Ok(AcquireOutcome::Pooled { lease_guard, .. }) => {
                                let fresh_entry = self.replace_entry(lease_guard);
                                match self.open_sftp_on(&fresh_entry, request, cancel).await {
                                    Ok(channel) => return Ok(channel),
                                    Err(retry_error) => {
                                        if should_evict_entry(&fresh_entry, &retry_error) {
                                            self.pool.evict_entry(&fresh_entry).await;
                                        }
                                        return Err(retry_error);
                                    }
                                }
                            }
                            Ok(AcquireOutcome::Unpooled(fresh_lease)) => {
                                let channel = fresh_lease.open_sftp(request, cancel).await?;
                                return Ok(SftpChannelHandle::new(Box::new(
                                    UnpooledSftpChannel::new(channel, fresh_lease),
                                )));
                            }
                            Err(retry_error) => return Err(retry_error),
                        }
                    }
                }
                Err(error)
            }
        }
    }

    async fn open_tunnel(
        &self,
        _request: TunnelRequest,
        _cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        Err(AppError::unsupported("The shared SSH connection pool does not carry port forwards"))
    }

    async fn request_remote_forward(
        &self,
        _request: RemoteForwardRequest,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        Err(AppError::unsupported("The shared SSH connection pool does not carry remote port forwards"))
    }

    async fn close_until(&self, deadline: Instant, reason: &str) -> AppResult<()> {
        let Some(entry) = self.release_lease_slot() else {
            return Ok(());
        };
        let unhealthy = entry.broken.load(Ordering::Acquire) || !entry.lease.is_alive();
        if unhealthy {
            self.pool.evict_entry_sync(&entry);
            if !entry.closed.load(Ordering::Acquire) && entry.try_seal_idle() {
                let result = entry
                    .close_underlying_until(&self.pool.close_epoch, deadline, reason)
                    .await;
                if result.is_ok() {
                    self.pool
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .retired
                        .retain(|item| !item.closed.load(Ordering::Acquire));
                }
                return result;
            }
        }
        Ok(())
    }
}

pub(super) fn should_evict_entry(entry: &PooledHostEntry, error: &AppError) -> bool {
    if !entry.lease.is_alive() {
        return true;
    }
    matches!(
        error.public_code(),
        PublicErrorCode::Infrastructure | PublicErrorCode::Conflict
    )
}
