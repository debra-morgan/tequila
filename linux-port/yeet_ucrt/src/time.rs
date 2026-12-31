//! Time zones, and dates as text in the "C" locale.

use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::null;
use std::sync::LazyLock;

use crate::error::{refuse, set_host_errno};
use crate::heap::malloc;
use crate::text::{Text, text_len};

/// `struct tm`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WinTm {
    sec: c_int,
    min: c_int,
    hour: c_int,
    mday: c_int,
    mon: c_int,
    year: c_int,
    wday: c_int,
    yday: c_int,
    isdst: c_int,
}

impl WinTm {
    const INVALID: Self =
        Self { sec: -1, min: -1, hour: -1, mday: -1, mon: -1, year: -1, wday: -1, yday: -1, isdst: -1 };

    fn from_host(t: &libc::tm) -> Self {
        Self {
            sec: t.tm_sec,
            min: t.tm_min,
            hour: t.tm_hour,
            mday: t.tm_mday,
            mon: t.tm_mon,
            year: t.tm_year,
            wday: t.tm_wday,
            yday: t.tm_yday,
            isdst: t.tm_isdst,
        }
    }

    fn host(&self) -> libc::tm {
        // SAFETY: plain C data, valid all zero.
        let mut t: libc::tm = unsafe { std::mem::zeroed() };
        t.tm_sec = self.sec;
        t.tm_min = self.min;
        t.tm_hour = self.hour;
        t.tm_mday = self.mday;
        t.tm_mon = self.mon;
        t.tm_year = self.year;
        t.tm_isdst = self.isdst;
        // For `%z` and `%Z`: the zone's offset and name at that time. `mktime` puts the other fields in
        // range, so they are set after it.
        let mut zone = t;
        // SAFETY: our own struct; the zone's name lives as long as the process.
        if unsafe { libc::mktime(&mut zone) } != -1 {
            t.tm_gmtoff = zone.tm_gmtoff;
            t.tm_zone = zone.tm_zone;
        } else {
            t.tm_zone = c"".as_ptr();
        }
        t.tm_wday = self.wday;
        t.tm_yday = self.yday;
        t
    }
}

