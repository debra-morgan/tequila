//! `printf` into strings (Wine's dlls/msvcrt/printf.h and wcs.c; PengVIn's printf.rs hands numbers
//! to Rust's formatter, which rounds and pads otherwise). Doubles are written from their exact
//! decimal digits.

use std::ffi::c_int;

use super::string::{Unit, bounded_length, length};
use super::{EILSEQ, EINVAL, ERANGE, TRUNCATE, in_use, invalid_parameter, set_errno};

/// `_CRT_INTERNAL_PRINTF_*`.
const LEGACY_NULL_TERMINATION: u64 = 0x1;
const STANDARD_SNPRINTF: u64 = 0x2;
const LEGACY_WIDE: u64 = 0x4;
const LEGACY_MSVCRT: u64 = 0x8;
const THREE_DIGIT_EXPONENT: u64 = 0x10;
const STANDARD_ROUNDING: u64 = 0x20;

/// A text unit that can be formatted into: a char or a wchar_t.
pub trait Out: Unit + From<u8> {
    const WIDE: bool;
    /// What the C locale makes of a wide character; `None` if it has none.
    fn from_wide(c: u16) -> Option<Self>;
    fn code(self) -> u16;
}

impl Out for u8 {
    const WIDE: bool = false;
    fn from_wide(c: u16) -> Option<Self> {
        Self::try_from(c).ok()
    }
    fn code(self) -> u16 {
        self.into()
    }
}

impl Out for u16 {
    const WIDE: bool = true;
    fn from_wide(c: u16) -> Option<Self> {
        Some(c)
    }
    fn code(self) -> u16 {
        self
    }
}

/// The formatting stops: no room, or an error.
struct Stop;
type Written = Result<(), Stop>;

struct Buffer<U> {
    /// Null: only count.
    at: *mut U,
    room: usize,
    /// Past the end, go on counting.
    count_on: bool,
    count: usize,
}

impl<U: Out> Buffer<U> {
    /// `n` units, the `i`th of them `unit(i)`.
    #[inline]
    fn put(&mut self, n: usize, unit: impl Fn(usize) -> U) -> Written {
        if !self.at.is_null() {
            let fits = n.min(self.room);
            for i in 0..fits {
                // SAFETY: `room` units are the caller's.
                unsafe { self.at.add(i).write(unit(i)) };
            }
            self.at = self.at.wrapping_add(fits);
            self.room -= fits;
            if fits < n && !self.count_on {
                return Err(Stop);
            }
        }
        self.count += n;
        Ok(())
    }

    fn ascii(&mut self, text: &[u8]) -> Written {
        self.put(text.len(), |i| text[i].into())
    }

    fn repeat(&mut self, c: u8, n: usize) -> Written {
        self.put(n, |_| c.into())
    }

    fn end(&mut self) {
        if !self.at.is_null() && self.room > 0 {
            // SAFETY: there is room.
            unsafe { self.at.write(U::NUL) };
        }
    }
}

/// A Win64 `va_list`: 8 bytes an argument.
pub struct Arguments(pub *const u64);

impl Arguments {
    pub fn next(&mut self) -> u64 {
        // SAFETY: the format asks for as many as the caller passed.
        let value = unsafe { self.0.read_unaligned() };
        self.0 = self.0.wrapping_add(1);
        value
    }
}

#[derive(Default)]
struct Spec {
    /// 0: none.
    sign: u8,
    left: bool,
    zero: bool,
    alternate: bool,
    width: usize,
    /// `None` for a negative one.
    precision: Option<usize>,
    long: bool,
    short: bool,
    double: bool,
    wide: bool,
    natural: bool,
    conversion: u8,
}

