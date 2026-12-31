//! The title's path-taking Win32 and C runtime calls (src/files/files_pc.h): each `PC_*` function
//! turns the title's path into the host's and calls the host function of the same name. DirectStorage
//! opens its files through the same `host_path`. See notes/files.md.
//!
//! A path on a console drive (G: the package, T: temp, D: scratch, the persistent-storage letter)
//! leads into the folder src/storage/storage_pc.c keeps for it. A relative path is taken against G:,
//! as the console starts the title in its package. Any other path stays as it is.
//!
//! The drive prefixes, the reading of narrow text and the error for a drive that is not there are
//! PengVIn's (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8, crates/pengvin-win32/src/fs.rs);
//! rust/pengvin/PORT-CHANGES.md has the rest.
//!
//! The title's crash handlers write their files through here, perhaps while another thread holds the
//! heap's lock, so only a log line may allocate.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::sys::{self, wcslen};
use crate::{BOOL, FALSE, HANDLE};

#[cfg(all(windows, not(test)))]
mod host;
#[cfg(any(test, not(windows)))]
#[path = "files/tests/stand_in.rs"]
mod host;
#[cfg(test)]
mod tests;

const INVALID_HANDLE_VALUE: HANDLE = -1_isize as HANDLE;
const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_FILENAME_EXCED_RANGE: u32 = 206;
// The C runtime's.
const ENOENT: c_int = 2;
const ENAMETOOLONG: c_int = 38;

/// Units of the longest host path, NUL included: storage_pc_translate_path_w builds into
/// `MAX_PATH * 4` and may put `\\?\` in front.
const PATH_CAP: usize = 1048;
pub type PathBuffer = [u16; PATH_CAP];
pub const NO_PATH: PathBuffer = [0; PATH_CAP];

// ---- Paths --------------------------------------------------------------------------------------

fn separator(unit: u16) -> bool {
    unit == u16::from(b'\\') || unit == u16::from(b'/')
}

/// The drive a path names, upper case: "X:...", also behind `\\?\`, `\??\` or `\\.\`.
fn drive(path: &[u16]) -> Option<u8> {
    let mark = |unit| unit == u16::from(b'?') || unit == u16::from(b'.');
    let path = match path {
        [a, b, c, d, rest @ ..]
            if separator(*a) && (separator(*b) || *b == u16::from(b'?')) && mark(*c) && separator(*d) =>
        {
            rest
        }
        path => path,
    };
    match path {
        [letter, colon, ..] if *colon == u16::from(b':') => {
            u8::try_from(*letter).ok().filter(u8::is_ascii_alphabetic).map(|l| l.to_ascii_uppercase())
        }
        _ => None,
    }
}

/// "foo\bar", "./x"; not "\x" or "/x", "C:x", "\\server", `\\?\`.
fn is_relative(path: &[u16]) -> bool {
    match path {
        [] => false,
        [first, ..] if separator(*first) => false,
        [_, second, ..] => *second != u16::from(b':'),
        _ => true,
    }
}

/// Copies `parts` and a NUL into `out`.
fn join(parts: [&[u16]; 2], out: &mut PathBuffer) -> Result<(), u32> {
    let [a, b] = parts;
    let len = a.len() + b.len();
    if len >= PATH_CAP {
        return Err(ERROR_FILENAME_EXCED_RANGE);
    }
    out[..a.len()].copy_from_slice(a);
    out[a.len()..len].copy_from_slice(b);
    out[len] = 0;
    Ok(())
}

