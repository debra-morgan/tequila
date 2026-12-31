//! api-ms-win-core-com-l1-1-0.dll. New GUIDs, their text and PropVariantClear are PengVIn's code;
//! `forward!` hands the rest to Wine's COM while speech and XAudio2 still come
//! from it: an object and its memory have to be made and freed by the same COM. On Linux
//! com/linux.rs answers for it.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/stubs.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use crate::sys::{fill_random, wide_nul, write_units};
use crate::HRESULT;
use yeet_com::{E_INVALIDARG, Guid, S_OK};
use std::ffi::{c_int, c_void};

/// Each function in the DLL's name, and `host::` for our own calls to it.
macro_rules! forward {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)+) => {
        #[cfg(windows)]
        mod host {
            use super::*;
            #[link(name = "ole32")]
            unsafe extern "system" {
                $(pub fn $name($($arg: $ty),*) $(-> $ret)?;)+
                pub fn PropVariantClear(pv: *mut PROPVARIANT) -> HRESULT;
            }
        }
        $(
            /// # Safety
            /// As Windows' function of this name.
            #[cfg(windows)]
            #[unsafe(export_name = concat!("pw32_", stringify!($name)))]
            pub unsafe extern "win64" fn $name($($arg: $ty),*) $(-> $ret)? {
                // SAFETY: the caller's arguments, unchanged.
                unsafe { host::$name($($arg),*) }
            }
        )+
    };
}

