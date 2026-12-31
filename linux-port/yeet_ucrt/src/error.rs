//! errno, the invalid-parameter handler, and the ends of the process that are errors.

use std::cell::{Cell, UnsafeCell};
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::ptr::null;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::text::wide_string;

thread_local! {
    static ERRNO: Cell<c_int> = const { Cell::new(0) };
    static STRERROR: UnsafeCell<[u8; 64]> = const { UnsafeCell::new([0; 64]) };
}

extern "win64" fn _errno() -> *mut c_int {
    ERRNO.with(Cell::as_ptr)
}

/// MSVC's `errno` value for a host (glibc) one: the two agree up to `ERANGE` (34), past it MSVC
/// numbers its own (`ENAMETOOLONG` 38, `ENOTEMPTY` 41, the POSIX supplement from 100).
fn msvc_errno(host: c_int) -> c_int {
    match host {
        libc::ETXTBSY => 139,
        0..=34 => host,
        libc::EDEADLK => 36,
        libc::ENAMETOOLONG => 38,
        libc::ENOLCK => 39,
        libc::ENOSYS => 40,
        libc::ENOTEMPTY => 41,
        libc::EILSEQ => 42,
        libc::EADDRINUSE => 100,
        libc::EADDRNOTAVAIL => 101,
        libc::EAFNOSUPPORT => 102,
        libc::EALREADY => 103,
        libc::EBADMSG => 104,
        libc::ECANCELED => 105,
        libc::ECONNABORTED => 106,
        libc::ECONNREFUSED => 107,
        libc::ECONNRESET => 108,
        libc::EDESTADDRREQ => 109,
        libc::EHOSTUNREACH => 110,
        libc::EIDRM => 111,
        libc::EINPROGRESS => 112,
        libc::EISCONN => 113,
        libc::ELOOP => 114,
        libc::EMSGSIZE => 115,
        libc::ENETDOWN => 116,
        libc::ENETRESET => 117,
        libc::ENETUNREACH => 118,
        libc::ENOBUFS => 119,
        libc::ENODATA => 120,
        libc::ENOLINK => 121,
        libc::ENOMSG => 122,
        libc::ENOPROTOOPT => 123,
        libc::ENOTCONN => 126,
        libc::ENOTRECOVERABLE => 127,
        libc::ENOTSOCK => 128,
        libc::EOPNOTSUPP => 130,
        libc::EOVERFLOW => 132,
        libc::EOWNERDEAD => 133,
        libc::EPROTO => 134,
        libc::EPROTONOSUPPORT => 135,
        libc::EPROTOTYPE => 136,
        libc::ETIME => 137,
        libc::ETIMEDOUT => 138,
        _ => 131,
    }
}

/// Sets errno from the host's value.
pub(crate) fn set_host_errno(host: c_int) {
    ERRNO.set(msvc_errno(host));
}

/// Sets errno from the host call that just failed.
pub(crate) fn set_last_errno() {
    set_host_errno(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO));
}

/// The calling thread's errno, in MSVC's numbers.
pub fn errno() -> c_int {
    ERRNO.get()
}

/// Sets errno, for the C runtime functions that are elsewhere (rust/yeet_win32/src/crt).
pub fn set_errno(code: c_int) {
    ERRNO.set(code);
}

/// Tells the title's handler of an invalid parameter; without one the process ends.
pub fn invalid_parameter() {
    _invalid_parameter_noinfo();
}

/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn _get_errno(out: *mut c_int) -> c_int {
    if out.is_null() {
        return refuse(libc::EINVAL, libc::EINVAL);
    }
    // SAFETY: not null; the caller's promise.
    unsafe { *out = errno() };
    0
}

extern "win64" fn _set_errno(value: c_int) -> c_int {
    ERRNO.set(value);
    0
}

const MSVC_ERRLIST: [&str; 43] = [
    "No error",
    "Operation not permitted",
    "No such file or directory",
    "No such process",
    "Interrupted function call",
    "Input/output error",
    "No such device or address",
    "Arg list too long",
    "Exec format error",
    "Bad file descriptor",
    "No child processes",
    "Resource temporarily unavailable",
    "Not enough space",
    "Permission denied",
    "Bad address",
    "Unknown error",
    "Resource device",
    "File exists",
    "Improper link",
    "No such device",
    "Not a directory",
    "Is a directory",
    "Invalid argument",
    "Too many open files in system",
    "Too many open files",
    "Inappropriate I/O control operation",
    "Unknown error",
    "File too large",
    "No space left on device",
    "Invalid seek",
    "Read-only file system",
    "Too many links",
    "Broken pipe",
    "Domain error",
    "Result too large",
    "Unknown error",
    "Resource deadlock avoided",
    "Unknown error",
    "Filename too long",
    "No locks available",
    "Function not implemented",
    "Directory not empty",
    "Illegal byte sequence",
];

