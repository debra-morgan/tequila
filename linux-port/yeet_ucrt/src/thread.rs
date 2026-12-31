//! Threads the C runtime starts: kernel32's.

use std::ffi::{c_uint, c_void};

use yeet_kernel32::{CreateThread, ExitThread};

use crate::error::{refuse, set_host_errno};

type ThreadStart = unsafe extern "win64" fn(*mut c_void) -> u32;

/// # Safety
/// As kernel32's `CreateThread`.
unsafe extern "win64" fn _beginthreadex(
    security: *mut c_void,
    stack: c_uint,
    start: Option<ThreadStart>,
    argument: *mut c_void,
    flags: c_uint,
    id: *mut c_uint,
) -> usize {
    if start.is_none() {
        return refuse(libc::EINVAL, 0);
    }
    // SAFETY: the caller's promise.
    let handle = unsafe { CreateThread(security, stack as usize, start, argument, flags, id) };
    if handle.is_null() {
        // The one way it fails with a function to start.
        set_host_errno(libc::ENOMEM);
    }
    handle as usize
}

extern "win64" fn _endthreadex(code: c_uint) -> ! {
    ExitThread(code)
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name; _beginthreadex, _endthreadex; }
}
