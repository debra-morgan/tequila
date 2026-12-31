//! What a process asks of the system about itself: processors, times, memory use, the end of the
//! process, and requests that Linux has no counterpart for, which are refused and logged once.
//!
//! The port's own.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex};

use crate::message::local_alloc;
use crate::process::{GetNativeSystemInfo, SYSTEM_INFO};
use crate::sync::{BOOL, CURRENT_PROCESS_HANDLE, FALSE, HANDLE, TRUE};
use crate::thread::resolve_thread_obj;
use crate::time::{FILETIME, realtime_filetime_ticks};
use crate::winerror::*;
use crate::{fail, guard, locked, put, require};

const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;

/// ERROR_NOT_SUPPORTED for `what`, said once for each.
pub(crate) fn refuse<R>(what: &'static str, failed: R) -> R {
    static SAID: Mutex<BTreeSet<&str>> = Mutex::new(BTreeSet::new());
    if locked(&SAID).insert(what) {
        tracing::warn!("{what} is not supported: refused");
    }
    fail(ERROR_NOT_SUPPORTED, failed)
}

fn this_process(process: HANDLE) -> Result<(), u32> {
    require(process == CURRENT_PROCESS_HANDLE, ERROR_INVALID_HANDLE)
}

/// # Safety
/// `info` is null or writable.
unsafe extern "win64" fn GetSystemInfo(info: *mut SYSTEM_INFO) {
    // SAFETY: the caller's promise.
    unsafe { GetNativeSystemInfo(info) }
}

/// The first 64 processors the process may use, as the first question found them: later a thread that
/// was given a processor of its own would answer for itself.
static ALLOWED: LazyLock<usize> = LazyLock::new(|| {
    // SAFETY: plain data, filled by the call.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: a local of the size given; the process id names its first thread.
    if unsafe { libc::sched_getaffinity(libc::getpid(), size_of::<libc::cpu_set_t>(), &mut set) } != 0 {
        return 0;
    }
    // SAFETY: `cpu` is below the set's size.
    (0..64).filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &set) }).fold(0, |mask, cpu| mask | 1 << cpu)
});

/// # Safety
/// The masks are null or writable.
unsafe extern "win64" fn GetProcessAffinityMask(process: HANDLE, ours: *mut usize, system: *mut usize) -> BOOL {
    guard(FALSE, || {
        this_process(process)?;
        require(!ours.is_null() && !system.is_null(), ERROR_INVALID_PARAMETER)?;
        require(*ALLOWED != 0, ERROR_GEN_FAILURE)?;
        // SAFETY: plain data.
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: a local; the caller's promise.
        unsafe {
            GetNativeSystemInfo(&mut info);
            put(ours, *ALLOWED);
            put(system, info.dwActiveProcessorMask | *ALLOWED);
        }
        Ok(TRUE)
    })
}

/// Asking for no power throttling is granted: Linux throttles no process by itself. All else is
/// refused.
///
/// # Safety
/// `info` is null or holds `size` readable bytes.
unsafe extern "win64" fn SetProcessInformation(process: HANDLE, class: i32, info: *const u32, size: u32) -> BOOL {
    const POWER_THROTTLING: i32 = 4;
    if let Err(code) = this_process(process) {
        return fail(code, FALSE);
    }
    if class != POWER_THROTTLING {
        return refuse("SetProcessInformation of this class", FALSE);
    }
    if info.is_null() || size != 12 {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // PROCESS_POWER_THROTTLING_STATE.
    // SAFETY: not null, 12 bytes: the caller's promise.
    let [version, _control, state] = unsafe { info.cast::<[u32; 3]>().read_unaligned() };
    match (version, state) {
        (1, 0) => TRUE,
        (1, _) => refuse("Power throttling of the process", FALSE),
        _ => fail(ERROR_INVALID_PARAMETER, FALSE),
    }
}

/// The handlers of an exception run on the stack it was raised on, and nothing is kept free there.
extern "win64" fn SetThreadStackGuarantee(_bytes: *mut u32) -> BOOL {
    refuse("SetThreadStackGuarantee", FALSE)
}

/// Fields of a `/proc` stat file by their number in proc(5), after the name, which may hold spaces.
fn stat_fields<const N: usize>(file: &str, wanted: [usize; N]) -> Result<[u64; N], u32> {
    let text = std::fs::read_to_string(file).map_err(|_| ERROR_INVALID_HANDLE)?;
    let rest = text.rsplit_once(')').ok_or(ERROR_GEN_FAILURE)?.1;
    // The field after the name is number 3.
    let fields: Vec<&str> = rest.split_ascii_whitespace().collect();
    let mut out = [0; N];
    for (out, number) in out.iter_mut().zip(wanted) {
        *out = fields.get(number - 3).and_then(|f| f.parse().ok()).ok_or(ERROR_GEN_FAILURE)?;
    }
    Ok(out)
}

/// The kernel's ticks of USER_HZ, which is 100 on x86-64, in units of 100 ns.
fn ticks(count: u64) -> u64 {
    count * 100_000
}

fn started(since_boot: u64) -> u64 {
    let mut up = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a local; the clock exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut up) };
    let up = up.tv_sec as u64 * 10_000_000 + up.tv_nsec as u64 / 100;
    (realtime_filetime_ticks() + ticks(since_boot)).saturating_sub(up)
}

