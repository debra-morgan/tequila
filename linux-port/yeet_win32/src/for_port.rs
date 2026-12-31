//! Windows functions port.dll imports and the title doesn't, for a Linux process that maps port.dll
//! as it is (notes/linux-build.md): user32's formatting and message box, winmm, bcryptprimitives, the
//! user's name, opening a link, and COM and DXGI.

use std::collections::BTreeSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use yeet_com::{E_INVALIDARG, E_NOTIMPL, E_POINTER, Guid, S_OK};

use crate::crt::for_port::format_into;
use crate::sys::{fail, fill_random, locked, log, wide_nul};
use crate::{BOOL, FALSE, HRESULT, TRUE};

const ERROR_NOT_SUPPORTED: u32 = 50;

/// The most `wsprintf` writes, with its NUL.
const WSPRINTF_MAX: usize = 1024;

/// `args` are the caller's arguments after the format, one in every 8 bytes.
///
/// # Safety
/// `out` has room for the text, at most 1024 bytes; `format` is NUL-terminated and `args` fit it.
unsafe extern "win64" fn wsprintf(out: *mut u8, format: *const u8, args: *const u64) -> c_int {
    // SAFETY: the caller's promise.
    unsafe { format_into(out, WSPRINTF_MAX, format, args) as c_int }
}

/// Puts the two arguments that came in registers next to the others, in the room the caller keeps for
/// them, and gives [`wsprintf`] their address.
#[unsafe(naked)]
unsafe extern "win64" fn wsprintfA(out: *mut u8, format: *const u8, first: u64, second: u64) -> c_int {
    core::arch::naked_asm!(
        "mov [rsp + 24], r8",
        "mov [rsp + 32], r9",
        "lea r8, [rsp + 24]",
        "jmp {wsprintf}",
        wsprintf = sym wsprintf,
    )
}

/// There is no box to show: the text goes to the log, and the call fails.
///
/// # Safety
/// `text` and `title` are null or NUL-terminated.
unsafe extern "win64" fn MessageBoxA(
    _owner: *mut c_void,
    text: *const c_char,
    title: *const c_char,
    _kind: u32,
) -> c_int {
    let read = |s: *const c_char| {
        // SAFETY: not null; the caller's promise.
        if s.is_null() { "".into() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy() }
    };
    log(&format!("message box: {}: {}", read(title), read(text)));
    fail::<BOOL>(ERROR_NOT_SUPPORTED)
}

/// Linux's timers are finer than any period asked for here.
extern "win64" fn timeBeginPeriod(period: u32) -> u32 {
    const TIMERR_NOCANDO: u32 = 97;
    if period == 0 { TIMERR_NOCANDO } else { 0 }
}

/// # Safety
/// `out` has room for `len` bytes.
unsafe extern "win64" fn ProcessPrng(out: *mut u8, len: usize) -> BOOL {
    if len == 0 {
        return TRUE;
    }
    if out.is_null() {
        return FALSE;
    }
    // SAFETY: the caller's promise.
    let out = unsafe { std::slice::from_raw_parts_mut(out, len) };
    if fill_random(out) { TRUE } else { FALSE }
}

/// The name the host's session has, as Wine gives it.
///
/// # Safety
/// `len` is null or writable, and `out` null or holds `*len` units.
unsafe extern "win64" fn GetUserNameW(out: *mut u16, len: *mut u32) -> BOOL {
    const ERROR_INVALID_PARAMETER: u32 = 87;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const ERROR_NONE_MAPPED: u32 = 1332;
    if len.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    let Some(name) = std::env::var("USER").ok().filter(|name| !name.is_empty()) else {
        return fail(ERROR_NONE_MAPPED);
    };
    let name = wide_nul(&name);
    // SAFETY: the caller's promise.
    unsafe {
        let room = len.replace(name.len() as u32);
        if out.is_null() || (room as usize) < name.len() {
            return fail(ERROR_INSUFFICIENT_BUFFER);
        }
        out.copy_from_nonoverlapping(name.as_ptr(), name.len());
    }
    TRUE
}

