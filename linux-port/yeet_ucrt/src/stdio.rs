//! Streams: the host's `FILE`, with Windows' text mode over it.
//!
//! A stream opened without `b` turns `\n` into `\r\n` as it writes and back as it reads, and ends at
//! a Ctrl-Z. The translation is above the host's buffer, so positions stay those of the file. The
//! three standard streams are the terminal's or a log's on the host and are never translated.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::mem::ManuallyDrop;
use std::os::unix::ffi::OsStrExt;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{LazyLock, Mutex};

use yeet_kernel32::{ResolveMode, invalidate_parent_cache, may_write};

use crate::error::{refuse, set_host_errno, set_last_errno};
use crate::files::{allowed, host_path};
use crate::locked;
use crate::text::{narrow_string, wide_string};

const EOF: c_int = -1;
const WEOF: u16 = 0xFFFF;
const CTRL_Z: c_int = 0x1A;

mod host {
    use std::ffi::{c_char, c_int, c_void};

    pub type File = *mut libc::FILE;

    unsafe extern "C" {
        pub static stdin: File;
        pub static stdout: File;
        pub static stderr: File;
        pub fn fgetc(f: File) -> c_int;
        pub fn ungetc(c: c_int, f: File) -> c_int;
        pub fn fflush(f: File) -> c_int;
        pub fn fclose(f: File) -> c_int;
        pub fn ferror(f: File) -> c_int;
        pub fn rewind(f: File);
        pub fn fread(p: *mut c_void, size: usize, n: usize, f: File) -> usize;
        pub fn fwrite(p: *const c_void, size: usize, n: usize, f: File) -> usize;
        pub fn fseeko(f: File, offset: i64, whence: c_int) -> c_int;
        pub fn ftello(f: File) -> i64;
        pub fn setvbuf(f: File, buf: *mut c_char, mode: c_int, size: usize) -> c_int;
        pub fn flockfile(f: File);
        pub fn funlockfile(f: File);
    }
}

/// The host's recursive mutex: the locks the title takes and gives back in separate calls.
pub(crate) struct RecursiveLock(UnsafeCell<libc::pthread_mutex_t>);

// SAFETY: a mutex, only used through the calls below.
unsafe impl Send for RecursiveLock {}
// SAFETY: as above.
unsafe impl Sync for RecursiveLock {}

impl RecursiveLock {
    pub(crate) const fn new() -> Self {
        Self(UnsafeCell::new(libc::PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP))
    }

    pub(crate) fn lock(&self) {
        // SAFETY: initialized, and never moved: it is a static.
        unsafe { libc::pthread_mutex_lock(self.0.get()) };
    }

    pub(crate) fn unlock(&self) {
        // SAFETY: as above; a thread that doesn't hold it gets an error.
        unsafe { libc::pthread_mutex_unlock(self.0.get()) };
    }
}

/// What a `FILE*` of the title points at. Its contents are this file's own business, as they are
/// ucrtbase's on Windows.
pub(crate) struct Stream {
    host: host::File,
    text: bool,
    standard: bool,
    window: UnsafeCell<Window>,
    /// The buffer `setvbuf` asked for. The caller's own isn't used: the title may free it first.
    buffer: Mutex<Vec<u8>>,
}

/// What `_get_stream_buffer_pointers` shows: a buffer that is always empty, so msvcp140's `filebuf`,
/// which would read and write it directly, calls the functions here. It keeps pointers of its own in
/// these fields for a moment when it puts a character back.
#[repr(C)]
struct Window {
    base: *mut c_char,
    next: *mut c_char,
    left: c_int,
}

// SAFETY: the host's stream has a lock; `window` is only touched by the title, which keeps to one
// thread at a time as it must on Windows.
unsafe impl Send for Stream {}
// SAFETY: as above.
unsafe impl Sync for Stream {}

struct Held<'a>(&'a Stream);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        // SAFETY: a live stream this thread locked.
        unsafe { host::funlockfile(self.0.host) };
    }
}

