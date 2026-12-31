//! The title's libHttpClient is mapped with its C++ runtime and bound, natively, and what nobody
//! answers is what notes/wine-imports.tsv says. Its DllMain isn't run: it needs functions of that
//! list.
#![cfg(target_os = "linux")]

mod common;

use std::collections::BTreeSet;
use std::path::Path;

use common::{TITLE_IMPORTS, title_folder};
use yeet_loader::pe::ImageInfo;
use yeet_loader::{
    NativeLoadedImage, NativeTitleDlls, map_native_title, module_at, own_export,
};

fn is_runtime(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    dll.starts_with("vcruntime140") || dll == "msvcp140.dll"
}

/// `dll!function` of each import of `image` that has no answer in a Linux process, from the notes.
fn listed(image: &str) -> BTreeSet<String> {
    let notes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../notes/wine-imports.tsv");
    let text = std::fs::read_to_string(notes).unwrap();
    text.lines()
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .filter(|f| f.len() == 6 && f[0] == image && f[5] == "-")
        .map(|f| format!("{}!{}", f[1], f[2]))
        .collect()
}

/// The address the import table slot for `dll!function` of `image` holds.
fn bound(image: &NativeLoadedImage, dll: &str, function: &str) -> usize {
    let info: &ImageInfo = &image.info;
    let slot = info
        .imports
        .iter()
        .chain(&info.delay_imports)
        .filter(|m| m.dll.eq_ignore_ascii_case(dll))
        .flat_map(|m| &m.entries)
        .find(|e| e.symbol.to_string() == function)
        .unwrap_or_else(|| panic!("no import {dll}!{function}"))
        .iat_slot_rva;
    // SAFETY: a slot of the mapped image's import table.
    unsafe { (image.image_base.add(slot as usize) as *const usize).read() }
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: maps its libHttpClient, msvcp140 and vcruntime140"]
fn the_http_client_is_mapped_and_bound_and_the_missing_imports_are_the_notes() {
    let path = title_folder().join("libHttpClient.GDK.dll");
    let bytes = std::fs::read(&path).unwrap();
    // SAFETY: nothing else is mapped in this test process.
    let title = unsafe { map_native_title(&path, &bytes, &is_runtime) }.unwrap();
    assert_eq!(title.dlls.len(), 3, "msvcp140, vcruntime140 and vcruntime140_1");

    let reports = title.bind(&NativeTitleDlls { inner: &TITLE_IMPORTS, dlls: &title.dlls }).unwrap();
    assert_eq!(reports.len(), 4);
    for (name, report) in &reports {
        let image = Path::new(name).file_name().unwrap().to_str().unwrap();
        let missing: BTreeSet<String> = report.missing.iter().cloned().collect();
        assert_eq!(missing, listed(image), "{image}");
        assert!(!missing.iter().any(|import| import.starts_with("api-ms-win-crt-")), "{image}: {missing:?}");
        eprintln!("{image}: {} by the title's DLLs and the port, {} by the loader, {} missing", report.first, report.own, missing.len());
    }

    // An import from each kind of answer is bound where it should be.
    let client = &title.main;
    let owner = |address: usize| module_at(address).map(|(name, _)| name.to_ascii_lowercase());
    let handler = bound(client, "VCRUNTIME140.dll", "__CxxFrameHandler3");
    assert_eq!(owner(handler).as_deref(), Some("vcruntime140.dll"));
    let raise = own_export("KERNEL32.dll", "RaiseException").unwrap() as usize;
    let throwing = title.dlls.iter().find(|d| d.name.eq_ignore_ascii_case("vcruntime140.dll")).unwrap();
    assert_eq!(bound(throwing, "api-ms-win-core-errorhandling-l1-1-0.dll", "RaiseException"), raise);
    let stub = bound(client, "api-ms-win-crt-convert-l1-1-0.dll", "wcstoull");
    assert!(stub != 0 && owner(stub).is_none(), "a stub that names the import and aborts");

    // SAFETY: bound above; no code of it has run.
    unsafe { title.finish() }.unwrap();
}
