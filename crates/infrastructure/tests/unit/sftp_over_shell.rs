//! The commands run in the shell of this computer, in a folder of their own.

use std::{process::Stdio, sync::atomic::AtomicUsize};

use dustterm_application::{
    AppError,
    connections::{CommandInputHandle, RemoteCommandInput, RemoteCommandStream},
};
use russh_sftp::client::{SftpSession, error::Error as SftpError};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::{Mutex, mpsc},
};

use super::*;

#[derive(Default)]
struct LocalShell {
    started: AtomicUsize,
}

struct LocalStream {
    events: mpsc::Receiver<CommandEvent>,
    input: Arc<LocalInput>,
    _child: Arc<Mutex<Child>>,
}

struct LocalInput(Mutex<Option<ChildStdin>>);

#[async_trait]
impl RemoteCommandInput for LocalInput {
    async fn write_stdin(&self, bytes: Vec<u8>) -> AppResult<()> {
        let mut input = self.0.lock().await;
        let input = input.as_mut().ok_or_else(|| AppError::conflict("closed"))?;
        let written = async {
            input.write_all(&bytes).await?;
            input.flush().await
        };
        written.await.map_err(|_| AppError::conflict("broken pipe"))
    }
    async fn close_stdin(&self) -> AppResult<()> {
        self.0.lock().await.take();
        Ok(())
    }
}

#[async_trait]
impl RemoteCommandStream for LocalStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        Ok(self.events.recv().await)
    }
    fn input_handle(&self) -> CommandInputHandle {
        CommandInputHandle::new(self.input.clone())
    }
    async fn close(&mut self) -> AppResult<()> {
        Ok(())
    }
    async fn close_until(&mut self, _: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }
}

#[async_trait]
impl ShellRunner for LocalShell {
    async fn start(&self, command: String, _: CancellationToken) -> AppResult<CommandStreamHandle> {
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("start a shell");
        let (sender, events) = mpsc::channel(32);
        let input = child.stdin.take();
        let (mut output, mut errors) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        let waiting = child.clone();
        tokio::spawn(async move {
            let mut bytes = vec![0; 32 * 1024];
            while let Ok(count @ 1..) = output.read(&mut bytes).await {
                let event = CommandEvent::Stdout(bytes[..count].to_vec());
                if sender.send(event).await.is_err() {
                    return;
                }
            }
            let mut text = Vec::new();
            let _ = errors.read_to_end(&mut text).await;
            let _ = sender.send(CommandEvent::Stderr(text)).await;
            let code = waiting.lock().await.wait().await.ok().and_then(|status| status.code());
            let _ = sender
                .send(CommandEvent::Exited {
                    code: code.map(|code| code as u32),
                    signal: None,
                })
                .await;
        });
        Ok(CommandStreamHandle::new(Box::new(LocalStream {
            events,
            input: Arc::new(LocalInput(Mutex::new(input))),
            _child: child,
        })))
    }
}

async fn session() -> (Arc<LocalShell>, SftpSession, tempfile::TempDir, String) {
    let shell = Arc::new(LocalShell::default());
    let session = SftpSession::new(open(shell.clone())).await.expect("start SFTP");
    let folder = tempfile::tempdir().expect("make a folder");
    let path = folder.path().to_str().unwrap().to_owned();
    (shell, session, folder, path)
}

fn code<T>(result: Result<T, SftpError>) -> StatusCode {
    match result {
        Err(SftpError::Status(status)) => status.status_code,
        Err(error) => panic!("unexpected error: {error}"),
        Ok(_) => panic!("the request should fail"),
    }
}

/// More than one packet and without a pattern that would hide a lost part.
fn content(length: usize) -> Vec<u8> {
    (0..length as u64)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect()
}

