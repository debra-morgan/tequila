//! What the port's other retire lists need beyond the FIFO walk of [`RetireQueue`] (A154,
//! notes/rust-port.md "Retire lists"). Every way out of the queue still goes through a [`Gate`]:
//! an entry comes back as a [`Reclaimed<T>`] only once its stamp has passed.
//!
//! - [`RetireQueue::try_retire`] / [`RetireQueue::try_retire_front`]: a push that reports an
//!   out-of-memory instead of aborting (the C lists keep the thing for good then), at the tail or
//!   at the head (alias_mem_pc.c puts a forgotten span's heap and buffers at the head).
//! - [`RetireQueue::sweep_one`]: the C lists that look at every entry and take each that has
//!   passed, keeping the rest in order (bvh_pc.c, readback_pc.c, alias_mem_pc.c,
//!   tex/tiles.rs). One entry a call, so the C can give each back before the next is gated, as
//!   its loop did.
//! - [`RetireQueue::take_newest`]: the newest entry that has passed and fits (list_pages.rs:
//!   the page used last is the likeliest in the caches).
//! - [`RetireQueue::gate_at`]: gates one entry in place without taking it (yeet_device tex/ pc_tex_trim
//!   finds the fence to wait for this way).
//! - [`RetireQueue::forget_all`]: the pool goes whole at shutdown (bvh_pc.c).
//! - [`RetireQueue::restamp`] / [`RetireQueue::remove`]: an entry whose thing was given back
//!   again later waits for the later stamp (tex/tiles.rs's trims); an entry whose thing goes by
//!   another gated path leaves without coming back (pc_tex_tiles_free).

use std::collections::TryReserveError;

use super::{Completed, Gate, Reclaimed, RetireQueue, RetireStamp, Retired};

impl<T> RetireQueue<T> {
    /// [`RetireQueue::retire`] that reports an out-of-memory; the thing is handed back then.
    pub fn try_retire(&mut self, r: Retired<T>) -> Result<(), (Retired<T>, TryReserveError)> {
        match self.q.try_reserve(1) {
            Ok(()) => {
                self.q.push_back(r);
                Ok(())
            }
            Err(e) => Err((r, e)),
        }
    }

    /// At the head: walked first. Only for lists whose C put things at the head; a FIFO walk
    /// ([`RetireQueue::reclaim_one`]) assumes stamp order, a sweep does not.
    pub fn try_retire_front(&mut self, r: Retired<T>) -> Result<(), (Retired<T>, TryReserveError)> {
        match self.q.try_reserve(1) {
            Ok(()) => {
                self.q.push_front(r);
                self.dated = 0;
                Ok(())
            }
            Err(e) => Err((r, e)),
        }
    }

    /// One step of a sweep: gates the entries from `*at` on, in order, and takes out the first
    /// that has passed; `*at` is left on the entry after it (the next call goes on from there).
    /// None once every entry from `*at` was gated and none passed. Each entry is gated once a
    /// sweep that starts at 0 and calls until None.
    pub fn sweep_one<G: Gate>(
        &mut self,
        at: &mut usize,
        gate: &mut G,
        completed: Completed,
    ) -> Option<Reclaimed<T>> {
        while let Some(e) = self.q.get_mut(*at) {
            if gate.passed(&mut e.stamp, completed) {
                return self.take_at(*at).map(|r| Reclaimed(r.item));
            }
            *at += 1;
        }
        None
    }

    /// A whole sweep: every entry that has passed, in queue order.
    pub fn sweep<G: Gate>(&mut self, gate: &mut G, completed: Completed) -> Vec<Reclaimed<T>> {
        let (mut at, mut out) = (0, Vec::new());
        while let Some(t) = self.sweep_one(&mut at, gate, completed) {
            out.push(t);
        }
        out
    }

    /// From the newest entry to the oldest: the first whose stamp has passed (gated first) and
    /// that `fits`. Entries gated before it keep any rewrite the gate made.
    pub fn take_newest<G: Gate, F: FnMut(&T) -> bool>(
        &mut self,
        gate: &mut G,
        completed: Completed,
        mut fits: F,
    ) -> Option<Reclaimed<T>> {
        let mut i = self.q.len();
        while i > 0 {
            i -= 1;
            let e = self.q.get_mut(i)?;
            if gate.passed(&mut e.stamp, completed) && fits(&e.item) {
                return self.take_at(i).map(|r| Reclaimed(r.item));
            }
        }
        None
    }

