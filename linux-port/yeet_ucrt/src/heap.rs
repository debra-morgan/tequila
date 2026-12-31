//! The heap: the host's own, for every caller. A block of one DLL is freed by another.

use std::ffi::{c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use crate::error::{refuse, set_host_errno};

static NEW_HANDLER: AtomicUsize = AtomicUsize::new(0);
static NEW_MODE: AtomicI32 = AtomicI32::new(0);

extern "win64" fn _set_new_handler(handler: usize) -> usize {
    NEW_HANDLER.swap(handler, Ordering::AcqRel)
}

/// 1 makes `malloc` call the new handler too, not only `operator new`.
extern "win64" fn _set_new_mode(mode: c_int) -> c_int {
    NEW_MODE.swap(mode, Ordering::Relaxed)
}

/// Whether the new handler says to try again.
extern "win64" fn _callnewh(size: usize) -> c_int {
    match NEW_HANDLER.load(Ordering::Acquire) {
        0 => 0,
        handler => {
            // SAFETY: what the title gave `_set_new_handler`: `int (*)(size_t)`.
            let handler: unsafe extern "win64" fn(usize) -> c_int = unsafe { std::mem::transmute(handler) };
            // SAFETY: as above.
            c_int::from(unsafe { handler(size) } != 0)
        }
    }
}

/// `allocate` until it succeeds or the new handler gives up.
fn allocated(size: usize, mut allocate: impl FnMut() -> *mut c_void) -> *mut c_void {
    loop {
        let block = allocate();
        if !block.is_null() {
            return block;
        }
        if NEW_MODE.load(Ordering::Relaxed) == 0 || _callnewh(size) == 0 {
            set_host_errno(libc::ENOMEM);
            return null_mut();
        }
    }
}

pub(crate) extern "win64" fn malloc(size: usize) -> *mut c_void {
    // SAFETY: plain allocation.
    allocated(size, || unsafe { libc::malloc(size.max(1)) })
}

extern "win64" fn calloc(count: usize, size: usize) -> *mut c_void {
    // SAFETY: plain allocation; the host refuses a product that overflows.
    allocated(count.saturating_mul(size), || unsafe { libc::calloc(count.max(1), size.max(1)) })
}

/// # Safety
/// `block` is null or a live block of this heap.
unsafe extern "win64" fn realloc(block: *mut c_void, size: usize) -> *mut c_void {
    if block.is_null() {
        return malloc(size);
    }
    if size == 0 {
        // SAFETY: the caller's promise.
        unsafe { free(block) };
        return null_mut();
    }
    // SAFETY: the caller's promise; a failure leaves the block as it was.
    allocated(size, || unsafe { libc::realloc(block, size) })
}

/// # Safety
/// As [`realloc`].
pub(crate) unsafe extern "win64" fn free(block: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { libc::free(block) }
}

extern "win64" fn _aligned_malloc(size: usize, alignment: usize) -> *mut c_void {
    if !alignment.is_power_of_two() {
        return refuse(libc::EINVAL, null_mut());
    }
    let mut block = null_mut();
    // SAFETY: a local for the address, and an alignment the host accepts.
    match unsafe { libc::posix_memalign(&mut block, alignment.max(size_of::<usize>()), size.max(1)) } {
        0 => block,
        code => {
            set_host_errno(code);
            null_mut()
        }
    }
}

/// # Safety
/// `block` is null or from [`_aligned_malloc`], freed once.
unsafe extern "win64" fn _aligned_free(block: *mut c_void) {
    // SAFETY: the caller's promise; the host has one kind of block.
    unsafe { libc::free(block) }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        _aligned_malloc, _aligned_free, malloc, calloc, realloc, free, _callnewh, _set_new_handler, _set_new_mode;
        "_malloc_base" => malloc,
        "_calloc_base" => calloc,
        "_realloc_base" => realloc,
        "_free_base" => free,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_heap_asks_the_new_handler_only_in_new_mode() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn once_more(_size: usize) -> c_int {
            c_int::from(ASKED.fetch_add(1, Ordering::Relaxed) == 0)
        }
        const TOO_MUCH: usize = 1 << 62;
        assert_eq!(_set_new_handler(once_more as *const () as usize), 0);
        assert!(malloc(TOO_MUCH).is_null());
        assert_eq!(ASKED.load(Ordering::Relaxed), 0);
        assert_eq!(crate::errno(), 12);
        _set_new_mode(1);
        assert!(malloc(TOO_MUCH).is_null());
        assert_eq!(ASKED.load(Ordering::Relaxed), 2, "asked again after it said to retry");
        assert!(calloc(TOO_MUCH, 16).is_null(), "the product overflows");
        _set_new_mode(0);
        _set_new_handler(0);
    }

    #[test]
    fn a_block_is_aligned_as_asked() {
        for alignment in [1, 16, 64 << 10] {
            let block = _aligned_malloc(100, alignment);
            assert!(!block.is_null() && block.addr().is_multiple_of(alignment));
            // SAFETY: freed once.
            unsafe { _aligned_free(block) };
        }
    }

    #[test]
    fn realloc_to_nothing_frees() {
        // SAFETY: blocks of this heap.
        unsafe {
            let block = realloc(null_mut(), 8);
            assert!(!block.is_null());
            assert!(realloc(block, 0).is_null());
        }
    }
}
