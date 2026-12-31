//! The title's libHttpClient starts natively: its DllMain and those of its C++ runtime run on
//! yeet_kernel32 and yeet_ucrt.
#![cfg(target_os = "linux")]

mod common;

use common::{TITLE_IMPORTS, title_folder};
use yeet_kernel32::spawn_title_thread;
use yeet_loader::{DLL_PROCESS_ATTACH, NativeTitleDlls, map_native_title, run_module_tls_callbacks};

fn is_runtime(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    dll.starts_with("vcruntime140") || dll == "msvcp140.dll"
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its libHttpClient, msvcp140 and vcruntime140"]
fn the_http_client_starts() {
    let path = title_folder().join("libHttpClient.GDK.dll");
    let bytes = std::fs::read(&path).unwrap();
    // SAFETY: nothing else is mapped in this test process.
    let title = unsafe { map_native_title(&path, &bytes, &is_runtime) }.unwrap();
    title.bind(&NativeTitleDlls { inner: &TITLE_IMPORTS, dlls: &title.dlls }).unwrap();
    // SAFETY: bound above, no title code has run.
    unsafe { title.finish() }.unwrap();
    let images: Vec<(String, usize, u32)> = title
        .dlls
        .iter()
        .chain([&title.main])
        .map(|d| (d.name.clone(), d.image_base as usize, d.info.entry_rva))
        .collect();
    let answers = spawn_title_thread("title", 8 << 20, move || {
        images
            .into_iter()
            .map(|(name, base, entry)| {
                eprintln!("start {name}");
                run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
                // SAFETY: the DLL's entry point, its imports bound or a stub that aborts.
                let dll_main: extern "win64" fn(usize, u32, usize) -> i32 =
                    unsafe { std::mem::transmute(base + entry as usize) };
                (name, dll_main(base, DLL_PROCESS_ATTACH, 0))
            })
            .collect::<Vec<_>>()
    })
    .unwrap()
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(answers.len(), 4);
    for (name, answer) in answers {
        assert_ne!(answer, 0, "DllMain of {name}");
    }
}
