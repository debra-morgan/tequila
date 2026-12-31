//! Windows functions tequila asks for that yeet's modules don't have. One that Linux can't do is refused with
//! an error, as Windows refuses; it never says that something was done which was not.

use std::ffi::{c_char, c_int, c_void};

use yeet_loader::pe::ImportSymbol;
use yeet_loader::thread::set_last_error;
use yeet_loader::{ImportResolver, Provenance, Resolution};

type Bool = i32;
type Handle = usize;
const TRUE: Bool = 1;
const FALSE: Bool = 0;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_NOACCESS: u32 = 998;
/// `GetCurrentProcess()` and `GetCurrentThread()`.
const THIS_PROCESS: Handle = usize::MAX;
const THIS_THREAD: Handle = usize::MAX - 1;

fn refuse(code: u32) -> Bool {
    set_last_error(code);
    FALSE
}

macro_rules! table {
    ($($library:literal: $($function:ident),+;)+) => {
        fn listed(library: &str, function: &str) -> Option<usize> {
            match (library, function) {
                $($(($library, stringify!($function)) => Some($function as *const () as usize),)+)+
                _ => None,
            }
        }
    };
}

table! {
    "kernel32":
        GetACP, AreFileApisANSI, GetActiveProcessorCount, GetCurrentProcessorNumber, GetThreadErrorMode, SetThreadErrorMode,
        SetPriorityClass, SetThreadInformation, SetThreadIdealProcessor, GetLargePageMinimum, GetPhysicallyInstalledSystemMemory,
        PrefetchVirtualMemory, VirtualLock, VirtualUnlock, FlushInstructionCache, WriteProcessMemory, GetExitCodeProcess,
        QueryThreadCycleTime, SetCurrentDirectoryW, GetDriveTypeW, SetProcessWorkingSetSize, K32EmptyWorkingSet,
        K32EnumProcessModules, CreateFileMappingW, GetOverlappedResultEx;
    "advapi32": OpenProcessToken;
    "ntdll": wine_get_version;
    "winmm": timeEndPeriod;
    "avrt": AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority;
    "user32": SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext;
    "crt": sqrt, sqrtf, tanh, tanhf, hypot, log10, memchr, _strdup, wcscpy;
}

/// What Linux has nothing for: each fails with the code Windows gives where it lacks it too. `arguments` only counts them.
macro_rules! refused {
    ($($library:literal $function:ident($($argument:ident),*) -> $kind:ty = $failed:expr, $code:expr;)+) => {
        fn refused(library: &str, function: &str) -> Option<usize> {
            $({
                extern "win64" fn $function($($argument: usize),*) -> $kind {
                    $(let _ = $argument;)*
                    tracing::debug!(concat!(stringify!($function), " refused"));
                    set_last_error($code);
                    $failed
                }
                if library == $library && function == stringify!($function) {
                    return Some($function as *const () as usize);
                }
            })+
            None
        }
    };
}

const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
const CLASS_NOT_REGISTERED: i32 = 0x8004_0154_u32 as i32;
const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002_u32 as i32;
const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BB_u32 as i32;
const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100_u32 as i32;
const PDH_NO_OBJECT: u32 = 0xC000_0BB8;
const CR_FAILURE: u32 = 0x13;
const FILE_NOT_FOUND: u32 = 2;
const ERROR_NOT_FOUND: u32 = 1168;

