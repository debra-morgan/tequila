//! Binds an image's imports; an import nobody answers gets a stub that names it and aborts.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-loader/src/iat_resolver.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::ffi::{CStr, CString, c_char};
use std::os::raw::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use crate::pe::ImageInfo;

use crate::resolve::{ImportResolver, Provenance, Resolution};

#[derive(Debug, Default, Clone)]
pub struct NativeBindReport {
    /// Answered by the resolver the caller passed.
    pub first: usize,
    /// Answered by the loader itself ([`own_export`]).
    pub own: usize,
    pub missing: Vec<String>,
    pub bound: Vec<(String, String)>,
}

/// # Safety
/// `image_base` is the base of the mapped image `info` describes, with its import table still
/// writable.
pub unsafe fn resolve_imports(
    image_base: *mut u8,
    info: &ImageInfo,
    first: &dyn ImportResolver,
) -> Result<NativeBindReport> {
    let mut report = NativeBindReport::default();
    for import_module in info.imports.iter().chain(&info.delay_imports) {
        let dll = import_module.dll.as_str();
        for entry in &import_module.entries {
            let symbol = entry.symbol.to_string();
            let (target_addr, by) = match first.resolve(dll, &entry.symbol) {
                Resolution::Found { address, provenance } => {
                    report.first += 1;
                    let by = match provenance {
                        Provenance::Title => "title".to_owned(),
                        Provenance::Host => "host".to_owned(),
                    };
                    (address as *const c_void, by)
                }
                Resolution::Missing => match own_export(dll, &symbol) {
                    Some(address) => {
                        report.own += 1;
                        (address, "loader".to_owned())
                    }
                    None => {
                        report.missing.push(format!("{dll}!{symbol}"));
                        (generate_stub(dll, &symbol)?, "missing".to_owned())
                    }
                },
            };
            report.bound.push((format!("{dll}!{symbol}"), by));
            // SAFETY: the slot lies inside the mapped image, which is still writable.
            unsafe { *(image_base.add(entry.iat_slot_rva as usize) as *mut u64) = target_addr as u64 };
        }
    }
    Ok(report)
}

/// Dry-run import coverage across a transitive batch of parsed images before
/// any image is mapped. Returns
/// `(module_name, missing_imports)` for every module that has unresolved symbols.
pub(crate) fn missing_imports_batch<'a>(
    first: &dyn ImportResolver,
    images: impl IntoIterator<Item = (&'a str, &'a ImageInfo)>,
) -> Vec<(String, Vec<String>)> {
    let mut failures = Vec::new();
    for (name, info) in images {
        let missing = missing_imports(first, info);
        if !missing.is_empty() {
            failures.push((name.to_owned(), missing));
        }
    }
    failures
}

/// The imports of `info` neither `first` nor the loader answers, as `dll!name`, without mapping it.
pub fn missing_imports(
    first: &dyn ImportResolver,
    info: &ImageInfo,
) -> Vec<String> {
    let mut missing = Vec::new();
    for import_module in info.imports.iter().chain(&info.delay_imports) {
        let dll = import_module.dll.as_str();
        for entry in &import_module.entries {
            let symbol = entry.symbol.to_string();
            let by_first = !matches!(first.resolve(dll, &entry.symbol), Resolution::Missing);
            if !by_first && own_export(dll, &symbol).is_none() {
                missing.push(format!("{dll}!{symbol}"));
            }
        }
    }
    missing
}

/// The DLLs the loader itself is a part of. Only from these does it answer a name.
pub(crate) fn is_ours(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    let dll = dll.strip_suffix(".dll").unwrap_or(&dll);
    matches!(dll, "kernel32" | "kernelbase" | "ntdll")
        || ["rtlsupport", "errorhandling", "libraryloader"]
            .iter()
            .any(|part| dll.strip_prefix("api-ms-win-core-").is_some_and(|d| d.starts_with(part)))
}

/// What the loader answers itself: exceptions and unwinding, the last error, module handles.
pub fn own_export(dll: &str, function: &str) -> Option<*const c_void> {
    if !is_ours(dll) {
        return None;
    }
    match function {
        "RtlPcToFileHeader" => Some(crate::native_loader::pc_to_file_header as *const c_void),
        _ => crate::teb_peb::last_error_export(function)
            .or_else(|| crate::seh::export(function))
            .or_else(|| crate::modules::export(function)),
    }
}

