use super::WinChild;
use crate::cmdbuilder::CommandBuilder;
use crate::win::procthreadattr::ProcThreadAttributeList;
use anyhow::{ensure, Error};
use filedescriptor::{FileDescriptor, OwnedHandle};
use lazy_static::lazy_static;
use shared_library::{dynamic_library::DynamicLibrary, LoadingError};
use std::io::Error as IoError;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle};
use std::path::Path;
use std::sync::Mutex;
use std::{mem, ptr};
use winapi::shared::minwindef::DWORD;
use winapi::shared::winerror::{HRESULT, S_OK};
use winapi::um::handleapi::*;
use winapi::um::jobapi2::AssignProcessToJobObject;
use winapi::um::processthreadsapi::*;
use winapi::um::synchapi::WaitForSingleObject;
use winapi::um::winbase::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, WAIT_OBJECT_0,
};
use winapi::um::wincon::COORD;
use winapi::um::winnt::HANDLE;

pub type HPCON = HANDLE;

pub const PSUEDOCONSOLE_INHERIT_CURSOR: DWORD = 0x1;
pub const PSEUDOCONSOLE_RESIZE_QUIRK: DWORD = 0x2;
pub const PSEUDOCONSOLE_WIN32_INPUT_MODE: DWORD = 0x4;
#[allow(dead_code)]
pub const PSEUDOCONSOLE_PASSTHROUGH_MODE: DWORD = 0x8;

type CreatePseudoConsoleFn =
    unsafe extern "system" fn(COORD, HANDLE, HANDLE, DWORD, *mut HPCON) -> HRESULT;
type ResizePseudoConsoleFn = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
type ClosePseudoConsoleFn = unsafe extern "system" fn(HPCON);
type ReleasePseudoConsoleFn = unsafe extern "system" fn(HPCON) -> HRESULT;

#[allow(non_snake_case)]
struct ConPtyFuncs {
    _library_guard: DynamicLibrary,
    CreatePseudoConsole: CreatePseudoConsoleFn,
    ResizePseudoConsole: ResizePseudoConsoleFn,
    ClosePseudoConsole: ClosePseudoConsoleFn,
    ReleasePseudoConsole: Option<ReleasePseudoConsoleFn>,
}

impl ConPtyFuncs {
    fn open(path: &Path) -> Result<Self, LoadingError> {
        let library = DynamicLibrary::open(Some(path))
            .map_err(|descr| LoadingError::LibraryNotFound { descr })?;
        let create_symbol =
            unsafe { library.symbol::<()>("CreatePseudoConsole") }.map_err(|_| {
                LoadingError::SymbolNotFound {
                    symbol: "CreatePseudoConsole",
                }
            })?;
        let resize_symbol =
            unsafe { library.symbol::<()>("ResizePseudoConsole") }.map_err(|_| {
                LoadingError::SymbolNotFound {
                    symbol: "ResizePseudoConsole",
                }
            })?;
        let close_symbol = unsafe { library.symbol::<()>("ClosePseudoConsole") }.map_err(|_| {
            LoadingError::SymbolNotFound {
                symbol: "ClosePseudoConsole",
            }
        })?;
        let release_symbol = unsafe { library.symbol::<()>("ReleasePseudoConsole") }.ok();

        // SAFETY: Every address comes from the module held by `_library_guard` and is declared with
        // its Win32 ABI.
        let create =
            unsafe { std::mem::transmute::<*mut (), CreatePseudoConsoleFn>(create_symbol) };
        // SAFETY: As above; the signature matches the ConPTY API.
        let resize =
            unsafe { std::mem::transmute::<*mut (), ResizePseudoConsoleFn>(resize_symbol) };
        // SAFETY: As above; the signature matches the ConPTY API.
        let close = unsafe { std::mem::transmute::<*mut (), ClosePseudoConsoleFn>(close_symbol) };
        // SAFETY: Release is optional; if present, it comes from the module that created the HPCON.
        let release = release_symbol.map(|symbol| unsafe {
            std::mem::transmute::<*mut (), ReleasePseudoConsoleFn>(symbol)
        });

        Ok(Self {
            _library_guard: library,
            CreatePseudoConsole: create,
            ResizePseudoConsole: resize,
            ClosePseudoConsole: close,
            ReleasePseudoConsole: release,
        })
    }
}

fn load_conpty() -> ConPtyFuncs {
    // If the kernel doesn't export these functions then their system is
    // too old and we cannot run.
    let kernel = ConPtyFuncs::open(Path::new("kernel32.dll")).expect(
        "this system does not support conpty.  Windows 10 October 2018 or newer is required",
    );

    // We prefer to use a sideloaded conpty.dll and openconsole.exe host deployed
    // alongside the application.  We check for this after checking for kernel
    // support so that we don't try to proceed and do something crazy.
    if let Ok(sideloaded) = ConPtyFuncs::open(Path::new("conpty.dll")) {
        sideloaded
    } else {
        kernel
    }
}

lazy_static! {
    static ref CONPTY: ConPtyFuncs = load_conpty();
}

pub struct PsuedoCon {
    con: HPCON,
    released: bool,
}

unsafe impl Send for PsuedoCon {}
unsafe impl Sync for PsuedoCon {}

impl Drop for PsuedoCon {
    fn drop(&mut self) {
        unsafe { (CONPTY.ClosePseudoConsole)(self.con) };
    }
}

