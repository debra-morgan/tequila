//! Text to numbers and back (Wine's dlls/msvcrt/string.c). Numbers are read as Wine reads them; the
//! decimal ones are rounded by Rust, both correctly.

use std::ffi::c_int;

use super::string::is_space;
use super::{EILSEQ, EINVAL, ERANGE, in_use, invalid_parameter, set_errno};

/// Characters one at a time, with a way back. `None` at the end.
pub trait Source {
    fn get(&mut self) -> Option<u16>;
    fn unget(&mut self);
}

/// More digits than can decide how a double rounds; what follows only counts as "not zero".
const DIGITS: usize = 800;

struct Decimal {
    text: [u8; DIGITS + 32],
    len: usize,
    more: bool,
    /// The point, counted from the first digit.
    point: i32,
}

impl Decimal {
    fn push(&mut self, digit: u16) {
        if self.len < DIGITS {
            self.text[self.len] = digit as u8;
            self.len += 1;
        } else {
            self.more |= digit != u16::from(b'0');
        }
    }

    fn value(mut self) -> f64 {
        use std::io::Write;
        if self.more {
            self.text[self.len] = b'1';
            self.len += 1;
        }
        let exponent = i64::from(self.point) - self.len as i64;
        let mut tail = &mut self.text[self.len..];
        let room = tail.len();
        let written = write!(tail, "e{exponent}").map(|()| room - tail.len());
        let text = &self.text[..self.len + written.unwrap_or(0)];
        std::str::from_utf8(text).ok().and_then(|text| text.parse().ok()).unwrap_or(0.0)
    }
}

/// A number read: its value, and whether it was out of a double's range.
#[derive(Clone, Copy)]
pub struct Number {
    pub value: f64,
    pub out_of_range: bool,
}

/// Not by comparing: a subnormal is no zero, also on a thread that takes them for one (and LLVM
/// would make a comparison of the bits).
fn is_zero(value: f64) -> bool {
    std::hint::black_box(value.to_bits()) == 0
}

const NOTHING: Number = Number { value: 0.0, out_of_range: false };

fn is(c: Option<u16>, small: u8) -> bool {
    c.is_some_and(|c| c == u16::from(small) || c == u16::from(small.to_ascii_uppercase()))
}

fn digit(c: Option<u16>) -> Option<u16> {
    c.filter(|c| (u16::from(b'0')..=u16::from(b'9')).contains(c))
}

/// `fpnum_parse`.
pub fn read_number(from: &mut impl Source) -> Number {
    let mut c = from.get();
    let mut signed = false;
    let negative = c == Some(u16::from(b'-'));
    if negative || c == Some(u16::from(b'+')) {
        signed = true;
        c = from.get();
    }
    let sign = |value: f64| if negative { -value } else { value };

    let names: [(&[u8], f64); 2] =
        [(b"infinity", f64::INFINITY), (b"nan", f64::from_bits(0x7fff_ffff_ffff_ffff))];
    for (name, value) in names {
        if !is(c, name[0]) {
            continue;
        }
        let mut matched = 0;
        while matched < name.len() && is(c, name[matched]) {
            c = from.get();
            matched += 1;
        }
        if c.is_some() {
            from.unget();
        }
        let keep = match matched {
            8.. => 8,
            3.. => 3,
            _ => 0,
        };
        for _ in keep..matched {
            from.unget();
        }
        if keep > 0 {
            return Number { value: sign(value), out_of_range: false };
        }
        if signed {
            from.unget();
        }
        return NOTHING;
    }

    let mut found = false;
    if c == Some(u16::from(b'0')) {
        found = true;
        c = from.get();
        if is(c, b'x') {
            return read_hex(from, negative);
        }
    }
    while c == Some(u16::from(b'0')) {
        c = from.get();
    }
    let mut number = Decimal { text: [0; DIGITS + 32], len: 0, more: false, point: 0 };
    while let Some(d) = digit(c) {
        found = true;
        number.push(d);
        number.point = number.point.saturating_add(1);
        c = from.get();
    }
    let point = c == Some(u16::from(b'.'));
    if point {
        c = from.get();
    }
    if number.len == 0 {
        while c == Some(u16::from(b'0')) {
            found = true;
            number.point = number.point.saturating_sub(1);
            c = from.get();
        }
    }
    while let Some(d) = digit(c) {
        found = true;
        number.push(d);
        c = from.get();
    }
    if !found {
        for _ in 0..usize::from(c.is_some()) + usize::from(point) + usize::from(signed) {
            from.unget();
        }
        return NOTHING;
    }
    if is(c, b'e') || is(c, b'd') {
        number.point = number.point.saturating_add(read_exponent(from));
    } else if c.is_some() {
        from.unget();
    }
    if number.len == 0 {
        return Number { value: sign(0.0), out_of_range: false };
    }
    let value = number.value();
    Number { value: sign(value), out_of_range: is_zero(value) || value.is_infinite() }
}