fn generate_stub(dll: &str, function: &str) -> Result<*const c_void> {
    struct Page {
        base: usize,
        used: usize,
    }
    static PAGE: Mutex<Option<Page>> = Mutex::new(None);
    const STUB: usize = 26;
    const PAGE_SIZE: usize = 4096;

    let name = CString::new(format!("{dll}!{function}")).unwrap_or_default();
    let name = Box::leak(name.into_boxed_c_str()).as_ptr() as u64;
    let report = report_unresolved as *const () as u64;
    let mut code = [0u8; STUB];
    code[0..2].copy_from_slice(&[0x48, 0xBF]); // mov rdi, imm64
    code[2..10].copy_from_slice(&name.to_le_bytes());
    code[10..14].copy_from_slice(&[0x48, 0x8B, 0x34, 0x24]); // mov rsi, [rsp]
    code[14..16].copy_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    code[16..24].copy_from_slice(&report.to_le_bytes());
    code[24..26].copy_from_slice(&[0xFF, 0xE0]); // jmp rax

    let mut page = PAGE.lock().unwrap_or_else(|e| e.into_inner());
    if page.as_ref().is_none_or(|p| p.used + STUB > PAGE_SIZE) {
        // SAFETY: a fresh anonymous mapping.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PAGE_SIZE,
                libc::PROT_READ | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            anyhow::bail!("no page for import stubs: {}", std::io::Error::last_os_error());
        }
        *page = Some(Page { base: base as usize, used: 0 });
    }
    let p = page.as_mut().expect("page set above");
    let at = p.base + p.used;
    // SAFETY: our own page; it is writable only while the stub is copied in.
    unsafe {
        libc::mprotect(p.base as *mut c_void, PAGE_SIZE, libc::PROT_READ | libc::PROT_WRITE);
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, STUB);
        libc::mprotect(p.base as *mut c_void, PAGE_SIZE, libc::PROT_READ | libc::PROT_EXEC);
    }
    p.used += STUB;
    Ok(at as *const c_void)
}

/// Told of the first call of an import nobody answers, as `dll!name`, and where it returns to; it
/// ends the process.
pub type Unresolved = fn(import: &str, site: usize) -> !;

static UNRESOLVED: OnceLock<Unresolved> = OnceLock::new();

/// Who ends the process when an import nobody answers is called, instead of the abort. `false` if
/// that was said before.
pub fn on_unresolved(handler: Unresolved) -> bool {
    UNRESOLVED.set(handler).is_ok()
}

extern "C" fn report_unresolved(name: *const c_char, site: usize) -> ! {
    // SAFETY: the stub passes a leaked, NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    if let Some(handler) = UNRESOLVED.get() {
        static ENDING: AtomicBool = AtomicBool::new(false);
        if ENDING.swap(true, Ordering::AcqRel) {
            // The first caller ends the process; this thread has nothing to go on with.
            loop {
                std::thread::park();
            }
        }
        handler(&name, site);
    }
    let line = format!(
        "[import] unresolved {name} called at {} - aborting\n",
        crate::native_loader::place(site)
    );
    crate::seh::fault::signal_write(line.as_bytes());
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_exception_imports_bind_to_the_native_dispatch() {
        for (dll, name) in [
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlCaptureContext"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlCaptureStackBackTrace"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlLookupFunctionEntry"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlUnwind"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlUnwindEx"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlVirtualUnwind"),
            ("api-ms-win-core-rtlsupport-l1-1-0.dll", "RtlPcToFileHeader"),
            ("KERNEL32.dll", "RtlCaptureContext"),
            ("KERNEL32.dll", "RtlLookupFunctionEntry"),
            ("KERNEL32.dll", "RtlVirtualUnwind"),
            ("KERNEL32.dll", "UnhandledExceptionFilter"),
            ("api-ms-win-core-errorhandling-l1-1-0.dll", "UnhandledExceptionFilter"),
            ("api-ms-win-core-errorhandling-l1-1-0.dll", "SetUnhandledExceptionFilter"),
            ("api-ms-win-core-errorhandling-l1-1-0.dll", "RaiseException"),
            ("api-ms-win-core-errorhandling-l1-1-1.dll", "AddVectoredExceptionHandler"),
            ("api-ms-win-core-errorhandling-l1-1-1.dll", "RemoveVectoredExceptionHandler"),
            ("api-ms-win-core-errorhandling-l1-1-2.dll", "RaiseFailFastException"),
            ("ntdll.dll", "RtlRaiseException"),
            ("ntdll.dll", "RtlRestoreContext"),
            ("ntdll.dll", "RtlAddFunctionTable"),
            ("ntdll.dll", "RtlInstallFunctionTableCallback"),
            ("ntdll.dll", "RtlDeleteFunctionTable"),
        ] {
            let Some(address) = own_export(dll, name) else {
                panic!("{dll}!{name} is not bound");
            };
            if name != "RtlPcToFileHeader" {
                assert_eq!(Some(address), crate::seh::export(name), "{dll}!{name}");
            }
        }
        assert!(own_export("api-ms-win-core-synch-l1-1-0.dll", "RaiseException").is_none());
        assert!(own_export("kernel32.dll", "CreateFileW").is_none());
    }
}
