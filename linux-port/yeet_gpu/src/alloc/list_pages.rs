//! Per-list upload memory: which page a list writes into, and when a page may be written again
//! (src/memory/upload_ring_pc.h, kind 2). Host-tested; the memory and the lock are
//! list_pages_ffi.rs's.
//!
//! A recording list fills pages front to back. Its submission retires them at the submission's
//! fence value, and a page is handed out again only through the [`RetireQueue`], once that value
//! has completed.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::addr::{CpuPtr, GpuVa, round_up};
use super::retire::{Completed, FenceGate, RetireQueue, RetireStamp, Retired};

pub const PAGE: u64 = 4 << 20;
/// Lists recording at once.
pub const MAX_LISTS: usize = 256;
pub const MIN_ALIGN: u64 = 16;
pub const MAX_ALIGN: u64 = 65536;

/// A mapped GPU buffer of `size` bytes at `offset` of `resource`. Never freed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Memory {
    pub cpu: CpuPtr,
    pub gpu_va: GpuVa,
    /// The stand-in ID3D12Resource, as an address (never dereferenced here).
    pub resource: usize,
    pub offset: u64,
    pub size: u64,
}

struct Page {
    memory: Memory,
    used: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// A size of 0, or an alignment that is no power of two or above [`MAX_ALIGN`].
    BadRequest,
    TooManyLists,
    NoMemory,
}

/// For the log line of every 32nd page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stats {
    pub made: u32,
    pub lists: usize,
    pub held: usize,
    pub held_bytes: u64,
    pub retired: usize,
}

/// Lists are keyed by address: mixed, not SipHashed (one lookup per upload).
#[derive(Default)]
pub struct AddressHasher(u64);
impl Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_usize(usize::from(b));
        }
    }
    fn write_usize(&mut self, a: usize) {
        let x = (self.0 ^ a as u64).wrapping_mul(0xff51_afd7_ed55_8ccd);
        self.0 = x ^ (x >> 33);
    }
}

#[derive(Default)]
pub struct ListPages {
    /// Each recording list's pages; the last is the one being filled.
    lists: HashMap<usize, Vec<Page>, BuildHasherDefault<AddressHasher>>,
    retired: RetireQueue<Memory>,
    made: u32,
}

impl ListPages {
    /// `size` bytes at a multiple of `align` (raised to [`MIN_ALIGN`]) for `list`: the memory and
    /// the offset in it. When the list's page has no room, the newest retired page that
    /// `completed` frees and that is large enough, else one from `make(bytes)`.
    pub fn alloc(
        &mut self,
        list: usize,
        size: u64,
        align: u64,
        completed: impl FnOnce() -> u64,
        make: impl FnOnce(u64) -> Option<Memory>,
    ) -> Result<(Memory, u64), Refused> {
        let align = align.max(MIN_ALIGN);
        if size == 0 || !align.is_power_of_two() || align > MAX_ALIGN {
            return Err(Refused::BadRequest);
        }
        if self.lists.len() == MAX_LISTS && !self.lists.contains_key(&list) {
            return Err(Refused::TooManyLists);
        }
        let pages = self.lists.entry(list).or_default();
        if let Some(p) = pages.last_mut()
            && let Some(at) = round_up(p.used, align)
            && let Some(end) = at.checked_add(size)
            && end <= p.memory.size
        {
            p.used = end;
            return Ok((p.memory, at));
        }
        let back = self.retired.take_newest(&mut FenceGate, Completed::reading(completed()), |m| m.size >= size);
        let memory = match back {
            Some(m) => m.into_inner(),
            None => {
                let bytes = if size > PAGE { round_up(size, 65536) } else { Some(PAGE) };
                let m = bytes.and_then(make).ok_or(Refused::NoMemory)?;
                self.made = self.made.wrapping_add(1);
                m
            }
        };
        pages.push(Page { memory, used: size });
        Ok((memory, 0))
    }

    /// `list` was submitted: its pages wait for `fence`, the oldest of them taken again first. A
    /// page that cannot be queued (out of memory) is never written again.
    pub fn submitted(&mut self, list: usize, fence: u64) {
        let stamp = RetireStamp::from_raw(fence.max(1));
        for p in self.lists.remove(&list).into_iter().flatten().rev() {
            let _ = self.retired.try_retire(Retired::new(p.memory, stamp));
        }
    }

    pub fn made(&self) -> u32 {
        self.made
    }

