//! A154: each retire list moved onto the Rust RetireQueue (alloc/retire_ffi.rs) gives back the
//! same things at the same calls as its old C list (but for `date_rest`, A263). Each module has a line-by-line Rust copy of
//! the old C list and the new C's calls (through the exported `pc_rs_rq_*`), driven by the same
//! pseudo-random run of frees, walks, ticket clears, epochs and completed values; every walk's
//! result must be equal. Gate: yeet_device's pc_retire_passed with tickets that clear in ticket
//! order (`host_ticket`, the host stand-in of list_retire_pc.c). Host only:
//! `cargo test -p yeet_gpu --target x86_64-unknown-linux-gnu --test retire_lists`.
#![cfg(not(windows))]

use yeet_gpu::alloc::retire_ffi::{
    PC_RQ_TICKET, PC_RQ_TICKET_SHARED, Rq, RqCursor, RqItem, host_ticket, pc_rs_rq_gate_at,
    pc_rs_rq_len, pc_rs_rq_new, pc_rs_rq_pop, pc_rs_rq_push, pc_rs_rq_remove, pc_rs_rq_restamp,
    pc_rs_rq_sweep,
};

/// xorshift32, fixed seed per test.
struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// The world both copies see: tickets handed out, how many are clear, the epoch signalled last
/// and the completed fence value. Moves forward only, as the port's do. The epoch also moves
/// after each ticket turned into it (`drift`), so a walk's gates see different epochs.
struct World {
    tickets: u64,
    clear: u64,
    epoch: u64,
    completed: u64,
}
impl World {
    fn new() -> World {
        let w = World { tickets: 0, clear: 0, epoch: 1, completed: 0 };
        host_ticket::set(0, 1, true);
        w
    }
    /// yeet_device pc_retire_stamp.
    fn stamp(&mut self) -> u64 {
        self.tickets += 1;
        host_ticket::PENDING | self.tickets
    }
    /// Lists get submitted and the GPU moves on, a random amount each.
    fn step(&mut self, r: &mut Rng) {
        self.epoch = host_ticket::epoch();
        match r.below(4) {
            // Past the tickets taken: no list open, so the next tickets are clear at once.
            // Lists close: some of the tickets taken (and up to two not yet taken) clear.
            0 => self.clear += u64::from(r.below(((self.tickets + 2 - self.clear).min(64) + 1) as u32)),
            1 => self.epoch += u64::from(r.below(3)),
            // The GPU gets part of the way to the epoch signalled last.
            _ => self.completed += u64::from(r.below(((self.epoch - self.completed).min(64) + 1) as u32)),
        }
        host_ticket::set(self.clear, self.epoch, true);
    }
}

impl World {
    /// Runs the old copy's step, then the new copy's from the same ticket state (drift moved
    /// the epoch in the first); both must have turned as many tickets into epochs.
    fn both<A, B>(&self, old: impl FnOnce() -> A, new: impl FnOnce() -> B) -> (A, B) {
        let e0 = host_ticket::epoch();
        let a = old();
        let e1 = host_ticket::epoch();
        host_ticket::set(self.clear, e0, true);
        let b = new();
        assert_eq!(host_ticket::epoch(), e1, "the copies gated different tickets");
        (a, b)
    }
}

fn item(a: u64, b: u64, c: u64) -> RqItem {
    RqItem { v: [a, b, c] }
}

/// Where a FIFO walk stops, the clear tickets behind the head get their epochs too (A263): the
/// one change to the old lists' walks.
fn date_rest<'a>(stamps: impl Iterator<Item = &'a mut u64>) {
    for s in stamps {
        host_ticket::passed(s, 0);
        if *s & host_ticket::PENDING != 0 {
            break;
        }
    }
}

mod root_bound {
    //! root_bound_pc.c rb_take / pc_rb_list_release, before A154 (master 9924bec).
    use super::*;

    const CHUNKS: usize = 64;

