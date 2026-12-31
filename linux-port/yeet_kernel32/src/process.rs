//! The process's own answers: its processor, its debugger, encoded pointers, and a DLL that wants to
//! hear nothing of threads.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/stubs.rs and thread.rs, crates/pengvin-hle/src/modules/kernel.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::OnceLock;

use crate::fail;
use crate::sync::{BOOL, FALSE, HANDLE, TRUE};
use crate::winerror::{ERROR_INVALID_HANDLE, ERROR_MOD_NOT_FOUND};

const POINTER_COOKIE: usize = 0x5A3C_96E1_74D2_B805;

extern "win64" fn EncodePointer(ptr: *mut c_void) -> *mut c_void {
    ptr.map_addr(|at| at ^ POINTER_COOKIE)
}

extern "win64" fn DecodePointer(ptr: *mut c_void) -> *mut c_void {
    ptr.map_addr(|at| at ^ POINTER_COOKIE)
}

/// Asks about a Windows debugger, which no process here has.
extern "win64" fn IsDebuggerPresent() -> BOOL {
    FALSE
}

pub extern "win64" fn IsProcessorFeaturePresent(ProcessorFeature: u32) -> BOOL {
    let supported = match ProcessorFeature {
        2 => true,
        3 => std::arch::is_x86_feature_detected!("mmx"),
        6 => std::arch::is_x86_feature_detected!("sse"),
        8 => true,
        9 => true,
        10 => std::arch::is_x86_feature_detected!("sse2"),
        12 => true,
        13 => std::arch::is_x86_feature_detected!("sse3"),
        14 => std::arch::is_x86_feature_detected!("cmpxchg16b"),
        17 => std::arch::is_x86_feature_detected!("xsave"),
        23 => true,
        28 => std::arch::is_x86_feature_detected!("rdrand"),
        32 => true,
        36 => std::arch::is_x86_feature_detected!("ssse3"),
        37 => std::arch::is_x86_feature_detected!("sse4.1"),
        38 => std::arch::is_x86_feature_detected!("sse4.2"),
        39 => std::arch::is_x86_feature_detected!("avx"),
        40 => std::arch::is_x86_feature_detected!("avx2"),
        _ => false,
    };
    BOOL::from(supported)
}

