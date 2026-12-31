//! Text the C runtime is given, and the functions on text and numbers that
//! rust/yeet_win32/src/crt doesn't have, as the title's exe doesn't import them.

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::ptr::null_mut;

use crate::error::{refuse, set_host_errno};
use crate::heap::malloc;

pub(crate) trait Text: Copy + PartialEq + 'static {
    fn from_wide(unit: u16) -> Self;
    fn encode(text: &str) -> Vec<Self>;
    fn decode(text: &[Self]) -> String;
}

impl Text for u8 {
    fn from_wide(unit: u16) -> Self {
        unit as u8
    }

    fn encode(text: &str) -> Vec<Self> {
        text.as_bytes().to_vec()
    }

    fn decode(text: &[Self]) -> String {
        String::from_utf8_lossy(text).into_owned()
    }
}

impl Text for u16 {
    fn from_wide(unit: u16) -> Self {
        unit
    }

    fn encode(text: &str) -> Vec<Self> {
        text.encode_utf16().collect()
    }

    fn decode(text: &[Self]) -> String {
        String::from_utf16_lossy(text)
    }
}

/// # Safety
/// `text` is NUL-terminated.
pub(crate) unsafe fn text_len<T: Text>(text: *const T) -> usize {
    // SAFETY: the caller's promise: every unit up to the NUL is readable.
    unsafe { bounded_len(text, usize::MAX) }
}

/// # Safety
/// `text` is readable up to its NUL or `max` characters.
unsafe fn bounded_len<T: Text>(text: *const T, max: usize) -> usize {
    // SAFETY: the caller's promise; nothing after the NUL is read.
    (0..max).find(|&i| unsafe { *text.add(i) } == T::from_wide(0)).unwrap_or(max)
}

/// `None` for null; what is not valid text is replaced.
///
/// # Safety
/// `text` is null or NUL-terminated.
pub(crate) unsafe fn wide_string(text: *const u16) -> Option<String> {
    // SAFETY: not null; the caller's promise.
    (!text.is_null()).then(|| u16::decode(unsafe { std::slice::from_raw_parts(text, text_len(text)) }))
}

