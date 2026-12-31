//! What the modules need of the system: Wine's through kernel32 in port.dll, Linux's in
//! the tests and for the DLLs yeet_loader runs (src/linux.rs).

use std::ffi::{c_int, c_void};
use std::sync::{Mutex, MutexGuard};

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a failed call returns: FALSE, 0 or NULL.
pub trait Failed {
    const VALUE: Self;
}
impl Failed for i32 {
    const VALUE: Self = 0;
}
impl Failed for *mut c_void {
    const VALUE: Self = std::ptr::null_mut();
}

pub fn fail<R: Failed>(code: u32) -> R {
    set_last_error(code);
    R::VALUE
}

pub fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn write_units<T: Copy>(units: &[T], dst: *mut T, cap: c_int) -> c_int {
    if cap <= 0 {
        return units.len() as c_int;
    }
    if dst.is_null() || (cap as usize) < units.len() {
        return fail(ERROR_INSUFFICIENT_BUFFER);
    }
    // SAFETY: `dst` holds `cap >= units.len()` units, the caller's promise.
    unsafe { std::ptr::copy(units.as_ptr(), dst, units.len()) };
    units.len() as c_int
}

/// # Safety
/// `ptr` points to a NUL-terminated UTF-16 string.
pub unsafe fn wcslen(ptr: *const u16) -> usize {
    let mut n = 0;
    // SAFETY: every unit up to the NUL is readable.
    while unsafe { *ptr.add(n) } != 0 {
        n += 1;
    }
    n
}

/// # Safety
/// `ptr` is null or points to a NUL-terminated UTF-16 string.
pub unsafe fn wide_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller's string.
    let units = unsafe { std::slice::from_raw_parts(ptr, wcslen(ptr)) };
    Some(String::from_utf16_lossy(units))
}