impl Stream {
    fn new(host: host::File, text: bool, standard: bool) -> Self {
        let window = Window { base: null_mut(), next: null_mut(), left: 0 };
        Self { host, text, standard, window: UnsafeCell::new(window), buffer: Mutex::new(Vec::new()) }
    }

    fn hold(&self) -> Held<'_> {
        // SAFETY: a live stream; the lock is recursive.
        unsafe { host::flockfile(self.host) };
        Held(self)
    }

    fn raw_get(&self) -> c_int {
        // SAFETY: a live stream.
        unsafe { host::fgetc(self.host) }
    }

    fn unget(&self, c: c_int) -> c_int {
        // SAFETY: a live stream.
        unsafe { host::ungetc(c, self.host) }
    }

    fn get(&self) -> c_int {
        let c = self.raw_get();
        if !self.text {
            return c;
        }
        if c == CTRL_Z {
            self.unget(c);
            return EOF;
        }
        if c == c_int::from(b'\r') {
            let next = self.raw_get();
            if next == c_int::from(b'\n') {
                return next;
            }
            self.unget(next);
        }
        c
    }

    fn put_all(&self, bytes: &[u8]) -> usize {
        // SAFETY: a live stream and our slice.
        unsafe { host::fwrite(bytes.as_ptr().cast(), 1, bytes.len(), self.host) }
    }

    /// How many of `bytes` were written.
    fn write(&self, bytes: &[u8]) -> usize {
        let _held = self.hold();
        let mut done = 0;
        if self.text {
            for line in bytes.split_inclusive(|&b| b == b'\n') {
                let (body, end) = match line.strip_suffix(b"\n") {
                    Some(body) => (body, &b"\r\n"[..]),
                    None => (line, &b""[..]),
                };
                let written = self.put_all(body);
                done += written;
                if written < body.len() || self.put_all(end) < end.len() {
                    break;
                }
                done += line.len() - body.len();
            }
        } else {
            done = self.put_all(bytes);
        }
        if done < bytes.len() {
            set_last_errno();
        }
        done
    }
}

static STANDARD: LazyLock<[Stream; 3]> = LazyLock::new(|| {
    // SAFETY: the host's own streams, there from the start.
    unsafe { [host::stdin, host::stdout, host::stderr] }.map(|file| Stream::new(file, false, true))
});

extern "win64" fn __acrt_iob_func(index: u32) -> *const Stream {
    STANDARD.get(index as usize).map_or(std::ptr::null(), std::ptr::from_ref)
}

/// The stream, or `answer` returned after telling of a null one.
macro_rules! stream {
    ($file:expr, $answer:expr) => {
        // SAFETY: null, or a stream the title has open, which each caller here promises.
        match unsafe { $file.as_ref() } {
            Some(stream) => stream,
            None => return refuse(libc::EINVAL, $answer),
        }
    };
}

/// `_O_TEXT`, `_O_BINARY`: what a stream is when its mode has neither `t` nor `b`.
const O_TEXT: c_int = 0x4000;
const O_BINARY: c_int = 0x8000;
static FMODE: AtomicI32 = AtomicI32::new(O_TEXT);

