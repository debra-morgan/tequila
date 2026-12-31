//! `FormatMessage`, and the memory it hands out.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/stubs.rs and winmem.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{LazyLock, Mutex};

use crate::text::{Text, text_len};
use crate::winerror::*;

fn fail(code: u32) -> u32 {
    crate::fail(code, 0)
}

/// The blocks [`local_alloc`] gave out, with their sizes.
static LOCAL: LazyLock<Mutex<HashMap<usize, usize>>> = LazyLock::new(Default::default);

/// Memory that `LocalFree` and `GlobalFree` take back.
pub(crate) fn local_alloc(bytes: usize) -> *mut c_void {
    // SAFETY: `calloc` takes any size.
    let block = unsafe { libc::calloc(1, bytes) };
    if !block.is_null() {
        crate::locked(&LOCAL).insert(block as usize, bytes);
    }
    block
}

/// Null once freed; a block this crate did not give out stays, and is `ERROR_INVALID_HANDLE`.
extern "win64" fn LocalFree(block: *mut c_void) -> *mut c_void {
    if block.is_null() {
        return block;
    }
    if crate::locked(&LOCAL).remove(&(block as usize)).is_none() {
        return crate::fail(ERROR_INVALID_HANDLE, block);
    }
    // SAFETY: `calloc`'s memory, taken out of the map once.
    unsafe { libc::free(block) };
    null_mut()
}

extern "win64" fn GlobalFree(block: *mut c_void) -> *mut c_void {
    LocalFree(block)
}

const FORMAT_MESSAGE_ALLOCATE_BUFFER: u32 = 0x100;
const FORMAT_MESSAGE_IGNORE_INSERTS: u32 = 0x200;
const FORMAT_MESSAGE_FROM_STRING: u32 = 0x400;
const FORMAT_MESSAGE_FROM_HMODULE: u32 = 0x800;
const FORMAT_MESSAGE_FROM_SYSTEM: u32 = 0x1000;
const FORMAT_MESSAGE_ARGUMENT_ARRAY: u32 = 0x2000;
const FORMAT_MESSAGE_MAX_WIDTH_MASK: u32 = 0xff;

fn system_message(code: u32) -> Option<&'static str> {
    Some(match code {
        0 => "The operation completed successfully.\r\n",
        1 => "Incorrect function.\r\n",
        2 => "The system cannot find the file specified.\r\n",
        3 => "The system cannot find the path specified.\r\n",
        4 => "The system cannot open the file.\r\n",
        5 => "Access is denied.\r\n",
        6 => "The handle is invalid.\r\n",
        8 => "Not enough memory resources are available to process this command.\r\n",
        11 => "An attempt was made to load a program with an incorrect format.\r\n",
        13 => "The data is invalid.\r\n",
        14 => "Not enough memory resources are available to complete this operation.\r\n",
        15 => "The system cannot find the drive specified.\r\n",
        18 => "There are no more files.\r\n",
        19 => "The media is write protected.\r\n",
        21 => "The device is not ready.\r\n",
        31 => "A device attached to the system is not functioning.\r\n",
        32 => "The process cannot access the file because it is being used by another process.\r\n",
        33 => {
            "The process cannot access the file because another process has locked a portion of the file.\r\n"
        }
        38 => "Reached the end of the file.\r\n",
        39 => "The disk is full.\r\n",
        50 => "The request is not supported.\r\n",
        80 => "The file exists.\r\n",
        87 => "The parameter is incorrect.\r\n",
        109 => "The pipe has been ended.\r\n",
        112 => "There is not enough space on the disk.\r\n",
        120 => "This function is not supported on this system.\r\n",
        121 => "The semaphore timeout period has expired.\r\n",
        122 => "The data area passed to a system call is too small.\r\n",
        123 => "The filename, directory name, or volume label syntax is incorrect.\r\n",
        145 => "The directory is not empty.\r\n",
        170 => "The requested resource is in use.\r\n",
        183 => "Cannot create a file when that file already exists.\r\n",
        206 => "The filename or extension is too long.\r\n",
        234 => "More data is available.\r\n",
        258 => "The wait operation timed out.\r\n",
        259 => "No more data is available.\r\n",
        317 => {
            "The system cannot find message text for message number 0x%1 in the message file for %2.\r\n"
        }
        487 => "Attempt to access invalid address.\r\n",
        534 => "Arithmetic result exceeded 32 bits.\r\n",
        995 => {
            "The I/O operation has been aborted because of either a thread exit or an application request.\r\n"
        }
        997 => "Overlapped I/O operation is in progress.\r\n",
        1004 => "Invalid flags.\r\n",
        1113 => {
            "No mapping for the Unicode character exists in the target multi-byte code page.\r\n"
        }
        1167 => "The device is not connected.\r\n",
        1168 => "Element not found.\r\n",
        1223 => "The operation was canceled by the user.\r\n",
        1460 => "This operation returned because the timeout period expired.\r\n",
        _ => return None,
    })
}

