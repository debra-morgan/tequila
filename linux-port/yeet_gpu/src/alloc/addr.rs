//! Address types: what a u64 is, said by its type.
//!
//! In C every address is a `uint64_t`, so handing the GPU a title CPU address compiles (r206 and
//! r210: the GPU read 0x5_8d249000, a pager window A address, as a GPU VA). Here the three kinds
//! are different types, and an API that gives an address to the GPU takes only [`GpuVa`]:
//!
//! - [`GpuVa`]: a real D3D12 GPU virtual address. It has no public constructor from a number:
//!   the ledger makes one by looking the number up ([`super::Ledger::lookup`],
//!   [`super::Ledger::translate`]), and the allocator wrapper makes one from what
//!   `ID3D12Resource::GetGPUVirtualAddress` reported.
//! - [`TitleVa`]: an address the title keeps for its GPU data. It may be a GPU VA, or lie in a
//!   CPU-only window (pager window A) that must never reach the GPU. Anyone may make one; only
//!   the ledger turns it into a [`GpuVa`].
//! - [`CpuPtr`]: a CPU pointer (a mapping, RAM).
//!
//! Offset and size math is checked u64 ([`GpuRange::at`], [`round_up`], [`span_bytes`]): no `as
//! u32` truncation and no wrap; an overflow is `None`.
//!
//! ```compile_fail
//! // A number is not a GPU VA: there is no From<u64>, and the constructor is private.
//! let va: yeet_gpu::alloc::GpuVa = 0x5_8d24_9000u64.into();
//! ```
//!
//! ```compile_fail
//! # use yeet_gpu::alloc::{GpuVa, TitleVa};
//! fn bind(_va: GpuVa) {}
//! // A title address cannot be bound to the GPU without the ledger's translation.
//! bind(TitleVa::new(0x5_8d24_9000));
//! ```

use core::fmt;
use core::ptr::NonNull;

/// A D3D12 GPU virtual address. Made only inside the allocator module, from an address it knows
/// is GPU memory.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct GpuVa(u64);