impl Spec {
    /// Pads around what `body` writes: `len` units, the sign not counted.
    fn padded<U: Out>(
        &mut self,
        out: &mut Buffer<U>,
        len: usize,
        body: impl FnOnce(&mut Buffer<U>) -> Written,
    ) -> Written {
        if !matches!(self.conversion, b'd' | b'i' | b'a' | b'A' | b'e'..=b'g' | b'E'..=b'G') {
            self.sign = 0;
        }
        let sign = [self.sign];
        let sign = &sign[..usize::from(self.sign != 0)];
        let pad = self.width.saturating_sub(len + sign.len());
        if self.zero {
            out.ascii(sign)?;
        }
        if !self.left {
            out.repeat(if self.zero { b'0' } else { b' ' }, pad)?;
        }
        if !self.zero {
            out.ascii(sign)?;
        }
        body(out)?;
        if self.left { out.repeat(b' ', pad) } else { Ok(()) }
    }

    fn padded_ascii<U: Out>(&mut self, out: &mut Buffer<U>, text: &[u8]) -> Written {
        let text = &text[..text.len().min(self.precision.unwrap_or(usize::MAX))];
        self.padded(out, text.len(), |out| out.ascii(text))
    }

    /// Text of the title's in either width.
    unsafe fn text<U: Out, T: Out>(&mut self, out: &mut Buffer<U>, text: *const T, one: bool) -> Written {
        // SAFETY: one unit, or a string that ends at a NUL or the precision.
        let len = unsafe {
            match (one, self.precision) {
                (true, precision) => precision.unwrap_or(1).min(1),
                (false, Some(max)) => bounded_length(text, max),
                (false, None) => length(text),
            }
        };
        self.padded(out, len, |out| {
            // SAFETY: inside the text.
            let unit = |i: usize| U::from_wide(unsafe { text.add(i).read_unaligned() }.code());
            if T::WIDE && !U::WIDE && (0..len).any(|i| unit(i).is_none()) {
                set_errno(EILSEQ);
                return Err(Stop);
            }
            out.put(len, |i| unit(i).unwrap_or(U::NUL))
        })
    }

    /// `%s` and `%c`.
    unsafe fn string<U: Out>(&mut self, out: &mut Buffer<U>, text: *const u8, one: bool, options: u64) -> Written {
        if text.is_null() {
            return self.padded_ascii(out, b"(null)");
        }
        let capital = matches!(self.conversion, b'S' | b'C');
        let wide = if self.natural && U::WIDE || self.wide || self.long {
            true
        } else if self.natural || self.short {
            false
        } else {
            // Which of the two is the narrow one.
            capital != (U::WIDE && options & LEGACY_WIDE != 0)
        };
        // SAFETY: the caller's.
        unsafe {
            if wide { self.text(out, text.cast::<u16>(), one) } else { self.text(out, text, one) }
        }
    }

    fn integer<U: Out>(&mut self, out: &mut Buffer<U>, mut value: u64) -> Written {
        let hex = matches!(self.conversion, b'x' | b'X');
        if hex && self.zero && self.alternate && !self.left && self.width >= 2 {
            // The zeros go behind the 0x.
            self.precision = self.precision.max(Some(self.width - 2));
        }
        if matches!(self.conversion, b'd' | b'i') && (value as i64) < 0 {
            value = value.wrapping_neg();
            self.sign = b'-';
        }
        let mut digits = [0u8; 22];
        let mut at = digits.len();
        let base = match self.conversion {
            b'o' => 8,
            _ if hex => 16,
            _ => 10,
        };
        let nonzero = value != 0;
        while value != 0 {
            at -= 1;
            let digit = (value % base) as u8;
            digits[at] = match digit {
                0..10 => b'0' + digit,
                _ if self.conversion == b'X' => b'A' - 10 + digit,
                _ => b'a' - 10 + digit,
            };
            value /= base;
        }
        let digits = &digits[at..];
        let least = self.precision.unwrap_or(usize::from(!nonzero));
        let zeros = least.saturating_sub(digits.len());
        let prefix: &[u8] = match self.conversion {
            _ if !(self.alternate && nonzero) => b"",
            b'x' => b"0x",
            b'X' => b"0X",
            b'o' if zeros == 0 => b"0",
            _ => b"",
        };
        self.padded(out, prefix.len() + zeros + digits.len(), |out| {
            out.ascii(prefix)?;
            out.repeat(b'0', zeros)?;
            out.ascii(digits)
        })
    }

