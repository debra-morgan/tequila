//! The GDK runtime the title's static stub looked for in xgameruntime.dll: start and stop, the objects
//! behind `QueryApiImpl`, error reports, and what it answers about threads, the system, the title and
//! the launcher, as a PC (src/runtime/runtime_pc.h, notes/runtime.md).
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/xgameruntime.rs, the object from
//! xasync.rs (GPL-3.0-or-later, rust/pengvin/LICENSE); the changes are in rust/pengvin/PORT-CHANGES.md.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::sys::{self, locked};
use crate::xasync::*;
use crate::xtask::*;
use crate::HRESULT;
#[cfg(target_os = "linux")]
use crate::xnetworking;

pub const S_OK: HRESULT = 0;
pub const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
pub const E_ILLEGAL_METHOD_CALL: HRESULT = 0x8000_000E_u32 as i32;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_ABORT: HRESULT = 0x8000_4004_u32 as i32;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_NOT_SUFFICIENT_BUFFER: HRESULT = 0x8007_007A_u32 as i32;
pub const NOT_SUPPORTED: HRESULT = 0x8007_0032_u32 as i32;

pub fn log(line: &str) {
    sys::debug_line(&format!("runtime: {line}"));
}

/// # Safety
/// `out` is null or has room for a `T`.
pub unsafe fn put<T>(out: *mut T, value: T) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: not null, the caller's.
    unsafe { out.write(value) };
    S_OK
}

/// # Safety
/// `buffer` is null or holds `size` bytes; `used` is null or writable.
pub unsafe fn put_string(text: &str, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    let len = text.len() + 1;
    if buffer.is_null() || size < len {
        return E_NOT_SUFFICIENT_BUFFER;
    }
    // SAFETY: the buffer has room for the text and its NUL.
    unsafe {
        buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
        buffer.add(text.len()).write(0);
        put(used, len);
    }
    S_OK
}