    /// The old C, line by line.
    struct OldRb {
        free: [u16; CHUNKS],
        nfree: usize,
        retired: [(u64, u16); CHUNKS],
        rhead: usize,
        rcount: usize,
    }
    impl OldRb {
        fn new() -> OldRb {
            let mut free = [0u16; CHUNKS];
            for (i, f) in free.iter_mut().enumerate() {
                *f = (CHUNKS - 1 - i) as u16;
            }
            OldRb { free, nfree: CHUNKS, retired: [(0, 0); CHUNKS], rhead: 0, rcount: 0 }
        }
        fn take(&mut self, done: u64) -> Option<u16> {
            while self.rcount > 0 && host_ticket::passed(&mut self.retired[self.rhead].0, done) {
                self.free[self.nfree] = self.retired[self.rhead].1;
                self.nfree += 1;
                self.rhead = (self.rhead + 1) % CHUNKS;
                self.rcount -= 1;
            }
            let (head, n) = (self.rhead, self.rcount);
            let (front, back) = self.retired.split_at_mut(head);
            date_rest(back.iter_mut().chain(front).take(n).map(|e| &mut e.0));
            if self.nfree == 0 {
                return None;
            }
            self.nfree -= 1;
            Some(self.free[self.nfree])
        }
        fn release(&mut self, chunks: &[u16], stamp: u64) {
            for &c in chunks {
                let at = (self.rhead + self.rcount) % CHUNKS;
                self.retired[at] = (stamp, c);
                self.rcount += 1;
            }
        }
    }

    /// The new C (root_bound_pc.c after A154), its queue calls through the Rust exports.
    struct NewRb {
        free: [u16; CHUNKS],
        nfree: usize,
        retired: *mut Rq,
    }
    impl NewRb {
        fn new() -> NewRb {
            let mut free = [0u16; CHUNKS];
            for (i, f) in free.iter_mut().enumerate() {
                *f = (CHUNKS - 1 - i) as u16;
            }
            NewRb { free, nfree: CHUNKS, retired: pc_rs_rq_new() }
        }
        fn take(&mut self, done: u64) -> Option<u16> {
            let mut back = RqItem::default();
            while unsafe { pc_rs_rq_pop(self.retired, PC_RQ_TICKET, done, &mut back) } != 0 {
                self.free[self.nfree] = back.v[0] as u16;
                self.nfree += 1;
            }
            if self.nfree == 0 {
                return None;
            }
            self.nfree -= 1;
            Some(self.free[self.nfree])
        }
        fn release(&mut self, chunks: &[u16], stamp: u64) {
            for &c in chunks {
                let it = item(u64::from(c), 0, 0);
                assert_eq!(unsafe { pc_rs_rq_push(self.retired, &it, stamp, 0) }, 1);
            }
        }
        fn retiring(&self) -> usize {
            unsafe { pc_rs_rq_len(self.retired) as usize }
        }
    }

    #[test]
    fn same_chunks_as_the_old_ring() {
        let (mut r, mut w) = (Rng(0x2545_F491), World::new());
        let (mut old, mut new) = (OldRb::new(), NewRb::new());
        // Lists recording, each holding the chunks it took.
        let mut lists: Vec<Vec<u16>> = vec![Vec::new(); 6];
        let (mut takes, mut dry) = (0u32, 0u32);
        for step in 0..200_000u32 {
            match r.below(8) {
                0..=3 => {
                    let l = r.below(lists.len() as u32) as usize;
                    let (a, b) = w.both(|| old.take(w.completed), || new.take(w.completed));
                    assert_eq!(a, b, "take at step {step}");
                    match a {
                        Some(c) => {
                            lists[l].push(c);
                            takes += 1;
                        }
                        None => dry += 1,
                    }
                }
                4 => {
                    let l = r.below(lists.len() as u32) as usize;
                    if !lists[l].is_empty() {
                        let s = w.stamp();
                        w.both(|| old.release(&lists[l], s), || new.release(&lists[l], s));
                        lists[l].clear();
                    }
                }
                _ => w.step(&mut r),
            }
            assert_eq!(old.rcount, new.retiring(), "retiring at step {step}");
        }
        // The run reached both a dry ring and plenty of reuse.
        assert!(takes > 20_000 && dry > 1_000, "takes {takes}, dry {dry}");
    }
}

