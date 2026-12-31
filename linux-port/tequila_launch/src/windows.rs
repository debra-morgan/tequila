//! Windows functions tequila asks for that yeet's modules don't have. One that Linux can't do is refused with
//! an error, as Windows refuses; it never says that something was done which was not.

use std::ffi::{CStr, c_char, c_int, c_void};

use yeet_loader::pe::ImportSymbol;
use yeet_loader::thread::set_last_error;
use yeet_loader::{ImportResolver, Provenance, Resolution};

use crate::processes::{
    CloseHandle, CreateProcessW, GetProcessId, MapViewOfFile, OpenProcess, TerminateProcess, UnmapViewOfFile, WaitForSingleObject,
};

type Bool = i32;
type Handle = usize;
const TRUE: Bool = 1;
const FALSE: Bool = 0;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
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
        K32EnumProcessModules, CreateFileMappingW, GetOverlappedResultEx, VirtualAlloc2,
        CancelWaitableTimer, CreateProcessW, OpenProcess, TerminateProcess, GetProcessId, WaitForSingleObject, CloseHandle,
        MapViewOfFile, UnmapViewOfFile;
    "advapi32": OpenProcessToken;
    "ntdll": wine_get_version;
    "user32": RegisterClassExA, PeekMessageA, DispatchMessageA, TranslateMessage, ShowWindow, CreateWindowExA, DefWindowProcA, PostMessageA, SetWindowLongPtrA, IsWindow, GetWindowRect, GetDpiForWindow, EnumDisplayMonitors,
        MonitorFromRect, SetForegroundWindow, GetKeyState, GetSystemMetrics, GetSystemMetricsForDpi, GetKeyboardLayout,
        GetKeyboardLayoutList, GetMessageTime, MessageBoxW;
    "hid": HidD_GetHidGuid;
    "bcrypt": BCryptHash;
    "ws2_32": WSASetLastError;
    "winmm": timeEndPeriod;
    "avrt": AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority;
    "user32": SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext;
    "crt": sqrt, sqrtf, tanh, tanhf, hypot, log10, memchr, _strdup, wcscpy, _assert;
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
const HIDP_STATUS_INVALID: i32 = 0xC011_0001_u32 as i32;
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
    // Text and icons that Windows paints: tequila's menu goes without for now.
    "gdi32" AddFontMemResourceEx(a, b, c, d) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "gdi32" CreateBitmap(a, b, c, d, e) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "gdi32" CreateCompatibleDC(a) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "gdi32" CreateDIBSection(a, b, c, d, e, f) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "gdi32" CreateFontW(a, b, c, d, e, f, g, h, i, j, k, l, m, n) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "gdi32" CreatePen(a, b, c) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "gdi32" DeleteDC(a) -> Bool = FALSE, ERROR_INVALID_HANDLE;
    "gdi32" DeleteObject(a) -> Bool = FALSE, ERROR_INVALID_HANDLE;
    "gdi32" GdiFlush() -> Bool = TRUE, 0;
    "gdi32" GetGlyphIndicesW(a, b, c, d, e) -> u32 = u32::MAX, ERROR_INVALID_HANDLE;
    "gdi32" GetGlyphOutlineW(a, b, c, d, e, f, g) -> u32 = u32::MAX, ERROR_INVALID_HANDLE;
    "gdi32" GetTextExtentExPointW(a, b, c, d, e, f, g) -> Bool = FALSE, ERROR_INVALID_HANDLE;
    "gdi32" GetTextExtentPoint32W(a, b, c, d) -> Bool = FALSE, ERROR_INVALID_HANDLE;
    "gdi32" GetTextFaceW(a, b, c) -> i32 = 0, ERROR_INVALID_HANDLE;
    "gdi32" RoundRect(a, b, c, d, e, f, g) -> Bool = FALSE, ERROR_INVALID_HANDLE;
    "gdi32" SelectObject(a, b) -> Handle = 0, ERROR_INVALID_HANDLE;
    "gdi32" SetBkMode(a, b) -> i32 = 0, ERROR_INVALID_HANDLE;
    "gdi32" SetTextColor(a, b) -> u32 = u32::MAX, ERROR_INVALID_HANDLE;
    "gdi32" TextOutW(a, b, c, d, e) -> Bool = FALSE, ERROR_INVALID_HANDLE;
    "user32" CreateIconIndirect(a) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "user32" DrawTextW(a, b, c, d, e) -> i32 = 0, ERROR_INVALID_HANDLE;
    "user32" GetDC(a) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "user32" ReleaseDC(a, b) -> i32 = 0, ERROR_INVALID_HANDLE;
    "user32" SendMessageTimeoutW(a, b, c, d, e, f, g) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "user32" SetClassLongPtrW(a, b, c) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "user32" UpdateLayeredWindow(a, b, c, d, e, f, g, h, i) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "dwmapi" DwmSetWindowAttribute(a, b, c, d) -> i32 = E_NOTIMPL, ERROR_NOT_SUPPORTED;
    // One window lives as long as the program, and has no timers.
    "user32" DestroyWindow(a) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "user32" SetTimer(a, b, c, d) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "user32" KillTimer(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "user32" PostQuitMessage(a) -> () = (), ERROR_NOT_SUPPORTED;
    "user32" TrackMouseEvent(a) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    // The cursor is the desktop's; the title locks it instead.
    "user32" SetCursorPos(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    // Other programs' windows: none is seen.
    "user32" FindWindowW(a, b) -> Handle = 0, FILE_NOT_FOUND;
    "user32" GetClassNameW(a, b, c) -> i32 = 0, ERROR_NOT_SUPPORTED;
    // Raw input comes as messages of the window; keyboards are the desktop's.
    "user32" GetRawInputBuffer(a, b, c) -> u32 = u32::MAX, ERROR_NOT_SUPPORTED;
    "user32" GetRegisteredRawInputDevices(a, b, c) -> u32 = u32::MAX, ERROR_NOT_SUPPORTED;
    "user32" ActivateKeyboardLayout(a, b) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "user32" ToUnicodeEx(a, b, c, d, e, f, g) -> i32 = 0, ERROR_NOT_SUPPORTED;
    // HID devices: none was listed, so nobody asks these.
    "hid" HidD_FreePreparsedData(a) -> u8 = 0, ERROR_NOT_SUPPORTED;
    "hid" HidD_GetAttributes(a, b) -> u8 = 0, ERROR_NOT_SUPPORTED;
    "hid" HidD_GetFeature(a, b, c) -> u8 = 0, ERROR_NOT_SUPPORTED;
    "hid" HidD_GetPreparsedData(a, b) -> u8 = 0, ERROR_NOT_SUPPORTED;
    "hid" HidD_GetProductString(a, b, c) -> u8 = 0, ERROR_NOT_SUPPORTED;
    "hid" HidD_GetSerialNumberString(a, b, c) -> u8 = 0, ERROR_NOT_SUPPORTED;
    "hid" HidP_GetCaps(a, b) -> i32 = HIDP_STATUS_INVALID, ERROR_NOT_SUPPORTED;
    "hid" HidP_GetUsages(a, b, c, d, e, f, g, h) -> i32 = HIDP_STATUS_INVALID, ERROR_NOT_SUPPORTED;
    "hid" HidP_GetUsageValue(a, b, c, d, e, f, g, h) -> i32 = HIDP_STATUS_INVALID, ERROR_NOT_SUPPORTED;
    "hid" HidP_GetValueCaps(a, b, c, d) -> i32 = HIDP_STATUS_INVALID, ERROR_NOT_SUPPORTED;
    "hid" HidP_MaxUsageListLength(a, b, c) -> u32 = 0, ERROR_NOT_SUPPORTED;
    // Shortcuts of tequila's with a plain way beside them.
    "kernel32" MapViewOfFile3(a, b, c, d, e, f, g, h, i) -> Handle = 0, ERROR_NOT_SUPPORTED;
    "kernel32" ReOpenFile(a, b, c, d) -> Handle = usize::MAX, ERROR_NOT_SUPPORTED;
    "kernel32" CompareObjectHandles(a, b) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    "kernel32" SystemTimeToTzSpecificLocalTimeEx(a, b, c) -> Bool = FALSE, ERROR_NOT_SUPPORTED;
    // (Only of strings other refused functions would give.)
    "oleaut32" SysFreeString(a) -> () = (), 0;
    "oleaut32" SysStringLen(a) -> u32 = 0, 0;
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
        // The console's names, by which the game asks for its window.
        s if s.starts_with("ext-ms-win-rtcore-ntuser-") => "user32",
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
    let is = if process == THIS_PROCESS { Some(STILL_ACTIVE) } else { crate::processes::exit_code(process) };
    let (Some(is), false) = (is, code.is_null()) else { return refuse(ERROR_INVALID_HANDLE) };
    // SAFETY: the caller's promise.
    unsafe { code.write_unaligned(is) };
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

/// One of yeet's own functions, by name.
///
/// # Safety
/// `F` is the function's type.
unsafe fn yeets<F: Copy>(library: &str, function: &str) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<usize>()) };
    let at = if library == "user32.dll" { yeet_user32::export(library, function) } else { yeet_kernel32::export(library, function) }?;
    // SAFETY: a function's address is as large as `F`, checked above; the caller's promise.
    Some(unsafe { std::mem::transmute_copy(&at) })
}