extern "win64" fn _set_fmode(mode: c_int) -> c_int {
    if mode != O_TEXT && mode != O_BINARY {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    FMODE.store(mode, Ordering::Relaxed);
    0
}

/// `_commode`: whether `fflush` also has the disk written, unless a stream's mode says. Kept, and
/// followed by nothing: the title's start-up writes the default, 0, no.
extern "win64" fn __p__commode() -> *mut c_int {
    static COMMODE: AtomicI32 = AtomicI32::new(0);
    COMMODE.as_ptr()
}

struct Mode {
    host: String,
    leaf: ResolveMode,
    text: bool,
}

/// `None` for what isn't a mode, and for `ccs=`: a stream that converts to UTF-8 or UTF-16 is not
/// there, and one that doesn't convert would write a broken file.
fn parse_mode(mode: &str) -> Option<Mode> {
    let mut chars = mode.trim_start_matches(' ').chars();
    let first = chars.next().filter(|c| matches!(c, 'r' | 'w' | 'a'))?;
    // Not inherited by a program the process starts.
    let mut host = format!("{first}e");
    let mut text = None;
    for c in chars {
        match c {
            '+' | 'x' => host.push(c),
            't' | 'b' if text.is_none() => text = Some(c == 't'),
            // Commit on flush, no commit, access hints, short-lived, not inherited.
            'c' | 'n' | 'S' | 'R' | 'T' | 'D' | 'N' | ' ' => {}
            _ => return None,
        }
    }
    let leaf = if first == 'r' { ResolveMode::Existing } else { ResolveMode::Create };
    Some(Mode { host, leaf, text: text.unwrap_or_else(|| FMODE.load(Ordering::Relaxed) == O_TEXT) })
}

fn open(path: Option<String>, mode: Option<String>) -> *mut Stream {
    let (Some(path), Some(mode)) = (path, mode) else {
        return refuse(libc::EINVAL, null_mut());
    };
    let Some(mode) = parse_mode(&mode) else {
        return refuse(libc::EINVAL, null_mut());
    };
    match open_host(&path, &mode) {
        Ok(file) => Box::into_raw(Box::new(Stream::new(file, mode.text, false))),
        Err(errno) => {
            set_host_errno(errno);
            null_mut()
        }
    }
}

fn open_host(path: &str, mode: &Mode) -> Result<host::File, c_int> {
    let last = || std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
    let path = host_path(path, mode.leaf)?;
    // Windows opens no folder as a file; the host would, to read.
    if path.is_dir() {
        return Err(libc::EACCES);
    }
    if !mode.host.starts_with('r') || mode.host.contains('+') {
        allowed(may_write(&path))?;
    }
    let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| libc::EINVAL)?;
    let host = CString::new(mode.host.as_str()).map_err(|_| libc::EINVAL)?;
    // SAFETY: two NUL-terminated strings.
    let file = unsafe { libc::fopen(name.as_ptr(), host.as_ptr()) };
    if file.is_null() {
        return Err(last());
    }
    if mode.leaf == ResolveMode::Create {
        invalidate_parent_cache(&path);
    }
    Ok(file)
}

/// The sharing flags are not kept: on the host, files are not locked by being open.
///
/// # Safety
/// `path` and `mode` are null or NUL-terminated.
unsafe extern "win64" fn _wfsopen(path: *const u16, mode: *const u16, _share: c_int) -> *mut Stream {
    // SAFETY: the caller's promise.
    let (path, mode) = unsafe { (wide_string(path), wide_string(mode)) };
    open(path, mode)
}

/// # Safety
/// As [`_wfsopen`].
unsafe extern "win64" fn _fsopen(path: *const c_char, mode: *const c_char, _share: c_int) -> *mut Stream {
    // SAFETY: the caller's promise.
    let (path, mode) = unsafe { (narrow_string(path), narrow_string(mode)) };
    open(path, mode)
}

/// # Safety
/// As [`_wfsopen`].
unsafe extern "win64" fn _wfopen(path: *const u16, mode: *const u16) -> *mut Stream {
    // SAFETY: the caller's promise.
    unsafe { _wfsopen(path, mode, 0) }
}

/// # Safety
/// As [`_wfsopen`].
unsafe extern "win64" fn fopen(path: *const c_char, mode: *const c_char) -> *mut Stream {
    // SAFETY: the caller's promise.
    unsafe { _fsopen(path, mode, 0) }
}

/// A standard stream is written out and stays open: the host's own output goes there too.
///
/// # Safety
/// `file` is null or an open stream, which nobody uses again.
unsafe extern "win64" fn fclose(file: *mut Stream) -> c_int {
    if stream!(file, EOF).standard {
        // SAFETY: the caller's promise.
        return unsafe { fflush(file) };
    }
    // SAFETY: `open` made it, and it isn't used again.
    let stream = unsafe { Box::from_raw(file) };
    // SAFETY: as above; the buffer it may use goes after it.
    let closed = unsafe { host::fclose(stream.host) };
    if closed != 0 {
        set_last_errno();
    }
    closed
}

