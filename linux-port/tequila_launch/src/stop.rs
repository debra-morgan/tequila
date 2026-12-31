//! SIGTERM and SIGINT, while the title runs: the first closes it as its user would, so that it ends what it is
//! writing; the next ends the process.

use std::io;

const SIGNALS: [libc::c_int; 2] = [libc::SIGTERM, libc::SIGINT];

/// Waits for the signals on a thread of its own, where `close` may do anything. `close` is false when there is
/// nothing to close yet; the process then ends at once too, by `end` with the exit code of a shell.
///
/// Call it before the process has other threads: they inherit that the signals are blocked, and one that
/// doesn't would take them, and end the process.
pub fn on_signals(close: fn() -> bool, end: fn(i32) -> !) -> io::Result<()> {
    // SAFETY: a set of ours, filled before use.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in SIGNALS {
            libc::sigaddset(&mut set, signal);
        }
        match libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) {
            0 => set,
            error => return Err(io::Error::from_raw_os_error(error)),
        }
    };
    let next = move || {
        let mut signal = 0;
        // SAFETY: a filled set, and a local for the answer. It fails only for a set that isn't valid.
        unsafe { libc::sigwait(&set, &mut signal) };
        signal
    };
    std::thread::Builder::new().name("launch: signals".into()).spawn(move || {
        let signal = next();
        if !close() {
            eprintln!("launch: signal {signal}, and no window to close: the process ends");
            end(128 + signal);
        }
        eprintln!("launch: signal {signal}: asked the title's window to close; another signal ends the process at once");
        let signal = next();
        eprintln!("launch: signal {signal} again: the process ends");
        end(128 + signal)
    })?;
    Ok(())
}
