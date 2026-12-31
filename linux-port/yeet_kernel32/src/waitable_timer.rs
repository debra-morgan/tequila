//! Waitable timers, on the thread pool's timer thread. Every one has the high resolution.
//!
//! From PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/sync.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::linux::wait::Event;
use crate::pool::{Armed, filetime_to_due_instant, schedule_timer};
use crate::sync::{BOOL, FALSE, HANDLE, TRUE, WaitableObject, create, lookup_waitable};
use crate::time::FILETIME;
use crate::winerror::{ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_SUCCESS};
use crate::{fail, guard, locked, require};

const CREATE_WAITABLE_TIMER_MANUAL_RESET: u32 = 1;
const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 2;

/// Its signal is an event that the timer thread sets when the time comes.
#[derive(Debug)]
pub(crate) struct WaitableTimer {
    pub(crate) signal: Event,
    arm: Mutex<Arm>,
}

#[derive(Debug, Default)]
struct Arm {
    /// Counts the calls of `SetWaitableTimer`: what an earlier one left running is void.
    generation: u64,
    due: Option<Instant>,
    period: Option<Duration>,
}

impl Arm {
    fn stands(&self, due: Instant, generation: u64) -> bool {
        self.generation == generation && self.due == Some(due)
    }
}

impl WaitableTimer {
    fn set(self: &Arc<Self>, due: Instant, period: Option<Duration>) {
        let generation = {
            let mut arm = locked(&self.arm);
            self.signal.reset();
            *arm = Arm { generation: arm.generation + 1, due: Some(due), period };
            arm.generation
        };
        schedule_timer(due, generation, Arc::new(Scheduled(Arc::downgrade(self))));
    }
}

/// A timer in the thread's queue. It does not keep the timer: one whose last handle is closed stops.
struct Scheduled(Weak<WaitableTimer>);

impl Armed for Scheduled {
    fn is_current(&self, due: Instant, generation: u64) -> bool {
        self.0.upgrade().is_some_and(|timer| locked(&timer.arm).stands(due, generation))
    }

    fn fire(self: Arc<Self>, due: Instant, generation: u64) {
        let Some(timer) = self.0.upgrade() else {
            return;
        };
        let next = {
            let mut arm = locked(&timer.arm);
            if !arm.stands(due, generation) {
                return;
            }
            // From the time it was due, so a late wake-up does not shift the ones after it.
            arm.due = arm.period.map(|period| (due + period).max(Instant::now()));
            // With the arm locked: setting the timer again clears the signal after this, not before.
            timer.signal.set();
            arm.due
        };
        if let Some(next) = next {
            schedule_timer(next, generation, self);
        }
    }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn CreateWaitableTimerExW(
    _attributes: *const c_void,
    name: *const u16,
    flags: u32,
    _access: u32,
) -> HANDLE {
    if flags & !(CREATE_WAITABLE_TIMER_MANUAL_RESET | CREATE_WAITABLE_TIMER_HIGH_RESOLUTION) != 0 {
        return fail(ERROR_INVALID_PARAMETER, null_mut());
    }
    let signal = Event::new(flags & CREATE_WAITABLE_TIMER_MANUAL_RESET != 0, false);
    let timer = WaitableTimer { signal, arm: Mutex::default() };
    // SAFETY: the caller's promise.
    unsafe { create(name, WaitableObject::Timer(Arc::new(timer))) }
}

/// A routine to call at the due time is refused; nobody here gives one.
///
/// # Safety
/// `due` is null or readable.
unsafe extern "win64" fn SetWaitableTimer(
    handle: HANDLE,
    due: *const i64,
    period: i32,
    routine: *const c_void,
    _argument: *mut c_void,
    resume: BOOL,
) -> BOOL {
    guard(FALSE, || {
        let period = u64::try_from(period).map_err(|_| ERROR_INVALID_PARAMETER)?;
        require(!due.is_null(), ERROR_INVALID_PARAMETER)?;
        if !routine.is_null() {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!("SetWaitableTimer with a completion routine is not supported: refused");
            }
            return Err(ERROR_NOT_SUPPORTED);
        }
        let object = lookup_waitable(handle);
        let Some(WaitableObject::Timer(timer)) = object.as_deref() else {
            return Err(ERROR_INVALID_HANDLE);
        };
        // SAFETY: not null; the caller's promise.
        let due = unsafe { due.read_unaligned() };
        let due = filetime_to_due_instant(FILETIME::from_ticks(due as u64));
        timer.set(due, (period > 0).then(|| Duration::from_millis(period)));
        // As Windows says it where a timer cannot wake the machine.
        yeet_loader::thread::set_last_error(if resume != 0 { ERROR_NOT_SUPPORTED } else { ERROR_SUCCESS });
        Ok(TRUE)
    })
}

/// # Safety
/// As [`SetWaitableTimer`].
unsafe extern "win64" fn SetWaitableTimerEx(
    handle: HANDLE,
    due: *const i64,
    period: i32,
    routine: *const c_void,
    argument: *mut c_void,
    _wake: *const c_void,
    _tolerable_delay: u32,
) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { SetWaitableTimer(handle, due, period, routine, argument, FALSE) }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name; CreateWaitableTimerExW, SetWaitableTimer, SetWaitableTimerEx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT, WaitForSingleObject};
    use std::ptr::null;

    fn timer(flags: u32) -> HANDLE {
        // SAFETY: no name.
        let timer = unsafe { CreateWaitableTimerExW(null(), null(), flags, 0x1F_0003) };
        assert!(!timer.is_null());
        timer
    }

    fn set(timer: HANDLE, ms: i64, period: i32) {
        let due = -ms * 10_000;
        // SAFETY: a local to read.
        assert_eq!(unsafe { SetWaitableTimerEx(timer, &due, period, null(), null_mut(), null(), 0) }, TRUE);
    }

    #[test]
    fn a_timer_ends_one_wait_when_due_and_not_before() {
        let timer = timer(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION);
        assert_eq!(WaitForSingleObject(timer, 0), WAIT_TIMEOUT);
        let start = Instant::now();
        set(timer, 20, 0);
        assert_eq!(WaitForSingleObject(timer, 10_000), WAIT_OBJECT_0);
        assert!(start.elapsed() >= Duration::from_millis(20));
        assert_eq!(WaitForSingleObject(timer, 0), WAIT_TIMEOUT, "the wait took the signal");
        // Set again, the earlier time is void.
        set(timer, 1, 0);
        set(timer, 60_000, 0);
        assert_eq!(WaitForSingleObject(timer, 30), WAIT_TIMEOUT);
        CloseHandle(timer);
    }

    #[test]
    fn a_period_repeats_and_a_manual_timer_stays_set() {
        let every = timer(0);
        set(every, 1, 1);
        for _ in 0..3 {
            assert_eq!(WaitForSingleObject(every, 10_000), WAIT_OBJECT_0);
        }
        CloseHandle(every);
        let manual = timer(CREATE_WAITABLE_TIMER_MANUAL_RESET);
        set(manual, 0, 0);
        assert_eq!(WaitForSingleObject(manual, 10_000), WAIT_OBJECT_0);
        assert_eq!(WaitForSingleObject(manual, 0), WAIT_OBJECT_0);
        CloseHandle(manual);
        // SAFETY: a null time is refused.
        assert_eq!(unsafe { SetWaitableTimer(null_mut(), null(), 0, null(), null_mut(), FALSE) }, FALSE);
    }
}
