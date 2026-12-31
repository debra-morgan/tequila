//! The locale, which is "C" always: the title never sets another (notes/crt.md), and asking for one
//! by name fails as it does for a name Windows doesn't know. With it, what a character is.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_uint};
use std::ptr::null;

use crate::error::refuse;
use crate::stdio::RecursiveLock;

const LC_MAX: c_int = 5;

/// # Safety
/// `locale` is null or NUL-terminated.
unsafe extern "win64" fn setlocale(category: c_int, locale: *const c_char) -> *const c_char {
    if !(0..=LC_MAX).contains(&category) {
        return refuse(libc::EINVAL, null());
    }
    if locale.is_null() {
        return c"C".as_ptr();
    }
    // SAFETY: the caller's promise. "" is the user's own locale, which is "C" here.
    match unsafe { CStr::from_ptr(locale) }.to_bytes() {
        b"" | b"C" => c"C".as_ptr(),
        _ => null(),
    }
}

/// No names: "C" in all six categories.
extern "win64" fn ___lc_locale_name_func() -> *const usize {
    static NAMES: [usize; 6] = [0; 6];
    NAMES.as_ptr()
}

/// `CP_ACP`, which "C" has.
extern "win64" fn ___lc_codepage_func() -> c_uint {
    0
}

extern "win64" fn ___mb_cur_max_func() -> c_int {
    1
}

static LOCALES: RecursiveLock = RecursiveLock::new();

extern "win64" fn _lock_locales() {
    LOCALES.lock();
}

extern "win64" fn _unlock_locales() {
    LOCALES.unlock();
}

const _ENABLE_PER_THREAD_LOCALE: c_int = 1;
const _DISABLE_PER_THREAD_LOCALE: c_int = 2;

/// Kept to be answered; there is only one locale.
extern "win64" fn _configthreadlocale(flag: c_int) -> c_int {
    thread_local!(static OWN: Cell<c_int> = const { Cell::new(_DISABLE_PER_THREAD_LOCALE) });
    let old = OWN.get();
    match flag {
        0 | -1 => {}
        _ENABLE_PER_THREAD_LOCALE | _DISABLE_PER_THREAD_LOCALE => OWN.set(flag),
        _ => return refuse(libc::EINVAL, -1),
    }
    old
}

#[repr(C)]
struct Lconv {
    decimal_point: *const c_char,
    thousands_sep: *const c_char,
    grouping: *const c_char,
    int_curr_symbol: *const c_char,
    currency_symbol: *const c_char,
    mon_decimal_point: *const c_char,
    mon_thousands_sep: *const c_char,
    mon_grouping: *const c_char,
    positive_sign: *const c_char,
    negative_sign: *const c_char,
    int_frac_digits: c_char,
    frac_digits: c_char,
    p_cs_precedes: c_char,
    p_sep_by_space: c_char,
    n_cs_precedes: c_char,
    n_sep_by_space: c_char,
    p_sign_posn: c_char,
    n_sign_posn: c_char,
    w_decimal_point: *const u16,
    w_thousands_sep: *const u16,
    w_int_curr_symbol: *const u16,
    w_currency_symbol: *const u16,
    w_mon_decimal_point: *const u16,
    w_mon_thousands_sep: *const u16,
    w_positive_sign: *const u16,
    w_negative_sign: *const u16,
}

struct Sync<T>(T);
// SAFETY: points only at static, never written data.
unsafe impl<T> std::marker::Sync for Sync<T> {}

static W_DOT: [u16; 2] = [b'.' as u16, 0];
static W_EMPTY: [u16; 1] = [0];

static C_LCONV: Sync<Lconv> = Sync(Lconv {
    decimal_point: c".".as_ptr(),
    thousands_sep: c"".as_ptr(),
    grouping: c"".as_ptr(),
    int_curr_symbol: c"".as_ptr(),
    currency_symbol: c"".as_ptr(),
    mon_decimal_point: c"".as_ptr(),
    mon_thousands_sep: c"".as_ptr(),
    mon_grouping: c"".as_ptr(),
    positive_sign: c"".as_ptr(),
    negative_sign: c"".as_ptr(),
    int_frac_digits: 127,
    frac_digits: 127,
    p_cs_precedes: 127,
    p_sep_by_space: 127,
    n_cs_precedes: 127,
    n_sep_by_space: 127,
    p_sign_posn: 127,
    n_sign_posn: 127,
    w_decimal_point: W_DOT.as_ptr(),
    w_thousands_sep: W_EMPTY.as_ptr(),
    w_int_curr_symbol: W_EMPTY.as_ptr(),
    w_currency_symbol: W_EMPTY.as_ptr(),
    w_mon_decimal_point: W_EMPTY.as_ptr(),
    w_mon_thousands_sep: W_EMPTY.as_ptr(),
    w_positive_sign: W_EMPTY.as_ptr(),
    w_negative_sign: W_EMPTY.as_ptr(),
});

