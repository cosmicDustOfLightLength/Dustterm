//! Starts child processes that can be ended as a group.

use std::{
    future::Future,
    io,
    pin::Pin,
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ProcessSpawnOptions {
    pub(crate) kill_on_drop: bool,
    pub(crate) windows_creation_flags: u32,
}

pub(crate) struct ManagedTokioChild {
    inner: Box<dyn process_wrap::tokio::ChildWrapper>,
    kill_on_drop: bool,
    reaped: Arc<AtomicBool>,
}

impl Drop for ManagedTokioChild {
    fn drop(&mut self) {
        if self.kill_on_drop && !self.reaped.load(Ordering::Acquire) {
            let _ = self.inner.start_kill();
        }
    }
}

impl super::ProcessTreeGuard {
    pub(crate) fn spawn_tokio(
        command: tokio::process::Command,
        options: ProcessSpawnOptions,
    ) -> io::Result<ManagedTokioChild> {
        #[cfg(unix)]
        {
            let mut wrapped = process_wrap::tokio::CommandWrap::from(command);
            wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
            if options.kill_on_drop {
                wrapped.wrap(process_wrap::tokio::KillOnDrop);
            }
            wrapped.spawn().map(|inner| ManagedTokioChild {
                inner,
                kill_on_drop: options.kill_on_drop,
                reaped: Arc::new(AtomicBool::new(false)),
            })
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{
                CREATE_BREAKAWAY_FROM_JOB, CREATE_SUSPENDED, PROCESS_CREATION_FLAGS,
            };

            validate_windows_creation_flags(
                options.windows_creation_flags,
                CREATE_BREAKAWAY_FROM_JOB.0 | CREATE_SUSPENDED.0,
            )?;

            let mut wrapped = process_wrap::tokio::CommandWrap::from(command);
            wrapped.wrap(process_wrap::tokio::CreationFlags(PROCESS_CREATION_FLAGS(
                options.windows_creation_flags,
            )));
            wrapped.wrap(process_wrap::tokio::JobObject);
            if options.kill_on_drop {
                wrapped.wrap(process_wrap::tokio::KillOnDrop);
            }
            wrapped.spawn().map(|inner| ManagedTokioChild {
                inner,
                kill_on_drop: options.kill_on_drop,
                reaped: Arc::new(AtomicBool::new(false)),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (command, options);
            Err(unsupported_platform())
        }
    }
}

impl ManagedTokioChild {

    pub(crate) fn stdin(&mut self) -> &mut Option<tokio::process::ChildStdin> {
        self.inner.stdin()
    }

    pub(crate) fn stdout(&mut self) -> &mut Option<tokio::process::ChildStdout> {
        self.inner.stdout()
    }

    pub(crate) fn stderr(&mut self) -> &mut Option<tokio::process::ChildStderr> {
        self.inner.stderr()
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.inner.try_wait()?;
        if status.is_some() {
            self.reaped.store(true, Ordering::Release);
        }
        Ok(status)
    }

    pub(crate) fn wait(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = io::Result<ExitStatus>> + Send + '_>> {
        let reaped = Arc::clone(&self.reaped);
        Box::pin(async move {
            let result = self.inner.wait().await;
            if result.is_ok() {
                reaped.store(true, Ordering::Release);
            }
            result
        })
    }

    #[cfg(windows)]
    pub(crate) fn start_kill_tree(&mut self) -> io::Result<()> {
        start_kill_tokio(&mut *self.inner)
    }

    pub(crate) async fn terminate_tree_until(
        &mut self,
        deadline: tokio::time::Instant,
    ) -> io::Result<()> {
        #[cfg(unix)]
        let result = terminate_tokio_process_group(&mut *self.inner, deadline).await;
        #[cfg(windows)]
        let result = {
            let _ = deadline;
            self.start_kill_tree()
        };
        #[cfg(not(any(unix, windows)))]
        let result = {
            let _ = deadline;
            Err(unsupported_platform())
        };
        if result.is_ok() {
            let _ = self.try_wait();
        }
        result
    }
}

#[cfg(unix)]
async fn terminate_tokio_process_group(
    child: &mut dyn process_wrap::tokio::ChildWrapper,
    deadline: tokio::time::Instant,
) -> io::Result<()> {
    match child.signal(libc::SIGHUP) {
        Ok(()) => {}
        Err(error) if process_group_is_gone(&error) => return Ok(()),
        Err(error) => return Err(error),
    }

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let grace = remaining.min(super::PROCESS_GROUP_GRACE);
    if !grace.is_zero() {
        tokio::time::sleep(grace).await;
    }
    if matches!(child.try_wait(), Ok(Some(_))) {
        return Ok(());
    }
    start_kill_tokio(child)
}

#[cfg(unix)]
fn process_group_is_gone(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ESRCH) | Some(libc::EPERM))
}

fn start_kill_tokio(child: &mut dyn process_wrap::tokio::ChildWrapper) -> io::Result<()> {
    match child.start_kill() {
        Ok(()) => Ok(()),
        #[cfg(unix)]
        Err(error) if process_group_is_gone(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(not(any(unix, windows)))]
fn unsupported_platform() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "managed process-tree spawning is unsupported on this platform",
    )
}

#[cfg(windows)]
fn validate_windows_creation_flags(flags: u32, forbidden: u32) -> io::Result<()> {
    if flags & forbidden != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows process flags cannot request breakaway or explicit suspension",
        ));
    }
    Ok(())
}