forward! {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> HRESULT;
    fn CoTaskMemAlloc(size: usize) -> *mut c_void;
    fn CoTaskMemFree(ptr: *mut c_void);
    fn CoAddRefServerProcess() -> u32;
    fn CoReleaseServerProcess() -> u32;
    fn CoCreateFreeThreadedMarshaler(outer: *mut c_void, out: *mut *mut c_void) -> HRESULT;
    fn CoGetApartmentType(kind: *mut i32, qualifier: *mut i32) -> HRESULT;
    fn CoGetContextToken(token: *mut usize) -> HRESULT;
    fn CoGetInterfaceAndReleaseStream(stream: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> HRESULT;
    fn CoGetObjectContext(iid: *const Guid, out: *mut *mut c_void) -> HRESULT;
    fn CoMarshalInterThreadInterfaceInStream(iid: *const Guid, object: *mut c_void, stream: *mut *mut c_void) -> HRESULT;
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::apartment;
#[cfg(target_os = "linux")]
pub use linux::{CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoTaskMemFree, CoUninitialize};

/// Linux' side of what [`PropVariantClear`] calls. The tests only note what is freed.
#[cfg(not(windows))]
mod host {
    #[cfg(not(test))]
    pub use super::linux::CoTaskMemFree;
    pub use super::linux::clear_automation as PropVariantClear;

    #[cfg(test)]
    pub static FREED: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    #[cfg(test)]
    pub unsafe fn CoTaskMemFree(ptr: *mut std::ffi::c_void) {
        crate::sys::locked(&FREED).push(ptr as usize);
    }
}

#[unsafe(export_name = "pw32_CoCreateGuid")]
pub unsafe extern "win64" fn CoCreateGuid(out: *mut Guid) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut bytes = [0u8; 16];
    if !fill_random(&mut bytes) {
        return E_INVALIDARG;
    }
    // The version is data3's top nibble: byte 7, little-endian (PengVIn sets byte 6).
    bytes[7] = (bytes[7] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    // SAFETY: caller's writable `GUID`.
    unsafe {
        *out = Guid::from_fields(
            u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
            u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
            bytes[8..16].try_into().unwrap(),
        );
    }
    S_OK
}

#[unsafe(export_name = "pw32_StringFromGUID2")]
pub unsafe extern "win64" fn StringFromGUID2(
    guid: *const Guid,
    out: *mut u16,
    cap: c_int,
) -> c_int {
    if guid.is_null() || out.is_null() || cap < 39 {
        return 0;
    }
    // SAFETY: readable `guid`.
    write_units(&wide_nul(&guid_text(unsafe { &*guid })), out, cap)
}

pub(crate) fn guid_text(guid: &Guid) -> String {
    let Guid { data1, data2, data3, data4: [hi, lo, node @ ..] } = *guid;
    let node: String = node.iter().map(|b| format!("{b:02X}")).collect();
    format!("{{{data1:08X}-{data2:04X}-{data3:04X}-{hi:02X}{lo:02X}-{node}}}")
}

/// `PROPVARIANT` (24 bytes on x64): the type, three reserved words, then the value, whose
/// counted forms (`CA*`, `BLOB`) are a `u32` count at 8 and a pointer at 16.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PROPVARIANT {
    pub vt: u16,
    pub reserved: [u16; 3],
    pub value: [u64; 2],
}

const STG_E_INVALIDPARAMETER: HRESULT = 0x8003_0057_u32 as i32;

const VT_BSTR: u16 = 8;
const VT_DISPATCH: u16 = 9;
const VT_VARIANT: u16 = 12;
const VT_UNKNOWN: u16 = 13;
const VT_LPSTR: u16 = 30;
const VT_LPWSTR: u16 = 31;
const VT_BLOB: u16 = 65;
const VT_STREAM: u16 = 66;
const VT_STORAGE: u16 = 67;
const VT_STREAMED_OBJECT: u16 = 68;
const VT_STORED_OBJECT: u16 = 69;
const VT_BLOB_OBJECT: u16 = 70;
const VT_CF: u16 = 71;
const VT_CLSID: u16 = 72;
const VT_VECTOR: u16 = 0x1000;
const VT_ARRAY: u16 = 0x2000;

fn propvariant_type_valid(vt: u16) -> bool {
    let scalar = matches!(vt, 0..=11 | 13 | 14 | 16..=23);
    let pointer = matches!(vt, VT_LPSTR | VT_LPWSTR | VT_BLOB..=VT_CLSID) || vt == 64;
    let vector = vt & VT_VECTOR != 0
        && matches!(vt & !VT_VECTOR, 2..=8 | 10..=12 | 16..=21 | 30 | 31 | 64 | 71 | 72);
    let array = vt & VT_ARRAY != 0 && matches!(vt & !VT_ARRAY, 2..=14 | 16..=19 | 22 | 23);
    scalar || pointer || vector || array
}

unsafe fn release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    // SAFETY: a COM object: its first word is its vtable.
    unsafe {
        let vtable = *obj.cast::<*const usize>();
        let release =
            std::mem::transmute::<usize, extern "win64" fn(*mut c_void) -> u32>(*vtable.add(2));
        release(obj);
    }
}

