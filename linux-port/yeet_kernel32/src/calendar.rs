//! The calendar: `SYSTEMTIME`, local time, dates and times as text.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/time.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use crate::fail;
use crate::linux::clock;
use crate::locale::{LocaleValue, locale_by_name, locale_value};
use crate::text::wide_to_string;
use crate::time::{BOOL, FALSE, FILETIME, TICKS_PER_SEC, TRUE, WINDOWS_TO_UNIX_EPOCH_SECS, realtime_filetime_ticks};
use crate::winerror::{ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FLAGS, ERROR_INVALID_PARAMETER};

const WINDOWS_TO_UNIX_EPOCH_DAYS: i64 = WINDOWS_TO_UNIX_EPOCH_SECS / 86_400;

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

fn civil_from_unix_days(z: i64) -> (i64, u32, u32) {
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

fn unix_days_from_civil(y: i64, m: u32, d: u32) -> i64 {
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
pub unsafe extern "win64" fn FileTimeToSystemTime(
    lpFileTime: *const FILETIME,
    lpSystemTime: *mut SYSTEMTIME,
) -> BOOL {
    if lpFileTime.is_null() || lpSystemTime.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: caller guarantees `lpFileTime` is readable.
    let ticks = unsafe { lpFileTime.read_unaligned() }.to_ticks();
    // Windows rejects values with the sign bit set (year > 30827).
    if (ticks as i64) < 0 {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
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
        return fail(ERROR_INVALID_PARAMETER, FALSE);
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
pub unsafe extern "win64" fn SystemTimeToFileTime(
    lpSystemTime: *const SYSTEMTIME,
    lpFileTime: *mut FILETIME,
) -> BOOL {
    if lpSystemTime.is_null() || lpFileTime.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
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
        return fail(ERROR_INVALID_PARAMETER, FALSE);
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
pub unsafe extern "win64" fn GetSystemTime(lpSystemTime: *mut SYSTEMTIME) {
    if lpSystemTime.is_null() {
        return;
    }
    let ft = FILETIME::from_ticks(realtime_filetime_ticks());
    // SAFETY: `ft` is on our stack; `lpSystemTime` is caller's writable pointer.
    unsafe {
        let _ = FileTimeToSystemTime(&ft, lpSystemTime);
    }
}

/// # Safety
///
/// `lpSystemTime` must be null or point to a writable [`SYSTEMTIME`].
pub unsafe extern "win64" fn GetLocalTime(lpSystemTime: *mut SYSTEMTIME) {
    if lpSystemTime.is_null() {
        return;
    }
    let now = clock::wall();
    let secs = now.as_secs() as libc::time_t;
    // SAFETY: `tm` is POD and initialized by `localtime_r`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to stack `time_t` and `tm`.
    let res = unsafe { libc::localtime_r(&secs, &mut tm) };
    if res.is_null() {
        // Fallback to UTC if localtime_r ever fails.
        // SAFETY: `lpSystemTime` is caller's writable pointer.
        unsafe { GetSystemTime(lpSystemTime) };
        return;
    }
    let st = SYSTEMTIME {
        wYear: (tm.tm_year + 1900) as u16,
        wMonth: (tm.tm_mon + 1) as u16,
        wDayOfWeek: tm.tm_wday as u16,
        wDay: tm.tm_mday as u16,
        wHour: tm.tm_hour as u16,
        wMinute: tm.tm_min as u16,
        wSecond: tm.tm_sec.min(59) as u16,
        wMilliseconds: now.subsec_millis() as u16,
    };
    // SAFETY: caller guarantees `lpSystemTime` is writable.
    unsafe { lpSystemTime.write_unaligned(st) };
}

/// Seconds local time is ahead of UTC now (`tm_gmtoff` of `localtime_r` of
/// the current time): the offset [`GetLocalTime`] applies, so the conversions
/// below agree with it. `0` if `localtime_r` fails, as [`GetLocalTime`] falls
/// back to UTC.
pub(crate) fn local_offset_secs() -> i64 {
    let secs = clock::wall().as_secs() as libc::time_t;
    // SAFETY: `tm` is POD and initialized by `localtime_r`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to stack `time_t` and `tm`.
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return 0;
    }
    tm.tm_gmtoff
}

/// `ticks` moved by `secs` seconds, wrapping as Wine's `LARGE_INTEGER` sums.
fn shift_ticks(ticks: u64, secs: i64) -> u64 {
    ticks.wrapping_add_signed(secs.wrapping_mul(TICKS_PER_SEC as i64))
}

/// `FileTimeToLocalFileTime`: UTC to local by the bias in effect now, not
/// the one at the given time (Windows and Wine's `RtlSystemTimeToLocalTime`
/// alike), the same as [`GetLocalTime`]'s.
/// # Safety
///
/// `lpFileTime` must be readable and `lpLocalFileTime` writable (they may be
/// the same).
pub unsafe extern "win64" fn FileTimeToLocalFileTime(
    lpFileTime: *const FILETIME,
    lpLocalFileTime: *mut FILETIME,
) -> BOOL {
    if lpFileTime.is_null() || lpLocalFileTime.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: caller's promise.
    let utc = unsafe { lpFileTime.read_unaligned() }.to_ticks();
    let local = FILETIME::from_ticks(shift_ticks(utc, local_offset_secs()));
    // SAFETY: caller's promise.
    unsafe { lpLocalFileTime.write_unaligned(local) };
    TRUE
}

/// # Safety
///
/// `lpLocalFileTime` must be readable and `lpFileTime` writable (they may be
/// the same).
pub unsafe extern "win64" fn LocalFileTimeToFileTime(
    lpLocalFileTime: *const FILETIME,
    lpFileTime: *mut FILETIME,
) -> BOOL {
    if lpLocalFileTime.is_null() || lpFileTime.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: caller's promise.
    let local = unsafe { lpLocalFileTime.read_unaligned() }.to_ticks();
    let utc = FILETIME::from_ticks(shift_ticks(local, local_offset_secs().wrapping_neg()));
    // SAFETY: caller's promise.
    unsafe { lpFileTime.write_unaligned(utc) };
    TRUE
}

/// `picture` with its fields filled in: `d`..`dddd`, `M`..`MMMM`, `y`..`yyyy`, `h`, `H`, `m`, `s`, `t`
/// runs, and text between quotes as it is. `g` (the era) prints nothing.
fn paint(picture: &[char], st: &SYSTEMTIME, date: bool) -> String {
    let name = |first: u32, nr: u16| match locale_value(crate::locale::Locale::EnUs, first + u32::from(nr)) {
        Some(LocaleValue::Text(text)) => text,
        _ => "",
    };
    let hour12 = (st.wHour + 11) % 12 + 1;
    let mut out = String::new();
    let mut at = 0;
    while at < picture.len() {
        let c = picture[at];
        if c == '\'' {
            at += 1;
            while at < picture.len() {
                if picture[at] == '\'' {
                    if picture.get(at + 1) != Some(&'\'') {
                        break;
                    }
                    at += 1;
                }
                out.push(picture[at]);
                at += 1;
            }
            at += 1;
            continue;
        }
        let run = picture[at..].iter().take_while(|&&u| u == c).count();
        at += run;
        let mut number = |n: u16| out.push_str(&if run == 1 { n.to_string() } else { format!("{n:02}") });
        match (c, date) {
            ('d', true) if run <= 2 => number(st.wDay),
            ('M', true) if run <= 2 => number(st.wMonth),
            ('y', true) if run <= 2 => number(st.wYear % 100),
            ('h', false) => number(hour12),
            ('H', false) => number(st.wHour),
            ('m', false) => number(st.wMinute),
            ('s', false) => number(st.wSecond),
            // SDAYNAME1 is Monday, `wDayOfWeek` counts from Sunday.
            ('d', true) => out.push_str(name(if run == 3 { 0x31 } else { 0x2a }, (st.wDayOfWeek + 6) % 7)),
            ('M', true) => out.push_str(name(if run == 3 { 0x44 } else { 0x38 }, st.wMonth - 1)),
            ('y', true) => out.push_str(&format!("{:04}", st.wYear)),
            ('g', true) => {}
            ('t', false) => {
                let mark = if st.wHour < 12 { "AM" } else { "PM" };
                out.push_str(if run == 1 { &mark[..1] } else { mark });
            }
            _ => out.extend(std::iter::repeat_n(c, run)),
        }
    }
    out
}

/// # Safety
/// `out` has room for `cap` units.
unsafe fn write_utf16_output(s: &str, out: *mut u16, cap: i32) -> i32 {
    let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let needed = units.len() as i32;
    if cap == 0 {
        return needed;
    }
    if out.is_null() || cap < needed {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    for (i, u) in units.into_iter().enumerate() {
        // SAFETY: `i < needed <= cap`, caller guarantees `out` holds `cap` `u16`s.
        unsafe { out.add(i).write_unaligned(u) };
    }
    needed
}

/// `*given`, or the local time now for null; the day of the week is worked out from the date.
/// `None` for no real time.
///
/// # Safety
/// `given` is null or readable.
unsafe fn time_or_now(given: *const SYSTEMTIME, date: bool) -> Option<SYSTEMTIME> {
    let mut st = SYSTEMTIME::default();
    if given.is_null() {
        // SAFETY: `st` is on our stack.
        unsafe { GetLocalTime(&mut st) };
        return Some(st);
    }
    // SAFETY: the caller's promise.
    st = unsafe { given.read_unaligned() };
    if !date {
        return (st.wHour < 24 && st.wMinute < 60 && st.wSecond < 60).then_some(st);
    }
    // The time of day plays no part in a date.
    let day = SYSTEMTIME { wYear: st.wYear, wMonth: st.wMonth, wDay: st.wDay, ..SYSTEMTIME::default() };
    let mut ticks = FILETIME::default();
    // SAFETY: both on our stack.
    unsafe {
        (SystemTimeToFileTime(&day, &mut ticks) != FALSE && FileTimeToSystemTime(&ticks, &mut st) != FALSE)
            .then_some(st)
    }
}

/// The locale's own picture for `lctype`, or null for a locale there is no data of.
///
/// # Safety
/// `locale` is null or NUL-terminated.
unsafe fn locale_picture(locale: *const u16, lctype: u32) -> Option<&'static str> {
    // SAFETY: the caller's promise.
    match locale_value(unsafe { locale_by_name(locale) }?, lctype)? {
        LocaleValue::Text(text) => Some(text),
        _ => None,
    }
}

/// Day and month names are the English ones.
///
/// # Safety
/// Non-null input pointers must be readable, strings NUL-terminated; `lpDateStr` must hold `cchDate`
/// writable `u16`s when `cchDate > 0`.
pub unsafe extern "win64" fn GetDateFormatEx(
    lpLocaleName: *const u16,
    dwFlags: u32,
    lpDate: *const SYSTEMTIME,
    lpFormat: *const u16,
    lpDateStr: *mut u16,
    cchDate: i32,
    _lpCalendar: *const u16,
) -> i32 {
    const DATE_SHORTDATE: u32 = 1;
    const DATE_LONGDATE: u32 = 2;
    const DATE_YEARMONTH: u32 = 8;
    const LOCALE_NOUSEROVERRIDE: u32 = 0x8000_0000;
    let lctype = match dwFlags & !LOCALE_NOUSEROVERRIDE {
        0 | DATE_SHORTDATE => 0x1f,
        DATE_LONGDATE => 0x20,
        DATE_YEARMONTH => 0x1006,
        _ => return fail(ERROR_INVALID_FLAGS, 0),
    };
    // SAFETY: the caller's promise.
    let (own, given, st) =
        unsafe { (locale_picture(lpLocaleName, lctype), wide_to_string(lpFormat), time_or_now(lpDate, true)) };
    let (Some(own), Some(st), 0..) = (own, st, cchDate) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    if given.is_some() && dwFlags & !LOCALE_NOUSEROVERRIDE != 0 {
        return fail(ERROR_INVALID_FLAGS, 0);
    }
    let picture: Vec<char> = given.as_deref().unwrap_or(own).chars().collect();
    // SAFETY: caller guarantees `lpDateStr` holds `cchDate` units if `cchDate > 0`.
    unsafe { write_utf16_output(&paint(&picture, &st, true), lpDateStr, cchDate) }
}

/// # Safety
/// Non-null input pointers must be readable, strings NUL-terminated; `lpTimeStr` must hold `cchTime`
/// writable `u16`s when `cchTime > 0`.
pub unsafe extern "win64" fn GetTimeFormatEx(
    lpLocaleName: *const u16,
    dwFlags: u32,
    lpTime: *const SYSTEMTIME,
    lpFormat: *const u16,
    lpTimeStr: *mut u16,
    cchTime: i32,
) -> i32 {
    const TIME_NOSECONDS: u32 = 2;
    const LOCALE_NOUSEROVERRIDE: u32 = 0x8000_0000;
    let lctype = match dwFlags & !LOCALE_NOUSEROVERRIDE {
        0 => 0x1003,
        TIME_NOSECONDS => 0x79,
        // No minutes, no marker and forced 24 hours would need the picture taken apart.
        _ => return fail(ERROR_INVALID_FLAGS, 0),
    };
    // SAFETY: the caller's promise.
    let (own, given, st) =
        unsafe { (locale_picture(lpLocaleName, lctype), wide_to_string(lpFormat), time_or_now(lpTime, false)) };
    let (Some(own), Some(st), 0..) = (own, st, cchTime) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    if given.is_some() && lctype != 0x1003 {
        return fail(ERROR_INVALID_FLAGS, 0);
    }
    let picture: Vec<char> = given.as_deref().unwrap_or(own).chars().collect();
    // SAFETY: caller guarantees `lpTimeStr` holds `cchTime` units if `cchTime > 0`.
    unsafe { write_utf16_output(&paint(&picture, &st, false), lpTimeStr, cchTime) }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        FileTimeToSystemTime, SystemTimeToFileTime, GetSystemTime, GetLocalTime,
        FileTimeToLocalFileTime, LocalFileTimeToFileTime, GetDateFormatEx, GetTimeFormatEx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null;

    const LEAP_DAY: SYSTEMTIME = SYSTEMTIME {
        wYear: 2024, wMonth: 2, wDayOfWeek: 4, wDay: 29, wHour: 13, wMinute: 5, wSecond: 9, wMilliseconds: 250,
    };

    #[test]
    fn dates_go_to_ticks_and_back() {
        let (mut ticks, mut back) = (FILETIME::default(), SYSTEMTIME::default());
        // SAFETY: all live locals.
        unsafe {
            assert_eq!(SystemTimeToFileTime(&LEAP_DAY, &mut ticks), TRUE);
            assert_eq!(ticks.to_ticks(), 133_536_855_092_500_000);
            assert_eq!(FileTimeToSystemTime(&ticks, &mut back), TRUE);
            assert_eq!(back, LEAP_DAY);
            assert_eq!(SystemTimeToFileTime(&SYSTEMTIME { wYear: 2023, ..LEAP_DAY }, &mut ticks), FALSE);
            let (mut local, mut utc) = (FILETIME::default(), FILETIME::default());
            assert_eq!(FileTimeToLocalFileTime(&ticks, &mut local), TRUE);
            assert_eq!(LocalFileTimeToFileTime(&local, &mut utc), TRUE);
            assert_eq!(utc, ticks);
        }
    }

    fn date(flags: u32, picture: Option<&str>) -> Option<String> {
        let picture: Option<Vec<u16>> = picture.map(|p| p.encode_utf16().chain([0]).collect());
        let mut out = [0u16; 80];
        // SAFETY: null or NUL-terminated, a live date, and the room given.
        let n = unsafe {
            GetDateFormatEx(null(), flags, &LEAP_DAY, picture.as_ref().map_or(null(), |p| p.as_ptr()), out.as_mut_ptr(), 80, null())
        };
        (n > 0).then(|| String::from_utf16(&out[..n as usize - 1]).unwrap())
    }

    fn time(flags: u32, picture: Option<&str>) -> Option<String> {
        let picture: Option<Vec<u16>> = picture.map(|p| p.encode_utf16().chain([0]).collect());
        let mut out = [0u16; 80];
        // SAFETY: as above.
        let n = unsafe {
            GetTimeFormatEx(null(), flags, &LEAP_DAY, picture.as_ref().map_or(null(), |p| p.as_ptr()), out.as_mut_ptr(), 80)
        };
        (n > 0).then(|| String::from_utf16(&out[..n as usize - 1]).unwrap())
    }

    #[test]
    fn dates_and_times_are_printed_by_their_picture() {
        assert_eq!(date(0, None).as_deref(), Some("2/29/2024"));
        assert_eq!(date(2, None).as_deref(), Some("Thursday, February 29, 2024"));
        assert_eq!(date(0, Some("yyyy-MM-dd ddd MMM 'd''x' yy")).as_deref(), Some("2024-02-29 Thu Feb d'x 24"));
        assert_eq!(date(0x40, None), None);
        assert_eq!(time(0, None).as_deref(), Some("1:05:09 PM"));
        assert_eq!(time(2, None).as_deref(), Some("1:05 PM"));
        assert_eq!(time(0, Some("HH':'mm:ss t")).as_deref(), Some("13:05:09 P"));
        assert_eq!(time(8, None), None);
    }
}
