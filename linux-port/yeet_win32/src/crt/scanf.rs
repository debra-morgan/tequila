//! `sscanf` (Wine's dlls/msvcrt/scanf.h).

use std::ffi::c_int;

use super::convert::{Source, read_number};
use super::in_use;
use super::printf::{Arguments, Out};
use super::string::is_space;

/// `_CRT_INTERNAL_SCANF_SECURECRT`: every text is followed by its size.
const SECURE: u64 = 0x1;

/// The text read, one character ahead. 0 is the end.
struct Input<U> {
    at: *const U,
    /// Characters taken, the one ahead too.
    taken: usize,
    length: usize,
    next: u16,
}

impl<U: Out> Input<U> {
    fn step(&mut self) {
        self.taken += 1;
        self.next = if self.taken > self.length {
            0
        } else {
            // SAFETY: the caller's text, which nothing reads past its NUL.
            let c = unsafe { *self.at };
            self.at = self.at.wrapping_add(1);
            c.code()
        };
    }

    fn skip_space(&mut self) {
        while self.next != 0 && space::<U>(self.next) {
            self.step();
        }
    }
}

fn space<U: Out>(c: u16) -> bool {
    match u8::try_from(c) {
        // Wine's iswspace knows these two as well.
        Ok(0x85 | 0xa0) => U::WIDE,
        Ok(c) => is_space(c),
        // Unicode's other spaces, by C1_SPACE.
        Err(_) => matches!(c, 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000),
    }
}

/// `strtod_scanf_ctx`: at most `left` characters, and one can be given back.
struct Float<'a, U> {
    input: &'a mut Input<U>,
    left: Option<usize>,
    read: usize,
    current: u16,
    given_back: u16,
    failed: bool,
}

impl<U: Out> Source for Float<'_, U> {
    fn get(&mut self) -> Option<u16> {
        self.current = 0;
        if self.left == Some(0) {
            return None;
        }
        if self.given_back != 0 {
            self.current = std::mem::take(&mut self.given_back);
        } else {
            // SAFETY: the end of the text ends the number.
            let c = unsafe { *self.input.at }.code();
            // Here Wine's char is signed, and what ends a number is the next character read.
            self.current = if U::WIDE { c } else { c as i8 as u16 };
            self.input.at = self.input.at.wrapping_add(1);
            if self.current == 0 {
                return None;
            }
        }
        self.left = self.left.map(|left| left - 1);
        self.read += 1;
        Some(self.current)
    }

    fn unget(&mut self) {
        self.left = self.left.map(|left| left + 1);
        self.read = self.read.wrapping_sub(1);
        if self.given_back != 0 || self.current == 0 {
            self.failed = true;
        } else {
            self.given_back = self.current;
        }
    }
}

enum Read {
    /// Stored: counts.
    Value,
    /// Matched, nothing to count.
    Matched,
    Nothing,
    /// The call ends with this.
    Return(c_int),
}

/// Where a text conversion writes.
struct Text {
    at: *mut u8,
    wide: bool,
    /// Units it may write.
    size: u32,
}

impl Text {
    fn write(&self, i: usize, c: u16) {
        if self.at.is_null() {
            return;
        }
        // SAFETY: inside the caller's buffer, by the size or its promise.
        unsafe {
            if self.wide { self.at.cast::<u16>().add(i).write_unaligned(c) } else { *self.at.add(i) = c as u8 }
        }
    }
}

#[derive(Default)]
struct Spec {
    suppress: bool,
    /// `None`: no limit.
    width: Option<u32>,
    shorts: u32,
    long: bool,
    long_double: bool,
    wide: bool,
    double: bool,
}

/// `[...]`: the characters listed.
struct Set {
    bits: Vec<u64>,
    invert: bool,
}

impl Set {
    fn add(&mut self, a: u16, b: u16) {
        for c in a.min(b)..=a.max(b) {
            self.bits[usize::from(c / 64)] |= 1 << (c % 64);
        }
    }

    fn has(&self, c: u16) -> bool {
        // Outside a narrow set, after a number, a char is neither in it nor out of it.
        self.bits.get(usize::from(c / 64)).is_some_and(|bits| (bits >> (c % 64) & 1 == 1) != self.invert)
    }
}

impl Spec {
    fn take_width(&mut self) {
        self.width = self.width.map(|width| width.saturating_sub(1));
    }

    fn more(&self) -> bool {
        self.width != Some(0)
    }