#[tokio::test]
async fn lists_names_that_ls_cannot_show() {
    let (_, session, folder, path) = session().await;
    let names = [
        "zwykły plik.txt",
        "zażółć gęślą",
        "new\nline",
        "-rf",
        "*",
        "quote ' and \" $HOME `id`",
        ".hidden",
        "arrow -> here",
        "a\tb",
    ];
    for (size, name) in names.iter().enumerate() {
        std::fs::write(folder.path().join(name), vec![b'x'; size]).unwrap();
    }
    std::fs::create_dir(folder.path().join("sub dir")).unwrap();
    std::os::unix::fs::symlink("no -> where", folder.path().join("link -> x")).unwrap();

    let mut found: Vec<_> = session
        .read_dir(&path)
        .await
        .unwrap()
        .map(|entry| {
            let metadata = entry.metadata();
            let kind = (metadata.is_dir(), metadata.is_symlink());
            let size = if kind == (false, false) { metadata.size.unwrap() } else { 0 };
            (entry.file_name(), size, kind)
        })
        .collect();
    let mut expected: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(size, name)| ((*name).to_owned(), size as u64, (false, false)))
        .collect();
    expected.push(("sub dir".to_owned(), 0, (true, false)));
    expected.push(("link -> x".to_owned(), 0, (false, true)));
    found.sort();
    expected.sort();
    assert_eq!(found, expected);

    std::fs::create_dir(folder.path().join("empty")).unwrap();
    assert_eq!(session.read_dir(format!("{path}/empty")).await.unwrap().count(), 0);
    assert_eq!(
        code(session.read_dir(format!("{path}/missing")).await),
        StatusCode::NoSuchFile
    );
}

#[tokio::test]
async fn writes_and_reads_a_large_file_with_few_commands() {
    let (shell, session, _folder, path) = session().await;
    let file = format!("{path}/it's big");
    let data = content(3_000_017);
    let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
    let mut writer = session.open_with_flags(&file, flags).await.unwrap();
    writer.write_all(&data[..1_000_003]).await.unwrap();
    // A checkpoint: what was written so far must be in the file.
    writer.flush().await.unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 1_000_003);
    writer.write_all(&data[1_000_003..]).await.unwrap();
    writer.flush().await.unwrap();
    writer.shutdown().await.unwrap();
    assert!(std::fs::read(&file).unwrap() == data);

    let before = shell.started.load(std::sync::atomic::Ordering::Relaxed);
    let mut reader = session.open(&file).await.unwrap();
    let mut read = Vec::new();
    reader.read_to_end(&mut read).await.unwrap();
    assert!(read == data);
    let started = shell.started.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert!(started <= 4, "{started} commands for one file");

    reader.seek(std::io::SeekFrom::Start(2_999_990)).await.unwrap();
    read.clear();
    reader.read_to_end(&mut read).await.unwrap();
    assert!(read == data[2_999_990..]);

    assert_eq!(
        code(session.open_with_flags(&file, flags).await),
        StatusCode::Failure,
        "an existing file must not be opened as a new one"
    );
}

#[tokio::test]
async fn continues_a_file_only_at_its_end() {
    let (_, session, _folder, path) = session().await;
    let file = format!("{path}/part");
    std::fs::write(&file, b"0123456789").unwrap();
    session
        .set_metadata(
            &file,
            FileAttributes {
                size: Some(4),
                ..FileAttributes::empty()
            },
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"0123");

    let mut writer = session.open_with_flags(&file, OpenFlags::WRITE).await.unwrap();
    writer.seek(std::io::SeekFrom::Start(4)).await.unwrap();
    writer.write_all(b"abc").await.unwrap();
    writer.shutdown().await.unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"0123abc");

    let mut writer = session.open_with_flags(&file, OpenFlags::WRITE).await.unwrap();
    writer.seek(std::io::SeekFrom::Start(2)).await.unwrap();
    let written = async {
        writer.write_all(b"XY").await?;
        writer.flush().await?;
        writer.shutdown().await
    };
    assert!(written.await.is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"0123abc");
}

