//! Modules by name: handles, file names, functions looked up by name, DLLs loaded later.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/kernel.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.
//!
//! Mapped images stay mapped for the process, so no count of loads is kept.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use yeet_loader::pe::ImportSymbol;
use yeet_loader::{ImportResolver, Resolution, image_path, main_image, module_file, module_named, proc_address};

use crate::files::{ResolveMode, resolve_path};
use crate::files::host_to_win_path;
use crate::sync::{BOOL, FALSE, HANDLE, TRUE};
use crate::text::{Text, read_lossy, read_text};
use crate::winerror::*;
use crate::{Kernel32, fail};

type HMODULE = *mut c_void;

/// Where `LoadLibrary` finds DLLs, and who answers their imports and `GetProcAddress`.
struct Libraries {
    folder: PathBuf,
    resolver: &'static (dyn ImportResolver + Sync),
}

static LIBRARIES: OnceLock<Libraries> = OnceLock::new();

/// Lets `LoadLibrary` map DLLs of `folder`, which run as they are, their imports answered by
/// `resolver`. Without it only what is mapped already is found. `false` if it was set before.
///
/// # Safety
/// The folder's DLLs may run in this process, and `resolver`'s answers are functions of the types
/// the DLLs import.
pub unsafe fn set_library_folder(folder: PathBuf, resolver: &'static (dyn ImportResolver + Sync)) -> bool {
    LIBRARIES.set(Libraries { folder, resolver }).is_ok()
}

/// What answers `dll`'s `function` for `GetProcAddress`.
fn answer(dll: &str, function: &str) -> Option<usize> {
    let symbol = match function.strip_prefix('#').and_then(|o| o.parse().ok()) {
        Some(ordinal) => ImportSymbol::Ordinal(ordinal),
        None => ImportSymbol::Name { name: function.to_owned(), hint: 0 },
    };
    let resolver: &dyn ImportResolver = LIBRARIES.get().map_or(&Kernel32, |l| l.resolver);
    match resolver.resolve(dll, &symbol) {
        Resolution::Found { address, .. } => Some(address),
        Resolution::Missing => None,
    }
}

/// The folder a name with one in it says, as tequila names the images it prepares.
fn folder_of(name: &str) -> Option<PathBuf> {
    if !name.contains(['\\', '/']) {
        return None;
    }
    let path = resolve_path(name, ResolveMode::Existing).ok()?;
    Some(path.parent()?.to_owned())
}

