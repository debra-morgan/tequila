//! Strings, characters and `strtok` (Wine's dlls/msvcrt/{string,wcs,ctype}.c; the bounded copies
//! after PengVIn's crates/pengvin-win32/src/crt.rs). The scans read 16 bytes at a time.
//!
//! The C locale: the title never sets another, so letters are ASCII's.

use std::arch::x86_64::*;
use std::cell::Cell;
use std::ffi::c_int;

use super::memory::copy;
use super::{COMPARE_FAILED, EINVAL, ERANGE, STRUNCATE, TRUNCATE, invalid_parameter};

const BLOCK: usize = 16;

/// A string's units, with the 16-byte operations on them.
pub trait Unit: Copy + Eq + Ord {
    const NUL: Self;
    unsafe fn splat(self) -> __m128i;
    unsafe fn equal(a: __m128i, b: __m128i) -> __m128i;
    /// ASCII capitals made small.
    unsafe fn fold_block(block: __m128i) -> __m128i;
    fn fold(self) -> Self;
    fn value(self) -> c_int;
}

macro_rules! unit {
    ($t:ty, $signed:ty, $splat:ident, $equal:ident, $greater:ident, $sub:ident, $add:ident) => {
        impl Unit for $t {
            const NUL: Self = 0;
            #[inline(always)]
            unsafe fn splat(self) -> __m128i {
                // SAFETY: SSE2 is part of x86-64.
                unsafe { $splat(self as $signed) }
            }
            #[inline(always)]
            unsafe fn equal(a: __m128i, b: __m128i) -> __m128i {
                // SAFETY: SSE2.
                unsafe { $equal(a, b) }
            }
            #[inline(always)]
            unsafe fn fold_block(block: __m128i) -> __m128i {
                // 'A'..='Z' to the lowest 26 signed values.
                let base = (b'A' as $t).wrapping_sub(<$signed>::MIN as $t);
                // SAFETY: SSE2.
                unsafe {
                    let moved = $sub(block, $splat(base as $signed));
                    let capital = $greater($splat(<$signed>::MIN + 26), moved);
                    $add(block, _mm_and_si128(capital, $splat(0x20)))
                }
            }
            #[inline(always)]
            fn fold(self) -> Self {
                if self.wrapping_sub(b'A' as $t) < 26 { self + 0x20 } else { self }
            }
            #[inline(always)]
            fn value(self) -> c_int {
                self as c_int
            }
        }
    };
}
unit!(u8, i8, _mm_set1_epi8, _mm_cmpeq_epi8, _mm_cmpgt_epi8, _mm_sub_epi8, _mm_add_epi8);
unit!(u16, i16, _mm_set1_epi16, _mm_cmpeq_epi16, _mm_cmpgt_epi16, _mm_sub_epi16, _mm_add_epi16);

/// The index of the first unit `hit` marks, looking at whole aligned blocks, which never reach
/// into another page. `hit` must mark the NUL. The index may be of a unit past it.
#[inline(always)]
unsafe fn scan<U: Unit>(s: *const U, hit: impl Fn(__m128i) -> __m128i) -> usize {
    let size = size_of::<U>();
    let start = s.addr();
    if start % size != 0 {
        // SAFETY: the caller's string.
        return unsafe { scan_odd(s, &hit) };
    }
    let mut block = s.cast::<__m128i>().wrapping_byte_sub(start % BLOCK);
    // SAFETY: an aligned block with a unit of the string in it is readable.
    let mut mask = unsafe { _mm_movemask_epi8(hit(_mm_load_si128(block))) } as u32 >> (start % BLOCK);
    if mask != 0 {
        return mask.trailing_zeros() as usize / size;
    }
    loop {
        block = block.wrapping_add(1);
        // SAFETY: as above: nothing before it ended the string.
        mask = unsafe { _mm_movemask_epi8(hit(_mm_load_si128(block))) } as u32;
        if mask != 0 {
            return (block.addr() - start + mask.trailing_zeros() as usize) / size;
        }
    }
}

