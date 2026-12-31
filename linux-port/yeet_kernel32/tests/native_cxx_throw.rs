//! A C++ exception thrown by the title's msvcp140 is caught by a catch block, natively. Copied from
//! PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-loader/tests/native_cxx_throw.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/cxx_try.rs"]
mod cxx_try;

use common::{TITLE_IMPORTS, title_folder};
use yeet_kernel32::spawn_title_thread;
use yeet_loader::{
    DLL_PROCESS_ATTACH, NativeTitleDlls, map_native_title, proc_address, run_module_tls_callbacks,
};

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its msvcp140 and vcruntime140"]
fn a_throw_from_the_titles_runtime_is_caught_by_its_catch() {
    let dir = title_folder();
    let wanted = |dll: &str| dll.to_ascii_lowercase().starts_with("vcruntime140");
    let exe = dir.join("msvcp140.dll");
    let bytes = std::fs::read(&exe).unwrap();
    // SAFETY: nothing else is mapped in this test process.
    let title = unsafe { map_native_title(&exe, &bytes, &wanted) }.unwrap();
    let names: Vec<&str> = title.dlls.iter().map(|d| d.name.as_str()).collect();
    assert!(names.iter().any(|n| n.eq_ignore_ascii_case("vcruntime140.dll")), "{names:?}");
    for (name, bound) in title.bind(&NativeTitleDlls { inner: &TITLE_IMPORTS, dlls: &title.dlls }).unwrap() {
        eprintln!("bound {name}: {} by the DLLs and the port, {} by the loader, {} missing", bound.first, bound.own, bound.missing.len());
    }
    // SAFETY: bound above, no title code has run.
    unsafe { title.finish() }.unwrap();

    let vcruntime = title.dlls.iter().find(|d| d.name.eq_ignore_ascii_case("vcruntime140.dll")).unwrap();
    let none = |_: &str, _: &str| None;
    let frame_handler = proc_address(vcruntime.image_base as usize, "__CxxFrameHandler3", &none).unwrap();
    let main = title.main.image_base as usize;
    let thrower = proc_address(main, "?_Xout_of_range@std@@YAXPEBD@Z", &none).unwrap();
    cxx_try::set_up(frame_handler);

    let dlls: Vec<(usize, u32)> = title.dlls.iter().map(|d| (d.image_base as usize, d.info.entry_rva)).collect();
    let main_entry = title.main.info.entry_rva;
    let caught = spawn_title_thread("title", 8 << 20, move || {
            for (base, entry) in dlls.into_iter().chain([(main, main_entry)]) {
                run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
                if entry != 0 {
                    // SAFETY: the DLL's entry point, its imports bound.
                    let dll_main: extern "win64" fn(usize, u32, usize) -> i32 = unsafe { std::mem::transmute(base + entry as usize) };
                    assert_ne!(dll_main(base, DLL_PROCESS_ATTACH, 1), 0, "DllMain of the image at {base:#x}");
                }
            }
            // SAFETY: the runtime's own thrower.
            unsafe { cxx_try::throws(thrower, c"thrown by the test".as_ptr().cast()) }
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(caught, Ok(true), "the catch block ran and the function went on at its continuation");
}
