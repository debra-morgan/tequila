//! COM objects in Rust for the Vulkan backend's D3D12 stand-ins (rust/yeet_vkqueue d3d.rs: the
//! device, queues and fences; rust/yeet_vkres resource.rs: resources and heaps): a GUID, the
//! HRESULTs the stand-ins answer, an object's reference count and its vtable built by
//! `interface!`. An rlib, linked into both staticlibs.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/com.rs: `Guid`, the HRESULT constants, `QueryFn`/`AddRefFn`/
//! `ReleaseFn`, `Interface`, `query`, `com_addref`, `com_release` and `interface!`, as is. The
//! port's: `E_FAIL`, `E_OUTOFMEMORY`, `DXGI_ERROR_*`, `IID_*` of D3D12, `query_logged` (logs
//! an interface the stand-in does not have, once per IID, as d3d_vk.c did) and SAFETY comments.
//! Left out: `Retained`, `stub_notimpl` and the class-factory registry (no user here). Changes are
//! listed in rust/pengvin/PORT-CHANGES.md.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// Windows COM `GUID` (16 bytes, little-endian layout matching `guiddef.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn from_fields(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self { data1, data2, data3, data4 }
    }
}

pub type HResult = i32;

pub const S_OK: HResult = 0;
pub const E_INVALIDARG: HResult = 0x8007_0057_u32 as i32;
pub const E_NOTIMPL: HResult = 0x8000_4001_u32 as i32;
pub const E_POINTER: HResult = 0x8000_4003_u32 as i32;
pub const E_NOINTERFACE: HResult = 0x8000_4002_u32 as i32;
pub const E_FAIL: HResult = 0x8000_4005_u32 as i32;
pub const E_OUTOFMEMORY: HResult = 0x8007_000E_u32 as i32;
pub const DXGI_ERROR_NOT_FOUND: HResult = 0x887A_0002_u32 as i32;
pub const DXGI_ERROR_MORE_DATA: HResult = 0x887A_0003_u32 as i32;
pub const DXGI_ERROR_DEVICE_REMOVED: HResult = 0x887A_0005_u32 as i32;

