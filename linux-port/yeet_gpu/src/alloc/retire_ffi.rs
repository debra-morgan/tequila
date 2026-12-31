//! The C boundary of [`RetireQueue`] for the port's retire lists (src/memory/retire_rs_pc.h;
//! notes/rust-port.md "Retire lists"). A154.
//!
//! A C list that gave its freed things back after a fence, a retire stamp or a scan now keeps
//! them in a `pc_rq` (a `RetireQueue<RqItem>`): three u64 the list chooses (a chunk index, a
//! pointer, a VA and a size, ...). They come back to the C only through one of the gates below,
//! so a list cannot hand out a thing before its stamp has passed.
//!
//! Gates (`gate` argument):
//! - [`PC_RQ_TICKET`]: `pc_retire_passed(&stamp, completed)` (list_retire_pc.h), as the VRAM
//!   allocator's FIFO (alloc/ffi.rs).
//! - [`PC_RQ_TICKET_SHARED`] (sweeps only): alias_mem_pc.c's: a ticket is turned into its epoch
//!   with `completed` = UINT64_MAX, and every later entry of the same sweep with the same ticket
//!   gets the epoch the first got (the cursor keeps it); then `stamp <= completed`.
//!
//! Any other gate passes nothing. A NULL queue holds nothing and takes nothing. A queue is not
//! locked here: every call on one queue runs under its C list's lock, as the C list did.
//! Nothing here panics (pushes reserve first and report an out-of-memory as 0); the only C
//! called is pc_retire_passed.

use super::retire::{Completed, Gate, RetireQueue, RetireStamp, Retired};

/// What a C list keeps per freed thing; its meaning is the list's.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RqItem {
    pub v: [u64; 3],
}

/// `pc_rq`: one C list's queue.
pub struct Rq(RetireQueue<RqItem>);

/// `pc_rq_cursor`: a sweep's place and its shared-ticket memo. Zero it before the sweep.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RqCursor {
    pub at: u64,
    pub seen: u64,
    pub seen_as: u64,
}

pub const PC_RQ_TICKET: u32 = 0;
pub const PC_RQ_TICKET_SHARED: u32 = 2;

const _: () = assert!(size_of::<RqItem>() == 24 && align_of::<RqItem>() == 8);
const _: () = assert!(size_of::<RqCursor>() == 24 && align_of::<RqCursor>() == 8);

#[cfg(windows)]
unsafe extern "C" {
    /// yeet_device queue (list_retire_pc.h).
    fn pc_retire_passed(stamp: *mut u64, completed: u64) -> i32;
}

#[cfg(windows)]
fn ticket_passed(stamp: &mut u64, completed: u64) -> bool {
    // SAFETY: pc_retire_passed reads and may rewrite one u64 through the pointer.
    unsafe { pc_retire_passed(stamp, completed) != 0 }
}

/// Host builds (tests): yeet_device's pc_retire_passed with list_retire_pc.c's pc_lr_clear
/// modelled as "every ticket up to [`host_ticket::set`]'s `clear_up_to` is clear". Tickets clear
/// in ticket order in the port too (notes/rust-port.md "Retire lists").
#[cfg(not(windows))]
pub mod host_ticket {
    use std::cell::Cell;

    /// yeet_device queue_rules.rs PENDING.
    pub const PENDING: u64 = 1 << 63;

    thread_local! {
        static CLEAR_UP_TO: Cell<u64> = const { Cell::new(0) };
        static EPOCH: Cell<u64> = const { Cell::new(0) };
        static DRIFT: Cell<bool> = const { Cell::new(false) };
    }

    /// Tickets up to `clear_up_to` are clear; `epoch` is the epoch signalled last. `drift`: the
    /// epoch moves on after every ticket turned into it, as another thread's submits move it
    /// between two gates of one walk in the port.
    pub fn set(clear_up_to: u64, epoch: u64, drift: bool) {
        CLEAR_UP_TO.with(|c| c.set(clear_up_to));
        EPOCH.with(|c| c.set(epoch));
        DRIFT.with(|c| c.set(drift));
    }

    /// The epoch signalled last (it moves when `drift` is on).
    pub fn epoch() -> u64 {
        EPOCH.with(Cell::get)
    }