/// # Safety
/// Each is null or writable.
unsafe fn put_times(to: [*mut FILETIME; 4], [created, kernel, user]: [u64; 3]) {
    // The end is 0 while it runs.
    for (to, ticks) in to.into_iter().zip([created, 0, kernel, user]) {
        // SAFETY: the caller's promise.
        unsafe { put(to, FILETIME::from_ticks(ticks)) };
    }
}

fn usage() -> libc::rusage {
    // SAFETY: plain data, filled by the call, which cannot fail for this process and a local.
    unsafe {
        let mut used = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut used);
        used
    }
}

/// # Safety
/// The times are null or writable.
unsafe extern "win64" fn GetProcessTimes(
    process: HANDLE,
    created: *mut FILETIME,
    exited: *mut FILETIME,
    kernel: *mut FILETIME,
    user: *mut FILETIME,
) -> BOOL {
    guard(FALSE, || {
        this_process(process)?;
        let [start] = stat_fields("/proc/self/stat", [22])?;
        let used = usage();
        let spent = |t: libc::timeval| t.tv_sec as u64 * 10_000_000 + t.tv_usec as u64 * 10;
        let times = [started(start), spent(used.ru_stime), spent(used.ru_utime)];
        // SAFETY: the caller's promise.
        unsafe { put_times([created, exited, kernel, user], times) };
        Ok(TRUE)
    })
}

/// In steps of 10 ms, as the kernel tells another thread's.
///
/// # Safety
/// The times are null or writable.
unsafe extern "win64" fn GetThreadTimes(
    thread: HANDLE,
    created: *mut FILETIME,
    exited: *mut FILETIME,
    kernel: *mut FILETIME,
    user: *mut FILETIME,
) -> BOOL {
    guard(FALSE, || {
        let tid = resolve_thread_obj(thread).ok_or(ERROR_INVALID_HANDLE)?.tid.load(Ordering::Acquire);
        let [spent_user, spent_kernel, start] = stat_fields(&format!("/proc/self/task/{tid}/stat"), [14, 15, 22])?;
        let times = [started(start), ticks(spent_kernel), ticks(spent_user)];
        // SAFETY: the caller's promise.
        unsafe { put_times([created, exited, kernel, user], times) };
        Ok(TRUE)
    })
}

/// The host's name of the thread, at most 15 bytes. `out` is the caller's to `LocalFree`.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn GetThreadDescription(thread: HANDLE, out: *mut *mut u16) -> i32 {
    const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
    const E_HANDLE: i32 = 0x8007_0006_u32 as i32;
    const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
    if out.is_null() {
        return E_INVALIDARG;
    }
    let name = resolve_thread_obj(thread).and_then(|thread| {
        std::fs::read(format!("/proc/self/task/{}/comm", thread.tid.load(Ordering::Acquire))).ok()
    });
    let Some(name) = name else {
        return E_HANDLE;
    };
    let name: Vec<u16> = String::from_utf8_lossy(&name).trim_end().encode_utf16().chain([0]).collect();
    let text = local_alloc(size_of_val(&name[..])).cast::<u16>();
    if text.is_null() {
        return E_OUTOFMEMORY;
    }
    // SAFETY: as long as the name; `out` is not null, the caller's promise.
    unsafe {
        text.copy_from_nonoverlapping(name.as_ptr(), name.len());
        put(out, text);
    }
    0
}

