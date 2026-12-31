//! The APU heap: plain RAM in one reserved region, with 32-bit device addresses (was
//! src/audio/apu_heap_pc.c; the C header src/audio/audio_pc.h is unchanged).
//!
//! Why not an identity mapping: the title stores device addresses in 32-bit context words
//! (1400785d0 writes ApuMapVirtualAddress results to words 5-8; 140078120 reads word 7 back with
//! ApuMapApuAddress(DWORD)), so a 64-bit host pointer does not fit. It never does arithmetic on a
//! device address except adding a byte offset after mapping it back (140078120:
//! ApuMapApuAddress(w7) + ring offset), so any bijection that round-trips works: offset in the
//! region + [`APU_PC_BASE`], O(1) both ways, 0 stays "not in the heap".
//!
//! Sizes: ApuCreateHeap(FUN_1425a8750() << 20, 0x226e00) in 1443ad8b0, 455 MiB cached on
//! Series X (0x1c7 MiB). The region is reserved once and committed per block, so untouched
//! space costs address space only. Two zones: [0] cached, [1] non-cached.
//!
//! What Rust adds over the C, without changing a result the C gave (proof: notes/rust-port.md
//! "RAM allocators"): the region is a [`RamBlock`] (all pointer arithmetic is there), the zones'
//! sums are checked ([`Zone`]), and a free is checked against the ledger and logged when it is a
//! double free or a pointer outside the heap. Two inputs where the C's u32 rounding wrapped are
//! refused instead (`apu_pc_create_heap` with more than 0xffff0000 cached bytes).

use super::block::RamBlock;
use super::zone::{self, AllocError, FreeError, Zone};
use super::{Say, say};
use crate::alloc::CpuPtr;
use core::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock};

/// audio_pc.h APU_PC_BASE: the device address of the region's first byte.
pub const APU_PC_BASE: u32 = 0x10000;
/// audio_pc.h APU_PC_NON_CACHED: ApuAlloc's flag for the non-cached zone.
pub const APU_PC_NON_CACHED: u32 = 2;
const REGION_ALIGN: u32 = 0x10000;

// HRESULTs (winerror.h) and the console's HEAP_ALREADY_ALLOCATED (larp audio.rs:431).
pub const S_OK: i32 = 0;
pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
pub const E_OUTOFMEMORY: i32 = 0x8007_000e_u32 as i32;
pub const E_FAIL: i32 = 0x8000_4005_u32 as i32;
pub const HEAP_ALREADY_ALLOCATED: i32 = 0x8aca_0001_u32 as i32;

/// Why [`ApuHeap::create`] made nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CreateError {
    InvalidArg,
    AlreadyAllocated,
    OutOfMemory,
}

/// Why [`ApuHeap::alloc`] gave nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApuAllocError {
    InvalidArg,
    OutOfMemory,
}

/// A block handed out: its first byte and its device address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ApuBlock {
    pub ptr: CpuPtr,
    pub apu: u32,
}

/// What [`ApuHeap::free`] did with a pointer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Freed {
    Block,
    Null,
    NoHeap,
    /// Not freed: why (the C ignored all of these alike).
    Refused(FreeError),
}

/// The heap: the region, made once and kept for the process (the C never released it either),
/// and the two zones' ledgers under one lock. The mapping functions read only the region, so
/// they take no lock (as the C took none).
pub struct ApuHeap {
    region: OnceLock<RamBlock>,
    zones: Mutex<Option<[Zone; 2]>>,
}

impl Default for ApuHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl ApuHeap {
    pub const fn new() -> ApuHeap {
        ApuHeap {
            region: OnceLock::new(),
            zones: Mutex::new(None),
        }
    }

    /// The region, once made.
    pub fn region(&self) -> Option<&RamBlock> {
        self.region.get()
    }

