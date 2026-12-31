//! [`RamBlock`]: one reservation of CPU address space, released when it is dropped. The only
//! module of `ram` that turns offsets into pointers: every pointer it hands out is `base +
//! offset` for an offset it checked against the reservation, and every `unsafe` of `ram` is here.
//!
//! On Windows the reservation is `VirtualAlloc(MEM_RESERVE, PAGE_READWRITE)` and pages are
//! committed on demand (`MEM_COMMIT`), as the C allocators did. On Linux
//! (the unit tests, and the title without Wine) it is one mapping, and a commit does nothing.
//!
//! A [`RamRange`] is a byte range proven inside one block: it can only be made by
//! [`RamBlock::range`], and it borrows the block, so it cannot outlive it:
//!
//! ```compile_fail,E0597
//! use yeet_gpu::ram::block::RamBlock;
//! let range = {
//!     let block = RamBlock::reserve(0x10000).unwrap();
//!     block.range(0, 16).unwrap()
//! }; // the block is released here, so the range may not be used after it
//! let _ = range.len();
//! ```
//!
//! A slice of a block's bytes borrows the block exclusively, so no other slice (or a release)
//! can overlap it:
//!
//! ```compile_fail,E0499
//! use yeet_gpu::ram::block::RamBlock;
//! let mut block = RamBlock::reserve(0x10000).unwrap();
//! let r = block.range(0, 16).unwrap().span();
//! let a = block.bytes_mut(r).unwrap();
//! let b = block.bytes_mut(r).unwrap(); // a second mutable borrow while `a` lives
//! a[0] = b[0];
//! ```

use crate::alloc::CpuPtr;
use core::marker::PhantomData;

/// The reservation granularity of Windows (and the alignment on Linux).
pub const RESERVE_ALIGN: u64 = 0x10000;

/// One reservation of CPU address space, released on drop.
pub struct RamBlock {
    base: CpuPtr,
    len: u64,
}

// SAFETY: the block is an address range; the bytes are written by whoever was handed a range,
// under that owner's synchronisation, as in the C. RamBlock itself holds no thread-bound state.
unsafe impl Send for RamBlock {}
unsafe impl Sync for RamBlock {}

/// `len` bytes from `offset` of one [`RamBlock`]: `offset + len <= block.len()`, checked when it
/// was made. Borrows the block, so it cannot outlive it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RamRange<'b> {
    span: RamSpan,
    _block: PhantomData<&'b RamBlock>,
}

/// A [`RamRange`] without its borrow, to keep across a `&mut` use of the block. Every method of
/// the block that takes one checks it against the block again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RamSpan {
    offset: u64,
    len: u64,
}

impl RamSpan {
    #[inline]
    pub fn offset(self) -> u64 {
        self.offset
    }
    #[inline]
    pub fn len(self) -> u64 {
        self.len
    }
    #[inline]
    pub fn is_empty(self) -> bool {
        self.len == 0
    }
}

impl RamRange<'_> {
    #[inline]
    pub fn offset(self) -> u64 {
        self.span.offset
    }
    #[inline]
    pub fn len(self) -> u64 {
        self.span.len
    }
    #[inline]
    pub fn is_empty(self) -> bool {
        self.span.len == 0
    }
    #[inline]
    pub fn span(self) -> RamSpan {
        self.span
    }
}

impl RamBlock {
    /// Reserves `len` bytes (rounded up to [`RESERVE_ALIGN`] by the system). None if `len` is 0,
    /// does not fit the address space, or the system refuses.
    pub fn reserve(len: u64) -> Option<RamBlock> {
        if len == 0 {
            return None;
        }
        let size = usize::try_from(len).ok()?;
        let base = CpuPtr::new(sys::reserve(size)?)?;
        Some(RamBlock { base, len })
    }

    #[inline]
    pub fn base(&self) -> CpuPtr {
        self.base
    }

    /// The bytes asked for at [`RamBlock::reserve`].
    #[inline]
    pub fn len(&self) -> u64 {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        false // reserve refuses 0
    }