/// Opens web links in the host's browser; anything else is refused.
///
/// # Safety
/// `verb` and `file` are null or NUL-terminated.
unsafe extern "win64" fn ShellExecuteW(
    _owner: *mut c_void,
    verb: *const u16,
    file: *const u16,
    _arguments: *const u16,
    _folder: *const u16,
    _show: c_int,
) -> usize {
    const SE_ERR_ACCESSDENIED: usize = 5;
    const SE_ERR_NOASSOC: usize = 31;
    const DONE: usize = 42;
    let read = |s: *const u16| {
        // SAFETY: null or NUL-terminated, the caller's promise.
        (!s.is_null()).then(|| unsafe {
            let len = (0..).take_while(|&i| *s.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(s, len))
        })
    };
    let link = read(file).filter(|link| link.starts_with("https://") || link.starts_with("http://"));
    let (Some(link), "open") = (link, read(verb).as_deref().unwrap_or("open")) else {
        log("ShellExecuteW: only web links can be opened; refused");
        return SE_ERR_NOASSOC;
    };
    match std::process::Command::new("xdg-open").arg(link).spawn() {
        Ok(mut child) => {
            // So that it doesn't stay a zombie.
            std::thread::spawn(move || child.wait());
            DONE
        }
        Err(e) => {
            log(&format!("ShellExecuteW: xdg-open: {e}"));
            SE_ERR_ACCESSDENIED
        }
    }
}

/// Sets the object asked for to none, if there is a place for it, and refuses with `code`.
///
/// # Safety
/// `out` is null or writable.
unsafe fn no_object(what: &'static str, out: *mut *mut c_void, code: HRESULT) -> HRESULT {
    static SAID: Mutex<BTreeSet<&str>> = Mutex::new(BTreeSet::new());
    if locked(&SAID).insert(what) {
        log(&format!("{what} is not supported; refused"));
    }
    if !out.is_null() {
        // SAFETY: not null; the caller's promise.
        unsafe { out.write(null_mut()) };
    }
    code
}

const DXGI_ERROR_UNSUPPORTED: HRESULT = 0x887A_0004_u32 as i32;

/// Functions that make an object, and don't: their arguments, the last of them the object's place.
macro_rules! no_object {
    ($($name:ident($($arg:ident: $ty:ty),*; $out:ident) = $code:expr;)+) => {
        $(unsafe extern "win64" fn $name($($arg: $ty,)* $out: *mut *mut c_void) -> HRESULT {
            $(let _ = $arg;)*
            // SAFETY: the caller's place for the object.
            unsafe { no_object(stringify!($name), $out, $code) }
        })+
    };
}

no_object! {
    CreateDXGIFactory1(iid: *const Guid; out) = DXGI_ERROR_UNSUPPORTED;
    CreateDXGIFactory2(flags: u32, iid: *const Guid; out) = DXGI_ERROR_UNSUPPORTED;
    CoCreateFreeThreadedMarshaler(outer: *mut c_void; out) = E_NOTIMPL;
    CoGetInterfaceAndReleaseStream(stream: *mut c_void, iid: *const Guid; out) = E_NOTIMPL;
    CoGetObjectContext(iid: *const Guid; out) = E_NOTIMPL;
    CoGetContextToken(; out) = E_NOTIMPL;
    CoMarshalInterThreadInterfaceInStream(iid: *const Guid, object: *mut c_void; out) = E_NOTIMPL;
    CreateStreamOnHGlobal(memory: *mut c_void, free: BOOL; out) = E_NOTIMPL;
    GetHGlobalFromStream(stream: *mut c_void; out) = E_NOTIMPL;
}

/// No call left an error object: nothing here makes any.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn GetErrorInfo(_reserved: u32, out: *mut *mut c_void) -> HRESULT {
    const S_FALSE: HRESULT = 1;
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: not null; the caller's promise.
    unsafe { out.write(null_mut()) };
    S_FALSE
}

/// # Safety
/// `kind` and `qualifier` are null or writable.
unsafe extern "win64" fn CoGetApartmentType(kind: *mut i32, qualifier: *mut i32) -> HRESULT {
    const CO_E_NOTINITIALIZED: HRESULT = 0x8004_01F0_u32 as i32;
    const STA: i32 = 0;
    const MTA: i32 = 1;
    if kind.is_null() || qualifier.is_null() {
        return E_INVALIDARG;
    }
    let Some(single) = crate::com::apartment() else {
        return CO_E_NOTINITIALIZED;
    };
    // SAFETY: not null; the caller's promise.
    unsafe {
        kind.write(if single { STA } else { MTA });
        qualifier.write(0);
    }
    S_OK
}

static SERVER_USERS: AtomicU32 = AtomicU32::new(0);

extern "win64" fn CoAddRefServerProcess() -> u32 {
    SERVER_USERS.fetch_add(1, Ordering::Relaxed) + 1
}