    /// ApuCreateHeap. The C's order of refusals: 0 cached bytes; a heap already made; sizes
    /// whose region and base pass 2^32; then the system's refusals.
    pub fn create(&self, cached_bytes: u32, non_cached_bytes: u32) -> Result<(), CreateError> {
        if cached_bytes == 0 {
            return Err(CreateError::InvalidArg);
        }
        let mut zones = self.zones.lock().map_err(|_| CreateError::OutOfMemory)?;
        if self.region.get().is_some() {
            return Err(CreateError::AlreadyAllocated);
        }
        // The C rounded in u32: cached_bytes over 0xffff0000 wrapped to 0 and made a heap with
        // an empty cached zone. Refused here: such a heap does not fit 32-bit device addresses.
        let cached = zone::round_up(cached_bytes, REGION_ALIGN).ok_or(CreateError::InvalidArg)?;
        let non_cached = if non_cached_bytes != 0 {
            zone::round_up(non_cached_bytes, REGION_ALIGN).ok_or(CreateError::InvalidArg)?
        } else {
            REGION_ALIGN
        };
        // Device addresses are 32-bit: the region plus APU_PC_BASE has to fit.
        let size = u64::from(cached) + u64::from(non_cached);
        if size + u64::from(APU_PC_BASE) > 0xffff_ffff {
            return Err(CreateError::InvalidArg);
        }
        let block = RamBlock::reserve(size).ok_or(CreateError::OutOfMemory)?;
        // `cached + non_cached` < 2^32 (checked above): the u32 sizes add without wrapping.
        let made = Zone::new(0, cached).and_then(|c| Ok([c, Zone::new(cached, non_cached)?]));
        let Ok(made) = made else {
            return Err(CreateError::OutOfMemory); // `block` is released as it drops
        };
        if self.region.set(block).is_err() {
            return Err(CreateError::AlreadyAllocated); // unreachable: checked under the lock
        }
        *zones = Some(made);
        Ok(())
    }

    /// ApuAlloc: `size` bytes (rounded up to 16) at a device address that is a multiple of
    /// `align` (a power of two from 4 to 64 KiB), zeroed, in the zone `flags` names.
    pub fn alloc(&self, size: u32, align: u32, flags: u32) -> Result<ApuBlock, ApuAllocError> {
        // The same refusals as larp audio.rs:520-530.
        if size == 0 || align < 4 || !align.is_power_of_two() || align > REGION_ALIGN {
            return Err(ApuAllocError::InvalidArg);
        }
        let mut zones = self.zones.lock().map_err(|_| ApuAllocError::OutOfMemory)?;
        let (Some(region), Some(zones)) = (self.region.get(), zones.as_mut()) else {
            return Err(ApuAllocError::OutOfMemory);
        };
        let z = &mut zones[usize::from(flags & APU_PC_NON_CACHED != 0)];
        // The C's round_up wrapped sizes over 0xfffffff0 to 0; no zone holds them.
        let rounded = zone::round_up(size, 16).ok_or(ApuAllocError::OutOfMemory)?;
        let offset = match z.alloc(rounded, align) {
            Ok(o) => o,
            Err(AllocError::NoLedgerRoom) => {
                say(Say::LedgerFull, 0, u64::from(size));
                return Err(ApuAllocError::OutOfMemory);
            }
            Err(_) => return Err(ApuAllocError::OutOfMemory),
        };
        // The zone handed out a block inside the region, so the range is in it.
        let Some(range) = region.range(u64::from(offset), u64::from(rounded)) else {
            let _ = z.free(offset);
            return Err(ApuAllocError::OutOfMemory);
        };
        if !region.commit(range) {
            let _ = z.free(offset);
            say(Say::CommitRefused, u64::from(offset), u64::from(rounded));
            return Err(ApuAllocError::OutOfMemory);
        }
        // Pages committed earlier may hold a freed block's bytes; the console heap is not
        // documented to zero, larp hands out zeroed memory (audio.rs heap_alloc), so do too.
        region.zero(range);
        // offset + base <= 0xffffffff (checked at create); checked again, never wrapped.
        let Some(apu) = offset.checked_add(APU_PC_BASE) else {
            let _ = z.free(offset);
            return Err(ApuAllocError::OutOfMemory);
        };
        Ok(ApuBlock {
            ptr: region.ptr(range),
            apu,
        })
    }

    /// ApuFree: frees the block `p` is the first byte of. Any other pointer frees nothing: one
    /// inside a block is normal (1443ae840 passes every voice's ring and overlap pointer, which
    /// lie inside the one block 1443aec40 took, after ring 0, the block's start, freed it all);
    /// a double free and a pointer outside the heap are logged. Pages stay committed for reuse.
    pub fn free(&self, p: *const u8) -> Freed {
        if p.is_null() {
            return Freed::Null;
        }
        let Some(region) = self.region.get() else {
            return Freed::NoHeap;
        };
        let Some(offset) = region.offset_of(p) else {
            say(Say::FreeOutside, p as usize as u64, 0);
            return Freed::Refused(FreeError::Outside);
        };
        let Ok(mut zones) = self.zones.lock() else {
            return Freed::NoHeap;
        };
        let Some(zones) = zones.as_mut() else {
            return Freed::NoHeap;
        };
        // offset < region length < 2^32 (create).
        let Ok(offset) = u32::try_from(offset) else {
            return Freed::Refused(FreeError::Outside);
        };
        let which = usize::from(offset >= zones[1].start());
        let z = &mut zones[which];
        match z.free(offset) {
            Ok(()) => Freed::Block,
            Err(e) => {
                if e == FreeError::DoubleFree {
                    say(Say::DoubleFree, u64::from(offset), 0);
                }
                Freed::Refused(e)
            }
        }
    }