pub const IID_IUNKNOWN: Guid = Guid::from_fields(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
// d3d12.h.
pub const IID_ID3D12_OBJECT: Guid =
    Guid::from_fields(0xc4fec28f, 0x7966, 0x4e95, [0x9f, 0x94, 0xf4, 0x31, 0xcb, 0x56, 0xc3, 0xb8]);
pub const IID_ID3D12_DEVICE_CHILD: Guid =
    Guid::from_fields(0x905db94b, 0xa00c, 0x4140, [0x9d, 0xf5, 0x2b, 0x64, 0xca, 0x9e, 0xa3, 0x57]);
pub const IID_ID3D12_PAGEABLE: Guid =
    Guid::from_fields(0x63ee58fb, 0x1268, 0x4835, [0x86, 0xda, 0xf0, 0x08, 0xce, 0x62, 0xf0, 0xd6]);
pub const IID_ID3D12_DEVICE: Guid =
    Guid::from_fields(0x189819f1, 0x1db6, 0x4b57, [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7]);
pub const IID_ID3D12_FENCE: Guid =
    Guid::from_fields(0x0a753dcf, 0xc4d8, 0x4b91, [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76]);
pub const IID_ID3D12_FENCE1: Guid =
    Guid::from_fields(0x433685fe, 0xe22b, 0x4ca0, [0xa8, 0xdb, 0xb5, 0xb4, 0xf4, 0xdd, 0x0e, 0x4a]);
pub const IID_ID3D12_COMMAND_QUEUE: Guid =
    Guid::from_fields(0x0ec870a6, 0x5d7e, 0x4c22, [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed]);
pub const IID_ID3D12_HEAP: Guid =
    Guid::from_fields(0x6b3b2502, 0x6e51, 0x45b3, [0x90, 0xee, 0x98, 0x84, 0x26, 0x5e, 0x8d, 0xf3]);
pub const IID_ID3D12_HEAP1: Guid =
    Guid::from_fields(0x572f7389, 0x2168, 0x49e3, [0x96, 0x93, 0xd6, 0xdf, 0x58, 0x71, 0xbf, 0x6d]);
pub const IID_ID3D12_RESOURCE: Guid =
    Guid::from_fields(0x696442be, 0xa72e, 0x4059, [0xbc, 0x79, 0x5b, 0x5c, 0x98, 0x04, 0x0f, 0xad]);
pub const IID_ID3D12_RESOURCE1: Guid =
    Guid::from_fields(0x9d5e227a, 0x4430, 0x4161, [0x88, 0xb3, 0x3e, 0xca, 0x6b, 0xb1, 0x6e, 0x19]);
pub const IID_ID3D12_RESOURCE2: Guid =
    Guid::from_fields(0xbe36ec3b, 0xea85, 0x4aeb, [0xa4, 0x5a, 0xe9, 0xd7, 0x64, 0x04, 0xa4, 0x95]);

pub type QueryFn<T> = unsafe extern "win64" fn(*mut T, *const Guid, *mut *mut c_void) -> HResult;
pub type AddRefFn<T> = unsafe extern "win64" fn(*mut T) -> u32;
pub type ReleaseFn<T> = unsafe extern "win64" fn(*mut T) -> u32;

pub trait Interface: Sized {
    const IDS: &'static [Guid];
    /// # Safety
    /// `this` is a live object of this type.
    unsafe fn refs(this: *mut Self) -> *const AtomicU32;
    /// # Safety
    /// `this` is a live object of this type holding a reference the caller gives up.
    unsafe fn release(this: *mut Self);
}

/// # Safety
/// `this` is a live object of `T`; `riid` and `out` are null or valid (COM's QueryInterface).
pub unsafe extern "win64" fn query<T: Interface>(
    this: *mut T,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if out.is_null() || riid.is_null() {
        return E_POINTER;
    }
    // SAFETY: both checked non-null; the caller's IID and out pointer.
    if !T::IDS.contains(unsafe { &*riid }) {
        unsafe { *out = std::ptr::null_mut() };
        return E_NOINTERFACE;
    }
    // SAFETY: `this` is live (the caller's); `out` is writable.
    unsafe {
        com_addref(this);
        *out = this.cast();
    }
    S_OK
}

/// # Safety
/// `this` is a live object of `T`.
pub unsafe extern "win64" fn com_addref<T: Interface>(this: *mut T) -> u32 {
    // SAFETY: the caller's live object.
    unsafe { &*T::refs(this) }.fetch_add(1, Ordering::Relaxed) + 1
}

/// # Safety
/// `this` is a live object of `T`, made by `Box::into_raw`, holding a reference the caller gives up.
pub unsafe extern "win64" fn com_release<T: Interface>(this: *mut T) -> u32 {
    // SAFETY: the caller's live object.
    let count = unsafe { &*T::refs(this) }.fetch_sub(1, Ordering::AcqRel) - 1;
    if count == 0 {
        // SAFETY: `this` was allocated with `Box::into_raw` and refcount hit 0.
        unsafe { drop(Box::from_raw(this)) };
    }
    count
}

/// QueryInterface for a stand-in: [`query`], and an interface it does not have is logged through
/// `log` once per IID ("<what>: QueryInterface {...}: E_NOINTERFACE (the stand-in does not
/// implement it)").
///
/// # Safety
/// As [`query`].
pub unsafe fn query_logged<T: Interface>(
    what: &str,
    this: *mut T,
    riid: *const Guid,
    out: *mut *mut c_void,
    log: fn(&str),
) -> HResult {
    // SAFETY: the caller's arguments, as `query` takes them.
    let hr = unsafe { query(this, riid, out) };
    if hr == E_NOINTERFACE {
        // SAFETY: `query` answers E_NOINTERFACE only with a non-null IID.
        say_iid(what, unsafe { &*riid }, log);
    }
    hr
}

fn say_iid(what: &str, iid: &Guid, log: fn(&str)) {
    static SEEN: Mutex<Vec<Guid>> = Mutex::new(Vec::new());
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.contains(iid) {
            return;
        }
        if seen.len() < 64 {
            seen.push(*iid);
        }
    }
    let d = iid.data4;
    log(&format!(
        "{what}: QueryInterface {{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}}}: \
         E_NOINTERFACE (the stand-in does not implement it)",
        iid.data1, iid.data2, iid.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
    ));
}

#[macro_export]
macro_rules! interface {
    ($object:ident: $vtbl:ident = $table:ident [$($id:ident),+] { $($slots:tt)* }) => {
        $crate::interface! {
            @table $object: $vtbl = $table [$($id),+] {
                QueryInterface: $crate::QueryFn<$object> = $crate::query,
                AddRef: $crate::AddRefFn<$object> = $crate::com_addref,
                Release: $crate::ReleaseFn<$object> = $crate::com_release,
            } { $($slots)* }
        }
    };
    (@table $object:ident: $vtbl:ident = $table:ident [$($id:ident),+] $(via $base:ident)?
        { $($prefix:ident: $kind:ty = $value:expr,)+ }
        { $($slot:ident($($arg:ty),*) $(-> $ret:ty)? = $method:expr;)* }
    ) => {
        impl $crate::Interface for $object {
            const IDS: &'static [$crate::Guid] = &[$($id,)+ $crate::IID_IUNKNOWN];

            unsafe fn refs(this: *mut Self) -> *const std::sync::atomic::AtomicU32 {
                // SAFETY: the caller's live object.
                unsafe { &raw const (*this).$($base.)?refs }
            }

            unsafe fn release(this: *mut Self) {
                // SAFETY: the caller's live object and its own vtable.
                unsafe { ((*(*this).$($base.)?vtbl).Release)(this.cast()) };
            }
        }

        #[repr(C)]
        pub(crate) struct $vtbl {
            $(pub $prefix: $kind,)+
            $(pub $slot: unsafe extern "win64" fn(*mut $object $(, $arg)*) $(-> $ret)?,)*
        }

        static $table: $vtbl = $vtbl {
            $($prefix: $value,)+
            $($slot: $method,)*
        };
    };
}