/// A wide string at an odd address.
#[cold]
unsafe fn scan_odd<U: Unit>(s: *const U, hit: &impl Fn(__m128i) -> __m128i) -> usize {
    let mut n = 0;
    loop {
        // SAFETY: a unit at a time up to the hit; `hit` sees it in the lowest place.
        let found = unsafe { hit(s.add(n).read_unaligned().splat()) };
        // SAFETY: SSE2.
        if unsafe { _mm_movemask_epi8(found) } & 1 != 0 {
            return n;
        }
        n += 1;
    }
}

/// `strlen`, `wcslen`.
#[inline(always)]
pub unsafe fn length<U: Unit>(s: *const U) -> usize {
    // SAFETY: the caller's NUL-terminated string.
    unsafe { scan(s, |b| U::equal(b, _mm_setzero_si128())) }
}

/// The length, at most `max`; reads nothing past that.
pub unsafe fn bounded_length<U: Unit>(s: *const U, max: usize) -> usize {
    let mut n = 0;
    // SAFETY: below `max` and before the NUL.
    while n < max && unsafe { s.add(n).read_unaligned() } != U::NUL {
        n += 1;
    }
    n
}

/// The first index below `max` where the strings differ or end, else `max`. Reads 16 bytes only
/// where they stay in the pages of the two units to be read anyway.
#[inline(always)]
unsafe fn first_difference<U: Unit, const FOLD: bool>(a: *const U, b: *const U, max: usize) -> usize {
    const PAGE: usize = 4096;
    let size = size_of::<U>();
    let mut n = 0;
    while n < max {
        let (pa, pb) = (a.wrapping_add(n), b.wrapping_add(n));
        if pa.addr() % PAGE <= PAGE - BLOCK && pb.addr() % PAGE <= PAGE - BLOCK {
            // SAFETY: inside the pages of units both strings have.
            let mask = unsafe {
                let (mut x, mut y) = (_mm_loadu_si128(pa.cast()), _mm_loadu_si128(pb.cast()));
                let end = U::equal(x, _mm_setzero_si128());
                if FOLD {
                    (x, y) = (U::fold_block(x), U::fold_block(y));
                }
                _mm_movemask_epi8(_mm_andnot_si128(end, U::equal(x, y))) as u32 ^ 0xffff
            };
            if mask != 0 {
                return (n + mask.trailing_zeros() as usize / size).min(max);
            }
            n += BLOCK / size;
            continue;
        }
        // SAFETY: neither string ended before `n`.
        let (x, y) = unsafe { (pa.read_unaligned(), pb.read_unaligned()) };
        let same = if FOLD { x.fold() == y.fold() } else { x == y };
        if !same || x == U::NUL {
            return n;
        }
        n += 1;
    }
    max
}

/// -1, 0 or 1.
#[inline(always)]
unsafe fn compare<U: Unit>(a: *const U, b: *const U, max: usize) -> c_int {
    // SAFETY: the caller's strings.
    unsafe {
        let n = first_difference::<U, false>(a, b, max);
        if n == max { 0 } else { a.add(n).read_unaligned().cmp(&b.add(n).read_unaligned()) as c_int }
    }
}

/// The difference of the first units that differ, capitals as small letters.
#[inline(always)]
unsafe fn compare_folded<U: Unit>(a: *const U, b: *const U, max: usize) -> c_int {
    // SAFETY: the caller's strings.
    unsafe {
        let n = first_difference::<U, true>(a, b, max);
        if n == max {
            return 0;
        }
        a.add(n).read_unaligned().fold().value() - b.add(n).read_unaligned().fold().value()
    }
}

#[unsafe(export_name = "pw32_strlen")]
pub unsafe extern "win64" fn strlen(s: *const u8) -> usize {
    // SAFETY: the caller's.
    unsafe { length(s) }
}

#[unsafe(export_name = "pw32_wcslen")]
pub unsafe extern "win64" fn wcslen(s: *const u16) -> usize {
    // SAFETY: the caller's.
    unsafe { length(s) }
}