/// Calls yeet's user32 function of the name, with this type; what stands after `else` when it has none.
macro_rules! user32 {
    ($function:literal as $kind:ty, ($($argument:expr),*) else $none:expr) => {
        // SAFETY: the Windows function of this name has this type; the arguments are the caller's own.
        match unsafe { yeets::<$kind>("user32.dll", $function) } {
            Some(function) => function($($argument),*),
            None => $none,
        }
    };
}

/// The class and the name in the program's code page, which is UTF-8 (`GetACP`).
///
/// # Safety
/// As Windows' own.
#[allow(clippy::too_many_arguments, reason = "Windows' own")]
unsafe extern "win64" fn CreateWindowExA(
    more: u32, class: *const c_char, name: *const c_char, style: u32, x: i32, y: i32, width: i32, height: i32, parent: usize, menu: usize,
    instance: usize, own: usize,
) -> usize {
    type Create = extern "win64" fn(u32, *const u16, *const u16, u32, i32, i32, i32, i32, usize, usize, usize, usize) -> usize;
    let wide = |text: *const c_char| -> Option<Vec<u16>> {
        // (An atom stands in the low 16 bits.)
        // SAFETY: the caller's promise: NUL-terminated.
        (text.addr() > 0xFFFF).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().encode_utf16().chain([0]).collect())
    };
    let (class_wide, name_wide) = (wide(class), wide(name));
    let class = class_wide.as_ref().map_or(class.addr() as *const u16, |c| c.as_ptr());
    let name = name_wide.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
    user32!("CreateWindowExW" as Create, (more, class, name, style, x, y, width, height, parent, menu, instance, own) else 0)
}

