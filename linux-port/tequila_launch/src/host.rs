//! What the Linux builds of DXVK's DXGI and vkd3d-proton ask of the program: its one window (yeet_user32's), the monitor, and
//! Windows' `SetEvent`, by which they tell tequila that the card is done.

use std::ffi::c_void;

use ash::vk;

/// `struct dxvk_host` of `include/native/wsi/native_host.h` (`../dxvk-ms-abi.patch`).
#[repr(C)]
struct Host {
    monitor: unsafe extern "C" fn(*mut u32, *mut u32, *mut u32) -> i32,
    is_window: extern "C" fn(usize) -> i32,
    is_minimized: extern "C" fn(usize) -> i32,
    size: unsafe extern "C" fn(usize, *mut u32, *mut u32),
    resize: extern "C" fn(usize, u32, u32),
    surface: unsafe extern "C" fn(usize, vk::PFN_vkGetInstanceProcAddr, vk::Instance, *mut vk::SurfaceKHR) -> vk::Result,
    set_event: extern "C" fn(*mut c_void) -> i32,
}

static HOST: Host = Host { monitor, is_window, is_minimized, size, resize, surface, set_event };

/// # Safety
/// The three are writable.
unsafe extern "C" fn monitor(width: *mut u32, height: *mut u32, refresh: *mut u32) -> i32 {
    let Some(monitor) = yeet_user32::window_monitor() else { return 0 };
    // SAFETY: the caller's promise.
    unsafe {
        width.write(monitor.width);
        height.write(monitor.height);
        refresh.write(monitor.refresh_mhz);
    }
    1
}

extern "C" fn is_window(window: usize) -> i32 {
    yeet_user32::is_window(window).into()
}

extern "C" fn is_minimized(window: usize) -> i32 {
    yeet_user32::is_minimized(window).into()
}

/// # Safety
/// The two are writable.
unsafe extern "C" fn size(window: usize, width: *mut u32, height: *mut u32) {
    let (wide, high) = yeet_user32::client_size(window).unwrap_or_default();
    // SAFETY: the caller's promise.
    unsafe {
        width.write(wide);
        height.write(high);
    }
}

extern "C" fn resize(window: usize, width: u32, height: u32) {
    yeet_user32::resize(window, width, height);
}

/// # Safety
/// A live instance made with the surface extensions, its `vkGetInstanceProcAddr`, and a writable `out`.
unsafe extern "C" fn surface(window: usize, get: vk::PFN_vkGetInstanceProcAddr, instance: vk::Instance, out: *mut vk::SurfaceKHR) -> vk::Result {
    match yeet_user32::surface(window, get, instance) {
        Ok(surface) => {
            // SAFETY: the caller's promise.
            unsafe { out.write(surface) };
            vk::Result::SUCCESS
        }
        Err(why) => why,
    }
}

extern "C" fn set_event(event: *mut c_void) -> i32 {
    yeet_kernel32::SetEvent(event as _)
}

/// Windows' own, for vkd3d-proton.
pub(crate) fn windows_set_event() -> usize {
    yeet_kernel32::SetEvent as *const () as usize
}

pub(crate) fn table() -> *const c_void {
    (&raw const HOST).cast()
}
