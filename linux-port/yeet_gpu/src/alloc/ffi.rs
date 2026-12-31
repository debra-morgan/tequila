//! The C boundary of the allocator wrapper (src/memory/gpu_alloc_rs_pc.h).
//!
//! gpu_alloc_pc.h is unchanged and C callers still call `pc_gpu_alloc_buffer` / `pc_gpu_free`.
//! Those two are now two-line C shims in gpu_alloc_pc.c that pass their caller's address
//! (`__builtin_return_address(0)`, which the GPU VA log and the SCARLETT_HEAP_CHECK gone log
//! name, and which stable Rust cannot read) to the wrappers here:
//!
//! - [`pc_rs_gpu_alloc_buffer`]: refuses the inputs whose rounding the C wraps (below), calls the
//!   C core `pc_gpu_alloc_buffer_d3d12` with the same arguments, and records the allocation and
//!   its GPU pieces in the ledger. Conflicts (a piece over live memory or over freed memory whose
//!   retire has not passed, a pointer handed out twice) are logged.
//! - [`pc_rs_gpu_free`]: a free of a pointer the wrapper did not hand out, or a second free, is
//!   logged and refused (the C would corrupt its retire list or free twice). Else the ledger marks
//!   it freed and the C core `pc_gpu_free_d3d12` runs as before.
//! - [`pc_rs_gpu_retire_push`] / [`pc_rs_gpu_retire_pop`] / [`pc_rs_gpu_retire_pending`]: the
//!   C's retire FIFO (g.retire_head / retire_tail), now a [`RetireQueue`] gated by
//!   pc_retire_passed, so an allocation's memory and its struct come back to the C only through
//!   the gate, and the ledger forgets it at that moment.
//!
//! Lock order: gpu_alloc_pc.c's g.lock, then [`STATE`], then list_retire_pc.c's lock (inside
//! pc_retire_passed). The wrappers take [`STATE`] without g.lock and call no C while holding it;
//! push and pop run under g.lock (as the C FIFO did) and call only pc_retire_passed. Logging
//! happens after [`STATE`] is released.
//!
//! No panics cross the boundary: the ledger work runs under catch_unwind; a panic there (none is
//! known) turns the ledger off ([`DEGRADED`]) and the C runs as before without it.

use core::ffi::{CStr, c_char, c_void};
use core::mem::{align_of, offset_of, size_of};
use core::ptr::{addr_of, null_mut};
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, Once, PoisonError};

use super::Allocation;
use super::addr::{CpuPtr, GpuRange, GpuVa, round_up};
use super::ledger::{
    AllocKey, Conflict, FreeError, Ledger, MemClass, Miss, NewAlloc, Owner, Piece, REGION_KEY,
    Role, State, Window,
};
use super::list_pages::Memory;
use super::retire::{Completed, Gate, RetireQueue, RetireStamp};
use crate::track::{self, Explain};

/// gpu_alloc_pc.h `struct pc_gpu_alloc`; gpu_alloc_pc.c asserts the same offsets and size.
/// Read field by field through the raw pointer; never as a whole.
#[repr(C)]
pub struct CAlloc {
    mem_class: i32,
    _pad0: u32,
    size: u64,
    pub(super) resource: *mut c_void,
    offset: u64,
    gpu_va: u64,
    cpu: *mut c_void,
    _key: *mut c_void,
    pub(super) block: *mut c_void,
    range: u64,
    _private: [u64; 6], // retire_at .. va_rec: allocator-private, not read here
    serial: u64,
    _made_by: *const c_void,
}

const _: () = {
    assert!(size_of::<CAlloc>() == 136);
    assert!(align_of::<CAlloc>() == 8);
    assert!(offset_of!(CAlloc, mem_class) == 0);
    assert!(offset_of!(CAlloc, size) == 8);
    assert!(offset_of!(CAlloc, resource) == 16);
    assert!(offset_of!(CAlloc, gpu_va) == 32);
    assert!(offset_of!(CAlloc, cpu) == 40);
    assert!(offset_of!(CAlloc, block) == 56);
    assert!(offset_of!(CAlloc, range) == 64);
    assert!(offset_of!(CAlloc, serial) == 120);
};

