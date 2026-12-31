//! ntdll's file reads and writes, which Rust's standard library in port.dll calls, and what their
//! statuses are as Win32 errors.
//!
//! The table and the calls are from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/nt.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use std::ffi::c_void;
use std::ptr::null_mut;

use yeet_loader::thread::{last_error, set_last_error};

use crate::files::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0, ReadFile, SetFilePointerEx, WriteFile};
use crate::machine::refuse;
use crate::sync::{BOOL, HANDLE, ResetEvent, SetEvent};
use crate::winerror::*;

type Status = i32;

const STATUS_SUCCESS: Status = 0;
const STATUS_UNSUCCESSFUL: Status = 0xC000_0001_u32 as i32;
const STATUS_NOT_IMPLEMENTED: Status = 0xC000_0002_u32 as i32;
const STATUS_ACCESS_VIOLATION: Status = 0xC000_0005_u32 as i32;
const STATUS_INVALID_HANDLE: Status = 0xC000_0008_u32 as i32;
const STATUS_INVALID_PARAMETER: Status = 0xC000_000D_u32 as i32;
const STATUS_END_OF_FILE: Status = 0xC000_0011_u32 as i32;
const STATUS_ACCESS_DENIED: Status = 0xC000_0022_u32 as i32;
const STATUS_DISK_FULL: Status = 0xC000_007F_u32 as i32;

const DOS_ERRORS: &[(u32, u32)] = &[
    (0x0000_0000, 0),    // SUCCESS
    (0x0000_0102, 1460), // TIMEOUT
    (0x0000_0103, 997),  // PENDING
    (0x8000_0005, 234),  // BUFFER_OVERFLOW
    (0x8000_0006, 18),   // NO_MORE_FILES
    (0x8000_001A, 259),  // NO_MORE_ENTRIES
    (0xC000_0001, 31),   // UNSUCCESSFUL
    (0xC000_0002, 1),    // NOT_IMPLEMENTED
    (0xC000_0003, 87),   // INVALID_INFO_CLASS
    (0xC000_0004, 24),   // INFO_LENGTH_MISMATCH
    (0xC000_0005, 998),  // ACCESS_VIOLATION
    (0xC000_0008, 6),    // INVALID_HANDLE
    (0xC000_000D, 87),   // INVALID_PARAMETER
    (0xC000_000F, 2),    // NO_SUCH_FILE
    (0xC000_0010, 1),    // INVALID_DEVICE_REQUEST
    (0xC000_0011, 38),   // END_OF_FILE
    (0xC000_0017, 8),    // NO_MEMORY
    (0xC000_0018, 487),  // CONFLICTING_ADDRESSES
    (0xC000_0022, 5),    // ACCESS_DENIED
    (0xC000_0023, 122),  // BUFFER_TOO_SMALL
    (0xC000_0024, 6),    // OBJECT_TYPE_MISMATCH
    (0xC000_0033, 123),  // OBJECT_NAME_INVALID
    (0xC000_0034, 2),    // OBJECT_NAME_NOT_FOUND
    (0xC000_0035, 183),  // OBJECT_NAME_COLLISION
    (0xC000_003A, 3),    // OBJECT_PATH_NOT_FOUND
    (0xC000_0043, 32),   // SHARING_VIOLATION
    (0xC000_0054, 33),   // FILE_LOCK_CONFLICT
    (0xC000_0056, 5),    // DELETE_PENDING
    (0xC000_0061, 1314), // PRIVILEGE_NOT_HELD
    (0xC000_007F, 112),  // DISK_FULL
    (0xC000_009A, 1450), // INSUFFICIENT_RESOURCES
    (0xC000_00B5, 121),  // IO_TIMEOUT
    (0xC000_00BA, 5),    // FILE_IS_A_DIRECTORY
    (0xC000_00BB, 50),   // NOT_SUPPORTED
    (0xC000_00D4, 17),   // NOT_SAME_DEVICE
    (0xC000_00FD, 1001), // STACK_OVERFLOW
    (0xC000_0101, 145),  // DIRECTORY_NOT_EMPTY
    (0xC000_0103, 267),  // NOT_A_DIRECTORY
    (0xC000_011F, 4),    // TOO_MANY_OPENED_FILES
    (0xC000_0120, 995),  // CANCELLED
    (0xC000_0128, 6),    // FILE_CLOSED
    (0xC000_0135, 126),  // DLL_NOT_FOUND
    (0xC000_0139, 127),  // ENTRYPOINT_NOT_FOUND
    (0xC000_0142, 1114), // DLL_INIT_FAILED
    (0xC000_014B, 109),  // PIPE_BROKEN
    (0xC000_0185, 1117), // IO_DEVICE_ERROR
];

