//! A page of memory for the open vault key that does not reach the disk: neither through the page
//! file nor through a crash report. Hibernation still writes the whole memory.

use std::{fmt, io, ptr::NonNull};

use zeroize::Zeroize as _;

const KEY_BYTES: usize = 32;

/// 32 secret bytes alone in their page.
pub(crate) struct LockedKey {
    page: NonNull<u8>,
    size: usize,
}

// SAFETY: the page belongs only to this value and is never written after `new`.
unsafe impl Send for LockedKey {}
// SAFETY: as above; shared access only reads.
unsafe impl Sync for LockedKey {}

impl LockedKey {
    pub(crate) fn new(key: &[u8; KEY_BYTES]) -> io::Result<Self> {
        let size = system::page_size().max(KEY_BYTES);
        let page = system::allocate(size)?;
        let locked = Self { page, size };
        // Without the protection the vault still works, as it did before.
        if let Err(error) = system::keep_in_memory(page, size) {
            tracing::warn!(event = "VAULT_KEY_MEMORY_NOT_LOCKED", %error);
        }
        if let Err(error) = system::leave_out_of_reports(page, size) {
            tracing::warn!(event = "VAULT_KEY_MEMORY_IN_REPORTS", %error);
        }
        // SAFETY: the new page is writable, larger than the key and does not overlap it.
        unsafe { page.as_ptr().copy_from_nonoverlapping(key.as_ptr(), KEY_BYTES) };
        Ok(locked)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        // SAFETY: `new` wrote these bytes and the page lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.page.as_ptr(), KEY_BYTES) }
    }
}

impl Drop for LockedKey {
    fn drop(&mut self) {
        // SAFETY: nobody else can use the page any more; it is still allocated and writable.
        unsafe { std::slice::from_raw_parts_mut(self.page.as_ptr(), self.size) }.zeroize();
        system::free(self.page, self.size);
    }
}

impl fmt::Debug for LockedKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LockedKey(..)")
    }
}

#[cfg(windows)]
mod system {
    use std::{io, ptr::NonNull};

    use windows_sys::Win32::System::{
        ErrorReporting::{WerRegisterExcludedMemoryBlock, WerUnregisterExcludedMemoryBlock},
        Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
            VirtualLock, VirtualUnlock,
        },
    };

    pub(super) fn page_size() -> usize {
        // The page size of every Windows this program runs on.
        4096
    }

    pub(super) fn allocate(size: usize) -> io::Result<NonNull<u8>> {
        // SAFETY: a new block at an address chosen by the system.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        NonNull::new(page.cast()).ok_or_else(io::Error::last_os_error)
    }

    pub(super) fn keep_in_memory(page: NonNull<u8>, size: usize) -> io::Result<()> {
        // SAFETY: the block comes from `allocate` with the same size.
        if unsafe { VirtualLock(page.as_ptr().cast(), size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn leave_out_of_reports(page: NonNull<u8>, size: usize) -> io::Result<()> {
        // SAFETY: only the address is remembered; `free` removes it again.
        let result = unsafe { WerRegisterExcludedMemoryBlock(page.as_ptr().cast(), size as u32) };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        Ok(())
    }

    pub(super) fn free(page: NonNull<u8>, size: usize) {
        // SAFETY: the block comes from `allocate` and is not used after this.
        unsafe {
            WerUnregisterExcludedMemoryBlock(page.as_ptr().cast());
            VirtualUnlock(page.as_ptr().cast(), size);
            VirtualFree(page.as_ptr().cast(), 0, MEM_RELEASE);
        }
    }
}

#[cfg(unix)]
mod system {
    use std::{io, ptr::NonNull};

    pub(super) fn page_size() -> usize {
        // SAFETY: reads a constant of the system.
        usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096)
    }

    pub(super) fn allocate(size: usize) -> io::Result<NonNull<u8>> {
        // SAFETY: a new private block at an address chosen by the system.
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        NonNull::new(page.cast()).ok_or_else(|| io::Error::other("no memory"))
    }

    pub(super) fn keep_in_memory(page: NonNull<u8>, size: usize) -> io::Result<()> {
        // SAFETY: the block comes from `allocate` with the same size.
        check(unsafe { libc::mlock(page.as_ptr().cast(), size) })
    }

    pub(super) fn leave_out_of_reports(page: NonNull<u8>, size: usize) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        // SAFETY: the block comes from `allocate` with the same size.
        check(unsafe { libc::madvise(page.as_ptr().cast(), size, libc::MADV_DONTDUMP) })?;
        #[cfg(not(target_os = "linux"))]
        let _ = (page, size);
        Ok(())
    }

    pub(super) fn free(page: NonNull<u8>, size: usize) {
        // SAFETY: the block comes from `allocate` and is not used after this; it is unlocked too.
        unsafe { libc::munmap(page.as_ptr().cast(), size) };
    }

    fn check(result: libc::c_int) -> io::Result<()> {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_kept_and_not_printed() {
        let key = LockedKey::new(&[7; 32]).unwrap();
        assert_eq!(key.as_bytes(), [7; 32]);
        assert_eq!(format!("{key:?}"), "LockedKey(..)");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_page_is_locked_and_left_out_of_dumps() {
        let key = LockedKey::new(&[7; 32]).unwrap();
        let address = format!("{:x}-", key.page.as_ptr() as usize);
        let map = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let flags = map
            .lines()
            .skip_while(|line| !line.starts_with(&address))
            .find(|line| line.starts_with("VmFlags:"))
            .expect("the page is alone in its block");
        let has = |flag: &str| flags.split_whitespace().any(|known| known == flag);
        assert!(has("lo"), "locked in memory: {flags}");
        assert!(has("dd"), "not in core dumps: {flags}");
    }
}