impl CAlloc {
    /// The GPU's bytes and their mapping; None for a class that has not both.
    ///
    /// # Safety
    /// `a` is a live allocation, or NULL.
    pub(super) unsafe fn mapped(a: *const CAlloc) -> Option<Memory> {
        if a.is_null() {
            return None;
        }
        // SAFETY: field reads of a live allocation.
        unsafe {
            Some(Memory {
                cpu: CpuPtr::new(addr_of!((*a).cpu).read().cast())?,
                gpu_va: GpuVa::known(addr_of!((*a).gpu_va).read())?,
                resource: addr_of!((*a).resource).read() as usize,
                offset: addr_of!((*a).offset).read(),
                size: addr_of!((*a).size).read(),
            })
        }
    }
}

unsafe extern "C" {
    /// gpu_alloc_pc.h: this crate's other modules allocate and free as the port's C does.
    pub(super) fn pc_gpu_alloc_buffer(mem_class: i32, size: u64, align: u64, flags: i32, opts: u32) -> *mut CAlloc;
    pub(super) fn pc_gpu_free(a: *mut CAlloc);
    /// gpu_alloc_pc.c: the allocator as it was, with the caller passed in.
    fn pc_gpu_alloc_buffer_d3d12(
        mem_class: i32,
        size: u64,
        align: u64,
        flags: i32,
        opts: u32,
        caller: *const c_void,
    ) -> *mut CAlloc;
    fn pc_gpu_free_d3d12(a: *mut CAlloc, caller: *const c_void);
    /// yeet_device queue (list_retire_pc.h).
    fn pc_retire_passed(stamp: *mut u64, completed: u64) -> i32;
    /// rust/yeet_device log.rs: one line of the graphics log.
    fn pc_gfx_log(format: *const c_char, ...);
    /// window_pc.c: `hook` runs on the exit thread before the process ends.
    fn window_pc_on_exit(hook: Option<unsafe extern "C" fn()>);
}

struct AllocState {
    ledger: Ledger,
    queue: RetireQueue<Allocation>,
    /// pc_gpu_va_region_add's (resource, offset) to the region's ledger key.
    regions: HashMap<(usize, u64), AllocKey>,
}

static STATE: LazyLock<Mutex<AllocState>> = LazyLock::new(|| {
    Mutex::new(AllocState {
        ledger: Ledger::new(),
        queue: RetireQueue::new(),
        regions: HashMap::new(),
    })
});

/// Title frames ended (pc_gpu_alloc_frame_end), stamped on every make and free.
static FRAME: AtomicU64 = AtomicU64::new(0);
/// Frees recorded, from 1: the serial of a free.
static FREES: AtomicU64 = AtomicU64::new(0);
/// Regions recorded, from 1: the low bits of a region's key.
static REGIONS: AtomicUsize = AtomicUsize::new(0);

fn made_by(serial: u64, caller: *const c_void) -> Owner {
    Owner {
        serial,
        caller: caller as usize as u64,
        frame: FRAME.load(Ordering::Relaxed),
    }
}

fn freed_by(caller: *const c_void) -> Owner {
    made_by(
        FREES.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
        caller,
    )
}

/// The queue's length, for pc_rs_gpu_retire_pending (the C's `g.retire_head != NULL`). Written
/// under STATE; push, pop and the readers all run under g.lock.
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// A ledger step panicked: the ledger may miss allocations, so unknown frees pass to the C.
static DEGRADED: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, AllocState> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One line, through pc_gfx_log("%s").
pub(super) fn log(line: &str) {
    let mut text: Vec<u8> = Vec::with_capacity(line.len() + 1);
    text.extend(line.bytes().filter(|&b| b != 0));
    text.push(0);
    // SAFETY: both strings are NUL-terminated and live across the call; "%s" takes one char*.
    unsafe { pc_gfx_log(c"%s".as_ptr(), text.as_ptr() as *const c_char) };
}

