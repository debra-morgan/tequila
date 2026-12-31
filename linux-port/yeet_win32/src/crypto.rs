//! bcrypt.dll: the random numbers the title asks for. It opens no other algorithm.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/stubs.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use crate::sys::{fill_random, locked, wide_to_string};
use crate::{HANDLE, NTSTATUS};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

const STATUS_SUCCESS: NTSTATUS = 0;
const STATUS_INVALID_HANDLE: NTSTATUS = 0xC000_0008_u32 as i32;
const STATUS_INVALID_PARAMETER: NTSTATUS = 0xC000_000D_u32 as i32;
const STATUS_NOT_SUPPORTED: NTSTATUS = 0xC000_00BB_u32 as i32;

#[unsafe(export_name = "pw32_BCryptGenRandom")]
pub unsafe extern "win64" fn BCryptGenRandom(
    _alg: HANDLE,
    buf: *mut u8,
    len: u32,
    _flags: u32,
) -> NTSTATUS {
    if buf.is_null() && len > 0 {
        return STATUS_INVALID_PARAMETER;
    }
    if len == 0 {
        return STATUS_SUCCESS;
    }
    // SAFETY: caller promises `buf` is writable for `len` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf, len as usize) };
    if fill_random(slice) {
        STATUS_SUCCESS
    } else {
        STATUS_INVALID_PARAMETER
    }
}

static NEXT_BCRYPT: AtomicUsize = AtomicUsize::new(0x5000_0000);
static BCRYPT_ALGS: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Mutex::default);

#[unsafe(export_name = "pw32_BCryptOpenAlgorithmProvider")]
pub unsafe extern "win64" fn BCryptOpenAlgorithmProvider(
    out: *mut HANDLE,
    alg_id: *const u16,
    _impl: *const u16,
    _flags: u32,
) -> NTSTATUS {
    if out.is_null() || alg_id.is_null() {
        return STATUS_INVALID_PARAMETER;
    }
    // SAFETY: NUL-terminated UTF-16 algorithm id.
    let Some(name) = (unsafe { wide_to_string(alg_id) }) else {
        return STATUS_INVALID_PARAMETER;
    };
    match name.to_ascii_uppercase().as_str() {
        "RNG" => {},
        _ => return STATUS_NOT_SUPPORTED,
    };
    let id = NEXT_BCRYPT.fetch_add(4, Ordering::Relaxed);
    locked(&BCRYPT_ALGS).insert(id);
    // SAFETY: caller's writable handle pointer.
    unsafe { *out = id as HANDLE };
    STATUS_SUCCESS
}

#[unsafe(export_name = "pw32_BCryptCloseAlgorithmProvider")]
pub unsafe extern "win64" fn BCryptCloseAlgorithmProvider(alg: HANDLE, _flags: u32) -> NTSTATUS {
    match locked(&BCRYPT_ALGS).remove(&(alg as usize)) {
        true => STATUS_SUCCESS,
        false => STATUS_INVALID_HANDLE,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_numbers_and_only_those() {
        let mut alg: HANDLE = std::ptr::null_mut();
        let open = |name: &str, alg: &mut HANDLE| {
            let name = crate::sys::wide_nul(name);
            unsafe { BCryptOpenAlgorithmProvider(alg, name.as_ptr(), std::ptr::null(), 0) }
        };
        assert_eq!(open("AES", &mut alg), STATUS_NOT_SUPPORTED);
        assert_eq!(open("RNG", &mut alg), STATUS_SUCCESS);
        let mut bytes = [0u8; 32];
        assert_eq!(unsafe { BCryptGenRandom(alg, bytes.as_mut_ptr(), 32, 0) }, STATUS_SUCCESS);
        assert_ne!(bytes, [0; 32]);
        assert_eq!(unsafe { BCryptCloseAlgorithmProvider(alg, 0) }, STATUS_SUCCESS);
        assert_eq!(unsafe { BCryptCloseAlgorithmProvider(alg, 0) }, STATUS_INVALID_HANDLE);
    }
}
