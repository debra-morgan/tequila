//! The clocks a wait or a sleep ends by.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/time.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::time::Duration;

use crate::linux::clock::{self, Deadline};
use crate::fail;
use crate::winerror::ERROR_INVALID_PARAMETER;

pub type BOOL = i32;

pub const FALSE: BOOL = 0;
pub const TRUE: BOOL = 1;
pub const INFINITE: u32 = 0xFFFF_FFFF;

/// QPC frequency in Hz: 10 MHz (100 ns ticks), matching Windows 10/11 and the
/// console hardware timer.
pub const QPC_FREQUENCY: i64 = 10_000_000;

pub(crate) const TICKS_PER_SEC: u64 = 10_000_000;
pub(crate) const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FILETIME {
    pub dwLowDateTime: u32,
    pub dwHighDateTime: u32,
}

impl FILETIME {
    #[inline]
    pub fn from_ticks(ticks: u64) -> Self {
        Self {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        }
    }

    #[inline]
    pub fn to_ticks(self) -> u64 {
        u64::from(self.dwLowDateTime) | (u64::from(self.dwHighDateTime) << 32)
    }
}

/// A wait of `ms` milliseconds from now; [`INFINITE`] never ends.
pub(crate) fn monotonic_deadline_ms(ms: u32) -> Deadline {
    if ms == INFINITE {
        return Deadline::Never;
    }
    Deadline::Monotonic(clock::monotonic().saturating_add(Duration::from_millis(u64::from(ms))))
}

/// # Safety
///
/// `lpFrequency` must be null or point to a writable `i64`.
pub unsafe extern "win64" fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> BOOL {
    if lpFrequency.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: caller guarantees `lpFrequency` is valid and writable.
    unsafe { lpFrequency.write_unaligned(QPC_FREQUENCY) };
    TRUE
}

/// # Safety
///
/// `lpPerformanceCount` must be null or point to a writable `i64`.
pub unsafe extern "win64" fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> BOOL {
    if lpPerformanceCount.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let ticks = qpc_ticks(clock::monotonic_raw());
    // SAFETY: caller guarantees `lpPerformanceCount` is valid and writable.
    unsafe { lpPerformanceCount.write_unaligned(ticks) };
    TRUE
}

pub(crate) fn qpc_ticks(at: Duration) -> i64 {
    i64::try_from(at.as_nanos() / 100).unwrap_or(i64::MAX)
}

pub extern "win64" fn GetTickCount64() -> u64 {
    clock::monotonic_raw().as_millis() as u64
}

pub extern "win64" fn GetTickCount() -> u32 {
    GetTickCount64() as u32
}

pub extern "win64" fn SwitchToThread() -> BOOL {
    // `sched_yield` cannot fail on Linux, so the answer is always that it yielded.
    std::thread::yield_now();
    TRUE
}

pub extern "win64" fn Sleep(dwMilliseconds: u32) {
    let _ = SleepEx(dwMilliseconds, FALSE);
}

pub extern "win64" fn SleepEx(dwMilliseconds: u32, bAlertable: BOOL) -> u32 {
    let until = (dwMilliseconds != 0).then(|| monotonic_deadline_ms(dwMilliseconds));
    if delay(bAlertable != 0, until) {
        crate::sync::WAIT_IO_COMPLETION
    } else {
        0
    }
}

/// `SleepEx`'s sleep: `None` is a yield; with `alertable` an APC queued to this thread
/// ends it, and whether one ran is the answer.
fn delay(alertable: bool, until: Option<Deadline>) -> bool {
    match until {
        None if alertable => {
            crate::apc::deliver_current() || {
                std::thread::yield_now();
                false
            }
        }
        None => {
            std::thread::yield_now();
            false
        }
        Some(until) if alertable => crate::apc::alertable_sleep(until),
        Some(until) => {
            clock::sleep_until(until);
            false
        }
    }
}

pub(crate) fn realtime_filetime_ticks() -> u64 {
    let since_unix = u64::try_from(clock::wall().as_nanos() / 100).unwrap_or(u64::MAX);
    since_unix.saturating_add(WINDOWS_TO_UNIX_EPOCH_SECS as u64 * TICKS_PER_SEC)
}

/// # Safety
///
/// `lpSystemTimeAsFileTime` must be null or point to a writable [`FILETIME`].
pub unsafe extern "win64" fn GetSystemTimeAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME) {
    if lpSystemTimeAsFileTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(realtime_filetime_ticks());
    // SAFETY: caller guarantees pointer is writable.
    unsafe { lpSystemTimeAsFileTime.write_unaligned(ft) };
}

/// # Safety
///
/// `lpSystemTimeAsFileTime` must be null or point to a writable [`FILETIME`].
pub unsafe extern "win64" fn GetSystemTimePreciseAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME) {
    // SAFETY: same contract as `GetSystemTimeAsFileTime`; Linux `CLOCK_REALTIME`
    // is already sub-microsecond via vDSO.
    unsafe { GetSystemTimeAsFileTime(lpSystemTimeAsFileTime) };
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        QueryPerformanceFrequency, QueryPerformanceCounter, GetTickCount64, GetTickCount,
        SwitchToThread, Sleep, SleepEx, GetSystemTimeAsFileTime, GetSystemTimePreciseAsFileTime,
    )
}
