//! Blocks for texture upload staging (gpu_alloc_pc.h `PC_GPU_STAGING`): video memory the CPU fills
//! and one copy reads. It was in the upload heap's blocks, which are never given back because the
//! title may leave a view on them (A263). No view names staging, so a block with nothing in it
//! can go: its memory was past the GPU when its last piece came back (the retire FIFO), and the
//! release waits for the lists open then as every buffer's does (yeet_vkmem `span_retire`).
//!
//! The memory is the C's (`pc_gpu_block`, by address); this holds what is free in it. Under
//! gpu_alloc_pc.c's g.lock.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// Frames a block stays with nothing in it, so a scene that streams steadily keeps its blocks.
pub const KEEP_FRAMES: u64 = 120;
/// Empty blocks kept for good, for the next upload.
pub const KEEP_BLOCKS: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Range {
    at: u64,
    end: u64,
}

struct Block {
    memory: usize,
    size: u64,
    /// Sorted, never touching.
    free: Vec<Range>,
    /// The frame it became empty.
    empty_since: u64,
}

impl Block {
    fn empty(&self) -> bool {
        self.free.first() == Some(&Range { at: 0, end: self.size })
    }

    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (i, at, end) = self.free.iter().enumerate().find_map(|(i, r)| {
            let at = r.at.checked_next_multiple_of(align)?;
            let end = at.checked_add(len)?;
            (end <= r.end).then_some((i, at, end))
        })?;
        let r = self.free[i];
        match (r.at < at, end < r.end) {
            (false, false) => {
                self.free.remove(i);
            }
            (true, false) => self.free[i].end = at,
            (false, true) => self.free[i].at = end,
            (true, true) => {
                self.free.try_reserve(1).ok()?;
                self.free[i].end = at;
                self.free.insert(i + 1, Range { at: end, end: r.end });
            }
        }
        Some(at)
    }

    /// False when the range is not one that was taken, or without memory: it stays taken.
    fn give(&mut self, at: u64, len: u64) -> bool {
        let Some(end) = at.checked_add(len).filter(|&e| e <= self.size && len != 0) else { return false };
        let i = self.free.partition_point(|r| r.at < at);
        let before = i.checked_sub(1).map(|b| self.free[b]);
        let after = self.free.get(i).copied();
        if before.is_some_and(|b| b.end > at) || after.is_some_and(|a| a.at < end) {
            return false;
        }
        let (left, right) = (before.is_some_and(|b| b.end == at), after.is_some_and(|a| a.at == end));
        match (left, right) {
            (true, true) => {
                self.free[i - 1].end = self.free[i].end;
                self.free.remove(i);
            }
            (true, false) => self.free[i - 1].end = end,
            (false, true) => self.free[i].at = at,
            (false, false) => {
                if self.free.try_reserve(1).is_err() {
                    return false;
                }
                self.free.insert(i, Range { at, end });
            }
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(C)]
pub struct Stats {
    pub blocks: u64,
    pub empty: u64,
    /// Bytes taken, those that wait for the GPU among them.
    pub taken: u64,
    pub made: u64,
    pub released: u64,
}

#[derive(Default)]
pub struct StagingBlocks {
    /// Oldest first: pieces go to the oldest block with room, so the newest run empty.
    blocks: Vec<Block>,
    made: u64,
    released: u64,
}

impl StagingBlocks {
    pub const fn new() -> StagingBlocks {
        StagingBlocks { blocks: Vec::new(), made: 0, released: 0 }
    }

    /// `len` bytes at a multiple of `align` (a power of two): the block's memory and the offset.
    /// None: no block has room.
    pub fn take(&mut self, len: u64, align: u64) -> Option<(usize, u64)> {
        if len == 0 || !align.is_power_of_two() {
            return None;
        }
        self.blocks.iter_mut().find_map(|b| Some((b.memory, b.take(len, align)?)))
    }

    /// A new block, all of it free at `frame`. False without memory to note it.
    pub fn add(&mut self, memory: usize, size: u64, frame: u64) -> bool {
        let mut free = Vec::new();
        if free.try_reserve(16).is_err() || self.blocks.try_reserve(1).is_err() {
            return false;
        }
        free.push(Range { at: 0, end: size });
        self.blocks.push(Block { memory, size, free, empty_since: frame });
        self.made += 1;
        true
    }

    /// A piece comes back, past the GPU. False: not a piece of ours (nothing changes).
    pub fn give(&mut self, memory: usize, at: u64, len: u64, frame: u64) -> bool {
        let Some(b) = self.blocks.iter_mut().find(|b| b.memory == memory) else { return false };
        let given = b.give(at, len);
        if given && b.empty() {
            b.empty_since = frame;
        }
        given
    }

    /// A block to release: empty for [`KEEP_FRAMES`], the newest first, [`KEEP_BLOCKS`] empty ones
    /// kept. It is no longer in the pool.
    pub fn release_one(&mut self, frame: u64) -> Option<usize> {
        if self.blocks.iter().filter(|b| b.empty()).count() <= KEEP_BLOCKS {
            return None;
        }
        let i = self.blocks.iter().rposition(|b| b.empty() && frame.saturating_sub(b.empty_since) >= KEEP_FRAMES)?;
        self.released += 1;
        Some(self.blocks.remove(i).memory)
    }

    pub fn stats(&self) -> Stats {
        let free: u64 = self.blocks.iter().flat_map(|b| &b.free).map(|r| r.end - r.at).sum();
        Stats {
            blocks: self.blocks.len() as u64,
            empty: self.blocks.iter().filter(|b| b.empty()).count() as u64,
            taken: self.blocks.iter().map(|b| b.size).sum::<u64>() - free,
            made: self.made,
            released: self.released,
        }
    }
}

// ---- the C boundary (gpu_alloc_rs_pc.h): every call under g.lock ---------------------------------

static POOL: Mutex<StagingBlocks> = Mutex::new(StagingBlocks::new());

fn pool() -> MutexGuard<'static, StagingBlocks> {
    POOL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The block (a `pc_gpu_block`, as an address) that gives `len` bytes, their offset in `*at`; 0: none has room.
///
/// # Safety
/// `at` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_staging_take(len: u64, align: u64, at: *mut u64) -> usize {
    // SAFETY: the caller's out pointer.
    let Some(out) = (unsafe { at.as_mut() }) else { return 0 };
    let Some((block, offset)) = pool().take(len, align) else { return 0 };
    *out = offset;
    block
}