/// One sweep through the exports, as the new C's loops make it: every item taken, in order.
fn sweep(q: *mut Rq, gate: u32, completed: u64) -> Vec<RqItem> {
    let (mut c, mut it, mut out) = (RqCursor::default(), RqItem::default(), Vec::new());
    while unsafe { pc_rs_rq_sweep(q, gate, completed, &mut c, &mut it) } != 0 {
        out.push(it);
    }
    out
}

mod readback {
    //! readback_pc.c collect_parked_locked / free_array's park, before A154 (master 9924bec).
    use super::*;

    const MAX: usize = 32;

    /// The old C, line by line: two parallel arrays compacted in place.
    struct Old {
        parked: Vec<u64>,
        at: Vec<u64>,
    }
    impl Old {
        fn collect(&mut self, completed: u64, released: &mut Vec<u64>) {
            let mut keep = 0;
            for i in 0..self.parked.len() {
                if host_ticket::passed(&mut self.at[i], completed) {
                    released.push(self.parked[i]);
                } else {
                    self.parked[keep] = self.parked[i];
                    self.at[keep] = self.at[i];
                    keep += 1;
                }
            }
            self.parked.truncate(keep);
            self.at.truncate(keep);
        }
        fn free(&mut self, rec: u64, mut at: u64, completed: u64, released: &mut Vec<u64>, kept: &mut Vec<u64>) {
            self.collect(completed, released);
            if host_ticket::passed(&mut at, completed) {
                released.push(rec);
            } else if self.parked.len() < MAX {
                self.parked.push(rec);
                self.at.push(at);
            } else {
                kept.push(rec);
            }
        }
    }

    /// The new C: g_parked a pc_rq, g_parked_count its length.
    struct New {
        q: *mut Rq,
    }
    impl New {
        fn collect(&mut self, completed: u64, released: &mut Vec<u64>) {
            released.extend(sweep(self.q, PC_RQ_TICKET, completed).iter().map(|i| i.v[0]));
        }
        fn free(&mut self, rec: u64, mut at: u64, completed: u64, released: &mut Vec<u64>, kept: &mut Vec<u64>) {
            self.collect(completed, released);
            let count = unsafe { pc_rs_rq_len(self.q) } as usize;
            if host_ticket::passed(&mut at, completed) {
                released.push(rec);
            } else if count < MAX && unsafe { pc_rs_rq_push(self.q, &item(rec, rec + 1, 0), at, 0) } != 0 {
            } else {
                kept.push(rec);
            }
        }
    }

    #[test]
    fn same_arrays_released_as_the_old_park() {
        let (mut r, mut w) = (Rng(0x1357_9BDF), World::new());
        let (mut old, mut new) = (Old { parked: Vec::new(), at: Vec::new() }, New { q: pc_rs_rq_new() });
        let (mut ro, mut rn, mut ko, mut kn) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut rec = 0u64;
        for step in 0..200_000u32 {
            match r.below(6) {
                0 | 1 => {
                    rec += 1;
                    let at = w.stamp();
                    let c = w.completed;
                    w.both(|| old.free(rec, at, c, &mut ro, &mut ko), || new.free(rec, at, c, &mut rn, &mut kn));
                }
                2 => {
                    let c = w.completed;
                    w.both(|| old.collect(c, &mut ro), || new.collect(c, &mut rn));
                }
                _ => w.step(&mut r),
            }
            assert_eq!((&ro, &ko), (&rn, &kn), "step {step}");
        }
        assert!(ro.len() > 30_000 && !ko.is_empty(), "released {}, kept {}", ro.len(), ko.len());
    }
}

mod bvh {
    //! bvh_pc.c pc_bvh_collect_locked / pc_bvh_retire_locked's queue, before A154.
    use super::*;

