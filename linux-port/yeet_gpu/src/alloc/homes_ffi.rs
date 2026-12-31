//! `pc_gbuf_ram_*` (src/memory/gbuf_ram_pc.h): [`Homes`] over CPU_WRITE_ONCE allocations. The lock
//! is held for the lookups only, never while an allocation is made, filled or freed.

use core::ffi::c_void;
use core::ptr::{addr_of, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use super::ffi::{CAlloc, log, pc_gpu_alloc_buffer, pc_gpu_free};
use super::homes::{Homes, Replaced};

unsafe extern "C" {
    /// gpu_alloc_pc.h.
    fn pc_gpu_alloc_upload(a: *mut CAlloc, offset: u64, src: *const c_void, size: u64) -> i32;
}

/// gpu_alloc_pc.h `PC_MEM_CPU_WRITE_ONCE`: a vertex copy is written once per fill and read for
/// long by the GPU.
const MEM_CPU_WRITE_ONCE: i32 = 3;
/// gpu_alloc_pc.h `PC_GPU_OWN_RESOURCE`.
const OWN_RESOURCE: u32 = 1;
/// D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS: always, so that a UAV buffer over the same memory
/// can share the home whatever the first buffer's bind.
const ALLOW_UNORDERED_ACCESS: i32 = 4;

/// Allocations by address.
static HOMES: LazyLock<Mutex<Homes<usize>>> = LazyLock::new(Mutex::default);

fn homes() -> MutexGuard<'static, Homes<usize>> {
    HOMES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn say(what: &str, buffer: i64, size: u64) {
    static SAID: AtomicU32 = AtomicU32::new(0);
    let n = SAID.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if n <= 16 || n.is_multiple_of(4096) {
        log(&format!("gbuf: buffer {buffer:#x} over CPU-only pager memory ({size} bytes): {what} ({n} so far)"));
    }
}

/// IUnknown's AddRef (slot 1) or Release (slot 2).
///
/// # Safety
/// `object` is a live COM object.
unsafe fn count(object: *mut c_void, slot: usize) {
    type Count = unsafe extern "system" fn(*mut c_void) -> u32;
    // SAFETY: a COM object's first word is its table, which begins with IUnknown's three methods.
    unsafe { (*(*object.cast::<*const Count>()).add(slot))(object) };
}

/// Whether a buffer sharing `a` gets `a`'s resource as its own (+0x20), with the title's
/// reference on it: it starts at the same offset, so it may when the home is no range of a block.
///
/// # Safety
/// `a` is a live allocation.
unsafe fn share_own(a: *mut CAlloc, opts: u32, buffer: i64, size: u64) -> bool {
    if opts & OWN_RESOURCE == 0 {
        return false;
    }
    // SAFETY: field reads of a live allocation, and its live resource.
    unsafe {
        let resource = addr_of!((*a).resource).read();
        if addr_of!((*a).block).read().is_null() && !resource.is_null() {
            count(resource, 1);
            return true;
        }
    }
    say("shares a home with no resource of its own: +0x20 stays 0", buffer, size);
    false
}

/// A home holding the bytes the RAM has now.
///
/// # Safety
/// `bytes` is `size` readable bytes.
unsafe fn make(buffer: i64, bytes: *const c_void, size: u64, opts: u32) -> Option<*mut CAlloc> {
    // SAFETY: the allocator's own functions, and the caller's bytes.
    unsafe {
        let a = pc_gpu_alloc_buffer(MEM_CPU_WRITE_ONCE, size, 0x10, ALLOW_UNORDERED_ACCESS, opts);
        if a.is_null() {
            say("no DEFAULT allocation could be made; the GPU reads zeros", buffer, size);
            return None;
        }
        if pc_gpu_alloc_upload(a, 0, bytes, size) < 0 {
            pc_gpu_free(a);
            say("the first upload failed; the GPU reads zeros", buffer, size);
            return None;
        }
        Some(a)
    }
}

/// A buffer's home, whether it got the home's resource as its own, and what the buffer had before.
type Kept = (*mut CAlloc, bool, Replaced<usize>);

/// `buffer` shares the live home at `offset`, if there is one. Under the lock.
fn share(homes: &mut Homes<usize>, buffer: i64, offset: u64, size: u64, opts: u32) -> Option<Kept> {
    let (a, replaced) = homes.share(buffer, offset, size)?;
    let a = a as *mut CAlloc;
    // SAFETY: a home's allocation is live while a buffer shares it, and this one does.
    let own = unsafe { share_own(a, opts, buffer, size) };
    Some((a, own, replaced))
}

/// # Safety
/// `bytes` is `size` readable bytes.
unsafe fn keep(buffer: i64, offset: u64, bytes: *const c_void, size: u64, opts: u32) -> Option<Kept> {
    // Another buffer over the same memory: the same home, as the console's buffers were one memory.
    let shared = share(&mut homes(), buffer, offset, size, opts);
    if shared.is_some() {
        return shared;
    }
    // SAFETY: the caller's bytes.
    let fresh = unsafe { make(buffer, bytes, size, opts) }?;
    let mut all = homes();
    // Another thread may have made a home for this memory meanwhile. Its bytes may already have
    // GPU writes: share that one, and this one goes.
    let Some(kept) = share(&mut all, buffer, offset, size, opts) else {
        // pc_gpu_alloc_buffer took the title's reference.
        return Some((fresh, opts & OWN_RESOURCE != 0, all.add(buffer, offset, size, fresh as usize)));
    };
    drop(all);
    // SAFETY: `fresh` is live and no buffer's; the title's reference goes back first.
    unsafe {
        let resource = addr_of!((*fresh).resource).read();
        if opts & OWN_RESOURCE != 0 && !resource.is_null() {
            count(resource, 2);
        }
        pc_gpu_free(fresh);
    }
    Some(kept)
}

/// # Safety
/// `bytes` is NULL or `size` readable bytes; `own` is NULL or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_gbuf_ram_make(
    buffer: i64,
    window_offset: u64,
    bytes: *const c_void,
    size: u64,
    opts: u32,
    own: *mut i32,
) -> *mut CAlloc {
    let kept = if buffer == 0 || bytes.is_null() || size == 0 {
        None
    } else {
        // SAFETY: the caller's bytes.
        unsafe { keep(buffer, window_offset, bytes, size, opts) }
    };
    // SAFETY: the caller's out pointer, or NULL.
    if let Some(own) = unsafe { own.as_mut() } {
        *own = i32::from(kept.is_some_and(|k| k.1));
    }
    let Some((a, _, replaced)) = kept else { return null_mut() };
    if replaced.again {
        say("made again without a release: it leaves its older home", buffer, size);
    }
    free(replaced.free);
    a
}

/// The title frees without waiting for the GPU: the memory is reused only once the main queue is
/// past every submission that may name it (pc_gpu_free).
fn free(home: Option<usize>) {
    if let Some(a) = home {
        // SAFETY: a live allocation no buffer shares any more.
        unsafe { pc_gpu_free(a as *mut CAlloc) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn pc_gbuf_ram_release(buffer: i64) {
    let last = homes().release(buffer);
    free(last);
}
