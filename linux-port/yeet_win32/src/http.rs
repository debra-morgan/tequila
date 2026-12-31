//! winhttp.dll, offline (src/net/net_pc.h): a session opens and keeps its options, no proxy is used,
//! and a connection to any server fails with `ERROR_WINHTTP_CANNOT_CONNECT`. So no connect or
//! request handle ever exists, and a call that takes one answers as for a wrong handle.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/stubs.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.
//! Left out: PengVIn's local achievements server and the request handles only it has.

use crate::sys::{fail, locked, log, set_last_error, spawn, wcslen, wide_to_string};
use crate::{BOOL, HANDLE};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};

const ERROR_SUCCESS: u32 = 0;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const ERROR_WINHTTP_INVALID_URL: u32 = 12005;
const ERROR_WINHTTP_UNRECOGNIZED_SCHEME: u32 = 12006;
const ERROR_WINHTTP_INCORRECT_HANDLE_TYPE: u32 = 12018;
const ERROR_WINHTTP_CANNOT_CONNECT: u32 = 12029;

const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
const WINHTTP_FLAG_ASYNC: u32 = 0x1000_0000;
const WINHTTP_OPTION_CONTEXT_VALUE: u32 = 45;
const WINHTTP_OPTION_PROXY: u32 = 38;
const WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING: u32 = 0x0000_0800;

type WinHttpCallback = unsafe extern "win64" fn(HANDLE, usize, u32, *mut c_void, u32);

#[derive(Clone, Copy, Default)]
struct HttpEvents {
    async_mode: bool,
    callback: usize,
    notify: u32,
}

/// A session.
#[derive(Default)]
struct HttpHandle {
    events: HttpEvents,
    context: usize,
    options: HashMap<u32, Vec<u8>>,
}

static HTTP_HANDLES: LazyLock<Mutex<HashMap<usize, HttpHandle>>> = LazyLock::new(Mutex::default);
static NEXT_HTTP_HANDLE: AtomicUsize = AtomicUsize::new(0x5100_0000);

fn is_any_http_handle(handle: HANDLE) -> bool {
    locked(&HTTP_HANDLES).contains_key(&(handle as usize))
}

/// A session whose close its callback has still to hear of.
struct Closing {
    handle: usize,
    events: HttpEvents,
    context: usize,
}

static CLOSING: LazyLock<(Mutex<(VecDeque<Closing>, bool)>, Condvar)> = LazyLock::new(Default::default);

fn tell_closed(job: &Closing) {
    let mut value = job.handle;
    // SAFETY: the title registered it as its WinHTTP status callback; only non-null ones get here.
    let callback: WinHttpCallback = unsafe { std::mem::transmute(job.events.callback) };
    // SAFETY: the standard signature; the information is the closed handle, as WinHTTP gives it.
    unsafe {
        callback(
            job.handle as HANDLE,
            job.context,
            WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
            (&raw mut value).cast(),
            size_of::<HANDLE>() as u32,
        )
    };
}