/// A thread that may call the title's code.
pub fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> bool {
    #[cfg(windows)]
    return std::thread::Builder::new().name(name.into()).spawn(run).is_ok();
    #[cfg(not(windows))]
    yeet_kernel32::spawn_title_thread(name, 0, run).is_ok()
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use crate::sysinfo::{MEMORYSTATUSEX, SYSTEM_LOGICAL_PROCESSOR_INFORMATION};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetLastError(code: u32);
        fn GetLastError() -> u32;
        fn OutputDebugStringA(text: *const u8);
        fn QueryPerformanceCounter(count: *mut i64) -> i32;
        fn GetTickCount64() -> u64;
        fn GetSystemTimePreciseAsFileTime(time: *mut u64);
        fn FileTimeToLocalFileTime(utc: *const u64, local: *mut u64) -> i32;
        fn GlobalMemoryStatusEx(status: *mut MEMORYSTATUSEX) -> i32;
        fn GetLogicalProcessorInformation(
            buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
            length: *mut u32,
        ) -> i32;
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, all: *mut u64) -> i32;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetUserNameW(name: *mut u16, size: *mut u32) -> i32;
    }
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessPrng(buf: *mut u8, len: usize) -> i32;
    }

    pub fn set_last_error(code: u32) {
        // SAFETY: sets this thread's own value.
        unsafe { SetLastError(code) }
    }

    pub fn last_error() -> u32 {
        // SAFETY: reads this thread's own value.
        unsafe { GetLastError() }
    }

    pub fn fill_random(out: &mut [u8]) -> bool {
        // SAFETY: `out` is writable for its length.
        unsafe { ProcessPrng(out.as_mut_ptr(), out.len()) != 0 }
    }

    /// The Windows account's name.
    pub fn account_name() -> Option<String> {
        const LONGEST: usize = 256;
        let (mut name, mut size) = ([0u16; LONGEST + 1], LONGEST as u32 + 1);
        // SAFETY: the buffer holds `size` units; Windows writes a NUL.
        unsafe { (GetUserNameW(name.as_mut_ptr(), &mut size) != 0).then(|| super::wide_to_string(name.as_ptr()))? }
    }

    // The port's own code and the runtime DLLs read Wine's clocks, so the title reads the same ones.

    /// 100 ns ticks; Wine's counter runs at 10 MHz.
    pub fn monotonic_ticks() -> i64 {
        let mut now = 0;
        // SAFETY: `now` is ours.
        unsafe { QueryPerformanceCounter(&mut now) };
        now
    }

    pub fn tick_ms() -> u64 {
        // SAFETY: no arguments.
        unsafe { GetTickCount64() }
    }

    /// 100 ns ticks since 1601, UTC.
    pub fn wall_ticks() -> u64 {
        let mut now = 0u64;
        // SAFETY: a FILETIME is two u32s, the low one first.
        unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
        now
    }

    /// How far local time is ahead of UTC now.
    pub fn local_offset_ticks() -> i64 {
        let utc = wall_ticks();
        let mut local = utc;
        // SAFETY: both are ours.
        unsafe { FileTimeToLocalFileTime(&utc, &mut local) };
        local.wrapping_sub(utc) as i64
    }

    pub fn memory_status(out: &mut MEMORYSTATUSEX) -> i32 {
        // SAFETY: `out` is writable and says its size.
        unsafe { GlobalMemoryStatusEx(out) }
    }

    /// # Safety
    /// `length` is writable and `buffer` null or that long.
    pub unsafe fn processor_information(
        buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
        length: *mut u32,
    ) -> i32 {
        // SAFETY: the caller's.
        unsafe { GetLogicalProcessorInformation(buffer, length) }
    }

    pub fn log(line: &str) {
        let mut bytes = b"yeet_win32: ".to_vec();
        bytes.extend(line.bytes().filter(|&b| b != 0));
        bytes.extend(b"\n\0");
        // SAFETY: NUL-terminated.
        unsafe { OutputDebugStringA(bytes.as_ptr()) }
    }

    /// `line` as it is, for a log with its own tag.
    pub fn debug_line(line: &str) {
        let mut bytes: Vec<u8> = line.bytes().filter(|&b| b != 0).collect();
        bytes.extend(b"\n\0");
        // SAFETY: NUL-terminated.
        unsafe { OutputDebugStringA(bytes.as_ptr()) }
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// Renames a folder; on disk before it returns. Never replaces.
    pub fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
        const MOVEFILE_WRITE_THROUGH: u32 = 8;
        let (from, to) = (wide_path(from), wide_path(to));
        // SAFETY: both are NUL-terminated.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Free bytes on the volume of `path`; 0 if unknown (unknown is never unlimited).
    pub fn disk_free(path: &Path) -> u64 {
        let (path, mut free) = (wide_path(path), 0);
        let none = std::ptr::null_mut();
        // SAFETY: the path is NUL-terminated and `free` ours; the others may be null.
        let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, none, none) };
        if ok == 0 { 0 } else { free }
    }

    /// Another program (scanner, backup) may be holding the file: worth another try.
    pub fn transient(e: &std::io::Error) -> bool {
        const ACCESS_DENIED: i32 = 5;
        const SHARING_VIOLATION: i32 = 32;
        const LOCK_VIOLATION: i32 = 33;
        const DIR_NOT_EMPTY: i32 = 145;
        let held = [ACCESS_DENIED, SHARING_VIOLATION, LOCK_VIOLATION, DIR_NOT_EMPTY];
        e.raw_os_error().is_some_and(|code| held.contains(&code))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // The one `GetLastError` reads in the title's DLLs.
    pub use yeet_loader::thread::{last_error, set_last_error};

    pub fn fill_random(out: &mut [u8]) -> bool {
        use std::io::Read;
        std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(out)).is_ok()
    }

    /// Without Windows no account is asked for.
    pub fn account_name() -> Option<String> {
        None
    }

    pub use crate::sysinfo::host::{memory_status, processor_information};

    // clock_gettime and localtime_r as x86-64 Linux has them.
    const CLOCK_REALTIME: i32 = 0;
    const CLOCK_MONOTONIC_RAW: i32 = 4;

    #[repr(C)]
    struct Tm {
        parts: [i32; 9],
        gmtoff: i64,
        zone: *const u8,
    }

    unsafe extern "C" {
        fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
        fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
    }

    fn read(clock: i32) -> [i64; 2] {
        let mut now = [0; 2];
        // SAFETY: `now` is a timespec; every clock here exists on Linux.
        unsafe { clock_gettime(clock, &mut now) };
        now
    }

    pub fn monotonic_ticks() -> i64 {
        let [secs, ns] = read(CLOCK_MONOTONIC_RAW);
        secs * 10_000_000 + ns / 100
    }

    pub fn tick_ms() -> u64 {
        (monotonic_ticks() / 10_000) as u64
    }

    pub fn wall_ticks() -> u64 {
        let [secs, ns] = read(CLOCK_REALTIME);
        ((secs + 11_644_473_600) * 10_000_000 + ns / 100) as u64
    }

    pub fn local_offset_ticks() -> i64 {
        let [secs, _] = read(CLOCK_REALTIME);
        let mut tm = Tm { parts: [0; 9], gmtoff: 0, zone: std::ptr::null() };
        // SAFETY: both are ours. A failure leaves UTC.
        unsafe { localtime_r(&secs, &mut tm) };
        tm.gmtoff * 10_000_000
    }

    pub fn log(line: &str) {
        eprintln!("yeet_win32: {line}");
    }

    pub fn debug_line(line: &str) {
        eprintln!("{line}");
    }

    pub fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }

    // x86-64 Linux's struct statvfs.
    #[repr(C)]
    struct Statvfs {
        block: u64,
        fragment: u64,
        blocks: u64,
        free: u64,
        available: u64,
        rest: [u64; 9],
    }
    unsafe extern "C" {
        fn statvfs(path: *const std::ffi::c_char, out: *mut Statvfs) -> i32;
    }

    pub fn disk_free(path: &Path) -> u64 {
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return 0 };
        let mut out = Statvfs { block: 0, fragment: 0, blocks: 0, free: 0, available: 0, rest: [0; 9] };
        // SAFETY: the path is NUL-terminated, `out` is at least as large as the system's struct.
        let ok = unsafe { statvfs(path.as_ptr(), &mut out) } == 0;
        if ok { out.available.saturating_mul(out.fragment) } else { 0 }
    }

    pub fn transient(_: &std::io::Error) -> bool {
        false
    }
}

pub use imp::*;