struct InsertArgs {
    array: *const usize,
    list: *mut *const u64,
    last: usize,
    fetched: Vec<u64>,
}

impl InsertArgs {
    unsafe fn list_arg(&mut self, nr: isize) -> u64 {
        let nr = if nr == -1 { self.last as isize + 1 } else { nr };
        if nr <= 0 {
            return 0;
        }
        let nr = nr as usize;
        while nr > self.last {
            // SAFETY: the caller's `va_list` holds an argument for each insert.
            let v = unsafe {
                let p = *self.list;
                *self.list = p.add(1);
                p.read_unaligned()
            };
            if self.last < self.fetched.len() {
                self.fetched[self.last] = v;
            } else {
                self.fetched.push(v);
            }
            self.last += 1;
        }
        self.fetched[nr - 1]
    }
}

unsafe fn format_insert(
    src: &[u16],
    i: &mut usize,
    nr: usize,
    args: &mut InsertArgs,
    wide: bool,
) -> Result<Vec<u16>, u32> {
    let mut spec = vec![b'%'];
    let mut stars = 0;
    if src.get(*i) == Some(&u16::from(b'!')) {
        let start = *i + 1;
        let Some(len) = src[start..].iter().position(|&u| u == u16::from(b'!')) else {
            return Err(ERROR_INVALID_PARAMETER);
        };
        let Ok(inner) = src[start..start + len].iter().map(|&u| u8::try_from(u)).collect::<Result<Vec<u8>, _>>() else {
            return Err(ERROR_INVALID_PARAMETER);
        };
        let inner = inner.as_slice();
        if len > 30 || inner.contains(&b'%') {
            return Err(ERROR_INVALID_PARAMETER);
        }
        stars = inner
            .iter()
            .take_while(|b| b"0123456789 +-*#.".contains(b))
            .filter(|&&b| b == b'*')
            .count();
        if stars > 2 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        spec.extend_from_slice(inner);
        *i = start + len + 1;
    } else {
        spec.push(b's');
    }
    let mut slots = [0u64; 5];
    if !args.list.is_null() {
        // SAFETY: the caller's `va_list`.
        unsafe {
            args.list_arg(nr as isize - 1);
            let mut at = nr as isize;
            for slot in slots.iter_mut().take(stars) {
                *slot = args.list_arg(at);
                at = -1;
            }
            // As Windows: a `*` width or precision read from a `va_list` drops an argument.
            if at == -1 {
                args.last -= 1;
            }
            slots[stars] = args.list_arg(at);
        }
    } else if !args.array.is_null() {
        // SAFETY: the caller's array holds every argument its inserts name.
        unsafe {
            slots[0] = *args.array.add(nr - 1) as u64;
            args.last = args.last.max(nr);
            for slot in slots.iter_mut().skip(1).take(stars) {
                *slot = *args.array.add(args.last) as u64;
                args.last += 1;
            }
        }
    } else {
        return Err(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: the caller's arguments are what its inserts say.
    unsafe { print_insert(&spec, &slots, wide) }.ok_or(ERROR_INVALID_PARAMETER)
}

/// One insert as `printf` prints it: text (`s`, `S`, `ls`, `hs`, `ws`), characters and whole
/// numbers. Floating point, `n` and `p` are refused.
///
/// # Safety
/// `slots` holds the insert's stars and then its value; a text's value is null or NUL-terminated.
unsafe fn print_insert(spec: &[u8], slots: &[u64; 5], wide: bool) -> Option<Vec<u16>> {
    let mut at = 1;
    let mut slots = slots.iter().copied();
    let (mut left, mut zero, mut plus, mut space, mut alternate) = (false, false, false, false, false);
    while let Some(flag) = spec.get(at) {
        match flag {
            b'-' => left = true,
            b'0' => zero = true,
            b'+' => plus = true,
            b' ' => space = true,
            b'#' => alternate = true,
            _ => break,
        }
        at += 1;
    }
    let mut number = |at: &mut usize| -> Option<i64> {
        if spec.get(*at) == Some(&b'*') {
            *at += 1;
            return Some(i64::from(slots.next()? as i32));
        }
        let mut value = 0i64;
        while let Some(digit) = spec.get(*at).filter(|b| b.is_ascii_digit()) {
            value = (value * 10 + i64::from(digit - b'0')).min(32768);
            *at += 1;
        }
        Some(value)
    };
    let mut width = number(&mut at)?;
    if width < 0 {
        left = true;
        width = -width;
    }
    let precision = if spec.get(at) == Some(&b'.') {
        at += 1;
        usize::try_from(number(&mut at)?).ok()
    } else {
        None
    };
    let (size, kind) = match &spec[at..] {
        [size @ .., kind] => (size, *kind),
        [] => return None,
    };
    let value = slots.next()?;
    let mut sign: Vec<u16> = Vec::new();
    let body: Vec<u16> = match kind {
        b's' | b'S' | b'c' | b'C' => {
            let wide = match size {
                b"" => wide != kind.is_ascii_uppercase(),
                b"l" | b"w" => true,
                b"h" => false,
                _ => return None,
            };
            let mut text: Vec<u16> = if kind.eq_ignore_ascii_case(&b'c') {
                vec![if wide { value as u16 } else { u16::from(value as u8) }]
            } else if value == 0 {
                "(null)".encode_utf16().collect()
            } else {
                // Up to the precision, or the NUL.
                let limit = precision.unwrap_or(usize::MAX);
                // SAFETY: the caller's promise: readable up to the precision or the NUL.
                let unit = |i: usize| unsafe {
                    if wide { (value as *const u16).add(i).read_unaligned() } else { (value as *const u8).add(i).read().into() }
                };
                (0..limit).map(unit).take_while(|&u| u != 0).collect()
            };
            if let Some(limit) = precision {
                text.truncate(limit);
            }
            zero = false;
            text
        }
        b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
            let bits = match size {
                b"" | b"l" | b"I32" => 32,
                b"h" => 16,
                b"hh" => 8,
                b"ll" | b"I64" | b"I" | b"z" | b"j" | b"t" => 64,
                _ => return None,
            };
            let shift = 64 - bits;
            let signed = ((value << shift) as i64) >> shift;
            let raw = (value << shift) >> shift;
            let digits = match kind {
                b'd' | b'i' => {
                    let mark = if signed < 0 { Some('-') } else if plus { Some('+') } else { space.then_some(' ') };
                    sign.extend(mark.map(|c| c as u16));
                    signed.unsigned_abs().to_string()
                }
                b'u' => raw.to_string(),
                b'o' => format!("{raw:o}"),
                b'x' => format!("{raw:x}"),
                _ => format!("{raw:X}"),
            };
            if alternate && raw != 0 && kind.eq_ignore_ascii_case(&b'x') {
                sign.extend([u16::from(b'0'), u16::from(kind)]);
            }
            if precision.is_some() {
                zero = false;
            }
            let digits = if precision == Some(0) && raw == 0 { String::new() } else { digits };
            let mut out = vec![u16::from(b'0'); precision.unwrap_or(0).saturating_sub(digits.len())];
            out.extend(digits.encode_utf16());
            if alternate && kind == b'o' && out.first() != Some(&u16::from(b'0')) {
                out.insert(0, u16::from(b'0'));
            }
            out
        }
        _ => return None,
    };
    let fill = (width as usize).saturating_sub(sign.len() + body.len());
    let blank = |unit: u8| std::iter::repeat_n(u16::from(unit), fill);
    let mut out = Vec::with_capacity(fill + sign.len() + body.len());
    if !left && !zero {
        out.extend(blank(b' '));
    }
    out.append(&mut sign);
    if !left && zero {
        out.extend(blank(b'0'));
    }
    out.extend(body);
    if left {
        out.extend(blank(b' '));
    }
    Some(out)
}

unsafe fn format_message(
    src: &[u16],
    width: usize,
    ignore_inserts: bool,
    args: &mut InsertArgs,
    wide: bool,
) -> Result<Vec<u16>, u32> {
    const CR: u16 = b'\r' as u16;
    const LF: u16 = b'\n' as u16;
    const SPACE: u16 = b' ' as u16;
    const TAB: u16 = b'\t' as u16;
    const PERCENT: u16 = b'%' as u16;
    let crlf = [CR, LF];
    let mut out = Vec::new();
    let mut line = 0usize;
    let mut space: Option<usize> = None;
    let mut i = 0usize;
    while i < src.len() {
        let c = src[i];
        i += 1;
        match c {
            CR | LF => {
                if c == CR && src.get(i) == Some(&LF) {
                    i += 1;
                }
                if width == 0 {
                    out.extend_from_slice(&crlf);
                    line = out.len();
                    space = None;
                } else {
                    space = Some(out.len());
                    out.push(SPACE);
                }
            }
            SPACE => {
                space = Some(out.len());
                out.push(SPACE);
            }
            TAB => {
                if space.is_some_and(|s| s + 1 == out.len()) {
                    space = Some(out.len());
                }
                out.push(TAB);
            }
            PERCENT => {
                let Some(&e) = src.get(i) else {
                    return Err(ERROR_INVALID_PARAMETER);
                };
                i += 1;
                match u8::try_from(e).unwrap_or(0) {
                    b't' if width == 0 => out.push(TAB),
                    b't' | b'n' => {
                        out.extend_from_slice(&crlf);
                        line = out.len();
                        space = None;
                    }
                    b'r' => {
                        out.push(CR);
                        line = out.len();
                        space = None;
                    }
                    // `%0` ends the message without a line break.
                    b'0' => break,
                    b'1'..=b'9' if !ignore_inserts => {
                        let mut nr = usize::from(e - u16::from(b'0'));
                        if let Some(&d) = src.get(i).filter(|&&d| (u16::from(b'0')..=u16::from(b'9')).contains(&d)) {
                            nr = nr * 10 + usize::from(d - u16::from(b'0'));
                            i += 1;
                        }
                        // SAFETY: the caller's arguments.
                        let text = unsafe { format_insert(src, &mut i, nr, args, wide) }?;
                        out.extend_from_slice(&text);
                    }
                    _ if ignore_inserts => out.extend_from_slice(&[PERCENT, e]),
                    _ => out.push(e),
                }
            }
            _ => out.push(c),
        }
        if width != 0 && out.len() - line >= width {
            let (at, next) = match space {
                Some(s) => {
                    let mut at = s;
                    while at > line && matches!(out[at - 1], SPACE | TAB) {
                        at -= 1;
                    }
                    (at, s + 1)
                }
                None => (out.len(), out.len()),
            };
            let tail = out.split_off(next);
            out.truncate(at);
            out.extend_from_slice(&crlf);
            out.extend_from_slice(&tail);
            line = at + 2;
            space = None;
        }
    }
    Ok(out)
}

unsafe fn format_message_units<T: Text>(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    size: u32,
    args: *mut *const u64,
) -> Result<Vec<T>, u32> {
    if size >= 32768 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let width = match flags & FORMAT_MESSAGE_MAX_WIDTH_MASK {
        0xff => usize::MAX,
        w => w as usize,
    };
    let text: Vec<u16> = if flags & FORMAT_MESSAGE_FROM_STRING != 0 {
        if source.is_null() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let source = source.cast::<T>();
        // SAFETY: FROM_STRING: `source` is a NUL-terminated string.
        (0..unsafe { text_len(source) })
            .map(|i| unsafe { source.add(i).read_unaligned() }.to_wide())
            .collect()
    } else if flags & FORMAT_MESSAGE_FROM_SYSTEM != 0 {
        // A Win32 HRESULT (0x8007xxxx) folds to its error code.
        let code = if msg_id & 0xffff_0000 == 0x8007_0000 {
            msg_id & 0xffff
        } else {
            msg_id
        };
        // The table is English: neutral (0) or any English sublanguage.
        if !matches!(lang_id & 0x3ff, 0x00 | 0x09) {
            return Err(ERROR_RESOURCE_LANG_NOT_FOUND);
        }
        let Some(message) = system_message(code) else {
            return Err(ERROR_MR_MID_NOT_FOUND);
        };
        message.encode_utf16().collect()
    } else if flags & FORMAT_MESSAGE_FROM_HMODULE != 0 {
        // No module carries a message table here.
        return Err(ERROR_RESOURCE_TYPE_NOT_FOUND);
    } else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    let mut inserts = InsertArgs {
        array: null(),
        list: null_mut(),
        last: 0,
        fetched: Vec::new(),
    };
    if flags & FORMAT_MESSAGE_ARGUMENT_ARRAY != 0 {
        inserts.array = args.cast();
    } else {
        inserts.list = args;
    }
    let ignore_inserts = flags & FORMAT_MESSAGE_IGNORE_INSERTS != 0;
    let wide = size_of::<T>() == 2;
    // SAFETY: the caller's arguments.
    let out = unsafe { format_message(&text, width, ignore_inserts, &mut inserts, wide) }?;
    // kernelbase formats into a 64 KiB scratch buffer.
    if out.len() >= 32768 {
        return Err(ERROR_INSUFFICIENT_BUFFER);
    }
    if out.is_empty() {
        return Err(ERROR_NO_WORK_DONE);
    }
    Ok(out.into_iter().map(T::from_wide).collect())
}

unsafe fn store_message<T: Copy>(out: &[T], allocate: bool, buffer: *mut T, size: u32) -> u32 {
    let unit = std::mem::size_of::<T>();
    if allocate {
        let buf = local_alloc((out.len() + 1).max(size as usize) * unit);
        if buf.is_null() {
            return fail(ERROR_NOT_ENOUGH_MEMORY);
        }
        // SAFETY: `buf` holds `out.len() + 1` zeroed units; `buffer` takes its address.
        unsafe {
            std::ptr::copy_nonoverlapping(out.as_ptr(), buf.cast::<T>(), out.len());
            *buffer.cast::<*mut u8>() = buf.cast();
        }
    } else {
        if out.len() + 1 > size as usize {
            return fail(ERROR_INSUFFICIENT_BUFFER);
        }
        if buffer.is_null() {
            return fail(ERROR_INVALID_PARAMETER);
        }
        // SAFETY: `buffer` holds `size > out.len()` units; the one after the text is zeroed.
        unsafe {
            std::ptr::copy_nonoverlapping(out.as_ptr(), buffer, out.len());
            std::ptr::write_bytes(buffer.add(out.len()), 0, 1);
        }
    }
    out.len() as u32
}

/// # Safety
/// The arguments are what `flags` says of them: `source` a string for `FROM_STRING`, `buffer` a
/// pointer's place for `ALLOCATE_BUFFER` or else room for `size` units, `args` an argument for each
/// insert.
unsafe fn format<T: Text>(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    buffer: *mut T,
    size: u32,
    args: *mut *const u64,
) -> u32 {
    let allocate = flags & FORMAT_MESSAGE_ALLOCATE_BUFFER != 0;
    if allocate {
        if buffer.is_null() {
            return fail(ERROR_NOT_ENOUGH_MEMORY);
        }
        // SAFETY: the caller's promise: a pointer's place.
        unsafe { buffer.cast::<*mut u8>().write_unaligned(null_mut()) };
    }
    // SAFETY: the caller's promise.
    match unsafe { format_message_units::<T>(flags, source, msg_id, lang_id, size, args) } {
        // SAFETY: as above.
        Ok(out) => unsafe { store_message(&out, allocate, buffer, size) },
        Err(e) => fail(e),
    }
}

/// # Safety
/// As [`format`].
unsafe extern "win64" fn FormatMessageW(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    buffer: *mut u16,
    size: u32,
    args: *mut *const u64,
) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { format(flags, source, msg_id, lang_id, buffer, size, args) }
}

