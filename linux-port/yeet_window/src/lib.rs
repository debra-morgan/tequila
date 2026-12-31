//! The port's window on Linux, without Wine: one window on Wayland or X11, its events, and the
//! `VkSurfaceKHR` made from it. notes/native-window.md says which function of the port each part
//! replaces.
//!
//! [`Window::open`] makes the window and a thread that waits for the display server; every
//! [`Event`] goes to the caller's hook on that thread. Sizes and places are in physical pixels.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32; the port's changes are in rust/pengvin/PORT-CHANGES.md.

#![cfg(target_os = "linux")]
#![warn(clippy::undocumented_unsafe_blocks)]

use std::sync::{Mutex, MutexGuard};

mod event;
mod gamepads;
mod keyboard_layout;
mod keys;
mod vulkan;
mod wayland;
mod window;
mod x11;

pub use event::{Button, Event, Mode, Monitor};
pub use gamepads::{Gamepad, Gamepads, SLOTS};
pub use keys::scan_code;
pub use vulkan::SURFACE_EXTENSIONS;
pub use window::{Desc, NativeWindow, System, Window};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
