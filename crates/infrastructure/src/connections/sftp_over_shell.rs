//! SFTP for servers without it, such as OpenWrt with Dropbear.
//!
//! The rest of the program talks SFTP as usual. Here a small SFTP server answers inside the program
//! and does each request with a shell command on the remote system, as WinSCP does in SCP mode.
//! Only commands that BusyBox of OpenWrt has are used; it has no `stat` and no `truncate`.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use async_trait::async_trait;
use dustterm_application::{
    AppResult,
    connections::{CommandEvent, CommandStreamHandle, SftpChannelHandle},
};
use russh_sftp::{
    protocol::{
        Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, Status, StatusCode,
        Version,
    },
    server::{Handler, StatusReply},
};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::exec::quote_posix;

mod listing;

const POSIX_RENAME: &str = "posix-rename@openssh.com";
const FSYNC: &str = "fsync@openssh.com";
const PIPE_BYTES: usize = 256 * 1024;
/// Entries in one answer; a packet must stay below the limit of the client.
const NAMES_PER_ANSWER: usize = 200;
/// Files asked about in one command; a command line must not grow without limit.
const FILES_PER_COMMAND: usize = 50;
const ERROR_TEXT_BYTES: usize = 4096;

// Exit codes of the scripts below. Shells use 1, 2 and 126 and above themselves.
const MISSING: u32 = 44;
const DENIED: u32 = 43;
const EXISTS: u32 = 46;

/// English messages and no time zone. `LC_ALL` also keeps names as plain bytes.
const PRELUDE: &str = "LC_ALL=C; TZ=UTC0; export LC_ALL TZ; unset CDPATH; ";
/// Sets `f` to the option for full dates when `ls` knows it, else prints the time now.
const LS_DATES: &str =
    "f=--full-time; ls -d $f / >/dev/null 2>&1 || { f=; date +%s; }; ";

/// Succeeds on a system whose files can be reached this way.
pub(super) const CHECK_COMMAND: &str = "exec sh -c \
    'for c in cat chmod dd ls mkdir mv rm rmdir tail; do command -v $c || exit 1; done' sh";

/// Runs a command on the remote system.
#[async_trait]
pub(super) trait ShellRunner: Send + Sync + 'static {
    async fn start(
        &self,
        command: String,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle>;
}

/// An SFTP channel whose server runs shell commands.
pub(super) fn open(runner: Arc<dyn ShellRunner>) -> SftpChannelHandle {
    let (client, server) = tokio::io::duplex(PIPE_BYTES);
    let cancel = CancellationToken::new();
    let handler = ShellFiles {
        runner,
        cancel: cancel.clone(),
        next_handle: 0,
        open: HashMap::new(),
    };
    // Ends by itself when the other half of the pipe is gone.
    tokio::spawn(async move { russh_sftp::server::run(server, handler).await });
    SftpChannelHandle::new(Box::new(ClientHalf {
        pipe: client,
        _stop: cancel.drop_guard(),
    }))
}

/// The side of the SFTP client. Dropping it also stops a command that is still running.
struct ClientHalf {
    pipe: DuplexStream,
    _stop: DropGuard,
}

impl AsyncRead for ClientHalf {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.pipe).poll_read(cx, buf)
    }
}

impl AsyncWrite for ClientHalf {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.pipe).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.pipe).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}

type Answer<T> = Result<T, StatusReply>;

struct ShellFiles {
    runner: Arc<dyn ShellRunner>,
    cancel: CancellationToken,
    next_handle: u64,
    open: HashMap<String, OpenItem>,
}

enum OpenItem {
    Directory(VecDeque<File>),
    Reader {
        path: String,
        stream: Option<ReadStream>,
    },
    Writer {
        path: String,
        append: bool,
        stream: Option<WriteStream>,
    },
}

/// A running `cat` that is read from front to back.
struct ReadStream {
    command: RunningCommand,
    position: u64,
    buffer: VecDeque<u8>,
    ended: bool,
}

/// A running `cat` that writes what it receives.
struct WriteStream {
    command: RunningCommand,
    position: u64,
}