extern "win64" fn RtlNtStatusToDosError(status: Status) -> u32 {
    const CUSTOMER: u32 = 0x2000_0000;
    let mut code = status as u32;
    if code & CUSTOMER != 0 {
        return code;
    }
    // 0xDxxxxxxx says what 0xCxxxxxxx does.
    if code & 0xF000_0000 == 0xD000_0000 {
        code &= !0x1000_0000;
    }
    // A Win32 error carried in an `HRESULT` or a status.
    if matches!(code >> 16, 0x8007 | 0xC001) {
        return code & 0xFFFF;
    }
    DOS_ERRORS.binary_search_by_key(&code, |&(status, _)| status).map_or(ERROR_MR_MID_NOT_FOUND, |at| DOS_ERRORS[at].1)
}

/// The status for an error `ReadFile` or `WriteFile` leaves.
fn status_of(error: u32) -> Status {
    match error {
        ERROR_INVALID_HANDLE => STATUS_INVALID_HANDLE,
        ERROR_ACCESS_DENIED => STATUS_ACCESS_DENIED,
        ERROR_INVALID_PARAMETER => STATUS_INVALID_PARAMETER,
        ERROR_HANDLE_EOF => STATUS_END_OF_FILE,
        ERROR_DISK_FULL => STATUS_DISK_FULL,
        _ => STATUS_UNSUCCESSFUL,
    }
}

#[repr(C)]
struct IoStatus {
    /// A status in a pointer's room.
    status: Status,
    count: usize,
}

const _: () = assert!(size_of::<IoStatus>() == 16);

/// `FILE_USE_FILE_POINTER_POSITION`: the offset that means the file's own position.
const USE_FILE_POSITION: i64 = -2;

/// `transfer` is the Win32 call, given the count to fill in and the `OVERLAPPED` with the offset (null
/// for the file's own position). It is done when this returns. A routine to call then is refused.
///
/// # Safety
/// `io` and `offset` are null or valid, the first to write and the second to read.
unsafe fn file_call(
    file: HANDLE,
    event: HANDLE,
    routine: *const c_void,
    io: *mut IoStatus,
    offset: *const i64,
    transfer: impl FnOnce(*mut u32, *mut OVERLAPPED) -> BOOL,
) -> Status {
    if io.is_null() {
        return STATUS_ACCESS_VIOLATION;
    }
    if !routine.is_null() {
        return STATUS_NOT_IMPLEMENTED;
    }
    // ntdll's calls leave the thread's last error alone.
    let before = last_error();
    if !event.is_null() && ResetEvent(event) == 0 {
        set_last_error(before);
        return STATUS_INVALID_HANDLE;
    }
    // SAFETY: null or readable, the caller's promise.
    let at = unsafe { offset.as_ref() }.copied().filter(|&at| at != USE_FILE_POSITION);
    let offset = at.unwrap_or(0);
    let mut overlapped = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 { Offset: offset as u32, OffsetHigh: (offset >> 32) as u32 },
        },
        // The low bit: done when the call returns, and nothing for the file's port.
        hEvent: std::ptr::without_provenance_mut(1),
    };
    let mut count = 0;
    let ok = transfer(&mut count, if at.is_some() { &mut overlapped } else { null_mut() }) != 0;
    let status = if ok { STATUS_SUCCESS } else { status_of(last_error()) };
    // A file for calls that wait moves its position with an offset too; append (-1) has none to add to.
    if ok && let Some(at) = at.filter(|&at| at >= 0) {
        // SAFETY: nothing to write.
        unsafe { SetFilePointerEx(file, at + i64::from(count), null_mut(), 0) };
    }
    if ok || status == STATUS_END_OF_FILE {
        // SAFETY: not null; the caller's promise.
        unsafe { io.write(IoStatus { status, count: count as usize }) };
        if !event.is_null() {
            SetEvent(event);
        }
    }
    set_last_error(before);
    status
}

/// # Safety
/// `buffer` is writable for `length` bytes; `io` is null or writable; `offset` is null or readable.
unsafe extern "win64" fn NtReadFile(
    file: HANDLE,
    event: HANDLE,
    routine: *const c_void,
    _context: usize,
    io: *mut IoStatus,
    buffer: *mut c_void,
    length: u32,
    offset: *const i64,
    _key: *const u32,
) -> Status {
    let read = |count: *mut u32, overlapped| {
        // SAFETY: the caller's buffer, and the count and `OVERLAPPED` of `file_call`.
        let ok = unsafe { ReadFile(file, buffer, length, count, overlapped) };
        // `ReadFile` at the file's own position calls the end a read of nothing.
        // SAFETY: as above.
        if ok != 0 && length > 0 && unsafe { *count } == 0 {
            return crate::fail(ERROR_HANDLE_EOF, 0);
        }
        ok
    };
    // SAFETY: the caller's promise.
    unsafe { file_call(file, event, routine, io, offset, read) }
}