    /// ApuMapVirtualAddress: the device address of any byte of the region, 0 outside it.
    /// (larp maps only bytes of live blocks, audio.rs heap_map; the title maps only pointers it
    /// got from ApuAlloc, so the difference does not show.)
    pub fn map_virtual(&self, p: *const u8) -> u32 {
        // off < region length, and region + base < 2^32 (create): never 0, never wrapped.
        self.region
            .get()
            .and_then(|r| r.offset_of(p))
            .and_then(|off| u32::try_from(off).ok())
            .and_then(|off| off.checked_add(APU_PC_BASE))
            .unwrap_or(0)
    }

    /// ApuMapApuAddress: the byte at device address `apu`, None outside the region.
    pub fn map_apu(&self, apu: u32) -> Option<CpuPtr> {
        let r = self.region.get()?;
        let off = apu.checked_sub(APU_PC_BASE)?;
        // A one-byte range: the byte must be inside (the C's `apu - base >= size`).
        Some(r.ptr(r.range(u64::from(off), 1)?))
    }

    /// The host pointer of `len` bytes at device address `apu`, None unless all of them are in
    /// the region (`len` 0 at the region's end gives its end, as the C did).
    pub fn span(&self, apu: u32, len: usize) -> Option<CpuPtr> {
        let r = self.region.get()?;
        let off = apu.checked_sub(APU_PC_BASE)?;
        Some(r.ptr(r.range(u64::from(off), u64::try_from(len).ok()?)?))
    }

    /// ApuIsVirtualAddressValid: in the region, and the device address a multiple of `align`
    /// (0: any). The C's test `(apu & (align - 1)) == 0`, for any `align`.
    pub fn is_valid(&self, p: *const u8, align: u32) -> bool {
        let apu = self.map_virtual(p);
        apu != 0 && (align == 0 || apu & align.wrapping_sub(1) == 0)
    }
}

/// The process's heap, behind the C symbols.
static HEAP: ApuHeap = ApuHeap::new();

// ---- the C symbols (audio_pc.h) -----------------------------------------------------------
// HRESULT is LONG and DWORD is unsigned long: 32 bits on Windows (LLP64), so i32 and u32. BOOL
// is int. The title calls all but `apu_pc_span`, so they have its convention: "win64", which is C's
// on Windows. No panic reaches C: each entry point catches one (none is expected: no indexing past a
// checked bound, no unwrap) and returns a failure.

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

#[unsafe(no_mangle)]
pub extern "win64" fn apu_pc_create_heap(cached_bytes: u32, non_cached_bytes: u32) -> i32 {
    guard(E_FAIL, || {
        match HEAP.create(cached_bytes, non_cached_bytes) {
            Ok(()) => S_OK,
            Err(CreateError::InvalidArg) => E_INVALIDARG,
            Err(CreateError::AlreadyAllocated) => HEAP_ALREADY_ALLOCATED,
            Err(CreateError::OutOfMemory) => E_OUTOFMEMORY,
        }
    })
}

/// # Safety
/// `out` is NULL or writable; `apu_out` is NULL or writable. Written only on S_OK, as the C did.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn apu_pc_alloc(
    out: *mut *mut c_void,
    apu_out: *mut u32,
    size: u32,
    align: u32,
    flags: u32,
) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    guard(E_FAIL, || match HEAP.alloc(size, align, flags) {
        Ok(b) => {
            // SAFETY: the caller's contract: `out` (not NULL) and `apu_out` (if not NULL) are
            // writable.
            unsafe {
                out.write(b.ptr.as_ptr().cast());
                if !apu_out.is_null() {
                    apu_out.write(b.apu);
                }
            }
            S_OK
        }
        Err(ApuAllocError::InvalidArg) => E_INVALIDARG,
        Err(ApuAllocError::OutOfMemory) => E_OUTOFMEMORY,
    })
}

/// Any pointer: it is only compared with the region, never read.
#[unsafe(no_mangle)]
pub extern "win64" fn apu_pc_free(ptr: *mut c_void) {
    guard((), || {
        HEAP.free(ptr.cast_const().cast());
    })
}

#[unsafe(no_mangle)]
pub extern "win64" fn apu_pc_map_virtual(ptr: *const c_void) -> u32 {
    guard(0, || HEAP.map_virtual(ptr.cast()))
}