extern "win64" fn CoReleaseServerProcess() -> u32 {
    SERVER_USERS.fetch_sub(1, Ordering::Relaxed) - 1
}

pub(crate) fn export(dll: &str, name: &str) -> Option<usize> {
    let function = match (dll, name) {
        ("user32", "wsprintfA") => wsprintfA as *const (),
        ("user32", "MessageBoxA") => MessageBoxA as *const (),
        ("winmm", "timeBeginPeriod") => timeBeginPeriod as *const (),
        ("bcryptprimitives", "ProcessPrng") => ProcessPrng as *const (),
        ("advapi32", "GetUserNameW") => GetUserNameW as *const (),
        ("shell32", "ShellExecuteW") => ShellExecuteW as *const (),
        ("oleaut32", "GetErrorInfo") => GetErrorInfo as *const (),
        ("dxgi", "CreateDXGIFactory1") => CreateDXGIFactory1 as *const (),
        ("dxgi", "CreateDXGIFactory2") => CreateDXGIFactory2 as *const (),
        ("ole32" | "combase", _) => match name {
            "CoAddRefServerProcess" => CoAddRefServerProcess as *const (),
            "CoReleaseServerProcess" => CoReleaseServerProcess as *const (),
            "CoGetApartmentType" => CoGetApartmentType as *const (),
            "CoGetContextToken" => CoGetContextToken as *const (),
            "CoGetObjectContext" => CoGetObjectContext as *const (),
            "CoCreateFreeThreadedMarshaler" => CoCreateFreeThreadedMarshaler as *const (),
            "CoGetInterfaceAndReleaseStream" => CoGetInterfaceAndReleaseStream as *const (),
            "CoMarshalInterThreadInterfaceInStream" => CoMarshalInterThreadInterfaceInStream as *const (),
            "CreateStreamOnHGlobal" => CreateStreamOnHGlobal as *const (),
            "GetHGlobalFromStream" => GetHGlobalFromStream as *const (),
            _ => return None,
        },
        _ => return None,
    };
    Some(function as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_from_registers_and_the_stack() {
        type Print = unsafe extern "win64" fn(*mut u8, *const u8, ...) -> c_int;
        // SAFETY: the C declaration of the function.
        let print: Print = unsafe { std::mem::transmute(export("user32", "wsprintfA").unwrap()) };
        let mut out = [b'#'; WSPRINTF_MAX + 1];
        let long = std::ffi::CString::new([b'x'; 2000]).unwrap();
        // SAFETY: a buffer of the size wsprintf needs, and arguments that fit the formats.
        unsafe {
            let n = print(
                out.as_mut_ptr(),
                c"%u|%s|%p|%d|%x".as_ptr().cast(),
                7u32,
                c"text".as_ptr(),
                0x1234usize,
                -5i32,
                0xabu32,
            );
            assert_eq!(&out[..n as usize + 1], b"7|text|0000000000001234|-5|ab\0");
            assert_eq!(print(out.as_mut_ptr(), c"%s".as_ptr().cast(), long.as_ptr()), 1023);
        }
        assert_eq!(out[1022..], *b"x\0#");
    }

    #[test]
    fn com_and_dxgi_make_nothing() {
        let mut object = std::ptr::dangling_mut::<c_void>();
        let (mut kind, mut qualifier) = (9, 9);
        // SAFETY: locals.
        unsafe {
            assert_eq!(CreateDXGIFactory2(0, std::ptr::null(), &mut object), DXGI_ERROR_UNSUPPORTED);
            assert!(object.is_null());
            assert!(CoGetApartmentType(&mut kind, &mut qualifier) < 0);
            crate::com::CoInitializeEx(null_mut(), 0);
            assert_eq!((CoGetApartmentType(&mut kind, &mut qualifier), kind, qualifier), (S_OK, 1, 0));
            crate::com::CoUninitialize();
            let file: Vec<u16> = wide_nul("/etc/passwd");
            let null = std::ptr::null();
            assert!(ShellExecuteW(null_mut(), null, file.as_ptr(), null, null, 0) <= 32);
        }
        assert_eq!((CoAddRefServerProcess(), CoReleaseServerProcess()), (1, 0));
    }

    #[test]
    fn random_bytes() {
        let mut out = [0u8; 32];
        // SAFETY: the array's size.
        assert_eq!(unsafe { ProcessPrng(out.as_mut_ptr(), 32) }, TRUE);
        assert_ne!(out, [0; 32]);
    }
}