#[unsafe(export_name = "pw32_strcmp")]
pub unsafe extern "win64" fn strcmp(a: *const u8, b: *const u8) -> c_int {
    // SAFETY: the caller's.
    unsafe { compare(a, b, usize::MAX) }
}

#[unsafe(export_name = "pw32_strncmp")]
pub unsafe extern "win64" fn strncmp(a: *const u8, b: *const u8, max: usize) -> c_int {
    // SAFETY: the caller's.
    unsafe { compare(a, b, max) }
}

#[unsafe(export_name = "pw32_wcscmp")]
pub unsafe extern "win64" fn wcscmp(a: *const u16, b: *const u16) -> c_int {
    // SAFETY: the caller's.
    unsafe { compare(a, b, usize::MAX) }
}

/// In the C locale the same as `wcscmp`.
#[unsafe(export_name = "pw32_wcscoll")]
pub unsafe extern "win64" fn wcscoll(a: *const u16, b: *const u16) -> c_int {
    // SAFETY: the caller's.
    unsafe { compare(a, b, usize::MAX) }
}

#[unsafe(export_name = "pw32__wcsicoll")]
pub unsafe extern "win64" fn wcsicoll(a: *const u16, b: *const u16) -> c_int {
    // SAFETY: the caller's.
    unsafe { compare_folded(a, b, usize::MAX) }
}

#[unsafe(export_name = "pw32__wcsnicmp")]
pub unsafe extern "win64" fn wcsnicmp(a: *const u16, b: *const u16, max: usize) -> c_int {
    if max == 0 {
        return 0;
    }
    if a.is_null() || b.is_null() {
        invalid_parameter(EINVAL);
        return COMPARE_FAILED;
    }
    // SAFETY: the caller's.
    unsafe { compare_folded(a, b, max) }
}

#[unsafe(export_name = "pw32__strnicmp")]
pub unsafe extern "win64" fn strnicmp(a: *const u8, b: *const u8, max: usize) -> c_int {
    if max == 0 {
        return 0;
    }
    if a.is_null() || b.is_null() || max > c_int::MAX as usize {
        invalid_parameter(EINVAL);
        return COMPARE_FAILED;
    }
    // SAFETY: the caller's.
    unsafe { compare_folded(a, b, max) }
}

#[unsafe(export_name = "pw32__stricmp")]
pub unsafe extern "win64" fn stricmp(a: *const u8, b: *const u8) -> c_int {
    // SAFETY: the caller's.
    unsafe { strnicmp(a, b, c_int::MAX as usize) }
}

#[unsafe(export_name = "pw32_strchr")]
pub unsafe extern "win64" fn strchr(s: *const u8, c: c_int) -> *const u8 {
    let c = c as u8;
    // SAFETY: the caller's string; the found index is at most its NUL.
    unsafe {
        let wanted = c.splat();
        let n = scan(s, |b| _mm_or_si128(u8::equal(b, _mm_setzero_si128()), u8::equal(b, wanted)));
        if *s.add(n) == c { s.add(n) } else { std::ptr::null() }
    }
}

/// The last `c`, which may be the NUL.
#[inline(always)]
unsafe fn last<U: Unit>(mut s: *const U, c: U) -> *const U {
    let mut found = std::ptr::null();
    // SAFETY: the caller's string; every scan starts at a unit of it.
    unsafe {
        let wanted = c.splat();
        loop {
            s = s.add(scan(s, |b| _mm_or_si128(U::equal(b, _mm_setzero_si128()), U::equal(b, wanted))));
            let at = s.read_unaligned();
            if at == c {
                found = s;
            }
            if at == U::NUL {
                return found;
            }
            s = s.add(1);
        }
    }
}

#[unsafe(export_name = "pw32_strrchr")]
pub unsafe extern "win64" fn strrchr(s: *const u8, c: c_int) -> *const u8 {
    // SAFETY: the caller's.
    unsafe { last(s, c as u8) }
}

