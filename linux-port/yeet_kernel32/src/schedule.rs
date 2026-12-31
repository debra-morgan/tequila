//! How threads run: their priority, their processors, and stopping one.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/thread.rs and pengvin-linux's thread.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::sync::atomic::Ordering;
use std::sync::{Once, OnceLock};

use crate::sync::{BOOL, CURRENT_PROCESS_HANDLE, CURRENT_THREAD_HANDLE, FALSE, HANDLE, TRUE};
use crate::thread::{live_thread_obj, resolve_thread_obj};
use crate::winerror::{ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED};
use crate::{fail, guard, locked, put, require};

const THREAD_PRIORITY_LOWEST: i32 = -2;
const THREAD_PRIORITY_HIGHEST: i32 = 2;
const THREAD_PRIORITY_IDLE: i32 = -15;
const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
const THREAD_PRIORITY_ERROR_RETURN: i32 = i32::MAX;

/// The nice value of a thread at `THREAD_PRIORITY_LOWEST` and below.
const NICE_LOWEST: i32 = 5;

fn nice_of(tid: u32) -> i32 {
    // SAFETY: only reads the thread's value. An error is -1 too, a value no thread here has.
    unsafe { libc::getpriority(libc::PRIO_PROCESS, tid) }
}

/// The process's own nice value, if threads that were lowered may come back to it: without that right
/// (RLIMIT_NICE) a thread would stay slow for good, so no priority is applied then.
fn restorable_nice() -> Option<i32> {
    static BASE: OnceLock<Option<i32>> = OnceLock::new();
    *BASE.get_or_init(|| {
        let base = nice_of(std::process::id());
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: our own struct.
        let read = unsafe { libc::getrlimit(libc::RLIMIT_NICE, &mut limit) } == 0;
        // The limit is 20 - nice.
        let lowest = 20 - limit.rlim_cur.min(40) as i32;
        let restorable = read && lowest <= base && base < NICE_LOWEST;
        if !restorable {
            tracing::warn!(base, lowest, "thread priorities are kept but not applied: RLIMIT_NICE does not allow it");
        }
        restorable.then_some(base)
    })
}

fn set_nice(tid: u32, nice: i32) {
    if nice_of(tid) != nice {
        // SAFETY: a thread of this process, or an error if it is gone.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) };
    }
}

/// A Linux thread is born with its maker's nice value, a Windows one at normal priority.
pub(crate) fn born(tid: u32) {
    if nice_of(tid) == NICE_LOWEST
        && let Some(base) = restorable_nice()
    {
        set_nice(tid, base);
    }
}

/// The level is kept for `GetThreadPriority`. Only the lowest ones change how the thread runs: the
/// title's pools mix normal and below-normal workers that wait for each other.
extern "win64" fn SetThreadPriority(hThread: HANDLE, nPriority: i32) -> BOOL {
    guard(FALSE, || {
        let known = matches!(
            nPriority,
            THREAD_PRIORITY_LOWEST..=THREAD_PRIORITY_HIGHEST | THREAD_PRIORITY_IDLE | THREAD_PRIORITY_TIME_CRITICAL
        );
        require(known, ERROR_INVALID_PARAMETER)?;
        let obj = resolve_thread_obj(hThread).ok_or(ERROR_INVALID_HANDLE)?;
        obj.priority.store(nPriority, Ordering::Release);
        if !obj.exited()
            && let Some(base) = restorable_nice()
        {
            let nice = if nPriority <= THREAD_PRIORITY_LOWEST { NICE_LOWEST } else { base };
            set_nice(obj.tid.load(Ordering::Acquire), nice);
        }
        Ok(TRUE)
    })
}

extern "win64" fn GetThreadPriority(hThread: HANDLE) -> i32 {
    match resolve_thread_obj(hThread) {
        Some(obj) => obj.priority.load(Ordering::Acquire),
        None => fail(ERROR_INVALID_HANDLE, THREAD_PRIORITY_ERROR_RETURN),
    }
}