/// What follows the exponent's letter; without digits, the letter is given back too.
fn read_exponent(from: &mut impl Source) -> i32 {
    let mut c = from.get();
    let negative = c == Some(u16::from(b'-'));
    let signed = negative || c == Some(u16::from(b'+'));
    if signed {
        c = from.get();
    }
    if digit(c).is_none() {
        for _ in 0..usize::from(c.is_some()) + usize::from(signed) + 1 {
            from.unget();
        }
        return 0;
    }
    let mut value = 0i32;
    while let Some(d) = digit(c) {
        value = value.saturating_mul(10).saturating_add(i32::from(d - u16::from(b'0')));
        c = from.get();
    }
    if c.is_some() {
        from.unget();
    }
    if negative { -value } else { value }
}

/// After `0x`.
fn read_hex(from: &mut impl Source, negative: bool) -> Number {
    // Wine looks at the low byte only.
    let hex = |c: Option<u16>| c.and_then(|c| char::from(c as u8).to_digit(16)).map(u64::from);
    let (mut mantissa, mut exponent) = (0u64, 0i32);
    // Whether anything but zero was dropped.
    let mut more = false;
    let mut found = false;
    let mut c = from.get();
    let mut take = |digit: u64, whole: bool| {
        if mantissa >> 60 == 0 {
            mantissa = mantissa << 4 | digit;
            if !whole {
                exponent = exponent.saturating_sub(4);
            }
        } else {
            more |= digit != 0;
            if whole {
                exponent = exponent.saturating_add(4);
            }
        }
    };
    while let Some(digit) = hex(c) {
        found = true;
        take(digit, true);
        c = from.get();
    }
    let point = c == Some(u16::from(b'.'));
    if point {
        c = from.get();
        while let Some(digit) = hex(c) {
            found = true;
            take(digit, false);
            c = from.get();
        }
    }
    if !found {
        for _ in 0..usize::from(c.is_some()) + usize::from(point) + 1 {
            from.unget();
        }
        return NOTHING;
    }
    if is(c, b'p') {
        exponent = exponent.saturating_add(read_exponent(from));
    }
    // As Wine: a character that is not the exponent's stays read.
    let value = scale(mantissa, more, exponent);
    Number {
        value: if negative { -value } else { value },
        out_of_range: mantissa != 0 && (is_zero(value) || value.is_infinite()),
    }
}

/// `mantissa * 2^exponent`, rounded to the nearest, a tie to even; `more`: and a little above.
fn scale(mantissa: u64, more: bool, exponent: i32) -> f64 {
    if mantissa == 0 {
        return 0.0;
    }
    let top = i64::from(exponent) + i64::from(mantissa.ilog2());
    if top > 1023 {
        return f64::INFINITY;
    }
    // The lowest bit a double of this size has.
    let unit = (top - 52).max(-1074);
    let drop = unit - i64::from(exponent);
    let kept = if drop <= 0 {
        mantissa << -drop
    } else if drop > 64 {
        0
    } else {
        let wide = u128::from(mantissa) << 1 | u128::from(more);
        let (kept, rest) = (wide >> (drop + 1), wide & ((1 << (drop + 1)) - 1));
        let half = 1 << drop;
        (kept + u128::from(rest > half || rest == half && kept & 1 == 1)) as u64
    };
    // The carry of a rounding goes into the exponent by itself.
    let biased = if kept >> 52 == 0 { 0 } else { (unit + 1074) as u64 };
    f64::from_bits((biased << 52) + kept)
}

struct Text(*const u8);

impl Source for Text {
    fn get(&mut self) -> Option<u16> {
        // SAFETY: inside the NUL-terminated string the caller gave.
        match unsafe { *self.0 } {
            0 => None,
            c => {
                self.0 = self.0.wrapping_add(1);
                // Wine widens a signed char, and 0xff becomes its end mark.
                Some(c as i8 as u16).filter(|&c| c != 0xffff)
            }
        }
    }

    fn unget(&mut self) {
        self.0 = self.0.wrapping_sub(1);
    }
}

