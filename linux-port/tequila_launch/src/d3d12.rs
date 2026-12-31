//! Direct3D 12 and DXGI: vkd3d-proton's and DXVK's Linux libraries, whose functions and objects have the Windows calling convention
//! (`../vkd3d-ms-abi.patch`, `../dxvk-ms-abi.patch`), so tequila's code calls them directly.

use std::ffi::{CStr, CString, OsString, c_void};
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::OnceLock;

const DIRECT3D: &str = "libvkd3d-proton-d3d12.so";
const CORE: &str = "libvkd3d-proton-d3d12core.so";
const DXGI: &str = "libdxvk_dxgi.so";

/// `TEQUILA_VKD3D`: the folder with the three libraries; else `vkd3d` beside this program.
fn folder() -> Option<PathBuf> {
    let named = std::env::var_os("TEQUILA_VKD3D").filter(|f: &OsString| !f.is_empty()).map(PathBuf::from);
    named.or_else(|| Some(std::env::current_exe().ok()?.parent()?.join("vkd3d")))
}

/// The library's handle, 0 when it can't be loaded.
fn library(file: &str) -> usize {
    let Some(path) = folder().map(|f| f.join(file)) else { return 0 };
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else { return 0 };
    // SAFETY: a NUL-terminated path; the library stays loaded.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        // SAFETY: after a failed `dlopen` on this thread, a NUL-terminated text or null.
        let why = unsafe { libc::dlerror() };
        // SAFETY: as above, checked for null.
        let why = if why.is_null() { "no reason given".into() } else { unsafe { CStr::from_ptr(why) }.to_string_lossy() };
        eprintln!("launch: {file}: {why}");
    }
    handle as usize
}

fn found(library: usize, function: &str) -> Option<usize> {
    let name = CString::new(function).ok()?;
    // SAFETY: a loaded library's handle and a NUL-terminated name.
    let at = (library != 0).then(|| unsafe { libc::dlsym(library as *mut c_void, name.as_ptr()) } as usize)?;
    (at != 0).then_some(at)
}

/// Calls `library`'s own function `name`, which takes one pointer.
fn give(library: usize, name: &str, pointer: usize) -> bool {
    let Some(at) = found(library, name) else {
        eprintln!("launch: {name} is missing: the library is not the one of linux-port's patch");
        return false;
    };
    // SAFETY: the patches' functions of these names take one pointer, by the platform's convention.
    let take: extern "C" fn(usize) = unsafe { std::mem::transmute(at) };
    take(pointer);
    true
}

/// vkd3d-proton, told how the events it is given are set.
fn direct3d() -> usize {
    // (The first library loads the second by its name, and gets this very one.)
    if !give(library(CORE), "vkd3d_use_set_event", crate::host::windows_set_event()) {
        return 0;
    }
    library(DIRECT3D)
}

/// DXVK's DXGI, told of the window.
fn with_window() -> usize {
    let dxgi = library(DXGI);
    if give(dxgi, "dxvk_use_host", crate::host::table() as usize) { dxgi } else { 0 }
}

/// The address of `function` in vkd3d-proton.
pub(crate) fn export(function: &str) -> Option<usize> {
    static LOADED: OnceLock<usize> = OnceLock::new();
    function.starts_with("D3D12").then(|| found(*LOADED.get_or_init(direct3d), function))?
}

/// The address of `function` in DXVK's DXGI.
pub(crate) fn dxgi(function: &str) -> Option<usize> {
    static LOADED: OnceLock<usize> = OnceLock::new();
    (function.starts_with("CreateDXGIFactory") || function.starts_with("DXGI")).then(|| found(*LOADED.get_or_init(with_window), function))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    type Object = *mut *const usize;

    /// # Safety
    /// `F` is the type of the object's function `index`.
    unsafe fn function<F: Copy>(object: Object, index: usize) -> F {
        // SAFETY: a COM object starts with its table; the caller's promise.
        unsafe { std::mem::transmute_copy(&*(*object).add(index)) }
    }

    /// Tequila waits for the card this way. Nothing is given to the card itself.
    #[test]
    #[ignore = "needs a card and TEQUILA_VKD3D"]
    fn a_fence_sets_a_windows_event() {
        const DEVICE: [u32; 4] = [0x189819f1, 0x4b571db6, 0x211854be, 0xf7859b33];
        const FENCE: [u32; 4] = [0x0a753dcf, 0x4b91c4d8, 0x5abef6ad, 0x765ad960];
        type Create = extern "win64" fn(usize, u32, *const [u32; 4], *mut Object) -> i32;
        type CreateFence = extern "win64" fn(Object, u64, u32, *const [u32; 4], *mut Object) -> i32;
        type OnCompletion = extern "win64" fn(Object, u64, usize) -> i32;
        type Signal = extern "win64" fn(Object, u64) -> i32;
        const TIMEOUT: u32 = 258;

        let create = export("D3D12CreateDevice").expect("vkd3d-proton");
        // SAFETY: Direct3D 12's documented function, tables and identifiers; each object is checked before its use.
        unsafe {
            let wait = yeet_kernel32::export("kernel32.dll", "WaitForSingleObject").expect("yeet's own");
            let wait: extern "win64" fn(usize, u32) -> u32 = std::mem::transmute(wait);
            let create: Create = std::mem::transmute(create);
            let (mut device, mut fence): (Object, Object) = (null_mut(), null_mut());
            assert_eq!(create(0, 0xb000, &DEVICE, &mut device), 0);
            assert_eq!(function::<CreateFence>(device, 36)(device, 0, 0, &FENCE, &mut fence), 0);
            let event = yeet_kernel32::CreateEventW(null_mut(), 0, 0, null_mut());
            assert_eq!(function::<OnCompletion>(fence, 9)(fence, 1, event as usize), 0);
            assert_eq!(wait(event as usize, 50), TIMEOUT);
            assert_eq!(function::<Signal>(fence, 10)(fence, 1), 0);
            assert_eq!(wait(event as usize, 2000), 0);
            // It was an event that resets itself, and one signal sets it once.
            assert_eq!(wait(event as usize, 50), TIMEOUT);
        }
    }
}