/// Linux never boosts a thread that wakes, so there is only something to refuse when it is asked for.
extern "win64" fn SetProcessPriorityBoost(hProcess: HANDLE, bDisablePriorityBoost: BOOL) -> BOOL {
    if hProcess != CURRENT_PROCESS_HANDLE {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    }
    if bDisablePriorityBoost == FALSE {
        return fail(ERROR_NOT_SUPPORTED, FALSE);
    }
    TRUE
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GROUP_AFFINITY {
    pub Mask: usize,
    pub Group: u16,
    pub Reserved: [u16; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PROCESSOR_NUMBER {
    pub Group: u16,
    pub Number: u8,
    pub Reserved: u8,
}

/// The first 64 processors are group 0, and there is no other.
type CpuMask = [u64; 16];

fn affinity(tid: libc::pid_t) -> Option<CpuMask> {
    let mut mask: CpuMask = [0; 16];
    // SAFETY: the mask has the size given.
    let read = unsafe { libc::sched_getaffinity(tid, size_of::<CpuMask>(), (&raw mut mask).cast()) };
    (read == 0).then_some(mask)
}

fn linux_tid(hThread: HANDLE) -> Option<libc::pid_t> {
    if hThread == CURRENT_THREAD_HANDLE {
        return Some(0);
    }
    live_thread_obj(hThread).map(|obj| obj.tid.load(Ordering::Acquire) as libc::pid_t)
}

/// The thread's processors before.
fn replace_affinity(hThread: HANDLE, mask: usize) -> Result<usize, u32> {
    let tid = linux_tid(hThread).ok_or(ERROR_INVALID_HANDLE)?;
    let previous = affinity(tid).ok_or(ERROR_INVALID_HANDLE)?[0] as usize;
    // As on Windows, a processor that isn't there fails the call; Linux would leave it out.
    let there = crate::process::processor_mask();
    require(mask != 0 && mask & !there == 0, ERROR_INVALID_PARAMETER)?;
    let mut set: CpuMask = [0; 16];
    set[0] = mask as u64;
    // SAFETY: as in `affinity`.
    let done = unsafe { libc::sched_setaffinity(tid, size_of::<CpuMask>(), (&raw const set).cast()) };
    require(done == 0, ERROR_INVALID_PARAMETER)?;
    Ok(previous)
}

extern "win64" fn SetThreadAffinityMask(hThread: HANDLE, dwThreadAffinityMask: usize) -> usize {
    guard(0, || replace_affinity(hThread, dwThreadAffinityMask))
}

/// # Safety
/// `GroupAffinity` is null or writable.
unsafe extern "win64" fn GetThreadGroupAffinity(hThread: HANDLE, GroupAffinity: *mut GROUP_AFFINITY) -> BOOL {
    guard(FALSE, || {
        require(!GroupAffinity.is_null(), ERROR_INVALID_PARAMETER)?;
        let mask = linux_tid(hThread).and_then(affinity).ok_or(ERROR_INVALID_HANDLE)?;
        // SAFETY: not null; the caller's promise.
        unsafe { put(GroupAffinity, GROUP_AFFINITY { Mask: mask[0] as usize, ..Default::default() }) };
        Ok(TRUE)
    })
}

/// # Safety
/// `GroupAffinity` is null or readable, `PreviousGroupAffinity` null or writable.
unsafe extern "win64" fn SetThreadGroupAffinity(
    hThread: HANDLE,
    GroupAffinity: *const GROUP_AFFINITY,
    PreviousGroupAffinity: *mut GROUP_AFFINITY,
) -> BOOL {
    guard(FALSE, || {
        require(!GroupAffinity.is_null(), ERROR_INVALID_PARAMETER)?;
        // SAFETY: not null; the caller's promise.
        let asked = unsafe { GroupAffinity.read_unaligned() };
        require(asked.Group == 0, ERROR_INVALID_PARAMETER)?;
        let mask = replace_affinity(hThread, asked.Mask)?;
        // SAFETY: the caller's promise.
        unsafe { put(PreviousGroupAffinity, GROUP_AFFINITY { Mask: mask, ..Default::default() }) };
        Ok(TRUE)
    })
}

/// A hint on Windows, and kept but not followed here: the scheduler has no such thing.
///
/// # Safety
/// `lpIdealProcessor` is null or readable, `lpPreviousIdealProcessor` null or writable.
unsafe extern "win64" fn SetThreadIdealProcessorEx(
    hThread: HANDLE,
    lpIdealProcessor: *const PROCESSOR_NUMBER,
    lpPreviousIdealProcessor: *mut PROCESSOR_NUMBER,
) -> BOOL {
    guard(FALSE, || {
        require(!lpIdealProcessor.is_null(), ERROR_INVALID_PARAMETER)?;
        // SAFETY: not null; the caller's promise.
        let ideal = unsafe { lpIdealProcessor.read_unaligned() };
        let bit = 1usize.checked_shl(ideal.Number.into()).unwrap_or(0);
        let there = bit & crate::process::processor_mask() != 0;
        require(ideal.Group == 0 && there, ERROR_INVALID_PARAMETER)?;
        let obj = resolve_thread_obj(hThread).ok_or(ERROR_INVALID_HANDLE)?;
        let previous = std::mem::replace(&mut *locked(&obj.ideal_processor), ideal);
        // SAFETY: the caller's promise.
        unsafe { put(lpPreviousIdealProcessor, previous) };
        Ok(TRUE)
    })
}

/// A thread stops itself, and one that is stopped is stopped once more. Stopping another that runs is
/// refused: only a signal could do it, wherever the thread is. The exe's one call is in a function that
/// nothing calls (142218790).
extern "win64" fn SuspendThread(hThread: HANDLE) -> u32 {
    let Some(obj) = live_thread_obj(hThread) else {
        return fail(ERROR_INVALID_HANDLE, u32::MAX);
    };
    if obj.tid.load(Ordering::Acquire) == crate::thread::GetCurrentThreadId() {
        let before = obj.suspended.fetch_add(1, Ordering::SeqCst);
        obj.wait_resumed();
        return before;
    }
    let more = |count: u32| (count > 0).then(|| count + 1);
    obj.suspended.try_update(Ordering::SeqCst, Ordering::Relaxed, more).unwrap_or_else(|_| {
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::error!("SuspendThread of a running thread: refused"));
        fail(ERROR_NOT_SUPPORTED, u32::MAX)
    })
}

/// Nobody collects crash reports here, so no file is put in one.
extern "win64" fn WerRegisterFile(_file: *const u16, _kind: u32, _flags: u32) -> i32 {
    static SAID: Once = Once::new();
    SAID.call_once(|| tracing::info!("WerRegisterFile: there is no Windows Error Reporting"));
    // HRESULT_FROM_WIN32
    (0x8007_0000 | ERROR_NOT_SUPPORTED) as i32
}

/// Stops here in a debugger; without one it is the exception it is on Windows.
extern "win64" fn DebugBreak() {
    // SAFETY: raises SIGTRAP and changes nothing.
    unsafe { std::arch::asm!("int3") };
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        SetThreadPriority, GetThreadPriority, SetProcessPriorityBoost, SetThreadAffinityMask,
        GetThreadGroupAffinity, SetThreadGroupAffinity, SetThreadIdealProcessorEx, SuspendThread,
        WerRegisterFile, DebugBreak,
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::AtomicI32;

    use super::*;
    use crate::sync::{CloseHandle, WaitForSingleObject};
    use crate::thread::{CREATE_SUSPENDED, CreateThread, GetCurrentThreadId, ResumeThread};

    const ME: HANDLE = CURRENT_THREAD_HANDLE;

    fn on_a_thread(body: fn()) {
        std::thread::spawn(body).join().unwrap();
    }

    #[test]
    fn a_priority_is_kept_and_a_child_starts_at_normal() {
        static CHILD: AtomicI32 = AtomicI32::new(99);
        unsafe extern "win64" fn child(_: *mut c_void) -> u32 {
            CHILD.store(nice_of(GetCurrentThreadId()), Ordering::Relaxed);
            0
        }
        on_a_thread(|| {
            let normal = nice_of(GetCurrentThreadId());
            assert_eq!((GetThreadPriority(ME), SetThreadPriority(ME, -2), GetThreadPriority(ME)), (0, TRUE, -2));
            let applied = restorable_nice().is_some();
            assert_eq!(nice_of(GetCurrentThreadId()), if applied { NICE_LOWEST } else { normal });
            // SAFETY: the function above.
            unsafe {
                let made = CreateThread(null(), 0, Some(child), null_mut(), 0, null_mut());
                assert_eq!(WaitForSingleObject(made, 60_000), 0);
                assert_eq!(GetThreadPriority(made), 0);
                CloseHandle(made);
            }
            assert_eq!(CHILD.load(Ordering::Relaxed), normal);
            assert_eq!((SetThreadPriority(ME, 15), nice_of(GetCurrentThreadId())), (TRUE, normal));
            assert_eq!((SetThreadPriority(ME, 3), GetThreadPriority(ME)), (FALSE, 15));
        });
        assert_eq!(GetThreadPriority(null_mut()), THREAD_PRIORITY_ERROR_RETURN);
    }

    #[test]
    fn processors_that_are_not_there_are_refused() {
        on_a_thread(|| {
            let mut all = GROUP_AFFINITY::default();
            // SAFETY: our own structs.
            unsafe {
                assert_eq!(GetThreadGroupAffinity(ME, &mut all), TRUE);
                let one = GROUP_AFFINITY { Mask: all.Mask & all.Mask.wrapping_neg(), ..all };
                let (mut before, mut now) = (all, all);
                assert_eq!(SetThreadGroupAffinity(ME, &one, &mut before), TRUE);
                assert_eq!((GetThreadGroupAffinity(ME, &mut now), now, before), (TRUE, one, all));
                assert_eq!(SetThreadAffinityMask(ME, all.Mask), one.Mask);
                assert_eq!(SetThreadAffinityMask(ME, 0), 0);
                if crate::process::processor_mask() != usize::MAX {
                    assert_eq!(SetThreadAffinityMask(ME, usize::MAX), 0);
                }
                assert_eq!(SetThreadGroupAffinity(ME, &GROUP_AFFINITY { Group: 1, ..one }, null_mut()), FALSE);
            }
        });
    }

    #[test]
    fn a_thread_is_stopped_before_it_starts_or_by_itself() {
        unsafe extern "win64" fn stops_itself(_: *mut c_void) -> u32 {
            SuspendThread(ME)
        }
        // SAFETY: the function above.
        let made = unsafe { CreateThread(null(), 0, Some(stops_itself), null_mut(), CREATE_SUSPENDED, null_mut()) };
        assert_eq!((SuspendThread(made), ResumeThread(made), ResumeThread(made)), (1, 2, 1));
        // It is about to stop itself: wait until it has.
        while ResumeThread(made) == 0 {
            std::thread::yield_now();
        }
        assert_eq!(WaitForSingleObject(made, 60_000), 0);
        assert_eq!(SuspendThread(made), u32::MAX, "it has ended");
        CloseHandle(made);
    }
}