    fn pointer<U: Out>(&mut self, out: &mut Buffer<U>, value: u64) -> Written {
        let mut text = [0u8; 18];
        text[..2].copy_from_slice(b"0X");
        for (i, c) in text[2..].iter_mut().enumerate() {
            *c = b"0123456789ABCDEF"[(value >> (60 - 4 * i) & 15) as usize];
        }
        self.zero = false;
        self.conversion = b'X';
        self.padded_ascii(out, &text[if self.alternate && value != 0 { 0 } else { 2 }..])
    }

    fn double<U: Out>(&mut self, out: &mut Buffer<U>, value: f64, options: u64) -> Written {
        if value.is_sign_negative() {
            self.sign = b'-';
        }
        let value = value.abs();
        if !value.is_finite() {
            return if options & LEGACY_MSVCRT == 0 {
                self.not_finite(out, value)
            } else {
                self.not_finite_legacy(out, value, options)
            };
        }
        if matches!(self.conversion, b'a' | b'A') {
            return self.hex(out, value, options);
        }
        self.decimal(out, value, options)
    }

    fn not_finite<U: Out>(&mut self, out: &mut Buffer<U>, value: f64) -> Written {
        let text: &[u8] = match (value.is_nan(), self.sign == b'-') {
            (false, _) => b"inf",
            (true, false) => b"nan",
            (true, true) => b"nan(ind)",
        };
        self.precision = None;
        self.zero = false;
        if self.conversion.is_ascii_uppercase() {
            self.padded_ascii(out, &text.to_ascii_uppercase())
        } else {
            self.padded_ascii(out, text)
        }
    }

    /// `1.#INF` and the like, cut and rounded as if it were a number.
    fn not_finite_legacy<U: Out>(&mut self, out: &mut Buffer<U>, value: f64, options: u64) -> Written {
        let kind = self.conversion.to_ascii_lowercase();
        // The `x` or `p` of the conversion's case.
        let letter = |small: u8| self.conversion - kind + small;
        let (marker, exponent) = (letter(b'x'), letter(if kind == b'a' { b'p' } else { b'e' }));
        let mut precision = self.precision.map_or(-1, |p| p as i64);
        if kind == b'g' {
            precision -= 1;
        }
        let mut width = self.width as i64;
        let mut text = Vec::with_capacity(16);
        if kind == b'a' {
            if self.zero {
                let prefix = [self.sign, b'0', marker];
                let prefix = &prefix[usize::from(self.sign == 0)..];
                out.ascii(prefix)?;
                width -= prefix.len() as i64;
            } else {
                text.extend([b'0', marker]);
            }
        }
        let name: &[u8] = match (value.is_nan(), self.sign == b'-') {
            (false, _) => b"#INF",
            (true, true) => b"#IND",
            (true, false) => b"#QNAN",
        };
        text.extend(b"1.");
        text.extend(name);
        let after_point = name.len() as i64;
        let len = text.len() as i64;
        if self.zero && kind == b'a' {
            self.sign = 0;
        }
        if (0..after_point).contains(&precision) {
            text[(len + precision - after_point - 1) as usize] += 1;
        }
        let tail: &[u8] = match kind {
            b'a' => &[exponent, b'+', b'0'],
            b'e' if options & THREE_DIGIT_EXPONENT != 0 => &[exponent, b'+', b'0', b'0', b'0'],
            b'e' => &[exponent, b'+', b'0', b'0'],
            _ => b"",
        };
        let mut tail_width = match (kind, precision) {
            (b'g', _) if !self.alternate => after_point,
            (b'e' | b'f', -1) => 6,
            (b'a', -1) => 13,
            _ => precision,
        };
        tail_width += tail.len() as i64 - after_point;
        width -= tail_width.max(0);
        if precision >= 0 {
            precision = if precision == 0 { -1 } else { precision } + len - after_point;
        }
        self.width = width.max(0) as usize;
        self.precision = usize::try_from(precision).ok();
        self.padded_ascii(out, &text)?;
        self.width = tail_width.max(0) as usize;
        self.zero = true;
        self.precision = None;
        self.sign = 0;
        self.padded_ascii(out, tail)
    }

