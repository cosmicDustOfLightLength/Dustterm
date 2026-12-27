
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::task::{Context, Poll};
use std::time::Duration;

use dustterm_application::PublicErrorCode;
use dustterm_domain::identity::HostId;
use russh_sftp::{
    client::SftpSession,
    protocol::{
        Data, ExtendedReply, FileAttributes, Handle, Name, OpenFlags, Packet, Status, StatusCode,
        Version,
    },
    server::{Handler, StatusReply},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    sync::Notify,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{
    RemotePath, read_remote_directory_for_cleanup, read_remote_staging_marker,
    write_remote_staging_marker,
};

#[derive(Default)]
struct MarkerState {
    received: Mutex<Vec<u8>>,
    written: Notify,
    release: CancellationToken,
    closed: Notify,
}

struct MarkerServer {
    state: Arc<MarkerState>,
    stall_write: bool,
    fail_write: bool,
}

impl Handler for MarkerServer {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _attributes: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        assert_eq!(filename, "/marker");
        assert_eq!(
            flags.bits(),
            (OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE).bits()
        );
        Ok(Handle {
            id,
            handle: "marker".into(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        _handle: String,
        offset: u64,
        bytes: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        assert_eq!(offset, 0);
        self.state
            .received
            .lock()
            .expect("marker bytes")
            .extend(bytes);
        self.state.written.notify_one();
        if self.stall_write {
            self.state.release.cancelled().await;
        }
        if self.fail_write {
            return Ok(Status {
                id,
                status_code: StatusCode::PermissionDenied,
                error_message: "sensitive remote path".into(),
                language_tag: String::new(),
            });
        }
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }

    async fn close(&mut self, id: u32, _handle: String) -> Result<Status, Self::Error> {
        self.state.closed.notify_one();
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

async fn marker_session(stall_write: bool, fail_write: bool) -> (SftpSession, Arc<MarkerState>) {
    let state = Arc::new(MarkerState::default());
    let (client, server) = tokio::io::duplex(4096);
    russh_sftp::server::run(
        server,
        MarkerServer {
            state: state.clone(),
            stall_write,
            fail_write,
        },
    )
    .await;
    let session = SftpSession::new(client).await.expect("SFTP handshake");
    (session, state)
}

#[tokio::test]
async fn stalled_marker_write_ack_observes_cancellation() {
    let (session, state) = marker_session(true, false).await;
    let cancellation = CancellationToken::new();
    let worker_cancel = cancellation.clone();
    let worker = tokio::spawn(async move {
        let result = write_remote_staging_marker(
            &session,
            &RemotePath::parse("/marker").expect("path"),
            b"owner",
            &worker_cancel,
        )
        .await;
        session.close().await.expect("close cancelled SFTP channel");
        result
    });
    timeout(Duration::from_secs(2), state.written.notified())
        .await
        .expect("WRITE arrived");
    cancellation.cancel();
    let result = timeout(Duration::from_secs(1), worker).await;
    state.release.cancel();
    let error = result
        .expect("marker cancellation must not hang")
        .expect("marker task")
        .expect_err("cancelled marker cannot succeed");
    assert_eq!(error.public_code(), PublicErrorCode::Cancelled);
    assert_eq!(*state.received.lock().expect("marker bytes"), b"owner");
}

#[tokio::test]
async fn marker_success_confirms_bytes_and_close() {
    let (session, state) = marker_session(false, false).await;
    timeout(
        Duration::from_secs(2),
        write_remote_staging_marker(
            &session,
            &RemotePath::parse("/marker").expect("path"),
            b"owner",
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("marker completed")
    .expect("marker success");
    timeout(Duration::from_secs(1), state.closed.notified())
        .await
        .expect("CLOSE confirmed");
    assert_eq!(*state.received.lock().expect("marker bytes"), b"owner");
    session
        .close()
        .await
        .expect("close successful SFTP channel");
}

#[tokio::test]
async fn marker_write_failure_identifies_remote_stream_and_redacts_server_text() {
    let (session, _) = marker_session(false, true).await;
    let error = timeout(
        Duration::from_secs(2),
        write_remote_staging_marker(
            &session,
            &RemotePath::parse("/marker").expect("path"),
            b"owner",
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("marker write returned")
    .expect_err("server rejected marker WRITE");
    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);
    assert_eq!(error.public_message(), "The remote SFTP data stream failed");
    assert_eq!(
        std::error::Error::source(&error)
            .expect("underlying I/O error")
            .to_string(),
        "sensitive remote path"
    );
    session.close().await.expect("close failed SFTP channel");
}

struct ReadMarkerServer {
    bytes: Vec<u8>,
    fail_read: bool,
    fail_close: bool,
    closed: Arc<AtomicUsize>,
}

impl Handler for ReadMarkerServer {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        let mut version = Version::new();
        version
            .extensions
            .insert("limits@openssh.com".into(), "1".into());
        Ok(version)
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        _data: Vec<u8>,
    ) -> Result<Packet, Self::Error> {
        assert_eq!(request, "limits@openssh.com");
        let data = [0_u64, 0, 0, 1]
            .into_iter()
            .flat_map(u64::to_be_bytes)
            .collect();
        Ok(Packet::ExtendedReply(ExtendedReply { id, data }))
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _attributes: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        assert_eq!(filename, "/marker");
        assert_eq!(flags.bits(), OpenFlags::READ.bits());
        Ok(Handle {
            id,
            handle: "read-marker".into(),
        })
    }

    async fn read(
        &mut self,
        id: u32,
        _handle: String,
        offset: u64,
        length: u32,
    ) -> Result<Data, Self::Error> {
        if self.fail_read {
            return Err(StatusCode::PermissionDenied.into());
        }
        let start = usize::try_from(offset).expect("bounded test offset");
        if start >= self.bytes.len() {
            return Err(StatusCode::Eof.into());
        }
        let end = (start + length as usize).min(self.bytes.len());
        Ok(Data {
            id,
            data: self.bytes[start..end].to_vec(),
        })
    }

    async fn close(&mut self, id: u32, _handle: String) -> Result<Status, Self::Error> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        if self.fail_close {
            return Err(StatusCode::Failure.into());
        }
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

async fn read_marker_session(
    bytes: Vec<u8>,
    fail_read: bool,
    fail_close: bool,
) -> (SftpSession, Arc<AtomicUsize>) {
    let closed = Arc::new(AtomicUsize::new(0));
    let (client, server) = tokio::io::duplex(4096);
    russh_sftp::server::run(
        server,
        ReadMarkerServer {
            bytes,
            fail_read,
            fail_close,
            closed: Arc::clone(&closed),
        },
    )
    .await;
    (
        SftpSession::new(client).await.expect("SFTP handshake"),
        closed,
    )
}

#[tokio::test]
async fn marker_reads_reuse_single_client_handle() {
    let (session, closed) = read_marker_session(b"owner".to_vec(), false, false).await;
    let path = RemotePath::parse("/marker").expect("path");
    for _ in 0..8 {
        assert_eq!(
            read_remote_staging_marker(&session, &path)
                .await
                .expect("read"),
            Some(b"owner".to_vec())
        );
    }
    assert_eq!(closed.load(Ordering::SeqCst), 8);
    session.close().await.expect("close SFTP channel");
}

#[tokio::test]
async fn marker_read_failures_and_oversize_release_handle() {
    let path = RemotePath::parse("/marker").expect("path");
    for (bytes, fail_read, expected_code) in [
        (b"owner".to_vec(), true, PublicErrorCode::Infrastructure),
        (vec![b'x'; 1025], false, PublicErrorCode::Conflict),
    ] {
        let (session, closed) = read_marker_session(bytes, fail_read, false).await;
        for _ in 0..4 {
            let error = read_remote_staging_marker(&session, &path)
                .await
                .expect_err("read must fail");
            assert_eq!(error.public_code(), expected_code);
        }
        assert_eq!(closed.load(Ordering::SeqCst), 4);
        session.close().await.expect("close SFTP channel");
    }
}

#[tokio::test]
async fn oversized_marker_preserves_error_when_close_fails() {
    let (session, closed) = read_marker_session(vec![b'x'; 1025], false, true).await;
    let error = read_remote_staging_marker(&session, &RemotePath::parse("/marker").expect("path"))
        .await
        .expect_err("oversized marker must fail");
    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    assert_eq!(error.public_message(), "The transfer staging marker size is invalid");
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    session.close().await.expect("close SFTP channel");
}

#[tokio::test]
async fn marker_read_requires_close_acknowledgment() {
    let (session, closed) = read_marker_session(b"owner".to_vec(), false, true).await;
    let error = read_remote_staging_marker(&session, &RemotePath::parse("/marker").expect("path"))
        .await
        .expect_err("close failure must be reported");
    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    session.close().await.expect("close SFTP channel");
}

#[derive(Default)]
struct CleanupDirectoryState {
    read_started: Notify,
    eof: Notify,
    release_read: CancellationToken,
    closed_handles: AtomicUsize,
}

struct CleanupDirectoryServer {
    state: Arc<CleanupDirectoryState>,
    stall: bool,
    fail: bool,
}

impl Handler for CleanupDirectoryServer {
    type Error = StatusReply;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported.into()
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        assert_eq!(path, "/tree");
        Ok(Handle {
            id,
            handle: "directory".into(),
        })
    }

    async fn readdir(&mut self, _id: u32, handle: String) -> Result<Name, Self::Error> {
        assert_eq!(handle, "directory");
        self.state.read_started.notify_one();
        if self.stall {
            self.state.release_read.cancelled().await;
        }
        if self.fail || self.stall {
            Err(StatusCode::Failure.into())
        } else {
            Err(StatusCode::Eof.into())
        }
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        assert_eq!(handle, "directory");
        self.state.closed_handles.fetch_add(1, Ordering::SeqCst);
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

struct EofObservedStream {
    inner: DuplexStream,
    state: Arc<CleanupDirectoryState>,
}

impl AsyncRead for EofObservedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buffer);
        if matches!(&result, Poll::Ready(Ok(()))) && buffer.filled().len() == before {
            self.state.eof.notify_one();
        }
        result
    }
}

impl AsyncWrite for EofObservedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn cleanup_directory_session(
    stall: bool,
    fail: bool,
) -> (SftpSession, Arc<CleanupDirectoryState>) {
    let state = Arc::new(CleanupDirectoryState::default());
    let (client, server) = tokio::io::duplex(4096);
    russh_sftp::server::run(
        EofObservedStream {
            inner: server,
            state: Arc::clone(&state),
        },
        CleanupDirectoryServer {
            state: Arc::clone(&state),
            stall,
            fail,
        },
    )
    .await;
    let session = SftpSession::new(client).await.expect("SFTP handshake");
    (session, state)
}

#[tokio::test]
async fn cleanup_directory_success_and_failure_close_their_channels() {
    for fail in [false, true] {
        let (session, state) = cleanup_directory_session(false, fail).await;
        let result = read_remote_directory_for_cleanup(
            session,
            &HostId::new(),
            &RemotePath::parse("/tree").expect("path"),
        )
        .await;
        assert_eq!(result.is_err(), fail);
        assert_eq!(
            state.closed_handles.load(Ordering::SeqCst),
            if fail { 0 } else { 1 }
        );
        timeout(Duration::from_secs(2), state.eof.notified())
            .await
            .expect("server received channel EOF");
    }
}

#[tokio::test]
async fn cleanup_directory_timeout_closes_its_channel() {
    let (session, state) = cleanup_directory_session(true, false).await;
    let worker = tokio::spawn(async move {
        timeout(
            Duration::from_secs(1),
            read_remote_directory_for_cleanup(
                session,
                &HostId::new(),
                &RemotePath::parse("/tree").expect("path"),
            ),
        )
        .await
    });
    timeout(Duration::from_secs(1), state.read_started.notified())
        .await
        .expect("READDIR arrived");
    let result = timeout(Duration::from_secs(2), worker)
        .await
        .expect("directory timeout returned")
        .expect("directory task");
    assert!(result.is_err(), "stalled READDIR must time out");
    state.release_read.cancel();
    timeout(Duration::from_secs(2), state.eof.notified())
        .await
        .expect("server received channel EOF after timeout");
    assert_eq!(state.closed_handles.load(Ordering::SeqCst), 0);
}
