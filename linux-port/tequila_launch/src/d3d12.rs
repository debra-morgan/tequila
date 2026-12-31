//! Direct3D 12 and DXGI: vkd3d-proton's and DXVK's Linux libraries, whose functions and objects have the Windows calling convention
//! (`../vkd3d-ms-abi.patch`, `../dxvk-ms-abi.patch`), so tequila's code calls them directly.

use std::ffi::{CStr, CString, OsString, c_void};
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::OnceLock;

const DIRECT3D: &str = "libvkd3d-proton-d3d12.so";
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

/// The address of `function` in vkd3d-proton.
pub(crate) fn export(function: &str) -> Option<usize> {
    static LOADED: OnceLock<usize> = OnceLock::new();
    function.starts_with("D3D12").then(|| found(*LOADED.get_or_init(|| library(DIRECT3D)), function))?
}

/// The address of `function` in DXVK's DXGI.
pub(crate) fn dxgi(function: &str) -> Option<usize> {
    static LOADED: OnceLock<usize> = OnceLock::new();
    (function.starts_with("CreateDXGIFactory") || function.starts_with("DXGI")).then(|| found(*LOADED.get_or_init(|| library(DXGI)), function))?
}