#[tokio::test]
async fn changes_attributes_names_and_folders() {
    use std::os::unix::fs::PermissionsExt;

    let (_, session, folder, path) = session().await;
    let (first, second) = (format!("{path}/first"), format!("{path}/second"));
    std::fs::write(&first, b"1").unwrap();
    session
        .set_metadata(
            &first,
            FileAttributes {
                permissions: Some(0o4750),
                atime: Some(1),
                mtime: Some(1_700_000_000),
                ..FileAttributes::empty()
            },
        )
        .await
        .unwrap();
    let metadata = session.metadata(&first).await.unwrap();
    assert_eq!(metadata.mtime, Some(1_700_000_000));
    assert_eq!(metadata.permissions, Some(0o104_750));
    assert_eq!(
        std::fs::metadata(&first).unwrap().permissions().mode() & 0o7777,
        0o4750
    );

    std::fs::write(&second, b"2").unwrap();
    assert_eq!(code(session.rename(&first, &second).await), StatusCode::Failure);
    assert_eq!(std::fs::read(&second).unwrap(), b"2");
    session.remove_file(&second).await.unwrap();
    session.rename(&first, &second).await.unwrap();
    assert_eq!(std::fs::read(&second).unwrap(), b"1");
    assert_eq!(code(session.metadata(&first).await), StatusCode::NoSuchFile);
    assert_eq!(code(session.remove_file(&first).await), StatusCode::NoSuchFile);

    let sub = format!("{path}/sub");
    session.create_dir(&sub).await.unwrap();
    assert_eq!(code(session.create_dir(&sub).await), StatusCode::Failure);
    assert_eq!(code(session.remove_file(&sub).await), StatusCode::Failure);
    std::fs::write(format!("{sub}/x"), b"").unwrap();
    assert_eq!(code(session.remove_dir(&sub).await), StatusCode::Failure);
    std::fs::remove_file(format!("{sub}/x")).unwrap();

    std::os::unix::fs::symlink(&second, folder.path().join("link")).unwrap();
    let link = format!("{path}/link");
    let real = std::fs::canonicalize(&second).unwrap();
    assert_eq!(session.canonicalize(&link).await.unwrap(), real.to_str().unwrap());
    assert_eq!(
        session.canonicalize(format!("{sub}/new")).await.unwrap(),
        real.with_file_name("sub").join("new").to_str().unwrap()
    );
    assert!(session.symlink_metadata(&link).await.unwrap().is_symlink());
    assert!(session.metadata(&link).await.unwrap().is_regular());
    session.remove_file(&link).await.unwrap();
    assert!(real.exists(), "only the link may go");
    session.remove_dir(&sub).await.unwrap();
}

#[tokio::test]
async fn replaces_a_file_but_not_a_folder() {
    let (_, _, _folder, path) = session().await;
    let raw = russh_sftp::client::RawSftpSession::new(open(Arc::new(LocalShell::default())));
    raw.init().await.unwrap();
    let replace = |from: String, to: String| {
        let mut payload = Vec::new();
        for text in [from, to] {
            payload.extend((text.len() as u32).to_be_bytes());
            payload.extend(text.into_bytes());
        }
        raw.extended(POSIX_RENAME, payload)
    };
    let (new, old) = (format!("{path}/new"), format!("{path}/old"));
    std::fs::write(&new, b"new").unwrap();
    std::fs::write(&old, b"old").unwrap();
    assert!(matches!(
        replace(new.clone(), old.clone()).await,
        Ok(Packet::Status(status)) if status.status_code == StatusCode::Ok
    ));
    assert_eq!(std::fs::read(&old).unwrap(), b"new");

    let folder = format!("{path}/folder");
    std::fs::create_dir(&folder).unwrap();
    assert!(!matches!(
        replace(old.clone(), folder.clone()).await,
        Ok(Packet::Status(status)) if status.status_code == StatusCode::Ok
    ));
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    assert!(std::path::Path::new(&old).exists());
}

#[test]
fn reads_dates_without_a_year() {
    // 2027-01-01 17:24:12
    let text = b"1798824252\n\
        -rw-r--r--    1 0        0                2 Dec 31 23:30 near\n\
        -rw-r--r--    1 0        0                3 Nov 14  2023 old\n\
        crw-rw-rw-    1 0        0           1,   3 Jan  1 17:24 null\n";
    let found: Vec<_> = listing::parse(text)
        .iter()
        .map(|line| (line.attributes.size, line.attributes.mtime))
        .collect();
    assert_eq!(
        found,
        [
            (Some(2), Some(1_798_759_800)),
            (Some(3), Some(1_699_920_000)),
            (Some(0), Some(1_798_824_240)),
        ]
    );
}
