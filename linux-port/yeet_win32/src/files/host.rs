//! kernel32, the C runtime port.dll links, and the port's drives. The tests have a stand-in.

use std::ffi::{c_int, c_void};

use super::PathBuffer;
use crate::{BOOL, HANDLE};

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
    pub fn DeleteFileW(path: *const u16) -> BOOL;
    pub fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> BOOL;
    pub fn RemoveDirectoryW(path: *const u16) -> BOOL;
    pub fn CreateDirectoryW(path: *const u16, security: *mut c_void) -> BOOL;
    pub fn GetDiskFreeSpaceExW(
        directory: *const u16,
        free_to_caller: *mut u64,
        total: *mut u64,
        total_free: *mut u64,
    ) -> BOOL;
    pub fn GetFileAttributesW(path: *const u16) -> u32;
    pub fn GetFileAttributesExW(path: *const u16, level: i32, info: *mut c_void) -> BOOL;
    pub fn SetFileAttributesW(path: *const u16, attributes: u32) -> BOOL;
    pub fn FindFirstFileW(pattern: *const u16, data: *mut c_void) -> HANDLE;
}

unsafe extern "C" {
    pub fn _wfopen(path: *const u16, mode: *const u16) -> *mut c_void;
    pub fn _wremove(path: *const u16) -> c_int;
    pub fn _wstat64(path: *const u16, out: *mut c_void) -> c_int;
    fn _errno() -> *mut c_int;

    // src/storage/storage_pc.h.
    fn storage_pc_translate_path_w(path: *const u16, out: *mut u16, cap: usize) -> bool;
    fn storage_pc_drive_root(letter: u16, out: *mut u16, cap: usize) -> bool;
}

/// Whether `path` is on a console drive; then `out` has the host path, NUL-terminated.
///
/// # Safety
/// `path` is NUL-terminated.
pub unsafe fn translate(path: *const u16, out: &mut PathBuffer) -> bool {
    // SAFETY: the caller's path; `out` is as long as is said.
    unsafe { storage_pc_translate_path_w(path, out.as_mut_ptr(), out.len()) }
}

pub fn is_console_drive(letter: u8) -> bool {
    let mut root = super::NO_PATH;
    // SAFETY: `root` is as long as is said.
    unsafe { storage_pc_drive_root(letter.into(), root.as_mut_ptr(), root.len()) }
}

pub fn errno() -> c_int {
    // SAFETY: this thread's own value.
    unsafe { *_errno() }
}

pub fn set_errno(code: c_int) {
    // SAFETY: this thread's own value.
    unsafe { *_errno() = code }
}