#[unsafe(export_name = "pw32_strtod")]
pub unsafe extern "win64" fn strtod(s: *const u8, end: *mut *const u8) -> f64 {
    in_use();
    let finish = |at: *const u8| {
        if !end.is_null() {
            // SAFETY: the caller's.
            unsafe { *end = at };
        }
    };
    if s.is_null() {
        invalid_parameter(EINVAL);
        finish(s);
        return 0.0;
    }
    let mut start = s;
    // SAFETY: the NUL ends it.
    while is_space(unsafe { *start }) {
        start = start.wrapping_add(1);
    }
    let mut text = Text(start);
    let number = read_number(&mut text);
    finish(if text.0 == start { s } else { text.0 });
    if number.out_of_range {
        set_errno(ERANGE);
    }
    number.value
}

#[unsafe(export_name = "pw32_atof")]
pub unsafe extern "win64" fn atof(s: *const u8) -> f64 {
    // SAFETY: the caller's string.
    unsafe { strtod(s, std::ptr::null_mut()) }
}

#[unsafe(export_name = "pw32_strtof")]
pub unsafe extern "win64" fn strtof(s: *const u8, end: *mut *const u8) -> f32 {
    // SAFETY: the caller's.
    let value = unsafe { strtod(s, end) };
    let narrow = value as f32;
    // Hidden, or LLVM merges the two tests into one that knows no flushed subnormals.
    if std::hint::black_box(value) != 0.0 && value.is_finite() && (narrow == 0.0 || narrow.is_infinite()) {
        set_errno(ERANGE);
    }
    narrow
}

/// `_tolower_l` of a plain char: one above ASCII leaves EILSEQ in Wine.
fn lower(c: u8) -> u8 {
    if !c.is_ascii() {
        set_errno(EILSEQ);
    }
    c.to_ascii_lowercase()
}

/// `_strtoi64_l` and `_strtoui64_l`: the magnitude, capped at `limit(negative)`, and the sign.
unsafe fn read_integer(
    s: *const u8,
    end: *mut *const u8,
    mut base: c_int,
    limit: impl Fn(bool) -> u64,
) -> (u64, bool) {
    in_use();
    if s.is_null() || base < 0 || base == 1 || base > 36 {
        invalid_parameter(EINVAL);
        return (0, false);
    }
    let mut at = s;
    // SAFETY: reads up to the NUL.
    unsafe {
        while is_space(*at) {
            at = at.add(1);
        }
        let negative = *at == b'-';
        if negative || *at == b'+' {
            at = at.add(1);
        }
        let zero = *at == b'0';
        if (base == 0 || base == 16) && zero && lower(*at.add(1)) == b'x' {
            base = 16;
            at = at.add(2);
        } else if base == 0 {
            base = if zero { 8 } else { 10 };
        }
        let (radix, limit) = (base as u32, limit(negative));
        let mut value = 0u64;
        let mut found = false;
        while *at != 0 {
            let Some(digit) = char::from(lower(*at)).to_digit(radix) else { break };
            found = true;
            at = at.add(1);
            value = match value.checked_mul(u64::from(radix)).and_then(|v| v.checked_add(u64::from(digit))) {
                Some(value) if value <= limit => value,
                _ => {
                    set_errno(ERANGE);
                    limit
                }
            };
        }
        if !end.is_null() {
            *end = if found { at } else { s };
        }
        (value, negative)
    }
}

#[unsafe(export_name = "pw32__strtoi64")]
pub unsafe extern "win64" fn strtoi64(s: *const u8, end: *mut *const u8, base: c_int) -> i64 {
    // SAFETY: the caller's.
    let (value, negative) =
        unsafe { read_integer(s, end, base, |negative| i64::MAX as u64 + u64::from(negative)) };
    if negative { value.wrapping_neg() as i64 } else { value as i64 }
}

#[unsafe(export_name = "pw32__strtoui64")]
pub unsafe extern "win64" fn strtoui64(s: *const u8, end: *mut *const u8, base: c_int) -> u64 {
    // SAFETY: the caller's.
    let (value, negative) = unsafe { read_integer(s, end, base, |_| u64::MAX) };
    if negative { value.wrapping_neg() } else { value }
}

#[unsafe(export_name = "pw32_atoll")]
pub unsafe extern "win64" fn atoll(s: *const u8) -> i64 {
    // SAFETY: the caller's.
    unsafe { strtoi64(s, std::ptr::null_mut(), 10) }
}

/// A `long` has 32 bits here.
#[unsafe(export_name = "pw32_strtol")]
pub unsafe extern "win64" fn strtol(s: *const u8, end: *mut *const u8, base: c_int) -> i32 {
    // SAFETY: the caller's.
    let value = unsafe { strtoi64(s, end, base) };
    i32::try_from(value).unwrap_or_else(|_| {
        set_errno(ERANGE);
        if value > 0 { i32::MAX } else { i32::MIN }
    })
}