pub(crate) fn flush_all() -> c_int {
    // SAFETY: null is every stream.
    unsafe { host::fflush(null_mut()) }
}

/// Null is every stream.
///
/// # Safety
/// `file` is null or an open stream.
unsafe extern "win64" fn fflush(file: *mut Stream) -> c_int {
    // SAFETY: the caller's promise.
    let flushed = match unsafe { file.as_ref() } {
        // SAFETY: a live stream.
        Some(stream) => unsafe { host::fflush(stream.host) },
        None => flush_all(),
    };
    if flushed != 0 {
        set_last_errno();
    }
    flushed
}

/// # Safety
/// `file` is null or an open stream.
unsafe extern "win64" fn fgetc(file: *mut Stream) -> c_int {
    let stream = stream!(file, EOF);
    let _held = stream.hold();
    stream.get()
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn fputc(c: c_int, file: *mut Stream) -> c_int {
    let byte = c as u8;
    if stream!(file, EOF).write(&[byte]) == 1 { byte.into() } else { EOF }
}

/// # Safety
/// As [`fgetc`]; `text` is NUL-terminated.
unsafe extern "win64" fn fputs(text: *const c_char, file: *mut Stream) -> c_int {
    let stream = stream!(file, EOF);
    if text.is_null() {
        return refuse(libc::EINVAL, EOF);
    }
    // SAFETY: not null; the caller's promise.
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
    if stream.write(bytes) == bytes.len() { 0 } else { EOF }
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn ungetc(c: c_int, file: *mut Stream) -> c_int {
    stream!(file, EOF).unget(c)
}

/// A text stream holds bytes, each its own wide character in the "C" locale; a binary one holds the
/// wide characters themselves.
///
/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn fgetwc(file: *mut Stream) -> u16 {
    let stream = stream!(file, WEOF);
    let _held = stream.hold();
    if stream.text {
        return u16::try_from(stream.get()).unwrap_or(WEOF);
    }
    match (stream.raw_get(), stream.raw_get()) {
        (EOF, _) | (_, EOF) => WEOF,
        (low, high) => u16::from_le_bytes([low as u8, high as u8]),
    }
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn fputwc(c: u16, file: *mut Stream) -> u16 {
    let stream = stream!(file, WEOF);
    let written = if !stream.text {
        stream.write(&c.to_le_bytes()) == 2
    } else if let Ok(byte) = u8::try_from(c) {
        stream.write(&[byte]) == 1
    } else {
        set_host_errno(libc::EILSEQ);
        false
    };
    if written { c } else { WEOF }
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn ungetwc(c: u16, file: *mut Stream) -> u16 {
    let stream = stream!(file, WEOF);
    if c == WEOF {
        return WEOF;
    }
    let _held = stream.hold();
    let [low, high] = c.to_le_bytes().map(c_int::from);
    let back = if stream.text {
        high == 0 && stream.unget(low) != EOF
    } else {
        stream.unget(high) != EOF && stream.unget(low) != EOF
    };
    if back { c } else { WEOF }
}

/// # Safety
/// As [`fgetc`]; `to` holds `count` items of `size` bytes.
unsafe extern "win64" fn fread(to: *mut c_void, size: usize, count: usize, file: *mut Stream) -> usize {
    if size == 0 || count == 0 {
        return 0;
    }
    let stream = stream!(file, 0);
    let (false, Some(bytes)) = (to.is_null(), size.checked_mul(count)) else {
        return refuse(libc::EINVAL, 0);
    };
    let _held = stream.hold();
    if !stream.text {
        // SAFETY: a live stream and the caller's memory.
        let read = unsafe { host::fread(to, size, count, stream.host) };
        // SAFETY: a live stream.
        if read < count && unsafe { host::ferror(stream.host) } != 0 {
            set_last_errno();
        }
        return read;
    }
    for i in 0..bytes {
        match stream.get() {
            EOF => return i / size,
            // SAFETY: inside the caller's memory.
            c => unsafe { to.cast::<u8>().add(i).write(c as u8) },
        }
    }
    count
}

/// # Safety
/// As [`fgetc`]; `from` is `count` items of `size` bytes.
unsafe extern "win64" fn fwrite(from: *const c_void, size: usize, count: usize, file: *mut Stream) -> usize {
    if size == 0 || count == 0 {
        return 0;
    }
    let stream = stream!(file, 0);
    let (false, Some(bytes)) = (from.is_null(), size.checked_mul(count)) else {
        return refuse(libc::EINVAL, 0);
    };
    // SAFETY: the caller's promise.
    stream.write(unsafe { std::slice::from_raw_parts(from.cast(), bytes) }) / size
}

/// Text for a stream of the title's from the functions without state; `false` if not all went out.
///
/// # Safety
/// `file` is null or a stream this crate gave out that is open.
pub unsafe fn write_to_stream(file: *mut c_void, bytes: &[u8]) -> bool {
    let file = file.cast::<Stream>();
    stream!(file, false).write(bytes) == bytes.len()
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn _fseeki64(file: *mut Stream, offset: i64, whence: c_int) -> c_int {
    let stream = stream!(file, -1);
    if !(libc::SEEK_SET..=libc::SEEK_END).contains(&whence) {
        return refuse(libc::EINVAL, -1);
    }
    // SAFETY: a live stream; `SEEK_*` are the same numbers.
    let moved = unsafe { host::fseeko(stream.host, offset, whence) };
    if moved != 0 {
        set_last_errno();
    }
    moved
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn fseek(file: *mut Stream, offset: c_int, whence: c_int) -> c_int {
    // SAFETY: the caller's promise.
    unsafe { _fseeki64(file, offset.into(), whence) }
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn _ftelli64(file: *mut Stream) -> i64 {
    let stream = stream!(file, -1);
    // SAFETY: a live stream.
    let at = unsafe { host::ftello(stream.host) };
    if at < 0 {
        set_last_errno();
    }
    at
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn ftell(file: *mut Stream) -> c_int {
    // SAFETY: the caller's promise.
    let at = unsafe { _ftelli64(file) };
    c_int::try_from(at).unwrap_or_else(|_| {
        set_host_errno(libc::EINVAL);
        -1
    })
}

/// # Safety
/// As [`fgetc`]; `at` is null or writable.
unsafe extern "win64" fn fgetpos(file: *mut Stream, at: *mut i64) -> c_int {
    if at.is_null() {
        return refuse(libc::EINVAL, -1);
    }
    // SAFETY: the caller's promise.
    let now = unsafe { _ftelli64(file) };
    if now < 0 {
        return -1;
    }
    // SAFETY: not null; the caller's promise.
    unsafe { *at = now };
    0
}

/// # Safety
/// As [`fgetc`]; `at` is null or readable.
unsafe extern "win64" fn fsetpos(file: *mut Stream, at: *const i64) -> c_int {
    if at.is_null() {
        return refuse(libc::EINVAL, -1);
    }
    // SAFETY: not null; the caller's promise.
    unsafe { _fseeki64(file, *at, libc::SEEK_SET) }
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn rewind(file: *mut Stream) {
    let stream = stream!(file, ());
    // SAFETY: a live stream.
    unsafe { host::rewind(stream.host) };
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn ferror(file: *mut Stream) -> c_int {
    let stream = stream!(file, 0);
    // SAFETY: a live stream.
    unsafe { host::ferror(stream.host) }
}

/// # Safety
/// As [`fgetc`]. `_buffer` is not used.
unsafe extern "win64" fn setvbuf(file: *mut Stream, _buffer: *mut c_char, mode: c_int, size: usize) -> c_int {
    let stream = stream!(file, -1);
    let host_mode = match mode {
        0x0000 => libc::_IOFBF,
        0x0040 => libc::_IOLBF,
        0x0004 => libc::_IONBF,
        _ => return refuse(libc::EINVAL, -1),
    };
    let buffered = host_mode != libc::_IONBF;
    if buffered && !(2..=i32::MAX as usize).contains(&size) {
        return refuse(libc::EINVAL, -1);
    }
    let mut own = Vec::<u8>::new();
    if buffered && own.try_reserve_exact(size).is_err() {
        set_host_errno(libc::ENOMEM);
        return -1;
    }
    let (at, room) = if buffered { (own.as_mut_ptr().cast(), size) } else { (null_mut(), 0) };
    let _held = stream.hold();
    // SAFETY: a live stream; `own` lives as long as the stream uses it: it is kept below, and the one
    // it replaces goes only after.
    let set = unsafe { host::setvbuf(stream.host, at, host_mode, room) };
    if set == 0 {
        *locked(&stream.buffer) = own;
    }
    set
}

/// # Safety
/// As [`fgetc`]; the others are null or writable.
unsafe extern "win64" fn _get_stream_buffer_pointers(
    file: *mut Stream,
    base: *mut *mut *mut c_char,
    next: *mut *mut *mut c_char,
    left: *mut *mut c_int,
) -> c_int {
    let window = stream!(file, libc::EINVAL).window.get();
    // SAFETY: the caller's promise; the fields live until `fclose`.
    unsafe {
        if !base.is_null() {
            *base = &raw mut (*window).base;
        }
        if !next.is_null() {
            *next = &raw mut (*window).next;
        }
        if !left.is_null() {
            *left = &raw mut (*window).left;
        }
    }
    0
}

/// # Safety
/// As [`fgetc`].
unsafe extern "win64" fn _lock_file(file: *mut Stream) {
    // `_unlock_file` gives it back.
    let _ = ManuallyDrop::new(stream!(file, ()).hold());
}

/// # Safety
/// As [`fgetc`]; this thread holds it.
unsafe extern "win64" fn _unlock_file(file: *mut Stream) {
    drop(Held(stream!(file, ())));
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        __acrt_iob_func, _set_fmode, __p__commode, _wfsopen, _fsopen, _wfopen, fopen, fclose, fflush, fgetc, fputc,
        fputs, ungetc, fgetwc, fputwc, ungetwc, fread, fwrite, fseek, _fseeki64, ftell, _ftelli64,
        fgetpos, fsetpos, rewind, ferror, setvbuf, _get_stream_buffer_pointers, _lock_file,
        _unlock_file;
        "getc" => fgetc,
        "putc" => fputc,
        "getwc" => fgetwc,
        "putwc" => fputwc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Folder;

    fn opened(folder: &Folder, name: &str, mode: &str) -> *mut Stream {
        let stream = open(Some(folder.windows(name)), Some(mode.to_owned()));
        assert!(!stream.is_null(), "{name} {mode}: errno {}", crate::errno());
        stream
    }

    #[test]
    fn text_mode_translates_line_ends_and_keeps_positions() {
        let folder = Folder::new("text");
        // SAFETY: streams opened and closed here, and buffers that hold what is asked for.
        unsafe {
            let f = opened(&folder, "a.txt", "w");
            assert_eq!(fwrite(c"one\ntwo\n".as_ptr().cast(), 2, 4, f), 4);
            assert_eq!(ftell(f), 10);
            assert_eq!(fputc(b'x'.into(), f), b'x'.into());
            assert_eq!(fclose(f), 0);
            assert_eq!(folder.read("a.txt"), b"one\r\ntwo\r\nx");

            let f = opened(&folder, "a.txt", "r");
            let mut out = [0u8; 20];
            assert_eq!(fread(out.as_mut_ptr().cast(), 1, 4, f), 4);
            assert_eq!((&out[..4], ftell(f)), (&b"one\n"[..], 5));
            assert_eq!(ungetc(b'\n'.into(), f), b'\n'.into());
            assert_eq!(fgetc(f), b'\n'.into());
            assert_eq!(fread(out.as_mut_ptr().cast(), 1, 20, f), 5);
            assert_eq!(&out[..5], b"two\nx");
            assert_eq!(fgetc(f), EOF);
            assert_eq!(ferror(f), 0);
            fclose(f);
        }
    }

    #[test]
    fn text_ends_at_ctrl_z_and_a_lone_return_stays() {
        let folder = Folder::new("ctrl-z");
        folder.write("a.txt", b"a\rb\r\x1Ac");
        // SAFETY: as above.
        unsafe {
            let f = opened(&folder, "a.txt", "rt");
            let read: Vec<c_int> = (0..6).map(|_| fgetc(f)).collect();
            assert_eq!(read, [97, 13, 98, 13, EOF, EOF]);
            fclose(f);
            let f = opened(&folder, "a.txt", "rb");
            assert_eq!((0..7).map(|_| fgetc(f)).filter(|&c| c != EOF).count(), 6);
            fclose(f);
        }
    }

    #[test]
    fn wide_characters_are_bytes_in_text_and_themselves_in_binary() {
        let folder = Folder::new("wide");
        // SAFETY: as above.
        unsafe {
            for (mode, bytes) in [("w", &b"A\r\n"[..]), ("wb", b"A\0\n\0\x16\x04")] {
                let f = opened(&folder, "w", mode);
                assert_eq!(fputwc(0x41, f), 0x41);
                assert_eq!(fputwc(0x0A, f), 0x0A);
                assert_eq!(fputwc(0x416, f), if mode == "w" { WEOF } else { 0x416 });
                fclose(f);
                assert_eq!(folder.read("w"), bytes);
            }
            let f = opened(&folder, "w", "rb");
            assert_eq!((fgetwc(f), fgetwc(f), ungetwc(0x0A, f), fgetwc(f), fgetwc(f), fgetwc(f)), (0x41, 0x0A, 0x0A, 0x0A, 0x416, WEOF));
            fclose(f);
        }
    }

    #[test]
    fn modes() {
        let host = |mode: &str| parse_mode(mode).map(|m| (m.host, m.text));
        assert_eq!(host("r"), Some(("re".into(), true)));
        assert_eq!(host("w+bD"), Some(("we+".into(), false)));
        for bad in ["", "b", "rtb", "q", "r, ccs=UTF-8"] {
            assert_eq!(host(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_failed_write_ends_there() {
        let folder = Folder::new("short");
        folder.write("a", b"");
        // SAFETY: as above.
        unsafe {
            let f = opened(&folder, "a", "r");
            assert_eq!(fwrite(c"one\ntwo".as_ptr().cast(), 1, 7, f), 0, "opened to read");
            assert_eq!(fputs(c"\n".as_ptr(), f), EOF);
            assert_eq!(crate::errno(), 9);
            fclose(f);
        }
    }

    #[test]
    fn a_buffer_of_the_callers_is_not_kept() {
        let folder = Folder::new("setvbuf");
        // SAFETY: as above.
        unsafe {
            let f = opened(&folder, "a", "wb");
            let mut theirs = vec![0u8; 64];
            assert_eq!(setvbuf(f, theirs.as_mut_ptr().cast(), 0, 64), 0);
            assert_eq!(fputs(c"kept".as_ptr(), f), 0);
            assert!(theirs.iter().all(|&b| b == 0));
            drop(theirs);
            assert_eq!(setvbuf(f, null_mut(), 4, 0), 0);
            assert_eq!(folder.read("a"), b"kept", "written before the buffer went");
            fclose(f);
        }
    }

    #[test]
    fn a_folder_or_a_missing_file_does_not_open() {
        let folder = Folder::new("missing");
        assert!(open(Some(folder.windows("")), Some("r".into())).is_null());
        assert_eq!(crate::errno(), 13);
        assert!(open(Some(folder.windows("no")), Some("r".into())).is_null());
        assert_eq!(crate::errno(), 2);
    }
}
