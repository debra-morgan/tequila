//! The core of kernel32 on Linux, without Wine: handles, events, semaphores, mutexes, waits,
//! critical sections, SRW locks, condition variables, `InitOnce`, `WaitOnAddress`, SLIST, threads,
//! Tls and Fls, the thread pool and clocks, all on futexes; memory; files, modules by name, code pages, the
//! en-US locale, messages and the calendar. notes/native-loader.md.
//!
//! The title's DLLs that `yeet_loader` maps call these: pass [`Kernel32`] to it as the resolver, or
//! ask [`export`]. What this crate doesn't answer is `None`, never a stub.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32 and crates/pengvin-linux; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

#![cfg(target_os = "linux")]
#![allow(non_snake_case, non_camel_case_types, clippy::upper_case_acronyms)]

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use yeet_loader::pe::ImportSymbol;
use yeet_loader::{ImportResolver, Provenance, Resolution};

/// `Some` of the address of the listed function called `$name`.
macro_rules! resolve_exports {
    ($name:ident; $($function:ident),+ $(,)?) => {
        match $name {
            $(stringify!($function) => Some($function as *const () as usize),)+
            _ => None,
        }
    };
}

mod apc;
mod calendar;
mod console;
mod environment;
mod files;
mod heap;
mod linux;
mod locale;
mod machine;
mod mapping;
mod memory;
mod message;
mod modules;
mod nt;
mod paths;
mod pool;
mod process;
mod schedule;
mod sync;
mod text;
mod thread;
mod time;
mod waitable_timer;
mod winerror;
mod writes;

pub use environment::{set_variable, variable};
pub use files::{ResolveMode, host_to_win_path, invalidate_parent_cache, io_error_to_win32, mount, mount_at, resolve_path};
pub use modules::set_library_folder;
pub use process::{command_line, set_command_line};
pub use sync::{CloseHandle, CreateEventW, SetEvent};
pub use writes::{may_change_entry, may_write, write_only_in};
pub use thread::{CreateThread, ExitThread, set_default_stack_reserve, spawn_title_thread};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn reading<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|e| e.into_inner())
}

fn writing<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

fn fail<R>(code: u32, failed: R) -> R {
    yeet_loader::thread::set_last_error(code);
    failed
}

fn guard<R>(failed: R, body: impl FnOnce() -> Result<R, u32>) -> R {
    body().unwrap_or_else(|code| fail(code, failed))
}

fn require(holds: bool, code: u32) -> Result<(), u32> {
    if holds { Ok(()) } else { Err(code) }
}

/// # Safety
/// `out` is null or writable.
unsafe fn put<T>(out: *mut T, value: T) {
    if !out.is_null() {
        // SAFETY: not null; the caller's promise.
        unsafe { out.write_unaligned(value) };
    }
}

/// kernel32, kernelbase and the API sets are one set of functions under several names.
fn is_kernel32(dll: &str) -> bool {
    let dll = dll.to_ascii_lowercase();
    let stem = dll.strip_suffix(".dll").unwrap_or(&dll);
    matches!(stem, "kernel32" | "kernelbase") || stem.starts_with("api-ms-win-core-")
}

/// The `extern "win64"` function that answers `dll`'s `function`, if this crate has it.
pub fn export(dll: &str, function: &str) -> Option<usize> {
    if matches!(dll.to_ascii_lowercase().as_str(), "ntdll" | "ntdll.dll") {
        return nt::export(function);
    }
    if !is_kernel32(dll) {
        return None;
    }
    sync::export(function)
        .or_else(|| thread::export(function))
        .or_else(|| pool::export(function))
        .or_else(|| time::export(function))
        .or_else(|| apc::export(function))
        .or_else(|| process::export(function))
        .or_else(|| files::export(function))
        .or_else(|| heap::export(function))
        .or_else(|| memory::export(function))
        .or_else(|| mapping::export(function))
        .or_else(|| paths::export(function))
        .or_else(|| console::export(function))
        .or_else(|| machine::export(function))
        .or_else(|| waitable_timer::export(function))
        .or_else(|| modules::export(function))
        .or_else(|| locale::export(function))
        .or_else(|| message::export(function))
        .or_else(|| calendar::export(function))
        .or_else(|| schedule::export(function))
        .or_else(|| environment::export(function))
}

/// Answers kernel32's imports with this crate's functions.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kernel32;

impl ImportResolver for Kernel32 {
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
