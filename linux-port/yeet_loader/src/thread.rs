//! What the loader needs of threads: the last error, and a thread that has a TEB.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/thread.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use std::cell::Cell;
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub(crate) struct Hooks {
    pub(crate) get_last_error: fn() -> u32,
    pub(crate) set_last_error: fn(u32),
    pub(crate) on_thread_start: fn(tid: u32, stack_low: usize, stack_high: usize),
    pub(crate) on_thread_exit: fn(),
}

/// Set once, by `teb_peb::set_up_process`; until then there is no TEB to keep anything in.
static HOOKS: OnceLock<Hooks> = OnceLock::new();

thread_local! {
    static FALLBACK_LAST_ERROR: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn register_hooks(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

pub fn last_error() -> u32 {
    match HOOKS.get() {
        Some(h) => (h.get_last_error)(),
        None => FALLBACK_LAST_ERROR.get(),
    }
}

pub fn set_last_error(code: u32) {
    match HOOKS.get() {
        Some(h) => (h.set_last_error)(code),
        None => FALLBACK_LAST_ERROR.set(code),
    }
}

/// The calling thread begins to run the title's code: it gets a TEB, TLS blocks and an alternate
/// signal stack, and the attached images hear of it. A thread of this process that [`leave`]s.
pub fn enter() {
    crate::linux::fault::alternate_stack().expect("an alternate signal stack");
    let stack = crate::linux::stack().expect("this thread's stack");
    match HOOKS.get() {
        Some(h) => (h.on_thread_start)(crate::linux::tid(), stack.start, stack.end),
        None => clear_gs(),
    }
}

/// The end of what [`enter`] began: the attached images hear of it, and the TEB is gone.
pub fn leave() {
    if let Some(h) = HOOKS.get() {
        (h.on_thread_exit)();
    }
}

/// A thread that has a TEB and TLS blocks, and that the attached images hear of. `stack` 0 is
/// std's default. It knows nothing of Fls or `ExitThread`: where yeet_kernel32 answers kernel32,
/// use its `spawn_title_thread`.
pub fn spawn_title_thread<F, T>(name: &str, stack: usize, f: F) -> std::io::Result<std::thread::JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    struct Leave;
    impl Drop for Leave {
        fn drop(&mut self) {
            leave();
        }
    }
    let mut builder = std::thread::Builder::new().name(name.to_owned());
    if stack > 0 {
        builder = builder.stack_size(stack);
    }
    builder.spawn(move || {
        enter();
        let _leave = Leave;
        f()
    })
}

/// A new thread inherits its creator's GS base, which is the creator's TEB.
pub(crate) fn clear_gs() {
    const ARCH_SET_GS: libc::c_long = 0x1001;
    // SAFETY: sets this thread's GS base, which no Linux code uses, to 0.
    unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, 0 as libc::c_long) };
}
