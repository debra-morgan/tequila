//! What the audio needs from outside: the APU heap (rust/yeet_gpu/src/ram/apu_heap.rs, linked into
//! the same DLL) and events. The tests have a small heap and a flag.

pub use imp::*;

#[cfg(all(windows, not(test)))]
mod imp {
    use std::ffi::c_void;

    use crate::HRESULT;

    unsafe extern "win64" {
        pub fn apu_pc_alloc(
            out: *mut *mut c_void,
            apu_out: *mut u32,
            size: u32,
            align: u32,
            flags: u32,
        ) -> HRESULT;
        pub safe fn apu_pc_free(ptr: *mut c_void);
    }
    unsafe extern "C" {
        /// Host pointer of `len` bytes at a device address, null unless all are in the heap.
        pub safe fn apu_pc_span(apu: u32, len: usize) -> *mut c_void;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual: i32,
            set: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn SetEvent(event: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// An unnamed auto-reset event of ours, kept as the number its handle is, which any thread may
    /// use.
    pub struct Event(usize);

    impl Event {
        pub fn create() -> Option<Event> {
            // SAFETY: an unnamed event with default security.
            let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            (!handle.is_null()).then(|| Event(handle as usize))
        }

        pub fn handle(&self) -> *mut c_void {
            self.0 as *mut c_void
        }

        pub fn signal(&self) {
            // SAFETY: our event, open until dropped.
            unsafe { SetEvent(self.handle()) };
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: ours, closed once.
            unsafe { CloseHandle(self.handle()) };
        }
    }
}

/// The same heap, and events of yeet_kernel32, which the title waits on.
#[cfg(all(target_os = "linux", not(test)))]
mod imp {
    use std::ffi::c_void;
    use std::ptr::null;

    use yeet_kernel32::{CloseHandle, CreateEventW, SetEvent};
    pub use yeet_gpu::ram::apu_heap::{apu_pc_alloc, apu_pc_free, apu_pc_span};

    pub struct Event(usize);

    impl Event {
        pub fn create() -> Option<Event> {
            // SAFETY: no name.
            let handle = unsafe { CreateEventW(null(), 0, 0, null()) };
            (!handle.is_null()).then(|| Event(handle as usize))
        }

        pub fn handle(&self) -> *mut c_void {
            self.0 as *mut c_void
        }

        pub fn signal(&self) {
            SetEvent(self.handle());
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            CloseHandle(self.handle());
        }
    }
}

#[cfg(test)]
#[path = "tests/stand_in.rs"]
mod imp;
