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
        QueryThreadCycleTime, SetCurrentDirectoryW, GetDriveTypeW, SetProcessWorkingSetSize, K32EmptyWorkingSet;
    "advapi32": OpenProcessToken;
    "winmm": timeEndPeriod;
    "avrt": AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority;
    "user32": SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext;
    "crt": sqrt, sqrtf, tanh, tanhf, hypot, log10, memchr, _strdup, wcscpy;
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

/// Answers with this file's functions; behind yeet's modules.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Windows;

impl ImportResolver for Windows {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let ImportSymbol::Name { name, .. } = symbol else { return Resolution::Missing };
        match listed(&stem(dll), name) {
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