fn winhttp_worker() {
    let (lock, cv) = &*CLOSING;
    loop {
        let job = {
            let mut state = locked(lock);
            loop {
                if let Some(job) = state.0.pop_front() {
                    break job;
                }
                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        tell_closed(&job);
    }
}

/// An asynchronous session's callback runs on a thread of its own, after the call returned.
fn enqueue_closing(job: Closing) {
    let (lock, cv) = &*CLOSING;
    let first = {
        let mut state = locked(lock);
        state.0.push_back(job);
        cv.notify_one();
        !std::mem::replace(&mut state.1, true)
    };
    if first && !spawn("winhttp", winhttp_worker) {
        log("winhttp: no thread for callbacks; calling them inline");
        let left: Vec<Closing> = {
            let mut state = locked(lock);
            state.1 = false;
            state.0.drain(..).collect()
        };
        left.iter().for_each(tell_closed);
    }
}

/// A session where a request handle belongs is `ERROR_WINHTTP_INCORRECT_HANDLE_TYPE`; anything
/// else is no handle, as in Wine when `grab_object` fails.
fn winhttp_bad_handle<R: crate::sys::Failed>(handle: HANDLE) -> R {
    fail(if is_any_http_handle(handle) {
        ERROR_WINHTTP_INCORRECT_HANDLE_TYPE
    } else {
        ERROR_INVALID_HANDLE
    })
}

fn winhttp_once(what: &str, detail: String) {
    static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
    let line = format!("{what}: {detail}");
    if locked(&SEEN).insert(line.clone()) {
        log(&line);
    }
}

/// # Safety
/// As Windows' function; the names are not read.
#[unsafe(export_name = "pw32_WinHttpOpen")]
pub unsafe extern "win64" fn WinHttpOpen(
    _agent: *const u16,
    access: u32,
    _proxy: *const u16,
    _bypass: *const u16,
    flags: u32,
) -> HANDLE {
    if access != WINHTTP_ACCESS_TYPE_NO_PROXY {
        winhttp_once("HTTP proxy ignored", format!("access type {access}"));
    }
    let async_mode = flags & WINHTTP_FLAG_ASYNC != 0;
    let events = HttpEvents { async_mode, ..HttpEvents::default() };
    let key = NEXT_HTTP_HANDLE.fetch_add(4, Ordering::Relaxed);
    locked(&HTTP_HANDLES).insert(key, HttpHandle { events, ..HttpHandle::default() });
    key as HANDLE
}

/// Refuses every server: the port is offline.
///
/// # Safety
/// `server` is null or NUL-terminated.
#[unsafe(export_name = "pw32_WinHttpConnect")]
pub unsafe extern "win64" fn WinHttpConnect(
    session: HANDLE,
    server: *const u16,
    port: u16,
    _reserved: u32,
) -> HANDLE {
    if server.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if !is_any_http_handle(session) {
        return fail(ERROR_INVALID_HANDLE);
    }
    // SAFETY: a NUL-terminated server name.
    let name = unsafe { wide_to_string(server) }.unwrap_or_default();
    winhttp_once("HTTP connection refused, offline", format!("{name}:{port}"));
    fail(ERROR_WINHTTP_CANNOT_CONNECT)
}

macro_rules! needs_request {
    ($(fn $name:ident($handle:ident: HANDLE $(, $arg:ident: $ty:ty)*) -> $ret:ty;)+) => {$(
        /// # Safety
        /// Any arguments: only the handle is looked up, nothing is read or written.
        #[unsafe(export_name = concat!("pw32_", stringify!($name)))]
        pub unsafe extern "win64" fn $name($handle: HANDLE $(, $arg: $ty)*) -> $ret {
            winhttp_bad_handle($handle)
        }
    )+};
}

needs_request! {
    fn WinHttpOpenRequest(connect: HANDLE, _verb: *const u16, _object: *const u16, _version: *const u16, _referrer: *const u16, _types: *const *const u16, _flags: u32) -> HANDLE;
    fn WinHttpSendRequest(request: HANDLE, _headers: *const u16, _headers_len: u32, _optional: *mut c_void, _optional_len: u32, _total_len: u32, _context: usize) -> BOOL;
    fn WinHttpReceiveResponse(request: HANDLE, _reserved: *mut c_void) -> BOOL;
    fn WinHttpReadData(request: HANDLE, _buf: *mut c_void, _to_read: u32, _read: *mut u32) -> BOOL;
    fn WinHttpWriteData(request: HANDLE, _buf: *const c_void, _to_write: u32, _written: *mut u32) -> BOOL;
    fn WinHttpQueryDataAvailable(request: HANDLE, _available: *mut u32) -> BOOL;
    fn WinHttpQueryHeaders(request: HANDLE, _level: u32, _name: *const u16, _buf: *mut c_void, _buf_len: *mut u32, _index: *mut u32) -> BOOL;
    fn WinHttpAddRequestHeaders(request: HANDLE, _headers: *const u16, _len: u32, _flags: u32) -> BOOL;
}

unsafe fn copy_sized(value: &[u8], buf: *mut c_void, buf_len: *mut u32) -> BOOL {
    // SAFETY: the caller's size.
    let room = unsafe { *buf_len } as usize;
    // SAFETY: as above.
    unsafe { *buf_len = value.len() as u32 };
    if buf.is_null() || room < value.len() {
        return fail(ERROR_INSUFFICIENT_BUFFER);
    }
    // SAFETY: `buf` holds `room >= value.len()` bytes.
    unsafe { std::ptr::copy_nonoverlapping(value.as_ptr(), buf.cast::<u8>(), value.len()) };
    1
}

/// A session's option as `WinHttpSetOption` set it; one it never set is
/// `ERROR_INVALID_PARAMETER`. Too small a buffer is `ERROR_INSUFFICIENT_BUFFER` with the size
/// it needs. NULL is no session (Wine takes no global option on it).
#[unsafe(export_name = "pw32_WinHttpQueryOption")]
pub unsafe extern "win64" fn WinHttpQueryOption(
    handle: HANDLE,
    option: u32,
    buf: *mut c_void,
    buf_len: *mut u32,
) -> BOOL {
    let handles = locked(&HTTP_HANDLES);
    let Some(session) = handles.get(&(handle as usize)) else {
        drop(handles);
        return winhttp_bad_handle(handle);
    };
    if buf_len.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let Some(value) = session.options.get(&option) else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    // SAFETY: the caller's buffer and size.
    unsafe { copy_sized(value, buf, buf_len) }
}

#[unsafe(export_name = "pw32_WinHttpSetOption")]
pub unsafe extern "win64" fn WinHttpSetOption(
    handle: HANDLE,
    option: u32,
    buf: *mut c_void,
    buf_len: u32,
) -> BOOL {
    if option == WINHTTP_OPTION_PROXY {
        if is_any_http_handle(handle) {
            winhttp_once("HTTP proxy ignored", "WINHTTP_OPTION_PROXY".into());
            return 1;
        }
        return winhttp_bad_handle(handle);
    }
    if buf.is_null() && buf_len != 0 {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let len = if option == WINHTTP_OPTION_CONTEXT_VALUE { size_of::<usize>() } else { buf_len as usize };
    let value = if buf.is_null() {
        Vec::new()
    } else {
        // SAFETY: the caller's `len` bytes.
        unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) }.to_vec()
    };
    let mut handles = locked(&HTTP_HANDLES);
    let Some(target) = handles.get_mut(&(handle as usize)) else {
        drop(handles);
        return winhttp_bad_handle(handle);
    };
    if option == WINHTTP_OPTION_CONTEXT_VALUE {
        if let Ok(context) = value.as_slice().try_into() {
            target.context = usize::from_le_bytes(context);
        } else {
            target.context = 0;
        }
    }
    target.options.insert(option, value);
    1
}

#[unsafe(export_name = "pw32_WinHttpSetTimeouts")]
pub unsafe extern "win64" fn WinHttpSetTimeouts(
    handle: HANDLE,
    resolve: c_int,
    connect: c_int,
    send: c_int,
    receive: c_int,
) -> BOOL {
    if [resolve, connect, send, receive].iter().any(|&t| t < -1) {
        return fail(ERROR_INVALID_PARAMETER);
    }
    if is_any_http_handle(handle) {
        return 1;
    }
    winhttp_bad_handle(handle)
}

/// Closes a session; a callback that asked for `HANDLE_CLOSING` hears of it with the session's
/// context value.
///
/// # Safety
/// The callback is the title's, still loaded.
#[unsafe(export_name = "pw32_WinHttpCloseHandle")]
pub unsafe extern "win64" fn WinHttpCloseHandle(handle: HANDLE) -> BOOL {
    let key = handle as usize;
    let Some(closed) = locked(&HTTP_HANDLES).remove(&key) else {
        return fail(ERROR_INVALID_HANDLE);
    };
    let job = Closing { handle: key, events: closed.events, context: closed.context };
    if job.events.callback == 0 || job.events.notify & WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING == 0 {
        return 1;
    }
    if job.events.async_mode {
        enqueue_closing(job);
    } else {
        tell_closed(&job);
    }
    1
}

const WINHTTP_INVALID_STATUS_CALLBACK: *mut c_void = usize::MAX as *mut c_void;

#[unsafe(export_name = "pw32_WinHttpSetStatusCallback")]
pub unsafe extern "win64" fn WinHttpSetStatusCallback(
    handle: HANDLE,
    callback: *mut c_void,
    flags: u32,
    _reserved: usize,
) -> *mut c_void {
    if let Some(target) = locked(&HTTP_HANDLES).get_mut(&(handle as usize)) {
        target.events.notify = flags;
        return std::mem::replace(&mut target.events.callback, callback as usize) as *mut c_void;
    }
    let _: BOOL = winhttp_bad_handle(handle);
    WINHTTP_INVALID_STATUS_CALLBACK
}

const ICU_DECODE: u32 = 0x1000_0000;
const ICU_ESCAPE: u32 = 0x8000_0000;
const INTERNET_SCHEME_HTTP: c_int = 1;
const INTERNET_SCHEME_HTTPS: c_int = 2;

#[repr(C)]
pub struct URL_COMPONENTS {
    pub dwStructSize: u32,
    pub lpszScheme: *mut u16,
    pub dwSchemeLength: u32,
    pub nScheme: c_int,
    pub lpszHostName: *mut u16,
    pub dwHostNameLength: u32,
    pub nPort: u16,
    pub lpszUserName: *mut u16,
    pub dwUserNameLength: u32,
    pub lpszPassword: *mut u16,
    pub dwPasswordLength: u32,
    pub lpszUrlPath: *mut u16,
    pub dwUrlPathLength: u32,
    pub lpszExtraInfo: *mut u16,
    pub dwExtraInfoLength: u32,
}

const _: () = assert!(std::mem::size_of::<URL_COMPONENTS>() == 104);

const fn wch(c: u8) -> u16 {
    c as u16
}

fn find_wch(text: &[u16], c: u8, from: usize, to: usize) -> Option<usize> {
    let to = to.min(text.len());
    if from >= to {
        return None;
    }
    text[from..to]
        .iter()
        .position(|&u| u == wch(c))
        .map(|i| from + i)
}

fn ascii_ieq(text: &[u16], word: &str) -> bool {
    text.len() == word.len()
        && text
            .iter()
            .zip(word.bytes())
            .all(|(&u, b)| u < 128 && (u as u8).eq_ignore_ascii_case(&b))
}

fn hex_digit(u: Option<&u16>) -> Option<u32> {
    char::from_u32(u32::from(*u?))?.to_digit(16)
}

fn url_decode(src: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == wch(b'%')
            && let (Some(hi), Some(lo)) = (hex_digit(src.get(i + 1)), hex_digit(src.get(i + 2)))
        {
            out.push((hi * 16 + lo) as u16);
            i += 3;
        } else {
            out.push(src[i]);
            i += 1;
        }
    }
    out
}