/// Refused, as Windows does, for an image with thread-local storage of its own and for what is no
/// mapped image.
extern "win64" fn DisableThreadLibraryCalls(hLibModule: *mut c_void) -> BOOL {
    match yeet_loader::teb_peb::quiet_thread_calls(hLibModule as usize) {
        Some(true) => TRUE,
        _ => fail(ERROR_MOD_NOT_FOUND, FALSE),
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct STARTUPINFOW {
    pub cb: u32,
    pub lpReserved: *mut u16,
    pub lpDesktop: *mut u16,
    pub lpTitle: *mut u16,
    pub dwX: u32,
    pub dwY: u32,
    pub dwXSize: u32,
    pub dwYSize: u32,
    pub dwXCountChars: u32,
    pub dwYCountChars: u32,
    pub dwFillAttribute: u32,
    pub dwFlags: u32,
    pub wShowWindow: u16,
    pub cbReserved2: u16,
    pub lpReserved2: *mut u8,
    pub hStdInput: HANDLE,
    pub hStdOutput: HANDLE,
    pub hStdError: HANDLE,
}

const _: () = assert!(size_of::<STARTUPINFOW>() == 104);

/// # Safety
///
/// `lpStartupInfo` must be null or point to a writable [`STARTUPINFOW`].
pub unsafe extern "win64" fn GetStartupInfoW(lpStartupInfo: *mut STARTUPINFOW) {
    if lpStartupInfo.is_null() {
        return;
    }
    // SAFETY: `STARTUPINFOW` is POD; all-zero with `cb` set is valid.
    let mut info: STARTUPINFOW = unsafe { std::mem::zeroed() };
    info.cb = size_of::<STARTUPINFOW>() as u32;
    // SAFETY: caller guarantees `lpStartupInfo` is writable.
    unsafe { lpStartupInfo.write_unaligned(info) };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SYSTEM_INFO {
    pub wProcessorArchitecture: u16,
    pub wReserved: u16,
    pub dwPageSize: u32,
    pub lpMinimumApplicationAddress: *mut c_void,
    pub lpMaximumApplicationAddress: *mut c_void,
    pub dwActiveProcessorMask: usize,
    pub dwNumberOfProcessors: u32,
    pub dwProcessorType: u32,
    pub dwAllocationGranularity: u32,
    pub wProcessorLevel: u16,
    pub wProcessorRevision: u16,
}

const PROCESSOR_ARCHITECTURE_AMD64: u16 = 9;
const PROCESSOR_AMD_X8664: u32 = 8664;

/// # Safety
///
/// `lpSystemInfo` must be null or point to a writable [`SYSTEM_INFO`].
pub unsafe extern "win64" fn GetNativeSystemInfo(lpSystemInfo: *mut SYSTEM_INFO) {
    if lpSystemInfo.is_null() {
        return;
    }
    let ncpus = online_cpu_count();
    let info = SYSTEM_INFO {
        wProcessorArchitecture: PROCESSOR_ARCHITECTURE_AMD64,
        wReserved: 0,
        dwPageSize: 4096,
        lpMinimumApplicationAddress: 0x0001_0000usize as *mut c_void,
        lpMaximumApplicationAddress: 0x0000_7FFF_FFFE_FFFFusize as *mut c_void,
        dwActiveProcessorMask: full_cpu_mask(ncpus),
        dwNumberOfProcessors: ncpus as u32,
        dwProcessorType: PROCESSOR_AMD_X8664,
        dwAllocationGranularity: 65536,
        wProcessorLevel: 6,
        wProcessorRevision: 0,
    };
    // SAFETY: caller guarantees `lpSystemInfo` is writable.
    unsafe { lpSystemInfo.write_unaligned(info) };
}

fn online_cpu_count() -> usize {
    // SAFETY: `sysconf(_SC_NPROCESSORS_ONLN)` has no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }.max(1) as usize;
    n.min(usize::BITS as usize)
}

/// The processors this machine has, the first 64.
pub(crate) fn processor_mask() -> usize {
    full_cpu_mask(online_cpu_count())
}

fn full_cpu_mask(ncpus: usize) -> usize {
    if ncpus >= usize::BITS as usize {
        usize::MAX
    } else {
        (1usize << ncpus) - 1
    }
}

/// # Safety
/// `text` is null or NUL-terminated.
unsafe fn debug_output<T: crate::text::Text>(text: *const T) {
    // SAFETY: the caller's promise.
    if let Some(text) = unsafe { crate::text::read_text(text) } {
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// # Safety
/// `text` is null or NUL-terminated.
unsafe extern "win64" fn OutputDebugStringA(text: *const u8) {
    // SAFETY: the caller's promise.
    unsafe { debug_output(text) }
}

/// # Safety
/// `text` is null or NUL-terminated.
unsafe extern "win64" fn OutputDebugStringW(text: *const u16) {
    // SAFETY: the caller's promise.
    unsafe { debug_output(text) }
}

/// Ends this process at once; there is no other whose handle could be here. Linux keeps 8 bits of
/// `code`: one that would read as success becomes 255.
extern "win64" fn TerminateProcess(process: *mut c_void, code: u32) -> BOOL {
    if process as isize != -1 {
        return fail(ERROR_INVALID_HANDLE, FALSE);
    }
    tracing::warn!(code, "the title ends the process");
    let status = if code != 0 && code & 0xff == 0 { 0xff } else { code & 0xff };
    // SAFETY: `_exit` has no conditions.
    unsafe { libc::_exit(status as i32) }
}

struct CommandLine {
    narrow: CString,
    wide: Vec<u16>,
}

static COMMAND_LINE: OnceLock<CommandLine> = OnceLock::new();

fn command_line_of(line: &str) -> CommandLine {
    // Windows' own ends at a NUL too.
    let line = line.split('\0').next().unwrap_or_default();
    CommandLine {
        narrow: CString::new(line).unwrap_or_default(),
        wide: line.encode_utf16().chain([0]).collect(),
    }
}

/// The process's command line: the program's path, in quotes if it has a space, and the arguments.
/// `false`, and nothing changes, once it is set or was asked for; until then it is empty.
pub fn set_command_line(line: &str) -> bool {
    COMMAND_LINE.set(command_line_of(line)).is_ok()
}

fn the_command_line() -> &'static CommandLine {
    COMMAND_LINE.get_or_init(|| command_line_of(""))
}

/// The process's command line, in UTF-8, which is also the system's code page here.
pub fn command_line() -> &'static CStr {
    &the_command_line().narrow
}

extern "win64" fn GetCommandLineA() -> *const c_char {
    command_line().as_ptr()
}

extern "win64" fn GetCommandLineW() -> *const u16 {
    the_command_line().wide.as_ptr()
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        GetCommandLineA, GetCommandLineW,
        EncodePointer, DecodePointer, IsDebuggerPresent, IsProcessorFeaturePresent,
        DisableThreadLibraryCalls, GetStartupInfoW, GetNativeSystemInfo, OutputDebugStringA,
        OutputDebugStringW, TerminateProcess,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_set_once() {
        assert!(set_command_line("\"Z:\\a b\\t\u{e9}.exe\" -x\0rest"));
        assert!(!set_command_line("other"));
        // SAFETY: the two answers are NUL-terminated.
        let (narrow, wide) = unsafe {
            let wide = GetCommandLineW();
            let length = (0..).take_while(|&i| *wide.add(i) != 0).count();
            (CStr::from_ptr(GetCommandLineA()), std::slice::from_raw_parts(wide, length))
        };
        assert_eq!(narrow.to_str(), Ok("\"Z:\\a b\\t\u{e9}.exe\" -x"));
        assert_eq!(String::from_utf16(wide).as_deref().ok(), narrow.to_str().ok());
    }
}
