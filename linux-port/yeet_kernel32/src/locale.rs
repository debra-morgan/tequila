//! Code pages, locales, character classes and messages. The user's locale is en-US.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/stubs.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::ffi::{c_char, c_int, c_void};
use std::ptr::null;

use crate::text::{text_len, wide_to_string};
use crate::time::BOOL;
use crate::winerror::*;

/// 0, what these functions return when they fail, with the last error set.
fn fail(code: u32) -> c_int {
    crate::fail(code, 0)
}

pub const CP_ACP: u32 = 0;
pub const CP_OEMCP: u32 = 1;
pub const CP_MACCP: u32 = 2;
pub const CP_THREAD_ACP: u32 = 3;
pub const CP_UTF7: u32 = 65000;
pub const CP_UTF8: u32 = 65001;

const CSTR_LESS_THAN: c_int = 1;
const CSTR_EQUAL: c_int = 2;
const CSTR_GREATER_THAN: c_int = 3;

const LANG_EN_US: u32 = 0x0409;
const EN_US: [u16; 6] = [101, 110, 45, 85, 83, 0];

fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// # Safety
/// `dst` is null or has room for `cap` units.
unsafe fn write_units<T: Copy>(units: &[T], dst: *mut T, cap: c_int) -> c_int {
    if cap <= 0 {
        return units.len() as c_int;
    }
    if dst.is_null() || (cap as usize) < units.len() {
        return fail(ERROR_INSUFFICIENT_BUFFER);
    }
    // SAFETY: not null, with room for them all; the caller's promise.
    unsafe { std::ptr::copy(units.as_ptr(), dst, units.len()) };
    units.len() as c_int
}

/// The code page a number means: the system's own is UTF-8, as `GetACP` says in PengVIn.
fn actual_code_page(code_page: u32) -> u32 {
    match code_page {
        CP_ACP | CP_OEMCP | CP_THREAD_ACP => CP_UTF8,
        CP_MACCP => 10000,
        page => page,
    }
}

/// Windows-1252's 0x80..=0x9f; its five holes are the C1 controls, as Windows maps them.
const WINDOWS_1252: [u16; 32] = [
    0x20ac, 0x81, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021, 0x02c6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8d,
    0x017d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x02dc, 0x2122, 0x0161, 0x203a,
    0x0153, 0x9d, 0x017e, 0x0178,
];

/// One byte's character in the single-byte code pages there is a table for. The others (437, 932,
/// ...) are refused, not guessed.
fn from_single_byte(code_page: u32) -> Option<fn(u8) -> u16> {
    match code_page {
        1252 => Some(|b| match b {
            0x80..=0x9f => WINDOWS_1252[usize::from(b - 0x80)],
            _ => b.into(),
        }),
        28591 => Some(u16::from),
        _ => None,
    }
}

/// # Safety
/// `src` holds `src_len` units, or is NUL-terminated when `src_len` is negative; its NUL is then
/// part of the slice.
unsafe fn counted<'a, T: crate::text::Text>(src: *const T, src_len: c_int) -> &'a [T] {
    // SAFETY: the caller's promise.
    unsafe {
        let len = if src_len < 0 { text_len(src) + 1 } else { src_len as usize };
        std::slice::from_raw_parts(src, len)
    }
}

/// # Safety
/// `src` holds `src_len` bytes, or is NUL-terminated when `src_len` is negative; `dst` has room for
/// `dst_len` units.
pub(crate) unsafe extern "win64" fn MultiByteToWideChar(
    code_page: u32,
    flags: u32,
    src: *const c_char,
    src_len: c_int,
    dst: *mut u16,
    dst_len: c_int,
) -> c_int {
    const MB_PRECOMPOSED: u32 = 1;
    const MB_ERR_INVALID_CHARS: u32 = 8;
    if src.is_null() || src_len == 0 || dst_len < 0 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let mut known = MB_ERR_INVALID_CHARS;
    if code_page != CP_UTF8 {
        known |= MB_PRECOMPOSED;
    }
    if flags & !known != 0 {
        return fail(ERROR_INVALID_FLAGS);
    }
    // SAFETY: the caller's promise.
    let bytes = unsafe { counted(src.cast::<u8>(), src_len) };
    let page = actual_code_page(code_page);
    let wide: Vec<u16> = if page == CP_UTF8 {
        let text = String::from_utf8_lossy(bytes);
        if flags & MB_ERR_INVALID_CHARS != 0 && matches!(text, std::borrow::Cow::Owned(_)) {
            return fail(ERROR_NO_UNICODE_TRANSLATION);
        }
        text.encode_utf16().collect()
    } else if let Some(character) = from_single_byte(page) {
        bytes.iter().map(|&b| character(b)).collect()
    } else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    // SAFETY: the caller's promise about `dst`.
    unsafe { write_units(&wide, dst, dst_len) }
}