struct RunningCommand {
    stream: CommandStreamHandle,
    exit: Option<u32>,
    errors: Vec<u8>,
}

impl RunningCommand {
    /// The next output, or `None` after the command has ended.
    async fn next_output(&mut self) -> Answer<Option<Vec<u8>>> {
        loop {
            match self.stream.next_event().await.map_err(failed)? {
                Some(CommandEvent::Stdout(bytes)) => return Ok(Some(bytes)),
                Some(CommandEvent::Stderr(bytes)) => {
                    let left = ERROR_TEXT_BYTES.saturating_sub(self.errors.len());
                    self.errors.extend(bytes.into_iter().take(left));
                }
                Some(CommandEvent::Exited { code, .. }) => self.exit = code,
                None => return Ok(None),
            }
        }
    }

    /// The error of an ended command. Without an exit code the connection broke.
    fn check(&self) -> Answer<()> {
        let text = String::from_utf8_lossy(&self.errors);
        let text = text.trim();
        let code = match self.exit {
            Some(0) => return Ok(()),
            Some(MISSING) => StatusCode::NoSuchFile,
            Some(DENIED) => StatusCode::PermissionDenied,
            Some(EXISTS) => return Err(StatusCode::Failure.with_message("File exists")),
            Some(_) => status_of(text),
            None => StatusCode::Failure,
        };
        Err(if text.is_empty() {
            code.into()
        } else {
            code.with_message(text)
        })
    }
}

fn status_of(error_text: &str) -> StatusCode {
    let has = |parts: &[&str]| parts.iter().any(|part| error_text.contains(part));
    if has(&["No such file"]) {
        StatusCode::NoSuchFile
    } else if has(&[
        "ermission denied",
        "not permitted",
        "Read-only file system",
    ]) {
        StatusCode::PermissionDenied
    } else if has(&["not supported", "not implemented"]) {
        StatusCode::OpUnsupported
    } else {
        StatusCode::Failure
    }
}

fn failed(error: dustterm_application::AppError) -> StatusReply {
    StatusCode::Failure.with_message(error.to_string())
}

fn done(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".to_owned(),
        language_tag: "en-US".to_owned(),
    }
}

/// A path that no command takes for an option.
fn safe_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else if path.is_empty() {
        ".".to_owned()
    } else {
        format!("./{path}")
    }
}

/// The login shell only has to start `sh`; the arguments reach the script as `$1`, `$2`…
fn command_line(script: &str, arguments: &[&str]) -> String {
    let mut line = format!("exec sh -c {} sh", quote_posix(&format!("{PRELUDE}{script}")));
    for argument in arguments {
        line.push(' ');
        line.push_str(&quote_posix(argument));
    }
    line
}

impl ShellFiles {
    async fn start(&self, script: &str, arguments: &[&str]) -> Answer<RunningCommand> {
        if arguments.iter().any(|argument| argument.contains('\0')) {
            return Err(StatusCode::BadMessage.into());
        }
        let stream = self
            .runner
            .start(command_line(script, arguments), self.cancel.child_token())
            .await
            .map_err(failed)?;
        Ok(RunningCommand {
            stream,
            exit: None,
            errors: Vec::new(),
        })
    }

    async fn run(&self, script: &str, arguments: &[&str]) -> Answer<Vec<u8>> {
        let mut command = self.start(script, arguments).await?;
        let mut output = Vec::new();
        while let Some(bytes) = command.next_output().await? {
            output.extend(bytes);
        }
        command.check()?;
        Ok(output)
    }

    async fn attributes(&self, path: &str, follow_links: bool) -> Answer<FileAttributes> {
        let (test, option) = if follow_links {
            ("[ -e \"$1\" ]", "L")
        } else {
            ("[ -e \"$1\" ] || [ -L \"$1\" ]", "")
        };
        let script = format!(
            "{{ {test}; }} || exit {MISSING}; {LS_DATES}ls -lnd{option} $f \"$1\""
        );
        let output = self.run(&script, &[&safe_path(path)]).await?;
        listing::parse(&output)
            .pop()
            .map(|line| line.attributes)
            .ok_or_else(|| StatusCode::Failure.with_message("The output of ls is not readable"))
    }