/// Kinds of lines, each said at most LOUD_LINES times, then every 4096th with its count.
#[derive(Clone, Copy)]
enum Kind {
    Refused = 0,
    BadFree = 1,
    Conflict = 2,
    Adopted = 3,
    Panic = 4,
}
static SAID: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];
const LOUD_LINES: u32 = 64;

fn loud(kind: Kind, line: impl FnOnce() -> String) {
    let n = SAID[kind as usize]
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    if n <= LOUD_LINES || n.is_multiple_of(4096) {
        let more = if n == LOUD_LINES {
            " (said 64 times; from here every 4096th)"
        } else {
            ""
        };
        log(&format!("gpu_alloc(rs): {} [#{n}]{more}", line()));
    }
}

fn owner_line(o: Owner) -> String {
    format!("serial {} made at {:#x}", o.serial, o.caller)
}

fn conflict_line(c: &Conflict) -> String {
    match *c {
        Conflict::KeyReused {
            key,
            old_owner,
            old_state,
        } => format!(
            "ERROR: the allocator handed out {:#x} again while the ledger holds it ({:?}, {})",
            key.get(),
            old_state,
            owner_line(old_owner)
        ),
        Conflict::OverLive {
            key,
            role,
            range,
            old_key,
            old_role,
            old_owner,
        } => format!(
            "ERROR: {:#x}'s {} piece {:#x}..{:#x} overlaps LIVE {:#x}'s {} piece ({}): two owners of the same GPU bytes",
            key.get(),
            role.name(),
            range.base().get(),
            range.end(),
            old_key.get(),
            old_role.name(),
            owner_line(old_owner)
        ),
        Conflict::OverFreed {
            key,
            role,
            range,
            old_key,
            old_role,
            old_owner,
        } => format!(
            "ERROR: {:#x}'s {} piece {:#x}..{:#x} reuses FREED {:#x}'s {} piece ({}) before its retire passed: \
             a list may still read it",
            key.get(),
            role.name(),
            range.base().get(),
            range.end(),
            old_key.get(),
            old_role.name(),
            owner_line(old_owner)
        ),
    }
}

/// The ledger record of a live C allocation.
///
/// # Safety
/// `a` is a live allocation the C core just returned.
unsafe fn record_of(a: *const CAlloc, caller: *const c_void) -> Option<NewAlloc> {
    // SAFETY: field reads of a live pc_gpu_alloc (offsets checked above); the resources it names
    // are alive while it is.
    unsafe {
        let class = MemClass::from_c(addr_of!((*a).mem_class).read())?;
        let size = addr_of!((*a).size).read();
        let owner = made_by(addr_of!((*a).serial).read(), caller);
        let gpu_va = addr_of!((*a).gpu_va).read();
        let mut pieces = [None; 3];
        if gpu_va != 0 {
            // 0: CPU_ONLY.
            let range = addr_of!((*a).range).read();
            let range = if range != 0 { range } else { size };
            pieces[0] = GpuVa::known(gpu_va)
                .and_then(|b| GpuRange::new(b, range))
                .map(|range| Piece { role: Role::Gpu, range, size });
        }
        Some(NewAlloc {
            key: AllocKey::new(a as usize),
            class,
            owner,
            pieces,
        })
    }
}

