//! The C runtime functions the title imports that share no state with the rest of the process
//! (notes/crt.md has the whole table and why the others stay). Copied from PengVIn (GPL-3.0-or-later,
//! rust/pengvin/LICENSE, commit 868b0c8; the changes are in rust/pengvin/PORT-CHANGES.md),
//! crates/pengvin-win32/src/{crt,ucrt,printf}.rs where its results are the ones the title has now,
//! else translated from Wine (LGPL-2.1-or-later), whose ucrtbase.dll that is.
//!
//! errno and the invalid-parameter handler stay in ucrtbase.dll: the title reads and sets them
//! there, and the functions that stay write the same ones. In a Linux process they are yeet_ucrt's,
//! and linux.rs lists the functions here for its import tables.

use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(test, not(windows)))]
mod tests;
#[cfg(all(test, windows))]
mod against_wine;
mod convert;
#[cfg(target_os = "linux")]
pub mod for_port;
#[cfg(target_os = "linux")]
pub mod linux;
mod math;
mod memory;
mod printf;
mod scanf;
mod sort;
mod string;
mod tables;
mod time;

pub const EINVAL: c_int = 22;
pub const EDOM: c_int = 33;
pub const ERANGE: c_int = 34;
pub const EILSEQ: c_int = 42;
pub const STRUNCATE: c_int = 80;
/// `_TRUNCATE`: as much as fits.
pub const TRUNCATE: usize = usize::MAX;
/// `_NLSCMPERROR`.
pub const COMPARE_FAILED: c_int = c_int::MAX;

#[cfg(windows)]
mod host {
    use std::ffi::c_int;

    unsafe extern "C" {
        fn _errno() -> *mut c_int;
        fn _invalid_parameter_noinfo();
    }

    pub fn set_errno(code: c_int) {
        // SAFETY: this thread's own.
        unsafe { *_errno() = code }
    }

    pub fn call_invalid_parameter() {
        // SAFETY: no arguments; runs the title's handler.
        unsafe { _invalid_parameter_noinfo() }
    }
}

#[cfg(not(windows))]
mod host {
    pub use yeet_ucrt::{invalid_parameter as call_invalid_parameter, set_errno};
}

pub use host::set_errno;

/// Wine's MSVCRT_INVALID_PMT: errno, then the handler, which may not return.
#[cold]
pub fn invalid_parameter(code: c_int) -> c_int {
    set_errno(code);
    host::call_invalid_parameter();
    code
}

/// Says once that these functions are the ones in use. Not from the hot ones.
#[inline]
pub fn in_use() {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.load(Ordering::Relaxed) {
        say(&SAID);
    }
}

#[cold]
fn say(said: &AtomicBool) {
    if !said.swap(true, Ordering::Relaxed) {
        let last = crate::sys::last_error();
        crate::sys::log("crt: math, string, conversion, sort and format functions are the port's");
        crate::sys::set_last_error(last);
    }
}