fn url_needs_escape(u: u16) -> bool {
    const ESCAPED: &str = " \"#%<>[\\]^`{|}~";
    !(32..127).contains(&u) || ESCAPED.encode_utf16().any(|c| c == u)
}

// `escape_url` in Wine's url.c: escapes from the last `/` on; `None` for a
// code unit above 0xff.
fn url_escape(src: &[u16]) -> Option<Vec<u16>> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let Some(slash) = src.iter().rposition(|&u| u == wch(b'/')) else {
        return Some(src.to_vec());
    };
    let mut out = src[..slash].to_vec();
    for &u in &src[slash..] {
        if u > 0xff {
            return None;
        }
        if url_needs_escape(u) {
            out.extend([
                wch(b'%'),
                wch(HEX[usize::from(u >> 4)]),
                wch(HEX[usize::from(u & 0xf)]),
            ]);
        } else {
            out.push(u);
        }
    }
    Some(out)
}

struct CrackedUrl<'a> {
    text: &'a [u16],
    url: *const u16,
    url_len: usize,
    transformed: bool,
    flags: u32,
    overflow: bool,
}

impl CrackedUrl<'_> {
    // `set_component` in Wine's url.c. A zero length skips the part; a NULL
    // buffer gets a pointer into the caller's URL; a buffer gets a copy.
    unsafe fn set(
        &mut self,
        buf: &mut *mut u16,
        cap: &mut u32,
        at: Option<usize>,
        n: usize,
    ) -> u32 {
        if !buf.is_null() && *cap == 0 {
            return ERROR_INVALID_PARAMETER;
        }
        if *cap == 0 {
            return ERROR_SUCCESS;
        }
        if buf.is_null() {
            if n != 0 && self.flags & (ICU_DECODE | ICU_ESCAPE) != 0 {
                return ERROR_INVALID_PARAMETER;
            }
            // Wine points an empty part into its freed copy; the URL's end
            // is the same empty string and stays valid.
            *buf = match at {
                None => null_mut(),
                // SAFETY: within or one past the caller's URL.
                Some(_) if self.transformed => unsafe { self.url.add(self.url_len) }.cast_mut(),
                // SAFETY: as above.
                Some(i) => unsafe { self.url.add(i) }.cast_mut(),
            };
            *cap = n as u32;
        } else if n >= *cap as usize {
            *cap = n as u32 + 1;
            self.overflow = true;
        } else {
            // SAFETY: `text[at..at + n]` is in bounds and the caller's buffer
            // holds `*cap > n` code units.
            unsafe {
                std::ptr::copy_nonoverlapping(self.text.as_ptr().add(at.unwrap_or(0)), *buf, n);
                *buf.add(n) = 0;
            }
            *cap = n as u32;
        }
        ERROR_SUCCESS
    }
}