/// # Safety
/// `out` is null or writable, `time` null or readable.
unsafe extern "win64" fn _localtime64_s(out: *mut WinTm, time: *const i64) -> c_int {
    /// The last second of the year 3000, as on Windows.
    const LAST: i64 = 0x7_9358_2AFF;
    if out.is_null() {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    // SAFETY: not null; the caller's promise.
    unsafe { *out = WinTm::INVALID };
    if time.is_null() {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    // SAFETY: not null; the caller's promise.
    let time = unsafe { *time };
    // SAFETY: plain C data, valid all zero.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: our own struct.
    if !(0..=LAST).contains(&time) || unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        set_host_errno(libc::EINVAL);
        return libc::EINVAL;
    }
    // SAFETY: as above.
    unsafe { *out = WinTm::from_host(&tm) };
    0
}

/// The time that `tm` is in the local zone, or -1 for one before 1970. `tm` comes back in range.
///
/// # Safety
/// `tm` is null or a `struct tm`.
unsafe extern "win64" fn _mktime64(tm: *mut WinTm) -> i64 {
    // SAFETY: the caller's promise.
    let Some(tm) = (unsafe { tm.as_mut() }) else {
        return refuse(libc::EINVAL, -1);
    };
    let mut host = tm.host();
    // SAFETY: our own struct.
    let time = unsafe { libc::mktime(&mut host) };
    if time < 0 {
        set_host_errno(libc::EINVAL);
        return -1;
    }
    *tm = WinTm::from_host(&host);
    time
}

/// `struct __timeb64`.
#[repr(C)]
struct WinTimeb64 {
    time: i64,
    millitm: u16,
    /// Of standard time, in minutes west of UTC.
    timezone: i16,
    dstflag: i16,
}

/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn _ftime64(out: *mut WinTimeb64) {
    if out.is_null() {
        return refuse(libc::EINVAL, ());
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let time = now.as_secs() as i64;
    // SAFETY: plain C data, valid all zero.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: our own structs; on failure `tm` stays UTC.
    unsafe { libc::localtime_r(&time, &mut tm) };
    let summer = tm.tm_isdst > 0;
    let standard = tm.tm_gmtoff - if summer { 3600 } else { 0 };
    let answer = WinTimeb64 {
        time,
        millitm: now.subsec_millis() as u16,
        timezone: (-standard / 60) as i16,
        dstflag: summer.into(),
    };
    // SAFETY: not null; the caller's promise.
    unsafe { out.write(answer) };
}

/// The host's format for one of Windows'. `%#d` is no leading zero, `%#c` and `%#x` are the long date;
/// `#` before anything else means nothing.
fn host_format(format: &str) -> CString {
    let mut out = String::with_capacity(format.len());
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        out.push(c);
        if c != '%' {
            continue;
        }
        match chars.next() {
            Some('#') => match chars.next() {
                Some('c') => out.push_str("A, %B %d, %Y %H:%M:%S"),
                Some('x') => out.push_str("A, %B %d, %Y"),
                Some(c @ ('d' | 'H' | 'I' | 'j' | 'm' | 'M' | 'S' | 'U' | 'w' | 'W' | 'y' | 'Y')) => out.extend(['-', c]),
                Some(c) => out.push(c),
                None => {}
            },
            Some(c) => out.push(c),
            None => {}
        }
    }
    CString::new(out).unwrap_or_default()
}

/// # Safety
/// `buf` holds `max` characters, `format` is NUL-terminated and `tm` readable; or they are null.
unsafe fn format_time<T: Text>(buf: *mut T, max: usize, format: *const T, tm: *const WinTm) -> usize {
    if buf.is_null() || max == 0 {
        return refuse(libc::EINVAL, 0);
    }
    // SAFETY: at least one character; the caller's promise.
    unsafe { buf.write(T::from_wide(0)) };
    if format.is_null() || tm.is_null() {
        return refuse(libc::EINVAL, 0);
    }
    // SAFETY: the caller's promise.
    let format = unsafe { std::slice::from_raw_parts(format, text_len(format)) };
    if format.is_empty() {
        return 0;
    }
    let format = host_format(&T::decode(format));
    // SAFETY: not null; the caller's promise.
    let tm = unsafe { (*tm).host() };
    // A character of the text takes 4 bytes at most.
    let mut text = vec![0u8; max.saturating_mul(4)];
    // SAFETY: our buffer, format and struct. The process never calls the host's `setlocale`, so the
    // names are the "C" locale's.
    let length = unsafe { libc::strftime(text.as_mut_ptr().cast(), text.len(), format.as_ptr(), &tm) };
    let text = T::encode(&String::from_utf8_lossy(&text[..length]));
    if text.len() >= max {
        set_host_errno(libc::ERANGE);
        return 0;
    }
    // SAFETY: shorter than the caller's `max`.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf, text.len());
        buf.add(text.len()).write(T::from_wide(0));
    }
    text.len()
}

/// `names` is a [`TimeNames`], which is the "C" locale's.
///
/// # Safety
/// As [`format_time`].
unsafe extern "win64" fn _Strftime(
    buf: *mut u8,
    max: usize,
    format: *const u8,
    tm: *const WinTm,
    _names: *const c_void,
) -> usize {
    // SAFETY: the caller's promise.
    unsafe { format_time(buf, max, format, tm) }
}

/// # Safety
/// As [`_Strftime`].
unsafe extern "win64" fn _Wcsftime(
    buf: *mut u16,
    max: usize,
    format: *const u16,
    tm: *const WinTm,
    _names: *const c_void,
) -> usize {
    // SAFETY: the caller's promise.
    unsafe { format_time(buf, max, format, tm) }
}

/// # Safety
/// As [`format_time`].
unsafe extern "win64" fn strftime(buf: *mut u8, max: usize, format: *const u8, tm: *const WinTm) -> usize {
    // SAFETY: the caller's promise.
    unsafe { format_time(buf, max, format, tm) }
}

