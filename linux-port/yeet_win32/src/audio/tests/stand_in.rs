//! The tests' APU heap, a region whose blocks are never used again, and an event that is a flag.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;

use crate::HRESULT;

const BASE: usize = 0x1_0000;
const SIZE: usize = 32 << 20;

/// Bytes given out.
static USED: AtomicUsize = AtomicUsize::new(0);
/// Blocks given out and not freed.
static LIVE: AtomicUsize = AtomicUsize::new(0);

fn region() -> *mut u8 {
    static REGION: OnceLock<usize> = OnceLock::new();
    let words = || Box::leak(vec![0u128; SIZE / 16 + 128].into_boxed_slice()).as_ptr() as usize;
    REGION.get_or_init(|| words().next_multiple_of(2048)).to_owned() as *mut u8
}

/// # Safety
/// The outputs are writable.
pub unsafe fn apu_pc_alloc(
    out: *mut *mut c_void,
    apu_out: *mut u32,
    size: u32,
    align: u32,
    _flags: u32,
) -> HRESULT {
    let (size, align) = (size as usize, (align as usize).max(16));
    let take = |used: usize| Some(used.next_multiple_of(align) + size).filter(|&end| end <= SIZE);
    let Ok(used) = USED.try_update(Ordering::Relaxed, Ordering::Relaxed, take) else {
        return super::super::E_OUTOFMEMORY;
    };
    let at = used.next_multiple_of(align);
    LIVE.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the caller's outputs; `at` is inside the region.
    unsafe {
        out.write(region().add(at).cast());
        apu_out.write((BASE + at) as u32);
    }
    0
}

pub fn apu_pc_free(ptr: *mut c_void) {
    assert!((ptr as usize).wrapping_sub(region() as usize) < SIZE);
    LIVE.fetch_sub(1, Ordering::Relaxed);
}

pub fn apu_pc_span(apu: u32, len: usize) -> *mut c_void {
    let inside = (apu as usize).checked_sub(BASE).filter(|at| at + len <= SIZE);
    inside.map_or(std::ptr::null_mut(), |at| region().wrapping_add(at).cast())
}

pub fn live_blocks() -> usize {
    LIVE.load(Ordering::Relaxed)
}

pub struct Event(Box<AtomicBool>);

impl Event {
    pub fn create() -> Option<Event> {
        Some(Event(Box::new(AtomicBool::new(false))))
    }

    pub fn handle(&self) -> *mut c_void {
        std::ptr::from_ref(&*self.0).cast_mut().cast()
    }

    pub fn signal(&self) {
        self.0.store(true, Ordering::Release);
    }
}
