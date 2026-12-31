//! Fence-gated frees: a freed thing comes back only after the GPU is past it.
//!
//! [`Retired<T>`] holds a freed `T` and its retire stamp. It has no accessor for the `T`: the
//! only way back is [`RetireQueue::reclaim_one`] / [`RetireQueue::reclaim`], which hand it out
//! once the gate says the stamp has passed the completed fence value. So "reuse before the GPU
//! finished the list that read it" cannot be written: there is no code path from a `Retired<T>`
//! to its `T` that skips the gate.
//!
//! ```compile_fail
//! use yeet_gpu::alloc::{Retired, RetireStamp};
//! let r = Retired::new(vec![0u8; 16], RetireStamp::from_raw(7));
//! let reused = r.item; // private: the bytes come back only through the queue
//! ```
//!
//! ```compile_fail
//! use yeet_gpu::alloc::Reclaimed;
//! // Proof that the gate passed is made only by the queue.
//! let forged = Reclaimed(vec![0u8; 16]);
//! ```
//!
//! The queue is FIFO in stamp order, and a walk ends at the first stamp that has not passed,
//! as every retire queue of the port does (list_retire_pc.h: "Callers keep their retire queues
//! in stamp order, so the first that has not passed ends the walk").
//!
//! The gate is a trait so the same queue serves the port's list-retire stamps
//! (`pc_retire_stamp` / `pc_retire_passed`, yeet_device queue: a ticket that turns into a fence epoch
//! in place) and a plain fence value ([`FenceGate`], the host tests).

use std::collections::VecDeque;

// A154: the scans, head pushes and in-place gating the port's other retire lists need.
mod more;

/// A retire stamp as the gate defines it: for the port, what `pc_retire_stamp()` returned (a
/// pending list-retire ticket, rewritten to a fence epoch by the gate once clear); for
/// [`FenceGate`], the fence value the last submission that may name the thing signals.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct RetireStamp(u64);

