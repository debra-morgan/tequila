//! What this crate answers in a Linux process, for the exe and the DLLs `yeet_loader` runs without
//! Wine: winhttp.dll and ws2_32.dll with the game's own code (http.rs, winsock.rs: no server is ever
//! reached), the audio hardware and DirectStorage (audio, dstorage.rs), Media Foundation (refused), COM, random numbers, the machine's memory and processors,
//! xg_xs.dll, the parts of advapi32.dll and crypt32.dll that libHttpClient imports; xgameruntime.dll's
//! lookups; the C runtime's functions without state (src/crt). notes/native-loader.md. What isn't
//! here is `None`, never a stub.
//!
//! The registry has its root keys and nothing in them. No trace session listens to events. The
//! certificate stores are empty: a search for a client certificate finds none, and nothing here
//! checks a certificate or says that one is good.
//!
//! The events and certificate stores are from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE,
//! commit 868b0c8), crates/pengvin-win32/src/stubs.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use yeet_loader::pe::ImportSymbol;
use yeet_loader::{ImportResolver, Provenance, Resolution};

use yeet_gpu::ram::apu_heap::{
    apu_pc_alloc, apu_pc_create_heap, apu_pc_free, apu_pc_is_valid, apu_pc_map_apu, apu_pc_map_virtual,
};
use yeet_xg::{yeet_xg_create_texture_computer, yeet_xg_suggest_swizzle_mode};

pub use crate::audio::out::play_nothing;
use crate::audio::*;
use crate::com::*;
use crate::crypto::{BCryptCloseAlgorithmProvider, BCryptGenRandom, BCryptOpenAlgorithmProvider};
use crate::dstorage::PC_DStorageGetFactory;
use crate::http::*;
use crate::media::*;
use crate::psm::{
    RegisterAppConstrainedChangeNotification, RegisterAppStateChangeNotification,
    UnregisterAppConstrainedChangeNotification, UnregisterAppStateChangeNotification,
};
use crate::sys::{locked, log, set_last_error, wcslen};
use crate::sysinfo::{GetLogicalProcessorInformation, GetLogicalProcessorInformationEx, GlobalMemoryStatusEx};
use crate::winsock;
use crate::xgameruntime::{
    XErrorReport, xrt_pc_InitializeApiImpl, xrt_pc_InitializeApiImplEx, xrt_pc_InitializeApiImplEx2, xrt_pc_QueryApiImpl,
    xrt_pc_UninitializeApiImpl,
};
use crate::{BOOL, FALSE, HANDLE, TRUE};

const ERROR_SUCCESS: u32 = 0;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const E_INVALIDARG: u32 = 0x8007_0057;
const CRYPT_E_NOT_FOUND: u32 = 0x8009_2004;

macro_rules! functions {
    ($name:ident; $($function:ident),+ $(,)?) => {
        match $name {
            $(stringify!($function) => Some($function as *const () as usize),)+
            _ => None,
        }
    };
}

/// Functions of ours by the name their DLL gives them.
macro_rules! named {
    ($name:ident; $($theirs:ident = $ours:ident),+ $(,)?) => {
        match $name {
            $(stringify!($theirs) => Some($ours as *const () as usize),)+
            _ => None,
        }
    };
}

/// The mixer XAudio2, which isn't here. The title's movie player asks for it only in functions the title
/// never calls.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn XAudio2Create(out: *mut *mut c_void, _flags: u32, _processor: u32) -> crate::HRESULT {
    /// REGDB_E_CLASSNOTREG
    const NO_SUCH_CLASS: crate::HRESULT = 0x8004_0154_u32 as i32;
    if out.is_null() {
        return yeet_com::E_POINTER;
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| crate::sys::log("[com] XAudio2Create: refused, no such mixer"));
    // SAFETY: not null; the caller's promise.
    unsafe { out.write(std::ptr::null_mut()) };
    NO_SUCH_CLASS
}