    #[test]
    fn same_ranges_reused_as_the_old_scan() {
        let (mut r, mut w) = (Rng(0xC0FF_EE11), World::new());
        let mut old: Vec<(u64, u64, u64, u64)> = Vec::new(); // va, size, buf, retire_at
        let q = pc_rs_rq_new();
        let (mut ro, mut rn) = (Vec::new(), Vec::new());
        let mut va = 0x1000u64;
        for step in 0..200_000u32 {
            match r.below(6) {
                0 | 1 => {
                    va += 0x100;
                    let (size, buf, at) = (u64::from(r.below(8) + 1) << 8, u64::from(r.below(5)), w.stamp());
                    old.push((va, size, buf, at));
                    assert_eq!(unsafe { pc_rs_rq_push(q, &item(va, size, buf), at, 0) }, 1);
                }
                2 => {
                    w.both(|| {
                    // The old scan, line by line.
                    let mut keep = 0;
                    for i in 0..old.len() {
                        let mut e = old[i];
                        if !host_ticket::passed(&mut e.3, w.completed) {
                            old[keep] = e;
                            keep += 1;
                            continue;
                        }
                        ro.push((e.0, e.1, e.2));
                    }
                    old.truncate(keep);
                }, || rn.extend(sweep(q, PC_RQ_TICKET, w.completed).iter().map(|i| (i.v[0], i.v[1], i.v[2]))));
                }
                _ => w.step(&mut r),
            }
            assert_eq!(ro, rn, "step {step}");
            assert_eq!(old.len() as u64, unsafe { pc_rs_rq_len(q) });
        }
        assert!(ro.len() > 30_000, "reused {}", ro.len());
    }
}

mod alias {
    //! alias_mem_pc.c collect_locked and its pushes (forget_locked at the head, the pool heap
    //! at the tail), before A154.
    use super::*;

    /// The old C, line by line: the list as a Vec, index 0 the head.
    fn old_collect(list: &mut Vec<(u64, u64)>, done: u64, released: &mut Vec<u64>) {
        let (mut seen, mut seen_as) = (0u64, 0u64);
        let mut i = 0;
        while i < list.len() {
            let b = &mut list[i];
            let was = b.1;
            if seen != 0 && was == seen {
                b.1 = seen_as;
            } else if host_ticket::passed(&mut b.1, u64::MAX) && b.1 != was {
                seen = was;
                seen_as = b.1;
            }
            if b.1 > done {
                i += 1;
                continue;
            }
            released.push(list.remove(i).0);
        }
    }

    #[test]
    fn same_buffers_and_heaps_released_as_the_old_list() {
        let (mut r, mut w) = (Rng(0x0BAD_F00D), World::new());
        let mut old: Vec<(u64, u64)> = Vec::new();
        let q = pc_rs_rq_new();
        let (mut ro, mut rn) = (Vec::new(), Vec::new());
        let mut id = 0u64;
        for step in 0..200_000u32 {
            match r.below(7) {
                0 | 1 => {
                    // forget_locked: one ticket; the heap at the head, then each buffer at the
                    // head; then collect_locked.
                    let at = w.stamp();
                    let (heap, bufs) = (r.below(2) == 0, r.below(4));
                    let mut ids = Vec::new();
                    if heap {
                        id += 1;
                        ids.push(id);
                    }
                    for _ in 0..bufs {
                        id += 1;
                        ids.push(id);
                    }
                    let c = w.completed;
                    w.both(
                        || {
                            for &i in &ids {
                                old.insert(0, (i, at));
                            }
                            old_collect(&mut old, c, &mut ro);
                        },
                        || {
                            for &i in &ids {
                                assert_eq!(unsafe { pc_rs_rq_push(q, &item(i, 0, 0), at, 1) }, 1);
                            }
                            rn.extend(sweep(q, PC_RQ_TICKET_SHARED, c).iter().map(|i| i.v[0]));
                        },
                    );
                }
                2 => {
                    // pool_wants_locked: the old heap at the tail.
                    id += 1;
                    let at = w.stamp();
                    old.push((id, at));
                    assert_eq!(unsafe { pc_rs_rq_push(q, &item(id, 0, 0), at, 0) }, 1);
                }
                3 => {
                    let c = w.completed;
                    w.both(
                        || old_collect(&mut old, c, &mut ro),
                        || rn.extend(sweep(q, PC_RQ_TICKET_SHARED, c).iter().map(|i| i.v[0])),
                    );
                }
                _ => w.step(&mut r),
            }
            assert_eq!(ro, rn, "step {step}");
        }
        assert!(ro.len() > 50_000, "released {}", ro.len());
    }
}