const DAYS: [(&str, &str); 7] = [
    ("Sun", "Sunday"),
    ("Mon", "Monday"),
    ("Tue", "Tuesday"),
    ("Wed", "Wednesday"),
    ("Thu", "Thursday"),
    ("Fri", "Friday"),
    ("Sat", "Saturday"),
];
const MONTHS: [(&str, &str); 12] = [
    ("Jan", "January"),
    ("Feb", "February"),
    ("Mar", "March"),
    ("Apr", "April"),
    ("May", "May"),
    ("Jun", "June"),
    ("Jul", "July"),
    ("Aug", "August"),
    ("Sep", "September"),
    ("Oct", "October"),
    ("Nov", "November"),
    ("Dec", "December"),
];

/// `:Sun:Sunday:Mon:Monday...`, a block the caller frees.
fn names<T: Text>(list: &[(&str, &str)]) -> *mut T {
    let text: String = list.iter().map(|(short, long)| format!(":{short}:{long}")).collect();
    let mut units = T::encode(&text);
    units.push(T::from_wide(0));
    let block = malloc(units.len() * size_of::<T>()).cast::<T>();
    if !block.is_null() {
        // SAFETY: a new block of that size.
        unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), block, units.len()) };
    }
    block
}

extern "win64" fn _Getdays() -> *mut u8 {
    names(&DAYS)
}

extern "win64" fn _W_Getdays() -> *mut u16 {
    names(&DAYS)
}

extern "win64" fn _Getmonths() -> *mut u8 {
    names(&MONTHS)
}

extern "win64" fn _W_Getmonths() -> *mut u16 {
    names(&MONTHS)
}

/// `__crt_lc_time_data`.
#[repr(C)]
#[derive(Clone, Copy)]
struct TimeNames {
    wday_abbr: [*const c_char; 7],
    wday: [*const c_char; 7],
    month_abbr: [*const c_char; 12],
    month: [*const c_char; 12],
    ampm: [*const c_char; 2],
    ww_sdatefmt: *const c_char,
    ww_ldatefmt: *const c_char,
    ww_timefmt: *const c_char,
    ww_caltype: c_int,
    /// MSVC's `long`: 32 bits.
    refcount: i32,
    w_wday_abbr: [*const u16; 7],
    w_wday: [*const u16; 7],
    w_month_abbr: [*const u16; 12],
    w_month: [*const u16; 12],
    w_ampm: [*const u16; 2],
    w_ww_sdatefmt: *const u16,
    w_ww_ldatefmt: *const u16,
    w_ww_timefmt: *const u16,
    w_ww_locale_name: *const u16,
}

