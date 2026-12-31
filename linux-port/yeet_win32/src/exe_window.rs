//! The exe's own window calls in a Linux process. The port's window is rust/yeet_window's, and no window
//! exists behind these: making one is refused, and the message queue is empty.
//!
//! The exe calls them in two functions, which port.dll replaces: 142478440 makes the window and
//! 1424846d0 empties the queue each frame (notes/window.md). So a call that gets here comes from an exe
//! without port.dll.

use std::ffi::c_void;
use std::sync::Once;

use crate::sys::{log, set_last_error};
use crate::{BOOL, FALSE};

const ERROR_NOT_SUPPORTED: u32 = 50;
const ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;
const ERROR_CANNOT_FIND_WND_CLASS: u32 = 1407;

type Hwnd = *mut c_void;

/// 0: the title's start ends there (142478440).
extern "win64" fn RegisterClassExA(_class: *const c_void) -> u16 {
    static SAID: Once = Once::new();
    SAID.call_once(|| log("[window] RegisterClassExA: refused, the title's own window is not made on Linux"));
    set_last_error(ERROR_NOT_SUPPORTED);
    0
}

/// No class was ever registered.
#[allow(clippy::too_many_arguments, reason = "Windows' own")]
extern "win64" fn CreateWindowExA(
    _ex_style: u32,
    _class: *const u8,
    _name: *const u8,
    _style: u32,
    _x: i32,
    _y: i32,
    _width: i32,
    _height: i32,
    _parent: Hwnd,
    _menu: *mut c_void,
    _instance: *mut c_void,
    _parameter: *mut c_void,
) -> Hwnd {
    set_last_error(ERROR_CANNOT_FIND_WND_CLASS);
    std::ptr::null_mut()
}

extern "win64" fn ShowWindow(_window: Hwnd, _show: i32) -> BOOL {
    set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    FALSE
}

extern "win64" fn DefWindowProcA(_window: Hwnd, _message: u32, _wparam: usize, _lparam: isize) -> isize {
    set_last_error(ERROR_INVALID_WINDOW_HANDLE);
    0
}

/// No message: nobody can post one to a thread here.
extern "win64" fn PeekMessageA(_message: *mut c_void, _window: Hwnd, _first: u32, _last: u32, _remove: u32) -> BOOL {
    FALSE
}

/// No key message, so no character for it.
extern "win64" fn TranslateMessage(_message: *const c_void) -> BOOL {
    FALSE
}

/// A message without a window goes nowhere, as on Windows.
extern "win64" fn DispatchMessageA(_message: *const c_void) -> isize {
    0
}

pub(crate) fn export(function: &str) -> Option<usize> {
    Some(match function {
        "RegisterClassExA" => RegisterClassExA as *const () as usize,
        "CreateWindowExA" => CreateWindowExA as *const () as usize,
        "ShowWindow" => ShowWindow as *const () as usize,
        "DefWindowProcA" => DefWindowProcA as *const () as usize,
        "PeekMessageA" => PeekMessageA as *const () as usize,
        "TranslateMessage" => TranslateMessage as *const () as usize,
        "DispatchMessageA" => DispatchMessageA as *const () as usize,
        _ => return None,
    })
}