    /// pc_retire_passed, line by line.
    pub fn passed(stamp: &mut u64, completed: u64) -> bool {
        if *stamp & PENDING != 0 {
            if *stamp & !PENDING > CLEAR_UP_TO.with(Cell::get) {
                return false;
            }
            *stamp = EPOCH.with(Cell::get);
            if DRIFT.with(Cell::get) {
                EPOCH.with(|c| c.set(c.get() + 1));
            }
        }
        *stamp <= completed
    }
}

#[cfg(not(windows))]
fn ticket_passed(stamp: &mut u64, completed: u64) -> bool {
    host_ticket::passed(stamp, completed)
}

enum CGate<'a> {
    Ticket,
    Shared { seen: &'a mut u64, seen_as: &'a mut u64 },
    Never,
}

impl<'a> CGate<'a> {
    fn of(gate: u32, memo: Option<(&'a mut u64, &'a mut u64)>) -> CGate<'a> {
        match (gate, memo) {
            (PC_RQ_TICKET, _) => CGate::Ticket,
            (PC_RQ_TICKET_SHARED, Some((seen, seen_as))) => CGate::Shared { seen, seen_as },
            _ => CGate::Never,
        }
    }
}

impl Gate for CGate<'_> {
    fn passed(&mut self, stamp: &mut RetireStamp, completed: Completed) -> bool {
        let mut v = stamp.raw();
        let r = match self {
            CGate::Ticket => ticket_passed(&mut v, completed.get()),
            CGate::Shared { seen, seen_as } => {
                // alias_mem_pc.c collect_locked, as it was.
                let was = v;
                if **seen != 0 && was == **seen {
                    v = **seen_as;
                } else if ticket_passed(&mut v, u64::MAX) && v != was {
                    **seen = was;
                    **seen_as = v;
                }
                v <= completed.get()
            }
            CGate::Never => false,
        };
        if !matches!(self, CGate::Never) {
            *stamp = RetireStamp::from_raw(v);
        }
        r
    }
    fn dated(&self, stamp: RetireStamp) -> bool {
        !matches!(self, CGate::Ticket) || stamp.raw() & TICKET == 0
    }
}

/// yeet_device queue_rules.rs PENDING: a stamp that is still a ticket.
pub(super) const TICKET: u64 = 1 << 63;

/// # Safety
/// `q` is NULL or from [`pc_rs_rq_new`], not freed, and no other call on it runs meanwhile.
unsafe fn queue<'a>(q: *mut Rq) -> Option<&'a mut RetireQueue<RqItem>> {
    // SAFETY: as the caller promises.
    unsafe { q.as_mut() }.map(|r| &mut r.0)
}

/// An empty queue (never freed: the C lists are process-long), or NULL out of memory.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_rq_new() -> *mut Rq {
    let mut b = Vec::new();
    if b.try_reserve_exact(1).is_err() {
        return core::ptr::null_mut();
    }
    b.push(Rq(RetireQueue::new()));
    Box::leak(b.into_boxed_slice()).as_mut_ptr()
}

/// `*item` waits for `stamp`, at the tail (`front` 0) or the head. 0: not queued (NULL queue or
/// item, out of memory): the C keeps the thing for good, as its own lists did when full.
///
/// # Safety
/// `q` as [`queue`]; `item` NULL or readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_push(q: *mut Rq, item: *const RqItem, stamp: u64, front: i32) -> i32 {
    // SAFETY: as the caller promises.
    let (Some(q), Some(item)) = (unsafe { queue(q) }, unsafe { item.as_ref() }) else {
        return 0;
    };
    let r = Retired::new(*item, RetireStamp::from_raw(stamp));
    let r = if front != 0 { q.try_retire_front(r) } else { q.try_retire(r) };
    i32::from(r.is_ok())
}