extern "win64" fn localeconv() -> *const Lconv {
    &C_LCONV.0
}

const UPPER: u16 = 0x1;
const LOWER: u16 = 0x2;
const DIGIT: u16 = 0x4;
const SPACE: u16 = 0x8;
const PUNCT: u16 = 0x10;
const CONTROL: u16 = 0x20;
const BLANK: u16 = 0x40;
const HEX: u16 = 0x80;
const ALPHA: u16 = 0x100;

const fn ctype(c: u8) -> u16 {
    let mut f = 0;
    if c.is_ascii_uppercase() {
        f |= UPPER | ALPHA;
    }
    if c.is_ascii_lowercase() {
        f |= LOWER | ALPHA;
    }
    if c.is_ascii_digit() {
        f |= DIGIT;
    }
    if c.is_ascii_hexdigit() {
        f |= HEX;
    }
    if matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        f |= SPACE;
    }
    if c == b' ' {
        f |= BLANK;
    }
    if c.is_ascii_punctuation() {
        f |= PUNCT;
    }
    if c < 0x20 || c == 0x7f {
        f |= CONTROL;
    }
    f
}

/// The "C" locale's `_pctype` table: index -1 (EOF) to 255; past 0x7F nothing is classed.
static PCTYPE: [u16; 257] = {
    let mut t = [0u16; 257];
    let mut c = 0;
    while c < 128 {
        t[c + 1] = ctype(c as u8);
        c += 1;
    }
    t
};

extern "win64" fn __pctype_func() -> *const u16 {
    PCTYPE[1..].as_ptr()
}

extern "win64" fn isupper(c: c_int) -> c_int {
    let entry = usize::try_from(c + 1).ok().and_then(|at| PCTYPE.get(at));
    c_int::from(entry.is_some_and(|class| class & UPPER != 0))
}

// The wide classes are Unicode's in every locale.

fn wide(c: u16) -> char {
    char::from_u32(c.into()).unwrap_or('\0')
}

extern "win64" fn iswalnum(c: u16) -> c_int {
    c_int::from(wide(c).is_alphanumeric())
}

extern "win64" fn iswdigit(c: u16) -> c_int {
    c_int::from(wide(c).is_ascii_digit())
}

extern "win64" fn iswspace(c: u16) -> c_int {
    c_int::from(wide(c).is_whitespace())
}

extern "win64" fn iswxdigit(c: u16) -> c_int {
    c_int::from(wide(c).is_ascii_hexdigit())
}

/// A byte is its own wide character in "C".
extern "win64" fn btowc(c: c_int) -> u16 {
    u8::try_from(c).map_or(u16::MAX, u16::from)
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        setlocale, localeconv, _lock_locales, _unlock_locales, _configthreadlocale, __pctype_func,
        ___lc_locale_name_func, ___lc_codepage_func, ___mb_cur_max_func,
        isupper, iswalnum, iswdigit, iswspace, iswxdigit, btowc;
        "___lc_collate_cp_func" => ___lc_codepage_func,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_c_locale() {
        // SAFETY: NUL-terminated names.
        unsafe {
            assert_eq!(CStr::from_ptr(setlocale(0, null())), c"C");
            assert_eq!(CStr::from_ptr(setlocale(0, c"".as_ptr())), c"C");
            assert!(setlocale(0, c"de-DE".as_ptr()).is_null());
        }
    }

    #[test]
    fn classes_of_the_c_locale() {
        // SAFETY: the table goes from -1 to 255.
        let class = |c: i32| unsafe { *__pctype_func().offset(c as isize) };
        // As Windows' own table has them; a tab is no BLANK, which `isprint` counts.
        for (c, expected) in [(-1, 0), (0, 0x20), (9, 0x28), (32, 0x48), (48, 0x84), (65, 0x181), (90, 0x101), (97, 0x182), (126, 0x10), (0xE4, 0)] {
            assert_eq!(class(c), expected, "{c:#x}");
        }
        assert_eq!((isupper(65), isupper(97), isupper(-1), isupper(300)), (1, 0, 0, 0));
        assert_eq!(btowc(-1), 0xFFFF);
    }
}
