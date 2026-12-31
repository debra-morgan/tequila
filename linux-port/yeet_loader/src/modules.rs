//! Module handles: `GetModuleHandleEx` over the images this process has mapped. Copied from
//! PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/loader.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::{CStr, c_char, c_void};

use crate::native_loader::{image_range, main_image, module_named};
use crate::thread::set_last_error;

type BOOL = i32;
type HMODULE = *mut c_void;

const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x2;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;

const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_MOD_NOT_FOUND: u32 = 126;

fn fail(code: u32) -> BOOL {
    set_last_error(code);
    0
}

/// The file a module name means: without its folder, `.dll` unless it has an extension.
pub fn module_file(name: &str) -> String {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
    if let Some(bare) = file.strip_suffix('.') {
        bare.to_owned()
    } else if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    }
}

/// # Safety
/// `name` is null, an address (with `FROM_ADDRESS`), or a string `read` can read; `out` is null or
/// writable.
unsafe fn module_handle_ex<T>(flags: u32, name: *const T, out: *mut HMODULE, read: unsafe fn(*const T) -> String) -> BOOL {
    const KNOWN: u32 = GET_MODULE_HANDLE_EX_FLAG_PIN
        | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT
        | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS;
    const BOTH: u32 = GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if flags & !KNOWN != 0 || flags & BOTH == BOTH {
        // SAFETY: the caller's promise.
        unsafe { out.write(std::ptr::null_mut()) };
        return fail(ERROR_INVALID_PARAMETER);
    }
    let found = if name.is_null() {
        main_image()
    } else if flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0 {
        image_range(name as usize).map(|r| r.start)
    } else {
        // SAFETY: the caller's promise.
        module_named(&module_file(&unsafe { read(name) }))
    };
    // SAFETY: the caller's promise.
    unsafe { out.write(found.unwrap_or(0) as HMODULE) };
    if found.is_none() {
        return fail(ERROR_MOD_NOT_FOUND);
    }
    1
}

/// # Safety
/// `text` is NUL-terminated.
unsafe fn wide(text: *const u16) -> String {
    // SAFETY: the caller's promise: every unit up to the NUL is readable.
    let units = (0..).map(|i| unsafe { text.add(i).read_unaligned() }).take_while(|&u| u != 0);
    char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

/// # Safety
/// `text` is NUL-terminated.
unsafe fn narrow(text: *const c_char) -> String {
    // SAFETY: the caller's promise.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

/// # Safety
/// As [`module_handle_ex`].
unsafe extern "win64" fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut HMODULE) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { module_handle_ex(flags, name, out, wide) }
}

/// # Safety
/// As [`module_handle_ex`].
unsafe extern "win64" fn GetModuleHandleExA(flags: u32, name: *const c_char, out: *mut HMODULE) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { module_handle_ex(flags, name, out, narrow) }
}

pub(crate) fn export(function: &str) -> Option<*const c_void> {
    match function {
        "GetModuleHandleExW" => Some(GetModuleHandleExW as *const c_void),
        "GetModuleHandleExA" => Some(GetModuleHandleExA as *const c_void),
        _ => None,
    }
}