    /// With `-`, Wine pads before the exponent; this pads behind it.
    fn hex<U: Out>(&mut self, out: &mut Buffer<U>, value: f64, options: u64) -> Written {
        const PLACES: usize = 13;
        let bits = value.to_bits();
        let mut exponent = (bits >> 52) as i32 - 1023;
        let mut mantissa = bits & ((1 << 52) - 1);
        if exponent == -1023 {
            exponent = if mantissa == 0 { 0 } else { -1022 };
        } else {
            mantissa |= 1 << 52;
        }
        let places = self.precision.map_or(PLACES, |p| p.min(PLACES));
        if places < PLACES {
            let drop = 4 * (PLACES - places);
            let rest = mantissa & ((1 << drop) - 1);
            let half = 1 << (drop - 1);
            mantissa >>= drop;
            let up = if places == 0 || options & STANDARD_ROUNDING == 0 {
                rest >= half
            } else {
                rest > half || rest == half && mantissa & 1 == 1
            };
            mantissa += u64::from(up);
        }
        let upper = self.conversion == b'A';
        let mut text = [0u8; 2 + 2 + PLACES];
        text[0] = b'0';
        text[1] = if upper { b'X' } else { b'x' };
        text[2] = b'0' + (mantissa >> (4 * places)) as u8;
        text[3] = b'.';
        for i in 0..places {
            let digit = (mantissa >> (4 * (places - 1 - i)) & 15) as usize;
            text[4 + i] = if upper { b"0123456789ABCDEF"[digit] } else { b"0123456789abcdef"[digit] };
        }
        let len = if self.precision == Some(0) && !self.alternate { 3 } else { 4 + places };
        let more = self.precision.map_or(0, |p| p.saturating_sub(PLACES));
        let mut tail = [0u8; 8];
        let tail = exponent_text(&mut tail, if upper { b'P' } else { b'p' }, exponent, 1);
        let mut from = 0;
        if self.zero {
            // The zeros go behind the 0x.
            let prefix = [self.sign, text[0], text[1]];
            let prefix = &prefix[usize::from(self.sign == 0)..];
            out.ascii(prefix)?;
            self.width = self.width.saturating_sub(prefix.len());
            self.sign = 0;
            from = 2;
        }
        self.padded(out, len - from + more + tail.len(), |out| {
            out.ascii(&text[from..len])?;
            out.repeat(b'0', more)?;
            out.ascii(tail)
        })
    }

