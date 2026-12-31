//! COM without Windows: each thread's apartment, and task memory from the C heap. The one class is
//! the enumerator of the audio devices (audio/out); `CoCreateInstance` says which other was asked for.

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Mutex;

use yeet_com::{E_INVALIDARG, E_NOTIMPL, E_POINTER, Guid, S_OK};

use super::PROPVARIANT;
use crate::HRESULT;
use crate::audio::out::{CLSID_MMDEVICE_ENUMERATOR, create_enumerator};
use crate::sys::{locked, log};

const S_FALSE: HRESULT = 1;
const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106_u32 as i32;
const CLASS_E_NOAGGREGATION: HRESULT = 0x8004_0110_u32 as i32;
const REGDB_E_CLASSNOTREG: HRESULT = 0x8004_0154_u32 as i32;

const COINIT_APARTMENTTHREADED: u32 = 2;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(ptr: *mut c_void);
}

thread_local! {
    /// How often this thread has initialized COM, and whether as a single-threaded apartment.
    static APARTMENT: Cell<(u32, bool)> = const { Cell::new((0, false)) };
}

pub extern "win64" fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HRESULT {
    if !reserved.is_null() {
        return E_INVALIDARG;
    }
    let wanted = coinit & COINIT_APARTMENTTHREADED != 0;
    match APARTMENT.get() {
        (0, _) => {
            APARTMENT.set((1, wanted));
            S_OK
        }
        (count, single) if single == wanted => {
            APARTMENT.set((count + 1, single));
            S_FALSE
        }
        _ => RPC_E_CHANGED_MODE,
    }
}

/// Whether this thread's apartment is a single-threaded one; none before `CoInitializeEx`.
pub fn apartment() -> Option<bool> {
    let (count, single) = APARTMENT.get();
    (count != 0).then_some(single)
}

pub extern "win64" fn CoUninitialize() {
    let (count, single) = APARTMENT.get();
    APARTMENT.set((count.saturating_sub(1), single));
}

/// # Safety
/// `clsid` and `iid` are null or readable, `out` is null or writable.
pub unsafe extern "win64" fn CoCreateInstance(
    clsid: *const Guid,
    outer: *mut c_void,
    _context: u32,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    static ASKED: Mutex<Option<HashSet<Guid>>> = Mutex::new(None);
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: not null; the caller's promise.
    unsafe { out.write_unaligned(null_mut()) };
    if clsid.is_null() || iid.is_null() {
        return E_POINTER;
    }
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    // SAFETY: not null; the caller's promise.
    let class = unsafe { clsid.read_unaligned() };
    if class == CLSID_MMDEVICE_ENUMERATOR {
        // SAFETY: the caller's promise.
        return unsafe { create_enumerator(iid, out) };
    }
    if locked(&ASKED).get_or_insert_default().insert(class) {
        log(&format!("CoCreateInstance: no class {}; refused", super::guid_text(&class)));
    }
    REGDB_E_CLASSNOTREG
}

pub extern "win64" fn CoTaskMemAlloc(size: usize) -> *mut c_void {
    // SAFETY: malloc has no conditions. Windows gives a block for 0 bytes too.
    unsafe { malloc(size.max(1)) }
}

/// # Safety
/// `ptr` is null or a block of [`CoTaskMemAlloc`] that was not freed.
pub unsafe extern "win64" fn CoTaskMemFree(ptr: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { free(ptr) }
}

/// For the values oleaut32 owns, strings and arrays: nothing here makes any.
///
/// # Safety
/// `pv` is the caller's value; it is left as it is.
pub unsafe fn clear_automation(pv: *mut PROPVARIANT) -> HRESULT {
    // SAFETY: the caller's promise.
    let kind = unsafe { (*pv).vt };
    log(&format!("PropVariantClear: type {kind:#x} belongs to oleaut32, which is not here; refused"));
    E_NOTIMPL
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_apartment_is_the_threads_own() {
        let nothing = null_mut();
        assert_eq!(CoInitializeEx(nothing, 0), S_OK);
        assert_eq!(CoInitializeEx(nothing, 8), S_FALSE);
        assert_eq!(CoInitializeEx(nothing, COINIT_APARTMENTTHREADED), RPC_E_CHANGED_MODE);
        std::thread::spawn(|| assert_eq!(CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED), S_OK)).join().unwrap();
        CoUninitialize();
        CoUninitialize();
        assert_eq!(CoInitializeEx(nothing, COINIT_APARTMENTTHREADED), S_OK);
        CoUninitialize();
        assert_eq!(CoInitializeEx(8 as *mut c_void, 0), E_INVALIDARG);
    }

    #[test]
    fn no_class_is_registered_and_task_memory_is_real() {
        let id = Guid::from_fields(1, 2, 3, [4; 8]);
        let mut out = 8 as *mut c_void;
        // SAFETY: live locals, null, and a block of its own.
        unsafe {
            assert_eq!(CoCreateInstance(&id, null_mut(), 1, &id, &mut out), REGDB_E_CLASSNOTREG);
            assert!(out.is_null());
            assert_eq!(CoCreateInstance(&id, null_mut(), 1, &id, null_mut()), E_POINTER);
            let block = CoTaskMemAlloc(16).cast::<u8>();
            block.write_bytes(7, 16);
            CoTaskMemFree(block.cast());
            CoTaskMemFree(null_mut());
        }
    }
}