    /// `len` bytes from `offset`, None unless all of them are in the block. `len` 0 is allowed up
    /// to the end (`offset == self.len()`), as a C span check `offset > size` allows it.
    pub fn range(&self, offset: u64, len: u64) -> Option<RamRange<'_>> {
        let end = offset.checked_add(len)?;
        if end > self.len {
            return None;
        }
        Some(RamRange {
            span: RamSpan { offset, len },
            _block: PhantomData,
        })
    }

    /// The offset of `p` in the block, None unless `p` is one of its bytes.
    pub fn offset_of(&self, p: *const u8) -> Option<u64> {
        let at = (p as usize as u64).checked_sub(self.base.addr())?;
        if at < self.len { Some(at) } else { None }
    }

    /// The pointer to the first byte of `r`.
    pub fn ptr(&self, r: RamRange<'_>) -> CpuPtr {
        self.ptr_at(r.span)
    }

    fn ptr_at(&self, s: RamSpan) -> CpuPtr {
        // `s.offset <= self.len`, checked when the range was made; `as usize` cannot truncate:
        // the whole block's length fitted a usize at reserve.
        let off = s.offset as usize;
        // SAFETY: base + off is in the reservation or one past its end, so `add` stays in one
        // allocation; base is non-null, so the result is too.
        let p = unsafe { self.base.as_ptr().add(off) };
        match CpuPtr::new(p) {
            Some(c) => c,
            None => self.base, // unreachable: base + off is not null
        }
    }

    /// Commits the pages under `r` (Windows `MEM_COMMIT`, `PAGE_READWRITE`): their bytes may be
    /// read and written afterwards. Committing a committed page keeps its bytes. FALSE if the
    /// system refuses.
    pub fn commit(&self, r: RamRange<'_>) -> bool {
        if r.span
            .offset
            .checked_add(r.span.len)
            .is_none_or(|e| e > self.len)
        {
            return false; // a range of another block
        }
        sys::commit(self.ptr_at(r.span).as_ptr(), r.span.len as usize)
    }

    /// Writes zeros over `r`, which must be committed. Through the raw pointer: no reference to
    /// bytes other owners may be using is ever made.
    pub fn zero(&self, r: RamRange<'_>) {
        if r.span
            .offset
            .checked_add(r.span.len)
            .is_none_or(|e| e > self.len)
        {
            return;
        }
        // SAFETY: the range is inside the reservation (checked above) and committed (the
        // caller's contract, as for the C's memset); write_bytes makes no reference.
        unsafe { core::ptr::write_bytes(self.ptr_at(r.span).as_ptr(), 0, r.span.len as usize) }
    }

    /// The bytes under `s`, which must be committed, for as long as the block is borrowed
    /// exclusively. None unless `s` is inside the block.
    pub fn bytes_mut(&mut self, s: RamSpan) -> Option<&mut [u8]> {
        let end = s.offset.checked_add(s.len)?;
        if end > self.len {
            return None;
        }
        // SAFETY: inside the reservation (checked), committed (the caller's contract), and
        // `&mut self` keeps every other slice of this block from existing meanwhile.
        Some(unsafe { core::slice::from_raw_parts_mut(self.ptr_at(s).as_ptr(), s.len as usize) })
    }
}

impl Drop for RamBlock {
    fn drop(&mut self) {
        sys::release(self.base.as_ptr(), self.len as usize);
    }
}

#[cfg(windows)]
mod sys {
    use core::ffi::c_void;

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;

    unsafe extern "system" {
        fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32;
    }

    pub fn reserve(len: usize) -> Option<*mut u8> {
        // SAFETY: a fresh reservation at an address the system picks.
        let p = unsafe { VirtualAlloc(core::ptr::null_mut(), len, MEM_RESERVE, PAGE_READWRITE) };
        if p.is_null() { None } else { Some(p.cast()) }
    }

    pub fn commit(p: *mut u8, len: usize) -> bool {
        // SAFETY: `p..p + len` lies in a reservation of ours (RamBlock checked the range).
        !unsafe { VirtualAlloc(p.cast(), len, MEM_COMMIT, PAGE_READWRITE) }.is_null()
    }

    pub fn release(base: *mut u8, _len: usize) {
        // SAFETY: `base` is what VirtualAlloc(MEM_RESERVE) returned, released once (Drop).
        unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
    }
}