    fn decimal<U: Out>(&mut self, out: &mut Buffer<U>, value: f64, options: u64) -> Written {
        let mut precision = self.precision.unwrap_or(6) as i64;
        let mut digits = Digits::of(value);
        let keep = match self.conversion {
            b'f' | b'F' => precision + i64::from(digits.point),
            b'g' | b'G' if precision != 0 => precision,
            _ => precision + 1,
        };
        digits.round(keep, options & STANDARD_ROUNDING != 0);
        let mut point = i64::from(digits.point);
        let general = matches!(self.conversion, b'g' | b'G');
        if general {
            if (-3..=precision).contains(&point) {
                self.conversion -= 1;
                precision = precision.max(1) - point;
            } else {
                self.conversion -= 2;
                precision = (precision - 1).max(0);
            }
        }
        let fixed = matches!(self.conversion, b'f' | b'F');
        // Digits before the point; below 1, zeros after it.
        let whole = if fixed { point } else { 1 };
        if general && !self.alternate {
            let last = digits.text().iter().rposition(|&d| d != b'0').map_or(0, |i| i as i64 + 1);
            precision = precision.min((last - whole).max(0));
        }
        let mut tail = [0u8; 8];
        let mut tail_text: &[u8] = b"";
        if !fixed {
            point -= 1;
            if !general || point != 0 {
                let least = if options & THREE_DIGIT_EXPONENT != 0 { 3 } else { 2 };
                tail_text = exponent_text(&mut tail, self.conversion, point as i32, least);
            }
        }
        let has_point = precision > 0 || self.alternate;
        let len = whole.max(1) as usize + usize::from(has_point) + precision as usize + tail_text.len();
        self.padded(out, len, |out| {
            // `n` digits from `from` on, with zeros where there are none.
            let run = |out: &mut Buffer<U>, from: i64, n: i64| {
                let text = digits.text();
                let before = (-from).clamp(0, n);
                let start = (from + before).min(text.len() as i64) as usize;
                let some = &text[start..(start + (n - before) as usize).min(text.len())];
                out.repeat(b'0', before as usize)?;
                out.ascii(some)?;
                out.repeat(b'0', (n - before) as usize - some.len())
            };
            if whole > 0 { run(out, 0, whole)? } else { out.ascii(b"0")? }
            if has_point {
                out.ascii(b".")?;
            }
            run(out, whole, precision)?;
            out.ascii(tail_text)
        })
    }
}

