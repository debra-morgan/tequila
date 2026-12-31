//! File mappings: views of a file or of memory without one. A named mapping is refused, as nothing could share
//! it. In port.dll only Rust's std maps files, to name the functions in a panic's backtrace.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex};

use crate::files::{io_error_to_win32, shared_file};
use crate::machine::refuse;
use crate::sync::{BOOL, FALSE, HANDLE, TRUE, lookup_external_handle, register_external_handle};
use crate::winerror::*;
use crate::{fail, guard, locked, require};

const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_WRITECOPY: u32 = 0x08;
const SEC_COMMIT: u32 = 0x0800_0000;

const FILE_MAP_COPY: u32 = 0x1;
const FILE_MAP_WRITE: u32 = 0x2;
const FILE_MAP_READ: u32 = 0x4;

/// Where a view may start, in the file and in memory.
const GRANULARITY: usize = 64 << 10;

struct Mapping {
    file: File,
    size: u64,
    writable: bool,
}

/// The views by address, with their lengths.
static VIEWS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

fn os_error() -> u32 {
    io_error_to_win32(&std::io::Error::last_os_error())
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn CreateFileMappingA(
    file: HANDLE,
    _security: *const c_void,
    protect: u32,
    size_high: u32,
    size_low: u32,
    name: *const c_char,
) -> HANDLE {
    // SAFETY: the caller's promise.
    if !name.is_null() && !unsafe { CStr::from_ptr(name) }.is_empty() {
        return refuse("A file mapping with a name", null_mut());
    }
    let writable = match protect & !SEC_COMMIT {
        PAGE_READONLY | PAGE_WRITECOPY => false,
        PAGE_READWRITE => true,
        _ => return refuse("A file mapping of this protection", null_mut()),
    };
    guard(null_mut(), || {
        let asked = u64::from(size_high) << 32 | u64::from(size_low);
        let (file, there) = if file as isize == -1 {
            require(asked != 0, ERROR_INVALID_PARAMETER)?;
            // SAFETY: a name, and a new descriptor that only the `File` owns.
            let file = unsafe {
                let fd = libc::memfd_create(c"yeet-mapping".as_ptr(), libc::MFD_CLOEXEC);
                if fd < 0 {
                    return Err(os_error());
                }
                File::from_raw_fd(fd)
            };
            // Memory is as long as asked for, whoever may write it.
            file.set_len(asked).map_err(|e| io_error_to_win32(&e))?;
            (file, asked)
        } else {
            shared_file(file)?
        };
        let size = if asked == 0 { there } else { asked };
        require(size != 0, ERROR_FILE_INVALID)?;
        if size > there {
            require(writable, ERROR_NOT_ENOUGH_MEMORY)?;
            file.set_len(size).map_err(|e| io_error_to_win32(&e))?;
        }
        register_external_handle(Arc::new(Mapping { file, size, writable })).ok_or(ERROR_NOT_ENOUGH_MEMORY)
    })
}

/// `len` bytes of `file` from `offset`, at an address of the granularity.
fn map(file: &File, offset: u64, len: usize, protect: i32, flags: i32) -> Result<usize, u32> {
    let room = len.checked_next_multiple_of(4096).and_then(|len| len.checked_add(GRANULARITY));
    let room = room.ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
    // SAFETY: new address space, of which this gives back all but the view, which replaces only its own part.
    unsafe {
        let hold = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;
        let all = libc::mmap(null_mut(), room, libc::PROT_NONE, hold, -1, 0);
        if all == libc::MAP_FAILED {
            return Err(os_error());
        }
        let start = all.addr().next_multiple_of(GRANULARITY);
        let view = libc::mmap(start as _, len, protect, flags | libc::MAP_FIXED, file.as_raw_fd(), offset as i64);
        if view == libc::MAP_FAILED {
            let code = os_error();
            libc::munmap(all, room);
            return Err(code);
        }
        let end = (start + len).next_multiple_of(4096);
        for (from, to) in [(all.addr(), start), (end, all.addr() + room)] {
            if from < to {
                libc::munmap(from as _, to - from);
            }
        }
        Ok(start)
    }
}

extern "win64" fn MapViewOfFile(
    mapping: HANDLE,
    access: u32,
    offset_high: u32,
    offset_low: u32,
    bytes: usize,
) -> *mut c_void {
    const WRITE: i32 = libc::PROT_READ | libc::PROT_WRITE;
    let (protect, flags) = match access {
        FILE_MAP_READ => (libc::PROT_READ, libc::MAP_SHARED),
        FILE_MAP_COPY => (WRITE, libc::MAP_PRIVATE),
        _ if access & !FILE_MAP_READ == FILE_MAP_WRITE => (WRITE, libc::MAP_SHARED),
        _ => return refuse("A view with this access", null_mut()),
    };
    guard(null_mut(), || {
        let mapping: Arc<Mapping> = lookup_external_handle(mapping).ok_or(ERROR_INVALID_HANDLE)?;
        let offset = u64::from(offset_high) << 32 | u64::from(offset_low);
        require(offset.is_multiple_of(GRANULARITY as u64), ERROR_MAPPED_ALIGNMENT)?;
        require(access & FILE_MAP_WRITE == 0 || mapping.writable, ERROR_ACCESS_DENIED)?;
        let left = mapping.size.checked_sub(offset).filter(|&left| left != 0).ok_or(ERROR_ACCESS_DENIED)?;
        let len = if bytes == 0 { left } else { bytes as u64 };
        require(len <= left, ERROR_ACCESS_DENIED)?;
        let len = usize::try_from(len).map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
        // Held over the call: the address is in the table before anybody can learn it.
        let mut views = locked(&VIEWS);
        let start = map(&mapping.file, offset, len, protect, flags)?;
        views.insert(start, len);
        Ok(start as *mut c_void)
    })
}

/// # Safety
/// Nobody uses the view any more.
unsafe extern "win64" fn UnmapViewOfFile(address: *const c_void) -> BOOL {
    let mut views = locked(&VIEWS);
    let view = views.range(..=address.addr()).next_back().map(|(&start, &len)| (start, len));
    let Some((start, len)) = view.filter(|&(start, len)| address.addr() - start < len) else {
        return fail(ERROR_INVALID_ADDRESS, FALSE);
    };
    views.remove(&start);
    // SAFETY: a view made above, taken out of the table once; the caller's promise.
    unsafe { libc::munmap(start as _, len) };
    TRUE
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name; CreateFileMappingA, MapViewOfFile, UnmapViewOfFile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yeet_loader::thread::last_error;

    #[test]
    fn views_share_and_end() {
        let none = usize::MAX as HANDLE;
        // SAFETY: no names but a literal; views used within their bounds and before their end.
        unsafe {
            let mapping = CreateFileMappingA(none, null_mut(), PAGE_READWRITE, 0, 100_000, null_mut());
            let whole = MapViewOfFile(mapping, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 0).cast::<u8>();
            let end = MapViewOfFile(mapping, FILE_MAP_READ, 0, 65536, 0).cast::<u8>();
            let copy = MapViewOfFile(mapping, FILE_MAP_COPY, 0, 65536, 100).cast::<u8>();
            assert!([whole, end, copy].iter().all(|v| !v.is_null() && v.addr().is_multiple_of(GRANULARITY)));
            whole.add(65536).write(7);
            assert_eq!((end.read(), copy.read()), (7, 7));
            copy.write(8);
            assert_eq!(end.read(), 7);
            assert!(MapViewOfFile(mapping, FILE_MAP_READ, 0, 4096, 0).is_null());
            assert_eq!(last_error(), ERROR_MAPPED_ALIGNMENT);
            assert!(MapViewOfFile(mapping, FILE_MAP_READ, 0, 65536, 65536).is_null());
            crate::CloseHandle(mapping);
            assert_eq!(end.read(), 7);
            for view in [whole, end, copy] {
                assert_eq!(UnmapViewOfFile(view.cast()), TRUE);
            }
            assert_eq!((UnmapViewOfFile(end.cast()), last_error()), (FALSE, ERROR_INVALID_ADDRESS));
            let named = CreateFileMappingA(none, null_mut(), PAGE_READWRITE, 0, 1, c"name".as_ptr());
            assert_eq!((named.is_null(), last_error()), (true, ERROR_NOT_SUPPORTED));
        }
    }
}