#[unsafe(no_mangle)]
pub extern "win64" fn apu_pc_map_apu(apu: u32) -> *mut c_void {
    guard(core::ptr::null_mut(), || {
        HEAP.map_apu(apu)
            .map_or(core::ptr::null_mut(), |p| p.as_ptr().cast())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn apu_pc_span(apu: u32, len: usize) -> *mut c_void {
    guard(core::ptr::null_mut(), || {
        HEAP.span(apu, len)
            .map_or(core::ptr::null_mut(), |p| p.as_ptr().cast())
    })
}

#[unsafe(no_mangle)]
pub extern "win64" fn apu_pc_is_valid(ptr: *const c_void, align: u32) -> i32 {
    guard(0, || i32::from(HEAP.is_valid(ptr.cast(), align)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(h: &ApuHeap, b: ApuBlock) -> u64 {
        b.ptr.addr() - h.region().unwrap().base().addr()
    }

    #[test]
    fn create_refusals_in_the_c_order() {
        let h = ApuHeap::new();
        assert_eq!(h.create(0, 0), Err(CreateError::InvalidArg));
        assert_eq!(h.alloc(16, 4, 0), Err(ApuAllocError::OutOfMemory));
        assert_eq!(h.free(0x1000 as *const u8), Freed::NoHeap);
        assert_eq!(h.create(0xffff_0001, 0), Err(CreateError::InvalidArg)); // C wrapped to 0
        assert_eq!(
            h.create(0xffff_0000, 0x1_0000),
            Err(CreateError::InvalidArg)
        );
        assert_eq!(h.create(0x10_0000, 0x1000), Ok(()));
        assert_eq!(
            h.create(0x10_0000, 0x1000),
            Err(CreateError::AlreadyAllocated)
        );
        assert_eq!(h.create(0, 0x1000), Err(CreateError::InvalidArg));
        assert_eq!(h.region().unwrap().len(), 0x11_0000);
    }

    #[test]
    fn blocks_zeroed_aligned_and_checked() {
        let h = ApuHeap::new();
        h.create(0x10_0000, 0).unwrap();
        let a = h.alloc(100, 0x800, 1).unwrap();
        assert_eq!(off(&h, a), 0);
        assert_eq!(a.apu, APU_PC_BASE);
        let b = h.alloc(1, 0x800, 1).unwrap();
        assert_eq!(off(&h, b), 0x800);
        let n = h.alloc(1, 4, APU_PC_NON_CACHED).unwrap();
        assert_eq!(off(&h, n), 0x10_0000);
        // Write, free, take again: zeroed.
        unsafe { a.ptr.as_ptr().write_bytes(0xab, 100) };
        assert_eq!(h.free(a.ptr.as_ptr()), Freed::Block);
        assert_eq!(
            h.free(a.ptr.as_ptr()),
            Freed::Refused(FreeError::DoubleFree)
        );
        assert_eq!(
            h.free(b.ptr.as_ptr().wrapping_add(4)),
            Freed::Refused(FreeError::InsideLive)
        );
        let local = 0u8;
        assert_eq!(h.free(&local), Freed::Refused(FreeError::Outside));
        let c = h.alloc(100, 4, 0).unwrap();
        assert_eq!(c.ptr, a.ptr);
        assert!((0..112).all(|i| unsafe { *c.ptr.as_ptr().add(i) } == 0));
        // Mapping both ways.
        assert_eq!(h.map_virtual(b.ptr.as_ptr()), b.apu);
        assert_eq!(h.map_apu(b.apu), Some(b.ptr));
        assert_eq!(h.map_apu(APU_PC_BASE - 1), None);
        assert_eq!(h.map_apu(APU_PC_BASE + 0x11_0000), None);
        assert!(h.span(APU_PC_BASE + 0x11_0000, 0).is_some());
        assert!(h.span(APU_PC_BASE + 0x11_0000, 1).is_none());
        assert!(h.is_valid(b.ptr.as_ptr(), 0x800));
        assert!(!h.is_valid(b.ptr.as_ptr().wrapping_add(4), 0x800));
        assert!(!h.is_valid(&local, 0));
        assert_eq!(h.alloc(0xffff_fff1, 4, 0), Err(ApuAllocError::OutOfMemory));
        assert_eq!(h.alloc(16, 0x2_0000, 0), Err(ApuAllocError::InvalidArg));
        assert_eq!(h.alloc(16, 2, 0), Err(ApuAllocError::InvalidArg));
        assert_eq!(h.alloc(16, 12, 0), Err(ApuAllocError::InvalidArg));
    }
}
