//! Runs the title's own x86-64 Windows DLLs inside a Linux process, without Wine: maps and
//! relocates them, binds their imports, gives threads a TEB and TLS blocks, and does Windows'
//! exception dispatch and unwinding over their function tables.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-loader and the parts of pengvin-linux, pengvin-pe and pengvin-win32 it needs; the
//! port's changes are in rust/pengvin/PORT-CHANGES.md. Notes: notes/native-loader.md.
//!
//! Nothing here answers a Windows call but the few the loader itself is (exceptions, last error,
//! module handles). The rest comes from the [`ImportResolver`] the caller passes; an import nobody
//! answers is reported in [`NativeBindReport::missing`] and aborts, by name, if it is called.

#![cfg(target_os = "linux")]

mod iat_resolver;
mod linux;
mod modules;
mod native_loader;
pub mod pe;
pub mod resolve;
mod seh;
pub mod teb_peb;
pub mod thread;

pub use iat_resolver::{NativeBindReport, Unresolved, missing_imports, on_unresolved, own_export, resolve_imports};
pub use linux::stack;
pub use native_loader::{
    LateDll, MappedDlls, NativeLoadedImage, NativeTitle, NativeTitleDlls, image_path, image_range,
    is_module, load_late, main_image, map_native_title, map_native_title_from, module_at, module_named, proc_address, serve_module,
};
pub use modules::module_file;
pub use resolve::{FirstOf, ImportResolver, Provenance, Resolution};
pub use seh::RuntimeFunction;
pub use seh::dispatch::set_unhandled_exception_filter;
pub use seh::fault::install_signal_handlers;
pub use seh::table::{add_function_table, delete_function_table};
pub use teb_peb::{
    DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, DLL_THREAD_ATTACH, TebPeb, module_attached,
    notify_thread, run_module_tls_callbacks, set_up_process,
};