/// # Safety
/// As [`format`].
unsafe extern "win64" fn FormatMessageA(
    flags: u32,
    source: *const c_void,
    msg_id: u32,
    lang_id: u32,
    buffer: *mut u8,
    size: u32,
    args: *mut *const u64,
) -> u32 {
    // SAFETY: the caller's promise.
    unsafe { format(flags, source, msg_id, lang_id, buffer, size, args) }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name; FormatMessageW, FormatMessageA, LocalFree, GlobalFree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yeet_loader::thread::last_error;

    fn from_string(text: &str, flags: u32, args: &[u64]) -> Result<String, u32> {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut out = [0u16; 200];
        // SAFETY: a NUL-terminated string, an argument for each insert, and the room given.
        let n = unsafe {
            FormatMessageW(
                FORMAT_MESSAGE_FROM_STRING | FORMAT_MESSAGE_ARGUMENT_ARRAY | flags,
                text.as_ptr().cast(), 0, 0, out.as_mut_ptr(), 200, args.as_ptr().cast_mut().cast(),
            )
        };
        if n == 0 { Err(last_error()) } else { Ok(String::from_utf16(&out[..n as usize]).unwrap()) }
    }

    #[test]
    fn system_messages_are_handed_out_and_taken_back() {
        let mut text: *mut u8 = null_mut();
        let flags = FORMAT_MESSAGE_ALLOCATE_BUFFER | FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS;
        // SAFETY: with ALLOCATE_BUFFER the buffer is a pointer's place, which `text` is.
        unsafe {
            let n = FormatMessageA(flags, null(), 5, 0, (&raw mut text).cast(), 0, null_mut());
            let message = std::ffi::CStr::from_ptr(text.cast()).to_str().unwrap();
            assert_eq!((message, message.len()), ("Access is denied.\r\n", n as usize));
            assert_eq!(FormatMessageA(flags, null(), 0x7777_7777, 0, (&raw mut text).cast(), 0, null_mut()), 0);
            assert_eq!(last_error(), ERROR_MR_MID_NOT_FOUND);
            assert!(text.is_null());
            FormatMessageA(flags, null(), 0x8007_0002, 0, (&raw mut text).cast(), 0, null_mut());
        }
        assert!(LocalFree(text.cast()).is_null());
        assert_eq!(LocalFree(text.cast()), text.cast(), "freed twice");
        assert_eq!(last_error(), ERROR_INVALID_HANDLE);
    }

    #[test]
    fn inserts_are_printed_or_refused() {
        let name = [104u16, 105, 0];
        let args = [name.as_ptr() as u64, -5i32 as u32 as u64, 0xbeef, c"narrow".as_ptr() as u64];
        assert_eq!(from_string("%1: %2!d! %3!08X!|%3!-6x!|%4!hs!%%%n", 0, &args).unwrap(), "hi: -5 0000BEEF|beef  |narrow%\r\n");
        assert_eq!(from_string("%2!+05i!%2!.3d!%3!#x!%1!5.1s!", 0, &args).unwrap(), "-0005-0050xbeef    h");
        assert_eq!(from_string("%1!f!", 0, &args), Err(ERROR_INVALID_PARAMETER));
        assert_eq!(from_string("%1 x", FORMAT_MESSAGE_IGNORE_INSERTS, &[]).unwrap(), "%1 x");
        assert_eq!(from_string("one two three", 8, &[]).unwrap(), "one two\r\nthree");
    }
}
