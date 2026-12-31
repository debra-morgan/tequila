//! The process's environment, as Windows keeps it: names in any case. It starts as the host's and is the
//! title's own from then on: the host's isn't written, since other threads may read it meanwhile.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{LazyLock, Mutex};

use yeet_loader::thread::set_last_error;

use crate::sync::{BOOL, FALSE, TRUE};
use crate::text::{Text, read_text, write_text};
use crate::winerror::{ERROR_ENVVAR_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_NOT_ENOUGH_MEMORY, ERROR_SUCCESS};
use crate::{fail, locked};

static VARIABLES: LazyLock<Mutex<BTreeMap<String, String>>> = LazyLock::new(|| {
    let text = |s: std::ffi::OsString| s.to_string_lossy().into_owned();
    Mutex::new(std::env::vars_os().map(|(name, value)| (key(&text(name)), text(value))).collect())
});

fn key(name: &str) -> String {
    name.to_uppercase()
}

/// `None`: the variable goes. `false` for what is no name.
pub fn set_variable(name: &str, value: Option<&str>) -> bool {
    // Windows' own hidden ones begin with `=`.
    if name.is_empty() || name.chars().skip(1).any(|c| c == '=') {
        return false;
    }
    let mut variables = locked(&VARIABLES);
    match value {
        Some(value) => drop(variables.insert(key(name), value.to_owned())),
        None => drop(variables.remove(&key(name))),
    }
    true
}

pub fn variable(name: &str) -> Option<String> {
    locked(&VARIABLES).get(&key(name)).cloned()
}

/// # Safety
/// `name` and `value` are null or NUL-terminated.
unsafe fn set<T: Text>(name: *const T, value: *const T) -> BOOL {
    // SAFETY: the caller's promise.
    let (name, value) = unsafe { (read_text(name), read_text(value)) };
    if name.is_some_and(|name| set_variable(&name, value.as_deref())) {
        return TRUE;
    }
    fail(ERROR_INVALID_PARAMETER, FALSE)
}

/// # Safety
/// `name` is null or NUL-terminated; `buf` is null or holds `size` units.
unsafe fn get<T: Text>(name: *const T, buf: *mut T, size: u32) -> u32 {
    // SAFETY: the caller's promise.
    let Some(value) = (unsafe { read_text(name) }).and_then(|name| variable(&name)) else {
        return fail(ERROR_ENVVAR_NOT_FOUND, 0);
    };
    // An empty one is 0 too.
    set_last_error(ERROR_SUCCESS);
    // SAFETY: the caller's promise.
    unsafe { write_text(&value, buf, size) }
}

/// # Safety
/// As [`set`].
unsafe extern "win64" fn SetEnvironmentVariableA(name: *const u8, value: *const u8) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { set(name, value) }
}

/// # Safety
/// As [`set`].
unsafe extern "win64" fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { set(name, value) }
}

/// # Safety
/// As [`get`].
unsafe extern "win64" fn GetEnvironmentVariableA(name: *const u8, buf: *mut u8, size: u32) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { get(name, buf, size) }
}

/// # Safety
/// As [`get`].
unsafe extern "win64" fn GetEnvironmentVariableW(name: *const u16, buf: *mut u16, size: u32) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { get(name, buf, size) }
}

/// `name=value`, each with its NUL, and a NUL after the last. The block is the C library's.
extern "win64" fn GetEnvironmentStringsW() -> *mut u16 {
    let mut block: Vec<u16> = Vec::new();
    for (name, value) in locked(&VARIABLES).iter() {
        block.extend(format!("{name}={value}\0").encode_utf16());
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    // SAFETY: plain allocation of the size copied.
    let out = unsafe { libc::malloc(size_of_val(&block[..])) }.cast::<u16>();
    if out.is_null() {
        return fail(ERROR_NOT_ENOUGH_MEMORY, null_mut());
    }
    // SAFETY: as long as the block.
    unsafe { out.copy_from_nonoverlapping(block.as_ptr(), block.len()) };
    out
}

/// # Safety
/// `block` is null or from [`GetEnvironmentStringsW`], freed once.
unsafe extern "win64" fn FreeEnvironmentStringsW(block: *mut u16) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { libc::free(block.cast::<c_void>()) };
    TRUE
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        SetEnvironmentVariableA, SetEnvironmentVariableW, GetEnvironmentVariableA, GetEnvironmentVariableW,
        GetEnvironmentStringsW, FreeEnvironmentStringsW,
    )
}

#[cfg(test)]
mod tests {
    use std::ptr::null;

    use yeet_loader::thread::last_error;

    use super::*;

    #[test]
    fn names_in_any_case_and_the_size_when_it_does_not_fit() {
        let mut out = [b'#'; 8];
        // SAFETY: NUL-terminated names and a buffer of the size given.
        unsafe {
            assert_eq!(SetEnvironmentVariableA(c"Yeet_Test".as_ptr().cast(), c"four".as_ptr().cast()), TRUE);
            let name = c"YEET_test".as_ptr().cast();
            assert_eq!(GetEnvironmentVariableA(name, null_mut(), 0), 5);
            assert_eq!(GetEnvironmentVariableA(name, out.as_mut_ptr(), 4), 5);
            assert_eq!(GetEnvironmentVariableA(name, out.as_mut_ptr(), 5), 4);
            assert_eq!(&out, b"four\0###");
            assert_eq!(SetEnvironmentVariableA(name, c"".as_ptr().cast()), TRUE);
            assert_eq!((GetEnvironmentVariableA(name, out.as_mut_ptr(), 8), last_error()), (0, ERROR_SUCCESS));
            assert_eq!(SetEnvironmentVariableA(name, null()), TRUE);
            assert_eq!((GetEnvironmentVariableA(name, out.as_mut_ptr(), 8), last_error()), (0, ERROR_ENVVAR_NOT_FOUND));
            assert_eq!(SetEnvironmentVariableA(c"a=b".as_ptr().cast(), null()), FALSE);
        }
        assert_eq!(variable("path"), std::env::var("PATH").ok());
        let path = format!("PATH={}", variable("path").unwrap());
        // SAFETY: the block ends with an empty string, and is freed once.
        unsafe {
            let block = GetEnvironmentStringsW();
            let mut at = block.cast_const();
            let mut found = false;
            while *at != 0 {
                found |= read_text(at).unwrap() == path;
                at = at.add(crate::text::text_len(at) + 1);
            }
            assert!(found);
            assert_eq!(FreeEnvironmentStringsW(block), TRUE);
        }
    }
}