fn parse_port(text: &[u16], from: usize, to: usize) -> Result<u16, u32> {
    let mut port = 0u32;
    for &u in text.get(from..to.min(text.len())).unwrap_or(&[]) {
        if !(wch(b'0')..=wch(b'9')).contains(&u) {
            break;
        }
        port = port * 10 + u32::from(u - wch(b'0'));
        if port > 65535 {
            return Err(ERROR_WINHTTP_INVALID_URL);
        }
    }
    Ok(port as u16)
}

macro_rules! crack_set {
    ($c:expr, $buf:expr, $cap:expr, $at:expr, $n:expr) => {
        // SAFETY: `$buf` and `$cap` are the caller's component pair.
        match unsafe { $c.set(&mut $buf, &mut $cap, $at, $n) } {
            ERROR_SUCCESS => {}
            err => return Err(err),
        }
    };
}

fn crack_url(c: &mut CrackedUrl, uc: &mut URL_COMPONENTS, colon: usize) -> Result<c_int, u32> {
    let t = c.text;
    let n = t.len();
    let ch = |i: usize| t.get(i).copied().unwrap_or(0);
    let (scheme, default_port) = if ascii_ieq(&t[..colon], "http") {
        (INTERNET_SCHEME_HTTP, 80)
    } else if ascii_ieq(&t[..colon], "https") {
        (INTERNET_SCHEME_HTTPS, 443)
    } else {
        return Err(ERROR_WINHTTP_UNRECOGNIZED_SCHEME);
    };
    crack_set!(c, uc.lpszScheme, uc.dwSchemeLength, Some(0), colon);

    let mut p = colon + 1;
    if ch(p) != wch(b'/') || ch(p + 1) != wch(b'/') {
        return Err(ERROR_WINHTTP_INVALID_URL);
    }
    p += 2;
    if ch(p) == 0 {
        return Err(ERROR_WINHTTP_INVALID_URL);
    }

    match find_wch(t, b'@', p, n) {
        Some(q) if find_wch(t, b'/', p, q).is_none() => {
            if let Some(r) = find_wch(t, b':', p, q) {
                crack_set!(c, uc.lpszUserName, uc.dwUserNameLength, Some(p), r - p);
                let r = r + 1;
                crack_set!(c, uc.lpszPassword, uc.dwPasswordLength, Some(r), q - r);
            } else {
                crack_set!(c, uc.lpszUserName, uc.dwUserNameLength, Some(p), q - p);
                crack_set!(c, uc.lpszPassword, uc.dwPasswordLength, None, 0);
            }
            p = q + 1;
        }
        _ => {
            crack_set!(c, uc.lpszUserName, uc.dwUserNameLength, None, 0);
            crack_set!(c, uc.lpszPassword, uc.dwPasswordLength, None, 0);
        }
    }

    if let Some(q) = find_wch(t, b'/', p, n) {
        if let Some(r) = find_wch(t, b':', p, q) {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), r - p);
            uc.nPort = if q == r + 1 {
                default_port
            } else {
                parse_port(t, r + 1, q)?
            };
        } else {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), q - p);
            uc.nPort = default_port;
        }
        if let Some(r) = find_wch(t, b'?', q, n) {
            // With no room asked for extra info the query stays in the path.
            if uc.dwExtraInfoLength != 0 {
                crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(q), r - q);
                crack_set!(c, uc.lpszExtraInfo, uc.dwExtraInfoLength, Some(r), n - r);
            } else {
                crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(q), n - q);
            }
        } else {
            crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(q), n - q);
            crack_set!(c, uc.lpszExtraInfo, uc.dwExtraInfoLength, Some(n), 0);
        }
    } else {
        if let Some(r) = find_wch(t, b':', p, n) {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), r - p);
            uc.nPort = if ch(r + 1) == 0 {
                default_port
            } else {
                parse_port(t, r + 1, n)?
            };
        } else {
            crack_set!(c, uc.lpszHostName, uc.dwHostNameLength, Some(p), n - p);
            uc.nPort = default_port;
        }
        crack_set!(c, uc.lpszUrlPath, uc.dwUrlPathLength, Some(n), 0);
        crack_set!(c, uc.lpszExtraInfo, uc.dwExtraInfoLength, Some(n), 0);
    }
    Ok(scheme)
}