    async fn list(&self, path: &str) -> Answer<VecDeque<File>> {
        // `ls` of BusyBox shows unusual letters as question marks, so the names come from the
        // shell itself. They end with a zero byte; an empty one ends the list.
        let script = format!(
            "[ -e \"$1\" ] || exit {MISSING}; cd \"$1\" || exit 1; [ -r . ] || exit {DENIED}; \
             printf '%s\\0' * .*; printf '\\0'; {LS_DATES}ls -lan $f"
        );
        let directory = safe_path(path);
        let output = self.run(&script, &[&directory]).await?;
        let (mut files, unclear) = listing::join(&output);
        for names in unclear.chunks(FILES_PER_COMMAND) {
            let script = format!(
                "cd \"$1\" || exit 1; shift; {LS_DATES}printf '\\0'; \
                 for n do ls -lnd $f \"$n\" 2>/dev/null; printf '\\0'; done"
            );
            let paths: Vec<String> = names.iter().map(|name| format!("./{name}")).collect();
            let mut arguments = vec![directory.as_str()];
            arguments.extend(paths.iter().map(String::as_str));
            let output = self.run(&script, &arguments).await?;
            files.extend(listing::parse_each(&output, names));
        }
        Ok(files
            .into_iter()
            .map(|(name, attributes)| File::new(name, attributes))
            .collect())
    }

    fn add(&mut self, id: u32, item: OpenItem) -> Handle {
        self.next_handle += 1;
        let handle = self.next_handle.to_string();
        self.open.insert(handle.clone(), item);
        Handle { id, handle }
    }

    fn path_of(&self, handle: &str) -> Answer<String> {
        match self.open.get(handle) {
            Some(OpenItem::Reader { path, .. } | OpenItem::Writer { path, .. }) => Ok(path.clone()),
            _ => Err(StatusCode::BadMessage.into()),
        }
    }

    async fn open_for_reading(&self, path: &str) -> Answer<()> {
        let script = format!(
            "[ -e \"$1\" ] || exit {MISSING}; \
             [ -d \"$1\" ] && {{ echo 'Is a directory' >&2; exit 1; }}; \
             [ -r \"$1\" ] || exit {DENIED}"
        );
        self.run(&script, &[path]).await.map(|_| ())
    }

    async fn open_for_writing(
        &self,
        path: &str,
        flags: OpenFlags,
        attributes: &FileAttributes,
    ) -> Answer<()> {
        let mut script = String::new();
        if let Some(mode) = attributes.permissions {
            script.push_str(&format!("umask {:03o}; ", !mode & 0o777));
        }
        if flags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE) {
            // With `set -C` the shell creates the file itself and never opens an existing one.
            script.push_str(&format!(
                "if [ -e \"$1\" ] || [ -L \"$1\" ]; then exit {EXISTS}; fi; set -C; : > \"$1\""
            ));
        } else {
            if !flags.contains(OpenFlags::CREATE) {
                script.push_str(&format!("[ -e \"$1\" ] || exit {MISSING}; "));
            }
            script.push_str("[ -d \"$1\" ] && { echo 'Is a directory' >&2; exit 1; }; ");
            script.push_str(if flags.contains(OpenFlags::TRUNCATE) {
                ": > \"$1\""
            } else {
                ": >> \"$1\""
            });
        }
        self.run(&script, &[path]).await.map(|_| ())
    }

    async fn start_reading(&self, path: &str, offset: u64) -> Answer<ReadStream> {
        let command = if offset == 0 {
            self.start("exec cat \"$1\"", &[path]).await?
        } else {
            let first = offset.saturating_add(1);
            self.start(&format!("exec tail -c +{first} \"$1\""), &[path])
                .await?
        };
        Ok(ReadStream {
            command,
            position: offset,
            buffer: VecDeque::new(),
            ended: false,
        })
    }

    /// Everything is written in order, so a new command continues at the end of the file. Another
    /// place would need a command that OpenWrt does not have.
    async fn start_writing(&self, path: &str, offset: Option<u64>) -> Answer<WriteStream> {
        let command = match offset {
            None => self.start("exec cat >> \"$1\"", &[path]).await?,
            Some(offset) => {
                let script = format!(
                    "set -f; set -- \"$1\" $(ls -lnL \"$1\"); \
                     [ \"$6\" = {offset} ] || {{ echo 'Only the end of a file can be written' >&2; \
                     exit 1; }}; exec cat >> \"$1\""
                );
                self.start(&script, &[path]).await?
            }
        };
        Ok(WriteStream {
            command,
            position: offset.unwrap_or(0),
        })
    }
}