/// The allocator front: `pc_gpu_alloc_buffer`'s arguments and its caller.
///
/// Refused (logged, NULL) before the C sees them, the inputs whose rounding the C wraps: a size
/// within 255 of 2^64 (`(size + 255) & ~255` is 0: a zero-length piece) and an alignment above
/// 2^63 (the C's next-power-of-two loop never ends). Every other input reaches the C unchanged.
///
/// # Safety
/// As `pc_gpu_alloc_buffer`: no pointer arguments; `caller` is only logged.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_gpu_alloc_buffer(
    mem_class: i32,
    size: u64,
    align: u64,
    flags: i32,
    opts: u32,
    caller: *const c_void,
) -> *mut CAlloc {
    if round_up(size, 256).is_none() || align.checked_next_power_of_two().is_none() {
        loud(Kind::Refused, || {
            format!(
                "refused: a buffer of {size:#x} bytes at alignment {align:#x}: its rounding passes 2^64 (caller {caller:p})"
            )
        });
        return null_mut();
    }
    // SAFETY: the C core takes the same arguments as the header's pc_gpu_alloc_buffer.
    let a = unsafe { pc_gpu_alloc_buffer_d3d12(mem_class, size, align, flags, opts, caller) };
    if a.is_null() {
        return a;
    }
    let r = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `a` was just returned live by the C core.
        let rec = unsafe { record_of(a, caller) }?;
        let conflicts = state().ledger.insert(rec);
        Some(conflicts)
    }));
    match r {
        Ok(Some(conflicts)) => {
            for c in &conflicts {
                loud(Kind::Conflict, || conflict_line(c));
            }
        }
        Ok(None) => {} // a class the C refuses; it never returns one
        Err(_) => {
            DEGRADED.store(true, Ordering::Relaxed);
            loud(Kind::Panic, || {
                "ERROR: the ledger panicked recording an allocation: it is off from here".into()
            });
        }
    }
    a
}

/// The free front: `pc_gpu_free(a)` and its caller.
///
/// # Safety
/// As `pc_gpu_free`: `a` is NULL or what `pc_gpu_alloc_buffer` returned. A pointer it did not
/// return, or one freed already, is refused, not dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_gpu_free(a: *mut CAlloc, caller: *const c_void) {
    if a.is_null() {
        return;
    }
    let key = AllocKey::new(a as usize);
    let r = catch_unwind(AssertUnwindSafe(|| {
        let mut s = state();
        match s.ledger.take(key) {
            Ok(tok) => {
                s.ledger.freed_by(key, freed_by(caller));
                if !tok.has_gpu() {
                    // CPU_ONLY: the C frees the RAM at once; forgotten before that, so a new
                    // allocation at the same address is never taken for this one.
                    let _ = s.ledger.forget_ram(tok);
                }
                // A GPU allocation's token is set aside: the C retires it now or after its held
                // frames, through pc_rs_gpu_retire_push.
                Ok(())
            }
            Err(e) => Err(e),
        }
    }));
    match r {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let unknown = matches!(e, FreeError::Unknown(_));
            if unknown && DEGRADED.load(Ordering::Relaxed) {
                // The ledger is off: the C decides, as before.
            } else {
                loud(Kind::BadFree, || match e {
                    FreeError::Unknown(k) => format!(
                        "ERROR: refused: pc_gpu_free({:#x}) from {caller:p}: not an allocation of pc_gpu_alloc_buffer \
                         (or already reclaimed)",
                        k.get()
                    ),
                    FreeError::AlreadyFreed { key, owner, state } => format!(
                        "ERROR: refused: pc_gpu_free({:#x}) from {caller:p}: freed already ({state:?}; {})",
                        key.get(),
                        owner_line(owner)
                    ),
                });
                return;
            }
        }
        Err(_) => {
            DEGRADED.store(true, Ordering::Relaxed);
            loud(Kind::Panic, || {
                "ERROR: the ledger panicked on a free: it is off from here".into()
            });
        }
    }
    // SAFETY: `a` is a live allocation (the ledger had it live), or the ledger is off and the C
    // takes it as it always did.
    unsafe { pc_gpu_free_d3d12(a, caller) };
}

/// pc_retire_stamp / pc_retire_passed (list_retire_pc.h): a ticket that becomes a fence epoch.
struct ListRetireGate;

impl Gate for ListRetireGate {
    fn passed(&mut self, stamp: &mut RetireStamp, completed: Completed) -> bool {
        let mut v = stamp.raw();
        // SAFETY: pc_retire_passed reads and may rewrite one u64 through the pointer.
        let r = unsafe { pc_retire_passed(&mut v, completed.get()) } != 0;
        *stamp = RetireStamp::from_raw(v);
        r
    }
    fn dated(&self, stamp: RetireStamp) -> bool {
        stamp.raw() & super::retire_ffi::TICKET == 0
    }
}

