//! `pc_list_upload_*` (src/memory/upload_ring_pc.h): [`ListPages`] over CPU_WRITE_OFTEN
//! allocations. One lock guards the lists and the retired pages; an allocation is made under it.

use core::ffi::c_void;
use core::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

use super::ffi::{CAlloc, log, pc_gpu_alloc_buffer, pc_gpu_free, pc_rs_gpu_va_label};
use super::list_pages::{ListPages, Memory, Refused};

unsafe extern "C" {
    /// rust/vk_list title_list.rs: the PC view of either view of a list.
    fn pc_list(list: *const c_void) -> *mut c_void;
    /// gpu_alloc_pc.h.
    fn pc_gpu_fence_completed_value() -> u64;
    /// cpu_time_pc.h.
    static pc_ct_state: AtomicU32;
    fn pc_ct_begin_slow() -> u64;
    fn pc_ct_end_slow(site: u32, t0: u64, items: u64);
}

/// gpu_alloc_pc.h `PC_MEM_CPU_WRITE_OFTEN`: CPU writes, GPU reads, rewritten every frame.
const MEM_CPU_WRITE_OFTEN: i32 = 4;
/// gpu_va_track_pc.h `PC_VA_CLASS_UPLOAD_POOL`.
const VA_CLASS_UPLOAD_POOL: i32 = 106;
/// cpu_time_pc.h `PC_CT_UPLOAD`.
const CT_UPLOAD: u32 = 8;

/// upload_ring_pc.h `pc_list_upload`.
#[repr(C)]
pub struct Upload {
    cpu: *mut u8,
    gpu_va: u64,
    resource: *mut c_void,
    offset: u64,
}
const _: () = assert!(size_of::<Upload>() == 32);

static PAGES: LazyLock<Mutex<ListPages>> = LazyLock::new(Mutex::default);

/// cpu_time_pc.h `PC_CT_SCOPE(PC_CT_UPLOAD)`: when it started (0: timing is off).
struct Timed(u64);
impl Timed {
    fn new() -> Timed {
        // SAFETY: cpu_time_pc.c's word (2: off) and its timer.
        Timed(unsafe { if pc_ct_state.load(Ordering::Relaxed) == 2 { 0 } else { pc_ct_begin_slow() } })
    }
}
impl Drop for Timed {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: a time pc_ct_begin_slow gave.
            unsafe { pc_ct_end_slow(CT_UPLOAD, self.0, 0) }
        }
    }
}

fn make(bytes: u64) -> Option<Memory> {
    // SAFETY: the allocator's own functions; `a` is live until it is freed here.
    unsafe {
        let a = pc_gpu_alloc_buffer(MEM_CPU_WRITE_OFTEN, bytes, 65536, 0, 0);
        let memory = CAlloc::mapped(a);
        match memory {
            Some(m) => pc_rs_gpu_va_label(m.gpu_va.get(), VA_CLASS_UPLOAD_POOL),
            None => {
                log(&format!("uring: list upload page of {bytes:#x} failed"));
                pc_gpu_free(a);
            }
        }
        memory
    }
}

/// `size` bytes aligned to `align` for `list`; 0 on failure (`*out` zeroed).
///
/// # Safety
/// `list` is NULL or either view of a list; `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_list_upload_alloc(list: *const c_void, size: u64, align: u64, out: *mut Upload) -> i32 {
    let _timed = Timed::new();
    // SAFETY: the caller's list and out pointer.
    let list = unsafe {
        out.write(Upload { cpu: null_mut(), gpu_va: 0, resource: null_mut(), offset: 0 });
        pc_list(list)
    };
    if list.is_null() {
        return 0;
    }
    let mut pages = PAGES.lock().unwrap_or_else(PoisonError::into_inner);
    let (before, mut done) = (pages.made(), 0);
    // SAFETY: a plain C call.
    let completed = || {
        done = unsafe { pc_gpu_fence_completed_value() };
        done
    };
    let got = pages.alloc(list as usize, size, align, completed, make);
    // Where the pages are, when many are made.
    let stats = (pages.made() != before && pages.made().is_multiple_of(32)).then(|| pages.stats());
    drop(pages);
    if let Some(s) = stats {
        log(&format!(
            "uring: list upload pages made {} (this one for {size}); {} lists hold {} pages ({} MiB); {} retired; \
             fence done {done}",
            s.made,
            s.lists,
            s.held,
            s.held_bytes >> 20,
            s.retired
        ));
    }
    match got {
        Ok((m, at)) => {
            // SAFETY: the caller's out pointer; `at` is inside the page's mapping.
            unsafe {
                out.write(Upload {
                    cpu: m.cpu.as_ptr().add(at as usize),
                    gpu_va: m.gpu_va.get() + at,
                    resource: m.resource as *mut c_void,
                    offset: m.offset + at,
                });
            }
            1
        }
        Err(e) => {
            if e == Refused::TooManyLists {
                log("uring: list upload ring: too many lists recording at once");
            }
            0
        }
    }
}

/// `list` was submitted; the submission completes at `fence_value`.
///
/// # Safety
/// `list` is NULL or either view of a list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_list_upload_submitted(list: *const c_void, fence_value: u64) {
    // SAFETY: the caller's list.
    let list = unsafe { pc_list(list) };
    PAGES.lock().unwrap_or_else(PoisonError::into_inner).submitted(list as usize, fence_value);
}