/// A new block of `size` bytes. 0: not noted, the C releases it.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_staging_add(block: usize, size: u64, frame: u64) -> i32 {
    i32::from(pool().add(block, size, frame))
}

/// A piece past the GPU comes back. 0: refused, it stays taken.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_staging_give(block: usize, at: u64, len: u64, frame: u64) -> i32 {
    i32::from(pool().give(block, at, len, frame))
}

/// A block the C releases now, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn pc_rs_staging_release_one(frame: u64) -> usize {
    pool().release_one(frame).unwrap_or(0)
}

/// # Safety
/// `out` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_rs_staging_stats(out: *mut Stats) {
    // SAFETY: the caller's out pointer.
    if let Some(out) = unsafe { out.as_mut() } {
        *out = pool().stats();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const SIZE: u64 = 64 * MIB;

    /// Takes a piece, making blocks 1, 2, ... as needed.
    fn take(p: &mut StagingBlocks, len: u64, frame: u64) -> (usize, u64) {
        p.take(len, 512).unwrap_or_else(|| {
            assert!(p.add(p.made as usize + 1, SIZE, frame));
            p.take(len, 512).unwrap()
        })
    }

    #[test]
    fn ranges_join_again_in_any_order() {
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut p = StagingBlocks::new();
            let got: Vec<_> = (0..3).map(|_| take(&mut p, 1000, 0)).collect();
            assert_eq!(got, [(1, 0), (1, 1024), (1, 2048)]); // on 512, a gap after each
            for i in order {
                assert_eq!(p.stats().empty, 0);
                assert!(p.give(1, got[i].1, 1000, 0));
            }
            assert_eq!(p.stats(), Stats { blocks: 1, empty: 1, taken: 0, made: 1, released: 0 });
            assert_eq!(p.take(SIZE, 512), Some((1, 0)));
        }
    }

    #[test]
    fn a_piece_comes_back_once() {
        let mut p = StagingBlocks::new();
        let (b, at) = take(&mut p, 4096, 0);
        take(&mut p, 4096, 0);
        assert!(!p.give(b, SIZE - 256, 4096, 0)); // past the end
        assert!(!p.give(7, at, 4096, 0)); // no such block
        assert!(p.give(b, at, 4096, 0));
        assert!(!p.give(b, at, 4096, 0));
        assert_eq!(p.stats().taken, 4096);
    }

    #[test]
    fn a_burst_gives_its_blocks_back() {
        let mut p = StagingBlocks::new();
        let burst: Vec<_> = (0..80).map(|_| take(&mut p, 16 * MIB, 10)).collect();
        assert_eq!(p.stats().blocks, 20);
        for (b, at) in burst {
            assert!(p.give(b, at, 16 * MIB, 12));
        }
        assert_eq!(p.release_one(12 + KEEP_FRAMES - 1), None);
        // The newest go first; the oldest stays for the next upload.
        let gone: Vec<_> = std::iter::from_fn(|| p.release_one(12 + KEEP_FRAMES)).collect();
        assert_eq!(gone, (2..=20).rev().collect::<Vec<_>>());
        assert_eq!(take(&mut p, MIB, 200), (1, 0));
        assert_eq!(p.stats(), Stats { blocks: 1, empty: 0, taken: MIB, made: 20, released: 19 });
    }

    #[test]
    fn a_block_with_one_piece_in_it_stays() {
        let mut p = StagingBlocks::new();
        for i in 1..=3 {
            assert!(p.add(i, SIZE, 0));
        }
        assert_eq!(p.take(SIZE, 512), Some((1, 0)));
        assert_eq!(p.take(SIZE, 512), Some((2, 0)));
        assert_eq!(p.take(256, 512), Some((3, 0)));
        assert!(p.give(1, 0, SIZE, 0) && p.give(2, 0, SIZE, 0));
        assert_eq!(p.release_one(1000), Some(2));
        assert_eq!(p.release_one(1000), None); // 1 is the spare, 3 is in use
        // Used again since: its time starts over.
        assert!(p.give(3, 0, 256, 990));
        assert_eq!(p.release_one(1000), Some(1));
        assert_eq!(p.release_one(1000), None);
    }

    /// Mixed sizes at a steady rate, each piece back three frames later: the pool settles at what
    /// those frames hold, and no two pieces overlap.
    #[test]
    fn steady_streaming_stays_small() {
        let mut p = StagingBlocks::new();
        let mut x = 0x9E37_79B9u32;
        let mut live: std::collections::VecDeque<(u64, usize, u64, u64)> = Default::default();
        for frame in 0..5000u64 {
            while live.front().is_some_and(|l| l.0 + 3 <= frame) {
                let (_, b, at, len) = live.pop_front().unwrap();
                assert!(p.give(b, at, len, frame));
            }
            for _ in 0..12 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let len = (256u64 << (x % 15)) + 256 * u64::from(x >> 28);
                let (b, at) = take(&mut p, len, frame);
                assert!(at.is_multiple_of(512) && at + len <= SIZE);
                assert!(live.iter().all(|&(_, lb, la, ll)| lb != b || la + ll <= at || at + len <= la));
                live.push_back((frame, b, at, len));
            }
            while p.release_one(frame).is_some() {}
            // At most 48 pieces of up to 4 MiB: 192 MiB.
            assert!(p.stats().blocks <= 4, "{} blocks at frame {frame}", p.stats().blocks);
        }
        assert_eq!(p.stats().taken, live.iter().map(|l| l.3).sum::<u64>());
    }
}