/// The host path for the title's, NUL-terminated in `out`; null stays null, for the host function to
/// refuse. The error is Windows'.
///
/// # Safety
/// `title` is null or NUL-terminated.
pub unsafe fn host_path(title: *const u16, out: &mut PathBuffer) -> Result<*const u16, u32> {
    const PACKAGE: [u16; 3] = [b'G' as u16, b':' as u16, b'\\' as u16];
    if title.is_null() {
        return Ok(title);
    }
    // SAFETY: the caller's string; the slice ends before its NUL.
    let path = unsafe { std::slice::from_raw_parts(title, wcslen(title)) };
    // SAFETY: a NUL-terminated path.
    if unsafe { host::translate(title, out) } {
        return Ok(out.as_ptr());
    }
    if is_relative(path) {
        // PC: unverified: no relative path has been seen at the host device (notes/files.md).
        let mut joined = NO_PATH;
        join([&PACKAGE, path], &mut joined)?;
        // SAFETY: `join` ends it with a NUL.
        if unsafe { host::translate(joined.as_ptr(), out) } {
            return Ok(out.as_ptr());
        }
    }
    // A console drive must never reach the user's drive of that letter: R:, which the storage table
    // does not map (its only trace is "R:\cd"), and a path on one of ours that storage refused, as it
    // climbs out of the drive's folder or is too long.
    if drive(path).is_some_and(|letter| letter == b'R' || host::is_console_drive(letter)) {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    join([path, &[]], out)?;
    Ok(out.as_ptr())
}

/// The title's narrow path, wide: UTF-8 (FUN_1411348f0 widens with CP_UTF8), or else one character
/// for each byte.
///
/// # Safety
/// `path` is null or NUL-terminated.
unsafe fn widen(path: *const c_char, out: &mut PathBuffer) -> Result<*const u16, u32> {
    fn put(units: impl Iterator<Item = u16>, out: &mut PathBuffer) -> Result<(), u32> {
        for (at, unit) in units.chain([0]).enumerate() {
            *out.get_mut(at).ok_or(ERROR_FILENAME_EXCED_RANGE)? = unit;
        }
        Ok(())
    }
    if path.is_null() {
        return Ok(std::ptr::null());
    }
    // SAFETY: the caller's string.
    let path = unsafe { CStr::from_ptr(path) };
    match path.to_str() {
        Ok(text) => put(text.encode_utf16(), out)?,
        Err(_) => put(path.to_bytes().iter().map(|&b| b.into()), out)?,
    }
    Ok(out.as_ptr())
}

// ---- Calls --------------------------------------------------------------------------------------

/// One debugger line for a failed call, without the path. The first missing files are told, as a
/// wrong drive folder shows there first; the title also asks for files that need not exist.
///
/// # Safety
/// `path` is null or NUL-terminated.
unsafe fn tell_failure(call: &str, path: *const u16, kind: &str, code: u32, missing: bool) {
    static MISSING: AtomicU32 = AtomicU32::new(0);
    static FAILED: AtomicU32 = AtomicU32::new(0);
    let (lines, most) = if missing { (&MISSING, 20) } else { (&FAILED, 200) };
    if lines.load(Ordering::Relaxed) >= most || lines.fetch_add(1, Ordering::Relaxed) >= most {
        return;
    }
    let letter = if path.is_null() {
        None
    } else {
        // SAFETY: the caller's string.
        drive(unsafe { std::slice::from_raw_parts(path, wcslen(path)) })
    };
    let place = letter.map_or("no drive".into(), |l| format!("drive {}:", char::from(l)));
    let what = if missing { "found nothing" } else { "failed" };
    sys::debug_line(&format!("files: {call} {what}: {kind} {code}, {place}"));
}

fn tell_active(call: &str) {
    static FIRST: Once = Once::new();
    FIRST.call_once(|| sys::debug_line(&format!("files: Rust file layer active, first call {call}")));
}

/// Runs a Win32 call on the host path. The last error is the call's own, also after a log line.
///
/// # Safety
/// `path` is null or NUL-terminated.
unsafe fn win32<T: PartialEq + Copy>(
    call: &str,
    path: *const u16,
    failed: T,
    run: impl FnOnce(*const u16) -> T,
) -> T {
    tell_active(call);
    let mut out = NO_PATH;
    // SAFETY: the caller's path.
    let result = match unsafe { host_path(path, &mut out) } {
        Ok(host) => run(host),
        Err(code) => {
            sys::set_last_error(code);
            failed
        }
    };
    if result == failed {
        let code = sys::last_error();
        // A folder that is there already is what the title wants of CreateDirectoryW.
        if code != ERROR_ALREADY_EXISTS {
            let missing = code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND;
            // SAFETY: the caller's path.
            unsafe { tell_failure(call, path, "error", code, missing) };
        }
        sys::set_last_error(code);
    }
    result
}

/// Runs a C runtime call on the host path; `errno` is as after the call itself.
///
/// # Safety
/// `path` is null or NUL-terminated.
unsafe fn crt<T: PartialEq + Copy>(
    call: &str,
    path: Result<*const u16, u32>,
    failed: T,
    run: impl FnOnce(*const u16) -> T,
) -> T {
    tell_active(call);
    let mut out = NO_PATH;
    // SAFETY: the caller's path.
    let host = path.and_then(|path| unsafe { host_path(path, &mut out) });
    let result = match host {
        Ok(host) => run(host),
        Err(code) => {
            host::set_errno(if code == ERROR_PATH_NOT_FOUND { ENOENT } else { ENAMETOOLONG });
            failed
        }
    };
    if result == failed {
        let code = host::errno();
        let path = path.unwrap_or(std::ptr::null());
        // SAFETY: the caller's path.
        unsafe { tell_failure(call, path, "errno", code as u32, code == ENOENT) };
        host::set_errno(code);
    }
    result
}

// ---- Win32 --------------------------------------------------------------------------------------
// Parameters and results are the host functions'.

/// # Safety
/// CreateFileW's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_CreateFileW(
    path: *const u16,
    access: u32,
    share: u32,
    security: *const c_void,
    disposition: u32,
    flags: u32,
    template: HANDLE,
) -> HANDLE {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe {
        win32("CreateFileW", path, INVALID_HANDLE_VALUE, |path| {
            host::CreateFileW(path, access, share, security, disposition, flags, template)
        })
    }
}

/// # Safety
/// `path` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_DeleteFileW(path: *const u16) -> BOOL {
    // SAFETY: the host's path.
    unsafe { win32("DeleteFileW", path, FALSE, |path| host::DeleteFileW(path)) }
}