/// `WNDCLASSEXA`, which is `WNDCLASSEXW` but for its name.
///
/// # Safety
/// `class` is null or one.
unsafe extern "win64" fn RegisterClassExA(class: *const [usize; 10]) -> u16 {
    /// Where the class's name stands, in words.
    const NAME: usize = 8;
    // SAFETY: the caller's promise.
    let Some(mut class) = (unsafe { class.as_ref() }).copied() else {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    };
    if class[NAME] <= 0xFFFF {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: as above: NUL-terminated.
    let name: Vec<u16> = unsafe { CStr::from_ptr(class[NAME] as *const c_char) }.to_string_lossy().encode_utf16().chain([0]).collect();
    class[NAME] = name.as_ptr() as usize;
    user32!("RegisterClassExW" as extern "win64" fn(*const [usize; 10]) -> u16, (&class) else 0)
}

extern "win64" fn PeekMessageA(to: usize, window: usize, first: u32, last: u32, remove: u32) -> Bool {
    user32!("PeekMessageW" as extern "win64" fn(usize, usize, u32, u32, u32) -> Bool, (to, window, first, last, remove) else FALSE)
}

extern "win64" fn DispatchMessageA(message: usize) -> isize {
    user32!("DispatchMessageW" as extern "win64" fn(usize) -> isize, (message) else 0)
}

extern "win64" fn TranslateMessage(message: usize) -> Bool {
    user32!("TranslateMessage" as extern "win64" fn(usize) -> Bool, (message) else FALSE)
}

extern "win64" fn ShowWindow(window: usize, how: i32) -> Bool {
    user32!("ShowWindow" as extern "win64" fn(usize, i32) -> Bool, (window, how) else FALSE)
}

type Four = extern "win64" fn(usize, u32, usize, isize) -> isize;

extern "win64" fn DefWindowProcA(window: usize, message: u32, first: usize, second: isize) -> isize {
    user32!("DefWindowProcW" as Four, (window, message, first, second) else 0)
}

extern "win64" fn PostMessageA(window: usize, message: u32, first: usize, second: isize) -> Bool {
    user32!("PostMessageW" as extern "win64" fn(usize, u32, usize, isize) -> Bool, (window, message, first, second) else FALSE)
}

extern "win64" fn SetWindowLongPtrA(window: usize, index: i32, value: isize) -> isize {
    user32!("SetWindowLongPtrW" as extern "win64" fn(usize, i32, isize) -> isize, (window, index, value) else 0)
}

extern "win64" fn IsWindow(window: usize) -> Bool {
    yeet_user32::is_window(window).into()
}

/// The window has no frame, and its corner is the screen's.
extern "win64" fn GetWindowRect(window: usize, to: *mut [i32; 4]) -> Bool {
    user32!("GetClientRect" as extern "win64" fn(usize, *mut [i32; 4]) -> Bool, (window, to) else FALSE)
}

/// Sizes are pixels already.
extern "win64" fn GetDpiForWindow(_window: usize) -> u32 {
    96
}

fn the_monitor() -> usize {
    user32!("MonitorFromWindow" as extern "win64" fn(usize, u32) -> usize, (0, 1) else 0)
}

/// # Safety
/// `each` is a `MONITORENUMPROC`.
unsafe extern "win64" fn EnumDisplayMonitors(_context: usize, _part: usize, each: Option<extern "win64" fn(usize, usize, *mut [i32; 4], isize) -> Bool>, value: isize) -> Bool {
    let Some(each) = each else { return refuse(ERROR_INVALID_PARAMETER) };
    let monitor = the_monitor();
    let mut whole = [0, 0, GetSystemMetrics(0), GetSystemMetrics(1)];
    if monitor == 0 { TRUE } else { each(monitor, 0, &mut whole, value) }
}

/// # Safety
/// `part` is null or a `RECT`.
unsafe extern "win64" fn MonitorFromRect(part: *const [i32; 4], otherwise: u32) -> usize {
    // SAFETY: the caller's promise.
    let Some(&[left, top, right, bottom]) = (unsafe { part.as_ref() }) else { return 0 };
    let shown = left < GetSystemMetrics(0) && top < GetSystemMetrics(1) && right > 0 && bottom > 0;
    if shown || otherwise != 0 { the_monitor() } else { 0 }
}

/// A window comes to the front by its user, or by the desktop as it opens.
extern "win64" fn SetForegroundWindow(window: usize) -> Bool {
    IsWindow(window)
}

/// Down or not; whether a lock key is on isn't known.
extern "win64" fn GetKeyState(key: i32) -> i16 {
    const DOWN: i16 = i16::MIN;
    user32!("GetAsyncKeyState" as extern "win64" fn(i32) -> i16, (key) else 0) & DOWN
}

extern "win64" fn GetSystemMetrics(which: i32) -> i32 {
    let mut info = [0u32; 10];
    info[0] = size_of_val(&info) as u32;
    if !matches!(which, 0 | 1) {
        return 0;
    }
    let known = user32!("GetMonitorInfoW" as extern "win64" fn(usize, *mut u32) -> Bool, (the_monitor(), info.as_mut_ptr()) else FALSE);
    if known == FALSE { 0 } else { info[3 + which as usize] as i32 }
}

extern "win64" fn GetSystemMetricsForDpi(which: i32, _dpi: u32) -> i32 {
    GetSystemMetrics(which)
}

/// The US one: `MapVirtualKeyW` counts keys by their places on it.
const LAYOUT: usize = 0x0409_0409;

extern "win64" fn GetKeyboardLayout(_thread: u32) -> usize {
    LAYOUT
}

/// # Safety
/// `list` has room for `count`.
unsafe extern "win64" fn GetKeyboardLayoutList(count: i32, list: *mut usize) -> i32 {
    if count > 0 && !list.is_null() {
        // SAFETY: the caller's promise.
        unsafe { list.write_unaligned(LAYOUT) };
    }
    1
}

/// (yeet's messages carry no time.)
extern "win64" fn GetMessageTime() -> i32 {
    // SAFETY: a plain question of this type.
    unsafe { yeets::<extern "win64" fn() -> u32>("kernel32.dll", "GetTickCount") }.map_or(0, |ticks| ticks() as i32)
}

/// Said on the terminal, and answered as by its first button.
///
/// # Safety
/// The texts are null or NUL-terminated.
unsafe extern "win64" fn MessageBoxW(_owner: usize, text: *const u16, title: *const u16, _kind: u32) -> i32 {
    const IDOK: i32 = 1;
    // SAFETY: the caller's promise.
    let (title, text) = unsafe { (wide(title), wide(text)) };
    eprintln!("launch: {}: {}", title.unwrap_or_default(), text.unwrap_or_default());
    IDOK
}

/// # Safety
/// `to` is writable.
unsafe extern "win64" fn HidD_GetHidGuid(to: *mut [u8; 16]) {
    // SAFETY: the caller's promise.
    unsafe { to.write_unaligned([0xB2, 0x55, 0x1E, 0x4D, 0x6F, 0xF1, 0xCF, 0x11, 0x88, 0xCB, 0, 0x11, 0x11, 0, 0, 0x30]) };
}

/// SHA-256, the only one tequila asks for.
///
/// # Safety
/// As Windows' own.
unsafe extern "win64" fn BCryptHash(which: usize, _secret: usize, secret_size: u32, data: *const u8, size: u32, to: *mut u8, room: u32) -> i32 {
    use sha2::Digest as _;
    const SHA256: usize = 0x41;
    if which != SHA256 || secret_size != 0 || room != 32 || (data.is_null() && size != 0) || to.is_null() {
        return STATUS_NOT_SUPPORTED;
    }
    // SAFETY: the caller's promise; not null unless empty.
    let data = if size == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(data, size as usize) } };
    let sum: [u8; 32] = sha2::Sha256::digest(data).into();
    // SAFETY: as above: 32 bytes of room.
    unsafe { to.copy_from_nonoverlapping(sum.as_ptr(), sum.len()) };
    0
}

