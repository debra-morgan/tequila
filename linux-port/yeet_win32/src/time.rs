//! The clock, dates and times. Every time comes from `sys`: Wine's clocks now, the kernel's in the
//! tests and in a build without Wine.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/time.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use crate::sys::{fail, local_offset_ticks, monotonic_ticks, tick_ms, wall_ticks, wide_to_string, write_units, wide_nul};
use crate::{BOOL, FALSE, TRUE};

const ERROR_INVALID_PARAMETER: u32 = 87;

/// QPC frequency in Hz: 10 MHz (100 ns ticks), matching Windows 10/11 and the
/// console hardware timer. Wine's is the same.
pub const QPC_FREQUENCY: i64 = 10_000_000;

const TICKS_PER_SEC: u64 = 10_000_000;
const WINDOWS_TO_UNIX_EPOCH_DAYS: i64 = 134_774;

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

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SYSTEMTIME {
    pub wYear: u16,
    pub wMonth: u16,
    pub wDayOfWeek: u16,
    pub wDay: u16,
    pub wHour: u16,
    pub wMinute: u16,
    pub wSecond: u16,
    pub wMilliseconds: u16,
}

/// # Safety
///
/// `lpFrequency` must be null or point to a writable `i64`.
#[unsafe(export_name = "pw32_QueryPerformanceFrequency")]
pub unsafe extern "win64" fn QueryPerformanceFrequency(lpFrequency: *mut i64) -> BOOL {
    if lpFrequency.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: caller guarantees `lpFrequency` is valid and writable.
    unsafe { lpFrequency.write_unaligned(QPC_FREQUENCY) };
    TRUE
}

/// # Safety
///
/// `lpPerformanceCount` must be null or point to a writable `i64`.
#[unsafe(export_name = "pw32_QueryPerformanceCounter")]
pub unsafe extern "win64" fn QueryPerformanceCounter(lpPerformanceCount: *mut i64) -> BOOL {
    if lpPerformanceCount.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let ticks = monotonic_ticks();
    // SAFETY: caller guarantees `lpPerformanceCount` is valid and writable.
    unsafe { lpPerformanceCount.write_unaligned(ticks) };
    TRUE
}

#[unsafe(export_name = "pw32_GetTickCount64")]
pub extern "win64" fn GetTickCount64() -> u64 {
    tick_ms()
}

#[unsafe(export_name = "pw32_GetTickCount")]
pub extern "win64" fn GetTickCount() -> u32 {
    tick_ms() as u32
}

/// # Safety
///
/// `lpSystemTimeAsFileTime` must be null or point to a writable [`FILETIME`].
#[unsafe(export_name = "pw32_GetSystemTimeAsFileTime")]
pub unsafe extern "win64" fn GetSystemTimeAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME) {
    if lpSystemTimeAsFileTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(wall_ticks());
    // SAFETY: caller guarantees pointer is writable.
    unsafe { lpSystemTimeAsFileTime.write_unaligned(ft) };
}

/// # Safety
///
/// `lpSystemTimeAsFileTime` must be null or point to a writable [`FILETIME`].
#[unsafe(export_name = "pw32_GetSystemTimePreciseAsFileTime")]
pub unsafe extern "win64" fn GetSystemTimePreciseAsFileTime(lpSystemTimeAsFileTime: *mut FILETIME) {
    // SAFETY: same contract as `GetSystemTimeAsFileTime`; `wall_ticks` is
    // the precise clock already.
    unsafe { GetSystemTimeAsFileTime(lpSystemTimeAsFileTime) };
}

pub(crate) fn civil_from_unix_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = y + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

pub(crate) fn unix_days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn is_leap_year(year: u16) -> bool {
    let y = u32::from(year);
    (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400)
}