/// Ends the input and waits until the command has written everything.
async fn finish_writing(stream: WriteStream) -> Answer<()> {
    let mut command = stream.command;
    // A command that failed has closed its input already; its exit code tells why.
    let _ = command.stream.close_stdin().await;
    while command.next_output().await?.is_some() {}
    command.check()
}

async fn read_part(stream: &mut ReadStream, length: usize) -> Answer<Vec<u8>> {
    while stream.buffer.len() < length && !stream.ended {
        match stream.command.next_output().await? {
            Some(bytes) => stream.buffer.extend(bytes),
            None => {
                stream.command.check()?;
                stream.ended = true;
            }
        }
    }
    let count = length.min(stream.buffer.len());
    stream.position += count as u64;
    Ok(stream.buffer.drain(..count).collect())
}

impl Handler for ShellFiles {
    type Error = StatusReply;

    fn unimplemented(&self) -> StatusReply {
        StatusCode::OpUnsupported.into()
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Answer<Version> {
        let mut version = Version::new();
        for extension in [POSIX_RENAME, FSYNC] {
            version
                .extensions
                .insert(extension.to_owned(), "1".to_owned());
        }
        Ok(version)
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        attributes: FileAttributes,
    ) -> Answer<Handle> {
        let path = safe_path(&filename);
        let item = if flags.contains(OpenFlags::WRITE) {
            self.open_for_writing(&path, flags, &attributes).await?;
            OpenItem::Writer {
                path,
                append: flags.contains(OpenFlags::APPEND),
                stream: None,
            }
        } else {
            self.open_for_reading(&path).await?;
            OpenItem::Reader { path, stream: None }
        };
        Ok(self.add(id, item))
    }

    async fn close(&mut self, id: u32, handle: String) -> Answer<Status> {
        match self.open.remove(&handle) {
            None => Err(StatusCode::BadMessage.into()),
            Some(OpenItem::Writer {
                stream: Some(stream),
                ..
            }) => finish_writing(stream).await.map(|()| done(id)),
            // Dropping a reader stops its command.
            Some(_) => Ok(done(id)),
        }
    }

    async fn read(&mut self, id: u32, handle: String, offset: u64, length: u32) -> Answer<Data> {
        let Some(OpenItem::Reader { path, stream }) = self.open.get_mut(&handle) else {
            return Err(StatusCode::BadMessage.into());
        };
        let (path, running) = (path.clone(), stream.take());
        let mut running = match running {
            Some(running) if running.position == offset => running,
            other => {
                drop(other);
                self.start_reading(&path, offset).await?
            }
        };
        let data = read_part(&mut running, length as usize).await?;
        if let Some(OpenItem::Reader { stream, .. }) = self.open.get_mut(&handle) {
            *stream = Some(running);
        }
        if data.is_empty() && length > 0 {
            return Err(StatusCode::Eof.into());
        }
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Answer<Status> {
        let Some(OpenItem::Writer {
            path,
            append,
            stream,
        }) = self.open.get_mut(&handle)
        else {
            return Err(StatusCode::BadMessage.into());
        };
        let (path, append, running) = (path.clone(), *append, stream.take());
        let mut running = match running {
            Some(running) if append || running.position == offset => running,
            other => {
                if let Some(running) = other {
                    finish_writing(running).await?;
                }
                self.start_writing(&path, (!append).then_some(offset))
                    .await?
            }
        };
        let length = data.len() as u64;
        if running.command.stream.write_stdin(&data).await.is_err() {
            // The command ended early; its message says more than the broken pipe.
            finish_writing(running).await?;
            return Err(StatusCode::Failure.into());
        }
        running.position += length;
        if let Some(OpenItem::Writer { stream, .. }) = self.open.get_mut(&handle) {
            *stream = Some(running);
        }
        Ok(done(id))
    }

    async fn lstat(&mut self, id: u32, path: String) -> Answer<Attrs> {
        let attrs = self.attributes(&path, false).await?;
        Ok(Attrs { id, attrs })
    }

    async fn stat(&mut self, id: u32, path: String) -> Answer<Attrs> {
        let attrs = self.attributes(&path, true).await?;
        Ok(Attrs { id, attrs })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Answer<Attrs> {
        let path = self.path_of(&handle)?;
        self.stat(id, path).await
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: String,
        attributes: FileAttributes,
    ) -> Answer<Status> {
        let mut script = format!("[ -e \"$1\" ] || exit {MISSING}");
        if let Some(size) = attributes.size {
            // `dd` cuts the file at the place where it starts to write, and then writes nothing.
            script.push_str(&format!(
                "; dd if=/dev/null of=\"$1\" bs=1 seek={size} 2>/dev/null || \
                 {{ : >> \"$1\"; exit 1; }}"
            ));
        }
        if let (Some(user), Some(group)) = (attributes.uid, attributes.gid) {
            script.push_str(&format!("; chown {user}:{group} \"$1\" || exit 1"));
        }
        if let Some(mode) = attributes.permissions {
            script.push_str(&format!("; chmod {:o} \"$1\" || exit 1", mode & 0o7777));
        }
        if let Some(seconds) = attributes.mtime {
            script.push_str(&format!("; touch -d @{seconds} \"$1\" || exit 1"));
        }
        self.run(&script, &[&safe_path(&path)]).await?;
        Ok(done(id))
    }

    async fn fsetstat(
        &mut self,
        id: u32,
        handle: String,
        attributes: FileAttributes,
    ) -> Answer<Status> {
        let path = self.path_of(&handle)?;
        self.setstat(id, path, attributes).await
    }

    async fn opendir(&mut self, id: u32, path: String) -> Answer<Handle> {
        let files = self.list(&path).await?;
        Ok(self.add(id, OpenItem::Directory(files)))
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Answer<Name> {
        let Some(OpenItem::Directory(files)) = self.open.get_mut(&handle) else {
            return Err(StatusCode::BadMessage.into());
        };
        if files.is_empty() {
            return Err(StatusCode::Eof.into());
        }
        let count = files.len().min(NAMES_PER_ANSWER);
        Ok(Name {
            id,
            files: files.drain(..count).collect(),
        })
    }

    async fn remove(&mut self, id: u32, path: String) -> Answer<Status> {
        let script = format!(
            "[ -e \"$1\" ] || [ -L \"$1\" ] || exit {MISSING}; \
             if [ -d \"$1\" ] && [ ! -L \"$1\" ]; then echo 'Is a directory' >&2; exit 1; fi; \
             rm -f \"$1\""
        );
        self.run(&script, &[&safe_path(&path)]).await?;
        Ok(done(id))
    }

    async fn mkdir(&mut self, id: u32, path: String, _: FileAttributes) -> Answer<Status> {
        let script = format!(
            "if [ -e \"$1\" ] || [ -L \"$1\" ]; then exit {EXISTS}; fi; mkdir \"$1\""
        );
        self.run(&script, &[&safe_path(&path)]).await?;
        Ok(done(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Answer<Status> {
        let script = format!("[ -e \"$1\" ] || exit {MISSING}; rmdir \"$1\"");
        self.run(&script, &[&safe_path(&path)]).await?;
        Ok(done(id))
    }

    async fn realpath(&mut self, id: u32, path: String) -> Answer<Name> {
        // `readlink -f` fails for a name that does not exist yet; its folder is enough then.
        let script = format!(
            "r=$(readlink -f \"$1\" 2>/dev/null) && [ -n \"$r\" ] && {{ printf '%s' \"$r\"; exit 0; }}; \
             if [ -d \"$1\" ]; then cd \"$1\" && r=$(pwd -P) && printf '%s' \"$r\"; exit; fi; \
             d=$(dirname \"$1\"); [ -d \"$d\" ] || exit {MISSING}; \
             n=$(basename \"$1\"); cd \"$d\" && r=$(pwd -P) && printf '%s' \"${{r%/}}/$n\""
        );
        let output = self.run(&script, &[&safe_path(&path)]).await?;
        self.one_name(id, output)
    }

    async fn readlink(&mut self, id: u32, path: String) -> Answer<Name> {
        let script = format!("[ -L \"$1\" ] || exit {MISSING}; r=$(readlink \"$1\") && printf '%s' \"$r\"");
        let output = self.run(&script, &[&safe_path(&path)]).await?;
        self.one_name(id, output)
    }

    /// The target comes first, as OpenSSH and so all clients have it.
    async fn symlink(&mut self, id: u32, target: String, link: String) -> Answer<Status> {
        let script = format!(
            "if [ -e \"$1\" ] || [ -L \"$1\" ]; then exit {EXISTS}; fi; ln -s -- \"$2\" \"$1\""
        );
        self.run(&script, &[&safe_path(&link), &target]).await?;
        Ok(done(id))
    }

    async fn rename(&mut self, id: u32, from: String, to: String) -> Answer<Status> {
        let script = format!(
            "[ -e \"$1\" ] || [ -L \"$1\" ] || exit {MISSING}; \
             if [ -e \"$2\" ] || [ -L \"$2\" ]; then exit {EXISTS}; fi; mv \"$1\" \"$2\""
        );
        self.run(&script, &[&safe_path(&from), &safe_path(&to)])
            .await?;
        Ok(done(id))
    }

    async fn extended(&mut self, id: u32, request: String, data: Vec<u8>) -> Answer<Packet> {
        let mut rest = data.as_slice();
        match request.as_str() {
            POSIX_RENAME => {
                let (from, to) = (take_string(&mut rest)?, take_string(&mut rest)?);
                // `mv` would put the file into a folder with that name.
                let script = format!(
                    "[ -e \"$1\" ] || [ -L \"$1\" ] || exit {MISSING}; \
                     [ -d \"$2\" ] && exit {EXISTS}; mv -f \"$1\" \"$2\""
                );
                self.run(&script, &[&safe_path(&from), &safe_path(&to)])
                    .await?;
                Ok(Packet::Status(done(id)))
            }
            FSYNC => {
                let handle = take_string(&mut rest)?;
                let Some(OpenItem::Writer { stream, .. }) = self.open.get_mut(&handle) else {
                    return Err(StatusCode::BadMessage.into());
                };
                // The next write starts another command at the end of the file.
                if let Some(stream) = stream.take() {
                    finish_writing(stream).await?;
                }
                Ok(Packet::Status(done(id)))
            }
            _ => Err(StatusCode::OpUnsupported.into()),
        }
    }
}

impl ShellFiles {
    fn one_name(&self, id: u32, output: Vec<u8>) -> Answer<Name> {
        let name = String::from_utf8(output)
            .map_err(|_| StatusCode::Failure.with_message("The name is not valid UTF-8"))?;
        if name.is_empty() {
            return Err(StatusCode::Failure.into());
        }
        Ok(Name {
            id,
            files: vec![File::dummy(name)],
        })
    }
}

/// A string of the SFTP protocol: four bytes of length, then the text.
fn take_string(rest: &mut &[u8]) -> Answer<String> {
    let bad = || StatusReply::from(StatusCode::BadMessage);
    let (length, tail) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
    let length = u32::from_be_bytes(*length) as usize;
    let (text, tail) = tail.split_at_checked(length).ok_or_else(bad)?;
    *rest = tail;
    String::from_utf8(text.to_vec()).map_err(|_| bad())
}

#[cfg(all(test, unix))]
#[path = "../../tests/unit/sftp_over_shell.rs"]
mod tests;