    /// Gates entry `index` (0: the head) in place: whether it has passed and its stamp after the
    /// gate. None past the tail. The entry stays.
    pub fn gate_at<G: Gate>(
        &mut self,
        index: usize,
        gate: &mut G,
        completed: Completed,
    ) -> Option<(bool, RetireStamp)> {
        let e = self.q.get_mut(index)?;
        let passed = gate.passed(&mut e.stamp, completed);
        Some((passed, e.stamp))
    }

    /// The first entry `is` picks waits for `stamp` instead, in the same place. Whether one did.
    pub fn restamp<F: FnMut(&T) -> bool>(&mut self, mut is: F, stamp: RetireStamp) -> bool {
        let Some(i) = self.q.iter().position(|e| is(&e.item)) else { return false };
        self.q[i].stamp = stamp;
        self.dated = self.dated.min(i);
        true
    }

    /// Drops every entry without its thing coming back: the pool they belong to goes whole
    /// (bvh_pc.c pc_bvh_shutdown, after the GPU is idle). How many went.
    pub fn forget_all(&mut self) -> usize {
        let n = self.q.len();
        self.q.clear();
        self.dated = 0;
        n
    }

    /// Takes out the first entry `is` picks, without its thing coming back: the [`Retired<T>`]
    /// still has no way to the `T`.
    pub fn remove<F: FnMut(&T) -> bool>(&mut self, mut is: F) -> Option<Retired<T>> {
        let i = self.q.iter().position(|e| is(&e.item))?;
        self.take_at(i)
    }

    fn take_at(&mut self, i: usize) -> Option<Retired<T>> {
        self.dated -= usize::from(i < self.dated);
        self.q.remove(i)
    }
}

#[cfg(test)]
mod tests {
    use super::super::FenceGate;
    use super::*;

    fn items(v: Vec<Reclaimed<u32>>) -> Vec<u32> {
        v.into_iter().map(Reclaimed::into_inner).collect()
    }

    fn q(stamps: &[(u32, u64)]) -> RetireQueue<u32> {
        let mut q = RetireQueue::new();
        for &(i, s) in stamps {
            q.retire(Retired::new(i, RetireStamp::from_raw(s)));
        }
        q
    }

    #[test]
    fn sweep_takes_every_passed_and_keeps_the_rest_in_order() {
        let mut q = q(&[(1, 5), (2, 9), (3, 2), (4, 7), (5, 1)]);
        assert_eq!(items(q.sweep(&mut FenceGate, Completed::reading(5))), vec![1, 3, 5]);
        assert_eq!(items(q.sweep(&mut FenceGate, Completed::reading(7))), vec![4]);
        assert_eq!(q.len(), 1);
        assert_eq!(items(q.sweep(&mut FenceGate, Completed::reading(9))), vec![2]);
    }

    #[test]
    fn take_newest_searches_from_the_tail() {
        let mut q = q(&[(10, 1), (20, 1), (30, 9), (40, 1)]);
        let c = Completed::reading(5);
        assert_eq!(q.take_newest(&mut FenceGate, c, |&x| x < 40).map(Reclaimed::into_inner), Some(20));
        assert_eq!(q.take_newest(&mut FenceGate, c, |_| true).map(Reclaimed::into_inner), Some(40));
        assert_eq!(q.take_newest(&mut FenceGate, c, |&x| x == 30).map(Reclaimed::into_inner), None);
    }

    #[test]
    fn front_restamp_remove_gate_at() {
        let mut q = q(&[(1, 3)]);
        q.try_retire_front(Retired::new(0, RetireStamp::from_raw(4))).ok().unwrap();
        q.try_retire(Retired::new(2, RetireStamp::from_raw(2))).ok().unwrap();
        assert_eq!(q.gate_at(0, &mut FenceGate, Completed::reading(3)), Some((false, RetireStamp::from_raw(4))));
        assert_eq!(q.gate_at(3, &mut FenceGate, Completed::reading(3)), None);
        assert!(q.restamp(|&x| x == 1, RetireStamp::from_raw(8)));
        assert!(!q.restamp(|&x| x == 7, RetireStamp::from_raw(8)));
        assert_eq!(q.remove(|&x| x == 2).map(|r| r.stamp()), Some(RetireStamp::from_raw(2)));
        assert_eq!(items(q.sweep(&mut FenceGate, Completed::reading(5))), vec![0]);
        assert_eq!(items(q.sweep(&mut FenceGate, Completed::reading(8))), vec![1]);
    }

    #[test]
    fn forget_all_hands_nothing_back() {
        let mut q = q(&[(1, 1), (2, 1)]);
        assert_eq!(q.forget_all(), 2);
        assert!(q.sweep(&mut FenceGate, Completed::reading(9)).is_empty());
    }
}