mod textures {
    //! yeet_device tex/'s two FIFOs (pc_tex_retire_locked, pc_tex_take_passed_locked, pc_tex_collect's
    //! second stamp for viewed textures, pc_tex_trim's walk), before A154.
    use super::*;

    fn viewed(t: u64) -> bool {
        t % 3 == 0
    }

    struct Old {
        retire: Vec<(u64, u64)>,
        unview: Vec<(u64, u64)>,
    }
    fn old_take(fifo: &mut Vec<(u64, u64)>, done: u64) -> Vec<u64> {
        let mut list = Vec::new();
        while !fifo.is_empty() && host_ticket::passed(&mut fifo[0].1, done) {
            list.push(fifo.remove(0).0);
        }
        date_rest(fifo.iter_mut().map(|e| &mut e.1));
        list
    }
    impl Old {
        fn collect(&mut self, w: &mut Tickets, done: u64, freed: &mut Vec<u64>) {
            let list = old_take(&mut self.retire, done);
            let unviewed = old_take(&mut self.unview, done);
            let mut later = Vec::new();
            for t in list {
                if viewed(t) { later.push(t) } else { freed.push(t) }
            }
            if !later.is_empty() {
                let at = w.stamp();
                self.unview.extend(later.into_iter().map(|t| (t, at)));
            }
            freed.extend(unviewed);
        }
        fn trim(&mut self, submitted: u64) -> u64 {
            let mut want = 0;
            for e in self.retire.iter_mut() {
                if !(host_ticket::passed(&mut e.1, u64::MAX) && e.1 < submitted) { break }
                want = e.1;
            }
            for e in self.unview.iter_mut() {
                if !(host_ticket::passed(&mut e.1, u64::MAX) && e.1 < submitted) { break }
                if e.1 > want { want = e.1 }
            }
            want
        }
    }

    struct New {
        retire: *mut Rq,
        unview: *mut Rq,
    }
    fn new_take(q: *mut Rq, done: u64) -> Vec<u64> {
        let (mut it, mut list) = (RqItem::default(), Vec::new());
        while unsafe { pc_rs_rq_pop(q, PC_RQ_TICKET, done, &mut it) } != 0 {
            list.push(it.v[0]);
        }
        list
    }
    impl New {
        fn collect(&mut self, w: &mut Tickets, done: u64, freed: &mut Vec<u64>) {
            let list = new_take(self.retire, done);
            let unviewed = new_take(self.unview, done);
            let mut later = Vec::new();
            for t in list {
                if viewed(t) { later.push(t) } else { freed.push(t) }
            }
            if !later.is_empty() {
                let at = w.stamp();
                for t in later {
                    assert_eq!(unsafe { pc_rs_rq_push(self.unview, &item(t, 0, 0), at, 0) }, 1);
                }
            }
            freed.extend(unviewed);
        }
        fn trim(&mut self, submitted: u64) -> u64 {
            let (mut want, mut s, mut i) = (0, 0u64, 0u64);
            while unsafe { pc_rs_rq_gate_at(self.retire, PC_RQ_TICKET, u64::MAX, i, &mut s) } != 0 && s < submitted {
                want = s;
                i += 1;
            }
            i = 0;
            while unsafe { pc_rs_rq_gate_at(self.unview, PC_RQ_TICKET, u64::MAX, i, &mut s) } != 0 && s < submitted {
                if s > want { want = s }
                i += 1;
            }
            want
        }
    }

    /// The ticket counter alone, so each copy's collect can take its own second ticket.
    struct Tickets(u64);
    impl Tickets {
        fn stamp(&mut self) -> u64 {
            self.0 += 1;
            host_ticket::PENDING | self.0
        }
    }