#[unsafe(export_name = "pw32_wcsrchr")]
pub unsafe extern "win64" fn wcsrchr(s: *const u16, c: u16) -> *const u16 {
    // SAFETY: the caller's.
    unsafe { last(s, c) }
}

#[unsafe(export_name = "pw32_strstr")]
pub unsafe extern "win64" fn strstr(s: *const u8, wanted: *const u8) -> *const u8 {
    // SAFETY: the caller's strings.
    unsafe {
        let first = *wanted;
        if first == 0 {
            return s;
        }
        let rest = wanted.add(1);
        let rest_length = length(rest);
        let mut at = strchr(s, c_int::from(first));
        while !at.is_null() {
            let n = first_difference::<u8, false>(at.add(1), rest, rest_length);
            if n == rest_length {
                return at;
            }
            // A NUL there: what is left is shorter than `wanted`.
            if *at.add(1 + n) == 0 {
                break;
            }
            at = strchr(at.add(1), c_int::from(first));
        }
    }
    std::ptr::null()
}

/// The bytes of a string as a set.
struct ByteSet([bool; 256]);

impl ByteSet {
    unsafe fn new(mut s: *const u8) -> Self {
        let mut set = [false; 256];
        // SAFETY: the caller's string.
        while let c @ 1.. = unsafe { *s } {
            set[c as usize] = true;
            s = s.wrapping_add(1);
        }
        Self(set)
    }

    /// Past the bytes that are in the set (`IN`) or are not.
    unsafe fn skip<const IN: bool>(&self, mut s: *const u8) -> *const u8 {
        // SAFETY: the caller's string, up to its NUL.
        while let c @ 1.. = unsafe { *s } {
            if self.0[c as usize] != IN {
                break;
            }
            s = s.wrapping_add(1);
        }
        s
    }
}

#[unsafe(export_name = "pw32_strcspn")]
pub unsafe extern "win64" fn strcspn(s: *const u8, reject: *const u8) -> usize {
    // SAFETY: the caller's.
    unsafe { ByteSet::new(reject).skip::<false>(s).addr() - s.addr() }
}

#[unsafe(export_name = "pw32_strpbrk")]
pub unsafe extern "win64" fn strpbrk(s: *const u8, accept: *const u8) -> *const u8 {
    // SAFETY: the caller's.
    unsafe {
        let found = ByteSet::new(accept).skip::<false>(s);
        if *found == 0 { std::ptr::null() } else { found }
    }
}

/// The next token from `s`, and where the one after it starts.
unsafe fn token(s: *mut u8, delimiters: *const u8) -> (*mut u8, *mut u8) {
    // SAFETY: the caller's strings; `s` is writable.
    unsafe {
        let set = ByteSet::new(delimiters);
        let start = set.skip::<true>(s).cast_mut();
        if *start == 0 {
            return (std::ptr::null_mut(), start);
        }
        let mut next = set.skip::<false>(start.add(1)).cast_mut();
        if *next != 0 {
            *next = 0;
            next = next.add(1);
        }
        (start, next)
    }
}

thread_local!(static NEXT_TOKEN: Cell<*mut u8> = const { Cell::new(std::ptr::null_mut()) });

#[unsafe(export_name = "pw32_strtok")]
pub unsafe extern "win64" fn strtok(s: *mut u8, delimiters: *const u8) -> *mut u8 {
    let s = if s.is_null() { NEXT_TOKEN.get() } else { s };
    if s.is_null() {
        return s;
    }
    // SAFETY: the caller's.
    let (found, next) = unsafe { token(s, delimiters) };
    NEXT_TOKEN.set(next);
    found
}

