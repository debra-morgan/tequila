//! What the tests that run the title's network DLLs share: the port's answers to their imports, and a
//! DLL started as the title starts it.

use std::path::PathBuf;

use yeet_kernel32::{Kernel32, spawn_title_thread};
use yeet_loader::pe::ImportSymbol;
use yeet_loader::{
    DLL_PROCESS_ATTACH, ImportResolver, NativeTitleDlls, Resolution, map_native_title, run_module_tls_callbacks,
};
use yeet_ucrt::Ucrt;
use yeet_win32::linux::{Win32, serve_modules};

/// The port's answers to what the title's DLLs import.
struct Port;

impl ImportResolver for Port {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let answers: [&dyn ImportResolver; 3] = [&Kernel32, &Ucrt, &Win32];
        let mut found = answers.iter().map(|a| a.resolve(dll, symbol));
        found.find(|a| *a != Resolution::Missing).unwrap_or(Resolution::Missing)
    }
}

fn is_runtime(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    dll.starts_with("vcruntime140") || dll == "msvcp140.dll"
}

/// `name(types) -> type;`: the functions `$base` exports, as local variables.
#[macro_export]
macro_rules! exports_of {
    ($base:expr; $($name:ident($($arg:ty),*) $(-> $result:ty)?;)+) => {$(
        let at = yeet_loader::proc_address($base, stringify!($name), &|_, _| None).expect(stringify!($name));
        // SAFETY: the DLL's function of this name has this type, from its header.
        #[allow(non_snake_case)]
        let $name: unsafe extern "win64" fn($($arg),*) $(-> $result)? = unsafe { std::mem::transmute(at) };
    )+};
}

/// Maps the title's DLL `name` with the title's DLLs it needs, starts them, and gives `run` its base on
/// a title thread.
pub fn with_title_dll(name: &str, run: fn(usize)) {
    let folder = PathBuf::from(std::env::var_os("YEET_TITLE_DIR").expect("YEET_TITLE_DIR: the title's folder"));
    let path = folder.join(name);
    let bytes = std::fs::read(&path).unwrap();
    // SAFETY: nothing else is mapped in this test process.
    let title = unsafe { map_native_title(&path, &bytes, &is_runtime) }.unwrap();
    let reports = title.bind(&NativeTitleDlls { inner: &Port, dlls: &title.dlls }).unwrap();
    for (name, report) in &reports {
        assert!(report.missing.is_empty(), "{name}: {:?}", report.missing);
    }
    // SAFETY: as above.
    assert!(unsafe { yeet_kernel32::set_library_folder(folder, &Port) });
    serve_modules();
    // SAFETY: bound above, no title code has run.
    unsafe { title.finish() }.unwrap();
    let images: Vec<(String, usize, u32)> = title
        .dlls
        .iter()
        .chain([&title.main])
        .map(|d| (d.name.clone(), d.image_base as usize, d.info.entry_rva))
        .collect();
    let dll = title.main.image_base as usize;
    // Mapped for good, as in the game: a pool thread may be in the DLLs' code when the test ends.
    std::mem::forget(title);
    spawn_title_thread("title", 8 << 20, move || {
        for (name, base, entry) in images {
            run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
            // SAFETY: the DLL's entry point, its imports bound or a stub that aborts.
            let dll_main: extern "win64" fn(usize, u32, usize) -> i32 =
                unsafe { std::mem::transmute(base + entry as usize) };
            assert_ne!(dll_main(base, DLL_PROCESS_ATTACH, 0), 0, "DllMain of {name}");
        }
        run(dll);
    })
    .unwrap()
    .join()
    .unwrap()
    .unwrap();
}