    pub fn stats(&self) -> Stats {
        let held = || self.lists.values().flatten();
        Stats {
            made: self.made,
            lists: self.lists.len(),
            held: held().count(),
            held_bytes: held().map(|p| p.memory.size).sum(),
            retired: self.retired.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Page `n`: every field says which page it is.
    fn memory(n: u64, size: u64) -> Memory {
        let mut byte = 0u8;
        Memory {
            cpu: CpuPtr::new(&mut byte).unwrap(),
            gpu_va: GpuVa::known(n * 0x1_0000_0000).unwrap(),
            resource: n as usize,
            offset: 0,
            size,
        }
    }

    /// Allocates with pages numbered from 1: the page and the offset.
    fn take(p: &mut ListPages, list: usize, size: u64, completed: u64) -> (usize, u64) {
        let n = u64::from(p.made()) + 1;
        let (m, at) = p.alloc(list, size, 16, || completed, |bytes| Some(memory(n, bytes))).unwrap();
        (m.resource, at)
    }

    #[test]
    fn a_list_fills_its_page_then_takes_another() {
        let mut p = ListPages::default();
        assert_eq!(take(&mut p, 1, 100, 0), (1, 0));
        assert_eq!(take(&mut p, 1, 100, 0), (1, 112)); // aligned to 16
        assert_eq!(take(&mut p, 1, PAGE - 224, 0), (1, 224)); // exactly to the end
        assert_eq!(take(&mut p, 1, 16, 0), (2, 0));
        assert_eq!(take(&mut p, 2, 16, 0), (3, 0)); // lists do not share a page
        assert_eq!(p.stats(), Stats { made: 3, lists: 2, held: 3, held_bytes: 3 * PAGE, retired: 0 });
    }

    #[test]
    fn a_page_waits_for_its_submission() {
        let mut p = ListPages::default();
        assert_eq!(take(&mut p, 1, 16, 0), (1, 0));
        // Not submitted: not reused, whatever completed.
        assert_eq!(take(&mut p, 2, 16, u64::MAX), (2, 0));
        p.submitted(1, 5);
        assert_eq!(take(&mut p, 3, 16, 4), (3, 0));
        assert_eq!(take(&mut p, 4, 16, 5), (1, 0));
    }

    #[test]
    fn a_submission_with_no_value_still_waits_for_the_first() {
        let mut p = ListPages::default();
        take(&mut p, 1, 16, 0);
        p.submitted(1, 0);
        assert_eq!(take(&mut p, 2, 16, 0), (2, 0));
        assert_eq!(take(&mut p, 3, 16, 1), (1, 0));
    }

    #[test]
    fn a_large_request_gets_a_page_that_fits() {
        let mut p = ListPages::default();
        take(&mut p, 1, 16, 0);
        p.submitted(1, 1);
        // Page 1 is free but too small; the new one is whole 64 KiB units.
        assert_eq!(take(&mut p, 2, PAGE + 1, 1), (2, 0));
        assert_eq!(p.stats().held_bytes, PAGE + 65536);
    }

    #[test]
    fn refusals_change_nothing() {
        let mut p = ListPages::default();
        let mut ask = |size, align| p.alloc(1, size, align, || 0, |_| None);
        assert_eq!(ask(0, 16), Err(Refused::BadRequest));
        assert_eq!(ask(16, 48), Err(Refused::BadRequest));
        assert_eq!(ask(16, 2 * MAX_ALIGN), Err(Refused::BadRequest));
        assert_eq!(ask(16, 16), Err(Refused::NoMemory));
        assert_eq!(ask(u64::MAX, 16), Err(Refused::NoMemory));
        assert_eq!(p.made(), 0);
        assert_eq!(take(&mut p, 1, 16, 0), (1, 0));
    }

    #[test]
    fn at_most_256_lists_record_at_once() {
        let mut p = ListPages::default();
        for l in 0..MAX_LISTS {
            take(&mut p, l + 1, 16, 0);
        }
        assert_eq!(p.alloc(9999, 16, 16, || 0, |_| None), Err(Refused::TooManyLists));
        assert_eq!(take(&mut p, 1, 16, 0), (1, 16));
        p.submitted(1, 1);
        assert_eq!(take(&mut p, 9999, 16, 0).1, 0);
    }

    /// The C's list of retired pages, before A154: pushed and searched from the head.
    #[test]
    fn same_pages_as_the_c_list() {
        let mut x = 0xABCD_1234_u32;
        let mut below = |n: u64| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            u64::from(x) % n
        };
        let mut p = ListPages::default();
        let mut old: Vec<(usize, u64, u64)> = Vec::new(); // page, size, fence; 0 the head
        let mut lists: Vec<Vec<(usize, u64)>> = vec![Vec::new(); 4]; // newest first
        let (mut epoch, mut completed, mut reused) = (1, 0, 0);
        for step in 0..100_000 {
            let l = below(4) as usize;
            match below(6) {
                0 | 1 => {
                    // More than half a page: every allocation takes a page of its own.
                    let need = if below(20) == 0 { PAGE + below(4) * 65536 + 1 } else { PAGE / 2 + 1 };
                    if lists[l].first().is_some_and(|&(_, size)| size >= PAGE / 2 + 16 + need) {
                        continue;
                    }
                    let made = p.made() as usize;
                    let want = match old.iter().position(|&(_, size, at)| at <= completed && size >= need) {
                        Some(i) => {
                            reused += 1;
                            let (page, size, _) = old.remove(i);
                            (page, size)
                        }
                        None => (made + 1, if need > PAGE { need.next_multiple_of(65536) } else { PAGE }),
                    };
                    assert_eq!(take(&mut p, l + 1, need, completed), (want.0, 0), "step {step}");
                    lists[l].insert(0, want);
                }
                2 => {
                    for (page, size) in lists[l].drain(..) {
                        old.insert(0, (page, size, epoch));
                    }
                    p.submitted(l + 1, epoch);
                }
                3 => epoch += 1,
                _ => completed += below(epoch - completed + 1),
            }
        }
        assert!(reused > 10_000, "{reused}");
    }
}