impl GpuVa {
    /// The number D3D12 takes (a root view, a view description, a copy).
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Only the allocator module: `va` is known to be GPU memory (the ledger found it, or a
    /// resource reported it). Nonzero: D3D12 has no GPU VA 0.
    #[inline]
    pub(in crate::alloc) const fn known(va: u64) -> Option<GpuVa> {
        if va == 0 { None } else { Some(GpuVa(va)) }
    }
}

impl fmt::Debug for GpuVa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GpuVa({:#x})", self.0)
    }
}

/// An address the title keeps for GPU data: a GPU VA, or an address in one of its CPU windows.
/// Turned into a [`GpuVa`] only by the ledger.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct TitleVa(u64);

impl TitleVa {
    #[inline]
    pub const fn new(address: u64) -> TitleVa {
        TitleVa(address)
    }
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for TitleVa {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TitleVa({:#x})", self.0)
    }
}

/// A CPU pointer to bytes (a mapping or RAM). Never a GPU address. This module never
/// dereferences it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct CpuPtr(NonNull<u8>);

impl CpuPtr {
    #[inline]
    pub fn new(p: *mut u8) -> Option<CpuPtr> {
        NonNull::new(p).map(CpuPtr)
    }
    #[inline]
    pub fn as_ptr(self) -> *mut u8 {
        self.0.as_ptr()
    }
    /// The address, for logs and range checks.
    #[inline]
    pub fn addr(self) -> u64 {
        self.0.as_ptr() as usize as u64
    }
}

impl fmt::Debug for CpuPtr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CpuPtr({:#x})", self.addr())
    }
}

// SAFETY: a CpuPtr is an address that this crate never dereferences; whoever writes through it
// owns the synchronisation, as in the C.
unsafe impl Send for CpuPtr {}
unsafe impl Sync for CpuPtr {}

/// `len` bytes of GPU VA from `base`, `len` > 0 and `base + len` within 2^64.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct GpuRange {
    base: GpuVa,
    len: u64,
}

impl GpuRange {
    /// Only the allocator module. None if empty or past the end of the address space.
    pub(in crate::alloc) fn new(base: GpuVa, len: u64) -> Option<GpuRange> {
        if len == 0 || base.0.checked_add(len).is_none() {
            return None;
        }
        Some(GpuRange { base, len })
    }
    #[inline]
    pub fn base(self) -> GpuVa {
        self.base
    }
    #[inline]
    #[allow(clippy::len_without_is_empty)] // never empty
    pub fn len(self) -> u64 {
        self.len
    }
    /// The first byte past the range (it cannot overflow: checked at construction).
    #[inline]
    pub fn end(self) -> u64 {
        self.base.0 + self.len
    }
    #[inline]
    pub fn contains(self, va: u64) -> bool {
        va >= self.base.0 && va - self.base.0 < self.len
    }
    /// The GPU VA `offset` bytes in, None past the range.
    #[inline]
    pub fn at(self, offset: u64) -> Option<GpuVa> {
        if offset < self.len {
            Some(GpuVa(self.base.0 + offset))
        } else {
            None
        }
    }
    /// `len` bytes from `offset`, None unless all of them are inside.
    pub fn sub(self, offset: u64, len: u64) -> Option<GpuRange> {
        let end = offset.checked_add(len)?;
        if len == 0 || end > self.len {
            return None;
        }
        Some(GpuRange {
            base: GpuVa(self.base.0 + offset),
            len,
        })
    }
    pub fn overlaps(self, other: GpuRange) -> bool {
        self.base.0 < other.end() && other.base.0 < self.end()
    }
}

impl fmt::Debug for GpuRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GpuRange({:#x}..{:#x})", self.base.0, self.end())
    }
}

/// `x` rounded up to `align` (a power of two). None if `align` is not one or the result passes
/// 2^64 (the C's `(x + a - 1) & ~(a - 1)` wraps to a small number there).
#[inline]
pub const fn round_up(x: u64, align: u64) -> Option<u64> {
    if !align.is_power_of_two() {
        return None;
    }
    match x.checked_add(align - 1) {
        Some(v) => Some(v & !(align - 1)),
        None => None,
    }
}

/// The bytes of `count` units of `unit` bytes (pages, granules, elements), in u64; None on
/// overflow. The count is u64, so a u32 page index is widened before the multiply, not after
/// (the 32-bit page-to-address overflow).
#[inline]
pub const fn span_bytes(count: u64, unit: u64) -> Option<u64> {
    count.checked_mul(unit)
}

/// `base + count * unit` (a page's address), None on overflow.
#[inline]
pub const fn offset_of_unit(base: u64, count: u64, unit: u64) -> Option<u64> {
    match count.checked_mul(unit) {
        Some(off) => base.checked_add(off),
        None => None,
    }
}

/// A u64 size as usize (memcpy lengths), None if it does not fit.
#[inline]
pub fn to_usize(n: u64) -> Option<usize> {
    usize::try_from(n).ok()
}

/// A u64 as u32 (a D3D12 field 32 bits wide), None if it does not fit, where `as u32` would keep
/// the low bits.
#[inline]
pub fn to_u32(n: u64) -> Option<u32> {
    u32::try_from(n).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn va(x: u64) -> GpuVa {
        GpuVa::known(x).unwrap()
    }

    #[test]
    fn gpu_va_zero_is_not_an_address() {
        assert!(GpuVa::known(0).is_none());
        assert_eq!(va(0x1000).get(), 0x1000);
    }

    #[test]
    fn range_bounds() {
        let r = GpuRange::new(va(0x1_0000), 0x100).unwrap();
        assert_eq!(r.end(), 0x1_0100);
        assert!(r.contains(0x1_0000));
        assert!(r.contains(0x1_00ff));
        assert!(!r.contains(0x1_0100));
        assert!(!r.contains(0xffff));
        assert_eq!(r.at(0xff), Some(va(0x1_00ff)));
        assert_eq!(r.at(0x100), None);
        assert_eq!(r.at(u64::MAX), None);
        let s = r.sub(0x80, 0x80).unwrap();
        assert_eq!((s.base().get(), s.len()), (0x1_0080, 0x80));
        assert!(r.sub(0x80, 0x81).is_none());
        assert!(r.sub(1, u64::MAX).is_none());
        assert!(r.sub(0, 0).is_none());
    }

    #[test]
    fn range_refuses_wrap_and_empty() {
        assert!(GpuRange::new(va(u64::MAX - 0xff), 0x100).is_none());
        assert!(GpuRange::new(va(u64::MAX - 0xff), 0xff).is_some());
        assert!(GpuRange::new(va(0x1000), 0).is_none());
    }

    #[test]
    fn overlap() {
        let a = GpuRange::new(va(0x1000), 0x100).unwrap();
        let b = GpuRange::new(va(0x1100), 0x100).unwrap();
        let c = GpuRange::new(va(0x10ff), 0x2).unwrap();
        assert!(!a.overlaps(b) && !b.overlaps(a));
        assert!(a.overlaps(c) && c.overlaps(b));
        assert!(a.overlaps(a));
    }

    #[test]
    fn checked_math() {
        assert_eq!(round_up(0, 256), Some(0));
        assert_eq!(round_up(1, 256), Some(256));
        assert_eq!(round_up(256, 256), Some(256));
        assert_eq!(round_up(u64::MAX - 254, 256), None); // the C wraps this to 0
        assert_eq!(round_up(u64::MAX - 255, 256), Some(u64::MAX - 255));
        assert_eq!(round_up(5, 3), None);
        assert_eq!(round_up(5, 0), None);
        // A u32 page index times 64 KiB: past 4 GiB, which `(uint32_t)page << 16` loses.
        let page: u32 = 0x1_0000;
        assert_eq!(span_bytes(page.into(), 0x1_0000), Some(0x1_0000_0000));
        assert_eq!(span_bytes(u64::MAX, 2), None);
        assert_eq!(
            offset_of_unit(0x5_0000_0000, 3, 0x1_0000),
            Some(0x5_0003_0000)
        );
        assert_eq!(offset_of_unit(u64::MAX, 1, 1), None);
        assert_eq!(to_u32(0x1_0000_0000), None);
        assert_eq!(to_u32(0xffff_ffff), Some(0xffff_ffff));
    }

    #[test]
    fn cpu_ptr() {
        assert!(CpuPtr::new(core::ptr::null_mut()).is_none());
        let mut b = [0u8; 4];
        let p = CpuPtr::new(b.as_mut_ptr()).unwrap();
        assert_eq!(p.as_ptr(), b.as_mut_ptr());
    }
}