/// ws2_32's functions, which the exe imports by their number.
macro_rules! sockets {
    ($name:ident; $($number:literal $function:ident,)+ ; $($unnumbered:ident),+ $(,)?) => {
        match $name {
            $(stringify!($function) | concat!("#", $number) => Some(winsock::$function as *const () as usize),)+
            $(stringify!($unnumbered) => Some(winsock::$unnumbered as *const () as usize),)+
            _ => None,
        }
    };
}

fn socket_export(name: &str) -> Option<usize> {
    sockets!(name;
        1 accept, 2 bind, 3 closesocket, 4 connect, 5 getpeername, 6 getsockname, 7 getsockopt, 9 htons,
        10 ioctlsocket, 11 inet_addr, 13 listen, 16 recv, 17 recvfrom, 18 select, 19 send, 20 sendto,
        21 setsockopt, 22 shutdown, 23 socket, 52 gethostbyname, 57 gethostname, 111 WSAGetLastError,
        115 WSAStartup, 151 __WSAFDIsSet, ;
        getaddrinfo, freeaddrinfo,
    )
}

/// The `extern "win64"` function that answers `dll`'s `function`, if it is here. A function imported
/// by its number is `#<number>`.
pub fn export(dll: &str, function: &str) -> Option<usize> {
    let dll = dll.to_ascii_lowercase();
    let dll = dll.strip_suffix(".dll").unwrap_or(&dll);
    // advapi32's functions also go by the names of API sets.
    let is_set = |set: &str| dll.starts_with(set);
    if let Some(own) = crate::for_port::export(dll, function) {
        return Some(own);
    }
    match dll {
        "winhttp" => functions!(function;
            WinHttpOpen, WinHttpConnect, WinHttpOpenRequest, WinHttpSendRequest,
            WinHttpReceiveResponse, WinHttpReadData, WinHttpWriteData, WinHttpQueryDataAvailable,
            WinHttpQueryHeaders, WinHttpAddRequestHeaders, WinHttpQueryOption, WinHttpSetOption,
            WinHttpSetTimeouts, WinHttpCloseHandle, WinHttpSetStatusCallback, WinHttpCrackUrl,
        ),
        _ if dll == "advapi32" || is_set("api-ms-win-core-registry-") || is_set("api-ms-win-eventing-provider-") => {
            functions!(function;
                RegOpenKeyW, RegOpenKeyExW, RegQueryValueExW, RegCloseKey,
                EventRegister, EventUnregister, EventSetInformation, EventWriteTransfer,
            )
        }
        // Looked up by name at run time ([`serve_modules`]).
        "xgameruntime" => named!(function;
            QueryApiImpl = xrt_pc_QueryApiImpl, InitializeApiImpl = xrt_pc_InitializeApiImpl,
            InitializeApiImplEx = xrt_pc_InitializeApiImplEx,
            InitializeApiImplEx2 = xrt_pc_InitializeApiImplEx2, XErrorReport = XErrorReport,
            UninitializeApiImpl = xrt_pc_UninitializeApiImpl,
        ),
        _ if is_set("api-ms-win-eventing-classicprovider-") => functions!(function;
            RegisterTraceGuidsW, UnregisterTraceGuids, TraceMessage, GetTraceLoggerHandle,
            GetTraceEnableLevel, GetTraceEnableFlags,
        ),
        _ if matches!(dll, "ole32" | "combase") || is_set("api-ms-win-core-com-") => functions!(function;
            CoInitializeEx, CoUninitialize, CoCreateInstance, CoTaskMemAlloc, CoTaskMemFree, CoCreateGuid,
            StringFromGUID2, PropVariantClear,
        ),
        _ if dll == "kernel32" || is_set("api-ms-win-core-sysinfo-") => functions!(function;
            GlobalMemoryStatusEx, GetLogicalProcessorInformation, GetLogicalProcessorInformationEx,
        ),
        "ws2_32" => socket_export(function),
        "xaudio2_9" if matches!(function, "#1" | "XAudio2Create") => Some(XAudio2Create as *const () as usize),
        "bcrypt" => functions!(function;
            BCryptOpenAlgorithmProvider, BCryptGenRandom, BCryptCloseAlgorithmProvider,
        ),
        "mfplat" => functions!(function;
            MFStartup, MFShutdown, MFCreateAttributes, MFCreateMediaType, MFCreateSourceResolver, MFGetSystemTime,
        ),
        "mfreadwrite" => functions!(function; MFCreateSourceReaderFromMediaSource),
        "xg_xs" => named!(function;
            XGCreateTextureComputer = yeet_xg_create_texture_computer,
            XGSuggestSwizzleMode = yeet_xg_suggest_swizzle_mode,
        ),
        "acphal" => named!(function;
            AcpHalCreate = acp_pc_create, AcpHalAllocateShapeContexts = acp_pc_allocate_shape_contexts,
            AcpHalReleaseShapeContexts = acp_pc_release_shape_contexts, ApuCreateHeap = apu_pc_create_heap,
            ApuAlloc = apu_pc_alloc, ApuFree = apu_pc_free, ApuIsVirtualAddressValid = apu_pc_is_valid,
            ApuMapApuAddress = apu_pc_map_apu, ApuMapVirtualAddress = apu_pc_map_virtual,
        ),
        "xapu" => named!(function;
            XApuConnect = xapu_pc_connect, XApuDisconnect = xapu_pc_disconnect,
            XApuEnqueueCommand = xapu_pc_enqueue, XApuDequeueResult = xapu_pc_dequeue,
            XApuGetResultCount = xapu_pc_result_count,
        ),
        "chad" => named!(function;
            XDspConnectWithMaximumStreamLimit = xdsp_pc_connect, XDspDisconnect = xdsp_pc_disconnect,
            XDspActivate = xdsp_pc_activate, XDspDeactivate = xdsp_pc_deactivate,
            XDspSubmitCommand = xdsp_pc_submit,
        ),
        "xcrdapi" => named!(function; DStorageGetFactory = PC_DStorageGetFactory),
        _ if is_set("api-ms-win-core-psm-appnotify-") => functions!(function;
            RegisterAppStateChangeNotification, UnregisterAppStateChangeNotification,
            RegisterAppConstrainedChangeNotification, UnregisterAppConstrainedChangeNotification,
        ),
        // Not user32 itself: that is rust/yeet_user32.
        _ if is_set("ext-ms-win-rtcore-ntuser-") => crate::exe_window::export(function),
        _ if is_set("api-ms-win-crt-") => crate::crt::linux::export(function),
        "crypt32" => functions!(function;
            CertOpenSystemStoreW, CertFindChainInStore, CertFreeCertificateChain, CertCloseStore,
            CertOpenStore, CertFindCertificateInStore, CertFreeCertificateContext, CryptStringToBinaryW,
        ),
        _ => None,
    }
}