/// Address space whose pages the kernel gives when they are first written.
#[cfg(target_os = "linux")]
mod sys {
    use super::RESERVE_ALIGN;
    use core::ffi::c_void;

    const PROT_READ_WRITE: i32 = 1 | 2;
    const MAP_PRIVATE: i32 = 2;
    const MAP_ANONYMOUS: i32 = 0x20;
    const MAP_NORESERVE: i32 = 0x4000;
    const ALIGN: usize = RESERVE_ALIGN as usize;
    const PAGE: usize = 4096;

    // sys/mman.h as x86-64 Linux has it.
    unsafe extern "C" {
        fn mmap(at: *mut c_void, len: usize, prot: i32, flags: i32, file: i32, offset: i64) -> *mut c_void;
        fn munmap(at: *mut c_void, len: usize) -> i32;
    }

    fn pages(len: usize) -> usize {
        len.next_multiple_of(PAGE)
    }

    pub fn reserve(len: usize) -> Option<*mut u8> {
        // Room to begin at a multiple of ALIGN; what lies around the block is given back.
        let room = len.checked_add(ALIGN + PAGE)? & !(PAGE - 1);
        let flags = MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE;
        // SAFETY: a fresh mapping at an address the kernel picks.
        let start = unsafe { mmap(core::ptr::null_mut(), room, PROT_READ_WRITE, flags, -1, 0) };
        if start.addr() == usize::MAX {
            return None;
        }
        let before = start.addr().next_multiple_of(ALIGN) - start.addr();
        let base = start.cast::<u8>().wrapping_add(before);
        let after = room - before - pages(len);
        // SAFETY: parts of the mapping above, outside the block.
        unsafe {
            if before != 0 {
                munmap(start, before);
            }
            if after != 0 {
                munmap(base.add(pages(len)).cast(), after);
            }
        }
        Some(base)
    }

    pub fn commit(_p: *mut u8, _len: usize) -> bool {
        true
    }

    pub fn release(base: *mut u8, len: usize) {
        // SAFETY: the block `reserve` made, released once (Drop).
        unsafe { munmap(base.cast(), pages(len)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_stay_inside() {
        let b = RamBlock::reserve(0x2_0000).unwrap();
        assert!(b.range(0, 0x2_0000).is_some());
        assert!(b.range(0x2_0000, 0).is_some()); // one past the end, empty
        assert!(b.range(0x2_0000, 1).is_none());
        assert!(b.range(1, u64::MAX).is_none());
        assert!(b.range(u64::MAX, 1).is_none());
        assert!(RamBlock::reserve(0).is_none());
        assert!(RamBlock::reserve(u64::MAX).is_none());
    }

    #[test]
    fn offsets_and_pointers_round_trip() {
        let b = RamBlock::reserve(0x1_0000).unwrap();
        let r = b.range(0x100, 0x10).unwrap();
        let p = b.ptr(r);
        assert_eq!(p.addr() - b.base().addr(), 0x100);
        assert_eq!(b.offset_of(p.as_ptr()), Some(0x100));
        assert_eq!(b.offset_of(b.base().as_ptr().wrapping_add(0x1_0000)), None);
        assert_eq!(b.offset_of(b.base().as_ptr().wrapping_sub(1)), None);
        assert_eq!(b.offset_of(core::ptr::null()), None);
    }

    #[test]
    fn commit_zero_and_slice() {
        let mut b = RamBlock::reserve(0x1_0000).unwrap();
        let s = b.range(0x10, 0x20).unwrap().span();
        assert!(b.commit(b.range(0x10, 0x20).unwrap()));
        b.bytes_mut(s).unwrap().fill(0xab);
        assert!(b.bytes_mut(s).unwrap().iter().all(|&x| x == 0xab));
        b.zero(b.range(0x10, 0x20).unwrap());
        assert!(b.bytes_mut(s).unwrap().iter().all(|&x| x == 0));
        // A span of a larger block is refused by a smaller one.
        let big = RamBlock::reserve(0x2_0000).unwrap();
        let far = big.range(0x1_8000, 0x10).unwrap();
        assert!(!b.commit(far));
        assert!(b.bytes_mut(far.span()).is_none());
    }
}