/// # Safety
/// `buffer` is readable for `length` bytes; the rest is as for [`NtReadFile`].
unsafe extern "win64" fn NtWriteFile(
    file: HANDLE,
    event: HANDLE,
    routine: *const c_void,
    _context: usize,
    io: *mut IoStatus,
    buffer: *const c_void,
    length: u32,
    offset: *const i64,
    _key: *const u32,
) -> Status {
    // SAFETY: the caller's buffer, and the count and `OVERLAPPED` of `file_call`.
    let write = |count, overlapped| unsafe { WriteFile(file, buffer, length, count, overlapped) };
    // SAFETY: the caller's promise.
    unsafe { file_call(file, event, routine, io, offset, write) }
}

/// Rust's std asks for it only to delete a whole folder.
extern "win64" fn NtOpenFile() -> Status {
    refuse("NtOpenFile", STATUS_NOT_IMPLEMENTED)
}

/// Rust's std asks for it only for the streams of a new process.
extern "win64" fn NtCreateNamedPipeFile() -> Status {
    refuse("NtCreateNamedPipeFile", STATUS_NOT_IMPLEMENTED)
}

#[repr(C)]
struct OSVERSIONINFOW {
    size: u32,
    version: [u32; 3],
    platform: u32,
    service_pack: [u16; 128],
}

/// Windows 10 22H2: there is no Windows to ask, and the port reports the number to the title.
///
/// # Safety
/// `info` is null or an OSVERSIONINFOW that says its size.
unsafe extern "win64" fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> Status {
    const NT: u32 = 2;
    // SAFETY: the caller's promise.
    unsafe {
        if info.is_null() || (*info).size as usize != size_of::<OSVERSIONINFOW>() {
            return STATUS_INVALID_PARAMETER;
        }
        let version = [10, 0, 19045];
        info.write(OSVERSIONINFOW { size: (*info).size, version, platform: NT, service_pack: [0; 128] });
    }
    STATUS_SUCCESS
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name; 
        RtlNtStatusToDosError, NtReadFile, NtWriteFile, NtOpenFile, NtCreateNamedPipeFile, RtlGetVersion,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::register_stream;
    use std::io::{Read, Seek};
    use std::os::fd::FromRawFd;

    #[test]
    fn reads_and_writes_by_status() {
        // SAFETY: a new file in memory, owned here alone.
        let mut file = unsafe { std::fs::File::from_raw_fd(libc::memfd_create(c"yeet-nt".as_ptr(), 0)) };
        let handle = register_stream(file.try_clone().unwrap(), "memory".into());
        let mut io = IoStatus { status: -1, count: 9 };
        let none = null_mut();
        let mut out = [0u8; 8];
        // SAFETY: buffers of the lengths given and locals.
        unsafe {
            let mut write = |text: &[u8], at: *const i64| {
                let len = text.len() as u32;
                NtWriteFile(handle, none, none, 0, &mut io, text.as_ptr().cast(), len, at, null_mut())
            };
            assert_eq!((write(b"hello", null_mut()), write(b"J", &0)), (0, 0));
            // The offset moved the position.
            assert_eq!(write(b"E", null_mut()), 0);
            let mut read = |at: *const i64| {
                let status = NtReadFile(handle, none, none, 0, &mut io, out.as_mut_ptr().cast(), 8, at, null_mut());
                (status, io.count)
            };
            assert_eq!(read(&2), (0, 3));
            assert_eq!(read(null_mut()), (STATUS_END_OF_FILE, 0));
            assert_eq!(NtReadFile(none, none, none, 0, &mut io, none, 0, null_mut(), null_mut()), STATUS_INVALID_HANDLE);
        }
        let mut text = String::new();
        file.rewind().unwrap();
        file.read_to_string(&mut text).unwrap();
        assert_eq!((text.as_str(), &out[..3]), ("JEllo", &b"llo"[..]));
        crate::CloseHandle(handle);
        assert_eq!(RtlNtStatusToDosError(STATUS_END_OF_FILE), 38);
        assert_eq!(RtlNtStatusToDosError(0x8007_0005_u32 as i32), 5);
        assert_eq!(RtlNtStatusToDosError(0xC0FF_FFFF_u32 as i32), ERROR_MR_MID_NOT_FOUND);
    }
}
