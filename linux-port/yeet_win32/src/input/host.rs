//! What the input code asks of Windows and of the port's C. The tests, on Windows too, have a
//! stand-in per thread with its own clock, focus, keys and pointer.
//!
//! No lock is held around a call here that can run window messages (`window_from_point`,
//! `clip_cursor`, `key_down` on the window thread): the message hook would come back for it.

#[cfg(windows)]
pub mod win;
#[cfg(all(windows, not(test)))]
pub use win::*;

#[cfg(any(test, not(windows)))]
pub mod stand_in;
#[cfg(any(test, not(windows)))]
pub use stand_in::*;

/// A window handle; 0 is none.
pub type Hwnd = usize;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn contains(&self, p: Point) -> bool {
        (self.left..self.right).contains(&p.x) && (self.top..self.bottom).contains(&p.y)
    }
}

/// `RAWKEYBOARD`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawKeyboard {
    pub make_code: u16,
    pub flags: u16,
    pub reserved: u16,
    pub vkey: u16,
    pub message: u32,
    pub extra: u32,
}

/// `RAWMOUSE`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawMouse {
    pub flags: u16,
    pub pad: u16,
    pub button_flags: u16,
    pub button_data: u16,
    pub raw_buttons: u32,
    pub last_x: i32,
    pub last_y: i32,
    pub extra: u32,
}

const _: () = assert!(size_of::<RawKeyboard>() == 16 && size_of::<RawMouse>() == 24);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Raw {
    Keyboard(RawKeyboard),
    Mouse(RawMouse),
}

/// The window's message hook, `window_pc_message_hook` of src/window/window_pc.h.
pub type MessageHook = extern "C" fn(*mut std::ffi::c_void, u32, usize, isize, *mut isize) -> i32;