/// # Safety
/// `text` is null or ends with a NUL.
unsafe fn text(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller's.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

// ---- the objects behind QueryApiImpl

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl std::fmt::Display for Guid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let d = self.data4;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

/// First word points at the method table; ours are static, so reference counting is a no-op.
#[repr(C)]
pub struct Object {
    vtable: *const *const (),
}

// SAFETY: the table is a static array of function addresses.
unsafe impl Sync for Object {}

impl Object {
    pub const fn new<const N: usize>(methods: &'static Methods<N>) -> Object {
        Object { vtable: methods.0.as_ptr() }
    }
}

/// Slots: `QueryInterface`, `AddRef`, `Release`, then the area's methods from offset 0x18.
pub struct Methods<const N: usize>(pub [*const (); N]);

// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Methods<N> {}

pub type This = *const Object;

pub unsafe extern "win64" fn query_interface(this: This, _iid: *const Guid, out: *mut This) -> HRESULT {
    // SAFETY: the caller's pointer.
    unsafe { put(out, this) }
}

pub extern "win64" fn add_ref(_: This) -> u32 {
    1
}

/// A slot nobody has needed yet.
pub extern "win64" fn missing<const SLOT: usize>(_: This) -> HRESULT {
    log(&format!("runtime object: a method with no known meaning was called (+{:#x})", SLOT * 8));
    E_NOTIMPL
}

/// The API's functions as methods: the object goes first.
macro_rules! methods {
    ($($name:ident = $function:ident($($arg:ident: $type:ty),*) $(-> $result:ty)?;)*) => {
        $(unsafe extern "win64" fn $name(_: This, $($arg: $type),*) $(-> $result)? {
            // SAFETY: the caller's arguments, as the function has them.
            #[allow(unused_unsafe)]
            unsafe { $function($($arg),*) }
        })*
    };
}

methods! {
    m_get_status = XAsyncGetStatus(b: *mut XAsyncBlock, wait: u8) -> HRESULT;
    m_get_result_size = XAsyncGetResultSize(b: *mut XAsyncBlock, out: *mut usize) -> HRESULT;
    m_cancel = XAsyncCancel(b: *mut XAsyncBlock);
    m_run = XAsyncRun(b: *mut XAsyncBlock, work: Option<RunWork>) -> HRESULT;
    m_begin = XAsyncBegin(b: *mut XAsyncBlock, context: *mut c_void, identity: *const c_void,
        name: *const c_char, provider: Option<Provider>) -> HRESULT;
    m_schedule = XAsyncSchedule(b: *mut XAsyncBlock, delay: u32) -> HRESULT;
    m_complete = XAsyncComplete(b: *mut XAsyncBlock, hr: HRESULT, size: usize);
    m_get_result = XAsyncGetResult(b: *mut XAsyncBlock, identity: *const c_void, size: usize,
        buffer: *mut c_void, used: *mut usize) -> HRESULT;
    m_create = XTaskQueueCreate(work: u32, completion: u32, out: *mut QueueHandle) -> HRESULT;
    m_create_composite = XTaskQueueCreateComposite(work: PortHandle, completion: PortHandle,
        out: *mut QueueHandle) -> HRESULT;
    m_get_port = XTaskQueueGetPort(q: QueueHandle, port: u32, out: *mut PortHandle) -> HRESULT;
    m_duplicate = XTaskQueueDuplicateHandle(q: QueueHandle, out: *mut QueueHandle) -> HRESULT;
    m_dispatch = XTaskQueueDispatch(q: QueueHandle, port: u32, timeout: u32) -> bool;
    m_close = XTaskQueueCloseHandle(q: QueueHandle);
    m_submit = XTaskQueueSubmitCallback(q: QueueHandle, port: u32, context: *mut c_void,
        callback: Option<Callback>) -> HRESULT;
    m_submit_delayed = XTaskQueueSubmitDelayedCallback(q: QueueHandle, port: u32, delay: u32,
        context: *mut c_void, callback: Option<Callback>) -> HRESULT;
    m_register_waiter = XTaskQueueRegisterWaiter(q: QueueHandle, port: u32, wait_handle: *mut c_void,
        context: *mut c_void, callback: Option<Callback>, token: *mut u64) -> HRESULT;
    m_unregister_waiter = XTaskQueueUnregisterWaiter(q: QueueHandle, token: u64);
    m_terminate = XTaskQueueTerminate(q: QueueHandle, wait: u8, context: *mut c_void,
        callback: Option<TerminatedCallback>) -> HRESULT;
    m_register_monitor = XTaskQueueRegisterMonitor(q: QueueHandle, context: *mut c_void,
        callback: Option<MonitorCallback>, token: *mut u64) -> HRESULT;
    m_unregister_monitor = XTaskQueueUnregisterMonitor(q: QueueHandle, token: u64);
    m_get_process_queue = XTaskQueueGetCurrentProcessTaskQueue(out: *mut QueueHandle) -> bool;
    m_set_process_queue = XTaskQueueSetCurrentProcessTaskQueue(q: QueueHandle);
    m_is_time_sensitive = XThreadIsTimeSensitive() -> bool;
    m_set_time_sensitive = XThreadSetTimeSensitive(sensitive: u8) -> HRESULT;
    m_check_thread = XThreadAssertNotTimeSensitive();
}

static VTABLE: Methods<31> = Methods([
    query_interface as *const (),      // 0x00
    add_ref as *const (),              // 0x08
    add_ref as *const (),              // 0x10 Release
    m_get_status as *const (),         // 0x18
    m_get_result_size as *const (),    // 0x20
    m_cancel as *const (),             // 0x28
    m_run as *const (),                // 0x30
    m_begin as *const (),              // 0x38
    missing::<8> as *const (),         // 0x40
    m_schedule as *const (),           // 0x48
    m_complete as *const (),           // 0x50
    m_get_result as *const (),         // 0x58
    m_create as *const (),             // 0x60
    m_create_composite as *const (),   // 0x68
    m_get_port as *const (),           // 0x70
    m_duplicate as *const (),          // 0x78
    m_dispatch as *const (),           // 0x80
    m_close as *const (),              // 0x88
    m_submit as *const (),             // 0x90
    m_submit_delayed as *const (),     // 0x98
    m_register_waiter as *const (),    // 0xa0
    m_unregister_waiter as *const (),  // 0xa8
    m_terminate as *const (),          // 0xb0
    m_register_monitor as *const (),   // 0xb8
    m_unregister_monitor as *const (), // 0xc0
    m_get_process_queue as *const (),  // 0xc8
    m_set_process_queue as *const (),  // 0xd0
    m_is_time_sensitive as *const (),  // 0xd8
    m_set_time_sensitive as *const (), // 0xe0
    m_check_thread as *const (),       // 0xe8
    missing::<30> as *const (),        // 0xf0
]);

/// The task queue's, for its interface id too (every thunk of it passes DAT_145f41040 twice).
const TASK_QUEUE: Guid =
    Guid { data1: 0x073b_7dcb, data2: 0x1fcf, data3: 0x4030, data4: [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28] };

static TASK_QUEUE_OBJECT: Object = Object::new(&VTABLE);

/// By provider and interface id. A family whose thunks call the port directly needs no object.
const INTERFACES: &[(Guid, Guid, &Object)] = &[
    (TASK_QUEUE, TASK_QUEUE, &TASK_QUEUE_OBJECT),
    // Only XCurl asks for it, which the game doesn't load.
    #[cfg(target_os = "linux")]
    (xnetworking::PROVIDER, xnetworking::IID_2026, &xnetworking::OBJECT),
];

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xrt_pc_query_api(
    provider: *const Guid,
    iid: *const Guid,
    out: *mut *const Object,
) -> HRESULT {
    static MISSED: Mutex<Vec<(Guid, Guid)>> = Mutex::new(Vec::new());
    // SAFETY: the caller's pointers, null or right.
    let (S_OK, Some(&provider), Some(&iid)) =
        (unsafe { (put(out, std::ptr::null()), provider.as_ref(), iid.as_ref()) })
    else {
        return E_INVALIDARG;
    };
    if let Some(&(_, _, object)) = INTERFACES.iter().find(|(p, i, _)| (*p, *i) == (provider, iid)) {
        // SAFETY: as above.
        return unsafe { put(out, object) };
    }
    let mut missed = locked(&MISSED);
    if !missed.contains(&(provider, iid)) {
        missed.push((provider, iid));
        log(&format!(
            "QueryApiImpl: no implementation of {provider} / {iid} (see notes/xgameruntime-thunks.tsv)"
        ));
    }
    NOT_SUPPORTED
}

// ---- start and stop: nothing to load

#[unsafe(no_mangle)]
pub extern "win64" fn xrt_pc_initialize() -> HRESULT {
    S_OK
}

#[unsafe(no_mangle)]
pub extern "win64" fn xrt_pc_uninitialize() {}

#[unsafe(no_mangle)]
pub extern "win64" fn xrt_pc_InitializeApiImpl(_version: u64, _build: u64) -> HRESULT {
    S_OK
}

#[unsafe(no_mangle)]
pub extern "win64" fn xrt_pc_InitializeApiImplEx(_version: u64, _build: u64, _flags: u64) -> HRESULT {
    S_OK
}

#[unsafe(no_mangle)]
pub extern "win64" fn xrt_pc_InitializeApiImplEx2(
    _version: u64,
    _build: u64,
    _flags: u64,
    _options: *const c_void,
) -> HRESULT {
    S_OK
}

#[unsafe(no_mangle)]
pub extern "win64" fn xrt_pc_UninitializeApiImpl() {}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xrt_pc_QueryApiImpl(
    provider: *const Guid,
    iid: *const Guid,
    out: *mut *const Object,
) -> HRESULT {
    // SAFETY: the caller's.
    unsafe { xrt_pc_query_api(provider, iid, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XErrorReport(hr: HRESULT, message: *const c_char) {
    // SAFETY: the caller's string.
    log(&format!("XErrorReport {hr:#010x}: {}", unsafe { text(message) }));
}

/// XAsync, its provider side, XGame, the launcher, XSystem, the task queue, XThread, errors and game
/// events. Networking (10) stays false: the title then skips XNetworking (FUN_1418e7220).
#[unsafe(no_mangle)]
pub extern "win64" fn XGameRuntimeIsFeatureAvailable(feature: u32) -> bool {
    matches!(feature, 2 | 3 | 5 | 9 | 15 | 16 | 17 | 19 | 20)
}

// ---- XThread

thread_local! {
    static TIME_SENSITIVE: Cell<bool> = const { Cell::new(false) };
    static WARNED: Cell<bool> = const { Cell::new(false) };
}

#[unsafe(no_mangle)]
pub extern "win64" fn XThreadIsTimeSensitive() -> bool {
    TIME_SENSITIVE.get()
}

#[unsafe(no_mangle)]
pub extern "win64" fn XThreadSetTimeSensitive(sensitive: u8) -> HRESULT {
    TIME_SENSITIVE.set(sensitive != 0);
    S_OK
}

/// The console's runtime breaks into the debugger here; on a PC a line in the log is enough.
#[unsafe(no_mangle)]
pub extern "win64" fn XThreadAssertNotTimeSensitive() {
    if TIME_SENSITIVE.get() && !WARNED.replace(true) {
        let thread = std::thread::current().id();
        log(&format!("XThreadAssertNotTimeSensitive: {thread:?} is marked time-sensitive"));
    }
}

// ---- XSystem

/// XSystemDeviceType's PC.
#[unsafe(no_mangle)]
pub extern "win64" fn XSystemGetDeviceType() -> u32 {
    1
}

// Fixed, so nothing identifies the machine. The lengths fit the title's buffers: console id 0x27,
// sandbox 0x10, device id 0x2d (FUN_142228fd0, FUN_145b13970, FUN_142214040).

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XSystemGetConsoleId(size: usize, out: *mut u8, used: *mut usize) -> HRESULT {
    // SAFETY: the title's buffer and pointer.
    unsafe { put_string("00000000000000000000000000000000000001", size, out, used) }
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XSystemGetXboxLiveSandboxId(size: usize, out: *mut u8, used: *mut usize) -> HRESULT {
    // SAFETY: the title's buffer and pointer.
    unsafe { put_string("RETAIL", size, out, used) }
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XSystemGetAppSpecificDeviceId(size: usize, out: *mut u8, used: *mut usize) -> HRESULT {
    // SAFETY: the title's buffer and pointer.
    unsafe { put_string("Z2FtZV9zY2FybGV0dF9tYXN0ZXIgUEMgZGV2aWNlISE=", size, out, used) }
}

/// Major, minor, build, revision (always 0).
type Version = [u16; 4];

#[repr(C)]
pub struct AnalyticsInfo {
    os: Version,
    hosting_os: Version,
    family: [u8; 64],
    form: [u8; 64],
}
const _: () = assert!(size_of::<AnalyticsInfo>() == 0x90);

#[unsafe(no_mangle)]
pub extern "win64" fn XSystemGetAnalyticsInfo() -> AnalyticsInfo {
    fn padded(text: &str) -> [u8; 64] {
        std::array::from_fn(|i| text.as_bytes().get(i).copied().unwrap_or(0))
    }
    let [major, minor, build] = os_version().unwrap_or([10, 0, 0]);
    let os = [major, minor, build, 0];
    AnalyticsInfo { os, hosting_os: os, family: padded("Windows.Desktop"), form: padded("Desktop") }
}

/// The real one: GetVersionEx needs a manifest for that.
#[cfg(windows)]
fn os_version() -> Option<[u16; 3]> {
    /// OSVERSIONINFOW.
    #[repr(C)]
    struct Info {
        size: u32,
        version: [u32; 3],
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut Info) -> i32;
    }
    let mut info = Info { size: size_of::<Info>() as u32, version: [0; 3], platform: 0, service_pack: [0; 128] };
    // SAFETY: `info` says its size.
    (unsafe { RtlGetVersion(&mut info) } == 0).then(|| info.version.map(|part| part as u16))
}

#[cfg(not(windows))]
fn os_version() -> Option<[u16; 3]> {
    None
}

// ---- XGame, the launcher

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_owned)
}

/// `Game/TitleId` of a MicrosoftGame.config: up to 8 hex digits, perhaps after 0x, with any white space.
fn title_id(config: &str) -> Result<u32, &'static str> {
    let id = config
        .find("<Game")
        .and_then(|game| config[game..].split_once("<TitleId>"))
        .ok_or("MicrosoftGame.config has no Game/TitleId")?
        .1;
    let id: String = id.split('<').next().unwrap_or("").split_ascii_whitespace().collect();
    let id = id.strip_prefix("0x").or(id.strip_prefix("0X")).unwrap_or(&id);
    u32::from_str_radix(id, 16).map_err(|_| "Game/TitleId does not parse")
}

/// 0, still with S_OK, if the config beside the exe does not say.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XGameGetXboxTitleId(out: *mut u32) -> HRESULT {
    static ID: OnceLock<u32> = OnceLock::new();
    let id = *ID.get_or_init(|| {
        let config = exe_dir().and_then(|dir| std::fs::read(dir.join("MicrosoftGame.config")).ok());
        config
            .ok_or("no MicrosoftGame.config beside the exe")
            .and_then(|config| title_id(&String::from_utf8_lossy(&config)))
            .unwrap_or_else(|why| {
                log(&format!("XGameGetXboxTitleId: {why}; title id 0"));
                0
            })
    });
    // SAFETY: the title's pointer.
    unsafe { put(out, id) }
}

/// Starts `exe` (this one if empty; beside this one unless absolute) and ends this process; returns only
/// if that fails.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XLaunchNewGame(exe: *const c_char, arguments: *const c_char, _user: *mut c_void) {
    // SAFETY: the title's strings.
    let (exe, arguments) = unsafe { (text(exe), text(arguments)) };
    let path = if exe.is_empty() {
        std::env::current_exe().ok()
    } else {
        // An absolute `exe` replaces the folder.
        exe_dir().map(|dir| dir.join(exe))
    };
    let Some(path) = path else { return };
    log("XLaunchNewGame: relaunching");
    let mut command = std::process::Command::new(path);
    // One line for the new program to split, as the title wrote it.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(&mut command, arguments);
    #[cfg(not(windows))]
    command.args(arguments.split_ascii_whitespace());
    match command.spawn() {
        // PC: unverified: the console ends the title without its exit path; so does this.
        Ok(_) => std::process::exit(0),
        Err(e) => log(&format!("XLaunchNewGame: CreateProcess failed ({e})")),
    }
}

/// Telemetry: taken and dropped.
#[unsafe(no_mangle)]
pub extern "win64" fn XGameEventWrite(
    _user: *mut c_void,
    _service_config: *const c_char,
    _session: *const c_char,
    _event: *const c_char,
    _dimensions: *const c_char,
    _measurements: *const c_char,
) -> HRESULT {
    S_OK
}

#[cfg(test)]
mod tests;