/// gpu_alloc_pc.c pc_retire_push: `a` (freed through pc_rs_gpu_free) goes on the retire queue
/// with `stamp` (pc_retire_stamp()). Under g.lock.
///
/// # Safety
/// `a` is an allocation pc_gpu_free_d3d12 is retiring.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_gpu_retire_push(a: *mut CAlloc, stamp: u64) {
    if a.is_null() {
        return;
    }
    let key = AllocKey::new(a as usize);
    let r = catch_unwind(AssertUnwindSafe(|| {
        let mut s = state();
        let (tok, adopted) = match s.ledger.unpark(key) {
            Some(t) => (t, false),
            None => {
                // SAFETY: `a` is the C's live struct (it is retiring it).
                let (class, serial) = unsafe {
                    (
                        addr_of!((*a).mem_class).read(),
                        addr_of!((*a).serial).read(),
                    )
                };
                let class = MemClass::from_c(class).unwrap_or(MemClass::GpuOnly);
                let tok = s.ledger.adopt_freed(key, class, made_by(serial, null_mut()));
                s.ledger.freed_by(key, freed_by(null_mut()));
                (tok, true)
            }
        };
        s.queue.retire(tok.retire(RetireStamp::from_raw(stamp)));
        PENDING.store(s.queue.len(), Ordering::Release);
        adopted
    }));
    match r {
        Ok(false) => {}
        Ok(true) => loud(Kind::Adopted, || {
            format!(
                "retiring {:#x}, which the ledger did not see freed (a free that bypassed the wrapper)",
                a as usize
            )
        }),
        Err(_) => {
            // The queue holds the C's only reference to `a`: with no way to queue it, it leaks
            // (never reused), which is safe.
            DEGRADED.store(true, Ordering::Relaxed);
            loud(Kind::Panic, || {
                "ERROR: the ledger panicked queueing a free: it leaks".into()
            });
        }
    }
}

/// gpu_alloc_pc.c pc_retire_locked's walk: the oldest retired allocation if its stamp has passed
/// `completed`, else NULL. The C gives back its memory and frees the struct. Under g.lock.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_retire_pop(completed: u64) -> *mut CAlloc {
    let r = catch_unwind(AssertUnwindSafe(|| {
        let mut s = state();
        let back = s
            .queue
            .reclaim_one(&mut ListRetireGate, Completed::reading(completed));
        let key = back.map(|r| s.ledger.forget(r));
        PENDING.store(s.queue.len(), Ordering::Release);
        key
    }));
    match r {
        Ok(Some(k)) => k.get() as *mut CAlloc,
        Ok(None) => null_mut(),
        Err(_) => {
            DEGRADED.store(true, Ordering::Relaxed);
            loud(Kind::Panic, || {
                "ERROR: the ledger panicked in the retire walk".into()
            });
            null_mut()
        }
    }
}

/// Whether the retire queue holds anything (the C's `g.retire_head != NULL`).
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_retire_pending() -> i32 {
    i32::from(PENDING.load(Ordering::Acquire) != 0)
}

// ---- the rest of the port's GPU memory (gpu_va_track_pc.h) -----------------------------------

/// Runs `f` on the ledger under catch_unwind; a panic turns the ledger off and gives None.
fn with_ledger<R>(what: &str, f: impl FnOnce(&mut AllocState) -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(|| f(&mut state()))) {
        Ok(r) => Some(r),
        Err(_) => {
            DEGRADED.store(true, Ordering::Relaxed);
            loud(Kind::Panic, || {
                format!("ERROR: the ledger panicked in {what}: it is off from here")
            });
            None
        }
    }
}

fn log_conflicts(c: Option<Vec<Conflict>>) {
    for c in c.iter().flatten() {
        loud(Kind::Conflict, || conflict_line(c));
    }
}

fn class_of(va_class: i32) -> MemClass {
    MemClass::from_track(va_class).unwrap_or(MemClass::Region)
}