/// FIFO walk: the head into `*out` if its stamp has passed `completed`. 0: empty, or the head
/// has not passed (then nothing behind it is looked at).
///
/// # Safety
/// `q` as [`queue`]; `out` NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_pop(q: *mut Rq, gate: u32, completed: u64, out: *mut RqItem) -> i32 {
    // SAFETY: as the caller promises.
    let (Some(q), Some(out)) = (unsafe { queue(q) }, unsafe { out.as_mut() }) else {
        return 0;
    };
    let (mut seen, mut seen_as) = (0, 0);
    let mut g = CGate::of(gate, Some((&mut seen, &mut seen_as)));
    match q.reclaim_one(&mut g, Completed::reading(completed)) {
        Some(r) => {
            *out = r.into_inner();
            1
        }
        None => 0,
    }
}

/// Sweep: from `c->at`, gates each entry in order and takes out the first that has passed into
/// `*out`; `c->at` is left on the next entry. 0 once none from `c->at` on has passed. Zero `*c`,
/// then call until 0: every entry is gated once and the rest stay in order.
///
/// # Safety
/// `q` as [`queue`]; `c` and `out` NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_sweep(
    q: *mut Rq,
    gate: u32,
    completed: u64,
    c: *mut RqCursor,
    out: *mut RqItem,
) -> i32 {
    // SAFETY: as the caller promises.
    let (Some(q), Some(c), Some(out)) = (unsafe { queue(q) }, unsafe { c.as_mut() }, unsafe { out.as_mut() })
    else {
        return 0;
    };
    let mut at = usize::try_from(c.at).unwrap_or(usize::MAX);
    let mut g = CGate::of(gate, Some((&mut c.seen, &mut c.seen_as)));
    let r = q.sweep_one(&mut at, &mut g, Completed::reading(completed));
    c.at = at as u64;
    match r {
        Some(r) => {
            *out = r.into_inner();
            1
        }
        None => 0,
    }
}

/// Gates entry `index` (0: the head) in place and writes its stamp after the gate to `*stamp`.
/// 1: it has passed; 0: it has not, or there is no such entry (`*stamp` untouched then).
///
/// # Safety
/// `q` as [`queue`]; `stamp` NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_gate_at(
    q: *mut Rq,
    gate: u32,
    completed: u64,
    index: u64,
    stamp: *mut u64,
) -> i32 {
    // SAFETY: as the caller promises.
    let (Some(q), Some(stamp)) = (unsafe { queue(q) }, unsafe { stamp.as_mut() }) else {
        return 0;
    };
    let Ok(index) = usize::try_from(index) else {
        return 0;
    };
    let (mut seen, mut seen_as) = (0, 0);
    let mut g = CGate::of(gate, Some((&mut seen, &mut seen_as)));
    match q.gate_at(index, &mut g, Completed::reading(completed)) {
        Some((passed, s)) => {
            *stamp = s.raw();
            i32::from(passed)
        }
        None => 0,
    }
}

/// The first entry whose `v[0]` is `key` waits for `stamp` instead, in its place. 1: found.
///
/// # Safety
/// `q` as [`queue`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_restamp(q: *mut Rq, key: u64, stamp: u64) -> i32 {
    // SAFETY: as the caller promises.
    let Some(q) = (unsafe { queue(q) }) else { return 0 };
    i32::from(q.restamp(|i| i.v[0] == key, RetireStamp::from_raw(stamp)))
}

/// Takes out the first entry whose `v[0]` is `key`; it does not come back (the C gives the
/// thing back by another gated path). 1: found.
///
/// # Safety
/// `q` as [`queue`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_remove(q: *mut Rq, key: u64) -> i32 {
    // SAFETY: as the caller promises.
    let Some(q) = (unsafe { queue(q) }) else { return 0 };
    i32::from(q.remove(|i| i.v[0] == key).is_some())
}

/// Drops every entry without handing any back (the pool they belong to goes whole).
///
/// # Safety
/// `q` as [`queue`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_clear(q: *mut Rq) {
    // SAFETY: as the caller promises.
    if let Some(q) = unsafe { queue(q) } {
        q.forget_all();
    }
}

/// Entries waiting. Reads only: may run under the list's lock taken shared.
///
/// # Safety
/// `q` NULL or from [`pc_rs_rq_new`]; no call that changes it runs meanwhile.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_rq_len(q: *const Rq) -> u64 {
    // SAFETY: as the caller promises.
    unsafe { q.as_ref() }.map_or(0, |q| q.0.len() as u64)
}