#[unsafe(export_name = "pw32_WinHttpCrackUrl")]
pub unsafe extern "win64" fn WinHttpCrackUrl(
    url: *const u16,
    len: u32,
    flags: u32,
    uc: *mut URL_COMPONENTS,
) -> BOOL {
    // SAFETY: `uc` is null or the caller's `URL_COMPONENTS`.
    let Some(uc) = (unsafe { uc.as_mut() }) else {
        return fail(ERROR_INVALID_PARAMETER);
    };
    if url.is_null() || uc.dwStructSize as usize != std::mem::size_of::<URL_COMPONENTS>() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let url_len = if len == 0 {
        // SAFETY: with no length the URL is NUL-terminated.
        unsafe { wcslen(url) }
    } else {
        len as usize
    };
    // SAFETY: the caller's URL holds `url_len` code units.
    let raw = unsafe { std::slice::from_raw_parts(url, url_len) };
    let owned = if flags & ICU_ESCAPE != 0 {
        let Some(escaped) = url_escape(raw) else {
            return fail(ERROR_INVALID_PARAMETER);
        };
        Some(escaped)
    } else if flags & ICU_DECODE != 0 {
        Some(url_decode(raw))
    } else {
        None
    };
    let text = owned.as_deref().unwrap_or(raw);
    let Some(colon) = find_wch(text, b':', 0, text.len()) else {
        return fail(ERROR_WINHTTP_UNRECOGNIZED_SCHEME);
    };
    let mut c = CrackedUrl {
        text,
        url,
        url_len,
        transformed: owned.is_some(),
        flags,
        overflow: false,
    };
    let err = match crack_url(&mut c, uc, colon) {
        Ok(scheme) => {
            uc.nScheme = scheme;
            if c.overflow {
                ERROR_INSUFFICIENT_BUFFER
            } else {
                ERROR_SUCCESS
            }
        }
        Err(err) => err,
    };
    set_last_error(err);
    BOOL::from(err == ERROR_SUCCESS)
}