/// A GPU VA range of a resource the allocator did not make (gpu_va_track_pc.h): recorded under
/// `va_class` with `caller` as its maker, keyed by (`resource`, `offset`) as
/// pc_gpu_va_region_add keys it. A second region with the same key replaces the first.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_region(
    gpu_va: u64,
    size: u64,
    va_class: i32,
    resource: *const c_void,
    offset: u64,
    caller: *const c_void,
) {
    let Some(range) = GpuVa::known(gpu_va).and_then(|b| GpuRange::new(b, size)) else {
        return;
    };
    let n = REGIONS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let key = AllocKey::new(REGION_KEY | (n & (REGION_KEY - 1)));
    let rec = NewAlloc {
        key,
        class: class_of(va_class),
        owner: made_by(n as u64, caller),
        pieces: [
            Some(Piece {
                role: Role::Gpu,
                range,
                size,
            }),
            None,
            None,
        ],
    };
    log_conflicts(with_ledger("a region", |s| {
        if let Some(old) = s.regions.insert((resource as usize, offset), key) {
            s.ledger.remove_region(old, freed_by(caller));
        }
        s.ledger.insert(rec)
    }));
}

/// The region of (`resource`, `offset`) is gone (pc_gpu_va_region_remove): forgotten, and
/// remembered as freed by `caller`.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_region_gone(resource: *const c_void, offset: u64, caller: *const c_void) {
    with_ledger("a region's removal", |s| {
        if let Some(k) = s.regions.remove(&(resource as usize, offset)) {
            s.ledger.remove_region(k, freed_by(caller));
        }
    });
}

/// Names the allocation or region whose piece starts at `gpu_va`, and the GPU-backed title
/// windows that start there, by `va_class` (its use: the transient pool, an alias buffer).
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_label(gpu_va: u64, va_class: i32) {
    with_ledger("a label", |s| s.ledger.label(gpu_va, class_of(va_class)));
}

/// A range of title addresses: CPU-only when `gpu_base` is 0 (pager window A), else backed by
/// GPU memory from `gpu_base` (pc_addr_region_add's regions: window B, the transient pool).
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_window(
    title_base: u64,
    size: u64,
    gpu_base: u64,
    va_class: i32,
    caller: *const c_void,
) {
    track_start();
    let w = Window {
        name: class_of(va_class).name(),
        title_base,
        len: size,
        gpu: if gpu_base != 0 {
            GpuVa::known(gpu_base)
        } else {
            None
        },
        made: made_by(0, caller),
    };
    with_ledger("a window", |s| s.ledger.add_window(w));
}

/// The title window at `title_base` is gone (pc_addr_region_remove).
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_window_gone(title_base: u64, caller: *const c_void) {
    with_ledger("a window's removal", |s| {
        s.ledger.remove_window_by(title_base, freed_by(caller))
    });
}

/// One title frame ended (pc_gpu_alloc_frame_end): the frame number makes and frees carry.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_frame_end() {
    FRAME.fetch_add(1, Ordering::Relaxed);
    track_start();
}

// ---- the bind-time check (SCARLETT_VA_CHECK=1) ------------------------------------------------

/// SCARLETT_VA_CHECK: -1 unread, 0 off, 1 on. Read by gpu_va_track_pc.h PC_VA_CHECK in every
/// setter: one load and one branch when off.
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
pub static pc_rs_va_check_on: AtomicI32 = AtomicI32::new(-1);

fn env_is(name: &str, want: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == want)
}

fn env_path(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// gpu_va_track_pc.h PC_VA_* bind kinds.
fn bind_name(what: i32) -> &'static str {
    match what {
        1 => "root CBV",
        2 => "root SRV",
        3 => "root UAV",
        4 => "vertex buffer",
        5 => "index buffer",
        6 => "draw root CBV",
        7 => "draw root SRV",
        8 => "SRV descriptor",
        9 => "UAV descriptor",
        10 => "CBV descriptor",
        _ => "bind",
    }
}

