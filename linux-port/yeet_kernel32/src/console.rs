//! The standard streams. They are the host's, and never a console: whoever asks for one is told so
//! and writes to the stream as a file.

use std::fs::File;
use std::os::fd::BorrowedFd;
use std::sync::OnceLock;

use crate::fail;
use crate::files::register_stream;
use crate::sync::{BOOL, FALSE, HANDLE};
use crate::winerror::{ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER};

const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;

/// The handle of a descriptor of the host, made at its first use. 0: the host has it closed.
fn stream(fd: i32) -> usize {
    static HANDLES: [OnceLock<usize>; 3] = [const { OnceLock::new() }; 3];
    *HANDLES[fd as usize].get_or_init(|| {
        // SAFETY: nothing in the process closes 0 to 2; if the host started it without one, the copy
        // fails.
        let copy = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
        copy.map_or(0, |copy| register_stream(File::from(copy), format!("/proc/self/fd/{fd}").into()) as usize)
    })
}

/// Null for a stream the process was started without, as on Windows.
extern "win64" fn GetStdHandle(which: u32) -> HANDLE {
    match which.wrapping_neg() {
        10 => stream(0) as HANDLE,
        11 => stream(1) as HANDLE,
        12 => stream(2) as HANDLE,
        _ => fail(ERROR_INVALID_PARAMETER, INVALID_HANDLE_VALUE),
    }
}

extern "win64" fn GetConsoleMode(_console: HANDLE, _mode: *mut u32) -> BOOL {
    fail(ERROR_INVALID_HANDLE, FALSE)
}

extern "win64" fn GetConsoleOutputCP() -> u32 {
    fail(ERROR_INVALID_HANDLE, 0)
}

extern "win64" fn WriteConsoleW(_: HANDLE, _: *const u16, _: u32, _: *mut u32, _: *mut u8) -> BOOL {
    fail(ERROR_INVALID_HANDLE, FALSE)
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name; GetStdHandle, GetConsoleMode, GetConsoleOutputCP, WriteConsoleW)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    #[test]
    fn a_stream_takes_a_file_write_and_is_no_console() {
        let error = GetStdHandle(-12i32 as u32);
        assert!(!error.is_null() && error == GetStdHandle(-12i32 as u32));
        let (mut mode, mut done) = (0, 9);
        assert_eq!(GetConsoleMode(error, &mut mode), FALSE);
        // SAFETY: no bytes, and a local for the count.
        assert_eq!(unsafe { crate::files::WriteFile(error, null_mut(), 0, &mut done, null_mut()) }, 1);
        assert_eq!(done, 0);
        assert_eq!(GetStdHandle(7), INVALID_HANDLE_VALUE);
    }
}