fn exponent_text(text: &mut [u8; 8], letter: u8, exponent: i32, least: usize) -> &[u8] {
    let mut at = text.len();
    let mut rest = exponent.unsigned_abs();
    while rest > 0 || text.len() - at < least {
        at -= 1;
        text[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    text[at - 1] = if exponent < 0 { b'-' } else { b'+' };
    text[at - 2] = letter;
    &text[at - 2..]
}

/// A double's exact digits: 0.DDD * 10^point.
struct Digits {
    /// One is free at the front for the carry of a rounding.
    text: [u8; Digits::MOST],
    start: usize,
    end: usize,
    point: i32,
}

impl Digits {
    /// Of nine digits; the longest double has 767.
    const LIMBS: usize = 88;
    const MOST: usize = 9 * Self::LIMBS + 1;

    fn text(&self) -> &[u8] {
        &self.text[self.start..self.end]
    }

    fn of(value: f64) -> Self {
        const LIMB: u64 = 1_000_000_000;
        let mut digits = Self { text: [b'0'; Self::MOST], start: 1, end: 2, point: 1 };
        if value == 0.0 {
            return digits;
        }
        let bits = value.to_bits();
        let (mut mantissa, mut exponent) = (bits & ((1 << 52) - 1), (bits >> 52) as i32);
        if exponent == 0 {
            exponent = 1;
        } else {
            mantissa |= 1 << 52;
        }
        let even = mantissa.trailing_zeros();
        mantissa >>= even;
        exponent += even as i32 - 1075;

        // The lowest first.
        let mut limbs = [0u32; Self::LIMBS];
        limbs[0] = (mantissa % LIMB) as u32;
        limbs[1] = (mantissa / LIMB) as u32;
        let mut used = 1 + usize::from(limbs[1] != 0);
        // To halve is to multiply by five and move the point.
        let (base, step) = if exponent > 0 { (2u32, 31) } else { (5, 13) };
        let mut rest = exponent.unsigned_abs();
        while rest > 0 {
            let now = rest.min(step);
            let by = u64::from(base.pow(now));
            rest -= now;
            let mut carry = 0u64;
            for limb in &mut limbs[..used] {
                let product = u64::from(*limb) * by + carry;
                *limb = (product % LIMB) as u32;
                carry = product / LIMB;
            }
            while carry != 0 {
                limbs[used] = (carry % LIMB) as u32;
                carry /= LIMB;
                used += 1;
            }
        }
        let mut at = 1;
        for &limb in limbs[..used].iter().rev() {
            let mut limb = limb;
            for place in digits.text[at..at + 9].iter_mut().rev() {
                *place = b'0' + (limb % 10) as u8;
                limb /= 10;
            }
            at += 9;
        }
        digits.start += digits.text[1..at].iter().take_while(|&&d| d == b'0').count();
        digits.end = at;
        digits.point = (at - digits.start) as i32 + exponent.min(0);
        digits
    }

    /// Keeps `keep` digits. A half goes up, or to the even with `to_even`.
    fn round(&mut self, keep: i64, to_even: bool) {
        if keep >= (self.end - self.start) as i64 {
            return;
        }
        if keep < 0 {
            // Below any half.
            self.end = self.start;
            self.point -= keep as i32;
            return;
        }
        let cut = self.start + keep as usize;
        let up = if to_even {
            let odd = keep > 0 && self.text[cut - 1] & 1 == 1;
            let rest = self.text[cut + 1..self.end].iter().any(|&d| d != b'0');
            self.text[cut] > b'5' || self.text[cut] == b'5' && (rest || odd)
        } else {
            self.text[cut] >= b'5'
        };
        self.end = cut;
        if !up {
            return;
        }
        for at in (self.start..cut).rev() {
            if self.text[at] != b'9' {
                self.text[at] += 1;
                return;
            }
            self.text[at] = b'0';
        }
        self.start -= 1;
        self.text[self.start] = b'1';
        self.point += 1;
    }
}

/// `pf_printf`. `strict`: an unknown conversion is an invalid parameter, not text.
unsafe fn format<U: Out>(
    out: &mut Buffer<U>,
    format: *const U,
    options: u64,
    strict: bool,
    mut args: Arguments,
) -> Written {
    if format.is_null() {
        invalid_parameter(EINVAL);
        return Err(Stop);
    }
    let mut p = format;
    // SAFETY: reads the format up to its NUL.
    let peek = |p: *const U, i: usize| u8::try_from(unsafe { *p.add(i) }.code()).unwrap_or(0xff);
    let is_integer = |c: u8| matches!(c, b'd' | b'i' | b'o' | b'u' | b'x' | b'X');
    let number = |p: &mut *const U| {
        let mut value = 0u32;
        while let digit @ b'0'..=b'9' = peek(*p, 0) {
            value = value.wrapping_mul(10).wrapping_add(u32::from(digit - b'0'));
            *p = p.wrapping_add(1);
        }
        value as i32
    };
    loop {
        let mut plain = 0;
        while !matches!(peek(p, plain), 0 | b'%') {
            plain += 1;
        }
        // SAFETY: in the format.
        out.put(plain, |i| unsafe { *p.add(i) })?;
        p = p.wrapping_add(plain);
        if peek(p, 0) == 0 {
            return Ok(());
        }
        p = p.wrapping_add(1);
        if peek(p, 0) == b'%' {
            out.ascii(b"%")?;
            p = p.wrapping_add(1);
            continue;
        }
        let mut spec = Spec::default();
        loop {
            match peek(p, 0) {
                b'+' => spec.sign = b'+',
                b' ' if spec.sign == 0 => spec.sign = b' ',
                b' ' => {}
                b'-' => spec.left = true,
                b'0' => spec.zero = true,
                b'#' => spec.alternate = true,
                _ => break,
            }
            p = p.wrapping_add(1);
        }
        if peek(p, 0) == b'*' {
            p = p.wrapping_add(1);
            let width = args.next() as i32;
            spec.left |= width < 0;
            spec.width = width.unsigned_abs() as usize;
        }
        if peek(p, 0).is_ascii_digit() {
            spec.width = usize::try_from(number(&mut p)).unwrap_or(0);
        }
        if peek(p, 0) == b'.' {
            p = p.wrapping_add(1);
            let precision = if peek(p, 0) == b'*' {
                p = p.wrapping_add(1);
                args.next() as i32
            } else {
                number(&mut p)
            };
            spec.precision = usize::try_from(precision).ok();
        }
        loop {
            match peek(p, 0) {
                b'l' if peek(p, 1) == b'l' => {
                    spec.double = true;
                    p = p.wrapping_add(1);
                }
                b'l' => (spec.long, spec.short) = (true, false),
                b'h' => (spec.long, spec.short) = (false, true),
                b'I' if peek(p, 1) == b'6' && peek(p, 2) == b'4' => {
                    spec.double = true;
                    p = p.wrapping_add(2);
                }
                b'I' if peek(p, 1) == b'3' && peek(p, 2) == b'2' => p = p.wrapping_add(2),
                b'I' | b'z' | b't' if is_integer(peek(p, 1)) => spec.double = true,
                b'w' => spec.wide = true,
                b'j' => spec.double = true,
                b'T' => spec.natural = true,
                b'L' => {}
                b'F' | b'N' if options & LEGACY_MSVCRT != 0 => {}
                _ => break,
            }
            p = p.wrapping_add(1);
        }
        spec.conversion = peek(p, 0);
        match spec.conversion {
            b's' | b'S' => {
                let text = args.next() as *const u8;
                // SAFETY: the caller's string.
                unsafe { spec.string(out, text, false, options)? };
            }
            b'c' | b'C' => {
                let c = args.next() as u32;
                let before = out.count;
                // SAFETY: one character of `c`.
                if unsafe { spec.string(out, (&raw const c).cast(), true, options) }.is_err() {
                    // Wine goes on after one it cannot write.
                    out.count = before;
                }
            }
            b'p' => spec.pointer(out, args.next())?,
            b'n' => {
                let count = args.next() as *mut c_int;
                // SAFETY: the caller's.
                unsafe { *count = out.count as c_int };
            }
            c if is_integer(c) => {
                let value = args.next();
                let signed = matches!(c, b'd' | b'i');
                let value = match (spec.double, spec.short) {
                    (true, _) => value,
                    (false, false) if signed => value as i32 as u64,
                    (false, false) => u64::from(value as u32),
                    (false, true) if signed => value as i16 as u64,
                    (false, true) => u64::from(value as u16),
                };
                spec.integer(out, value)?;
            }
            b'a' | b'A' | b'e'..=b'g' | b'E'..=b'G' => {
                spec.double(out, f64::from_bits(args.next()), options)?;
            }
            _ if strict => {
                invalid_parameter(EINVAL);
                return Err(Stop);
            }
            // It is text again from here on.
            _ => continue,
        }
        p = p.wrapping_add(1);
    }
}

/// `__stdio_common_vsprintf` and `__stdio_common_vswprintf`.
unsafe fn into_buffer<U: Out>(options: u64, at: *mut U, len: usize, text: *const U, args: Arguments) -> c_int {
    in_use();
    let mut out = Buffer { at, room: len, count_on: true, count: 0 };
    // SAFETY: the caller's.
    let done = unsafe { format(&mut out, text, options, false, args) };
    out.end();
    let count = if done.is_ok() { out.count as c_int } else { -1 };
    // As C compares: an error is above any length.
    let long = count as usize;
    if at.is_null() || long < len {
        return count;
    }
    if options & LEGACY_NULL_TERMINATION != 0 {
        return if long > len { -1 } else { count };
    }
    if len > 0 {
        // SAFETY: the buffer's last.
        unsafe { *at.add(len - 1) = U::NUL };
    }
    match (options & STANDARD_SNPRINTF != 0, len) {
        (true, _) => count,
        (false, 0) => -1,
        (false, _) => -2,
    }
}

/// The `_s` ones: `size` units, at most `max` of them text.
unsafe fn into_sized<U: Out>(
    options: u64,
    at: *mut U,
    size: usize,
    max: usize,
    text: *const U,
    args: Arguments,
) -> c_int {
    in_use();
    let len = size.min(max.saturating_add(1));
    let mut out = Buffer { at, room: len, count_on: false, count: 0 };
    // SAFETY: the caller's.
    let done = unsafe { format(&mut out, text, options, true, args) };
    out.end();
    if done.is_ok() && out.count != len {
        return out.count as c_int;
    }
    if max != TRUNCATE && max > size {
        invalid_parameter(ERANGE);
        for i in 0..size {
            // SAFETY: the caller's buffer.
            unsafe { *at.add(i) = U::NUL };
        }
    } else if len > 0 && !at.is_null() {
        // SAFETY: the last of the units.
        unsafe { *at.add(len - 1) = U::NUL };
    }
    -1
}

#[unsafe(export_name = "pw32___stdio_common_vsprintf")]
pub unsafe extern "win64" fn vsprintf(
    options: u64,
    at: *mut u8,
    len: usize,
    format: *const u8,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_buffer(options, at, len, format, Arguments(args)) }
}

#[unsafe(export_name = "pw32___stdio_common_vswprintf")]
pub unsafe extern "win64" fn vswprintf(
    options: u64,
    at: *mut u16,
    len: usize,
    format: *const u16,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_buffer(options, at, len, format, Arguments(args)) }
}