fn load(name: &str, file: &str) -> Option<usize> {
    let libraries = LIBRARIES.get()?;
    let named = folder_of(name);
    let folder = named.as_ref().unwrap_or(&libraries.folder);
    // SAFETY: `set_library_folder`'s promise; the title calls this on a thread with a TEB.
    let loaded = unsafe { yeet_loader::load_late(file, folder, &|_| true, libraries.resolver, true) };
    match loaded {
        Ok(found) => found.map(|(base, _)| base),
        Err(error) => {
            tracing::error!(dll = file, %error, "loading a DLL failed");
            None
        }
    }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe fn find<T: Text>(name: *const T, runs_code: bool) -> HMODULE {
    // SAFETY: the caller's promise.
    let Some(name) = (unsafe { read_text(name) }) else {
        return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
    };
    let file = module_file(&name);
    // The load goes first: it waits for a DLL that another thread is still starting.
    let found = runs_code.then(|| load(&name, &file)).flatten().or_else(|| module_named(&file));
    match found {
        Some(base) => base as HMODULE,
        None => fail(ERROR_MOD_NOT_FOUND, std::ptr::null_mut()),
    }
}

/// # Safety
/// `name` is null (the title's own image) or NUL-terminated.
unsafe fn module_handle<T: Text>(name: *const T) -> HMODULE {
    if name.is_null() {
        return main_image().map_or(std::ptr::null_mut(), |base| base as HMODULE);
    }
    // SAFETY: the caller's promise.
    unsafe { find(name, false) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn GetModuleHandleW(name: *const u16) -> HMODULE {
    // SAFETY: the caller's promise.
    unsafe { module_handle(name) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn GetModuleHandleA(name: *const u8) -> HMODULE {
    // SAFETY: the caller's promise.
    unsafe { module_handle(name) }
}

/// Not for `DONT_RESOLVE_DLL_REFERENCES` or the data file and image resource flags.
fn runs_code(flags: u32) -> bool {
    flags & (0x1 | 0x2 | 0x20 | 0x40) == 0
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn LoadLibraryExW(name: *const u16, _file: HANDLE, flags: u32) -> HMODULE {
    // SAFETY: the caller's promise.
    unsafe { find(name, runs_code(flags)) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn LoadLibraryExA(name: *const u8, _file: HANDLE, flags: u32) -> HMODULE {
    // SAFETY: the caller's promise.
    unsafe { find(name, runs_code(flags)) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn LoadLibraryW(name: *const u16) -> HMODULE {
    // SAFETY: the caller's promise.
    unsafe { find(name, true) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn LoadLibraryA(name: *const u8) -> HMODULE {
    // SAFETY: the caller's promise.
    unsafe { find(name, true) }
}

/// # Safety
/// `name` is an ordinal (below 0x10000) or NUL-terminated.
unsafe extern "win64" fn GetProcAddress(module: HMODULE, name: *const u8) -> *mut c_void {
    let module = if module.is_null() { main_image().unwrap_or(0) } else { module as usize };
    let symbol = if name.addr() < 0x1_0000 {
        format!("#{}", name.addr())
    } else {
        // SAFETY: the caller's promise; not null, as null is below 0x10000.
        unsafe { read_lossy(name) }.unwrap_or_default()
    };
    match proc_address(module, &symbol, &answer) {
        Some(address) => address as *mut c_void,
        None => {
            tracing::warn!(module = yeet_loader::module_at(module).map(|(name, _)| name), %symbol, "GetProcAddress: no answer");
            fail(ERROR_PROC_NOT_FOUND, std::ptr::null_mut())
        }
    }
}

extern "win64" fn FreeLibrary(module: HMODULE) -> BOOL {
    if yeet_loader::is_module(module as usize) { TRUE } else { fail(ERROR_MOD_NOT_FOUND, FALSE) }
}

/// Nothing to do when the callback returns: the module stays, as after [`FreeLibrary`].
extern "win64" fn FreeLibraryWhenCallbackReturns(_instance: *mut c_void, _module: HMODULE) {}

/// # Safety
/// `out` is null or has room for `size` units.
unsafe fn module_file_name<T: Text>(module: HMODULE, out: *mut T, size: u32) -> u32 {
    let base = if module.is_null() { main_image().unwrap_or(0) } else { module as usize };
    let Some(path) = image_path(base) else {
        // A module of our own has no file.
        return fail(ERROR_MOD_NOT_FOUND, 0);
    };
    if out.is_null() || size == 0 {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    let units = T::encode(&host_to_win_path(&path));
    // SAFETY: the caller's promise.
    let count = unsafe { crate::text::copy_text(&units, out, size as usize) };
    if count < units.len() { fail(ERROR_INSUFFICIENT_BUFFER, size) } else { fail(ERROR_SUCCESS, count as u32) }
}

/// # Safety
/// `out` is null or has room for `size` units.
unsafe extern "win64" fn GetModuleFileNameW(module: HMODULE, out: *mut u16, size: u32) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { module_file_name(module, out, size) }
}

/// # Safety
/// `out` is null or has room for `size` bytes.
unsafe extern "win64" fn GetModuleFileNameA(module: HMODULE, out: *mut u8, size: u32) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { module_file_name(module, out, size) }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        GetModuleHandleW, GetModuleHandleA, LoadLibraryW, LoadLibraryA, LoadLibraryExW,
        LoadLibraryExA, GetProcAddress, FreeLibrary, FreeLibraryWhenCallbackReturns,
        GetModuleFileNameW, GetModuleFileNameA,
    )
}