/// Lets `GetModuleHandle` and `LoadLibrary` find xgameruntime.dll, which libHttpClient looks up by
/// name: its functions are the port's own (xgameruntime.rs), as in the game.
pub fn serve_modules() {
    yeet_loader::serve_module("xgameruntime.dll");
}

/// [`export`] as the resolver yeet_loader asks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Win32;

impl ImportResolver for Win32 {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match export(dll, &symbol.to_string()) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Host },
            None => Resolution::Missing,
        }
    }
}

// ---- the registry

/// `HKEY_CLASSES_ROOT` to `HKEY_CURRENT_USER_LOCAL_SETTINGS`, as winreg.h casts them: from a LONG.
fn is_root_key(key: HANDLE) -> bool {
    matches!(key as usize, 0xffff_ffff_8000_0000..=0xffff_ffff_8000_0007)
}

/// # Safety
/// `sub_key` is null or NUL-terminated; `out` is null or writable.
unsafe extern "win64" fn RegOpenKeyExW(
    key: HANDLE,
    sub_key: *const u16,
    _options: u32,
    _access: u32,
    out: *mut HANDLE,
) -> u32 {
    if out.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: not null; the caller's promise.
    let itself = sub_key.is_null() || unsafe { sub_key.read_unaligned() } == 0;
    let (opened, code) = match (is_root_key(key), itself) {
        (false, _) => (null_mut(), ERROR_INVALID_HANDLE),
        (true, true) => (key, ERROR_SUCCESS),
        (true, false) => (null_mut(), ERROR_FILE_NOT_FOUND),
    };
    // SAFETY: not null; the caller's promise.
    unsafe { out.write_unaligned(opened) };
    code
}