    #[test]
    fn same_textures_freed_and_waited_for_as_the_old_fifos() {
        let (mut r, mut w) = (Rng(0x7E57_7E57), World::new());
        let mut old = Old { retire: Vec::new(), unview: Vec::new() };
        let mut new = New { retire: pc_rs_rq_new(), unview: pc_rs_rq_new() };
        let (mut fo, mut fne) = (Vec::new(), Vec::new());
        let mut t = 0u64;
        for step in 0..200_000u32 {
            match r.below(7) {
                0 | 1 => {
                    t += 1;
                    let at = w.stamp();
                    old.retire.push((t, at));
                    assert_eq!(unsafe { pc_rs_rq_push(new.retire, &item(t, 0, 0), at, 0) }, 1);
                }
                2 => {
                    // Both copies take the same next ticket for the second stamp.
                    let c = w.completed;
                    let (mut to, mut tn) = (Tickets(w.tickets), Tickets(w.tickets));
                    w.both(|| old.collect(&mut to, c, &mut fo), || new.collect(&mut tn, c, &mut fne));
                    assert_eq!(to.0, tn.0);
                    w.tickets = to.0;
                }
                3 => {
                    let submitted = host_ticket::epoch() + 1;
                    let (a, b) = w.both(|| old.trim(submitted), || new.trim(submitted));
                    assert_eq!(a, b, "trim want at step {step}");
                }
                _ => w.step(&mut r),
            }
            assert_eq!(fo, fne, "step {step}");
        }
        assert!(fo.len() > 50_000, "freed {}", fo.len());
    }
}

mod tiles {
    //! tex/tiles.rs g_trims (pc_tex_tiles_trim's stamp and push at the head once,
    //! pc_tex_tiles_collect's scan, pc_tex_tiles_free's unlink), before A154.
    use super::*;

    #[test]
    fn same_trims_unmapped_as_the_old_list() {
        let (mut r, mut w) = (Rng(0x5EED_0001), World::new());
        const N: usize = 48;
        // Old: per texture trim_at and trim_queued; the list, index 0 the head.
        let (mut at, mut queued_o) = ([0u64; N], [false; N]);
        let mut old: Vec<usize> = Vec::new();
        let mut queued_n = [false; N];
        let mut gone = [false; N];
        let q = pc_rs_rq_new();
        let (mut uo, mut un) = (Vec::new(), Vec::new());
        for step in 0..200_000u32 {
            let tt = r.below(N as u32) as usize;
            match r.below(8) {
                0..=2 if !gone[tt] => {
                    let s = w.stamp();
                    at[tt] = s;
                    if !queued_o[tt] {
                        queued_o[tt] = true;
                        old.insert(0, tt);
                    }
                    if !queued_n[tt] {
                        queued_n[tt] = unsafe { pc_rs_rq_push(q, &item(tt as u64, 0, 0), s, 1) } != 0;
                    } else {
                        assert_eq!(unsafe { pc_rs_rq_restamp(q, tt as u64, s) }, 1);
                    }
                }
                3 => {
                    let c = w.completed;
                    w.both(
                        || {
                            let mut i = 0;
                            while i < old.len() {
                                let t = old[i];
                                if host_ticket::passed(&mut at[t], c) {
                                    uo.push(t);
                                    queued_o[t] = false;
                                    old.remove(i);
                                } else {
                                    i += 1;
                                }
                            }
                        },
                        || {
                            for it in sweep(q, PC_RQ_TICKET, c) {
                                un.push(it.v[0] as usize);
                                queued_n[it.v[0] as usize] = false;
                            }
                        },
                    );
                }
                4 if r.below(50) == 0 && !gone[tt] => {
                    // pc_tex_tiles_free: unlinked with no gate (its texture's retire passed).
                    gone[tt] = true;
                    if let Some(i) = old.iter().position(|&x| x == tt) {
                        old.remove(i);
                    }
                    unsafe { pc_rs_rq_remove(q, tt as u64) };
                }
                _ => w.step(&mut r),
            }
            assert_eq!(uo, un, "step {step}");
            assert_eq!(old.len() as u64, unsafe { pc_rs_rq_len(q) }, "step {step}");
        }
        assert!(uo.len() > 5_000, "unmapped {}", uo.len());
    }
}