/// `_Gettnames` and `_W_Gettnames`: a copy of the locale's names, which the caller frees; the text it
/// points at stays.
extern "win64" fn _Gettnames() -> *mut c_void {
    struct Names(TimeNames);
    // SAFETY: points only at leaked text, never written.
    unsafe impl Send for Names {}
    // SAFETY: as above.
    unsafe impl Sync for Names {}
    static NAMES: LazyLock<Names> = LazyLock::new(|| {
        let n = |s: &str| CString::new(s).unwrap_or_default().into_raw().cast_const();
        let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>().leak().as_ptr();
        Names(TimeNames {
            wday_abbr: DAYS.map(|d| n(d.0)),
            wday: DAYS.map(|d| n(d.1)),
            month_abbr: MONTHS.map(|m| n(m.0)),
            month: MONTHS.map(|m| n(m.1)),
            ampm: [n("AM"), n("PM")],
            ww_sdatefmt: n("MM/dd/yy"),
            ww_ldatefmt: n("dddd, MMMM dd, yyyy"),
            ww_timefmt: n("HH:mm:ss"),
            ww_caltype: 1,
            refcount: 0,
            w_wday_abbr: DAYS.map(|d| w(d.0)),
            w_wday: DAYS.map(|d| w(d.1)),
            w_month_abbr: MONTHS.map(|m| w(m.0)),
            w_month: MONTHS.map(|m| w(m.1)),
            w_ampm: [w("AM"), w("PM")],
            w_ww_sdatefmt: w("MM/dd/yy"),
            w_ww_ldatefmt: w("dddd, MMMM dd, yyyy"),
            w_ww_timefmt: w("HH:mm:ss"),
            w_ww_locale_name: null(),
        })
    });
    let block = malloc(size_of::<TimeNames>()).cast::<TimeNames>();
    if !block.is_null() {
        // SAFETY: a new block of that size.
        unsafe { block.write(NAMES.0) };
    }
    block.cast()
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        _localtime64_s, _mktime64, _ftime64, strftime, _Strftime, _Wcsftime, _Getdays, _W_Getdays, _Getmonths,
        _W_Getmonths, _Gettnames;
        "_W_Gettnames" => _Gettnames,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW_YEAR: WinTm = WinTm { sec: 5, min: 4, hour: 3, mday: 1, mon: 0, year: 125, wday: 3, yday: 0, isdst: 0 };

    fn formatted(format: &str, room: usize) -> String {
        let format: Vec<u16> = format.encode_utf16().chain([0]).collect();
        let mut out = vec![1u16; room];
        // SAFETY: the buffers above.
        let length = unsafe { _Wcsftime(out.as_mut_ptr(), room, format.as_ptr(), &NEW_YEAR, null()) };
        assert_eq!(out[length], 0);
        String::from_utf16(&out[..length]).unwrap()
    }

    #[test]
    fn dates_as_windows_writes_them() {
        assert_eq!(formatted("%a %A %b %B %d/%m/%Y %I %p é", 80), "Wed Wednesday Jan January 01/01/2025 03 AM é");
        assert_eq!(formatted("%#d.%#m. %#H:%M", 80), "1.1. 3:04");
        assert_eq!(formatted("%#x", 80), "Wednesday, January 01, 2025");
        assert_eq!(formatted("%c|%x|%X", 80), "Wed Jan  1 03:04:05 2025|01/01/25|03:04:05");
        assert_eq!(formatted("%Y", 5), "2025");
        assert_eq!(formatted("%Y", 4), "", "no room for the NUL");
        assert_eq!(crate::errno(), 34);
    }

    #[test]
    fn times_out_of_range_are_refused() {
        let mut tm = NEW_YEAR;
        // SAFETY: our own values.
        unsafe {
            assert_eq!(_localtime64_s(&mut tm, &-1), 22);
            assert_eq!(tm, WinTm::INVALID);
            assert_eq!(_localtime64_s(&mut tm, &1_750_000_000), 0);
        }
        assert_eq!(tm.year, 125);
    }

    #[test]
    fn local_time_there_and_back() {
        let mut tm = NEW_YEAR;
        // SAFETY: our own values.
        unsafe {
            for time in [1_750_000_000, 1_735_700_000] {
                assert_eq!(_localtime64_s(&mut tm, &time), 0);
                assert_eq!(_mktime64(&mut tm), time);
            }
            let same = tm;
            tm.sec += 60;
            tm.min -= 1;
            tm.wday = 0;
            assert_eq!((_mktime64(&mut tm), tm), (1_735_700_000, same), "in range again");
            assert_eq!(_mktime64(&mut WinTm { year: 60, ..NEW_YEAR }), -1);
            let mut now = WinTimeb64 { time: 0, millitm: 0, timezone: 0, dstflag: 0 };
            _ftime64(&mut now);
            assert_eq!(_localtime64_s(&mut tm, &now.time), 0);
            // The local clock read as UTC, and the zone, are the time.
            let mut utc = tm.host();
            let west = i64::from(now.timezone) * 60 - i64::from(now.dstflag) * 3600;
            assert_eq!(libc::timegm(&mut utc) + west, now.time);
            assert!(now.millitm < 1000);
        }
    }

    #[test]
    fn the_names_are_a_list() {
        let days = _Getdays();
        // SAFETY: a NUL-terminated block of our heap.
        unsafe {
            assert!(std::ffi::CStr::from_ptr(days.cast()).to_bytes().starts_with(b":Sun:Sunday:Mon:Monday:"));
            crate::heap::free(days.cast());
        }
    }
}