/// As [`wide_string`]. The bytes are taken as UTF-8: there are no code pages here.
///
/// # Safety
/// As [`wide_string`].
pub(crate) unsafe fn narrow_string(text: *const c_char) -> Option<String> {
    // SAFETY: not null; the caller's promise.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}

/// `strnlen`, and as `__strncnt` the characters of a "C" locale string, which are its bytes.
///
/// # Safety
/// As [`bounded_len`].
unsafe extern "win64" fn strnlen(text: *const u8, max: usize) -> usize {
    // SAFETY: the caller's promise.
    unsafe { bounded_len(text, max) }
}

/// # Safety
/// As [`bounded_len`].
unsafe extern "win64" fn wcsnlen(text: *const u16, max: usize) -> usize {
    // SAFETY: the caller's promise.
    unsafe { bounded_len(text, max) }
}

/// # Safety
/// `to` is null or holds `size` characters; `from` is null or NUL-terminated.
unsafe extern "win64" fn wcscpy_s(to: *mut u16, size: usize, from: *const u16) -> c_int {
    if to.is_null() || size == 0 {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    // SAFETY: the caller's promise; the text and its NUL are copied only if they fit.
    unsafe {
        if from.is_null() {
            *to = 0;
            return refuse(libc::EINVAL, libc::EINVAL);
        }
        let length = bounded_len(from, size);
        if length == size {
            *to = 0;
            return refuse(libc::ERANGE, libc::ERANGE);
        }
        std::ptr::copy(from, to, length + 1);
    }
    0
}

/// A block the caller frees.
///
/// # Safety
/// `text` is null or NUL-terminated.
unsafe extern "win64" fn _wcsdup(text: *const u16) -> *mut u16 {
    if text.is_null() {
        return null_mut();
    }
    // SAFETY: the caller's promise, and a new block of the size copied.
    unsafe {
        let length = text_len(text) + 1;
        let copy = malloc(length * 2).cast::<u16>();
        if !copy.is_null() {
            std::ptr::copy_nonoverlapping(text, copy, length);
        }
        copy
    }
}

/// # Safety
/// `text` is null or a writable NUL-terminated string, `delimiters` is NUL-terminated, and `context`
/// is where the last call for this string left off.
unsafe extern "win64" fn wcstok_s(text: *mut u16, delimiters: *const u16, context: *mut *mut u16) -> *mut u16 {
    // SAFETY: read only when not null; the caller's promise.
    if delimiters.is_null() || context.is_null() || (text.is_null() && unsafe { (*context).is_null() }) {
        return refuse(libc::EINVAL, null_mut());
    }
    // SAFETY: the caller's promise; nothing past the NUL is touched.
    unsafe {
        let delimiters = std::slice::from_raw_parts(delimiters, text_len(delimiters));
        let mut at = if text.is_null() { *context } else { text };
        while *at != 0 && delimiters.contains(&*at) {
            at = at.add(1);
        }
        let token = at;
        while *at != 0 && !delimiters.contains(&*at) {
            at = at.add(1);
        }
        let found = at != token;
        if *at != 0 {
            *at = 0;
            at = at.add(1);
        }
        *context = at;
        if found { token } else { null_mut() }
    }
}

/// In the "C" locale a wide character up to 255 is that byte, and no other is one.
///
/// # Safety
/// `to` is null or holds `size` bytes; `from` is null or NUL-terminated.
unsafe extern "win64" fn wcstombs(to: *mut u8, from: *const u16, size: usize) -> usize {
    if from.is_null() {
        return refuse(libc::EINVAL, usize::MAX);
    }
    let room = if to.is_null() { usize::MAX } else { size };
    for i in 0..room {
        // SAFETY: the caller's promise: `from` is read up to its NUL, `to` written up to `size`.
        unsafe {
            let unit = *from.add(i);
            let Ok(byte) = u8::try_from(unit) else {
                set_host_errno(libc::EILSEQ);
                return usize::MAX;
            };
            if !to.is_null() {
                *to.add(i) = byte;
            }
            if byte == 0 {
                return i;
            }
        }
    }
    room
}

/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn rand_s(out: *mut c_uint) -> c_int {
    if out.is_null() {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    let mut value = 0u32;
    // SAFETY: four bytes of our own.
    if unsafe { libc::getrandom((&raw mut value).cast(), 4, 0) } != 4 {
        set_host_errno(libc::ENOMEM);
        return libc::ENOMEM;
    }
    // SAFETY: not null; the caller's promise.
    unsafe { *out = value };
    0
}

mod host {
    use std::ffi::c_int;

    unsafe extern "C" {
        pub safe fn ldexp(x: f64, exponent: c_int) -> f64;
        pub fn frexp(x: f64, exponent: *mut c_int) -> f64;
    }
}

/// # Safety
/// `exponent` is writable.
unsafe extern "win64" fn frexp(x: f64, exponent: *mut c_int) -> f64 {
    // SAFETY: the caller's promise.
    unsafe { host::frexp(x, exponent) }
}

extern "win64" fn ldexp(x: f64, exponent: c_int) -> f64 {
    let scaled = host::ldexp(x, exponent);
    if x.is_finite() && x != 0.0 && (scaled.is_infinite() || scaled == 0.0) {
        set_host_errno(libc::ERANGE);
    }
    scaled
}

/// Each character one byte, which is the "C" locale; one past 0xFF is refused.
///
/// # Safety
/// `converted` is null or writable, `dst` null or `size` bytes, `src` null, NUL-terminated or `count`
/// characters.
unsafe extern "win64" fn wcstombs_s(
    converted: *mut usize,
    dst: *mut u8,
    size: usize,
    src: *const u16,
    count: usize,
) -> c_int {
    const TRUNCATE: usize = usize::MAX;
    const STRUNCATE: c_int = 80;
    let told = |n: usize| {
        if !converted.is_null() {
            // SAFETY: not null; the caller's promise.
            unsafe { converted.write(n) };
        }
    };
    told(0);
    if dst.is_null() != (size == 0) || src.is_null() {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    let emptied = || {
        if size > 0 {
            // SAFETY: `dst` has room for one.
            unsafe { dst.write(0) };
        }
    };
    // Cut to the buffer only if that was asked for; no text is read past what fits then.
    let most = if count == TRUNCATE && size > 0 { size } else { count };
    // SAFETY: the caller's promise.
    let text = unsafe { std::slice::from_raw_parts(src, bounded_len(src, most)) };
    let cut = count == TRUNCATE && size > 0 && text.len() == size;
    let text = if cut { &text[..size - 1] } else { text };
    let Some(bytes) = text.iter().map(|&unit| u8::try_from(unit).ok()).collect::<Option<Vec<u8>>>() else {
        emptied();
        set_host_errno(libc::EILSEQ);
        return crate::errno();
    };
    if size > 0 {
        if bytes.len() >= size {
            emptied();
            return refuse(libc::ERANGE, libc::ERANGE);
        }
        // SAFETY: shorter than `dst`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            dst.add(bytes.len()).write(0);
        }
    }
    told(bytes.len() + 1);
    if cut { STRUNCATE } else { 0 }
}

/// The process's variable, as `SetEnvironmentVariable` sees it. An empty value takes it away.
///
/// # Safety
/// `name` and `value` are null or NUL-terminated.
unsafe extern "win64" fn _putenv_s(name: *const c_char, value: *const c_char) -> c_int {
    // SAFETY: the caller's promise.
    let (Some(name), Some(value)) = (unsafe { (narrow_string(name), narrow_string(value)) }) else {
        return refuse(libc::EINVAL, libc::EINVAL);
    };
    let value = Some(value.as_str()).filter(|value| !value.is_empty());
    if name.contains('=') || !yeet_kernel32::set_variable(&name, value) {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    0
}

extern "win64" fn _isnan(x: f64) -> c_int {
    x.is_nan().into()
}

extern "win64" fn _dsign(x: f64) -> c_int {
    if x.is_sign_negative() { 0x8000 } else { 0 }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        wcstombs_s, _putenv_s, _isnan, _dsign, strnlen, wcsnlen, wcscpy_s, _wcsdup, wcstok_s, wcstombs, rand_s, frexp, ldexp;
        "__strncnt" => strnlen,
        // `long double` is `double`.
        "_ldsign" => _dsign,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn tokens() {
        let mut text = wide(",,a,bc");
        let delimiters = wide(",;");
        let mut context = null_mut();
        let mut found = Vec::new();
        // SAFETY: the strings above.
        unsafe {
            let mut token = wcstok_s(text.as_mut_ptr(), delimiters.as_ptr(), &mut context);
            while let Some(t) = wide_string(token) {
                found.push(t);
                token = wcstok_s(null_mut(), delimiters.as_ptr(), &mut context);
            }
        }
        assert_eq!(found, ["a", "bc"]);
    }

    #[test]
    fn wide_text_as_bytes() {
        let mut out = [7u8; 4];
        // SAFETY: the buffer and strings here.
        unsafe {
            assert_eq!(wcstombs(null_mut(), wide("abc").as_ptr(), 0), 3);
            assert_eq!(wcstombs(out.as_mut_ptr(), wide("abc").as_ptr(), 2), 2);
            assert_eq!(out, *b"ab\x07\x07");
            assert_eq!(wcstombs(out.as_mut_ptr(), wide("aЖ").as_ptr(), 4), usize::MAX);
        }
        assert_eq!(crate::errno(), 42);
    }

    #[test]
    fn wide_to_bytes_that_fit() {
        let run = |text: &str, size: usize, count: usize| {
            let (mut out, mut n) = ([b'#'; 8], 9);
            let to = if size == 0 { null_mut() } else { out.as_mut_ptr() };
            // SAFETY: buffers of the sizes given and a NUL-terminated string.
            let code = unsafe { wcstombs_s(&mut n, to, size, wide(text).as_ptr(), count) };
            (code, n, out)
        };
        assert_eq!(run("abc", 8, usize::MAX), (0, 4, *b"abc\0####"));
        assert_eq!(run("abc", 3, usize::MAX), (80, 3, *b"ab\0#####"));
        assert_eq!(run("abc", 8, 2), (0, 3, *b"ab\0#####"));
        assert_eq!(run("abc", 0, 0), (0, 1, *b"########"));
        assert_eq!(run("a\u{416}", 8, usize::MAX), (42, 0, *b"\0#######"));
    }

    #[test]
    fn a_variable_kernel32_sees() {
        // SAFETY: NUL-terminated strings.
        unsafe {
            assert_eq!(_putenv_s(c"Yeet_Ucrt".as_ptr(), c"1".as_ptr()), 0);
            assert_eq!(yeet_kernel32::variable("YEET_UCRT").as_deref(), Some("1"));
            assert_eq!(_putenv_s(c"yeet_ucrt".as_ptr(), c"".as_ptr()), 0);
        }
        assert_eq!(yeet_kernel32::variable("YEET_UCRT"), None);
        assert_eq!((_dsign(-0.0), _dsign(1.0), _isnan(f64::NAN)), (0x8000, 0, 1));
    }
}