/// The title moves with MOVEFILE_REPLACE_EXISTING | MOVEFILE_COPY_ALLOWED (1428c8450): the second
/// covers two console drives on two host volumes.
///
/// # Safety
/// Both paths are null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> BOOL {
    // SAFETY: the host's paths. `to` may be null: a delete at the next start.
    unsafe {
        win32("MoveFileExW", from, FALSE, |from| {
            let mut out = NO_PATH;
            match host_path(to, &mut out) {
                Ok(to) => host::MoveFileExW(from, to, flags),
                Err(code) => sys::fail(code),
            }
        })
    }
}

/// # Safety
/// `path` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_RemoveDirectoryW(path: *const u16) -> BOOL {
    // SAFETY: the host's path.
    unsafe { win32("RemoveDirectoryW", path, FALSE, |path| host::RemoveDirectoryW(path)) }
}

/// # Safety
/// CreateDirectoryW's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_CreateDirectoryW(path: *const u16, security: *mut c_void) -> BOOL {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe { win32("CreateDirectoryW", path, FALSE, |path| host::CreateDirectoryW(path, security)) }
}

/// A console drive answers for the host volume its folder is on.
///
/// # Safety
/// GetDiskFreeSpaceExW's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_GetDiskFreeSpaceExW(
    directory: *const u16,
    free_to_caller: *mut u64,
    total: *mut u64,
    total_free: *mut u64,
) -> BOOL {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe {
        win32("GetDiskFreeSpaceExW", directory, FALSE, |directory| {
            host::GetDiskFreeSpaceExW(directory, free_to_caller, total, total_free)
        })
    }
}

/// # Safety
/// `path` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_GetFileAttributesW(path: *const u16) -> u32 {
    // SAFETY: the host's path.
    unsafe { win32("GetFileAttributesW", path, INVALID_FILE_ATTRIBUTES, |path| host::GetFileAttributesW(path)) }
}

/// # Safety
/// `path` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_GetFileAttributesA(path: *const c_char) -> u32 {
    let mut wide = NO_PATH;
    // SAFETY: the caller's path, then its wide copy.
    unsafe {
        match widen(path, &mut wide) {
            Ok(path) => PC_GetFileAttributesW(path),
            Err(code) => {
                sys::set_last_error(code);
                INVALID_FILE_ATTRIBUTES
            }
        }
    }
}

/// # Safety
/// GetFileAttributesExW's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_GetFileAttributesExW(path: *const u16, level: i32, info: *mut c_void) -> BOOL {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe { win32("GetFileAttributesExW", path, FALSE, |path| host::GetFileAttributesExW(path, level, info)) }
}

/// # Safety
/// `path` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_SetFileAttributesW(path: *const u16, attributes: u32) -> BOOL {
    // SAFETY: the host's path.
    unsafe { win32("SetFileAttributesW", path, FALSE, |path| host::SetFileAttributesW(path, attributes)) }
}

/// The wildcards of a pattern pass through unchanged; the handle is the host's.
///
/// # Safety
/// FindFirstFileW's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_FindFirstFileW(pattern: *const u16, data: *mut c_void) -> HANDLE {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe { win32("FindFirstFileW", pattern, INVALID_HANDLE_VALUE, |pattern| host::FindFirstFileW(pattern, data)) }
}

// ---- C runtime ----------------------------------------------------------------------------------
// The `FILE *` is of the runtime port.dll links, whose fread and fclose the title's code calls.

/// # Safety
/// _wfopen's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC__wfopen(path: *const u16, mode: *const u16) -> *mut c_void {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe { crt("_wfopen", Ok(path), std::ptr::null_mut(), |path| host::_wfopen(path, mode)) }
}

/// # Safety
/// fopen's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_fopen(path: *const c_char, mode: *const c_char) -> *mut c_void {
    let mut wide = NO_PATH;
    // ASCII ("rb", "w+b"; 1445d64e0).
    let mut wide_mode = [0u16; 32];
    if !mode.is_null() {
        // SAFETY: the caller's string.
        let mode = unsafe { CStr::from_ptr(mode) }.to_bytes();
        let room = wide_mode.len() - 1;
        for (out, &byte) in wide_mode[..room].iter_mut().zip(mode) {
            *out = byte.into();
        }
    }
    let mode = if mode.is_null() { std::ptr::null() } else { wide_mode.as_ptr() };
    // SAFETY: the caller's path, then its wide copy; a NUL ends the mode.
    unsafe { crt("fopen", widen(path, &mut wide), std::ptr::null_mut(), |path| host::_wfopen(path, mode)) }
}

/// # Safety
/// `path` is null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_remove(path: *const c_char) -> i32 {
    let mut wide = NO_PATH;
    // SAFETY: the caller's path, then its wide copy.
    unsafe { crt("remove", widen(path, &mut wide), -1, |path| host::_wremove(path)) }
}

/// # Safety
/// _wstat64's: `out` is a `struct _stat64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC__wstat64(path: *const u16, out: *mut c_void) -> i32 {
    // SAFETY: the caller's arguments, with the host's path.
    unsafe { crt("_wstat64", Ok(path), -1, |path| host::_wstat64(path, out)) }
}