fn miss_text(m: &Miss) -> String {
    match *m {
        Miss::Unknown => "in no live allocation, region or title window".into(),
        Miss::Freed(h) => format!(
            "in FREED {} {} (retire pending)",
            h.class.name(),
            h.role.name()
        ),
        Miss::PastEnd(h) => format!(
            "runs past the end of LIVE {} {} ({:#x} bytes left)",
            h.class.name(),
            h.role.name(),
            h.bytes_left
        ),
        Miss::CpuWindow { name, offset } => {
            format!("in CPU-only {name} +{offset:#x}: title CPU memory, never a GPU address")
        }
    }
}

/// Addresses and bind kinds already said (one line each), and how many misses were seen.
static SAID_VA: LazyLock<Mutex<HashSet<(u64, i32)>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static MISSES: AtomicU64 = AtomicU64::new(0);
/// Distinct misses said in full; past it, every 4096th miss.
const CHECK_LINES: usize = 256;

/// The bind-time check (gpu_va_track_pc.h): `bytes` (0: one) at `va`, a GPU VA or a title
/// address the port translates, bound as `what` by `caller` (NULL: unknown) for the program
/// `shader_key` (NULL: unknown). A miss is logged with the ledger's verdict, once per address
/// and kind, at most 256 lines and then every 4096th. Nothing else changes.
///
/// # Safety
/// `shader_key` is NULL or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_gpu_va_check(
    va: u64,
    bytes: u64,
    what: i32,
    caller: *const c_void,
    shader_key: *const c_char,
) {
    let on = pc_rs_va_check_on.load(Ordering::Relaxed);
    if on < 0 {
        let want = i32::from(env_is("SCARLETT_VA_CHECK", "1"));
        if pc_rs_va_check_on.swap(want, Ordering::Relaxed) < 0 && want == 1 {
            log("va_check: SCARLETT_VA_CHECK=1: root views, vertex/index views and title buffer \
                 descriptors are checked against the GPU ledger");
        }
        if want == 0 {
            return;
        }
    } else if on == 0 {
        return;
    }
    if va == 0 {
        return; // a null view: never read
    }
    let key = if shader_key.is_null() {
        "-".to_string()
    } else {
        // SAFETY: the caller passes a NUL-terminated key or NULL.
        unsafe { CStr::from_ptr(shader_key) }
            .to_string_lossy()
            .into_owned()
    };
    let r = catch_unwind(AssertUnwindSafe(|| {
        let miss = state().ledger.check(va, bytes).err()?;
        let n = MISSES.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let fresh = {
            let mut said = SAID_VA.lock().unwrap_or_else(PoisonError::into_inner);
            said.len() < CHECK_LINES && said.insert((va, what))
        };
        if !fresh && !n.is_multiple_of(4096) {
            return None;
        }
        sources_ready();
        let v = track::explain(va);
        let detail = v.get(1).map_or("", |s| s.trim_start());
        Some(format!(
            "va_check: MISS #{n}: {} at {va:#x} ({bytes:#x} bytes) set by {caller:p}, program {key}: {}; {}",
            bind_name(what),
            miss_text(&miss),
            if detail.is_empty() { "nothing recorded within 1 MiB" } else { detail }
        ))
    }));
    match r {
        Ok(Some(line)) => log(&line),
        Ok(None) => {}
        Err(_) => {
            pc_rs_va_check_on.store(0, Ordering::Relaxed);
            loud(Kind::Panic, || {
                "ERROR: the VA check panicked: it is off from here".into()
            });
        }
    }
}

// ---- R43: sizes for PC shaders ----------------------------------------------------------------

/// The bytes from `va` to the end of the live ledger piece holding it; 0 when no live piece holds
/// it, or the ledger is degraded (a PC shader's binding then refuses: pcs_pc.c). The count a PC
/// shader clamps its buffer accesses with comes from here, never from the title's words.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_live_bytes(va: u64) -> u64 {
    if DEGRADED.load(Ordering::Acquire) {
        return 0;
    }
    let r = catch_unwind(|| match state().ledger.lookup(va) {
        Some(h) if matches!(h.state, State::Live) => h.bytes_left,
        _ => 0,
    });
    match r {
        Ok(n) => n,
        Err(_) => {
            loud(Kind::Panic, || "ERROR: live_bytes panicked".into());
            0
        }
    }
}