// They look into the build machine's side of `sys` or `host`.
#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::sys::{last_error, wide_nul};
    use std::ptr::null;

    fn open(flags: u32) -> HANDLE {
        unsafe { WinHttpOpen(null(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), flags) }
    }

    #[test]
    fn every_server_is_refused() {
        let session = open(WINHTTP_FLAG_ASYNC);
        assert!(!session.is_null());
        let host = wide_nul("example.com");
        assert!(unsafe { WinHttpConnect(session, host.as_ptr(), 443, 0) }.is_null());
        assert_eq!(last_error(), ERROR_WINHTTP_CANNOT_CONNECT);
        assert_eq!(unsafe { WinHttpReceiveResponse(session, null_mut()) }, 0);
        assert_eq!(last_error(), ERROR_WINHTTP_INCORRECT_HANDLE_TYPE);
        assert_eq!(unsafe { WinHttpCloseHandle(session) }, 1);
        assert_eq!(unsafe { WinHttpCloseHandle(session) }, 0);
        assert_eq!(last_error(), ERROR_INVALID_HANDLE);
        assert!(unsafe { WinHttpConnect(session, host.as_ptr(), 443, 0) }.is_null());
        assert_eq!(last_error(), ERROR_INVALID_HANDLE);
    }

    #[test]
    fn options_read_back() {
        let session = open(0);
        let mut value = 0xA00u32;
        let mut got = 0u32;
        let mut len = 2u32;
        let ptr = (&raw mut value).cast();
        assert_eq!(unsafe { WinHttpSetOption(session, 84, ptr, 4) }, 1);
        let out: *mut c_void = (&raw mut got).cast();
        assert_eq!(unsafe { WinHttpQueryOption(session, 84, out, &mut len) }, 0);
        assert_eq!((last_error(), len), (ERROR_INSUFFICIENT_BUFFER, 4));
        assert_eq!(unsafe { WinHttpQueryOption(session, 84, out, &mut len) }, 1);
        assert_eq!(got, 0xA00);
        assert_eq!(unsafe { WinHttpSetTimeouts(session, 0, 0, 0, -2) }, 0);
        assert_eq!(unsafe { WinHttpSetTimeouts(session, 0, 0, 0, 0) }, 1);
    }

    unsafe extern "win64" fn heard(h: HANDLE, context: usize, status: u32, info: *mut c_void, len: u32) {
        assert_eq!((status, len), (WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING, 8));
        assert_eq!(unsafe { *info.cast::<usize>() }, h as usize);
        // SAFETY: the test's sender, alive until it received.
        let tell = unsafe { &*(context as *const std::sync::mpsc::SyncSender<std::thread::ThreadId>) };
        tell.send(std::thread::current().id()).unwrap();
    }

    #[test]
    fn a_close_is_told_on_the_right_thread() {
        for flags in [0, WINHTTP_FLAG_ASYNC] {
            let (tell, told) = std::sync::mpsc::sync_channel::<std::thread::ThreadId>(1);
            let session = open(flags);
            let mut context = &raw const tell as usize;
            let ptr = (&raw mut context).cast();
            assert_eq!(unsafe { WinHttpSetOption(session, WINHTTP_OPTION_CONTEXT_VALUE, ptr, 8) }, 1);
            let old = unsafe { WinHttpSetStatusCallback(session, heard as *mut c_void, u32::MAX, 0) };
            assert!(old.is_null());
            assert_eq!(unsafe { WinHttpCloseHandle(session) }, 1);
            assert_eq!(told.recv().unwrap() == std::thread::current().id(), flags == 0);
        }
    }

    #[test]
    fn a_url_comes_apart() {
        let url = wide_nul("https://host.example:8443/a/b?c=d");
        // SAFETY: all fields may be zero.
        let mut uc: URL_COMPONENTS = unsafe { std::mem::zeroed() };
        uc.dwStructSize = size_of::<URL_COMPONENTS>() as u32;
        (uc.dwHostNameLength, uc.dwUrlPathLength, uc.dwExtraInfoLength) = (1, 1, 1);
        assert_eq!(unsafe { WinHttpCrackUrl(url.as_ptr(), 0, 0, &mut uc) }, 1);
        assert_eq!((uc.nScheme, uc.nPort), (INTERNET_SCHEME_HTTPS, 8443));
        assert_eq!((uc.dwHostNameLength, uc.dwUrlPathLength, uc.dwExtraInfoLength), (12, 4, 4));
        assert_eq!(uc.lpszHostName.cast_const(), url[8..].as_ptr());
        let bad = wide_nul("ftp://host/");
        assert_eq!(unsafe { WinHttpCrackUrl(bad.as_ptr(), 0, 0, &mut uc) }, 0);
        assert_eq!(last_error(), ERROR_WINHTTP_UNRECOGNIZED_SCHEME);
    }
}
