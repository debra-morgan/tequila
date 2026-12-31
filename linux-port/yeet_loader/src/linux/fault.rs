//! The fault router: one signal handler that offers a fault to its consumers in order, and a read
//! that survives an unmapped address. Runs on the thread's alternate stack.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-linux/src/fault.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::mem::PAGE;

use libc::{
    SA_ONSTACK, SA_SIGINFO, SIGBUS, SIGFPE, SIGILL, SIGSEGV, SIGTRAP, c_int, siginfo_t, ucontext_t,
};

pub(crate) const SIGNALS: [c_int; 5] = [SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGTRAP];

/// Who is offered a fault, in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Order {
    Guarded = 0,
    Title = 1,
    /// The router's own test: other tests of this crate hold `Title`.
    #[cfg(test)]
    Test = 2,
}

const PLACES: usize = if cfg!(test) { 3 } else { 2 };

/// Runs in a synchronous signal handler: must be async-signal-safe, lock-free, and allocation-free.
pub(crate) type Consumer = unsafe fn(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool;

static CONSUMERS: [AtomicUsize; PLACES] = [const { AtomicUsize::new(0) }; PLACES];

/// The signals each place asked for, one bit per signal number; written before its consumer.
static ASKED: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

/// Registration is never in the handler: registrants take this lock, the handler reads the
/// tables without it.
static REGISTERING: Mutex<()> = Mutex::new(());

struct Previous([libc::sigaction; 5]);

static PREVIOUS: OnceLock<Previous> = OnceLock::new();

static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();

fn bits(signals: &[c_int]) -> u64 {
    signals
        .iter()
        .filter(|&&s| (1..64).contains(&s))
        .fold(0, |m, &s| m | 1 << s)
}

pub(crate) fn register(place: Order, signals: &[c_int], consumer: Consumer) -> Result<(), String> {
    install()?;
    let _held = REGISTERING.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &CONSUMERS[place as usize];
    let held = slot.load(Ordering::Acquire);
    if held != 0 {
        let same = held == consumer as usize
            && ASKED[place as usize].load(Ordering::Acquire) == bits(signals);
        return if same {
            Ok(())
        } else {
            Err(format!("the fault router's place {place:?} is taken"))
        };
    }
    ASKED[place as usize].store(bits(signals), Ordering::Release);
    slot.store(consumer as usize, Ordering::Release);
    Ok(())
}

pub(crate) fn install() -> Result<(), String> {
    INSTALLED.get_or_init(install_once).clone()
}

fn install_once() -> Result<(), String> {
    register_guarded_regions();
    // SAFETY: zeroed actions, filled by the kernel.
    let mut previous: [libc::sigaction; 5] = unsafe { std::mem::zeroed() };
    for (slot, &sig) in previous.iter_mut().zip(&SIGNALS) {
        // SAFETY: reading the current action.
        unsafe { libc::sigaction(sig, std::ptr::null(), slot) };
        if slot.sa_sigaction != libc::SIG_DFL && slot.sa_sigaction != libc::SIG_IGN {
            let msg = format!(
                "fault router: signal {sig} had a handler before ours ({:#x}); it is called last\n",
                slot.sa_sigaction
            );
            // Straight to the descriptor, not std's stderr: a thread holding its lock may be
            // waiting on this one-time install.
            // SAFETY: a plain write of our own bytes.
            unsafe { libc::write(libc::STDERR_FILENO, msg.as_ptr().cast(), msg.len()) };
        }
    }
    PREVIOUS.get_or_init(|| Previous(previous));
    for &sig in &SIGNALS {
        // SAFETY: our handler. `SA_NODEFER`: a fault inside a consumer comes back to the router
        // (see `on_signal`) instead of the kernel's forced default action.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as usize;
            action.sa_flags = SA_SIGINFO | SA_ONSTACK | libc::SA_NODEFER;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(format!(
                    "installing the fault router for signal {sig}: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
    }
    Ok(())
}

thread_local! {
    static RUNNING: Cell<usize> = const { Cell::new(0) };
}

const PLACE_NAMES: [&str; 3] = ["Guarded", "Title", "Test"];

extern "C" fn on_signal(sig: c_int, info: *mut siginfo_t, uc: *mut c_void) {
    if info.is_null() || uc.is_null() {
        // SAFETY: the kernel's arguments, passed on.
        unsafe { chain(sig, info, uc) };
        return;
    }
    // SAFETY: errno is this thread's; the kernel passes its own signal frame.
    unsafe {
        let errno = *libc::__errno_location();
        let (info, uc_ref) = (&*info, &mut *(uc as *mut ucontext_t));
        let running = RUNNING.with(Cell::get);
        if running != 0 {
            // A fault inside a consumer: guarded regions take it.
            if offer_at(Order::Guarded as usize, sig, info, uc_ref) {
                *libc::__errno_location() = errno;
                return;
            }
            let mut line =
                *b"fault router: a fault inside the                 consumer; default action\n";
            let name = PLACE_NAMES[running - 1].as_bytes();
            line[33..33 + name.len()].copy_from_slice(name);
            libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len());
            default_action(sig, true);
            return;
        }
        let taken = offer(sig, info, uc_ref);
        *libc::__errno_location() = errno;
        if !taken {
            chain(sig, (info as *const siginfo_t).cast_mut(), uc);
        }
    }
}

/// # Safety
/// The kernel's arguments to a `SA_SIGINFO` handler.
unsafe fn offer_at(place: usize, sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    let at = CONSUMERS[place].load(Ordering::Acquire);
    if at == 0 || ASKED[place].load(Ordering::Acquire) & bits(&[sig]) == 0 {
        return false;
    }
    // SAFETY: only `register` and the guarded regions store here, and only a `Consumer`.
    let consumer: Consumer = unsafe { std::mem::transmute::<usize, Consumer>(at) };
    let outer = RUNNING.with(|r| r.replace(place + 1));
    // SAFETY: the caller's contract, passed on.
    let took = unsafe { consumer(sig, info, uc) };
    RUNNING.with(|r| r.set(outer));
    took
}

/// # Safety
/// The kernel's arguments to a `SA_SIGINFO` handler.
unsafe fn offer(sig: c_int, info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    // SAFETY: the caller's contract, passed on.
    (0..PLACES).any(|place| unsafe { offer_at(place, sig, info, uc) })
}

fn default_action(sig: c_int, raise: bool) {
    // SAFETY: plain signal calls.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigaction(sig, &action, std::ptr::null_mut());
        if raise || sig == SIGTRAP {
            libc::raise(sig);
        }
    }
}

/// # Safety
/// The kernel's arguments to a `SA_SIGINFO` handler.
unsafe fn chain(sig: c_int, info: *mut siginfo_t, uc: *mut c_void) {
    let index = SIGNALS.iter().position(|&s| s == sig);
    let previous = PREVIOUS.get().zip(index).map(|(p, i)| p.0[i]);
    match previous {
        Some(action)
            if action.sa_sigaction != libc::SIG_DFL && action.sa_sigaction != libc::SIG_IGN =>
        {
            if action.sa_flags & SA_SIGINFO != 0 {
                // SAFETY: an `SA_SIGINFO` handler, called as the kernel would.
                let handler: extern "C" fn(c_int, *mut siginfo_t, *mut c_void) =
                    unsafe { std::mem::transmute(action.sa_sigaction) };
                handler(sig, info, uc);
            } else {
                // SAFETY: a plain handler.
                let handler: extern "C" fn(c_int) =
                    unsafe { std::mem::transmute(action.sa_sigaction) };
                handler(sig);
            }
        }
        // SAFETY: plain signal calls; `info` is the kernel's or null.
        _ => unsafe { default_action(sig, info.is_null() || (*info).si_code <= 0) },
    }
}

/// The alternate signal stack [`alternate_stack`] gives a thread: room for a fault, a consumer
/// and a fault inside it, each with the CPU's extended state saved.
pub(crate) const ALTERNATE_STACK: usize = 64 * 1024;

struct AltStack(usize);

impl Drop for AltStack {
    fn drop(&mut self) {
        let page = PAGE;
        // SAFETY: this thread's alternate stack, ours: switched off, then unmapped with its guard.
        unsafe {
            let off = libc::stack_t {
                ss_sp: std::ptr::null_mut(),
                ss_flags: libc::SS_DISABLE,
                ss_size: 0,
            };
            libc::sigaltstack(&off, std::ptr::null_mut());
            libc::munmap((self.0 - page) as *mut c_void, ALTERNATE_STACK + page);
        }
    }
}

thread_local! {
    static ALT_STACK: Cell<Option<usize>> = const { Cell::new(None) };
    static ALT_STACK_OWNER: std::cell::RefCell<Option<AltStack>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn alternate_stack() -> Result<(), String> {
    if ALT_STACK.with(Cell::get).is_some() {
        return Ok(());
    }
    let mut now = libc::stack_t {
        ss_sp: std::ptr::null_mut(),
        ss_flags: 0,
        ss_size: 0,
    };
    // SAFETY: a null new stack only queries; `now` is a writable `stack_t` for the answer.
    unsafe { libc::sigaltstack(std::ptr::null(), &mut now) };
    if now.ss_flags & libc::SS_DISABLE == 0 && now.ss_size >= ALTERNATE_STACK {
        return Ok(());
    }
    let page = PAGE;
    // SAFETY: a fresh private mapping; its first page stays inaccessible as the guard.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            ALTERNATE_STACK + page,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_STACK,
            -1,
            0,
        )
    };
    if at == libc::MAP_FAILED {
        return Err(format!(
            "mapping an alternate signal stack: {}",
            std::io::Error::last_os_error()
        ));
    }
    let base = at as usize + page;
    // SAFETY: the guard page of our own mapping, then the stack above it.
    unsafe {
        libc::mprotect(at, page, libc::PROT_NONE);
        let stack = libc::stack_t {
            ss_sp: base as *mut c_void,
            ss_flags: 0,
            ss_size: ALTERNATE_STACK,
        };
        if libc::sigaltstack(&stack, std::ptr::null_mut()) != 0 {
            libc::munmap(at, ALTERNATE_STACK + page);
            return Err(format!(
                "setting the alternate signal stack: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    ALT_STACK.with(|s| s.set(Some(base)));
    ALT_STACK_OWNER.with(|o| *o.borrow_mut() = Some(AltStack(base)));
    Ok(())
}

#[derive(Clone, Copy)]
struct Region {
    start: usize,
    end: usize,
    exit: usize,
}

const REGIONS: usize = 1;

static REGION_TABLE: [[AtomicUsize; 3]; REGIONS] =
    [const { [const { AtomicUsize::new(0) }; 3] }; REGIONS];

fn regions() -> impl Iterator<Item = Region> {
    REGION_TABLE.iter().map_while(|slot| {
        let start = slot[0].load(Ordering::Acquire);
        (start != 0).then(|| Region {
            start,
            end: slot[1].load(Ordering::Acquire),
            exit: slot[2].load(Ordering::Acquire),
        })
    })
}

/// # Safety
/// The kernel's arguments to a `SA_SIGINFO` handler.
unsafe fn guarded(sig: c_int, _info: &siginfo_t, uc: &mut ucontext_t) -> bool {
    if sig != SIGSEGV && sig != SIGBUS {
        return false;
    }
    let at = uc.uc_mcontext.gregs[libc::REG_RIP as usize] as usize;
    match regions().find(|r| (r.start..r.end).contains(&at)) {
        Some(region) => {
            uc.uc_mcontext.gregs[libc::REG_RIP as usize] = region.exit as i64;
            true
        }
        None => false,
    }
}

core::arch::global_asm!(
    ".text",
    ".globl pengvin_linux_guarded_copy",
    ".hidden pengvin_linux_guarded_copy",
    ".type pengvin_linux_guarded_copy, @function",
    // rdi: to, rsi: from, rdx: 16-byte blocks. Returns 1, or 0 from the exit after a fault.
    "pengvin_linux_guarded_copy:",
    "mfence",
    "test rdx, rdx",
    "jz 3f",
    "2:",
    "movntdqa xmm0, xmmword ptr [rsi]",
    "movdqu xmmword ptr [rdi], xmm0",
    "add rsi, 16",
    "add rdi, 16",
    "dec rdx",
    "jnz 2b",
    "3:",
    "mov eax, 1",
    "ret",
    ".size pengvin_linux_guarded_copy, . - pengvin_linux_guarded_copy",
    ".globl pengvin_linux_guarded_exit",
    ".hidden pengvin_linux_guarded_exit",
    ".type pengvin_linux_guarded_exit, @function",
    "pengvin_linux_guarded_exit:",
    "xor eax, eax",
    "ret",
    ".size pengvin_linux_guarded_exit, . - pengvin_linux_guarded_exit",
);

unsafe extern "C" {
    fn pengvin_linux_guarded_copy(to: *mut u8, from: *const u8, blocks: usize) -> u32;
    fn pengvin_linux_guarded_exit();
}

fn register_guarded_regions() {
    let slot = &REGION_TABLE[0];
    slot[1].store(
        pengvin_linux_guarded_exit as *const () as usize,
        Ordering::Release,
    );
    slot[2].store(
        pengvin_linux_guarded_exit as *const () as usize,
        Ordering::Release,
    );
    slot[0].store(
        pengvin_linux_guarded_copy as *const () as usize,
        Ordering::Release,
    );
    ASKED[Order::Guarded as usize].store(bits(&[SIGSEGV, SIGBUS]), Ordering::Release);
    CONSUMERS[Order::Guarded as usize].store(guarded as Consumer as usize, Ordering::Release);
}

/// The bounce buffer of an unaligned read, on the stack: small, since a consumer may read on the
/// alternate signal stack.
const CHUNK: usize = 256;

pub(crate) fn read(at: usize, out: &mut [u8]) -> bool {
    if install().is_err() {
        return false;
    }
    let Some(end) = at.checked_add(out.len()) else {
        return false;
    };
    if at & 15 == 0 && out.len() & 15 == 0 {
        // SAFETY: a guarded copy into `out`, whose length it is told.
        return unsafe {
            pengvin_linux_guarded_copy(out.as_mut_ptr(), at as *const u8, out.len() / 16)
        } != 0;
    }
    let Some(last) = end.checked_next_multiple_of(16) else {
        return false;
    };
    let mut block = at & !15;
    let mut chunk = [0u8; CHUNK];
    while block < last {
        let n = (last - block).min(CHUNK);
        // SAFETY: a guarded copy of `n` bytes into a buffer of `CHUNK`.
        let copied =
            unsafe { pengvin_linux_guarded_copy(chunk.as_mut_ptr(), block as *const u8, n / 16) };
        if copied == 0 {
            return false;
        }
        let (a, b) = (block.max(at), (block + n).min(end));
        out[a - at..b - at].copy_from_slice(&chunk[a - block..b - block]);
        block += n;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    use super::*;

    /// `pages` anonymous pages, never given back.
    fn map(pages: usize, prot: c_int) -> usize {
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        // SAFETY: a fresh mapping.
        let at = unsafe { libc::mmap(std::ptr::null_mut(), pages * PAGE, prot, flags, -1, 0) };
        assert_ne!(at, libc::MAP_FAILED);
        at as usize
    }

    #[test]
    fn eight_threads_read_pages_that_are_missing_protected_or_going_away() {
        let page = PAGE;
        let readable = map(2, libc::PROT_READ | libc::PROT_WRITE);
        // SAFETY: the two pages just mapped.
        unsafe { std::ptr::write_bytes(readable as *mut u8, 0xa5, 2 * page) };
        let hidden = map(1, libc::PROT_NONE);
        let missing = page;
        let churn = map(4, libc::PROT_READ | libc::PROT_WRITE);
        let replace = move |prot: i32| {
            // SAFETY: the churn range is ours, replaced in place and never left as a hole.
            let back = unsafe {
                libc::mmap(
                    churn as *mut c_void,
                    4 * page,
                    prot,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            assert_eq!(back as usize, churn);
        };
        let straddling = churn + page - 9;
        let mut buf = [0xffu8; 3 * 16 + 5];
        replace(libc::PROT_NONE);
        assert!(!read(straddling, &mut buf), "read pages that are gone");
        replace(libc::PROT_READ | libc::PROT_WRITE);
        assert!(read(straddling, &mut buf));
        assert_eq!(buf, [0; 3 * 16 + 5]);

        const READS: usize = 1_000;
        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(std::sync::Barrier::new(9));
        let churner = {
            let (stop, start) = (stop.clone(), start.clone());
            thread::spawn(move || {
                start.wait();
                while !stop.load(Ordering::Acquire) {
                    replace(libc::PROT_NONE);
                    replace(libc::PROT_READ | libc::PROT_WRITE);
                }
            })
        };
        let readers: Vec<_> = (0..8)
            .map(|k| {
                let start = start.clone();
                thread::spawn(move || {
                    start.wait();
                    let mut buf = [0u8; 3 * 16 + 5];
                    for i in 0..READS {
                        let kind = (i + k) % 4;
                        let at = [readable + 3, missing + 1, hidden + 7, straddling][kind];
                        if read(at, &mut buf) {
                            assert!(kind == 0 || kind == 3, "read {at:#x} that is not readable");
                            let byte = if kind == 0 { 0xa5 } else { 0 };
                            assert!(buf.iter().all(|&b| b == byte));
                        } else {
                            assert_ne!(kind, 0, "the readable page was refused");
                        }
                    }
                })
            })
            .collect();
        for r in readers {
            r.join().unwrap();
        }
        stop.store(true, Ordering::Release);
        churner.join().unwrap();
    }

    core::arch::global_asm!(
        ".text",
        ".globl pengvin_linux_test_ud2",
        ".hidden pengvin_linux_test_ud2",
        "pengvin_linux_test_ud2:",
        "ud2",
        "mov eax, 7",
        "ret",
    );

    unsafe extern "C" {
        fn pengvin_linux_test_ud2() -> u32;
    }

    fn skip_ud2(sig: c_int, _: &siginfo_t, uc: &mut ucontext_t) -> bool {
        let rip = &mut uc.uc_mcontext.gregs[libc::REG_RIP as usize];
        if sig == SIGILL && *rip as usize == pengvin_linux_test_ud2 as *const () as usize {
            *rip += 2;
            return true;
        }
        false
    }

    #[test]
    fn a_registered_consumer_takes_its_fault_and_a_place_holds_one_consumer() {
        register(Order::Test, &[SIGILL], skip_ud2).unwrap();
        // SAFETY: the consumer above steps over the `ud2`.
        assert_eq!(unsafe { pengvin_linux_test_ud2() }, 7);
        assert!(register(Order::Test, &[SIGILL], skip_ud2).is_ok());
        assert!(register(Order::Test, &[SIGILL, SIGSEGV], skip_ud2).is_err());
        assert!(register(Order::Test, &[SIGILL], guarded).is_err());
    }
}