/// # Safety
/// As [`RegOpenKeyExW`].
unsafe extern "win64" fn RegOpenKeyW(key: HANDLE, sub_key: *const u16, out: *mut HANDLE) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { RegOpenKeyExW(key, sub_key, 0, 0, out) }
}

/// No key has a value.
extern "win64" fn RegQueryValueExW(
    key: HANDLE,
    _value: *const u16,
    reserved: *mut u32,
    _kind: *mut u32,
    data: *mut u8,
    size: *mut u32,
) -> u32 {
    if !reserved.is_null() || (!data.is_null() && size.is_null()) {
        ERROR_INVALID_PARAMETER
    } else if is_root_key(key) {
        ERROR_FILE_NOT_FOUND
    } else {
        ERROR_INVALID_HANDLE
    }
}

extern "win64" fn RegCloseKey(key: HANDLE) -> u32 {
    if is_root_key(key) { ERROR_SUCCESS } else { ERROR_INVALID_HANDLE }
}

// ---- event tracing: a provider registers, and as no session enables it, its events go nowhere

static PROVIDERS: LazyLock<Mutex<HashSet<u64>>> = LazyLock::new(Mutex::default);
static NEXT_PROVIDER: AtomicU64 = AtomicU64::new(1);

fn provider(handle: u64) -> u32 {
    if locked(&PROVIDERS).contains(&handle) { ERROR_SUCCESS } else { ERROR_INVALID_HANDLE }
}

/// The callback would hear of a session that enables the provider; none does.
///
/// # Safety
/// `handle` is null or writable.
unsafe extern "win64" fn EventRegister(
    id: *const c_void,
    _callback: *const c_void,
    _context: *mut c_void,
    handle: *mut u64,
) -> u32 {
    if id.is_null() || handle.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let new = NEXT_PROVIDER.fetch_add(1, Ordering::Relaxed);
    locked(&PROVIDERS).insert(new);
    // SAFETY: not null; the caller's promise.
    unsafe { handle.write_unaligned(new) };
    ERROR_SUCCESS
}

extern "win64" fn EventUnregister(handle: u64) -> u32 {
    if locked(&PROVIDERS).remove(&handle) { ERROR_SUCCESS } else { ERROR_INVALID_HANDLE }
}

extern "win64" fn EventSetInformation(handle: u64, _class: u32, _info: *const c_void, _size: u32) -> u32 {
    provider(handle)
}

extern "win64" fn EventWriteTransfer(
    handle: u64,
    _event: *const c_void,
    _activity: *const c_void,
    _related: *const c_void,
    _count: u32,
    _data: *const c_void,
) -> u32 {
    provider(handle)
}

// The older kind of provider: its callback, which would enable it, is never called.

/// The classes keep the handles they came with; Windows would fill those in.
///
/// # Safety
/// `handle` is null or writable.
unsafe extern "win64" fn RegisterTraceGuidsW(
    callback: *const c_void,
    _context: *mut c_void,
    control: *const c_void,
    _count: u32,
    _classes: *mut c_void,
    _image: *const u16,
    _resource: *const u16,
    handle: *mut u64,
) -> u32 {
    if callback.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: the caller's promise.
    unsafe { EventRegister(control, null(), null_mut(), handle) }
}

extern "win64" fn UnregisterTraceGuids(handle: u64) -> u32 {
    EventUnregister(handle)
}

/// There is no session whose handle a caller could have. The arguments after `_number` are left alone.
extern "win64" fn TraceMessage(_session: u64, _flags: u32, _id: *const c_void, _number: u16) -> u32 {
    ERROR_INVALID_HANDLE
}