/// `PropVariantClear` (combase): frees what the value owns by its type, then zeroes it (type
/// VT_EMPTY). An unknown type is zeroed too, with STG_E_INVALIDPARAMETER, as Windows does.
#[unsafe(export_name = "pw32_PropVariantClear")]
pub unsafe extern "win64" fn PropVariantClear(pv: *mut PROPVARIANT) -> HRESULT {
    if pv.is_null() {
        return S_OK;
    }
    // SAFETY: caller's `PROPVARIANT`.
    let var = unsafe { &mut *pv };
    let vt = var.vt;
    // BSTRs and SAFEARRAYs come from oleaut32 (Wine's), so Wine's own clear gives them back.
    if matches!(vt, VT_BSTR) || vt & VT_ARRAY != 0 || vt == VT_VECTOR | VT_BSTR {
        // SAFETY: the caller's `PROPVARIANT`.
        return unsafe { host::PropVariantClear(pv) };
    }
    if !propvariant_type_valid(vt) {
        *var = PROPVARIANT::default();
        return STG_E_INVALIDPARAMETER;
    }
    let ptr = var.value[0] as *mut c_void;
    let count = var.value[0] as u32 as usize;
    let elems = var.value[1] as *mut c_void;
    // SAFETY: the value is what its type says, allocated with CoTaskMemAlloc where it owns
    // memory.
    unsafe {
        match vt {
            VT_DISPATCH | VT_UNKNOWN | VT_STREAM | VT_STORAGE | VT_STREAMED_OBJECT
            | VT_STORED_OBJECT => release(ptr),
            VT_LPSTR | VT_LPWSTR | VT_CLSID => host::CoTaskMemFree(ptr),
            VT_BLOB | VT_BLOB_OBJECT => host::CoTaskMemFree(elems),
            VT_CF => {
                if !ptr.is_null() {
                    host::CoTaskMemFree(*ptr.cast::<*mut c_void>().add(1));
                    host::CoTaskMemFree(ptr);
                }
            }
            _ if vt & VT_VECTOR != 0 => {
                match vt & !VT_VECTOR {
                    VT_VARIANT => {
                        for i in 0..count {
                            PropVariantClear(elems.cast::<PROPVARIANT>().add(i));
                        }
                    }
                    VT_LPSTR | VT_LPWSTR => {
                        for i in 0..count {
                            host::CoTaskMemFree(*elems.cast::<*mut c_void>().add(i));
                        }
                    }
                    VT_CF => {
                        // CLIPDATA is 16 bytes: its data pointer at 8.
                        for i in 0..count {
                            host::CoTaskMemFree(*elems.cast::<*mut c_void>().add(i * 2 + 1));
                        }
                    }
                    _ => {}
                }
                host::CoTaskMemFree(elems);
            }
            _ => {}
        }
    }
    *var = PROPVARIANT::default();
    S_OK
}

// They look into the build machine's side of `sys` or `host`.
#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn guid_text_is_as_windows_writes_it() {
        let guid = Guid::from_fields(0x0123_4567, 0x89AB, 0xCDEF, [1, 2, 3, 4, 5, 6, 7, 8]);
        let mut out = [0u16; 39];
        assert_eq!(unsafe { StringFromGUID2(&guid, out.as_mut_ptr(), 39) }, 39);
        let text = String::from_utf16_lossy(&out[..38]);
        assert_eq!(text, "{01234567-89AB-CDEF-0102-030405060708}");
        assert_eq!(unsafe { StringFromGUID2(&guid, out.as_mut_ptr(), 38) }, 0);
    }

    #[test]
    fn new_guids_are_random_version_4() {
        let mut a = Guid::from_fields(0, 0, 0, [0; 8]);
        let mut b = a;
        assert_eq!(unsafe { CoCreateGuid(&mut a) }, S_OK);
        assert_eq!(unsafe { CoCreateGuid(&mut b) }, S_OK);
        assert_ne!(a, b);
        assert_eq!((a.data3 >> 12, a.data4[0] >> 6), (4, 2));
    }

    #[test]
    fn clear_frees_what_the_value_owns() {
        let mut text = PROPVARIANT { vt: VT_LPWSTR, reserved: [0; 3], value: [0x1230, 0] };
        assert_eq!(unsafe { PropVariantClear(&mut text) }, S_OK);
        assert_eq!((text.vt, text.value[0]), (0, 0));
        let mut names = [0x2340usize, 0x3450];
        let list = names.as_mut_ptr() as u64;
        let mut list_value =
            PROPVARIANT { vt: VT_VECTOR | VT_LPWSTR, reserved: [0; 3], value: [2, list] };
        assert_eq!(unsafe { PropVariantClear(&mut list_value) }, S_OK);
        let freed = crate::sys::locked(&host::FREED).clone();
        assert!([0x1230, 0x2340, 0x3450, list as usize].iter().all(|p| freed.contains(p)));
        let mut unknown = PROPVARIANT { vt: 0x0FFF, ..PROPVARIANT::default() };
        assert_eq!(unsafe { PropVariantClear(&mut unknown) }, STG_E_INVALIDPARAMETER);
        assert_eq!(unknown.vt, 0);
    }
}
