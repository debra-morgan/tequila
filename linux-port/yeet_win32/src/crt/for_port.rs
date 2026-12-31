//! What port.dll imports from the C runtime and the title doesn't, for a Linux process that maps
//! port.dll as it is (notes/native-loader.md).

use std::ffi::c_int;

use super::{EILSEQ, ERANGE, printf, set_errno};

macro_rules! rounding {
    ($($name:ident: $float:ty => $method:ident;)+) => {
        $(pub extern "win64" fn $name(x: $float) -> $float {
            x.$method()
        })+
    };
}

rounding! {
    ceil: f64 => ceil;
    floor: f64 => floor;
    floorf: f32 => floor;
    round: f64 => round;
    roundf: f32 => round;
    trunc: f64 => trunc;
    truncf: f32 => trunc;
    // The rounding mode is always to nearest: nothing in the process changes it.
    rint: f64 => round_ties_even;
    rintf: f32 => round_ties_even;
}

pub extern "win64" fn fma(x: f64, y: f64, z: f64) -> f64 {
    x.mul_add(y, z)
}

pub extern "win64" fn fmaf(x: f32, y: f32, z: f32) -> f32 {
    x.mul_add(y, z)
}

pub extern "win64" fn hypot(x: f64, y: f64) -> f64 {
    let long = libm::hypot(x, y);
    if long.is_infinite() && x.is_finite() && y.is_finite() {
        set_errno(ERANGE);
    }
    long
}

/// In the "C" locale a byte is a character.
///
/// # Safety
/// `out` is null or writable; `text` is null or holds `len` bytes.
pub unsafe extern "win64" fn mbrtowc(out: *mut u16, text: *const u8, len: usize, _state: *mut c_int) -> usize {
    if text.is_null() {
        return 0;
    }
    if len == 0 {
        return -2_isize as usize;
    }
    // SAFETY: at least one byte; the caller's promise.
    let c = unsafe { *text };
    if !out.is_null() {
        // SAFETY: not null; the caller's promise.
        unsafe { *out = c.into() };
    }
    usize::from(c != 0)
}

/// # Safety
/// `out` is null or writable.
pub unsafe extern "win64" fn wcrtomb(out: *mut u8, c: u16, _state: *mut c_int) -> usize {
    if out.is_null() {
        return 1;
    }
    let Ok(c) = u8::try_from(c) else {
        set_errno(EILSEQ);
        return usize::MAX;
    };
    // SAFETY: not null; the caller's promise.
    unsafe { *out = c };
    1
}

/// `format` with `args`, one in every 8 bytes, into `len` bytes with a NUL; how much of it is text.
///
/// # Safety
/// `out` has room for `len` bytes, more than none; `format` is NUL-terminated and `args` fit it.
pub unsafe fn format_into(out: *mut u8, len: usize, format: *const u8, args: *const u64) -> usize {
    const STANDARD_SNPRINTF: u64 = 2;
    // SAFETY: the caller's promise.
    let whole = unsafe { printf::vsprintf(STANDARD_SNPRINTF, out, len, format, 0, args) };
    // Less than none: a bad format, and what came before it stands.
    usize::try_from(whole).unwrap_or(0).min(len - 1)
}

#[cfg(test)]
mod tests {
    use super::super::linux::export;
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// port.dll's names, as its import table spells them.
    macro_rules! import {
        ($name:literal, $kind:ty) => {
            // SAFETY: the type C gives the function of that name.
            unsafe { std::mem::transmute::<usize, $kind>(export($name).expect($name)) }
        };
    }

    #[test]
    fn memory_and_searches() {
        type Move = unsafe extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8;
        type Compare = unsafe extern "win64" fn(*const u8, *const u8, usize) -> c_int;
        type Find = unsafe extern "win64" fn(*const u8, c_int) -> *const u8;
        let (memcpy, memmove, memcmp) = (import!("memcpy", Move), import!("memmove", Move), import!("memcmp", Compare));
        let (strchr, strrchr) = (import!("strchr", Find), import!("strrchr", Find));
        let wcsrchr = import!("wcsrchr", unsafe extern "win64" fn(*const u16, u16) -> *const u16);
        for len in [0, 1, 7, 16, 33, 129, 5000] {
            let from: Vec<u8> = (0..len + 8).map(|i| (i * 7) as u8).collect();
            let mut to = vec![0; len + 8];
            // SAFETY: `len` bytes from inside each, overlapping where `memmove` allows it.
            unsafe {
                assert_eq!(memcpy(to.as_mut_ptr(), from.as_ptr(), len), to.as_mut_ptr());
                assert_eq!((&to[..len], &to[len..]), (&from[..len], &[0; 8][..]));
                for (forward, back) in [(8, 0), (0, 8)] {
                    let mut moved = from.clone();
                    memmove(moved.as_mut_ptr().add(forward), moved.as_ptr().add(back), len);
                    assert_eq!(moved[forward..forward + len], from[back..back + len]);
                }
                assert_eq!(memcmp(to.as_ptr(), from.as_ptr(), len), 0);
                if len > 0 {
                    to[len - 1] ^= 1;
                    assert_ne!(memcmp(to.as_ptr(), from.as_ptr(), len), 0);
                }
            }
        }
        // SAFETY: NUL-terminated strings.
        unsafe {
            let text = c"a/b/c".as_ptr().cast::<u8>();
            assert_eq!((strchr(text, 47), strrchr(text, 47)), (text.add(1), text.add(3)));
            assert_eq!((strchr(text, 0), strchr(text, 120)), (text.add(5), std::ptr::null()));
            // Characters of two bytes: U+2F2F is no slash, nor is U+012F.
            let text = wide("a/b\u{2f2f}\u{12f}");
            assert_eq!(wcsrchr(text.as_ptr(), 0x2f), text.as_ptr().add(1));
        }
    }

    #[test]
    fn numbers() {
        assert_eq!((round(2.5), rint(2.5), rintf(-3.5), trunc(-1.9), floor(-1.1)), (3.0, 2.0, -4.0, -1.0, -2.0));
        assert_eq!((hypot(3.0, 4.0), fma(2.0, 3.0, 4.0)), (5.0, 10.0));
        let wcstoul = import!("wcstoul", unsafe extern "win64" fn(*const u16, *mut *const u16, c_int) -> u32);
        let read = |text: &str, base| {
            let text = wide(text);
            // SAFETY: a NUL-terminated string.
            unsafe { wcstoul(text.as_ptr(), std::ptr::null_mut(), base) }
        };
        assert_eq!((read("409", 16), read(" -1", 10), read("4294967296", 10)), (0x409, u32::MAX, u32::MAX));
        let mut c = 0;
        let mut b = 0;
        // SAFETY: one byte, and locals.
        unsafe {
            assert_eq!((mbrtowc(&mut c, [0xe9].as_ptr(), 1, std::ptr::null_mut()), c), (1, 0xe9));
            assert_eq!((wcrtomb(&mut b, c, std::ptr::null_mut()), b), (1, 0xe9));
            assert_eq!(wcrtomb(&mut b, 0x100, std::ptr::null_mut()), usize::MAX);
        }
    }
}