extern "win64" fn WSASetLastError(code: i32) {
    set_last_error(code as u32);
}

/// Sets it to a time that doesn't come.
extern "win64" fn CancelWaitableTimer(timer: Handle) -> Bool {
    type Set = extern "win64" fn(Handle, *const i64, i32, usize, usize, Bool) -> Bool;
    /// A year, in Windows' 100 ns, counted from now.
    const FAR: i64 = -365 * 86400 * 10_000_000;
    // SAFETY: the Windows function of this name has this type.
    unsafe { yeets::<Set>("kernel32.dll", "SetWaitableTimer") }.map_or(FALSE, |set| set(timer, &FAR, 0, 0, 0, FALSE))
}

/// The C runtime's: says what failed, and ends.
///
/// # Safety
/// The texts are null or NUL-terminated.
unsafe extern "win64" fn _assert(what: *const c_char, file: *const c_char, line: u32) {
    // SAFETY: the caller's promise.
    let said = |text: *const c_char| if text.is_null() { "?".into() } else { unsafe { CStr::from_ptr(text) }.to_string_lossy() };
    eprintln!("launch: assertion failed: {}, {}:{line}", said(what), said(file));
    std::process::abort();
}

/// `VirtualAlloc`, and within the addresses a parameter asks for: from the top down, as tequila wants them.
///
/// # Safety
/// As Windows' own.
unsafe extern "win64" fn VirtualAlloc2(process: Handle, base: usize, size: usize, kind: u32, access: u32, parameters: *const [u64; 2], count: u32) -> usize {
    const ADDRESSES: u64 = 1;
    const KIND: u64 = 0xFF;
    const GRANULE: usize = 0x1_0000;
    const TOP_DOWN: u32 = 0x10_0000;
    const TRIES: usize = 16;
    type Alloc = extern "win64" fn(usize, usize, u32, u32) -> usize;
    // SAFETY: the Windows function of this name has this type.
    let Some(alloc) = (unsafe { yeets::<Alloc>("kernel32.dll", "VirtualAlloc") }) else { return 0 };
    if process != 0 && process != THIS_PROCESS {
        set_last_error(ERROR_INVALID_HANDLE);
        return 0;
    }
    let (mut lowest, mut highest, mut alignment) = (0usize, 0usize, 0usize);
    for i in 0..count as usize {
        // SAFETY: the caller's promise: `count` of them.
        let [which, value] = unsafe { parameters.add(i).read_unaligned() };
        if which & KIND != ADDRESSES {
            set_last_error(ERROR_NOT_SUPPORTED);
            return 0;
        }
        // SAFETY: a `MEM_ADDRESS_REQUIREMENTS`, by its kind.
        [lowest, highest, alignment] = unsafe { (value as *const [usize; 3]).read_unaligned() };
    }
    if lowest == 0 && highest == 0 && alignment == 0 {
        return alloc(base, size, kind, access);
    }
    if base != 0 || size == 0 {
        set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    let align = alignment.max(GRANULE);
    let lowest = lowest.max(GRANULE);
    let end = if highest == 0 { 0x7FFF_0000_0000 } else { highest + 1 };
    for _ in 0..TRIES {
        let Some(at) = room(lowest, end, size, align) else { break };
        // (Another thread may have taken it since.)
        let got = alloc(at, size, kind & !TOP_DOWN, access);
        if got != 0 {
            return got;
        }
    }
    set_last_error(ERROR_NOT_ENOUGH_MEMORY);
    0
}

/// The highest `size` free bytes from `lowest` up to `end`, by the kernel's list of what is mapped.
fn room(lowest: usize, end: usize, size: usize, align: usize) -> Option<usize> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let taken = maps.lines().filter_map(|line| {
        let (from, to) = line.split_whitespace().next()?.split_once('-')?;
        Some((usize::from_str_radix(from, 16).ok()?, usize::from_str_radix(to, 16).ok()?))
    });
    highest_room(taken, lowest, end, size, align)
}