/// # Safety
/// `src` holds `src_len` units, or is NUL-terminated when `src_len` is negative; `dst` has room for
/// `dst_len` bytes; `default_char` is null or readable, `used_default` null or writable.
pub(crate) unsafe extern "win64" fn WideCharToMultiByte(
    code_page: u32,
    flags: u32,
    src: *const u16,
    src_len: c_int,
    dst: *mut c_char,
    dst_len: c_int,
    default_char: *const c_char,
    used_default: *mut BOOL,
) -> c_int {
    const WC_ERR_INVALID_CHARS: u32 = 0x80;
    const WC_NO_BEST_FIT_CHARS: u32 = 0x400;
    if src.is_null() || src_len == 0 || dst_len < 0 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if code_page == CP_UTF8 && !(default_char.is_null() && used_default.is_null()) {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let known = if code_page == CP_UTF8 { WC_ERR_INVALID_CHARS } else { WC_ERR_INVALID_CHARS | WC_NO_BEST_FIT_CHARS };
    if flags & !known != 0 {
        return fail(ERROR_INVALID_FLAGS);
    }
    // SAFETY: the caller's promise.
    let units = unsafe { counted(src, src_len) };
    let page = actual_code_page(code_page);
    let mut replaced = false;
    let out: Vec<u8> = if page == CP_UTF8 {
        match String::from_utf16(units) {
            Ok(text) => text.into_bytes(),
            Err(_) if flags & WC_ERR_INVALID_CHARS != 0 => return fail(ERROR_NO_UNICODE_TRANSLATION),
            Err(_) => String::from_utf16_lossy(units).into_bytes(),
        }
    } else if let Some(character) = from_single_byte(page) {
        // SAFETY: not null; the caller's promise.
        let default = if default_char.is_null() { b'?' } else { unsafe { default_char.cast::<u8>().read() } };
        // Windows would pick a look-alike without `WC_NO_BEST_FIT_CHARS`; here it is the default.
        char::decode_utf16(units.iter().copied())
            .map(|c| {
                let unit = c.ok().and_then(|c| u16::try_from(u32::from(c)).ok());
                (0..=u8::MAX).find(|&b| Some(character(b)) == unit).unwrap_or_else(|| {
                    replaced = true;
                    default
                })
            })
            .collect()
    } else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    // SAFETY: the caller's promise about `used_default` and `dst`.
    unsafe {
        crate::put(used_default, BOOL::from(replaced));
        write_units(&out, dst.cast::<u8>(), dst_len)
    }
}

/// The order is [`sort_key`]'s.
/// # Safety
/// `s1` and `s2` hold `c1` and `c2` units, or are NUL-terminated where that is negative.
pub(crate) unsafe extern "win64" fn CompareStringEx(
    locale: *const u16,
    flags: u32,
    s1: *const u16,
    c1: c_int,
    s2: *const u16,
    c2: c_int,
    _ver: *const c_void,
    _reserved: *const c_void,
    _lparam: isize,
) -> c_int {
    // SAFETY: NULL or a NUL-terminated name.
    if s1.is_null() || s2.is_null() || unsafe { locale_by_name(locale) }.is_none() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let flags = flags & !LOCALE_USE_CP_ACP;
    if flags & !COMPARE_FLAGS != 0 {
        return fail(ERROR_INVALID_FLAGS);
    }
    // SAFETY: the caller's promise.
    let (a, b) = unsafe { (sorted(s1, c1), sorted(s2, c2)) };
    match sort_key(a, flags).cmp(&sort_key(b, flags)) {
        std::cmp::Ordering::Less => CSTR_LESS_THAN,
        std::cmp::Ordering::Equal => CSTR_EQUAL,
        std::cmp::Ordering::Greater => CSTR_GREATER_THAN,
    }
}

/// [`counted`] without the NUL, which has no place in an order.
/// # Safety
/// As [`counted`].
unsafe fn sorted<'a>(src: *const u16, len: c_int) -> &'a [u16] {
    // SAFETY: the caller's promise.
    let units = unsafe { counted(src, len) };
    if len < 0 { &units[..units.len() - 1] } else { units }
}

/// Windows' `lstrcmpW`: `CompareStringW` in the user's locale (not ordinal), as -1/0/1; a NULL
/// string sorts before any other.
/// # Safety
/// `s1` and `s2` are null or NUL-terminated.
pub(crate) unsafe extern "win64" fn lstrcmpW(s1: *const u16, s2: *const u16) -> c_int {
    match (s1.is_null(), s2.is_null()) {
        (true, true) => 0,
        (true, false) => -1,
        (false, true) => 1,
        // SAFETY: both NUL-terminated.
        _ => unsafe { CompareStringEx(null(), 0, s1, -1, s2, -1, null(), null(), 0) - 2 },
    }
}

/// # Safety
/// `s1` and `s2` are null or NUL-terminated.
unsafe extern "win64" fn lstrcmpiA(s1: *const u8, s2: *const u8) -> c_int {
    let key = |s: *const u8| {
        // SAFETY: the caller's promise.
        let units: Vec<u16> = unsafe { crate::text::read_text(s) }?.encode_utf16().collect();
        Some(sort_key(&units, NORM_IGNORECASE))
    };
    // A null string is `None`, which is less than any other.
    key(s1).cmp(&key(s2)) as c_int
}

/// By the units' numbers, not the language's order.
/// # Safety
/// As [`CompareStringEx`].
unsafe extern "win64" fn CompareStringOrdinal(
    s1: *const u16,
    c1: c_int,
    s2: *const u16,
    c2: c_int,
    ignore_case: BOOL,
) -> c_int {
    if s1.is_null() || s2.is_null() || c1 < -1 || c2 < -1 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let fold = |&unit: &u16| if ignore_case != 0 { map_case(unit, true) } else { unit };
    // SAFETY: the caller's promise.
    let (a, b) = unsafe { (sorted(s1, c1), sorted(s2, c2)) };
    a.iter().map(fold).cmp(b.iter().map(fold)) as c_int + CSTR_EQUAL
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CPINFO {
    pub MaxCharSize: u32,
    pub DefaultChar: [u8; 2],
    pub LeadByte: [u8; 12],
}

const NO_LEAD_BYTES: &[u8] = &[];
const LEAD_BYTES_932: &[u8] = &[0x81, 0x9f, 0xe0, 0xfc];
const LEAD_BYTES_DBCS: &[u8] = &[0x81, 0xfe];

fn code_page_info(code_page: u32) -> Option<(u32, &'static [u8])> {
    Some(match actual_code_page(code_page) {
        CP_UTF8 => (4, NO_LEAD_BYTES),
        CP_UTF7 => (5, NO_LEAD_BYTES),
        932 => (2, LEAD_BYTES_932),
        936 | 949 | 950 => (2, LEAD_BYTES_DBCS),
        437 | 737 | 775 | 850 | 852 | 855 | 857 | 858 | 860..=866 | 869 | 874 | 1250..=1258
        | 10000 | 20127 | 20866 | 21866 | 28591..=28599 | 28603 | 28605 => (1, NO_LEAD_BYTES),
        _ => return None,
    })
}

/// # Safety
/// `info` is null or writable.
pub(crate) unsafe extern "win64" fn GetCPInfo(code_page: u32, info: *mut CPINFO) -> BOOL {
    let Some((max, lead)) = code_page_info(code_page).filter(|_| !info.is_null()) else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    let mut lead_bytes = [0u8; 12];
    lead_bytes[..lead.len()].copy_from_slice(lead);
    // SAFETY: caller's writable `CPINFO`.
    unsafe {
        *info = CPINFO {
            MaxCharSize: max,
            DefaultChar: [b'?', 0],
            LeadByte: lead_bytes,
        };
    }
    1
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Locale {
    EnUs,
    Invariant,
}

/// The locale a name names: NULL (`LOCALE_NAME_USER_DEFAULT`), `LOCALE_NAME_SYSTEM_DEFAULT`
/// and `en-US` are en-US; "" is `LOCALE_NAME_INVARIANT`. Other names have no data here.
/// # Safety
/// `name` is null or NUL-terminated.
pub(crate) unsafe fn locale_by_name(name: *const u16) -> Option<Locale> {
    // SAFETY: NULL or a NUL-terminated name.
    let Some(name) = (unsafe { wide_to_string(name) }) else {
        return Some(Locale::EnUs);
    };
    let en_us = ["en-US", "!x-sys-default-locale"];
    if name.is_empty() {
        Some(Locale::Invariant)
    } else if en_us.iter().any(|n| name.eq_ignore_ascii_case(n)) {
        Some(Locale::EnUs)
    } else {
        None
    }
}

const LCMAP_LOWERCASE: u32 = 0x100;
const LCMAP_UPPERCASE: u32 = 0x200;
const LCMAP_SORTKEY: u32 = 0x400;
const LCMAP_BYTEREV: u32 = 0x800;
const LOCALE_USE_CP_ACP: u32 = 0x4000_0000;
const NORM_IGNORECASE: u32 = 0x1;
const NORM_IGNORENONSPACE: u32 = 0x2;
const LINGUISTIC_IGNORECASE: u32 = 0x10;
const LINGUISTIC_IGNOREDIACRITIC: u32 = 0x20;
const SORT_STRINGSORT: u32 = 0x1000;
const NORM_LINGUISTIC_CASING: u32 = 0x0800_0000;
/// What [`sort_key`] can do. Ignoring symbols, kana type and width, and digits as numbers are refused.
const COMPARE_FLAGS: u32 = NORM_IGNORECASE
    | NORM_IGNORENONSPACE
    | LINGUISTIC_IGNORECASE
    | LINGUISTIC_IGNOREDIACRITIC
    | SORT_STRINGSORT
    | NORM_LINGUISTIC_CASING;

fn single_char(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Windows' simple case mapping: one UTF-16 unit to one (a unit whose mapping is longer or
/// leaves the BMP, and a surrogate, stays as it is).
fn map_case(unit: u16, upper: bool) -> u16 {
    let Some(c) = char::from_u32(u32::from(unit)) else {
        return unit;
    };
    let mapped = if upper {
        single_char(c.to_uppercase())
    } else {
        single_char(c.to_lowercase())
    };
    mapped
        .and_then(|m| u16::try_from(u32::from(m)).ok())
        .unwrap_or(unit)
}

/// A sort key whose byte order is [`CompareStringEx`]'s order: letters first by their base letter
/// without case, then by accent, then small before capital; signs before digits before letters.
/// The sections are Windows' (`letters 01 accents 01 case 01 01 00`), the weights are the port's
/// own: Windows' tables are not here, so past Latin-1 letters sort by code point, and `-` and `'`
/// count as any other sign (Windows' `SORT_STRINGSORT`).
fn sort_key(units: &[u16], flags: u32) -> Vec<u8> {
    let mut key = Vec::with_capacity(units.len() * 6 + 5);
    let (mut accents, mut cases) = (Vec::new(), Vec::new());
    for &unit in units {
        let small = map_case(unit, false);
        let accented = decomposes_from_ascii(small);
        let base = if accented { ascii_base(small) } else { small };
        let kind = ctype1(base);
        let class = match kind {
            _ if kind & C1_ALPHA != 0 => 5,
            _ if kind & C1_DIGIT != 0 => 4,
            _ if kind & C1_CNTRL != 0 => 2,
            _ => 3,
        };
        // Bytes of 2 and more, so that a section's end sorts first.
        key.extend_from_slice(&[class, (base >> 14) as u8 + 2, ((base >> 7) & 0x7f) as u8 + 2, (base & 0x7f) as u8 + 2]);
        accents.push(if accented { small as u8 } else { 2 });
        cases.push(if small == unit { 2 } else { 0x12 });
    }
    if flags & (NORM_IGNORENONSPACE | LINGUISTIC_IGNOREDIACRITIC) != 0 {
        accents.clear();
    }
    if flags & (NORM_IGNORECASE | LINGUISTIC_IGNORECASE) != 0 {
        cases.clear();
    }
    for mut section in [accents, cases] {
        section.truncate(section.iter().rposition(|&w| w != 2).map_or(0, |at| at + 1));
        key.push(1);
        key.append(&mut section);
    }
    key.extend_from_slice(&[1, 1, 0]);
    key
}

/// # Safety
/// `locale` is null or NUL-terminated; `src` holds `src_len` units or is NUL-terminated; `dst` has
/// room for `dst_len` units (bytes for a sort key).
pub(crate) unsafe extern "win64" fn LCMapStringEx(
    locale: *const u16,
    flags: u32,
    src: *const u16,
    src_len: c_int,
    dst: *mut u16,
    dst_len: c_int,
    _ver: *const c_void,
    _reserved: *const c_void,
    _sort_handle: isize,
) -> c_int {
    let bad_dst = dst_len < 0 || (dst_len > 0 && dst.is_null());
    if src.is_null() || src_len == 0 || src_len < -1 || bad_dst {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: NULL or a NUL-terminated name.
    if unsafe { locale_by_name(locale) }.is_none() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let flags = flags & !LOCALE_USE_CP_ACP;
    if std::ptr::eq(src, dst) && flags & !(LCMAP_LOWERCASE | LCMAP_UPPERCASE) != 0 {
        return fail(ERROR_INVALID_FLAGS);
    }
    // SAFETY: the caller's promise.
    let units = unsafe { counted(src, src_len) };

    if flags & LCMAP_SORTKEY != 0 {
        if flags & !(LCMAP_SORTKEY | LCMAP_BYTEREV | COMPARE_FLAGS) != 0 {
            return fail(ERROR_INVALID_FLAGS);
        }
        // A NUL-terminated string's key stops at its NUL, as `CompareStringEx` does.
        let units = if src_len < 0 {
            &units[..units.len() - 1]
        } else {
            units
        };
        let mut key = sort_key(units, flags);
        if flags & LCMAP_BYTEREV != 0 {
            for pair in key.as_chunks_mut::<2>().0 {
                pair.swap(0, 1);
            }
        }
        // SAFETY: the caller's promise: for a key `dst_len` counts bytes.
        return unsafe { write_units(&key, dst.cast::<u8>(), dst_len) };
    }

    let case = flags & (LCMAP_LOWERCASE | LCMAP_UPPERCASE);
    let byterev = flags & LCMAP_BYTEREV != 0;
    let mapping = LCMAP_LOWERCASE | LCMAP_UPPERCASE | LCMAP_BYTEREV;
    let rest = flags & !mapping;
    // Title case (both) and the kana, width, Chinese and NORM_* mappings are not here.
    if rest != 0 || case == LCMAP_LOWERCASE | LCMAP_UPPERCASE || (case == 0 && !byterev) {
        return fail(ERROR_INVALID_FLAGS);
    }
    let mapped: Vec<u16> = units
        .iter()
        .map(|&u| {
            let u = match case {
                LCMAP_LOWERCASE => map_case(u, false),
                LCMAP_UPPERCASE => map_case(u, true),
                _ => u,
            };
            if byterev { u.swap_bytes() } else { u }
        })
        .collect();
    // SAFETY: the caller's promise.
    unsafe { write_units(&mapped, dst, dst_len) }
}

const LOCALE_RETURN_NUMBER: u32 = 0x2000_0000;

pub(crate) enum LocaleValue {
    Text(&'static str),
    Number(u32),
    LangId(u32),
}

const DAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const ABBREV_DAY_NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const SHORTEST_DAY_NAMES: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const ABBREV_MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub(crate) fn locale_value(locale: Locale, lctype: u32) -> Option<LocaleValue> {
    use LocaleValue::{LangId, Number, Text};
    let inv = locale == Locale::Invariant;
    let pick = |en_us, invariant| Text(if inv { invariant } else { en_us });
    let pick_number = |en_us: u32, invariant: u32| Number(if inv { invariant } else { en_us });
    Some(match lctype {
        0x0001 => LangId(if inv { 0x007f } else { LANG_EN_US }), // ILANGUAGE
        0x0009 => LangId(if inv { 0x007f } else { LANG_EN_US }), // IDEFAULTLANGUAGE
        0x000b => Number(437),                              // IDEFAULTCODEPAGE (OEM)
        0x1004 => Number(1252),                             // IDEFAULTANSICODEPAGE
        0x1011 => Number(10000),                            // IDEFAULTMACCODEPAGE
        0x000c => Text(","),                                // SLIST
        0x000d => pick_number(1, 0),                        // IMEASURE (1: U.S.)
        0x000e => Text("."),                                // SDECIMAL
        0x000f => Text(","),                                // STHOUSAND
        0x0010 => Text("3;0"),                              // SGROUPING
        0x0011 => Number(2),                                // IDIGITS
        0x0012 => Number(1),                                // ILZERO
        0x0013 => Text("0123456789"),                       // SNATIVEDIGITS
        0x0014 => pick("$", "\u{a4}"),                      // SCURRENCY
        0x0015 => pick("USD", "XDR"),                       // SINTLSYMBOL
        0x0016 => Text("."),                                // SMONDECIMALSEP
        0x0017 => Text(","),                                // SMONTHOUSANDSEP
        0x0018 => Text("3;0"),                              // SMONGROUPING
        0x0019 => Number(2),                                // ICURRDIGITS
        0x001d => Text("/"),                                // SDATE
        0x001e => Text(":"),                                // STIME
        0x001f => pick("M/d/yyyy", "MM/dd/yyyy"),           // SSHORTDATE
        0x0020 => pick("dddd, MMMM d, yyyy", "dddd, dd MMMM yyyy"), // SLONGDATE
        0x0021 => Number(0),                                // IDATE (M/D/Y)
        0x0022 => pick_number(0, 1),                        // ILDATE
        0x0023 => pick_number(0, 1),                        // ITIME (1: 24-hour)
        0x0028 => Text("AM"),                               // S1159
        0x0029 => Text("PM"),                               // S2359
        0x002a..=0x0030 => Text(DAY_NAMES[(lctype - 0x2a) as usize]), // SDAYNAME1 (Monday)..
        0x0031..=0x0037 => Text(ABBREV_DAY_NAMES[(lctype - 0x31) as usize]),
        0x0038..=0x0043 => Text(MONTH_NAMES[(lctype - 0x38) as usize]),
        0x0044..=0x004f => Text(ABBREV_MONTH_NAMES[(lctype - 0x44) as usize]),
        0x100e | 0x100f => Text(""), // SMONTHNAME13, SABBREVMONTHNAME13
        0x0050 => Text(""),          // SPOSITIVESIGN
        0x0051 => Text("-"),         // SNEGATIVESIGN
        0x0059 => pick("en", "iv"),  // SISO639LANGNAME
        0x005a => pick("US", "IV"),  // SISO3166CTRYNAME
        0x005c => pick("en-US", ""), // SNAME
        0x0060..=0x0066 => Text(SHORTEST_DAY_NAMES[(lctype - 0x60) as usize]),
        0x0067 => pick("eng", "ivl"), // SISO639LANGNAME2
        0x0068 => pick("USA", "ivc"), // SISO3166CTRYNAME2
        0x0072 => pick(
            "English (United States)",
            "Invariant Language (Invariant Country)",
        ),
        0x0079 => pick("h:mm tt", "HH:mm"), // SSHORTTIME
        0x1001 => pick("English", "Invariant Language"), // SENGLISHLANGUAGENAME
        0x1002 => pick("United States", "Invariant Country"), // SENGLISHCOUNTRYNAME
        0x1003 => pick("h:mm:ss tt", "HH:mm:ss"), // STIMEFORMAT
        0x1006 => pick("MMMM yyyy", "yyyy MMMM"), // SYEARMONTH
        0x1009 => Number(1),          // ICALENDARTYPE (Gregorian)
        0x100a => pick_number(1, 9),  // IPAPERSIZE (letter / A4)
        0x100c => Number(6),          // IFIRSTDAYOFWEEK (Sunday)
        0x100d => Number(0),          // IFIRSTWEEKOFYEAR
        0x1010 => Number(1),          // INEGNUMBER
        0x1014 => Number(1),          // IDIGITSUBSTITUTION
        _ => return None,
    })
}

/// # Safety
/// `name` is null or NUL-terminated; `buf` has room for `len` units.
pub(crate) unsafe extern "win64" fn GetLocaleInfoEx(
    name: *const u16,
    lctype: u32,
    buf: *mut u16,
    len: c_int,
) -> c_int {
    // SAFETY: NULL or a NUL-terminated name.
    let Some(locale) = (unsafe { locale_by_name(name) }) else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    if len < 0 || (len > 0 && buf.is_null()) {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // The high word holds flags (NOUSEROVERRIDE, USE_CP_ACP, RETURN_NUMBER, ...).
    let Some(value) = locale_value(locale, lctype & 0xffff) else {
        return fail(ERROR_INVALID_FLAGS);
    };
    let units = match (value, lctype & LOCALE_RETURN_NUMBER != 0) {
        (LocaleValue::Text(_), true) => return fail(ERROR_INVALID_FLAGS),
        (LocaleValue::Number(n) | LocaleValue::LangId(n), true) => vec![n as u16, (n >> 16) as u16],
        (LocaleValue::Text(s), false) => wide_nul(s),
        (LocaleValue::Number(n), false) => wide_nul(&n.to_string()),
        (LocaleValue::LangId(n), false) => wide_nul(&format!("{n:04x}")),
    };
    // SAFETY: `buf` has room for `len` units, or `len` is 0.
    unsafe { write_units(&units, buf, len) }
}

// GetStringTypeW: ASCII and Latin-1 as Windows' tables have them; past Latin-1 from Rust's
// char properties and the main punctuation and format blocks (unassigned code points read as
// defined, combining marks as letters where Unicode counts them alphabetic).

const CT_CTYPE1: u32 = 1;
const CT_CTYPE2: u32 = 2;
const CT_CTYPE3: u32 = 4;

const C1_UPPER: u16 = 0x1;
const C1_LOWER: u16 = 0x2;
const C1_DIGIT: u16 = 0x4;
const C1_SPACE: u16 = 0x8;
const C1_PUNCT: u16 = 0x10;
const C1_CNTRL: u16 = 0x20;
const C1_BLANK: u16 = 0x40;
const C1_XDIGIT: u16 = 0x80;
const C1_ALPHA: u16 = 0x100;
const C1_DEFINED: u16 = 0x200;

const C2_LEFTTORIGHT: u16 = 1;
const C2_RIGHTTOLEFT: u16 = 2;
const C2_EUROPENUMBER: u16 = 3;
const C2_EUROPESEPARATOR: u16 = 4;
const C2_EUROPETERMINATOR: u16 = 5;
const C2_ARABICNUMBER: u16 = 6;
const C2_COMMONSEPARATOR: u16 = 7;
const C2_BLOCKSEPARATOR: u16 = 8;
const C2_SEGMENTSEPARATOR: u16 = 9;
const C2_WHITESPACE: u16 = 10;
const C2_OTHERNEUTRAL: u16 = 11;

const C3_NONSPACING: u16 = 0x1;
const C3_DIACRITIC: u16 = 0x2;
const C3_SYMBOL: u16 = 0x8;
const C3_KATAKANA: u16 = 0x10;
const C3_HIRAGANA: u16 = 0x20;
const C3_HALFWIDTH: u16 = 0x40;
const C3_FULLWIDTH: u16 = 0x80;
const C3_IDEOGRAPH: u16 = 0x100;
const C3_LEXICAL: u16 = 0x400;
const C3_HIGHSURROGATE: u16 = 0x800;
const C3_LOWSURROGATE: u16 = 0x1000;
const C3_ALPHA: u16 = 0x8000;

fn is_format(u: u16) -> bool {
    matches!(
        u,
        0xad | 0x600..=0x605
            | 0x61c
            | 0x6dd
            | 0x70f
            | 0x8e2
            | 0x180e
            | 0x200b..=0x200f
            | 0x202a..=0x202e
            | 0x2060..=0x2064
            | 0x2066..=0x206f
            | 0xfeff
            | 0xfff9..=0xfffb
    )
}

fn is_punctuation(u: u16) -> bool {
    matches!(
        u,
        0x37e | 0x387 | 0x55a..=0x55f | 0x589 | 0x58a | 0x5be | 0x5c0 | 0x5c3 | 0x5c6
            | 0x5f3 | 0x5f4 | 0x609 | 0x60a | 0x60c | 0x60d | 0x61b | 0x61d..=0x61f
            | 0x66a..=0x66d | 0x6d4 | 0x700..=0x70d | 0x964 | 0x965 | 0x970 | 0xe4f
            | 0xe5a | 0xe5b | 0x2010..=0x2027 | 0x2030..=0x2043 | 0x2045..=0x2051
            | 0x2053..=0x205e | 0x207d | 0x207e | 0x208d | 0x208e | 0x2308..=0x230b
            | 0x2329 | 0x232a | 0x2768..=0x2775 | 0x27c5 | 0x27c6 | 0x27e6..=0x27ef
            | 0x2983..=0x2998 | 0x29d8..=0x29db | 0x29fc | 0x29fd | 0x2e00..=0x2e2e
            | 0x2e30..=0x2e4f | 0x3001..=0x3003 | 0x3008..=0x3011 | 0x3014..=0x301f
            | 0x3030 | 0x303d | 0x30a0 | 0x30fb | 0xfe10..=0xfe19 | 0xfe30..=0xfe52
            | 0xfe54..=0xfe61 | 0xfe63 | 0xfe68 | 0xfe6a | 0xfe6b | 0xff01..=0xff03
            | 0xff05..=0xff0a | 0xff0c..=0xff0f | 0xff1a | 0xff1b | 0xff1f | 0xff20
            | 0xff3b..=0xff3d | 0xff3f | 0xff5b | 0xff5d | 0xff5f..=0xff65
    )
}

fn is_noncharacter(u: u16) -> bool {
    matches!(u, 0xfdd0..=0xfdef | 0xfffe | 0xffff)
}

/// Latin-1 letters whose canonical decomposition starts with an ASCII letter: Windows gives
/// them that letter's types too (so `é` is a hex digit, as `e` is).
fn decomposes_from_ascii(u: u16) -> bool {
    matches!(
        u,
        0xc0..=0xc5 | 0xc7..=0xcf | 0xd1..=0xd6 | 0xd9..=0xdd | 0xe0..=0xe5 | 0xe7..=0xef
            | 0xf1..=0xf6 | 0xf9..=0xfd | 0xff
    )
}

fn ascii_base(u: u16) -> u16 {
    let lower = u >= 0xe0;
    let base = match u | 0x20 {
        0xe0..=0xe5 => b'a',
        0xe7 => b'c',
        0xe8..=0xeb => b'e',
        0xec..=0xef => b'i',
        0xf1 => b'n',
        0xf2..=0xf6 => b'o',
        0xf9..=0xfc => b'u',
        _ => b'y',
    };
    u16::from(if lower { base } else { base.to_ascii_uppercase() })
}

fn ctype1(u: u16) -> u16 {
    const D: u16 = C1_DEFINED;
    match u {
        0x09 => D | C1_CNTRL | C1_SPACE | C1_BLANK,
        0x0a..=0x0d | 0x85 => D | C1_CNTRL | C1_SPACE,
        0x00..=0x1f | 0x7f..=0x9f => D | C1_CNTRL,
        0x20 | 0xa0 | 0x3000 => D | C1_SPACE | C1_BLANK,
        0x30..=0x39 => D | C1_DIGIT | C1_XDIGIT,
        0x41..=0x46 => D | C1_ALPHA | C1_UPPER | C1_XDIGIT,
        0x47..=0x5a | 0xc6 | 0xd0 | 0xd8 | 0xde => D | C1_ALPHA | C1_UPPER,
        0x61..=0x66 => D | C1_ALPHA | C1_LOWER | C1_XDIGIT,
        0x67..=0x7a | 0xdf | 0xe6 | 0xf0 | 0xf8 | 0xfe => D | C1_ALPHA | C1_LOWER,
        0x21..=0x7e => D | C1_PUNCT,
        // Latin-1 signs are all punctuation to Windows, some more as well.
        0xaa | 0xb5 | 0xba => D | C1_PUNCT | C1_ALPHA | C1_LOWER,
        0xad => D | C1_PUNCT | C1_CNTRL,
        0xb2 | 0xb3 | 0xb9 => D | C1_PUNCT | C1_DIGIT,
        0xa1..=0xbf | 0xd7 | 0xf7 => D | C1_PUNCT,
        _ if decomposes_from_ascii(u) => ctype1(ascii_base(u)),
        0xd800..=0xdfff => D,
        0x2028 | 0x2029 => D | C1_SPACE,
        0xfeff => D | C1_CNTRL | C1_BLANK,
        0xff10..=0xff19 => D | C1_DIGIT | C1_XDIGIT,
        0xff21..=0xff26 => D | C1_ALPHA | C1_UPPER | C1_XDIGIT,
        0xff41..=0xff46 => D | C1_ALPHA | C1_LOWER | C1_XDIGIT,
        _ if is_noncharacter(u) => 0,
        _ if is_format(u) => D | C1_CNTRL,
        _ if is_punctuation(u) => D | C1_PUNCT,
        _ => {
            let Some(c) = char::from_u32(u32::from(u)) else {
                return 0;
            };
            if c.is_whitespace() {
                D | C1_SPACE | C1_BLANK
            } else if c.is_alphabetic() {
                let (upper, lower) = (c.is_uppercase(), c.is_lowercase());
                // Titlecase letters (`ǅ`) are both.
                let title = !upper
                    && !lower
                    && single_char(c.to_uppercase()) != Some(c)
                    && single_char(c.to_lowercase()) != Some(c);
                let mut t = D | C1_ALPHA;
                if upper || title {
                    t |= C1_UPPER;
                }
                if lower || title {
                    t |= C1_LOWER;
                }
                t
            } else if c.is_numeric() {
                D | C1_DIGIT
            } else {
                D
            }
        }
    }
}

fn ctype2(u: u16) -> u16 {
    match u {
        0x09 | 0x0b | 0x1f => C2_SEGMENTSEPARATOR,
        0x0a | 0x0d | 0x1c..=0x1e | 0x85 | 0x2029 => C2_BLOCKSEPARATOR,
        0x0c | 0x20 | 0x2028 => C2_WHITESPACE,
        0x00..=0x1f | 0x7f..=0x9f | 0xad => 0,
        0x23..=0x25 | 0xa2..=0xa5 | 0xb0 | 0xb1 => C2_EUROPETERMINATOR,
        0x2b | 0x2d => C2_EUROPESEPARATOR,
        0x2c | 0x2e | 0x2f | 0x3a | 0xa0 => C2_COMMONSEPARATOR,
        0x30..=0x39 | 0xb2 | 0xb3 | 0xb9 => C2_EUROPENUMBER,
        0x41..=0x5a | 0x61..=0x7a | 0xaa | 0xb5 | 0xba => C2_LEFTTORIGHT,
        0xc0..=0xd6 | 0xd8..=0xf6 | 0xf8..=0xff => C2_LEFTTORIGHT,
        0x21..=0xbf | 0xd7 | 0xf7 => C2_OTHERNEUTRAL,
        0xd800..=0xdfff | 0x200e => C2_LEFTTORIGHT,
        0x200f => C2_RIGHTTOLEFT,
        0x0660..=0x0669 | 0x066b | 0x066c | 0x0600..=0x0605 => C2_ARABICNUMBER,
        0x06f0..=0x06f9 | 0x2070 | 0x2074..=0x2079 | 0x2080..=0x2089 | 0xff10..=0xff19 => {
            C2_EUROPENUMBER
        }
        0x202a..=0x202e | 0x2066..=0x2069 => C2_OTHERNEUTRAL,
        _ if is_noncharacter(u) || is_format(u) => 0,
        _ => {
            let Some(c) = char::from_u32(u32::from(u)) else {
                return 0;
            };
            let rtl = matches!(u, 0x0590..=0x08ff | 0xfb1d..=0xfdff | 0xfe70..=0xfefe);
            if c.is_whitespace() {
                C2_WHITESPACE
            } else if c.is_alphanumeric() {
                if rtl { C2_RIGHTTOLEFT } else { C2_LEFTTORIGHT }
            } else {
                C2_OTHERNEUTRAL
            }
        }
    }
}

fn ctype3(u: u16) -> u16 {
    const SH: u16 = C3_SYMBOL | C3_HALFWIDTH;
    const LEX: u16 = C3_LEXICAL | C3_HALFWIDTH;
    match u {
        0x09..=0x0d => C3_SYMBOL,
        0x00..=0x1f | 0x7f..=0x9f => 0,
        0x30..=0x39 => C3_HALFWIDTH,
        0x41..=0x5a | 0x61..=0x7a => C3_ALPHA | C3_HALFWIDTH,
        // ASCII signs: symbols, but `'` and `-` are only lexical.
        0x27 | 0x2d => LEX,
        0x22 | 0x24 | 0x2f | 0x3d | 0x40 | 0x5c | 0x5f | 0x7e => SH | LEX,
        0x5e | 0x60 => SH | LEX | C3_DIACRITIC,
        0x20..=0x7e => SH,
        0xa2 | 0xa3 | 0xa5 | 0xa6 | 0xac => SH,
        0xa8 | 0xb4 | 0xb8 => C3_SYMBOL | C3_LEXICAL | C3_DIACRITIC,
        0xaf => SH | C3_LEXICAL | C3_DIACRITIC,
        0xad => C3_SYMBOL | C3_LEXICAL,
        0xb7 => C3_SYMBOL | C3_DIACRITIC,
        0xaa | 0xba => C3_ALPHA | C3_LEXICAL,
        0xb5 | 0xc6 | 0xd0 | 0xde | 0xdf | 0xe6 | 0xf0 | 0xfe => C3_ALPHA,
        0xd8 | 0xf8 => C3_ALPHA | C3_NONSPACING | C3_DIACRITIC,
        0xb2 | 0xb3 | 0xb9 | 0xbc..=0xbe => 0,
        0xa0..=0xbf | 0xd7 | 0xf7 => C3_SYMBOL,
        _ if decomposes_from_ascii(u) => C3_ALPHA | C3_HALFWIDTH | C3_NONSPACING,
        0xd800..=0xdbff => C3_HIGHSURROGATE,
        0xdc00..=0xdfff => C3_LOWSURROGATE,
        0x0300..=0x036f => C3_NONSPACING | C3_DIACRITIC,
        0x3041..=0x3096 | 0x309d..=0x309f => C3_HIRAGANA | C3_ALPHA,
        0x30a1..=0x30fa | 0x30fd..=0x30ff => C3_KATAKANA | C3_ALPHA,
        0xff66..=0xff9d => C3_KATAKANA | C3_HALFWIDTH | C3_ALPHA,
        0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff => C3_IDEOGRAPH | C3_ALPHA,
        0xff01..=0xff5e => {
            let alpha = char::from_u32(u32::from(u)).is_some_and(char::is_alphabetic);
            C3_FULLWIDTH | if alpha { C3_ALPHA } else { 0 }
        }
        _ => {
            let alpha = char::from_u32(u32::from(u)).is_some_and(char::is_alphabetic);
            if alpha && !is_noncharacter(u) { C3_ALPHA } else { 0 }
        }
    }
}

/// # Safety
/// `src` holds `count` units or is NUL-terminated; `types` has room for as many.
pub(crate) unsafe extern "win64" fn GetStringTypeW(
    info_type: u32,
    src: *const u16,
    count: c_int,
    types: *mut u16,
) -> BOOL {
    let classify: fn(u16) -> u16 = match info_type {
        CT_CTYPE1 => ctype1,
        CT_CTYPE2 => ctype2,
        CT_CTYPE3 => ctype3,
        _ => {
            return fail(ERROR_INVALID_PARAMETER);
        }
    };
    if src.is_null() || types.is_null() || count < -1 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: `src` holds `count` units or is NUL-terminated (its NUL typed too); `types`
    // holds as many.
    unsafe {
        let len = if count == -1 {
            text_len(src) + 1
        } else {
            count as usize
        };
        for i in 0..len {
            *types.add(i) = classify(*src.add(i));
        }
    }
    1
}

/// # Safety
/// `buf` is null or has room for `cap` units.
unsafe extern "win64" fn GetUserDefaultLocaleName(buf: *mut u16, cap: c_int) -> c_int {
    // SAFETY: the caller's promise.
    unsafe { write_units(&EN_US, buf, cap) }
}

/// # Safety
/// `buf` is null or has room for `cap` units.
unsafe extern "win64" fn GetUserDefaultGeoName(buf: *mut u16, cap: c_int) -> c_int {
    // SAFETY: the caller's promise.
    unsafe { write_units(&wide_nul("US"), buf, cap) }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn LocaleNameToLCID(name: *const u16, _flags: u32) -> u32 {
    // SAFETY: the caller's promise.
    match unsafe { locale_by_name(name) } {
        Some(Locale::EnUs) => LANG_EN_US,
        Some(Locale::Invariant) => 0x7f,
        None => crate::fail(ERROR_INVALID_PARAMETER, 0),
    }
}

/// # Safety
/// `buf` is null or has room for `cap` units.
unsafe extern "win64" fn LCIDToLocaleName(lcid: u32, buf: *mut u16, cap: c_int, _flags: u32) -> c_int {
    match lcid {
        // SAFETY: the caller's promise.
        LANG_EN_US => unsafe { write_units(&EN_US, buf, cap) },
        // SAFETY: as above.
        0x7f => unsafe { write_units(&[0u16], buf, cap) },
        _ => fail(ERROR_INVALID_PARAMETER),
    }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        MultiByteToWideChar, WideCharToMultiByte, CompareStringEx, lstrcmpW, GetCPInfo, LCMapStringEx,
        GetLocaleInfoEx, GetStringTypeW, GetUserDefaultLocaleName, GetUserDefaultGeoName,
        LocaleNameToLCID, LCIDToLocaleName, lstrcmpiA, CompareStringOrdinal,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use yeet_loader::thread::last_error;

    fn to_wide(page: u32, flags: u32, text: &[u8]) -> Result<Vec<u16>, u32> {
        let (src, len) = (text.as_ptr().cast(), text.len() as c_int);
        // SAFETY: `src` holds `len` bytes; the buffer has room for what the first call counted.
        unsafe {
            let count = MultiByteToWideChar(page, flags, src, len, null_mut(), 0);
            if count == 0 {
                return Err(last_error());
            }
            let mut out = vec![0; count as usize];
            assert_eq!(MultiByteToWideChar(page, flags, src, len, out.as_mut_ptr(), count), count);
            Ok(out)
        }
    }

    fn to_bytes(page: u32, flags: u32, text: &[u16], used: *mut BOOL) -> Result<Vec<u8>, u32> {
        let (src, len) = (text.as_ptr(), text.len() as c_int);
        let mut out = vec![0u8; text.len() * 3];
        // SAFETY: `src` holds `len` units; `out` has the room given; `used` is null or a live local.
        let n = unsafe {
            WideCharToMultiByte(page, flags, src, len, out.as_mut_ptr().cast(), out.len() as c_int, null(), used)
        };
        if n == 0 {
            return Err(last_error());
        }
        out.truncate(n as usize);
        Ok(out)
    }

    fn w(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn code_pages_convert_or_refuse() {
        assert_eq!(to_wide(CP_UTF8, 0, "aé€𝄞".as_bytes()), Ok(w("aé€𝄞")));
        assert_eq!(to_wide(CP_ACP, 1, "é".as_bytes()), Ok(w("é")));
        assert_eq!(to_wide(CP_UTF8, 0, b"a\xffb"), Ok(w("a\u{fffd}b")));
        assert_eq!(to_wide(CP_UTF8, 8, b"a\xffb"), Err(ERROR_NO_UNICODE_TRANSLATION));
        assert_eq!(to_wide(CP_UTF8, 1, b"a"), Err(ERROR_INVALID_FLAGS));
        assert_eq!(to_wide(1252, 0, b"\x80\xe9"), Ok(w("€é")));
        assert_eq!(to_wide(28591, 0, b"\x80\xe9"), Ok(vec![0x80, 0xe9]));
        assert_eq!(to_wide(932, 0, b"a"), Err(ERROR_INVALID_PARAMETER));

        let mut used = 7;
        assert_eq!(to_bytes(CP_UTF8, 0, &w("é€𝄞"), null_mut()), Ok("é€𝄞".into()));
        assert_eq!(to_bytes(CP_UTF8, 0, &w("a"), &mut used), Err(ERROR_INVALID_PARAMETER));
        assert_eq!(to_bytes(CP_UTF8, 0x80, &[0xd800], null_mut()), Err(ERROR_NO_UNICODE_TRANSLATION));
        assert_eq!((to_bytes(1252, 0, &w("€é"), &mut used), used), (Ok(b"\x80\xe9".into()), 0));
        assert_eq!((to_bytes(1252, 0, &w("日x"), &mut used), used), (Ok(b"?x".into()), 1));

        let mut small = [0u16; 2];
        // SAFETY: a NUL-terminated string, and the room given.
        unsafe {
            assert_eq!(MultiByteToWideChar(CP_UTF8, 0, c"abc".as_ptr(), -1, small.as_mut_ptr(), 2), 0);
            assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
            assert_eq!(MultiByteToWideChar(CP_UTF8, 0, c"abc".as_ptr(), -1, null_mut(), 0), 4);
        }
        let mut info = CPINFO::default();
        // SAFETY: `info` is a live local.
        unsafe {
            assert_eq!((GetCPInfo(CP_ACP, &mut info), info.MaxCharSize), (1, 4));
            assert_eq!((GetCPInfo(932, &mut info), info.MaxCharSize, info.LeadByte[0]), (1, 2, 0x81));
            assert_eq!(GetCPInfo(12345, &mut info), 0);
        }
    }

    fn compare(a: &str, b: &str, flags: u32) -> c_int {
        let (a, b) = (w(a), w(b));
        // SAFETY: both hold the units given.
        unsafe {
            CompareStringEx(null(), flags, a.as_ptr(), a.len() as c_int, b.as_ptr(), b.len() as c_int, null(), null(), 0)
        }
    }

    #[test]
    fn strings_sort_by_letter_then_accent_then_case_as_their_keys_do() {
        let ordered = ["", "-", "1", "2", "a", "A", "á", "ab", "b", "B", "résumé", "resumes", "z", "日"];
        let key = |text: &str| {
            let (text, mut out) = (w(text), [0u8; 128]);
            // SAFETY: the units and the room given; "" has no key.
            let n = unsafe {
                LCMapStringEx(null(), LCMAP_SORTKEY, text.as_ptr(), text.len() as c_int, out.as_mut_ptr().cast(), 128, null(), null(), 0)
            };
            out[..n as usize].to_vec()
        };
        for pair in ordered.windows(2) {
            assert_eq!(compare(pair[0], pair[1], 0), CSTR_LESS_THAN, "{pair:?}");
            assert_eq!(compare(pair[1], pair[0], 0), CSTR_GREATER_THAN, "{pair:?}");
            assert!(key(pair[0]) < key(pair[1]), "{pair:?}");
        }
        assert_eq!(compare("Straße", "sTRAßE", NORM_IGNORECASE), CSTR_EQUAL);
        assert_eq!(compare("résumé", "resume", NORM_IGNORENONSPACE), CSTR_EQUAL);
        assert_eq!(compare("a", "b", 4), 0);
        assert_eq!(last_error(), ERROR_INVALID_FLAGS);
        // SAFETY: NUL-terminated or null.
        unsafe {
            assert_eq!(lstrcmpW([97, 0].as_ptr(), [66, 0].as_ptr()), -1);
            assert_eq!(lstrcmpW([97, 0].as_ptr(), [97, 0].as_ptr()), 0);
            assert_eq!(lstrcmpW([97, 0].as_ptr(), null()), 1);
        }
    }

    #[test]
    fn ordinal_and_ansi_comparisons() {
        let ordinal = |a: &str, b: &str, fold| {
            // SAFETY: NUL-terminated.
            unsafe { CompareStringOrdinal(w(a).as_ptr(), -1, w(b).as_ptr(), -1, fold) }
        };
        assert_eq!((ordinal("a", "B", 0), ordinal("a", "B", 1), ordinal("PATH", "path", 1)), (3, 1, 2));
        // SAFETY: as above.
        unsafe {
            assert_eq!(lstrcmpiA(c"Fast".as_ptr().cast(), c"fAST".as_ptr().cast()), 0);
            assert_eq!(lstrcmpiA(null(), c"a".as_ptr().cast()), -1);
        }
    }

    #[test]
    fn the_locale_is_en_us_and_others_are_refused() {
        let info = |name: *const u16, kind: u32| {
            let mut out = [0u16; 80];
            // SAFETY: null or NUL-terminated, and the room given.
            let n = unsafe { GetLocaleInfoEx(name, kind, out.as_mut_ptr(), 80) };
            (n > 0).then(|| String::from_utf16(&out[..n as usize - 1]).unwrap())
        };
        let (german, invariant) = (wide_nul("de-DE"), wide_nul(""));
        assert_eq!(info(null(), 0x5c).as_deref(), Some("en-US"));
        assert_eq!(info(invariant.as_ptr(), 0x1f).as_deref(), Some("MM/dd/yyyy"));
        assert_eq!(info(german.as_ptr(), 0x0e), None);
        // SAFETY: null or NUL-terminated.
        unsafe {
            assert_eq!(LocaleNameToLCID(wide_nul("EN-us").as_ptr(), 0), 0x409);
            assert_eq!(LocaleNameToLCID(invariant.as_ptr(), 0), 0x7f);
            assert_eq!(LocaleNameToLCID(german.as_ptr(), 0), 0);
        }
        let (text, mut upper) = (w("straße é"), [0u16; 8]);
        // SAFETY: the units and the room given.
        let n = unsafe {
            LCMapStringEx(null(), LCMAP_UPPERCASE, text.as_ptr(), 8, upper.as_mut_ptr(), 8, null(), null(), 0)
        };
        assert_eq!((n, String::from_utf16(&upper).unwrap().as_str()), (8, "STRAßE É"));
        let mut types = [0u16; 3];
        // SAFETY: three units, and room for three types.
        assert_eq!(unsafe { GetStringTypeW(CT_CTYPE1, w("a1 ").as_ptr(), 3, types.as_mut_ptr()) }, 1);
        assert_eq!(types, [0x382, 0x284, 0x248]);
    }
}