fn days_in_month(year: u16, month: u16) -> u16 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// # Safety
///
/// `lpFileTime` must be readable and `lpSystemTime` must be writable (or null,
/// in which case `FALSE` is returned).
#[unsafe(export_name = "pw32_FileTimeToSystemTime")]
pub unsafe extern "win64" fn FileTimeToSystemTime(
    lpFileTime: *const FILETIME,
    lpSystemTime: *mut SYSTEMTIME,
) -> BOOL {
    if lpFileTime.is_null() || lpSystemTime.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: caller guarantees `lpFileTime` is readable.
    let ticks = unsafe { lpFileTime.read_unaligned() }.to_ticks();
    // Windows rejects values with the sign bit set (year > 30827).
    if (ticks as i64) < 0 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let total_secs = ticks / TICKS_PER_SEC;
    let sub_ticks = ticks % TICKS_PER_SEC;
    let ms = (sub_ticks / 10_000) as u16;
    let sec = (total_secs % 60) as u16;
    let total_mins = total_secs / 60;
    let min = (total_mins % 60) as u16;
    let total_hours = total_mins / 60;
    let hour = (total_hours % 24) as u16;
    let win_days = (total_hours / 24) as i64;
    let unix_days = win_days - WINDOWS_TO_UNIX_EPOCH_DAYS;
    let (year, month, day) = civil_from_unix_days(unix_days);
    if !(1601..=30827).contains(&year) {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // 1601-01-01 was a Monday (1).
    let dow = ((win_days + 1).rem_euclid(7)) as u16;
    let st = SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        wDayOfWeek: dow,
        wDay: day as u16,
        wHour: hour,
        wMinute: min,
        wSecond: sec,
        wMilliseconds: ms,
    };
    // SAFETY: caller guarantees `lpSystemTime` is writable.
    unsafe { lpSystemTime.write_unaligned(st) };
    TRUE
}

