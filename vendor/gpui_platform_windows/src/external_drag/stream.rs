//! Modified for Dustterm and Dustterm

use std::{
    ffi::c_void,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use gpui::ExternalFileDragOwner;
use windows::{
    Win32::{
        Foundation::{
            E_FAIL, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_FILENOTFOUND, STG_E_INVALIDFLAG,
            STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER, STG_E_READFAULT, STG_E_SEEKERROR,
            STG_E_WRITEFAULT,
        },
        System::Com::{
            ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATFLAG_NONAME,
            STATSTG, STGC, STGM_READ, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END,
            STREAM_SEEK_SET,
        },
    },
    core::{HRESULT, Ref, Result as WinResult, implement},
};

struct StreamLease(Arc<AtomicUsize>);

impl StreamLease {
    fn acquire(streams: Arc<AtomicUsize>) -> WinResult<Self> {
        streams
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
        Ok(Self(streams))
    }
}

impl Drop for StreamLease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[implement(IStream)]
struct FileStream {
    cursor: Mutex<u64>,
    file: Arc<Mutex<File>>,
    owner: Arc<dyn ExternalFileDragOwner>,
    activity: Arc<AtomicU64>,
    lease: StreamLease,
}

pub(super) fn open_stream(
    path: &Path,
    owner: Arc<dyn ExternalFileDragOwner>,
    streams: Arc<AtomicUsize>,
    activity: Arc<AtomicU64>,
) -> WinResult<IStream> {
    let file = File::open(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => windows::core::Error::from(STG_E_FILENOTFOUND),
        std::io::ErrorKind::PermissionDenied => windows::core::Error::from(STG_E_ACCESSDENIED),
        _ => windows::core::Error::from(STG_E_READFAULT),
    })?;
    let metadata = file
        .metadata()
        .map_err(|_| windows::core::Error::from(STG_E_READFAULT))?;
    if !metadata.is_file() {
        return Err(STG_E_INVALIDFUNCTION.into());
    }
    make_stream(Arc::new(Mutex::new(file)), 0, owner, streams, activity)
}

fn make_stream(
    file: Arc<Mutex<File>>,
    cursor: u64,
    owner: Arc<dyn ExternalFileDragOwner>,
    streams: Arc<AtomicUsize>,
    activity: Arc<AtomicU64>,
) -> WinResult<IStream> {
    let lease = StreamLease::acquire(streams)?;
    Ok(FileStream {
        cursor: Mutex::new(cursor),
        file,
        owner,
        activity,
        lease,
    }
    .into())
}