    fn integer<U: Out>(&mut self, input: &mut Input<U>, args: &mut Arguments, conversion: u8) -> Read {
        let mut base = match conversion {
            b'p' | b'P' | b'x' | b'X' => 16,
            b'o' => 8,
            b'i' => 0,
            _ => 10,
        };
        self.double |= matches!(conversion, b'p' | b'P');
        input.skip_space();
        let negative = input.next == u16::from(b'-');
        if negative || input.next == u16::from(b'+') {
            input.step();
            self.take_width();
        }
        let mut found = false;
        let zero = u16::from(b'0');
        if self.more() && input.next == zero && !matches!(conversion, b'p' | b'P') {
            input.step();
            self.take_width();
            found = true;
            if self.more() && (input.next == u16::from(b'x') || input.next == u16::from(b'X')) {
                if base == 0 {
                    base = 16;
                }
                if base == 16 {
                    input.step();
                    self.take_width();
                    found = false;
                }
            } else if base == 0 {
                base = 8;
            }
        }
        if base == 0 {
            base = 10;
        }
        let mut value = 0u64;
        while self.more()
            && let Some(digit) = u8::try_from(input.next).ok().and_then(|c| char::from(c).to_digit(base))
        {
            value = value.wrapping_mul(base.into()).wrapping_add(digit.into());
            input.step();
            self.take_width();
            found = true;
        }
        if !found {
            return Read::Nothing;
        }
        if self.suppress {
            return Read::Matched;
        }
        let value = if negative { value.wrapping_neg() } else { value };
        let out = args.next() as *mut u8;
        // SAFETY: the caller's, of the size the format says.
        unsafe {
            match self.shorts {
                _ if self.double => out.cast::<u64>().write_unaligned(value),
                _ if self.long => out.cast::<u32>().write_unaligned(value as u32),
                1 => out.cast::<u16>().write_unaligned(value as u16),
                2 => out.write(value as u8),
                _ => out.cast::<u32>().write_unaligned(value as u32),
            }
        }
        Read::Value
    }

    fn float<U: Out>(&mut self, input: &mut Input<U>, args: &mut Arguments, stored: c_int) -> Read {
        input.skip_space();
        if input.next == 0 {
            return Read::Nothing;
        }
        // The one ahead is among them.
        let text_left = input.length.wrapping_sub(input.taken).wrapping_add(1);
        let left = match self.width {
            Some(width) => Some(text_left.min(width as usize)),
            None => Some(text_left).filter(|&left| left <= i32::MAX as usize),
        };
        let next = input.next;
        let mut from = Float { input, left, read: 0, current: 0, given_back: next, failed: false };
        let number = read_number(&mut from);
        let Float { read, current, failed, .. } = from;
        if failed && stored == 0 {
            return Read::Return(-1);
        }
        if failed || read == 0 {
            return Read::Nothing;
        }
        input.taken += read;
        input.next = current;
        if self.suppress {
            return Read::Matched;
        }
        let out = args.next() as *mut u8;
        // SAFETY: the caller's, of the size the format says.
        unsafe {
            if self.long || self.long_double {
                out.cast::<f64>().write_unaligned(number.value);
            } else {
                out.cast::<f32>().write_unaligned(number.value as f32);
            }
        }
        Read::Value
    }

    /// The buffer of a text conversion, null when nothing is stored.
    fn buffer(&self, args: &mut Arguments, wide: bool, secure: bool) -> Text {
        if self.suppress {
            return Text { at: std::ptr::null_mut(), wide, size: u32::MAX };
        }
        let at = args.next() as *mut u8;
        Text { at, wide, size: if secure { args.next() as u32 } else { u32::MAX } }
    }

    fn word<U: Out>(&mut self, input: &mut Input<U>, text: &Text, stored: c_int) -> Read {
        input.skip_space();
        let mut n = 0;
        while self.more() && input.next != 0 && !space::<U>(input.next) {
            text.write(n, input.next);
            n += 1;
            if !self.suppress && n >= text.size as usize {
                text.write(0, 0);
                return Read::Return(stored);
            }
            input.step();
            self.take_width();
        }
        if n == 0 {
            return if input.next == 0 && stored == 0 { Read::Return(-1) } else { Read::Nothing };
        }
        text.write(n, 0);
        if self.suppress { Read::Matched } else { Read::Value }
    }

    fn characters<U: Out>(&mut self, input: &mut Input<U>, text: &Text, stored: c_int) -> Read {
        let width = self.width.unwrap_or(1);
        let mut n = 0;
        while n < width as usize && input.next != 0 {
            if !self.suppress && n >= text.size as usize {
                text.write(0, 0);
                return Read::Return(stored);
            }
            text.write(n, input.next);
            n += 1;
            input.step();
        }
        match n {
            0 => Read::Nothing,
            _ if self.suppress => Read::Matched,
            _ => Read::Value,
        }
    }

    fn listed<U: Out>(&mut self, input: &mut Input<U>, text: &Text, set: &Set, stored: c_int) -> Read {
        let mut n = 0;
        while self.more() && input.next != 0 && set.has(input.next) {
            text.write(n, input.next);
            n += 1;
            input.step();
            self.take_width();
            if !self.suppress && n >= text.size as usize {
                text.write(0, 0);
                return Read::Return(stored);
            }
        }
        text.write(n, 0);
        match n {
            0 => Read::Nothing,
            _ if self.suppress => Read::Matched,
            _ => Read::Value,
        }
    }
}

