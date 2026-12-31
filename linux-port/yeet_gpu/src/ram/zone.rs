//! [`Zone`]: a first-fit ledger of blocks over a byte range, the bookkeeping of the APU heap
//! (`apu_heap.rs`; was `Zone` and `zone_*` of src/audio/apu_heap_pc.c, same order of blocks and
//! the same first fit, so the same offsets for the same calls).
//!
//! The blocks are sorted by offset and cover the zone with no gap; no block is empty and no two
//! free blocks are neighbours. Every size and offset is u32 (the APU's device addresses are), and
//! every sum is checked: where the C's `(v + a - 1) & ~(a - 1)` wrapped, this refuses.
//!
//! Pure bookkeeping: no memory is touched here. It knows which offsets are live blocks, so a
//! pointer the C side frees is checked ([`Zone::free`] says why it was refused) before anything
//! changes.

use std::collections::TryReserveError;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Block {
    /// From the zone's start.
    pub offset: u32,
    pub size: u32,
    pub used: bool,
}

/// Why [`Zone::alloc`] gave nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AllocError {
    /// No free block holds the size at the alignment.
    Full,
    /// The ledger could not grow (the process heap refused).
    NoLedgerRoom,
    /// `align` is not a power of two.
    BadAlign,
}

/// Why [`Zone::free`] freed nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreeError {
    /// The first byte of a block already free: a double free (or a block never handed out).
    DoubleFree,
    /// Inside a live block, not its first byte.
    InsideLive,
    /// Inside a free block, not its first byte (a pointer into a block already freed).
    InsideFree,
    /// Not in the zone.
    Outside,
}

/// What [`Zone::lookup`] found at an offset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Found {
    pub block: Block,
    /// Of the offset in the block.
    pub into: u32,
}

pub struct Zone {
    /// Of the zone in the region (the offsets the zone hands out are region offsets).
    start: u32,
    size: u32,
    blocks: Vec<Block>,
}

/// `v` rounded up to `a`, a power of two. None where the C's arithmetic wrapped.
#[inline]
pub fn round_up(v: u32, a: u32) -> Option<u32> {
    if !a.is_power_of_two() {
        return None;
    }
    Some(v.checked_add(a - 1)? & !(a - 1))
}

impl Zone {
    /// One free block over `size` bytes from `start` of the region. The C started with room for
    /// 64 blocks; so does this. Err if the process heap refuses.
    pub fn new(start: u32, size: u32) -> Result<Zone, TryReserveError> {
        let mut blocks = Vec::new();
        blocks.try_reserve_exact(64)?;
        // A zone of 0 bytes has no block (the C kept one empty block: unreachable here, the heap
        // refuses the sizes that made one).
        if size != 0 {
            blocks.push(Block {
                offset: 0,
                size,
                used: false,
            });
        }
        Ok(Zone {
            start,
            size,
            blocks,
        })
    }

    #[inline]
    pub fn start(&self) -> u32 {
        self.start
    }