#[allow(non_snake_case)]
impl ISequentialStream_Impl for FileStream_Impl {
    fn Read(&self, destination: *mut c_void, requested: u32, bytes_read: *mut u32) -> HRESULT {
        if !bytes_read.is_null() {
            unsafe { bytes_read.write(0) };
        }
        if requested == 0 {
            return S_OK;
        }
        if destination.is_null() || (requested as u64) > isize::MAX as u64 {
            return STG_E_INVALIDPOINTER;
        }
        // SAFETY: ISequentialStream::Read requires a writable buffer of requested bytes.
        let buffer =
            unsafe { std::slice::from_raw_parts_mut(destination.cast::<u8>(), requested as usize) };
        let mut cursor = match self.cursor.lock() {
            Ok(cursor) => cursor,
            Err(_) => return STG_E_READFAULT,
        };
        let mut file = match self.file.lock() {
            Ok(file) => file,
            Err(_) => return STG_E_READFAULT,
        };
        if file.seek(SeekFrom::Start(*cursor)).is_err() {
            return STG_E_SEEKERROR;
        }
        let mut completed = 0usize;
        let mut failure = None;
        while completed < buffer.len() {
            let end = buffer.len().min(completed.saturating_add(64 * 1024));
            match file.read(&mut buffer[completed..end]) {
                Ok(0) => break,
                Ok(count) => {
                    completed += count;
                    self.activity.fetch_add(count as u64, Ordering::Relaxed);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    failure = Some(STG_E_READFAULT);
                    break;
                }
            }
        }
        if !bytes_read.is_null() {
            unsafe { bytes_read.write(completed as u32) };
        }
        match cursor.checked_add(completed as u64) {
            Some(position) if position <= i64::MAX as u64 => *cursor = position,
            _ => return STG_E_SEEKERROR,
        }
        if let Some(failure) = failure {
            failure
        } else if completed == buffer.len() {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Write(&self, _: *const c_void, _: u32, bytes_written: *mut u32) -> HRESULT {
        if !bytes_written.is_null() {
            unsafe { bytes_written.write(0) };
        }
        STG_E_ACCESSDENIED
    }
}

#[allow(non_snake_case)]
impl IStream_Impl for FileStream_Impl {
    fn Seek(&self, displacement: i64, origin: STREAM_SEEK, output: *mut u64) -> WinResult<()> {
        let mut cursor = self
            .cursor
            .lock()
            .map_err(|_| windows::core::Error::from(STG_E_SEEKERROR))?;
        let base = match origin {
            STREAM_SEEK_SET => 0_i128,
            STREAM_SEEK_CUR => i128::from(*cursor),
            STREAM_SEEK_END => {
                let file = self
                    .file
                    .lock()
                    .map_err(|_| windows::core::Error::from(STG_E_SEEKERROR))?;
                i128::from(
                    file.metadata()
                        .map_err(|_| windows::core::Error::from(STG_E_SEEKERROR))?
                        .len(),
                )
            }
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let position = base + i128::from(displacement);
        if position < 0 {
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        if position > i128::from(i64::MAX) {
            return Err(STG_E_SEEKERROR.into());
        }
        *cursor = position as u64;
        if !output.is_null() {
            unsafe { output.write(*cursor) };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> WinResult<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        destination: Ref<'_, IStream>,
        requested: u64,
        bytes_read: *mut u64,
        bytes_written: *mut u64,
    ) -> WinResult<()> {
        let mut total_read = 0_u64;
        let mut total_written = 0_u64;
        let result = (|| -> WinResult<()> {
            let destination = destination
                .as_ref()
                .ok_or_else(|| windows::core::Error::from(STG_E_INVALIDPOINTER))?;
            let mut buffer = [0_u8; 64 * 1024];
            while total_read < requested {
                let amount = (requested - total_read).min(buffer.len() as u64) as u32;
                let mut count = 0_u32;
                let status = self.Read(buffer.as_mut_ptr().cast(), amount, &mut count);
                total_read += u64::from(count);
                status.ok()?;
                if count == 0 {
                    break;
                }
                let mut written = 0_usize;
                while written < count as usize {
                    let remaining = count - written as u32;
                    let mut partial = 0_u32;
                    // SAFETY: buffer covers the requested unread bytes for this synchronous call.
                    let result = unsafe {
                        destination.Write(
                            buffer[written..count as usize].as_ptr().cast(),
                            remaining,
                            Some(&mut partial),
                        )
                    };
                    if partial > remaining {
                        return Err(STG_E_WRITEFAULT.into());
                    }
                    total_written += u64::from(partial);
                    if partial != 0 {
                        self.activity
                            .fetch_add(u64::from(partial), Ordering::Relaxed);
                    }
                    result.ok()?;
                    if partial == 0 {
                        return Err(STG_E_WRITEFAULT.into());
                    }
                    written += partial as usize;
                }
                if status == S_FALSE {
                    break;
                }
            }
            Ok(())
        })();
        if !bytes_read.is_null() {
            unsafe { bytes_read.write(total_read) };
        }
        if !bytes_written.is_null() {
            unsafe { bytes_written.write(total_written) };
        }
        result
    }

    fn Commit(&self, _: &STGC) -> WinResult<()> {
        Ok(())
    }

    fn Revert(&self) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, output: *mut STATSTG, flags: &STATFLAG) -> WinResult<()> {
        if output.is_null() {
            return Err(STG_E_INVALIDPOINTER.into());
        }
        if flags.0 != 0 && *flags != STATFLAG_NONAME {
            return Err(STG_E_INVALIDFLAG.into());
        }
        let file = self
            .file
            .lock()
            .map_err(|_| windows::core::Error::from(STG_E_READFAULT))?;
        let size = file
            .metadata()
            .map_err(|_| windows::core::Error::from(STG_E_READFAULT))?
            .len();
        let stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: size,
            grfMode: STGM_READ,
            ..Default::default()
        };
        unsafe { output.write(stat) };
        Ok(())
    }

    fn Clone(&self) -> WinResult<IStream> {
        let cursor = *self
            .cursor
            .lock()
            .map_err(|_| windows::core::Error::from(STG_E_SEEKERROR))?;
        make_stream(
            self.file.clone(),
            cursor,
            self.owner.clone(),
            self.lease.0.clone(),
            self.activity.clone(),
        )
    }
}

#[cfg(test)]
#[path = "../../tests/unit/external_drag_stream.rs"]
mod tests;