/// For the callback alone, from the header it is given.
extern "win64" fn GetTraceLoggerHandle(_header: *const c_void) -> u64 {
    set_last_error(ERROR_INVALID_PARAMETER);
    u64::MAX
}

extern "win64" fn GetTraceEnableLevel(_session: u64) -> u8 {
    0
}

extern "win64" fn GetTraceEnableFlags(_session: u64) -> u32 {
    0
}

// ---- certificate stores

static STORES: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Mutex::default);

fn is_store(store: HANDLE) -> bool {
    locked(&STORES).contains(&(store as usize))
}

extern "win64" fn CertOpenSystemStoreW(_provider: usize, name: *const u16) -> HANDLE {
    static NEXT: AtomicU64 = AtomicU64::new(0x5300_0000);
    if name.is_null() {
        set_last_error(E_INVALIDARG);
        return null_mut();
    }
    let store = NEXT.fetch_add(4, Ordering::Relaxed) as usize;
    locked(&STORES).insert(store);
    store as HANDLE
}

/// The system stores alone, all empty.
extern "win64" fn CertOpenStore(
    provider: *const u8,
    _encoding: u32,
    crypt: usize,
    _flags: u32,
    name: *const c_void,
) -> HANDLE {
    const CERT_STORE_PROV_SYSTEM_W: usize = 10;
    if provider as usize != CERT_STORE_PROV_SYSTEM_W {
        set_last_error(ERROR_FILE_NOT_FOUND);
        return null_mut();
    }
    CertOpenSystemStoreW(crypt, name.cast())
}

/// An empty store holds no certificate.
extern "win64" fn CertFindCertificateInStore(
    store: HANDLE,
    encoding: u32,
    flags: u32,
    kind: u32,
    wanted: *const c_void,
    previous: *const c_void,
) -> *const c_void {
    CertFindChainInStore(store, encoding, flags, kind, wanted, previous)
}

/// Always TRUE, as on Windows. No certificate was ever given out.
extern "win64" fn CertFreeCertificateContext(_certificate: *const c_void) -> BOOL {
    TRUE
}

/// The bytes of hex digits, in pairs, with white space between the pairs.
fn hex_bytes(text: &[u16]) -> Option<Vec<u8>> {
    let digits: Option<Vec<u8>> = char::decode_utf16(text.iter().copied())
        .map(|c| c.unwrap_or('?'))
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect();
    let digits = digits?;
    let (pairs, rest) = digits.as_chunks::<2>();
    rest.is_empty().then(|| pairs.iter().map(|[high, low]| high << 4 | low).collect())
}