/// PROCESS_MEMORY_COUNTERS_EX; the shorter form ends before the last field.
#[repr(C)]
struct MemoryCounters {
    size: u32,
    page_faults: u32,
    peak_working_set: usize,
    working_set: usize,
    /// Paged and unpaged pools of the Windows kernel: 0.
    pools: [usize; 4],
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

const _: () = assert!(size_of::<MemoryCounters>() == 80);

/// # Safety
/// `out` is null or holds `size` writable bytes.
unsafe extern "win64" fn K32GetProcessMemoryInfo(process: HANDLE, out: *mut c_void, size: u32) -> BOOL {
    guard(FALSE, || {
        this_process(process)?;
        require(!out.is_null() && size >= 72, ERROR_INSUFFICIENT_BUFFER)?;
        let status = std::fs::read_to_string("/proc/self/status").map_err(|_| ERROR_GEN_FAILURE)?;
        let bytes = |name: &str| {
            let line = status.lines().find_map(|line| line.strip_prefix(name))?;
            Some(line.split_ascii_whitespace().next()?.parse::<usize>().ok()? << 10)
        };
        let used = usage();
        // What the process has written and nobody shares: in memory or swapped out.
        let private = bytes("RssAnon:").unwrap_or(0) + bytes("VmSwap:").unwrap_or(0);
        let counters = MemoryCounters {
            size,
            page_faults: (used.ru_minflt + used.ru_majflt) as u32,
            peak_working_set: bytes("VmHWM:").unwrap_or(0),
            working_set: bytes("VmRSS:").ok_or(ERROR_GEN_FAILURE)?,
            pools: [0; 4],
            pagefile: private,
            // The kernel keeps no peak of it.
            peak_pagefile: private,
            private,
        };
        let len = size_of::<MemoryCounters>().min(size as usize);
        // SAFETY: `len` bytes of a local, to a buffer of at least that size: the caller's promise.
        unsafe { out.cast::<u8>().copy_from_nonoverlapping((&raw const counters).cast(), len) };
        Ok(TRUE)
    })
}

/// Ends the process at once, with what the C library's streams hold written out. No DllMain hears of
/// it. Linux keeps 8 bits of `code`: one that would read as success becomes 255.
extern "win64" fn ExitProcess(code: u32) -> ! {
    let status = if code != 0 && code & 0xff == 0 { 0xff } else { code & 0xff };
    // SAFETY: neither has conditions.
    unsafe {
        libc::fflush(null_mut());
        libc::_exit(status as i32)
    }
}

/// No thread is one: nothing here makes fibers.
extern "win64" fn IsThreadAFiber() -> BOOL {
    FALSE
}

// Keeping the display on would be the window's to ask for (rust/yeet_window).

extern "win64" fn SetThreadExecutionState(_state: u32) -> u32 {
    refuse("SetThreadExecutionState", 0)
}

extern "win64" fn PowerCreateRequest(_reason: *const c_void) -> HANDLE {
    refuse("PowerCreateRequest", INVALID_HANDLE_VALUE)
}

extern "win64" fn PowerSetRequest(_request: HANDLE, _kind: i32) -> BOOL {
    fail(ERROR_INVALID_HANDLE, FALSE)
}

extern "win64" fn PowerClearRequest(_request: HANDLE, _kind: i32) -> BOOL {
    fail(ERROR_INVALID_HANDLE, FALSE)
}

// The list of modules: nothing in our code asks for it by itself, Rust's std in port.dll imports it.

extern "win64" fn CreateToolhelp32Snapshot(_flags: u32, _process: u32) -> HANDLE {
    refuse("CreateToolhelp32Snapshot", INVALID_HANDLE_VALUE)
}

extern "win64" fn Module32FirstW(_snapshot: HANDLE, _entry: *mut c_void) -> BOOL {
    fail(ERROR_INVALID_HANDLE, FALSE)
}

extern "win64" fn Module32NextW(_snapshot: HANDLE, _entry: *mut c_void) -> BOOL {
    fail(ERROR_INVALID_HANDLE, FALSE)
}

extern "win64" fn CreateProcessW(
    _application: *const u16,
    _command: *mut u16,
    _process: *const c_void,
    _thread: *const c_void,
    _inherit: BOOL,
    _flags: u32,
    _environment: *const c_void,
    _folder: *const u16,
    _startup: *const c_void,
    _made: *mut c_void,
) -> BOOL {
    refuse("CreateProcessW", FALSE)
}

/// Handles of movable memory: `GlobalAlloc` isn't here either.
extern "win64" fn GlobalLock(_memory: HANDLE) -> *mut c_void {
    refuse("GlobalLock", null_mut())
}

extern "win64" fn GlobalUnlock(_memory: HANDLE) -> BOOL {
    refuse("GlobalUnlock", FALSE)
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        GlobalLock, GlobalUnlock,
        GetSystemInfo, GetProcessAffinityMask, SetProcessInformation, SetThreadStackGuarantee, GetProcessTimes, GetThreadTimes,
        GetThreadDescription, K32GetProcessMemoryInfo, ExitProcess, IsThreadAFiber, SetThreadExecutionState,
        PowerCreateRequest, PowerSetRequest, PowerClearRequest, CreateToolhelp32Snapshot, Module32FirstW,
        Module32NextW, CreateProcessW,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::CURRENT_THREAD_HANDLE;

    #[test]
    fn the_process_describes_itself() {
        let (mut ours, mut system) = (0, 0);
        // SAFETY: locals.
        assert_eq!(unsafe { GetProcessAffinityMask(CURRENT_PROCESS_HANDLE, &mut ours, &mut system) }, TRUE);
        assert!(ours != 0 && ours & !system == 0);

        // SAFETY: plain data.
        let mut counters: MemoryCounters = unsafe { std::mem::zeroed() };
        let out = (&raw mut counters).cast();
        // SAFETY: a local of the size given, then one byte short of what is needed.
        unsafe {
            assert_eq!(K32GetProcessMemoryInfo(CURRENT_PROCESS_HANDLE, out, 80), TRUE);
            assert_eq!(K32GetProcessMemoryInfo(CURRENT_PROCESS_HANDLE, out, 71), FALSE);
        }
        assert!(counters.working_set > 0 && counters.peak_working_set > 0 && counters.private > 0);
    }

    #[test]
    fn times_since_the_start() {
        for thread in [false, true] {
            let mut times = [FILETIME::default(); 4];
            let now = realtime_filetime_ticks();
            let [created, exited, kernel, user] = &mut times;
            // SAFETY: locals.
            let ok = unsafe {
                if thread {
                    GetThreadTimes(CURRENT_THREAD_HANDLE, created, exited, kernel, user)
                } else {
                    GetProcessTimes(CURRENT_PROCESS_HANDLE, created, exited, kernel, user)
                }
            };
            assert_eq!(ok, TRUE);
            let created = times[0].to_ticks();
            // A tick of the kernel's is 10 ms; the tests take less than an hour.
            assert!(created <= now + 1_000_000 && now.saturating_sub(created) < 3600 * 10_000_000, "{created} {now}");
            assert_eq!(times[1].to_ticks(), 0);
        }
        // SAFETY: nothing to write.
        let bad = unsafe { GetThreadTimes(null_mut(), null_mut(), null_mut(), null_mut(), null_mut()) };
        assert_eq!(bad, FALSE);
    }

    #[test]
    fn only_what_holds_is_granted() {
        let ask = |class, state: u32| {
            // SAFETY: 12 readable bytes.
            unsafe { SetProcessInformation(CURRENT_PROCESS_HANDLE, class, [1u32, 1, state].as_ptr(), 12) }
        };
        assert_eq!((ask(4, 0), ask(4, 1), ask(0, 0)), (TRUE, FALSE, FALSE));
        assert_eq!(yeet_loader::thread::last_error(), ERROR_NOT_SUPPORTED);
    }
}
