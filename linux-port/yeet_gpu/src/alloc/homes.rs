//! Which buffer shares which home (src/memory/gbuf_ram_pc.h): a home is the GPU copy of pager RAM
//! at one window offset, shared by every buffer over that memory and gone with the last of them.
//! Host-tested; the lock and the allocations are homes_ffi.rs's.

use std::collections::HashMap;

struct Home<A> {
    alloc: A,
    size: u64,
    buffers: usize,
}

/// `A` names an allocation.
pub struct Homes<A> {
    /// By window offset. A buffer larger than the live homes at its offset gets another one.
    at: HashMap<u64, Vec<Home<A>>>,
    /// Each buffer's window offset and home.
    of: HashMap<i64, (u64, A)>,
}

/// What became of a buffer's older home when the buffer was made again without a release.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Replaced<A> {
    pub again: bool,
    /// The buffer was the older home's last: free it.
    pub free: Option<A>,
}

impl<A> Default for Homes<A> {
    fn default() -> Self {
        Homes { at: HashMap::new(), of: HashMap::new() }
    }
}

impl<A: Copy + Eq> Homes<A> {
    /// `buffer` shares the newest live home at `offset` of at least `size` bytes, if there is one.
    pub fn share(&mut self, buffer: i64, offset: u64, size: u64) -> Option<(A, Replaced<A>)> {
        let home = self.at.get_mut(&offset)?.iter_mut().rev().find(|h| h.size >= size)?;
        // Before the older home goes: it may be this one.
        home.buffers += 1;
        let alloc = home.alloc;
        Some((alloc, self.keep(buffer, offset, alloc)))
    }

    /// `alloc` is a new home at `offset`, `buffer` its first.
    pub fn add(&mut self, buffer: i64, offset: u64, size: u64, alloc: A) -> Replaced<A> {
        self.at.entry(offset).or_default().push(Home { alloc, size, buffers: 1 });
        self.keep(buffer, offset, alloc)
    }

    /// `buffer` is gone. Its home, to free, when it was the last to share it.
    pub fn release(&mut self, buffer: i64) -> Option<A> {
        let (offset, alloc) = self.of.remove(&buffer)?;
        self.leave(offset, alloc)
    }

    fn keep(&mut self, buffer: i64, offset: u64, alloc: A) -> Replaced<A> {
        match self.of.insert(buffer, (offset, alloc)) {
            Some((offset, alloc)) => Replaced { again: true, free: self.leave(offset, alloc) },
            None => Replaced { again: false, free: None },
        }
    }

    fn leave(&mut self, offset: u64, alloc: A) -> Option<A> {
        let here = self.at.get_mut(&offset)?;
        let i = here.iter().position(|h| h.alloc == alloc)?;
        here[i].buffers -= 1;
        if here[i].buffers > 0 {
            return None;
        }
        here.remove(i);
        if here.is_empty() {
            self.at.remove(&offset);
        }
        Some(alloc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: Replaced<char> = Replaced { again: false, free: None };

    #[test]
    fn a_home_goes_with_its_last_buffer() {
        let mut h = Homes::default();
        assert_eq!(h.share(1, 0x100, 64), None);
        assert_eq!(h.add(1, 0x100, 64, 'a'), FIRST);
        assert_eq!(h.share(2, 0x100, 32), Some(('a', FIRST)));
        assert_eq!(h.share(3, 0x200, 32), None);
        assert_eq!(h.release(1), None);
        assert_eq!(h.release(1), None); // twice: nothing
        assert_eq!(h.release(2), Some('a'));
        assert_eq!(h.share(3, 0x100, 32), None);
    }

    #[test]
    fn a_larger_buffer_gets_its_own_home() {
        let mut h = Homes::default();
        h.add(1, 0x100, 64, 'a');
        assert_eq!(h.share(2, 0x100, 65), None);
        h.add(2, 0x100, 128, 'b');
        assert_eq!(h.share(3, 0x100, 64), Some(('b', FIRST))); // the newest that is large enough
        assert_eq!(h.release(1), Some('a'));
        assert_eq!(h.release(2), None);
        assert_eq!(h.release(3), Some('b'));
    }

    #[test]
    fn a_buffer_made_again_leaves_its_older_home() {
        let mut h = Homes::default();
        h.add(1, 0x100, 64, 'a');
        // Over the same memory: the same home, still its only buffer.
        assert_eq!(h.share(1, 0x100, 64), Some(('a', Replaced { again: true, free: None })));
        assert_eq!(h.add(1, 0x200, 64, 'b'), Replaced { again: true, free: Some('a') });
        assert_eq!(h.release(1), Some('b'));
    }
}