/// Hex only (`CRYPT_STRING_HEX`, `CRYPT_STRING_HEXRAW`); another format is refused and logged.
///
/// # Safety
/// `text` has `len` units, or is NUL-terminated for 0. `size` is writable and says what `out` has room
/// for, unless `out` is null. `skipped` and `used` are null or writable.
unsafe extern "win64" fn CryptStringToBinaryW(
    text: *const u16,
    len: u32,
    format: u32,
    out: *mut u8,
    size: *mut u32,
    skipped: *mut u32,
    used: *mut u32,
) -> BOOL {
    const CRYPT_STRING_HEX: u32 = 4;
    const CRYPT_STRING_HEXRAW: u32 = 12;
    const ERROR_INVALID_DATA: u32 = 13;
    const ERROR_MORE_DATA: u32 = 234;
    let fail = |code| {
        set_last_error(code);
        FALSE
    };
    if text.is_null() || size.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if !matches!(format, CRYPT_STRING_HEX | CRYPT_STRING_HEXRAW) {
        log(&format!("CryptStringToBinaryW: format {format:#x} is not supported"));
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: the caller's promise.
    let text = unsafe { std::slice::from_raw_parts(text, if len == 0 { wcslen(text) } else { len as usize }) };
    let Some(bytes) = hex_bytes(text) else {
        return fail(ERROR_INVALID_DATA);
    };
    // SAFETY: the caller's promise.
    unsafe {
        let room = size.read_unaligned() as usize;
        size.write_unaligned(bytes.len() as u32);
        if !out.is_null() {
            if room < bytes.len() {
                return fail(ERROR_MORE_DATA);
            }
            out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        }
        for (at, value) in [(skipped, 0), (used, format)] {
            if !at.is_null() {
                at.write_unaligned(value);
            }
        }
    }
    TRUE
}

/// An empty store holds no chain.
extern "win64" fn CertFindChainInStore(
    store: HANDLE,
    _encoding: u32,
    _flags: u32,
    _kind: u32,
    _wanted: *const c_void,
    _previous: *const c_void,
) -> *const c_void {
    set_last_error(if is_store(store) { CRYPT_E_NOT_FOUND } else { E_INVALIDARG });
    null()
}

/// No chain was ever given out.
extern "win64" fn CertFreeCertificateChain(_chain: *const c_void) {}

extern "win64" fn CertCloseStore(store: HANDLE, _flags: u32) -> BOOL {
    if store.is_null() || locked(&STORES).remove(&(store as usize)) {
        return TRUE;
    }
    set_last_error(E_INVALIDARG);
    FALSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::{last_error, wide_nul};

    const HKEY_LOCAL_MACHINE: HANDLE = 0x8000_0002_u32 as i32 as isize as HANDLE;

    /// The rows of src/port/imports.tsv for these DLLs: what the exe imports from them.
    #[test]
    fn the_exes_rows_are_answered_and_its_sockets_by_number() {
        let table = include_str!("../../tequila_launch/src/imports.tsv");
        let mut rows = 0;
        for line in table.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            let [dll, function, target, ..] = fields[..] else { continue };
            if !matches!(dll, "ws2_32.dll" | "bcrypt.dll" | "mfplat.dll" | "mfreadwrite.dll" | "xg_xs.dll" | "XCRDAPI.dll")
                && !matches!(dll, "AcpHal.dll" | "xapu.dll" | "chad.dll") {
                continue;
            }
            rows += 1;
            let here = export(dll, function);
            assert!(here.is_some(), "{dll}!{function}");
            if dll == "ws2_32.dll" {
                assert_eq!(here, export(dll, target.strip_prefix("pw32_").unwrap()), "{function}");
            }
        }
        assert_eq!(rows, 57);
        let by_number = Win32.resolve("WS2_32.dll", &ImportSymbol::Ordinal(23));
        let socket = winsock::socket as *const () as usize;
        assert_eq!(by_number, Resolution::Found { address: socket, provenance: Provenance::Host });
        assert_eq!(Win32.resolve("WS2_32.dll", &ImportSymbol::Ordinal(24)), Resolution::Missing);
    }

    #[test]
    fn the_exe_makes_no_window_of_its_own() {
        const ANSI: &str = "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll";
        let at = |dll, name| export(dll, name).unwrap();
        // SAFETY: the functions of those names with their types; null is a class they refuse.
        unsafe {
            let class: unsafe extern "win64" fn(*const c_void) -> u16 = std::mem::transmute(at(ANSI, "RegisterClassExA"));
            let peek: unsafe extern "win64" fn(*mut c_void, *mut c_void, u32, u32, u32) -> i32 =
                std::mem::transmute(at("ext-ms-win-rtcore-ntuser-message-ansi-l1-1-0.dll", "PeekMessageA"));
            assert_eq!((class(null()), peek(null_mut(), null_mut(), 0, 0, 1)), (0, 0));
        }
        assert_eq!(export("user32.dll", "PeekMessageA"), None);
    }

    #[test]
    fn the_registry_is_empty_below_its_roots() {
        let (name, empty, mut key) = (wide_nul(r"Software\Microsoft\GamingServices"), wide_nul(""), null_mut());
        // SAFETY: NUL-terminated names and a live local.
        unsafe {
            assert_eq!(RegOpenKeyExW(HKEY_LOCAL_MACHINE, name.as_ptr(), 0, 0x20019, &mut key), ERROR_FILE_NOT_FOUND);
            assert!(key.is_null());
            assert_eq!(RegOpenKeyW(HKEY_LOCAL_MACHINE, empty.as_ptr(), &mut key), ERROR_SUCCESS);
            assert_eq!(key, HKEY_LOCAL_MACHINE);
            assert_eq!(RegOpenKeyW(null_mut(), name.as_ptr(), &mut key), ERROR_INVALID_HANDLE);
        }
        let ask = |key| RegQueryValueExW(key, name.as_ptr(), null_mut(), null_mut(), null_mut(), null_mut());
        assert_eq!((ask(HKEY_LOCAL_MACHINE), ask(8 as HANDLE)), (ERROR_FILE_NOT_FOUND, ERROR_INVALID_HANDLE));
        assert_eq!((RegCloseKey(HKEY_LOCAL_MACHINE), RegCloseKey(null_mut())), (ERROR_SUCCESS, ERROR_INVALID_HANDLE));
    }

    #[test]
    fn a_provider_registers_once_and_its_events_go_nowhere() {
        let (id, mut handle) = ([0u8; 16], 0);
        let write = |handle| EventWriteTransfer(handle, null(), null(), null(), 0, null());
        // SAFETY: a live local.
        assert_eq!(unsafe { EventRegister(id.as_ptr().cast(), null(), null_mut(), &mut handle) }, ERROR_SUCCESS);
        assert_eq!((write(handle), EventSetInformation(handle, 2, null(), 0)), (ERROR_SUCCESS, ERROR_SUCCESS));
        assert_eq!((EventUnregister(handle), EventUnregister(handle)), (ERROR_SUCCESS, ERROR_INVALID_HANDLE));
        assert_eq!(write(handle), ERROR_INVALID_HANDLE);
    }

    #[test]
    fn a_certificate_store_holds_no_certificate() {
        let store = CertOpenSystemStoreW(0, wide_nul("MY").as_ptr());
        assert!(!store.is_null());
        assert!(CertFindChainInStore(store, 1, 0, 1, null(), null()).is_null());
        assert_eq!(last_error(), CRYPT_E_NOT_FOUND);
        assert_eq!((CertCloseStore(store, 0), CertCloseStore(store, 0)), (TRUE, FALSE));
        assert!(CertFindChainInStore(store, 1, 0, 1, null(), null()).is_null());
        assert_eq!(last_error(), E_INVALIDARG);
    }

    #[test]
    fn a_system_store_opens_empty_and_hex_becomes_bytes() {
        let store = CertOpenStore(10 as *const u8, 0, 0, 1 << 16, wide_nul("MY").as_ptr().cast());
        assert!(!store.is_null() && CertFindCertificateInStore(store, 0x10001, 0, 0x10000, null(), null()).is_null());
        assert_eq!((last_error(), CertCloseStore(store, 0)), (CRYPT_E_NOT_FOUND, TRUE));
        assert!(CertOpenStore(2 as *const u8, 0, 0, 0, null()).is_null());

        let (mut out, mut size) = ([0u8; 4], 4);
        let mut read = |text: &str, format, out: *mut u8| {
            // SAFETY: a NUL-terminated string and live locals.
            let ok = unsafe {
                CryptStringToBinaryW(wide_nul(text).as_ptr(), 0, format, out, &mut size, null_mut(), null_mut())
            };
            (ok, std::mem::replace(&mut size, 4))
        };
        assert_eq!(read("0aFF 10", 4, out.as_mut_ptr()), (TRUE, 3));
        assert_eq!(read("0011223344", 4, null_mut()), (TRUE, 5));
        assert_eq!((read("0011223344", 4, out.as_mut_ptr()).0, last_error()), (FALSE, 234));
        assert_eq!((read("0g", 4, out.as_mut_ptr()).0, last_error()), (FALSE, 13));
        assert_eq!((read("abc", 4, out.as_mut_ptr()).0, last_error()), (FALSE, 13));
        assert_eq!(read("AAAA", 1, out.as_mut_ptr()).0, FALSE);
        assert_eq!(out, [0x0a, 0xff, 0x10, 0]);
    }
}
