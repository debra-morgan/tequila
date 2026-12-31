//! The little of Linux the loader needs. `stack` and the module `fault` are copied from PengVIn
//! (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8), crates/pengvin-linux/src/sys.rs and
//! fault.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md. `mem` is the port's.

use std::io;
use std::ops::Range;

pub(crate) mod fault;
pub(crate) mod mem;

pub(crate) fn tid() -> u32 {
    // SAFETY: no arguments; the call cannot fail.
    unsafe { libc::gettid() as u32 }
}

/// This thread's stack, low end to high end.
pub fn stack() -> io::Result<Range<usize>> {
    let mut address: *mut libc::c_void = std::ptr::null_mut();
    let mut size = 0usize;
    // SAFETY: the attribute is a local the first call initialises and the last destroys; the
    // stack's address and size are written into locals of ours. Nothing is dereferenced.
    let code = unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        match libc::pthread_getattr_np(libc::pthread_self(), &mut attr) {
            0 => {
                let code = libc::pthread_attr_getstack(&attr, &mut address, &mut size);
                libc::pthread_attr_destroy(&mut attr);
                code
            }
            code => code,
        }
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code));
    }
    let low = address as usize;
    Ok(low..low.saturating_add(size))
}