/// # Safety
///
/// `lpSystemTime` must be readable and `lpFileTime` must be writable (or null,
/// in which case `FALSE` is returned).
#[unsafe(export_name = "pw32_SystemTimeToFileTime")]
pub unsafe extern "win64" fn SystemTimeToFileTime(
    lpSystemTime: *const SYSTEMTIME,
    lpFileTime: *mut FILETIME,
) -> BOOL {
    if lpSystemTime.is_null() || lpFileTime.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: caller guarantees `lpSystemTime` is readable.
    let st = unsafe { lpSystemTime.read_unaligned() };
    let max_day = days_in_month(st.wYear, st.wMonth);
    if st.wYear < 1601
        || st.wYear > 30827
        || max_day == 0
        || st.wDay < 1
        || st.wDay > max_day
        || st.wHour >= 24
        || st.wMinute >= 60
        || st.wSecond >= 60
        || st.wMilliseconds >= 1000
    {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let unix_days = unix_days_from_civil(
        i64::from(st.wYear),
        u32::from(st.wMonth),
        u32::from(st.wDay),
    );
    let win_days = (unix_days + WINDOWS_TO_UNIX_EPOCH_DAYS) as u64;
    let secs = win_days * 86_400
        + u64::from(st.wHour) * 3_600
        + u64::from(st.wMinute) * 60
        + u64::from(st.wSecond);
    let ticks = secs * TICKS_PER_SEC + u64::from(st.wMilliseconds) * 10_000;
    // SAFETY: caller guarantees `lpFileTime` is writable.
    unsafe { lpFileTime.write_unaligned(FILETIME::from_ticks(ticks)) };
    TRUE
}

/// # Safety
///
/// `lpSystemTime` must be null or point to a writable [`SYSTEMTIME`].
#[unsafe(export_name = "pw32_GetSystemTime")]
pub unsafe extern "win64" fn GetSystemTime(lpSystemTime: *mut SYSTEMTIME) {
    if lpSystemTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(wall_ticks());
    // SAFETY: `ft` is on our stack; `lpSystemTime` is caller's writable pointer.
    unsafe {
        let _ = FileTimeToSystemTime(&ft, lpSystemTime);
    }
}

/// # Safety
///
/// `lpSystemTime` must be null or point to a writable [`SYSTEMTIME`].
#[unsafe(export_name = "pw32_GetLocalTime")]
pub unsafe extern "win64" fn GetLocalTime(lpSystemTime: *mut SYSTEMTIME) {
    if lpSystemTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(wall_ticks().wrapping_add_signed(local_offset_ticks()));
    // SAFETY: `ft` is on our stack; `lpSystemTime` is caller's writable pointer.
    unsafe {
        let _ = FileTimeToSystemTime(&ft, lpSystemTime);
    }
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October",
    "November", "December",
];

/// `st` written by a date or time picture ("ddd, dd MMM yyyy", "HH:mm:ss"), names in English.
fn by_picture(st: &SYSTEMTIME, picture: &str) -> String {
    let mut out = String::new();
    let mut rest = picture.chars().peekable();
    let number = |value: u16, width: usize| format!("{value:0width$}", width = width.min(2));
    let name = |names: &[&str], at: usize, count: usize| {
        let full = names.get(at).copied().unwrap_or("");
        if count == 3 { full.get(..3).unwrap_or(full).to_owned() } else { full.to_owned() }
    };
    while let Some(c) = rest.next() {
        if c == '\'' {
            while let Some(q) = rest.next() {
                if q != '\'' {
                    out.push(q);
                } else if rest.next_if_eq(&'\'').is_some() {
                    out.push('\'');
                } else {
                    break;
                }
            }
            continue;
        }
        if !"dMyhHmst".contains(c) {
            out.push(c);
            continue;
        }
        let mut count = 1;
        while rest.next_if_eq(&c).is_some() {
            count += 1;
        }
        let half_day = if st.wHour < 12 { "AM" } else { "PM" };
        out += &match (c, count) {
            ('d', 1 | 2) => number(st.wDay, count),
            ('d', _) => name(&DAYS, st.wDayOfWeek.into(), count),
            ('M', 1 | 2) => number(st.wMonth, count),
            ('M', _) => name(&MONTHS, usize::from(st.wMonth).wrapping_sub(1), count),
            ('y', 1 | 2) => number(st.wYear % 100, count),
            ('y', _) => format!("{:04}", st.wYear),
            ('h', _) => number((st.wHour + 11) % 12 + 1, count),
            ('H', _) => number(st.wHour, count),
            ('m', _) => number(st.wMinute, count),
            ('s', _) => number(st.wSecond, count),
            (_, 1) => half_day[..1].to_owned(),
            _ => half_day.to_owned(),
        };
    }
    out
}

/// # Safety
/// As [`GetDateFormatEx`]; `default` is the picture used without one.
unsafe fn format_ex(st: *const SYSTEMTIME, picture: *const u16, default: &str, out: *mut u16, cap: i32) -> i32 {
    if cap < 0 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let mut time = SYSTEMTIME::default();
    // SAFETY: `time` is ours; `st` and `picture` are null or readable, the caller's promise.
    let picture = unsafe {
        if st.is_null() {
            GetLocalTime(&mut time);
        } else {
            time = st.read_unaligned();
        }
        wide_to_string(picture)
    };
    let text = by_picture(&time, picture.as_deref().unwrap_or(default));
    write_units(&wide_nul(&text), out, cap)
}

/// # Safety
///
/// Non-null input pointers must be readable; `lpDateStr` must hold `cchDate`
/// writable `u16`s when `cchDate > 0`.
#[unsafe(export_name = "pw32_GetDateFormatEx")]
pub unsafe extern "win64" fn GetDateFormatEx(
    _lpLocaleName: *const u16,
    _dwFlags: u32,
    lpDate: *const SYSTEMTIME,
    lpFormat: *const u16,
    lpDateStr: *mut u16,
    cchDate: i32,
    _lpCalendar: *const u16,
) -> i32 {
    // SAFETY: the caller's pointers.
    unsafe { format_ex(lpDate, lpFormat, "yyyy-MM-dd", lpDateStr, cchDate) }
}

/// # Safety
///
/// Non-null input pointers must be readable; `lpTimeStr` must hold `cchTime`
/// writable `u16`s when `cchTime > 0`.
#[unsafe(export_name = "pw32_GetTimeFormatEx")]
pub unsafe extern "win64" fn GetTimeFormatEx(
    _lpLocaleName: *const u16,
    _dwFlags: u32,
    lpTime: *const SYSTEMTIME,
    lpFormat: *const u16,
    lpTimeStr: *mut u16,
    cchTime: i32,
) -> i32 {
    // SAFETY: the caller's pointers.
    unsafe { format_ex(lpTime, lpFormat, "HH:mm:ss", lpTimeStr, cchTime) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn system(ticks: u64) -> SYSTEMTIME {
        let mut st = SYSTEMTIME::default();
        assert_eq!(unsafe { FileTimeToSystemTime(&FILETIME::from_ticks(ticks), &mut st) }, TRUE);
        st
    }

    #[test]
    fn counter_runs_at_10_mhz() {
        let (mut freq, mut a, mut b) = (0, 0, 0);
        unsafe {
            assert_eq!(QueryPerformanceFrequency(&mut freq), TRUE);
            assert_eq!(QueryPerformanceFrequency(ptr::null_mut()), FALSE);
            assert_eq!(QueryPerformanceCounter(ptr::null_mut()), FALSE);
            QueryPerformanceCounter(&mut a);
            std::thread::sleep(std::time::Duration::from_millis(20));
            QueryPerformanceCounter(&mut b);
        }
        assert_eq!(freq, 10_000_000);
        assert!((200_000..20_000_000).contains(&(b - a)), "{}", b - a);
    }

    #[test]
    fn dates_go_both_ways() {
        // 2024-02-29 12:34:56.789, a Thursday: 1709210096.789 s of Unix time.
        let ticks = (1_709_210_096 + 11_644_473_600) * TICKS_PER_SEC + 7_890_000;
        let st = system(ticks);
        assert_eq!((st.wYear, st.wMonth, st.wDay, st.wDayOfWeek), (2024, 2, 29, 4));
        assert_eq!((st.wHour, st.wMinute, st.wSecond, st.wMilliseconds), (12, 34, 56, 789));
        let mut back = FILETIME::default();
        assert_eq!(unsafe { SystemTimeToFileTime(&st, &mut back) }, TRUE);
        assert_eq!(back.to_ticks(), ticks);
        let none = SYSTEMTIME { wYear: 2023, ..st };
        assert_eq!(unsafe { SystemTimeToFileTime(&none, &mut back) }, FALSE);
        for day in (0..4_000_000u64).step_by(97) {
            let st = system(day * 86_400 * TICKS_PER_SEC);
            assert_eq!(unsafe { SystemTimeToFileTime(&st, &mut back) }, TRUE);
            assert_eq!(back.to_ticks(), day * 86_400 * TICKS_PER_SEC);
        }
    }

    // Asks the build machine's `date`.
    #[cfg(not(windows))]
    #[test]
    fn now_is_now() {
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        let mut now = FILETIME::default();
        unsafe { GetSystemTimeAsFileTime(&mut now) };
        assert!((now.to_ticks() / TICKS_PER_SEC - 11_644_473_600).abs_diff(unix.as_secs()) <= 1);
        // `date` reads the same time zone.
        let run = std::process::Command::new("date").arg("+%z").output().unwrap();
        let zone: i64 = String::from_utf8(run.stdout).unwrap().trim().parse().unwrap();
        let secs = (zone / 100 * 60 + zone % 100) * 60;
        assert_eq!(local_offset_ticks(), secs * TICKS_PER_SEC as i64);
    }

    #[test]
    fn pictures() {
        let st = system((1_709_210_096 + 11_644_473_600) * TICKS_PER_SEC);
        assert_eq!(by_picture(&st, "ddd, dd MMM yyyy"), "Thu, 29 Feb 2024");
        assert_eq!(by_picture(&st, "yyyy'-'MM'-'dd'T'"), "2024-02-29T");
        assert_eq!(by_picture(&st, "HH:mm:ss h tt 'o''clock'"), "12:34:56 12 PM o'clock");
        assert_eq!(by_picture(&st, "dddd d MMMM yy"), "Thursday 29 February 24");
        let mut out = [0u16; 11];
        let date = |out: &mut [u16]| unsafe {
            GetDateFormatEx(ptr::null(), 0, &st, ptr::null(), out.as_mut_ptr(), out.len() as i32, ptr::null())
        };
        assert_eq!(date(&mut out), 11);
        assert_eq!(String::from_utf16_lossy(&out[..10]), "2024-02-29");
        assert_eq!(date(&mut out[..5]), 0);
        assert_eq!(date(&mut []), 11);
    }
}
