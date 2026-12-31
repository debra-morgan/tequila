//! user32.dll in a Linux process, as far as port.dll calls it: its window (src/window/window_pc.c) on
//! rust/yeet_window's. notes/native-window.md.
//!
//! There is one window, made by one thread, and only that thread has messages. Nobody knows where on the
//! screen a Wayland window is, so the client area's corner is the screen's (0, 0), and the window has no
//! frame of its own size.
//!
//! What isn't here is `None`, never a stub: the loader then stops the process and names the function.

#![cfg(target_os = "linux")]
#![allow(non_snake_case)]
#![warn(clippy::undocumented_unsafe_blocks)]

use std::sync::{Mutex, MutexGuard};

use yeet_loader::pe::ImportSymbol;
use yeet_loader::thread::set_last_error;
use yeet_loader::{ImportResolver, Provenance, Resolution};

macro_rules! functions {
    ($name:ident; $($function:ident),+ $(,)?) => {
        match $name {
            $(stringify!($function) => Some($function as *const () as usize),)+
            _ => None,
        }
    };
}

mod input;
mod messages;
mod monitor;
mod window;
mod xinput;

pub use messages::close;
pub use window::{client_size, is_minimized, is_window, monitor as window_monitor, resize, surface};
pub use xinput::xinput;

type Bool = i32;
const FALSE: Bool = 0;
const TRUE: Bool = 1;

const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_INVALID_PARAMETER: u32 = 87;
const ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;

/// A window's handle; 0 is none.
type Hwnd = usize;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rect {
    fn of((width, height): (u32, u32)) -> Self {
        Rect { left: 0, top: 0, right: width as i32, bottom: height as i32 }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn fail<R>(code: u32, failed: R) -> R {
    set_last_error(code);
    failed
}

/// Writes `value` if there is one and a place for it.
///
/// # Safety
/// `out` is null or writable.
unsafe fn answer<T>(out: *mut T, value: Result<T, u32>) -> Bool {
    match value {
        Ok(_) if out.is_null() => fail(ERROR_INVALID_PARAMETER, FALSE),
        Ok(value) => {
            // SAFETY: not null; the caller's promise.
            unsafe { out.write_unaligned(value) };
            TRUE
        }
        Err(code) => fail(code, FALSE),
    }
}

/// The `extern "win64"` function that answers `dll`'s `function`, if it is here.
pub fn export(dll: &str, function: &str) -> Option<usize> {
    let dll = dll.to_ascii_lowercase();
    match dll.strip_suffix(".dll").unwrap_or(&dll) {
        "user32" => {
            window::export(function)
                .or_else(|| messages::export(function))
                .or_else(|| input::export(function))
                .or_else(|| monitor::export(function))
        }
        "gdi32" => window::gdi_export(function),
        _ => None,
    }
}

/// [`export`] as the resolver yeet_loader asks.
#[derive(Clone, Copy, Debug, Default)]
pub struct User32;

impl ImportResolver for User32 {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match export(dll, &symbol.to_string()) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Host },
            None => Resolution::Missing,
        }
    }
}