#[unsafe(export_name = "pw32_strtok_s")]
pub unsafe extern "win64" fn strtok_s(
    s: *mut u8,
    delimiters: *const u8,
    context: *mut *mut u8,
) -> *mut u8 {
    // SAFETY: the caller's context.
    if delimiters.is_null() || context.is_null() || s.is_null() && unsafe { *context }.is_null() {
        invalid_parameter(EINVAL);
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's strings and context.
    unsafe {
        let (found, next) = token(if s.is_null() { *context } else { s }, delimiters);
        *context = next;
        found
    }
}

#[unsafe(export_name = "pw32_strcpy")]
pub unsafe extern "win64" fn strcpy(dst: *mut u8, src: *const u8) -> *mut u8 {
    // SAFETY: the caller's.
    unsafe { copy(dst, src, length(src) + 1) }
    dst
}

#[unsafe(export_name = "pw32_strcat")]
pub unsafe extern "win64" fn strcat(dst: *mut u8, src: *const u8) -> *mut u8 {
    // SAFETY: the caller's.
    unsafe { copy(dst.add(length(dst)), src, length(src) + 1) }
    dst
}

/// Fills all of `max` units, with NULs after a shorter string.
#[inline(always)]
unsafe fn copy_filled<U: Unit>(dst: *mut U, src: *const U, max: usize) -> *mut U {
    // SAFETY: the caller's.
    unsafe {
        let n = bounded_length(src, max);
        copy(dst.cast(), src.cast(), n * size_of::<U>());
        std::ptr::write_bytes(dst.cast::<u8>().add(n * size_of::<U>()), 0, (max - n) * size_of::<U>());
    }
    dst
}

#[unsafe(export_name = "pw32_strncpy")]
pub unsafe extern "win64" fn strncpy(dst: *mut u8, src: *const u8, max: usize) -> *mut u8 {
    // SAFETY: the caller's.
    unsafe { copy_filled(dst, src, max) }
}

#[unsafe(export_name = "pw32_wcsncpy")]
pub unsafe extern "win64" fn wcsncpy(dst: *mut u16, src: *const u16, max: usize) -> *mut u16 {
    // SAFETY: the caller's.
    unsafe { copy_filled(dst, src, max) }
}

#[unsafe(export_name = "pw32_strncat")]
pub unsafe extern "win64" fn strncat(dst: *mut u8, src: *const u8, max: usize) -> *mut u8 {
    // SAFETY: the caller's.
    unsafe {
        let end = dst.add(length(dst));
        let n = bounded_length(src, max);
        copy(end, src, n);
        *end.add(n) = 0;
    }
    dst
}

/// `src` with its NUL into `room` units, as much as fits; whether all did.
#[inline(always)]
unsafe fn copy_into<U: Unit>(dst: *mut U, room: usize, src: *const U) -> bool {
    // SAFETY: the caller's.
    unsafe {
        let n = bounded_length(src, room);
        let fits = n < room;
        copy(dst.cast(), src.cast(), (n + usize::from(fits)) * size_of::<U>());
        fits
    }
}

#[unsafe(export_name = "pw32_strcpy_s")]
pub unsafe extern "win64" fn strcpy_s(dst: *mut u8, size: usize, src: *const u8) -> c_int {
    if dst.is_null() || size == 0 {
        return invalid_parameter(EINVAL);
    }
    // SAFETY: `dst` holds `size` bytes, the caller's promise.
    unsafe {
        if src.is_null() {
            invalid_parameter(EINVAL);
            *dst = 0;
            return EINVAL;
        }
        if copy_into(dst, size, src) {
            return 0;
        }
        invalid_parameter(ERANGE);
        *dst = 0;
    }
    ERANGE
}

#[unsafe(export_name = "pw32_strcat_s")]
pub unsafe extern "win64" fn strcat_s(dst: *mut u8, size: usize, src: *const u8) -> c_int {
    if dst.is_null() || size == 0 {
        return invalid_parameter(EINVAL);
    }
    // SAFETY: `dst` holds `size` bytes, the caller's promise.
    unsafe {
        if src.is_null() {
            invalid_parameter(EINVAL);
            *dst = 0;
            return EINVAL;
        }
        let end = bounded_length(dst, size);
        if copy_into(dst.add(end), size - end, src) {
            return 0;
        }
        invalid_parameter(ERANGE);
        *dst = 0;
    }
    ERANGE
}

/// Without errno or the handler, as Wine has it.
#[unsafe(export_name = "pw32_wcscat_s")]
pub unsafe extern "win64" fn wcscat_s(dst: *mut u16, size: usize, src: *const u16) -> c_int {
    if dst.is_null() || size == 0 {
        return EINVAL;
    }
    // SAFETY: `dst` holds `size` units, the caller's promise.
    unsafe {
        if src.is_null() {
            *dst = 0;
            return EINVAL;
        }
        let end = bounded_length(dst, size);
        if copy_into(dst.add(end), size - end, src) {
            return 0;
        }
        *dst = 0;
    }
    ERANGE
}

#[unsafe(export_name = "pw32_strncpy_s")]
pub unsafe extern "win64" fn strncpy_s(dst: *mut u8, size: usize, src: *const u8, max: usize) -> c_int {
    // SAFETY: `dst` holds `size` bytes, the caller's promise.
    unsafe {
        if max == 0 {
            if !dst.is_null() && size != 0 {
                *dst = 0;
            }
            return 0;
        }
        if dst.is_null() || size == 0 {
            return invalid_parameter(EINVAL);
        }
        if src.is_null() {
            invalid_parameter(EINVAL);
            *dst = 0;
            return EINVAL;
        }
        let n = bounded_length(src, max.min(size));
        copy(dst, src, n);
        if n < size {
            *dst.add(n) = 0;
            return 0;
        }
        if max == TRUNCATE {
            *dst.add(n - 1) = 0;
            return STRUNCATE;
        }
        *dst = 0;
    }
    ERANGE
}

// The characters. The result is Wine's: the bits of its table that were asked for, not 1.

const UPPER: c_int = 0x1;
const LOWER: c_int = 0x2;
const DIGIT: c_int = 0x4;
const SPACE: c_int = 0x8;
const HEX: c_int = 0x80;

fn bits(c: c_int) -> c_int {
    let Ok(c) = u8::try_from(c) else { return 0 };
    let kind = match c {
        b'A'..=b'Z' => UPPER,
        b'a'..=b'z' => LOWER,
        b'0'..=b'9' => DIGIT,
        b' ' | b'\t'..=b'\r' => SPACE,
        _ => 0,
    };
    kind | if c.is_ascii_hexdigit() { HEX } else { 0 }
}

macro_rules! kinds {
    ($($name:literal $f:ident $bits:expr;)*) => { $(
        #[unsafe(export_name = $name)]
        pub extern "win64" fn $f(c: c_int) -> c_int {
            bits(c) & $bits
        }
    )* };
}
kinds! {
    "pw32_isalnum" isalnum UPPER | LOWER | DIGIT;
    "pw32_isalpha" isalpha UPPER | LOWER;
    "pw32_isdigit" isdigit DIGIT;
    "pw32_islower" islower LOWER;
    "pw32_isspace" isspace SPACE;
    "pw32_isxdigit" isxdigit HEX;
}

#[unsafe(export_name = "pw32_tolower")]
pub extern "win64" fn tolower(c: c_int) -> c_int {
    if (c_int::from(b'A')..=c_int::from(b'Z')).contains(&c) { c + 0x20 } else { c }
}

#[unsafe(export_name = "pw32_toupper")]
pub extern "win64" fn toupper(c: c_int) -> c_int {
    if (c_int::from(b'a')..=c_int::from(b'z')).contains(&c) { c - 0x20 } else { c }
}

/// `isspace` of a string's byte.
pub fn is_space(c: u8) -> bool {
    bits(c_int::from(c)) & SPACE != 0
}

/// The title's DLLs import it, the exe doesn't.
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn wcsncmp(a: *const u16, b: *const u16, max: usize) -> c_int {
    // SAFETY: the caller's.
    unsafe { compare(a, b, max) }
}

/// As [`wcsncmp`].
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn strspn(s: *const u8, accept: *const u8) -> usize {
    // SAFETY: the caller's.
    unsafe { ByteSet::new(accept).skip::<true>(s).addr() - s.addr() }
}
