//! The process heap: the host's. Sizes are kept, so that a block of another heap is refused and
//! growth can be zeroed.
//!
//! From PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/winmem.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};
use std::ptr::null_mut;
use std::sync::{Mutex, MutexGuard};

use crate::winerror::{ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER};
use crate::sync::{BOOL, FALSE, TRUE};
use crate::{fail, locked};

const HEAP_ZERO_MEMORY: u32 = 0x8;
const HEAP_REALLOC_IN_PLACE_ONLY: u32 = 0x10;
const PROCESS_HEAP: usize = 1;

const PARTS: usize = 1024;
/// Blocks of one 64 KiB region share a part. The host gives threads regions of their own, so a part's lock and
/// table stay with one processor.
const REGION: u32 = 16;

/// A part of the live blocks, by address, with the sizes asked for. On its own cache lines.
#[repr(align(128))]
struct Part(Mutex<HashMap<usize, usize, ByAddress>>);

/// The live blocks, in parts so that threads seldom wait for each other. No two parts are locked at once.
static BLOCKS: [Part; PARTS] = [const { Part(Mutex::new(HashMap::with_hasher(ByAddress))) }; PARTS];

/// A block's address as its hash: always the same, as nobody chooses addresses to make it slow.
#[derive(Clone, Copy, Default)]
struct ByAddress;

impl BuildHasher for ByAddress {
    type Hasher = Mixed;

    fn build_hasher(&self) -> Mixed {
        Mixed(0)
    }
}

struct Mixed(u64);

impl Hasher for Mixed {
    fn write(&mut self, _: &[u8]) {
        unreachable!("addresses only")
    }

    fn write_usize(&mut self, address: usize) {
        self.0 = mixed(address);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Both ends of the hash count: the table takes its place from the low bits and a tag from the top ones.
fn mixed(address: usize) -> u64 {
    let wide = u128::from(address as u64) * 0x9e37_79b9_7f4a_7c15;
    (wide >> 64) as u64 ^ wide as u64
}

fn blocks(block: *mut c_void) -> MutexGuard<'static, HashMap<usize, usize, ByAddress>> {
    locked(&BLOCKS[(mixed(block.addr() >> REGION) >> 32) as usize % PARTS].0)
}

extern "win64" fn GetProcessHeap() -> *mut c_void {
    PROCESS_HEAP as *mut c_void
}

/// Null if there is no memory, without a last error, as on Windows.
extern "win64" fn HeapAlloc(heap: *mut c_void, flags: u32, size: usize) -> *mut c_void {
    if heap as usize != PROCESS_HEAP {
        return fail(ERROR_INVALID_HANDLE, null_mut());
    }
    // SAFETY: plain allocation.
    let block = unsafe {
        if flags & HEAP_ZERO_MEMORY != 0 { libc::calloc(1, size.max(1)) } else { libc::malloc(size.max(1)) }
    };
    if !block.is_null() {
        blocks(block).insert(block as usize, size);
    }
    block
}

extern "win64" fn HeapFree(heap: *mut c_void, _flags: u32, block: *mut c_void) -> BOOL {
    if block.is_null() {
        return TRUE;
    }
    if heap as usize != PROCESS_HEAP || blocks(block).remove(&(block as usize)).is_none() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: `HeapAlloc`'s memory, taken out of the map once.
    unsafe { libc::free(block) };
    TRUE
}

/// The old block stays when this fails.
extern "win64" fn HeapReAlloc(heap: *mut c_void, flags: u32, block: *mut c_void, size: usize) -> *mut c_void {
    if heap as usize != PROCESS_HEAP {
        return fail(ERROR_INVALID_PARAMETER, null_mut());
    }
    // Out of the table before the move: the old address may be given out again at once.
    let Some(old) = blocks(block).remove(&(block as usize)) else {
        return fail(ERROR_INVALID_PARAMETER, null_mut());
    };
    if flags & HEAP_REALLOC_IN_PLACE_ONLY != 0 && size > old {
        blocks(block).insert(block as usize, old);
        return null_mut();
    }
    let next = if flags & HEAP_REALLOC_IN_PLACE_ONLY != 0 {
        block
    } else {
        // SAFETY: a live block of this heap, taken out of the table by this call.
        unsafe { libc::realloc(block, size.max(1)) }
    };
    if next.is_null() {
        blocks(block).insert(block as usize, old);
        return next;
    }
    blocks(next).insert(next as usize, size);
    if flags & HEAP_ZERO_MEMORY != 0 && size > old {
        // SAFETY: `next` holds `size` bytes.
        unsafe { next.cast::<u8>().add(old).write_bytes(0, size - old) };
    }
    next
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name; GetProcessHeap, HeapAlloc, HeapFree, HeapReAlloc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_share_the_heap() {
        std::thread::scope(|scope| {
            for thread in 0..8u8 {
                scope.spawn(move || {
                    let heap = GetProcessHeap();
                    let mut held = [null_mut::<c_void>(); 32];
                    for i in 0..20_000usize {
                        let slot = &mut held[i * 7 % 32];
                        let size = 16 + i % 300;
                        *slot = if slot.is_null() {
                            HeapAlloc(heap, 0, size)
                        } else {
                            // SAFETY: this thread's live block, of 16 bytes at least.
                            assert_eq!(unsafe { slot.cast::<u8>().read() }, thread);
                            if i % 3 == 0 {
                                assert_eq!(HeapFree(heap, 0, *slot), TRUE);
                                *slot = null_mut();
                                continue;
                            }
                            HeapReAlloc(heap, 0, *slot, size)
                        };
                        assert!(!slot.is_null());
                        // SAFETY: as above.
                        unsafe { slot.cast::<u8>().write(thread) };
                    }
                });
            }
        });
    }

    #[test]
    fn a_block_grows_zeroed_and_is_freed_once() {
        let heap = GetProcessHeap();
        let block = HeapAlloc(heap, HEAP_ZERO_MEMORY, 100).cast::<u8>();
        // SAFETY: a live block of 100 bytes.
        unsafe { block.write_bytes(7, 100) };
        let small = HeapReAlloc(heap, 0, block.cast(), 10);
        let grown = HeapReAlloc(heap, HEAP_ZERO_MEMORY, small, 5000).cast::<u8>();
        // SAFETY: a live block of 5000 bytes, all written.
        let bytes = unsafe { std::slice::from_raw_parts(grown, 5000) };
        assert!(bytes[..10].iter().all(|b| *b == 7) && bytes[10..].iter().all(|b| *b == 0));
        assert!(HeapReAlloc(heap, HEAP_REALLOC_IN_PLACE_ONLY, grown.cast(), 6000).is_null());
        assert_eq!((HeapFree(heap, 0, grown.cast()), HeapFree(heap, 0, grown.cast())), (TRUE, FALSE));
        assert_eq!(HeapFree(heap, 0, null_mut()), TRUE);
    }
}
