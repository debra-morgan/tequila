//! `host` without Windows: G: and T: have folders, and each call is written down and answers as the
//! test on this thread planned.

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};

use super::PathBuffer;
use crate::sys::{set_last_error, wide_to_string};
use crate::{BOOL, HANDLE};

thread_local! {
    static CALLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The code the next calls fail with; 0: they succeed.
    static FAIL: Cell<u32> = const { Cell::new(0) };
    static ERRNO: Cell<c_int> = const { Cell::new(0) };
}

#[allow(dead_code, reason = "a build without tests plans nothing")]
pub fn fail_with(code: u32) {
    FAIL.set(code);
}

#[allow(dead_code, reason = "a build without tests asks nothing")]
pub fn calls() -> Vec<String> {
    CALLS.take()
}

/// # Safety
/// `path` is null or NUL-terminated.
unsafe fn text(path: *const u16) -> String {
    // SAFETY: the caller's.
    unsafe { wide_to_string(path) }.unwrap_or("null".into())
}

/// Whether the call succeeds.
fn called(line: String) -> bool {
    CALLS.with_borrow_mut(|calls| calls.push(line));
    let code = FAIL.get();
    if code != 0 {
        set_last_error(code);
        ERRNO.set(code as c_int);
    }
    code == 0
}

pub unsafe fn translate(path: *const u16, out: &mut PathBuffer) -> bool {
    // SAFETY: the caller's.
    let path = unsafe { text(path) };
    let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let root = match path.get(..2) {
        Some("G:" | "g:") => r"C:\title",
        Some("T:" | "t:") => r"C:\temp",
        _ => return false,
    };
    // As storage refuses what climbs out of the drive's folder.
    if path.contains("..") {
        return false;
    }
    let host: Vec<u16> = format!("{root}{}", path[2..].replace('/', r"\")).encode_utf16().chain([0]).collect();
    let fits = host.len() <= out.len();
    if fits {
        out[..host.len()].copy_from_slice(&host);
    }
    fits
}

pub fn is_console_drive(letter: u8) -> bool {
    matches!(letter, b'G' | b'T')
}

pub fn errno() -> c_int {
    ERRNO.get()
}

pub fn set_errno(code: c_int) {
    ERRNO.set(code);
}

const HANDLE_GIVEN: HANDLE = 0x40 as HANDLE;

pub unsafe fn CreateFileW(
    path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: HANDLE,
) -> HANDLE {
    // SAFETY: the caller's.
    let path = unsafe { text(path) };
    let rest = format!("{access:#x} {share} {security:?} {disposition} {flags:#x} {template:?}");
    if called(format!("CreateFileW {path} {rest}")) { HANDLE_GIVEN } else { super::INVALID_HANDLE_VALUE }
}

pub unsafe fn DeleteFileW(path: *const u16) -> BOOL {
    // SAFETY: the caller's.
    called(format!("DeleteFileW {}", unsafe { text(path) })).into()
}

pub unsafe fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> BOOL {
    // SAFETY: the caller's.
    let (from, to) = unsafe { (text(from), text(to)) };
    called(format!("MoveFileExW {from} {to} {flags}")).into()
}

pub unsafe fn RemoveDirectoryW(path: *const u16) -> BOOL {
    // SAFETY: the caller's.
    called(format!("RemoveDirectoryW {}", unsafe { text(path) })).into()
}

pub unsafe fn CreateDirectoryW(path: *const u16, security: *mut c_void) -> BOOL {
    // SAFETY: the caller's.
    called(format!("CreateDirectoryW {} {security:?}", unsafe { text(path) })).into()
}

pub unsafe fn GetDiskFreeSpaceExW(
    directory: *const u16,
    free_to_caller: *mut u64,
    total: *mut u64,
    total_free: *mut u64,
) -> BOOL {
    // SAFETY: the caller's.
    let directory = unsafe { text(directory) };
    called(format!("GetDiskFreeSpaceExW {directory} {free_to_caller:?} {total:?} {total_free:?}")).into()
}

pub unsafe fn GetFileAttributesW(path: *const u16) -> u32 {
    // SAFETY: the caller's.
    if called(format!("GetFileAttributesW {}", unsafe { text(path) })) { 0x20 } else { u32::MAX }
}

pub unsafe fn GetFileAttributesExW(path: *const u16, level: i32, info: *mut c_void) -> BOOL {
    // SAFETY: the caller's.
    called(format!("GetFileAttributesExW {} {level} {info:?}", unsafe { text(path) })).into()
}

pub unsafe fn SetFileAttributesW(path: *const u16, attributes: u32) -> BOOL {
    // SAFETY: the caller's.
    called(format!("SetFileAttributesW {} {attributes:#x}", unsafe { text(path) })).into()
}

pub unsafe fn FindFirstFileW(pattern: *const u16, data: *mut c_void) -> HANDLE {
    // SAFETY: the caller's.
    let line = format!("FindFirstFileW {} {data:?}", unsafe { text(pattern) });
    if called(line) { HANDLE_GIVEN } else { super::INVALID_HANDLE_VALUE }
}

pub unsafe fn _wfopen(path: *const u16, mode: *const u16) -> *mut c_void {
    // SAFETY: the caller's.
    let (path, mode) = unsafe { (text(path), text(mode)) };
    if called(format!("_wfopen {path} {mode}")) { HANDLE_GIVEN } else { std::ptr::null_mut() }
}

pub unsafe fn _wremove(path: *const u16) -> c_int {
    // SAFETY: the caller's.
    if called(format!("_wremove {}", unsafe { text(path) })) { 0 } else { -1 }
}

pub unsafe fn _wstat64(path: *const u16, out: *mut c_void) -> c_int {
    // SAFETY: the caller's.
    if called(format!("_wstat64 {} {out:?}", unsafe { text(path) })) { 0 } else { -1 }
}
