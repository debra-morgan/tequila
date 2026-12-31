//! The C runtime functions that share state with each other, on Linux without Wine: start-up and
//! exit, the heap, errno, streams and descriptors, the locale, threads. One copy for the process:
//! the title and its DLLs free each other's memory and close each other's streams.
//! notes/native-loader.md.
//!
//! The title's DLLs that `yeet_loader` maps call these: pass [`Ucrt`] to it as the resolver, or ask
//! [`export`]. What this crate doesn't answer is `None`, never a stub.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/{crt,ucrt,stdio}.rs and crates/pengvin-hle/src/modules/files_linux.rs;
//! the port's changes are in rust/pengvin/PORT-CHANGES.md.

#![cfg(target_os = "linux")]
#![allow(non_snake_case, non_camel_case_types)]

use std::sync::{Mutex, MutexGuard};

use yeet_loader::pe::ImportSymbol;
use yeet_loader::{ImportResolver, Provenance, Resolution};

/// `Some` of the address of the listed function called `$name`; `a | b => f` for one with several names.
macro_rules! resolve_exports {
    ($name:ident; $($function:ident),+ $(,)?; $($($alias:literal)|+ => $target:ident),* $(,)?) => {
        match $name {
            $(stringify!($function) => Some($function as *const () as usize),)+
            $($($alias)|+ => Some($target as *const () as usize),)*
            _ => None,
        }
    };
}

mod environment;
mod error;
mod files;
mod heap;
mod locale;
mod startup;
mod stdio;
mod text;
mod thread;
mod time;

pub use error::{errno, invalid_parameter, set_errno};
pub use stdio::write_to_stream;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_c_runtime(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    let stem = dll.strip_suffix(".dll").unwrap_or(&dll);
    stem == "ucrtbase" || stem.starts_with("api-ms-win-crt-")
}

/// The `extern "win64"` function that answers `dll`'s `function`, if this crate has it.
pub fn export(dll: &str, function: &str) -> Option<usize> {
    if !is_c_runtime(dll) {
        return None;
    }
    startup::export(function)
        .or_else(|| heap::export(function))
        .or_else(|| error::export(function))
        .or_else(|| stdio::export(function))
        .or_else(|| files::export(function))
        .or_else(|| locale::export(function))
        .or_else(|| text::export(function))
        .or_else(|| time::export(function))
        .or_else(|| thread::export(function))
        .or_else(|| environment::export(function))
}

/// Answers the C runtime's imports with this crate's functions.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ucrt;

impl ImportResolver for Ucrt {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let ImportSymbol::Name { name, .. } = symbol else {
            return Resolution::Missing;
        };
        match export(dll, name) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Host },
            None => Resolution::Missing,
        }
    }
}