impl RetireStamp {
    #[inline]
    pub const fn from_raw(v: u64) -> RetireStamp {
        RetireStamp(v)
    }
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// A reading of the queue's completed fence value (`pc_gpu_fence_completed_value`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(transparent)]
pub struct Completed(u64);

impl Completed {
    /// The value read from the fence. Readings only grow; a stale (smaller) reading only
    /// reclaims less.
    #[inline]
    pub const fn reading(v: u64) -> Completed {
        Completed(v)
    }
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Whether a stamp has passed. May rewrite the stamp in place (a list-retire ticket that has
/// cleared becomes its fence epoch, as pc_retire_passed does).
pub trait Gate {
    fn passed(&mut self, stamp: &mut RetireStamp, completed: Completed) -> bool;
    /// Whether `stamp` is a fence value by now, not a ticket whose lists may still be open.
    fn dated(&self, _stamp: RetireStamp) -> bool {
        true
    }
}

/// A stamp is a fence value; it has passed once the fence completed it.
#[derive(Clone, Copy, Default, Debug)]
pub struct FenceGate;

impl Gate for FenceGate {
    #[inline]
    fn passed(&mut self, stamp: &mut RetireStamp, completed: Completed) -> bool {
        stamp.0 <= completed.0
    }
}

/// A freed `T` waiting for the GPU. The `T` is out of reach until a [`RetireQueue`] gives it
/// back. Dropping a `Retired<T>` drops the `T` without reusing it (a leak, never a reuse).
#[must_use = "a freed thing must go on a RetireQueue, or it is never reused"]
pub struct Retired<T> {
    item: T,
    stamp: RetireStamp,
}

impl<T> Retired<T> {
    pub fn new(item: T, stamp: RetireStamp) -> Retired<T> {
        Retired { item, stamp }
    }
    pub fn stamp(&self) -> RetireStamp {
        self.stamp
    }
}

/// A freed `T` the gate let through: proof that the GPU is past it. Made only by
/// [`RetireQueue`], so an API that reuses memory can ask for a `Reclaimed<T>` (the ledger's
/// `forget` does) and a freed thing that skipped the queue does not fit.
pub struct Reclaimed<T>(T);

impl<T> Reclaimed<T> {
    pub fn get(&self) -> &T {
        &self.0
    }
    pub fn into_inner(self) -> T {
        self.0
    }
}

/// Freed things in stamp order.
pub struct RetireQueue<T> {
    q: VecDeque<Retired<T>>,
    /// The entries before this index have their fence value (never too many; fewer only costs time).
    dated: usize,
}

impl<T> Default for RetireQueue<T> {
    fn default() -> Self {
        RetireQueue::new()
    }
}

impl<T> RetireQueue<T> {
    pub const fn new() -> RetireQueue<T> {
        RetireQueue { q: VecDeque::new(), dated: 0 }
    }

    /// Onto the tail. The caller retires in stamp order (a stamp taken later is never earlier).
    pub fn retire(&mut self, r: Retired<T>) {
        self.q.push_back(r);
    }

    /// The oldest freed thing, if its stamp has passed `completed`; None otherwise (also when a
    /// later one has passed: the walk stops at the first that has not).
    ///
    /// Where the walk stops, every ticket behind the head that is clear gets its fence value too
    /// (A263). A ticket's value is the last submission when it is looked at. Looked at only as the
    /// head, each entry got a value newer than the one before it was freed by: with a GPU that is
    /// never idle, one entry came back per GPU latency, and the queue grew for as long as it lasted.
    pub fn reclaim_one<G: Gate>(
        &mut self,
        gate: &mut G,
        completed: Completed,
    ) -> Option<Reclaimed<T>> {
        let head = self.q.front_mut()?;
        if !gate.passed(&mut head.stamp, completed) {
            if gate.dated(head.stamp) {
                self.date_rest(gate);
            }
            return None;
        }
        self.dated = self.dated.saturating_sub(1);
        self.q.pop_front().map(|r| Reclaimed(r.item))
    }

    /// Gives every entry its fence value, up to the first whose lists are still open (tickets
    /// clear in the order they were taken). Each entry is dated once.
    fn date_rest<G: Gate>(&mut self, gate: &mut G) {
        while let Some(e) = self.q.get_mut(self.dated) {
            if !gate.dated(e.stamp) {
                gate.passed(&mut e.stamp, Completed::reading(0));
                if !gate.dated(e.stamp) {
                    return;
                }
            }
            self.dated += 1;
        }
    }

    /// Every freed thing from the head whose stamp has passed, in free order.
    pub fn reclaim<G: Gate>(&mut self, gate: &mut G, completed: Completed) -> Vec<Reclaimed<T>> {
        let mut out = Vec::new();
        while let Some(t) = self.reclaim_one(gate, completed) {
            out.push(t);
        }
        out
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }
    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fence(q: &mut RetireQueue<u32>, v: u64) -> Vec<u32> {
        walk(q, &mut FenceGate, v)
    }

    fn walk<G: Gate>(q: &mut RetireQueue<u32>, g: &mut G, v: u64) -> Vec<u32> {
        q.reclaim(g, Completed::reading(v))
            .into_iter()
            .map(Reclaimed::into_inner)
            .collect()
    }

    #[test]
    fn nothing_back_before_the_fence() {
        let mut q = RetireQueue::new();
        q.retire(Retired::new(1u32, RetireStamp::from_raw(5)));
        q.retire(Retired::new(2u32, RetireStamp::from_raw(6)));
        assert!(fence(&mut q, 4).is_empty());
        assert_eq!(q.len(), 2);
        assert_eq!(fence(&mut q, 5), vec![1]);
        assert_eq!(fence(&mut q, 5), Vec::<u32>::new());
        assert_eq!(fence(&mut q, 100), vec![2]);
        assert!(q.is_empty());
    }

    #[test]
    fn walk_stops_at_the_first_not_passed() {
        // FIFO, as the C: a later item whose stamp passed still waits behind an earlier one.
        let mut q = RetireQueue::new();
        q.retire(Retired::new(1u32, RetireStamp::from_raw(9)));
        q.retire(Retired::new(2u32, RetireStamp::from_raw(3)));
        assert!(fence(&mut q, 5).is_empty());
        assert_eq!(fence(&mut q, 9), vec![1, 2]);
    }

    /// The gate may rewrite the stamp (a list-retire ticket becoming an epoch); the rewrite is
    /// kept for the next walk, as pc_retire_passed's write through its pointer is.
    struct TicketGate {
        clear_up_to: u64,
        epoch: u64,
        calls: u32,
    }
    const PENDING: u64 = 1 << 63;
    impl Gate for TicketGate {
        fn passed(&mut self, stamp: &mut RetireStamp, completed: Completed) -> bool {
            self.calls += 1;
            if stamp.0 & PENDING != 0 {
                if stamp.0 & !PENDING > self.clear_up_to {
                    return false;
                }
                stamp.0 = self.epoch;
            }
            stamp.0 <= completed.0
        }
    }

    #[test]
    fn gate_rewrites_the_stamp_in_place() {
        let mut q = RetireQueue::new();
        q.retire(Retired::new(7u32, RetireStamp::from_raw(PENDING | 4)));
        let mut g = TicketGate {
            clear_up_to: 3,
            epoch: 10,
            calls: 0,
        };
        assert!(walk(&mut q, &mut g, 100).is_empty()); // ticket not clear
        g.clear_up_to = 4;
        assert!(walk(&mut q, &mut g, 9).is_empty()); // clear: epoch 10 > 9
        g.epoch = 1; // a later epoch must not move the stamp already taken
        assert!(walk(&mut q, &mut g, 9).is_empty());
        assert_eq!(walk(&mut q, &mut g, 10), vec![7]);
        assert_eq!(g.calls, 4);
    }

    /// Every fence value the epoch signalled last when the ticket was looked at; all are clear.
    struct BusyGate {
        epoch: u64,
        clear_up_to: u64,
    }
    impl Gate for BusyGate {
        fn passed(&mut self, stamp: &mut RetireStamp, completed: Completed) -> bool {
            if stamp.0 & PENDING != 0 {
                if stamp.0 & !PENDING > self.clear_up_to {
                    return false;
                }
                stamp.0 = self.epoch;
            }
            stamp.0 <= completed.0
        }
        fn dated(&self, stamp: RetireStamp) -> bool {
            stamp.0 & PENDING == 0
        }
    }

    /// A GPU that is never idle: `completed` stays two submissions behind. Ten things are freed a
    /// submission; what waits must stay at what those two submissions hold.
    #[test]
    fn a_busy_gpu_does_not_grow_the_queue() {
        let mut q = RetireQueue::new();
        let (mut ticket, mut back) = (0u64, 0usize);
        for epoch in 3..1000u64 {
            for _ in 0..10 {
                ticket += 1;
                q.retire(Retired::new(ticket as u32, RetireStamp::from_raw(PENDING | ticket)));
            }
            let mut g = BusyGate { epoch, clear_up_to: ticket };
            back += walk(&mut q, &mut g, epoch - 2).len();
            assert!(q.len() <= 30, "{} wait at epoch {epoch}", q.len());
        }
        assert_eq!(back + q.len(), ticket as usize);
    }

    #[test]
    fn dating_stops_at_an_open_list_and_keeps_each_first_value() {
        let mut q = RetireQueue::new();
        for t in 1..=4u64 {
            q.retire(Retired::new(t as u32, RetireStamp::from_raw(PENDING | t)));
        }
        // 1 to 3 are clear at epoch 5; 4 waits for a list still open.
        assert!(walk(&mut q, &mut BusyGate { epoch: 5, clear_up_to: 3 }, 4).is_empty());
        assert_eq!(walk(&mut q, &mut BusyGate { epoch: 9, clear_up_to: 3 }, 5), vec![1, 2, 3]);
        // 4 clears at epoch 9: not before that, though 5 is long done.
        let mut g = BusyGate { epoch: 9, clear_up_to: 4 };
        assert!(walk(&mut q, &mut g, 8).is_empty());
        assert_eq!(walk(&mut q, &mut g, 9), vec![4]);
    }

    /// Entries put at the head, taken out or stamped again between walks are dated again.
    #[test]
    fn dating_follows_changes_in_the_middle() {
        let mut q = RetireQueue::new();
        for t in 1..=3u64 {
            q.retire(Retired::new(t as u32, RetireStamp::from_raw(PENDING | t)));
        }
        let mut g = BusyGate { epoch: 5, clear_up_to: 3 };
        assert!(walk(&mut q, &mut g, 4).is_empty()); // 1 to 3 dated 5
        assert!(q.remove(|&i| i == 1).is_some());
        assert!(q.restamp(|&i| i == 3, RetireStamp::from_raw(PENDING | 4)));
        q.try_retire_front(Retired::new(9, RetireStamp::from_raw(PENDING | 3))).ok().unwrap();
        g.epoch = 6;
        assert!(walk(&mut q, &mut g, 5).is_empty()); // 9 dated 6 heads the queue; 3 is not clear
        g = BusyGate { epoch: 7, clear_up_to: 4 };
        assert_eq!(walk(&mut q, &mut g, 6), vec![9, 2]);
        assert_eq!(walk(&mut q, &mut g, 7), vec![3]);
    }

    /// The C list (gpu_alloc_pc.c pc_retire_push / pc_retire_locked before this change),
    /// transliterated: a singly linked FIFO whose walk pops while the head has passed.
    struct CFifo {
        items: Vec<(u32, u64)>,
    }
    impl CFifo {
        fn push(&mut self, item: u32, stamp: u64) {
            self.items.push((item, stamp));
        }
        fn retire_locked(&mut self, completed: u64) -> Vec<u32> {
            let mut out = Vec::new();
            while let Some(&(item, stamp)) = self.items.first() {
                if stamp > completed {
                    break;
                }
                self.items.remove(0);
                out.push(item);
            }
            out
        }
    }

    #[test]
    fn same_order_as_the_c_fifo() {
        // A fixed pseudo-random run of pushes (stamps non-decreasing, with ties, as the C's
        // are) and walks at growing fence values: both give back the same items in each walk.
        let mut x: u32 = 0x9E37_79B9;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        let mut q = RetireQueue::new();
        let mut c = CFifo { items: Vec::new() };
        let (mut stamp, mut completed) = (1u64, 0u64);
        for i in 0..20_000u32 {
            let r = next();
            if r % 3 != 0 {
                stamp += u64::from(r % 4 == 0);
                q.retire(Retired::new(i, RetireStamp::from_raw(stamp)));
                c.push(i, stamp);
            } else {
                completed = (completed + u64::from(r % 5)).min(stamp);
                assert_eq!(
                    fence(&mut q, completed),
                    c.retire_locked(completed),
                    "walk at item {i}"
                );
            }
        }
        assert_eq!(fence(&mut q, u64::MAX), c.retire_locked(u64::MAX));
        assert!(q.is_empty());
    }
}