unsafe fn scan<U: Out>(options: u64, text: *const U, length: usize, format: *const U, mut args: Arguments) -> c_int {
    in_use();
    let secure = options & SECURE != 0;
    let mut p = format;
    // SAFETY: reads the format up to its NUL.
    let code = |p: *const U, i: usize| unsafe { *p.add(i) }.code();
    let peek = |p: *const U, i: usize| u8::try_from(code(p, i)).unwrap_or(0xff);
    if code(p, 0) == 0 {
        return 0;
    }
    let mut input = Input { at: text, taken: 0, length, next: 0 };
    input.step();
    if input.next == 0 {
        return -1;
    }
    let mut stored = 0;
    while code(p, 0) != 0 {
        if space::<U>(code(p, 0)) {
            input.skip_space();
            p = p.wrapping_add(1);
            continue;
        }
        if peek(p, 0) != b'%' {
            if input.next != code(p, 0) {
                break;
            }
            input.step();
            p = p.wrapping_add(1);
            continue;
        }
        p = p.wrapping_add(1);
        let mut spec = Spec::default();
        if peek(p, 0) == b'*' {
            spec.suppress = true;
            p = p.wrapping_add(1);
        }
        let mut width = 0u32;
        loop {
            match peek(p, 0) {
                digit @ b'0'..=b'9' => width = width.wrapping_mul(10).wrapping_add(u32::from(digit - b'0')),
                b'h' => spec.shorts += 1,
                b'l' => {
                    spec.long = true;
                    if peek(p, 1) == b'l' {
                        spec.double = true;
                        p = p.wrapping_add(1);
                    }
                }
                b'j' | b'z' => spec.double = true,
                b'w' => spec.wide = true,
                b'L' => spec.long_double = true,
                b'I' if peek(p, 1) == b'3' && peek(p, 2) == b'2' => p = p.wrapping_add(2),
                b'I' => {
                    spec.double = true;
                    if peek(p, 1) == b'6' && peek(p, 2) == b'4' {
                        p = p.wrapping_add(2);
                    }
                }
                _ => break,
            }
            p = p.wrapping_add(1);
        }
        // Negative, after an overflow, is no limit in Wine either.
        spec.width = Some(width).filter(|&width| width != 0 && width <= i32::MAX as u32);
        let conversion = peek(p, 0);
        let read = match conversion {
            b'p' | b'P' | b'x' | b'X' | b'o' | b'u' | b'd' | b'i' => spec.integer(&mut input, &mut args, conversion),
            b'e'..=b'g' | b'E' | b'G' => spec.float(&mut input, &mut args, stored),
            b's' | b'S' | b'c' | b'C' => {
                let capital = conversion.is_ascii_uppercase();
                let wide = spec.wide || spec.long || spec.shorts == 0 && U::WIDE != capital;
                let text = spec.buffer(&mut args, wide, secure);
                if matches!(conversion, b's' | b'S') {
                    spec.word(&mut input, &text, stored)
                } else {
                    spec.characters(&mut input, &text, stored)
                }
            }
            b'n' => {
                if !spec.suppress {
                    // SAFETY: the caller's.
                    unsafe { *(args.next() as *mut c_int) = (input.taken - 1) as c_int };
                }
                Read::Matched
            }
            b'[' => {
                let text = spec.buffer(&mut args, U::WIDE, secure);
                let mut set = Set { bits: vec![0; if U::WIDE { 1024 } else { 4 }], invert: false };
                p = p.wrapping_add(1);
                if peek(p, 0) == b'^' {
                    set.invert = true;
                    p = p.wrapping_add(1);
                }
                if peek(p, 0) == b']' {
                    set.add(b']'.into(), b']'.into());
                    p = p.wrapping_add(1);
                }
                while !matches!(peek(p, 0), 0 | b']') {
                    if peek(p, 1) == b'-' && !matches!(peek(p, 2), 0 | b']') {
                        set.add(code(p, 0), code(p, 2));
                        p = p.wrapping_add(2);
                    } else {
                        set.add(code(p, 0), code(p, 0));
                    }
                    p = p.wrapping_add(1);
                }
                spec.listed(&mut input, &text, &set, stored)
            }
            0 => return stored,
            _ => {
                input.skip_space();
                if input.next == code(p, 0) {
                    input.step();
                    Read::Matched
                } else {
                    Read::Nothing
                }
            }
        };
        match read {
            Read::Value => stored += 1,
            Read::Matched => {}
            Read::Nothing => break,
            Read::Return(result) => return result,
        }
        if code(p, 0) == 0 {
            // A `[` without its end.
            break;
        }
        p = p.wrapping_add(1);
    }
    stored
}

#[unsafe(export_name = "pw32___stdio_common_vsscanf")]
pub unsafe extern "win64" fn vsscanf(
    options: u64,
    text: *const u8,
    length: usize,
    format: *const u8,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { scan(options, text, length, format, Arguments(args)) }
}

#[unsafe(export_name = "pw32___stdio_common_vswscanf")]
pub unsafe extern "win64" fn vswscanf(
    options: u64,
    text: *const u16,
    length: usize,
    format: *const u16,
    _locale: usize,
    args: *const u64,
) -> c_int {
    // SAFETY: the caller's.
    unsafe { scan(options, text, length, format, Arguments(args)) }
}
