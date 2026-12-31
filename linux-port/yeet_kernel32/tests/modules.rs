//! The title's vcruntime140 loaded by name while the process runs, natively, and its functions looked
//! up by name.
#![cfg(target_os = "linux")]

use std::ffi::{CStr, c_char, c_void};

use yeet_kernel32::{Kernel32, export, set_library_folder, spawn_title_thread};
use yeet_loader::pe::ImportSymbol;
use yeet_loader::{ImportResolver, Provenance, Resolution, map_native_title};

/// kernel32, the heap, and for the rest of the C runtime a function that ends the test.
struct Answers;

unsafe extern "win64" fn malloc(size: usize) -> *mut c_void {
    // SAFETY: plain allocation.
    unsafe { libc_malloc(size.max(1)) }
}

unsafe extern "win64" fn calloc(count: usize, size: usize) -> *mut c_void {
    // SAFETY: plain allocation.
    unsafe { libc_calloc(count.max(1), size.max(1)) }
}

unsafe extern "win64" fn free(at: *mut c_void) {
    // SAFETY: from the two above.
    unsafe { libc_free(at) }
}

unsafe extern "C" {
    #[link_name = "malloc"]
    fn libc_malloc(size: usize) -> *mut c_void;
    #[link_name = "calloc"]
    fn libc_calloc(count: usize, size: usize) -> *mut c_void;
    #[link_name = "free"]
    fn libc_free(at: *mut c_void);
}

extern "win64" fn unexpected() {
    eprintln!("a C runtime function this test has no answer for was called");
    std::process::abort();
}

impl ImportResolver for Answers {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        if !dll.to_ascii_lowercase().starts_with("api-ms-win-crt-") {
            return Kernel32.resolve(dll, symbol);
        }
        let address = match symbol.to_string().as_str() {
            "malloc" => malloc as *const () as usize,
            "calloc" => calloc as *const () as usize,
            "free" => free as *const () as usize,
            _ => unexpected as *const () as usize,
        };
        Resolution::Found { address, provenance: Provenance::Host }
    }
}

type ByName = unsafe extern "win64" fn(*const u16) -> *mut c_void;
type ByNameA = unsafe extern "win64" fn(*const c_char) -> *mut c_void;
type FileName = unsafe extern "win64" fn(*mut c_void, *mut u16, u32) -> u32;
type ProcAddress = unsafe extern "win64" fn(*mut c_void, *const c_char) -> *mut c_void;
type Free = unsafe extern "win64" fn(*mut c_void) -> i32;
type LastError = unsafe extern "win64" fn() -> u32;

fn address(function: &str) -> usize {
    export("KERNEL32.dll", function).unwrap_or_else(|| panic!("no {function}"))
}

fn w(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: loads its vcruntime140"]
fn a_dll_is_loaded_by_name_once_and_its_functions_are_found() {
    let folder = std::path::PathBuf::from(std::env::var_os("YEET_TITLE_DIR").expect("YEET_TITLE_DIR"));
    // SAFETY: the title's DLL is run in this test process, with the answers above.
    assert!(unsafe { set_library_folder(folder.clone(), &Answers) });
    // The process needs a first image, as the exe is in the game: vcruntime140_1, none of whose code
    // is called.
    let path = folder.join("vcruntime140_1.dll");
    let bytes = std::fs::read(&path).unwrap();
    // SAFETY: nothing else is mapped in this test process; bound before its start.
    let title = unsafe {
        let title = map_native_title(&path, &bytes, &|_| false).unwrap();
        title.bind(&Answers).unwrap();
        title.finish().unwrap();
        title
    };
    let main = title.main.image_base as usize;
    let ran = spawn_title_thread("title", 0, move || {
        // SAFETY: each function has the type it has on Windows, every string is NUL-terminated and
        // every buffer as long as said.
        unsafe {
            let load: ByName = std::mem::transmute(address("LoadLibraryW"));
            let handle: ByName = std::mem::transmute(address("GetModuleHandleW"));
            let handle_a: ByNameA = std::mem::transmute(address("GetModuleHandleA"));
            let find: ProcAddress = std::mem::transmute(address("GetProcAddress"));
            let file_name: FileName = std::mem::transmute(address("GetModuleFileNameW"));
            let release: Free = std::mem::transmute(address("FreeLibrary"));
            let last_error: LastError =
                std::mem::transmute(yeet_loader::own_export("KERNEL32.dll", "GetLastError").unwrap());

            assert_eq!(handle(std::ptr::null()) as usize, main);
            assert!(handle(w("VCRUNTIME140.dll").as_ptr()).is_null());
            assert_eq!(last_error(), 126);
            assert!(load(w("no such library").as_ptr()).is_null());
            assert_eq!(last_error(), 126);

            let module = load(w("VCRUNTIME140").as_ptr());
            assert!(!module.is_null());
            assert_eq!(load(w(r"C:\anywhere\vcruntime140.dll").as_ptr()), module);
            assert_eq!(handle_a(c"vcruntime140.dll".as_ptr()), module);

            let mut path = [0u16; 300];
            let n = file_name(module, path.as_mut_ptr(), 300) as usize;
            let path_text = String::from_utf16(&path[..n]).unwrap();
            assert!(path_text.starts_with(r"Z:\") && path_text.to_lowercase().ends_with(r"\vcruntime140.dll"), "{path_text}");
            assert_eq!(file_name(module, path.as_mut_ptr(), 4), 4);
            assert_eq!((last_error(), &path[..4]), (122, &w(r"Z:\")[..]));

            // Its own strchr, called.
            type StrChr = unsafe extern "win64" fn(*const c_char, i32) -> *const c_char;
            let strchr = find(module, c"strchr".as_ptr());
            assert_eq!(yeet_loader::module_at(strchr as usize).unwrap().1, module as usize);
            let strchr: StrChr = std::mem::transmute(strchr);
            assert_eq!(CStr::from_ptr(strchr(c"library".as_ptr(), i32::from(b'r'))), c"rary");
            assert!(find(module, c"no such function".as_ptr()).is_null());
            assert_eq!(last_error(), 127);

            // A system DLL's handle, and a function by name from the same answers imports get.
            let synch = handle(w("api-ms-win-core-synch-l1-2-0.dll").as_ptr());
            assert_eq!(find(synch, c"WaitOnAddress".as_ptr()) as usize, address("WaitOnAddress"));
            assert!(find(synch, c"no such function".as_ptr()).is_null());

            assert_eq!(release(module), 1);
            assert_eq!(handle(w("vcruntime140.dll").as_ptr()), module, "stays mapped");
            assert_eq!(release(8 as *mut c_void), 0);
        }
    })
    .unwrap();
    assert_eq!(ran.join().unwrap(), Ok(()));
}
