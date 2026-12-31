//! Text the title passes and takes, as `...A` or `...W`.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/fs.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::ffi::CStr;

pub(crate) trait Text: Copy + Default + PartialEq + 'static {
    fn encode(text: &str) -> Vec<Self>;
    fn from_wide(unit: u16) -> Self;
    fn to_wide(self) -> u16;
}

impl Text for u16 {
    fn encode(text: &str) -> Vec<Self> {
        text.encode_utf16().collect()
    }

    fn from_wide(unit: u16) -> Self {
        unit
    }

    fn to_wide(self) -> u16 {
        self
    }
}

impl Text for u8 {
    fn encode(text: &str) -> Vec<Self> {
        text.as_bytes().to_vec()
    }

    fn from_wide(unit: u16) -> Self {
        unit as u8
    }

    fn to_wide(self) -> u16 {
        u16::from(self)
    }
}

/// # Safety
/// `ptr` is NUL-terminated.
pub(crate) unsafe fn text_len<T: Text>(ptr: *const T) -> usize {
    (0..)
        // SAFETY: the caller's promise: every unit up to the NUL is readable.
        .take_while(|&i| unsafe { ptr.add(i).read_unaligned() } != T::default())
        .count()
}

/// # Safety
/// `ptr` is null, NUL-terminated, or holds `limit` units.
pub(crate) unsafe fn wide_limited(ptr: *const u16, limit: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller's promise: readable up to the NUL or `limit`.
    let units = (0..limit).map(|i| unsafe { ptr.add(i).read_unaligned() }).take_while(|&u| u != 0);
    Some(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}

/// # Safety
/// `ptr` is null or NUL-terminated.
pub(crate) unsafe fn read_lossy<T: Text>(ptr: *const T) -> Option<String> {
    // SAFETY: the caller's promise.
    unsafe { read_with(ptr, |bytes| String::from_utf8_lossy(bytes).into_owned()) }
}

/// # Safety
/// `ptr` is null or NUL-terminated.
pub(crate) unsafe fn read_text<T: Text>(ptr: *const T) -> Option<String> {
    // SAFETY: the caller's promise.
    unsafe { read_with(ptr, narrow_text) }
}

/// # Safety
/// `ptr` is null or NUL-terminated.
unsafe fn read_with<T: Text>(ptr: *const T, narrow: fn(&[u8]) -> String) -> Option<String> {
    if size_of::<T>() == 2 {
        // SAFETY: two-byte units, so UTF-16; the caller's promise.
        return unsafe { wide_to_string(ptr.cast()) };
    }
    // SAFETY: not null; the caller's promise.
    (!ptr.is_null()).then(|| narrow(unsafe { CStr::from_ptr(ptr.cast()) }.to_bytes()))
}

/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated UTF-16 string.
pub(crate) unsafe fn wide_to_string(ptr: *const u16) -> Option<String> {
    // SAFETY: the caller's promise.
    unsafe { wide_limited(ptr, usize::MAX) }
}

/// # Safety
/// `buf` is null or has room for `cap` units.
pub(crate) unsafe fn write_text<T: Text>(text: &str, buf: *mut T, cap: u32) -> u32 {
    let units = T::encode(text);
    if buf.is_null() || (cap as usize) <= units.len() {
        return units.len() as u32 + 1;
    }
    // SAFETY: not null, with room for `cap` units: the caller's promise.
    unsafe { copy_text(&units, buf, cap as usize) as u32 }
}

/// # Safety
/// `buf` has room for `cap` units.
pub(crate) unsafe fn copy_text<T: Text>(units: &[T], buf: *mut T, cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let count = (cap - 1).min(units.len());
    // SAFETY: `count` units and the NUL are at most `cap`, the caller's promise.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr().cast::<u8>(), buf.cast(), count * size_of::<T>());
        buf.add(count).write_unaligned(T::default());
    }
    count
}

/// UTF-8, or else one character for each byte.
fn narrow_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}
