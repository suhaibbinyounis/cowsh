use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{self, NonNull};
use std::slice;

use crate::layout::HOST_PAGE_SIZE;

/// Guest physical RAM backing buffer owned by the VMM process.
///
/// Can be backed either by anonymous memory (`cowsh freeze` / cold boot) or
/// `mmap(..., MAP_PRIVATE)` over a frozen `base.mem` snapshot (`cowsh` CoW thaw).
pub struct GuestMemory {
    ptr: NonNull<u8>,
    size: usize,
    base_ipa: u64,
    is_anonymous: bool,
}

unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

impl GuestMemory {
    pub fn allocate_anonymous(base_ipa: u64, size: usize) -> io::Result<Self> {
        validate_alignment(base_ipa, size)?;
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(nn) = NonNull::new(ptr.cast::<u8>()) else {
            unsafe {
                libc::munmap(ptr, size);
            }
            return Err(io::Error::other("mmap returned null pointer"));
        };
        Ok(Self {
            ptr: nn,
            size,
            base_ipa,
            is_anonymous: true,
        })
    }

    pub fn map_cow_file(base_ipa: u64, path: &Path, size: usize) -> io::Result<Self> {
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        Self::map_cow_fd(base_ipa, &file, size)
    }

    pub fn map_cow_fd(base_ipa: u64, file: &File, size: usize) -> io::Result<Self> {
        validate_alignment(base_ipa, size)?;
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snapshot memory backing is not a regular file",
            ));
        }
        if meta.len() < size as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "snapshot memory file is {} bytes, expected at least {} bytes",
                    meta.len(),
                    size
                ),
            ));
        }

        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(nn) = NonNull::new(ptr.cast::<u8>()) else {
            unsafe {
                libc::munmap(ptr, size);
            }
            return Err(io::Error::other("mmap returned null pointer"));
        };
        Ok(Self {
            ptr: nn,
            size,
            base_ipa,
            is_anonymous: false,
        })
    }

    pub fn advise_willneed(&self, offset: usize, len: usize) {
        if offset >= self.size || len == 0 {
            return;
        }
        let clamped = len.min(self.size - offset);
        unsafe {
            let _ = libc::madvise(
                self.ptr.as_ptr().add(offset).cast(),
                clamped,
                libc::MADV_WILLNEED,
            );
        }
    }

    pub fn base_ipa(&self) -> u64 {
        self.base_ipa
    }

    pub fn is_anonymous(&self) -> bool {
        self.is_anonymous
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn host_ptr(&self) -> *mut std::ffi::c_void {
        self.ptr.as_ptr().cast()
    }

    pub fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.size) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr(), self.size) }
    }

    pub fn validate_ipa_range(&self, ipa: u64, len: usize) -> io::Result<()> {
        self.checked_offset(ipa, len).map(|_| ())
    }

    pub fn write_at_ipa(&mut self, ipa: u64, data: &[u8]) -> io::Result<()> {
        let off = self.checked_offset(ipa, data.len())?;
        self.as_mut_slice()[off..off + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Writes DMA payload or virtqueue ring bytes into guest RAM without emitting a fence.
    /// Callers batching multiple writes must emit `fence(Ordering::Release)` before publishing
    /// the completion index to the guest.
    pub fn write_dma_relaxed_at_ipa(&self, ipa: u64, data: &[u8]) -> io::Result<()> {
        let off = self.checked_offset(ipa, data.len())?;
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), self.ptr.as_ptr().add(off), data.len());
        }
        Ok(())
    }

    /// Writes DMA payload or virtqueue ring bytes into guest RAM without requiring an exclusive
    /// borrow over all of `GuestMemory`, enabling multi-vCPU hosts where `DeviceBus` serializes
    /// ring ownership separately from guest vCPU threads.
    pub fn write_dma_at_ipa(&self, ipa: u64, data: &[u8]) -> io::Result<()> {
        self.write_dma_relaxed_at_ipa(ipa, data)?;
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub fn read_at_ipa(&self, ipa: u64, out: &mut [u8]) -> io::Result<()> {
        let off = self.checked_offset(ipa, out.len())?;
        unsafe {
            ptr::copy_nonoverlapping(self.ptr.as_ptr().add(off), out.as_mut_ptr(), out.len());
        }
        Ok(())
    }

    /// Returns a validated host byte slice backing `[ipa, ipa + len)` in guest RAM.
    pub fn host_slice_at_ipa(&self, ipa: u64, len: usize) -> io::Result<&[u8]> {
        let off = self.checked_offset(ipa, len)?;
        Ok(unsafe { slice::from_raw_parts(self.ptr.as_ptr().add(off), len) })
    }

    /// Returns a validated host pointer backing `[ipa, ipa + len)` in guest RAM for zero-copy
    /// scatter-gather DMA (e.g. `preadv`/`pwritev`).
    pub fn host_mut_ptr_at_ipa(&self, ipa: u64, len: usize) -> io::Result<*mut u8> {
        let off = self.checked_offset(ipa, len)?;
        Ok(unsafe { self.ptr.as_ptr().add(off) })
    }

    fn checked_offset(&self, ipa: u64, len: usize) -> io::Result<usize> {
        let rel = ipa.checked_sub(self.base_ipa).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("IPA 0x{ipa:x} below RAM base 0x{:x}", self.base_ipa),
            )
        })?;
        let off = usize::try_from(rel)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "IPA offset overflow"))?;
        if off.checked_add(len).is_none_or(|end| end > self.size) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "guest access 0x{ipa:x}..+0x{len:x} exceeds RAM size 0x{:x}",
                    self.size
                ),
            ));
        }
        Ok(off)
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::munmap(self.ptr.as_ptr().cast(), self.size);
        }
    }
}

fn validate_alignment(base_ipa: u64, size: usize) -> io::Result<()> {
    if size == 0 || !size.is_multiple_of(HOST_PAGE_SIZE) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("RAM size {size} must be a non-zero multiple of {HOST_PAGE_SIZE}"),
        ));
    }
    if !(base_ipa as usize).is_multiple_of(HOST_PAGE_SIZE) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("RAM base IPA 0x{base_ipa:x} must be {HOST_PAGE_SIZE}-byte aligned"),
        ));
    }
    Ok(())
}

/// Instantaneous APFS copy-on-write file clone via `clonefile(2)`.
pub fn clonefile_apfs(src: &Path, dst: &Path) -> io::Result<()> {
    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let rc = unsafe { libc::clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