/// `len` counts the NUL. Wine takes it for the text alone and writes the NUL one past the buffer
/// when the text fills it; this one stops inside.
#[unsafe(export_name = "pw32___stdio_common_vsprintf_s")]
pub unsafe extern "win64" fn vsprintf_s(
    options: u64,
    at: *mut u8,
    len: usize,
    format: *const u8,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_sized(options, at, len, TRUNCATE, format, Arguments(args)) }
}

/// As [`vsprintf_s`].
#[unsafe(export_name = "pw32___stdio_common_vswprintf_s")]
pub unsafe extern "win64" fn vswprintf_s(
    options: u64,
    at: *mut u16,
    len: usize,
    format: *const u16,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_sized(options, at, len, TRUNCATE, format, Arguments(args)) }
}

#[unsafe(export_name = "pw32___stdio_common_vsnwprintf_s")]
pub unsafe extern "win64" fn vsnwprintf_s(
    options: u64,
    at: *mut u16,
    size: usize,
    max: usize,
    format: *const u16,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_sized(options, at, size, max, format, Arguments(args)) }
}

/// The title's DLLs import it, the exe doesn't.
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn vsnprintf_s(
    options: u64,
    at: *mut u8,
    size: usize,
    max: usize,
    format: *const u8,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_sized(options, at, size, max, format, Arguments(args)) }
}

