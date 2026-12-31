//! The little of Linux the functions here stand on: clocks, futexes and waits on several objects
//! (PengVIn's pengvin-linux).

pub(crate) mod clock;
pub(crate) mod futex;
pub(crate) mod wait;

/// The calling thread's Linux tid, which is its Windows thread id too.
pub(crate) fn tid() -> u32 {
    // SAFETY: no arguments; the call cannot fail.
    unsafe { libc::gettid() as u32 }
}