    #[inline]
    pub fn size(&self) -> u32 {
        self.size
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Whether region offset `offset` is in this zone.
    pub fn holds(&self, offset: u32) -> bool {
        offset
            .checked_sub(self.start)
            .is_some_and(|into| into < self.size)
    }

    /// `size` bytes (not 0) at a region offset that is a multiple of `align`: the first free
    /// block that holds them, split as the C split it (the padding before stays a free block of
    /// its own, the rest after is another). Returns the region offset.
    pub fn alloc(&mut self, size: u32, align: u32) -> Result<u32, AllocError> {
        if !align.is_power_of_two() {
            return Err(AllocError::BadAlign);
        }
        if size == 0 {
            return Err(AllocError::Full);
        }
        // Room for the two blocks a split may add, before anything changes: a failure leaves
        // the ledger as it was. (The C grew it on each insert and could fail between the two.)
        self.blocks
            .try_reserve(2)
            .map_err(|_| AllocError::NoLedgerRoom)?;
        for i in 0..self.blocks.len() {
            let b = self.blocks[i];
            if b.used {
                continue;
            }
            let Some(abs) = self.start.checked_add(b.offset) else {
                continue;
            };
            let Some(pad) = round_up(abs, align).map(|a| a - abs) else {
                continue;
            };
            if b.size < pad || b.size - pad < size {
                continue;
            }
            let mut at = i;
            if pad != 0 {
                self.blocks[at].size = pad;
                self.blocks.insert(
                    at + 1,
                    Block {
                        offset: b.offset + pad, // <= b.offset + b.size, inside the zone
                        size: b.size - pad,
                        used: false,
                    },
                );
                at += 1;
            }
            let u = self.blocks[at];
            if u.size > size {
                self.blocks[at].size = size;
                self.blocks.insert(
                    at + 1,
                    Block {
                        offset: u.offset + size,
                        size: u.size - size,
                        used: false,
                    },
                );
            }
            self.blocks[at].used = true;
            return Ok(self.start + u.offset);
        }
        Err(AllocError::Full)
    }

    /// The index of the block holding region offset `offset`.
    fn index_of(&self, offset: u32) -> Option<usize> {
        let into = offset.checked_sub(self.start)?;
        if into >= self.size {
            return None;
        }
        // The first block starting past `into`; the one before it holds `into`.
        let past = self.blocks.partition_point(|b| b.offset <= into);
        past.checked_sub(1)
    }

    /// The block holding region offset `offset`, and how far into it the offset is.
    pub fn lookup(&self, offset: u32) -> Option<Found> {
        let i = self.index_of(offset)?;
        let block = self.blocks[i];
        Some(Found {
            block,
            into: offset - self.start - block.offset,
        })
    }

    /// Frees the live block starting at region offset `offset` and joins it with free
    /// neighbours, as the C did. Anything else frees nothing and says what the offset was.
    pub fn free(&mut self, offset: u32) -> Result<(), FreeError> {
        let i = self.index_of(offset).ok_or(FreeError::Outside)?;
        let b = self.blocks[i];
        if self.start + b.offset != offset {
            return Err(if b.used {
                FreeError::InsideLive
            } else {
                FreeError::InsideFree
            });
        }
        if !b.used {
            return Err(FreeError::DoubleFree);
        }
        self.blocks[i].used = false;
        if i + 1 < self.blocks.len() && !self.blocks[i + 1].used {
            self.blocks[i].size += self.blocks[i + 1].size;
            self.blocks.remove(i + 1);
        }
        if i > 0 && !self.blocks[i - 1].used {
            self.blocks[i - 1].size += self.blocks[i].size;
            self.blocks.remove(i);
        }
        Ok(())
    }

    /// The ledger's invariants (tests): sorted, no gap, the whole zone, no empty block, no two
    /// free neighbours.
    pub fn check(&self) -> Result<(), String> {
        let mut at = 0u64;
        for (i, b) in self.blocks.iter().enumerate() {
            if u64::from(b.offset) != at {
                return Err(format!("block {i} at {:#x}, expected {at:#x}", b.offset));
            }
            if b.size == 0 {
                return Err(format!("block {i} is empty"));
            }
            if i > 0 && !b.used && !self.blocks[i - 1].used {
                return Err(format!("blocks {} and {i} are both free", i - 1));
            }
            at += u64::from(b.size);
        }
        if at != u64::from(self.size) {
            return Err(format!("blocks cover {at:#x} of {:#x}", self.size));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_up_refuses_wrap() {
        assert_eq!(round_up(0, 16), Some(0));
        assert_eq!(round_up(1, 16), Some(16));
        assert_eq!(round_up(0xffff_fff0, 16), Some(0xffff_fff0));
        assert_eq!(round_up(0xffff_fff1, 16), None); // the C made 0
        assert_eq!(round_up(5, 3), None);
        assert_eq!(round_up(5, 0), None);
    }

    #[test]
    fn first_fit_with_padding() {
        let mut z = Zone::new(0x100, 0x1000).unwrap();
        // The region offset 0x100 is already 0x100-aligned: no pad.
        assert_eq!(z.alloc(0x10, 0x100), Ok(0x100));
        // Next free starts at 0x110: padded to 0x200; the pad stays free.
        assert_eq!(z.alloc(0x10, 0x100), Ok(0x200));
        assert_eq!(
            z.blocks()[1],
            Block {
                offset: 0x10,
                size: 0xf0,
                used: false
            }
        );
        z.check().unwrap();
        // A small block fits the pad.
        assert_eq!(z.alloc(0x20, 4), Ok(0x110));
        z.check().unwrap();
        assert_eq!(z.alloc(0x1000, 4), Err(AllocError::Full));
        assert_eq!(z.alloc(1, 3), Err(AllocError::BadAlign));
        assert_eq!(z.alloc(0, 4), Err(AllocError::Full));
    }

    #[test]
    fn free_checks_the_pointer() {
        let mut z = Zone::new(0, 0x1000).unwrap();
        let a = z.alloc(0x100, 16).unwrap();
        let b = z.alloc(0x100, 16).unwrap();
        assert_eq!(z.free(a + 8), Err(FreeError::InsideLive));
        assert_eq!(z.free(0x1000), Err(FreeError::Outside));
        assert_eq!(z.free(a), Ok(()));
        assert_eq!(z.free(a), Err(FreeError::DoubleFree));
        assert_eq!(z.free(a + 8), Err(FreeError::InsideFree));
        assert_eq!(
            z.lookup(b + 1),
            Some(Found {
                block: z.blocks()[1],
                into: 1
            })
        );
        assert_eq!(z.free(b), Ok(()));
        // Everything joined back into one free block.
        assert_eq!(
            z.blocks(),
            &[Block {
                offset: 0,
                size: 0x1000,
                used: false
            }]
        );
        z.check().unwrap();
    }

    #[test]
    fn region_offsets_near_the_top() {
        // A zone ending at 2^32: the last aligned offset rounds up without wrapping.
        let mut z = Zone::new(0xffff_0000, 0xffff).unwrap();
        assert_eq!(z.alloc(0x10, 0x1_0000), Ok(0xffff_0000));
        assert_eq!(z.alloc(0x10, 0x1_0000), Err(AllocError::Full));
        assert_eq!(z.alloc(0x10, 16), Ok(0xffff_0010));
        z.check().unwrap();
    }
}