impl PsuedoCon {
    pub fn new(size: COORD, input: FileDescriptor, output: FileDescriptor) -> Result<Self, Error> {
        let mut con: HPCON = INVALID_HANDLE_VALUE;
        let result = unsafe {
            (CONPTY.CreatePseudoConsole)(
                size,
                input.as_raw_handle() as _,
                output.as_raw_handle() as _,
                PSUEDOCONSOLE_INHERIT_CURSOR
                    | PSEUDOCONSOLE_RESIZE_QUIRK
                    | PSEUDOCONSOLE_WIN32_INPUT_MODE,
                &mut con,
            )
        };
        ensure!(
            result == S_OK,
            "failed to create psuedo console: HRESULT {}",
            result
        );
        Ok(Self {
            con,
            released: false,
        })
    }

    pub fn release_after_child_exit(&mut self) -> Result<bool, Error> {
        if self.released {
            return Ok(true);
        }
        let Some(release) = CONPTY.ReleasePseudoConsole else {
            return Ok(false);
        };
        let result = unsafe { release(self.con) };
        ensure!(
            result == S_OK,
            "failed to release pseudo console: HRESULT {}",
            result
        );
        self.released = true;
        Ok(true)
    }

    pub fn resize(&self, size: COORD) -> Result<(), Error> {
        let result = unsafe { (CONPTY.ResizePseudoConsole)(self.con, size) };
        ensure!(
            result == S_OK,
            "failed to resize console to {}x{}: HRESULT: {}",
            size.X,
            size.Y,
            result
        );
        Ok(())
    }

    pub fn spawn_command(&self, cmd: CommandBuilder) -> anyhow::Result<WinChild> {
        self.spawn_command_with_job(cmd, None)
    }

    pub fn spawn_command_in_job(
        &self,
        cmd: CommandBuilder,
        job: BorrowedHandle<'_>,
    ) -> anyhow::Result<WinChild> {
        self.spawn_command_with_job(cmd, Some(job))
    }

    fn spawn_command_with_job(
        &self,
        cmd: CommandBuilder,
        job: Option<BorrowedHandle<'_>>,
    ) -> anyhow::Result<WinChild> {
        let suspended = if job.is_some() && !cmd.is_default_prog() {
            let (exe, _) = cmd.cmdline()?;
            super::launcher::is_app_execution_alias(&exe)?
        } else {
            false
        };
        let pi = self.create_process(&cmd, job.filter(|_| !suspended), suspended)?;
        // SAFETY: successful CreateProcessW returned these two independently owned handles.
        let main_thread = unsafe { OwnedHandle::from_raw_handle(pi.hThread as _) };
        let proc = unsafe { OwnedHandle::from_raw_handle(pi.hProcess as _) };
        if suspended {
            let Some(job) = job else {
                Self::discard_suspended_process(pi.hProcess)?;
                anyhow::bail!("Suspended process has no Job owner");
            };
            // SAFETY: both handles remain owned throughout assignment; the main thread is suspended.
            if unsafe { AssignProcessToJobObject(job.as_raw_handle() as _, pi.hProcess) } == 0 {
                let error = IoError::last_os_error();
                Self::discard_suspended_process(pi.hProcess)?;
                return Err(Error::new(error).context("AssignProcessToJobObject failed"));
            }
            // SAFETY: the child is already owned by the kill-on-close Job before its first instruction.
            if unsafe { ResumeThread(main_thread.as_raw_handle() as _) } == u32::MAX {
                let error = IoError::last_os_error();
                Self::discard_suspended_process(pi.hProcess)?;
                return Err(Error::new(error).context("ResumeThread failed"));
            }
        }
        Ok(WinChild {
            proc: Mutex::new(proc),
        })
    }

    fn discard_suspended_process(process: HANDLE) -> anyhow::Result<()> {
        // SAFETY: caller owns a PROCESS_INFORMATION handle with termination and synchronize rights.
        let terminated = unsafe { TerminateProcess(process, 1) };
        let error = IoError::last_os_error();
        let waited = unsafe { WaitForSingleObject(process, 5_000) };
        if waited != WAIT_OBJECT_0 {
            if terminated == 0 {
                return Err(Error::new(error).context("Terminate suspended process failed"));
            }
            anyhow::bail!("Waiting for suspended process cleanup failed");
        }
        Ok(())
    }

    fn create_process(
        &self,
        cmd: &CommandBuilder,
        job: Option<BorrowedHandle<'_>>,
        suspended: bool,
    ) -> anyhow::Result<PROCESS_INFORMATION> {
        let mut si: STARTUPINFOEXW = unsafe { mem::zeroed() };
        si.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = ptr::null_mut();
        si.StartupInfo.hStdOutput = ptr::null_mut();
        si.StartupInfo.hStdError = ptr::null_mut();
        let mut attrs = ProcThreadAttributeList::with_capacity(if job.is_some() { 2 } else { 1 })?;
        attrs.set_pty(self.con)?;
        if let Some(job) = job.as_ref() {
            attrs.set_job(job)?;
        }
        si.lpAttributeList = attrs.as_mut_ptr();

        let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };

        let (mut exe, mut cmdline) = cmd.cmdline()?;

        let cwd = cmd.current_directory();

        let res = unsafe {
            CreateProcessW(
                exe.as_mut_slice().as_mut_ptr(),
                cmdline.as_mut_slice().as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_UNICODE_ENVIRONMENT
                    | if suspended { CREATE_SUSPENDED } else { 0 },
                cmd.environment_block().as_mut_slice().as_mut_ptr() as *mut _,
                cwd.as_ref()
                    .map(|c| c.as_slice().as_ptr())
                    .unwrap_or(ptr::null()),
                &mut si.StartupInfo,
                &mut pi,
            )
        };
        if res == 0 {
            return Err(Error::new(IoError::last_os_error()).context("CreateProcessW failed"));
        }

        Ok(pi)
    }
}