fn highest_room(taken: impl Iterator<Item = (usize, usize)>, lowest: usize, end: usize, size: usize, align: usize) -> Option<usize> {
    let (mut free_from, mut best) = (lowest, None);
    let mut look = |from: usize, to: usize| {
        if let Some(at) = to.min(end).checked_sub(size).map(|at| at / align * align).filter(|&at| at >= from) {
            best = Some(at);
        }
    };
    for (from, to) in taken {
        look(free_from, from);
        free_from = free_from.max(to);
    }
    look(free_from, end);
    best
}

/// # Safety
/// As Windows' own; the name is null or NUL-terminated.
unsafe extern "win64" fn CreateFileMappingW(file: Handle, security: usize, protect: u32, high: u32, low: u32, name: *const u16) -> Handle {
    // SAFETY: the caller's promise.
    if let Some(memory) = unsafe { crate::processes::inherited_memory(file, security, u64::from(high) << 32 | u64::from(low), !name.is_null()) } {
        return memory;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_is_the_highest_that_is_free_and_aligned() {
        let taken = [(0x1_0000, 0x5_0000), (0x9_0000, 0xA_0000), (0xF_8000, 0x20_0000)];
        let of = |lowest, end, size| highest_room(taken.into_iter(), lowest, end, size, 0x1_0000);
        assert_eq!(of(0x1_0000, 0x10_0000, 0x1_0000), Some(0xE_0000));
        assert_eq!(of(0x1_0000, 0xB_0000, 0x2_0000), Some(0x7_0000));
        assert_eq!(of(0x1_0000, 0xB_0000, 0x4_0000), Some(0x5_0000));
        assert_eq!(of(0x1_0000, 0x10_0000, 0x6_0000), None);
        assert_eq!(of(0x1_0000, 0x40_0000, 0x10_0000), Some(0x30_0000));
    }

    #[test]
    fn addresses_are_within_those_asked_for() {
        const RESERVE: u32 = 0x2000;
        const NO_ACCESS: u32 = 1;
        let within = [0x1000_0000usize, 0xFFFF_FFFF, 0];
        let parameter = [1u64, within.as_ptr() as u64];
        // SAFETY: a plain reservation; the parameters live for the call.
        let at = unsafe { VirtualAlloc2(0, 0, 0x100_0000, RESERVE, NO_ACCESS, &parameter, 1) };
        assert!(at >= within[0] && at + 0x100_0000 <= within[1] + 1, "{at:#x}");
    }
}