// ---- the post-mortem (SCARLETT_VA_EXPLAIN_FILE, SCARLETT_VA_LEDGER_DUMP) ---------------------

fn gpu_source(visit: &mut dyn FnMut(&dyn Explain)) {
    let s = state();
    visit(&s.ledger);
}

/// The GPU ledger is one of track::explain's sources (the RAM ledger can be another).
fn sources_ready() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| track::register("gpu", gpu_source));
}

/// Logs the ledgers' verdict for `va`: what holds it, who made and freed it, and on a miss the
/// records within 1 MiB.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_gpu_va_explain(va: u64) {
    let r = catch_unwind(|| {
        sources_ready();
        track::explain(va)
    });
    match r {
        Ok(lines) => {
            for l in lines {
                log(&format!("va_explain: {l}"));
            }
        }
        Err(_) => loud(Kind::Panic, || "ERROR: va_explain panicked".into()),
    }
}

/// Explains every address in the file at `path`, then moves it to `path.done` (so the drive
/// script may write it again). False if there is no file.
fn explain_file(path: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let done = format!("{path}.done");
    if std::fs::rename(path, &done).is_err() {
        let _ = std::fs::remove_file(path);
    }
    let vas = track::parse_addresses(&text);
    log(&format!(
        "va_explain: {} address(es) from {path} (frame {})",
        vas.len(),
        FRAME.load(Ordering::Relaxed)
    ));
    for va in vas {
        pc_rs_gpu_va_explain(va);
    }
    true
}

/// Writes every ledger record to SCARLETT_VA_LEDGER_DUMP's file.
fn dump_ledger() {
    let Some(path) = env_path("SCARLETT_VA_LEDGER_DUMP") else {
        return;
    };
    let r = catch_unwind(|| -> std::io::Result<()> {
        let f = std::fs::File::create(&path)?;
        let mut w = std::io::BufWriter::new(f);
        state().ledger.dump(&mut w)?;
        std::io::Write::flush(&mut w)
    });
    match r {
        Ok(Ok(())) => log(&format!("va_explain: ledger written to {path}")),
        Ok(Err(e)) => log(&format!("va_explain: ERROR: ledger dump to {path}: {e}")),
        Err(_) => loud(Kind::Panic, || "ERROR: the ledger dump panicked".into()),
    }
}

unsafe extern "C" fn at_exit() {
    let _ = catch_unwind(|| {
        if let Some(p) = env_path("SCARLETT_VA_EXPLAIN_FILE") {
            explain_file(&p);
        }
        dump_ledger();
    });
}

/// Once: with SCARLETT_VA_EXPLAIN_FILE or SCARLETT_VA_LEDGER_DUMP set, the exit hook, and for
/// the first a thread that looks for the file every half second.
fn track_start() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = catch_unwind(|| {
            let file = env_path("SCARLETT_VA_EXPLAIN_FILE");
            let dump = env_path("SCARLETT_VA_LEDGER_DUMP");
            if file.is_none() && dump.is_none() {
                return;
            }
            // SAFETY: at_exit takes nothing and catches its own panics.
            unsafe { window_pc_on_exit(Some(at_exit)) };
            log(&format!(
                "va_explain: on: explain file {}, ledger dump {} (at exit)",
                file.as_deref().unwrap_or("-"),
                dump.as_deref().unwrap_or("-")
            ));
            if let Some(p) = file {
                let spawned = std::thread::Builder::new()
                    .name("va explain".into())
                    .spawn(move || {
                        loop {
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            let r = catch_unwind(|| {
                                if explain_file(&p) {
                                    dump_ledger();
                                }
                            });
                            if r.is_err() {
                                return;
                            }
                        }
                    });
                if spawned.is_err() {
                    log("va_explain: ERROR: no watcher thread: the file is read at exit only");
                }
            }
        });
    });
}
