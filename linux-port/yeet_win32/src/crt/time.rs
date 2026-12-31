//! The C runtime's UTC times (Wine's dlls/msvcrt/time.c). The ones that ask for the time zone stay
//! in ucrtbase.dll with it.

use std::cell::UnsafeCell;
use std::ffi::c_int;

use super::{EINVAL, in_use, set_errno};
use crate::sys::wall_ticks;
use crate::time::{civil_from_unix_days, unix_days_from_civil};

const TICKS_PER_SEC: i64 = 10_000_000;
const SECS_PER_DAY: i64 = 86_400;
/// 1601 to 1970, in seconds.
const EPOCH: i64 = 11_644_473_600;
/// The last second of 3000, UTC-12, and what Wine adds.
const LAST: i64 = 0x7_9340_6fff + 1_605_600;
const FIRST: i64 = -43_200;

/// `struct tm`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tm {
    pub sec: c_int,
    pub min: c_int,
    pub hour: c_int,
    pub mday: c_int,
    pub mon: c_int,
    pub year: c_int,
    pub wday: c_int,
    pub yday: c_int,
    pub isdst: c_int,
}

impl Tm {
    const INVALID: Self =
        Self { sec: -1, min: -1, hour: -1, mday: -1, mon: -1, year: -1, wday: -1, yday: -1, isdst: -1 };

    /// Of seconds since 1970.
    fn from_unix(secs: i64) -> Self {
        let (days, of_day) = (secs.div_euclid(SECS_PER_DAY), secs.rem_euclid(SECS_PER_DAY) as c_int);
        let (year, month, day) = civil_from_unix_days(days);
        Self {
            sec: of_day % 60,
            min: of_day / 60 % 60,
            hour: of_day / 3600,
            mday: day as c_int,
            mon: month as c_int - 1,
            year: year as c_int - 1900,
            // 1970 began on a Thursday.
            wday: (days + 4).rem_euclid(7) as c_int,
            yday: (days - unix_days_from_civil(year, 1, 1)) as c_int,
            isdst: 0,
        }
    }
}

#[unsafe(export_name = "pw32__time64")]
pub unsafe extern "win64" fn time64(out: *mut i64) -> i64 {
    in_use();
    let now = (wall_ticks() / TICKS_PER_SEC as u64) as i64 - EPOCH;
    if !out.is_null() {
        // SAFETY: the caller's.
        unsafe { *out = now };
    }
    now
}

#[unsafe(export_name = "pw32__difftime64")]
pub extern "win64" fn difftime64(end: i64, start: i64) -> f64 {
    end.wrapping_sub(start) as f64
}

#[unsafe(export_name = "pw32__gmtime64_s")]
pub unsafe extern "win64" fn gmtime64_s(out: *mut Tm, secs: *const i64) -> c_int {
    // SAFETY: the caller's pointers, or null.
    unsafe {
        let secs = secs.as_ref().filter(|secs| (FIRST..=LAST).contains(secs));
        if !out.is_null() {
            *out = secs.map_or(Tm::INVALID, |&secs| Tm::from_unix(secs));
            if secs.is_some() {
                return 0;
            }
        }
    }
    set_errno(EINVAL);
    EINVAL
}

thread_local!(static BUFFER: UnsafeCell<Tm> = const { UnsafeCell::new(Tm::INVALID) });

/// The result is the thread's own, until its next call.
#[unsafe(export_name = "pw32__gmtime64")]
pub unsafe extern "win64" fn gmtime64(secs: *const i64) -> *mut Tm {
    let out = BUFFER.with(UnsafeCell::get);
    // SAFETY: `out` is this thread's; the caller's `secs`.
    if unsafe { gmtime64_s(out, secs) } == 0 { out } else { std::ptr::null_mut() }
}

#[unsafe(export_name = "pw32__mkgmtime64")]
pub unsafe extern "win64" fn mkgmtime64(tm: *mut Tm) -> i64 {
    // SAFETY: the caller's.
    let tm = unsafe { &mut *tm };
    let year = i64::from(tm.year) + i64::from(tm.mon.div_euclid(12));
    tm.mon = tm.mon.rem_euclid(12);
    if !(70..=1100).contains(&year) {
        set_errno(EINVAL);
        return -1;
    }
    let first = (unix_days_from_civil(year + 1900, tm.mon as u32 + 1, 1) * SECS_PER_DAY + EPOCH) * TICKS_PER_SEC;
    // In Wine's 100 ns steps, which wrap.
    let ticks = [(tm.sec, 1), (tm.min, 60), (tm.hour, 3600), (tm.mday.wrapping_sub(1), SECS_PER_DAY)]
        .into_iter()
        .fold(first, |sum, (n, secs)| sum.wrapping_add(i64::from(n).wrapping_mul(secs * TICKS_PER_SEC)));
    // Before 1601 Wine's conversion fails and the first of the month stays.
    *tm = if ticks >= 0 {
        Tm::from_unix(ticks / TICKS_PER_SEC - EPOCH)
    } else {
        Tm { wday: 0, ..Tm::from_unix(first / TICKS_PER_SEC - EPOCH) }
    };
    if ticks < EPOCH * TICKS_PER_SEC {
        set_errno(EINVAL);
        return -1;
    }
    ticks / TICKS_PER_SEC - EPOCH
}