fn msvc_error_text(errnum: c_int) -> &'static str {
    usize::try_from(errnum)
        .ok()
        .and_then(|i| MSVC_ERRLIST.get(i))
        .copied()
        .unwrap_or("Unknown error")
}

/// The text is the thread's own, until its next call.
extern "win64" fn strerror(errnum: c_int) -> *mut c_char {
    let text = msvc_error_text(errnum).as_bytes();
    STRERROR.with(|buf| {
        let p = buf.get().cast::<u8>();
        // SAFETY: every message is shorter than the buffer; only this thread uses it.
        unsafe {
            std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
            p.add(text.len()).write(0);
        }
        p.cast()
    })
}

/// The end of a process that can't go on: `why` on standard error, then SIGABRT.
pub(crate) fn die(why: &str) -> ! {
    eprintln!("yeet_ucrt: {why}");
    // SAFETY: ends the process.
    unsafe { libc::abort() }
}

extern "win64" fn abort() -> ! {
    die("abort() was called")
}

/// `set_terminate` is not here, so there is never a handler of the title's to call.
extern "win64" fn terminate() -> ! {
    die("terminate() was called: a C++ exception nobody catches, or one thrown while another unwinds")
}

/// # Safety
/// `expr` and `file` are null or NUL-terminated.
unsafe extern "win64" fn _wassert(expr: *const u16, file: *const u16, line: c_uint) -> ! {
    // SAFETY: the caller's promise.
    let [expr, file] = [expr, file].map(|text| unsafe { wide_string(text) }.unwrap_or_else(|| "(null)".to_owned()));
    die(&format!("Assertion failed: {expr}, file {file}, line {line}"))
}

extern "win64" fn _invoke_watson(
    _expr: *const u16,
    _func: *const u16,
    _file: *const u16,
    _line: c_uint,
    _reserved: usize,
) -> ! {
    die("_invoke_watson: an invalid parameter ended the process")
}

type InvalidParameterHandler = unsafe extern "win64" fn(*const u16, *const u16, *const u16, c_uint, usize);

static INVALID_PARAMETER_HANDLER: AtomicUsize = AtomicUsize::new(0);

extern "win64" fn _set_invalid_parameter_handler(handler: usize) -> usize {
    INVALID_PARAMETER_HANDLER.swap(handler, Ordering::AcqRel)
}

extern "win64" fn _get_invalid_parameter_handler() -> usize {
    INVALID_PARAMETER_HANDLER.load(Ordering::Acquire)
}

/// Calls the title's handler, which may return; without one the process ends, as on Windows.
extern "win64" fn _invalid_parameter_noinfo() {
    match INVALID_PARAMETER_HANDLER.load(Ordering::Acquire) {
        0 => die("an invalid parameter reached the C runtime and the title set no handler"),
        handler => {
            // SAFETY: what the title registered with `_set_invalid_parameter_handler`.
            let handler: InvalidParameterHandler = unsafe { std::mem::transmute(handler) };
            // SAFETY: the arguments a release build of the C runtime passes.
            unsafe { handler(null(), null(), null(), 0, 0) };
        }
    }
}

extern "win64" fn _invalid_parameter_noinfo_noreturn() -> ! {
    _invalid_parameter_noinfo();
    die("an invalid parameter reached the C runtime, and the title's handler returned")
}

/// Sets errno, tells the handler, and answers `answer` if that returns.
#[cold]
pub(crate) fn refuse<T>(host_errno: c_int, answer: T) -> T {
    set_host_errno(host_errno);
    _invalid_parameter_noinfo();
    answer
}

/// The title never sets a signal handler this could call: go on searching.
extern "win64" fn _seh_filter_dll(_code: u32, _info: *mut c_void) -> c_int {
    const EXCEPTION_CONTINUE_SEARCH: c_int = 0;
    EXCEPTION_CONTINUE_SEARCH
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        _errno, _get_errno, _set_errno, strerror, abort, terminate, _wassert, _invoke_watson,
        _set_invalid_parameter_handler, _get_invalid_parameter_handler, _invalid_parameter_noinfo,
        _invalid_parameter_noinfo_noreturn, _seh_filter_dll;
        "_seh_filter_exe" => _seh_filter_dll,
    }
}