/// Into a stream of yeet_ucrt's. A wide text's characters are one byte each, as in the C locale; one that
/// has none fails the call.
#[cfg(target_os = "linux")]
unsafe fn into_stream<U: Out>(options: u64, file: *mut std::ffi::c_void, text: *const U, args: *const u64) -> c_int {
    if file.is_null() || text.is_null() {
        invalid_parameter(EINVAL);
        return -1;
    }
    in_use();
    let run = |at: *mut U, room: usize| {
        let mut out = Buffer { at, room, count_on: true, count: 0 };
        // SAFETY: the caller's format and arguments, read anew each time.
        unsafe { format(&mut out, text, options, false, Arguments(args)) }.is_ok().then_some(out.count)
    };
    // Once to count, once to write.
    let Some(count) = run(std::ptr::null_mut(), 0) else { return -1 };
    let mut units = vec![U::NUL; count];
    if run(units.as_mut_ptr(), count) != Some(count) {
        return -1;
    }
    let Some(bytes) = units.iter().map(|&unit| u8::from_wide(unit.code())).collect::<Option<Vec<u8>>>() else {
        set_errno(EILSEQ);
        return -1;
    };
    // SAFETY: the caller's stream.
    if unsafe { yeet_ucrt::write_to_stream(file, &bytes) } { count as c_int } else { -1 }
}

#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn vfprintf(
    options: u64,
    file: *mut std::ffi::c_void,
    format: *const u8,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_stream(options, file, format, args) }
}

#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn vfwprintf(
    options: u64,
    file: *mut std::ffi::c_void,
    format: *const u16,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { into_stream(options, file, format, args) }
}