#[unsafe(export_name = "pw32_atoi")]
pub unsafe extern "win64" fn atoi(s: *const u8) -> c_int {
    // SAFETY: the caller's.
    unsafe { strtol(s, std::ptr::null_mut(), 10) }
}

#[unsafe(export_name = "pw32_strtoul")]
pub unsafe extern "win64" fn strtoul(s: *const u8, end: *mut *const u8, base: c_int) -> u32 {
    const MAX: i64 = u32::MAX as i64;
    const MIN: i64 = -MAX;
    // SAFETY: the caller's.
    let value = unsafe { strtoi64(s, end, base) };
    match value {
        MIN..=MAX => value as u32,
        _ => {
            set_errno(ERANGE);
            if value > 0 { u32::MAX } else { 1 }
        }
    }
}

#[unsafe(export_name = "pw32__itoa")]
pub unsafe extern "win64" fn itoa(value: c_int, out: *mut u8, radix: c_int) -> *mut u8 {
    // Wine divides by whatever it is given; below 2 that never ends or traps.
    if radix < 2 {
        invalid_parameter(EINVAL);
        return out;
    }
    let negative = value < 0 && radix == 10;
    let mut rest = if negative { value.unsigned_abs() } else { value as u32 };
    let radix = radix as u32;
    let mut text = [0u8; 34];
    let mut at = text.len() - 1;
    loop {
        let digit = (rest % radix) as u8;
        at -= 1;
        text[at] = if digit < 10 { b'0' + digit } else { (b'a' - 10).wrapping_add(digit) };
        rest /= radix;
        if rest == 0 {
            break;
        }
    }
    if negative {
        at -= 1;
        text[at] = b'-';
    }
    // SAFETY: C has the caller give room for the text and its NUL.
    unsafe { super::memory::copy(out, text[at..].as_ptr(), text.len() - at) };
    out
}

/// The number a wide string begins with, as ASCII text, and how many characters of space precede it.
/// Digits of other scripts, which Windows reads too, end it.
///
/// # Safety
/// `s` ends with a NUL.
#[cfg(target_os = "linux")]
unsafe fn wide_number(s: *const u16) -> (Vec<u8>, usize) {
    let mut at = s;
    // SAFETY: reads up to the NUL.
    unsafe {
        while char::from_u32((*at).into()).is_some_and(char::is_whitespace) {
            at = at.add(1);
        }
        let spaces = at.offset_from_unsigned(s);
        let mut text = Vec::new();
        while let Some(c) = u8::try_from(*at).ok().filter(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-')) {
            text.push(c);
            at = at.add(1);
        }
        text.push(0);
        (text, spaces)
    }
}

/// The title's DLLs import it, the exe doesn't.
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn wcstoui64(s: *const u16, end: *mut *const u16, base: c_int) -> u64 {
    // SAFETY: the caller's promise.
    unsafe { read_wide(s, end, base, strtoui64) }
}

/// As [`wcstoui64`].
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn wcstoul(s: *const u16, end: *mut *const u16, base: c_int) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { read_wide(s, end, base, strtoul) }
}

/// `read_text` for a wide string.
#[cfg(target_os = "linux")]
unsafe fn read_wide<R: Default>(
    s: *const u16,
    end: *mut *const u16,
    base: c_int,
    read_text: unsafe extern "win64" fn(*const u8, *mut *const u8, c_int) -> R,
) -> R {
    let (mut value, mut used) = (R::default(), 0);
    if s.is_null() {
        invalid_parameter(EINVAL);
    } else {
        // SAFETY: the caller's string.
        let (text, spaces) = unsafe { wide_number(s) };
        let mut stop = text.as_ptr();
        // SAFETY: our own string.
        value = unsafe { read_text(text.as_ptr(), &mut stop, base) };
        let read = stop.addr() - text.as_ptr().addr();
        used = if read == 0 { 0 } else { spaces + read };
    }
    if !end.is_null() {
        // SAFETY: the caller's; `used` characters are inside its string.
        unsafe { *end = s.wrapping_add(used) };
    }
    value
}

/// As [`wcstoui64`].
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn wtoi(s: *const u16) -> c_int {
    if s.is_null() {
        invalid_parameter(EINVAL);
        return 0;
    }
    // SAFETY: the caller's string, and then ours.
    unsafe { atoi(wide_number(s).0.as_ptr()) }
}