refused! {
    // Privileges and jobs.
    "advapi32" AdjustTokenPrivileges(a, b, c, d, e, f) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "advapi32" GetTokenInformation(a, b, c, d, e) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "advapi32" LookupPrivilegeValueA(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "advapi32" LookupPrivilegeValueW(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" CreateJobObjectW(a, b) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "kernel32" AssignProcessToJobObject(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" SetInformationJobObject(a, b, c, d) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" OpenProcess(a, b, c) -> Handle = 0, ERROR_NOT_SUPPORTED;
    // The registry is empty.
    "advapi32" RegGetValueW(a, b, c, d, e, f, g) -> u32 = FILE_NOT_FOUND, FILE_NOT_FOUND;
    // What the system says of itself.
    "ntdll" NtQuerySystemInformation(a, b, c, d) -> i32 = STATUS_NOT_IMPLEMENTED, ERROR_NOT_SUPPORTED;
    "ntdll" NtQueryInformationThread(a, b, c, d, e) -> i32 = STATUS_NOT_IMPLEMENTED, ERROR_NOT_SUPPORTED;
    "ntdll" NtGetNextThread(a, b, c, d, e, f) -> i32 = STATUS_NOT_IMPLEMENTED, ERROR_NOT_SUPPORTED;
    "kernel32" GetSystemFirmwareTable(a, b, c, d) -> u32 = 0, ERROR_NOT_SUPPORTED;
    "kernel32" GetSystemTimes(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" GetProcessIoCounters(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" GetProcessWorkingSetSize(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" K32QueryWorkingSetEx(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" GetUserPreferredUILanguages(a, b, c, d) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "pdh" PdhOpenQueryW(a, b, c) -> u32 = PDH_NO_OBJECT, ERROR_NOT_SUPPORTED;
    "pdh" PdhAddEnglishCounterW(a, b, c, d) -> u32 = PDH_NO_OBJECT, ERROR_NOT_SUPPORTED;
    "pdh" PdhCollectQueryData(a) -> u32 = PDH_NO_OBJECT, ERROR_NOT_SUPPORTED;
    "pdh" PdhGetFormattedCounterValue(a, b, c, d) -> u32 = PDH_NO_OBJECT, ERROR_NOT_SUPPORTED;
    "pdh" PdhCloseQuery(a) -> u32 = PDH_NO_OBJECT, ERROR_NOT_SUPPORTED;
    // Windows' own way to the driver.
    "gdi32" D3DKMTOpenAdapterFromLuid(a) -> i32 = STATUS_NOT_SUPPORTED, ERROR_NOT_SUPPORTED;
    "gdi32" D3DKMTQueryAdapterInfo(a) -> i32 = STATUS_NOT_SUPPORTED, ERROR_NOT_SUPPORTED;
    "gdi32" D3DKMTQueryStatistics(a) -> i32 = STATUS_NOT_SUPPORTED, ERROR_NOT_SUPPORTED;
    "gdi32" D3DKMTCloseAdapter(a) -> i32 = STATUS_NOT_SUPPORTED, ERROR_NOT_SUPPORTED;
    // Threads other than one's own, and what a mapping was made from.
    "kernel32" GetThreadContext(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" TerminateThread(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" Thread32First(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" Thread32Next(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" K32GetMappedFileNameW(a, b, c, d) -> u32 = 0, ERROR_NOT_SUPPORTED;
    "kernel32" AddDllDirectory(a) -> Handle = 0, ERROR_NOT_SUPPORTED;
    // Reads under way always end by themselves.
    "kernel32" CancelIoEx(a, b) -> Bool = FALSE, ERROR_NOT_FOUND;
    // The C runtime's: `SIG_ERR`, and no file numbers.
    "crt" signal(a, b) -> usize = usize::MAX, ERROR_NOT_SUPPORTED;
    "crt" _fileno(a) -> i32 = -1, ERROR_NOT_SUPPORTED;
    "crt" _setmode(a, b) -> i32 = -1, ERROR_NOT_SUPPORTED;
    // Signatures of files.
    "wintrust" WinVerifyTrust(a, b, c) -> i32 = TRUST_E_NOSIGNATURE, ERROR_NOT_SUPPORTED;
    "crypt32" CryptHashCertificate2(a, b, c, d, e, f, g) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    // The Windows shell and its services.
    "combase" CoIncrementMTAUsage(a) -> i32 = E_NOTIMPL, ERROR_NOT_SUPPORTED;
    "kernel32" RoGetActivationFactory(a, b, c) -> i32 = CLASS_NOT_REGISTERED, ERROR_NOT_SUPPORTED;
    "shell32" SHGetKnownFolderPath(a, b, c, d) -> i32 = E_NOTIMPL, ERROR_NOT_SUPPORTED;
    "shell32" SHCreateItemFromParsingName(a, b, c, d) -> i32 = E_NOTIMPL, ERROR_NOT_SUPPORTED;
    "winmm" PlaySoundW(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    // Gamepads past the usual way: there are none to list.
    "cfgmgr32" CM_Register_Notification(a, b, c, d) -> u32 = CR_FAILURE, ERROR_NOT_SUPPORTED;
    "cfgmgr32" CM_Unregister_Notification(a) -> u32 = CR_FAILURE, ERROR_NOT_SUPPORTED;
    "setupapi" SetupDiGetClassDevsW(a, b, c, d) -> Handle = usize::MAX, ERROR_NOT_SUPPORTED;
    "setupapi" SetupDiEnumDeviceInterfaces(a, b, c, d, e) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "setupapi" SetupDiGetDeviceInterfaceDetailW(a, b, c, d, e, f) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "setupapi" SetupDiDestroyDeviceInfoList(a) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
}

/// The API sets are the same functions under other names.
fn stem(dll: &str) -> String {
    let dll = dll.to_ascii_lowercase();
    let stem = dll.strip_suffix(".dll").unwrap_or(&dll);
    match stem {
        "kernelbase" => "kernel32",
        "ucrtbase" => "crt",
        s if s.starts_with("api-ms-win-core-") => "kernel32",
        s if s.starts_with("api-ms-win-crt-") => "crt",
        s => s,
    }
    .to_owned()
}

/// What Windows' kernel32 passes on from the C++ runtime, which is mapped with the program.
fn runtimes(library: &str, function: &str) -> Option<usize> {
    if library != "kernel32" || function != "__C_specific_handler" {
        return None;
    }
    yeet_loader::proc_address(yeet_loader::module_named("vcruntime140.dll")?, function, &|_, _| None)
}

/// Answers with this file's functions; behind yeet's modules.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Windows;

impl ImportResolver for Windows {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let ImportSymbol::Name { name, .. } = symbol else { return Resolution::Missing };
        let library = stem(dll);
        match listed(&library, name).or_else(|| refused(&library, name)).or_else(|| runtimes(&library, name)) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Host },
            None => Resolution::Missing,
        }
    }
}

/// UTF-8, as yeet's kernel32 reads `CP_ACP`.
extern "win64" fn GetACP() -> u32 {
    65001
}

extern "win64" fn AreFileApisANSI() -> Bool {
    TRUE
}

extern "win64" fn GetActiveProcessorCount(_group: u16) -> u32 {
    std::thread::available_parallelism().map_or(0, |n| u32::try_from(n.get()).unwrap_or(64).min(64))
}

extern "win64" fn GetCurrentProcessorNumber() -> u32 {
    // SAFETY: a question without arguments.
    u32::try_from(unsafe { libc::sched_getcpu() }).unwrap_or(0)
}

thread_local! {
    static ERROR_MODE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// No error ever opens a box here, whatever the mode.
extern "win64" fn GetThreadErrorMode() -> u32 {
    ERROR_MODE.get()
}

/// # Safety
/// `old` is null or writable.
unsafe extern "win64" fn SetThreadErrorMode(mode: u32, old: *mut u32) -> Bool {
    let before = ERROR_MODE.replace(mode);
    if !old.is_null() {
        // SAFETY: the caller's promise.
        unsafe { old.write_unaligned(before) };
    }
    TRUE
}

/// The process keeps the priority Linux gave it.
extern "win64" fn SetPriorityClass(_process: Handle, class: u32) -> Bool {
    const NORMAL: u32 = 0x20;
    if class == NORMAL { TRUE } else { refuse(ERROR_NOT_SUPPORTED) }
}

extern "win64" fn SetThreadInformation(_thread: Handle, _class: i32, _information: *const c_void, _size: u32) -> Bool {
    refuse(ERROR_NOT_SUPPORTED)
}

/// A hint, which Linux has no place for.
extern "win64" fn SetThreadIdealProcessor(_thread: Handle, _processor: u32) -> u32 {
    set_last_error(ERROR_NOT_SUPPORTED);
    u32::MAX
}

/// None are to be had.
extern "win64" fn GetLargePageMinimum() -> usize {
    0
}

/// # Safety
/// `kilobytes` is null or writable.
unsafe extern "win64" fn GetPhysicallyInstalledSystemMemory(kilobytes: *mut u64) -> Bool {
    // SAFETY: questions about the system.
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    let (Ok(pages), Ok(size)) = (u64::try_from(pages), u64::try_from(size)) else { return refuse(ERROR_NOT_SUPPORTED) };
    if kilobytes.is_null() {
        return refuse(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: the caller's promise.
    unsafe { kilobytes.write_unaligned(pages.saturating_mul(size) >> 10) };
    TRUE
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Stretch {
    at: usize,
    bytes: usize,
}

/// The whole pages `bytes` at `at` lie in.
fn pages(at: usize, bytes: usize) -> Option<(usize, usize)> {
    let first = at & !4095;
    let end = at.checked_add(bytes)?.checked_next_multiple_of(4096)?;
    Some((first, end - first))
}

/// # Safety
/// `stretches` holds `count` entries.
unsafe extern "win64" fn PrefetchVirtualMemory(process: Handle, count: usize, stretches: *const Stretch, _flags: u32) -> Bool {
    if process != THIS_PROCESS || stretches.is_null() {
        return refuse(ERROR_INVALID_PARAMETER);
    }
    for i in 0..count {
        // SAFETY: the caller's promise.
        let Stretch { at, bytes } = unsafe { stretches.add(i).read_unaligned() };
        if let Some((first, length)) = pages(at, bytes) {
            // SAFETY: a hint; it changes no byte, and memory that isn't there is an error of the call's.
            unsafe { libc::madvise(first as *mut c_void, length, libc::MADV_WILLNEED) };
        }
    }
    TRUE
}

/// # Safety
/// As Windows' own: any range.
unsafe extern "win64" fn VirtualLock(at: usize, bytes: usize) -> Bool {
    // SAFETY: `mlock` checks the range itself.
    if unsafe { libc::mlock(at as *const c_void, bytes) } == 0 { TRUE } else { refuse(ERROR_NOACCESS) }
}

/// # Safety
/// As Windows' own: any range.
unsafe extern "win64" fn VirtualUnlock(at: usize, bytes: usize) -> Bool {
    // SAFETY: `munlock` checks the range itself.
    if unsafe { libc::munlock(at as *const c_void, bytes) } == 0 { TRUE } else { refuse(ERROR_NOACCESS) }
}

/// x86-64 processors see changed code by themselves.
extern "win64" fn FlushInstructionCache(_process: Handle, _at: usize, _bytes: usize) -> Bool {
    TRUE
}

/// Writes to code and constants too, as Windows does for a process's own pages.
///
/// # Safety
/// `from` holds `bytes`; nothing relies on what stood at `to`.
unsafe extern "win64" fn WriteProcessMemory(process: Handle, to: usize, from: *const c_void, bytes: usize, written: *mut usize) -> Bool {
    if process != THIS_PROCESS {
        return refuse(ERROR_INVALID_HANDLE);
    }
    let Ok(memory) = std::fs::OpenOptions::new().write(true).open("/proc/self/mem") else { return refuse(ERROR_NOACCESS) };
    // SAFETY: the caller's promise.
    let from = unsafe { std::slice::from_raw_parts(from.cast::<u8>(), bytes) };
    let done = std::os::unix::fs::FileExt::write_all_at(&memory, from, to as u64).is_ok();
    if !written.is_null() {
        // SAFETY: as Windows' own: null or writable.
        unsafe { written.write_unaligned(if done { bytes } else { 0 }) };
    }
    if done { TRUE } else { refuse(ERROR_NOACCESS) }
}

/// # Safety
/// `code` is null or writable.
unsafe extern "win64" fn GetExitCodeProcess(process: Handle, code: *mut u32) -> Bool {
    const STILL_ACTIVE: u32 = 259;
    if process != THIS_PROCESS || code.is_null() {
        return refuse(ERROR_INVALID_HANDLE);
    }
    // SAFETY: the caller's promise.
    unsafe { code.write_unaligned(STILL_ACTIVE) };
    TRUE
}

/// Nanoseconds the thread ran, for the thread itself only.
///
/// # Safety
/// `cycles` is null or writable.
unsafe extern "win64" fn QueryThreadCycleTime(thread: Handle, cycles: *mut u64) -> Bool {
    if thread != THIS_THREAD || cycles.is_null() {
        return refuse(ERROR_INVALID_HANDLE);
    }
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a local; then the caller's promise.
    unsafe {
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time);
        cycles.write_unaligned(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64);
    }
    TRUE
}

/// # Safety
/// `text` is null or NUL-terminated.
unsafe fn wide(text: *const u16) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the caller's promise.
    let length = (0..).take_while(|&i| unsafe { text.add(i).read_unaligned() } != 0).count();
    // SAFETY: as above.
    Some(String::from_utf16_lossy(&(0..length).map(|i| unsafe { text.add(i).read_unaligned() }).collect::<Vec<_>>()))
}

/// # Safety
/// `folder` is null or NUL-terminated.
unsafe extern "win64" fn SetCurrentDirectoryW(folder: *const u16) -> Bool {
    // SAFETY: the caller's promise.
    let Some(folder) = (unsafe { wide(folder) }) else { return refuse(ERROR_INVALID_PARAMETER) };
    match yeet_kernel32::resolve_path(&folder, yeet_kernel32::ResolveMode::Existing) {
        Ok(path) => match std::env::set_current_dir(path) {
            Ok(()) => TRUE,
            Err(e) => refuse(yeet_kernel32::io_error_to_win32(&e)),
        },
        Err(code) => refuse(code),
    }
}

/// Every folder here is on a fixed disk.
extern "win64" fn GetDriveTypeW(_root: *const u16) -> u32 {
    3
}

extern "win64" fn SetProcessWorkingSetSize(_process: Handle, _least: usize, _most: usize) -> Bool {
    refuse(ERROR_NOT_SUPPORTED)
}

extern "win64" fn K32EmptyWorkingSet(_process: Handle) -> Bool {
    refuse(ERROR_NOT_SUPPORTED)
}

/// # Safety
/// As Windows' own; the name is null or NUL-terminated.
unsafe extern "win64" fn CreateFileMappingW(file: Handle, security: usize, protect: u32, high: u32, low: u32, name: *const u16) -> Handle {
    let Some(ansi) = yeet_kernel32::export("kernel32.dll", "CreateFileMappingA") else {
        set_last_error(ERROR_NOT_SUPPORTED);
        return 0;
    };
    // SAFETY: the Windows function of this name, as yeet has it.
    let ansi: extern "win64" fn(Handle, usize, u32, u32, u32, *const c_char) -> Handle = unsafe { std::mem::transmute(ansi) };
    // SAFETY: the caller's promise.
    let name = unsafe { wide(name) }.and_then(|name| std::ffi::CString::new(name).ok());
    // (yeet reads an "ANSI" name as UTF-8.)
    ansi(file, security, protect, high, low, name.as_ref().map_or(std::ptr::null(), |name| name.as_ptr()))
}

/// # Safety
/// As Windows' own; `overlapped` is that of a read or write of `file`.
unsafe extern "win64" fn GetOverlappedResultEx(file: Handle, overlapped: *const Handle, bytes: *mut u32, milliseconds: u32, alertable: Bool) -> Bool {
    /// Where an OVERLAPPED has its event.
    const EVENT: usize = 3;
    let of = |name| yeet_kernel32::export("kernel32.dll", name);
    let (Some(result), Some(wait)) = (of("GetOverlappedResult"), of("WaitForSingleObjectEx")) else { return refuse(ERROR_NOT_SUPPORTED) };
    // SAFETY: the Windows functions of these names, as yeet has them.
    let (result, wait): (extern "win64" fn(Handle, *const Handle, *mut u32, Bool) -> Bool, extern "win64" fn(Handle, u32, Bool) -> u32) =
        unsafe { (std::mem::transmute(result), std::mem::transmute(wait)) };
    if milliseconds != 0 && milliseconds != u32::MAX {
        // SAFETY: the caller's promise.
        let event = unsafe { overlapped.add(EVENT).read_unaligned() } & !1;
        let ended = wait(if event == 0 { file } else { event }, milliseconds, alertable);
        if ended != 0 {
            // (`WAIT_TIMEOUT` and `WAIT_IO_COMPLETION` are the errors' numbers too.)
            return refuse(ended);
        }
    }
    result(file, overlapped, bytes, Bool::from(milliseconds == u32::MAX))
}

/// The mapped images, by yeet's own list of them.
///
/// # Safety
/// `modules` holds `size` bytes; `needed` is null or writable.
unsafe extern "win64" fn K32EnumProcessModules(process: Handle, modules: *mut Handle, size: u32, needed: *mut u32) -> Bool {
    const MODULES: u32 = 8;
    /// `MODULEENTRY32W`: its size and where `hModule` stands.
    const ENTRY: usize = 1080;
    const MODULE: usize = 40;
    let of = |name| yeet_kernel32::export("kernel32.dll", name);
    let (Some(snapshot), Some(first), Some(next)) = (of("CreateToolhelp32Snapshot"), of("Module32FirstW"), of("Module32NextW")) else {
        return refuse(ERROR_NOT_SUPPORTED);
    };
    if process != THIS_PROCESS {
        return refuse(ERROR_INVALID_HANDLE);
    }
    type Step = extern "win64" fn(Handle, *mut u64) -> Bool;
    // SAFETY: Windows functions of these names, as yeet has them.
    let (snapshot, first, next): (extern "win64" fn(u32, u32) -> Handle, Step, Step) =
        unsafe { (std::mem::transmute(snapshot), std::mem::transmute(first), std::mem::transmute(next)) };
    let list = snapshot(MODULES, 0);
    if list == 0 || list == usize::MAX {
        return FALSE;
    }
    let mut entry = [0u64; ENTRY / 8];
    entry[0] = ENTRY as u64;
    let mut count = 0usize;
    let mut there = first(list, entry.as_mut_ptr());
    while there != FALSE {
        if (count + 1) * 8 <= size as usize && !modules.is_null() {
            // SAFETY: within `size`, the caller's promise.
            unsafe { modules.add(count).write_unaligned(entry[MODULE / 8] as Handle) };
        }
        count += 1;
        there = next(list, entry.as_mut_ptr());
    }
    // SAFETY: a handle from above, used no more.
    unsafe { yeet_kernel32::CloseHandle(list as _) };
    if !needed.is_null() {
        // SAFETY: the caller's promise.
        unsafe { needed.write_unaligned(count as u32 * 8) };
    }
    TRUE
}

/// Wine it is not, but the Direct3D 12 below is vkd3d-proton as with Wine, and tequila takes its ways for that when
/// this function is there.
extern "win64" fn wine_get_version() -> *const c_char {
    c"11.0".as_ptr()
}

/// There are no privileges to ask for.
extern "win64" fn OpenProcessToken(_process: Handle, _access: u32, _token: *mut Handle) -> Bool {
    refuse(ERROR_NOT_SUPPORTED)
}

/// Linux's timers are as fine as they get.
extern "win64" fn timeEndPeriod(_milliseconds: u32) -> u32 {
    0
}

extern "win64" fn AvSetMmThreadCharacteristicsW(_task: *const u16, _index: *mut u32) -> Handle {
    set_last_error(ERROR_NOT_SUPPORTED);
    0
}

extern "win64" fn AvSetMmThreadPriority(_task: Handle, _priority: i32) -> Bool {
    refuse(ERROR_INVALID_HANDLE)
}

/// The window's sizes are in real pixels already.
extern "win64" fn SetProcessDpiAwarenessContext(_context: isize) -> Bool {
    TRUE
}

/// The context before: "per monitor, version 2".
extern "win64" fn SetThreadDpiAwarenessContext(_context: isize) -> isize {
    -4
}

extern "win64" fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

extern "win64" fn sqrtf(x: f32) -> f32 {
    x.sqrt()
}

extern "win64" fn tanh(x: f64) -> f64 {
    x.tanh()
}

extern "win64" fn tanhf(x: f32) -> f32 {
    x.tanh()
}

extern "win64" fn hypot(x: f64, y: f64) -> f64 {
    x.hypot(y)
}

extern "win64" fn log10(x: f64) -> f64 {
    x.log10()
}

/// # Safety
/// `at` holds `bytes`, or fewer with `what` among them.
unsafe extern "win64" fn memchr(at: *const c_void, what: c_int, bytes: usize) -> *mut c_void {
    // SAFETY: the caller's promise.
    unsafe { libc::memchr(at, what, bytes) }
}

/// # Safety
/// `text` is null or NUL-terminated. The copy is freed with the C runtime's `free`.
unsafe extern "win64" fn _strdup(text: *const c_char) -> *mut c_char {
    let malloc = yeet_ucrt::export("api-ms-win-crt-heap-l1-1-0.dll", "malloc");
    let (Some(malloc), false) = (malloc, text.is_null()) else { return std::ptr::null_mut() };
    // SAFETY: the C runtime's own function, by its name.
    let malloc: extern "win64" fn(usize) -> *mut c_char = unsafe { std::mem::transmute(malloc) };
    // SAFETY: the caller's promise.
    let bytes = unsafe { libc::strlen(text) } + 1;
    let copy = malloc(bytes);
    if !copy.is_null() {
        // SAFETY: room for all of the text, which is elsewhere.
        unsafe { std::ptr::copy_nonoverlapping(text, copy, bytes) };
    }
    copy
}

/// # Safety
/// `from` is NUL-terminated, and `to` has room for it.
unsafe extern "win64" fn wcscpy(to: *mut u16, from: *const u16) -> *mut u16 {
    let mut i = 0;
    loop {
        // SAFETY: the caller's promise, up to the NUL.
        let unit = unsafe { from.add(i).read_unaligned() };
        // SAFETY: as above.
        unsafe { to.add(i).write_unaligned(unit) };
        if unit == 0 {
            return to;
        }
        i += 1;
    }
}
