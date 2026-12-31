//! Keyboard and mouse: the messages their events become, raw input, and the cursor.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use yeet_window::{Button, Event};

use crate::messages::{post, send};
use crate::window::{ARROW, HANDLE, Window, of, window};
use crate::{Bool, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, FALSE, Hwnd, Point, Rect, TRUE, answer, fail, locked};

pub(crate) const WM_SETCURSOR: u32 = 0x0020;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDOWN: u32 = 0x020B;
pub(crate) const HTCLIENT: usize = 1;

const VK_SHIFT: u8 = 0x10;
const VK_MENU: u8 = 0x12;
/// `VK_LSHIFT` to `VK_RMENU`: left and right of the three above, in their order.
const SIDED: std::ops::RangeInclusive<u8> = 0xA0..=0xA5;

/// The key's name in a message, where Windows doesn't tell left from right.
fn unsided(vk: u8) -> u8 {
    if SIDED.contains(&vk) { VK_SHIFT + (vk - SIDED.start()) / 2 } else { vk }
}

/// `RAWINPUT`, the body as its 32-bit parts.
#[repr(C)]
#[derive(Clone, Copy)]
struct Raw {
    kind: u32,
    size: u32,
    device: usize,
    wparam: usize,
    body: [u32; 6],
}
const _: () = assert!(size_of::<Raw>() == 48);
const HEADER: u32 = 24;
const MOUSE: u32 = 0;
const KEYBOARD: u32 = 1;

/// The state the messages so far amount to; [`yeet_window::Window`] may be ahead of it.
struct Held {
    /// A bit for each of `SIDED`.
    modifiers: u8,
    /// By [`Button`].
    buttons: u8,
    pointer: (i32, i32),
    /// The handle of the newest entry of `raw`.
    last: isize,
    /// More than one event makes. A `WM_INPUT` is given before the next event becomes messages, so its entry
    /// is still there.
    raw: VecDeque<Raw>,
}
const RAW_KEPT: usize = 8;

static HELD: Mutex<Held> =
    Mutex::new(Held { modifiers: 0, buttons: 0, pointer: (0, 0), last: 0, raw: VecDeque::new() });

/// The kinds of device that send raw input, a bit each.
static RAW_FROM: AtomicU8 = AtomicU8::new(0);

fn post_raw(kind: u32, body: [u32; 6]) {
    if RAW_FROM.load(Ordering::Relaxed) & (1 << kind) == 0 {
        return;
    }
    let size = if kind == MOUSE { size_of::<Raw>() as u32 } else { HEADER + 16 };
    let handle = {
        let mut held = locked(&HELD);
        held.raw.push_back(Raw { kind, size, device: 0, wparam: 0, body });
        if held.raw.len() > RAW_KEPT {
            held.raw.pop_front();
        }
        held.last += 1;
        held.last
    };
    post(WM_INPUT, 0, handle);
}

fn mouse_raw(button_flags: u32, button_data: i32, (dx, dy): (i32, i32)) {
    post_raw(MOUSE, [0, button_flags | (button_data as u32) << 16, 0, dx as u32, dy as u32, 0]);
}

/// What `WM_MOUSEMOVE` and its like say of the buttons and modifiers, and where.
fn mouse_state() -> (usize, isize) {
    const MK: [usize; 5] = [0x01, 0x02, 0x10, 0x20, 0x40];
    const MK_SHIFT: usize = 0x04;
    const MK_CONTROL: usize = 0x08;
    let held = locked(&HELD);
    let mut keys: usize = MK.iter().enumerate().filter(|(i, _)| held.buttons & (1 << i) != 0).map(|(_, k)| k).sum();
    if held.modifiers & 0b11 != 0 {
        keys |= MK_SHIFT;
    }
    if held.modifiers & 0b1100 != 0 {
        keys |= MK_CONTROL;
    }
    let (x, y) = held.pointer;
    (keys, (x & 0xFFFF | y << 16) as u32 as isize)
}

fn key(vk: u8, scan: u32, down: bool) {
    const BREAK: u32 = 1;
    const E0: u32 = 2;
    const E1: u32 = 4;
    const PAUSE: u32 = 0xE11D;
    let (alt, control) = {
        let mut held = locked(&HELD);
        let was = held.modifiers;
        if SIDED.contains(&vk) {
            let bit = 1 << (vk - SIDED.start());
            held.modifiers = if down { was | bit } else { was & !bit };
        }
        // Alt's own release still counts as pressed with Alt.
        let either = was | held.modifiers;
        (either & 0b11_0000 != 0, held.modifiers & 0b1100 != 0)
    };
    let name = unsided(vk);
    let message = match (alt && !control, down) {
        (false, true) => WM_KEYDOWN,
        (false, false) => WM_KEYUP,
        (true, true) => WM_SYSKEYDOWN,
        (true, false) => WM_SYSKEYUP,
    };
    let release = if down { 0 } else { BREAK };
    let raw = |code: u32, flags: u32| {
        post_raw(KEYBOARD, [code | (flags | release) << 16, u32::from(name) << 16, message, 0, 0, 0]);
    };
    let (code, extended) = match scan {
        PAUSE => {
            raw(0x1D, E1);
            raw(0x45, 0);
            (0x45, false)
        }
        _ => {
            let extended = scan >> 8 == 0xE0;
            raw(scan & 0xFF, if extended { E0 } else { 0 });
            (scan & 0xFF, extended)
        }
    };
    let release = if down { 0 } else { 0b11 << 30 };
    let detail = 1 | code << 16 | u32::from(extended) << 24 | u32::from(alt) << 29 | release;
    post(message, name.into(), detail as i32 as isize);
}

fn button(button: Button, down: bool) {
    let index = button as u8;
    {
        let mut held = locked(&HELD);
        held.buttons = if down { held.buttons | 1 << index } else { held.buttons & !(1 << index) };
    }
    mouse_raw((if down { 1 } else { 2 }) << (2 * index), 0, (0, 0));
    let (keys, at) = mouse_state();
    let (message, which) = match button {
        Button::Left => (WM_LBUTTONDOWN, 0),
        Button::Right => (WM_RBUTTONDOWN, 0),
        Button::Middle => (WM_MBUTTONDOWN, 0),
        Button::X1 => (WM_XBUTTONDOWN, 1),
        Button::X2 => (WM_XBUTTONDOWN, 2),
    };
    post(message + u32::from(!down), keys | which << 16, at);
}

/// The messages of a keyboard or mouse event, on the window's thread.
pub(crate) fn take(window: &Window, event: Event) {
    match event {
        // No key-ups come for what is held across it.
        Event::Focused(_) => {
            let mut held = locked(&HELD);
            held.modifiers = 0;
            held.buttons = 0;
        }
        Event::Key { vk, scan, down } => key(vk, scan, down),
        Event::Motion { dx, dy } => mouse_raw(0, 0, (dx, dy)),
        Event::Button { button: which, down } => button(which, down),
        Event::Wheel(turn) => {
            const RI_MOUSE_WHEEL: u32 = 0x0400;
            mouse_raw(RI_MOUSE_WHEEL, turn, (0, 0));
            let (keys, at) = mouse_state();
            post(WM_MOUSEWHEEL, keys | (turn as u16 as usize) << 16, at);
        }
        Event::PointerMoved { x, y } => {
            locked(&HELD).pointer = (x, y);
            send(window, WM_SETCURSOR, HANDLE, (HTCLIENT | (WM_MOUSEMOVE as usize) << 16) as isize);
            let (keys, at) = mouse_state();
            post(WM_MOUSEMOVE, keys, at);
        }
        _ => {}
    }
}

/// `RAWINPUTDEVICE`.
#[repr(C)]
struct Device {
    page: u16,
    usage: u16,
    flags: u32,
    target: Hwnd,
}

/// The mouse and the keyboard, for the window. They send only while it has the focus.
///
/// # Safety
/// `devices` is null or `count` devices.
unsafe extern "win64" fn RegisterRawInputDevices(devices: *const Device, count: u32, size: u32) -> Bool {
    const RIDEV_DEVNOTIFY: u32 = 0x2000;
    if devices.is_null() || count == 0 || size as usize != size_of::<Device>() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    // SAFETY: the caller's promise.
    let devices = unsafe { std::slice::from_raw_parts(devices, count as usize) };
    let mut kinds = 0;
    for device in devices {
        // No word comes of a device added or removed: there is always one of each.
        let known = device.flags & !RIDEV_DEVNOTIFY == 0 && device.target == HANDLE;
        kinds |= match (device.page, device.usage) {
            (1, 2) if known => 1 << MOUSE,
            (1, 6) if known => 1 << KEYBOARD,
            _ => return fail(ERROR_NOT_SUPPORTED, FALSE),
        };
    }
    RAW_FROM.fetch_or(kinds, Ordering::Relaxed);
    TRUE
}

/// # Safety
/// `size` is null or writable; `data` is null or has as many bytes as it says.
unsafe extern "win64" fn GetRawInputData(
    handle: isize,
    command: u32,
    data: *mut c_void,
    size: *mut u32,
    header: u32,
) -> u32 {
    const RID_INPUT: u32 = 0x1000_0003;
    const ERROR_INVALID_HANDLE: u32 = 6;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const FAILED: u32 = u32::MAX;
    if size.is_null() || command != RID_INPUT || header != HEADER {
        return fail(ERROR_INVALID_PARAMETER, FAILED);
    }
    let raw = {
        let held = locked(&HELD);
        let back = usize::try_from(held.last - handle).ok();
        back.and_then(|back| held.raw.iter().rev().nth(back).copied())
    };
    let Some(raw) = raw else { return fail(ERROR_INVALID_HANDLE, FAILED) };
    // SAFETY: not null; the caller's promise.
    let room = unsafe { size.replace(raw.size) };
    if data.is_null() {
        return 0;
    }
    if room < raw.size {
        return fail(ERROR_INSUFFICIENT_BUFFER, FAILED);
    }
    // SAFETY: `data` has the room, and `raw` is at least that long.
    unsafe { std::ptr::copy_nonoverlapping((&raw const raw).cast::<u8>(), data.cast(), raw.size as usize) };
    raw.size
}

/// Whether the key is down, as far as the window was told. Not whether it was since the last call.
extern "win64" fn GetAsyncKeyState(vk: i32) -> i16 {
    const DOWN: i16 = i16::MIN;
    let (Some(window), Ok(vk)) = (window(), u8::try_from(vk)) else { return 0 };
    let native = &window.native;
    let down = match vk {
        1 => native.button_down(Button::Left),
        2 => native.button_down(Button::Right),
        4 => native.button_down(Button::Middle),
        5 => native.button_down(Button::X1),
        6 => native.button_down(Button::X2),
        VK_SHIFT..=VK_MENU => {
            let left = SIDED.start() + 2 * (vk - VK_SHIFT);
            native.key_down(left) || native.key_down(left + 1)
        }
        _ => native.key_down(vk),
    };
    if down { DOWN } else { 0 }
}

/// A US keyboard's scan code for a virtual key: the window names keys by their place, whatever the layout.
extern "win64" fn MapVirtualKeyW(code: u32, map: u32) -> u32 {
    const VK_TO_SCAN_EX: u32 = 4;
    match u8::try_from(code) {
        Ok(vk @ VK_SHIFT..=VK_MENU) if map == VK_TO_SCAN_EX => {
            yeet_window::scan_code(SIDED.start() + 2 * (vk - VK_SHIFT))
        }
        Ok(vk) if map == VK_TO_SCAN_EX => yeet_window::scan_code(vk),
        _ => 0,
    }
}

// ---- the pointer

/// Only while it is over the window: nobody tells where else it is.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn GetCursorPos(out: *mut Point) -> Bool {
    const ERROR_ACCESS_DENIED: u32 = 5;
    let at = window().and_then(|w| w.native.pointer()).map(|(x, y)| Point { x, y });
    // SAFETY: the caller's promise.
    unsafe { answer(out, at.ok_or(ERROR_ACCESS_DENIED)) }
}

/// The client area's corner is the screen's.
extern "win64" fn ClientToScreen(handle: Hwnd, point: *mut Point) -> Bool {
    match of(handle) {
        Ok(_) if point.is_null() => fail(ERROR_INVALID_PARAMETER, FALSE),
        Ok(_) => TRUE,
        Err(code) => fail(code, FALSE),
    }
}

extern "win64" fn ScreenToClient(handle: Hwnd, point: *mut Point) -> Bool {
    ClientToScreen(handle, point)
}

/// The window, for a place in it while the pointer is over it.
extern "win64" fn WindowFromPoint(at: Point) -> Hwnd {
    let inside = |w: &&Window| {
        let (width, height) = w.native.client_size();
        w.native.pointer().is_some() && (0..width as i32).contains(&at.x) && (0..height as i32).contains(&at.y)
    };
    window().filter(inside).map_or(0, |_| HANDLE)
}

/// No window has children.
extern "win64" fn IsChild(_parent: Hwnd, _window: Hwnd) -> Bool {
    FALSE
}

static CURSOR: Mutex<usize> = Mutex::new(ARROW);

/// The arrow or none. It holds on every thread until it is changed.
pub(crate) extern "win64" fn SetCursor(cursor: usize) -> usize {
    let mut now = locked(&CURSOR);
    if *now != cursor
        && let Some(window) = window()
    {
        window.native.show_cursor(cursor != 0);
    }
    std::mem::replace(&mut now, cursor)
}

static LOCKED: Mutex<bool> = Mutex::new(false);

/// Any rectangle holds the pointer where it is, null lets it go. The callers clip it (to one pixel, or to
/// the client area) while the mouse turns the camera, and then read only how far it moved.
///
/// # Safety
/// `to` is null or a rectangle.
unsafe extern "win64" fn ClipCursor(to: *const Rect) -> Bool {
    // SAFETY: the caller's promise.
    let lock = match unsafe { to.as_ref() } {
        None => false,
        Some(r) if r.right > r.left && r.bottom > r.top => true,
        Some(_) => return fail(ERROR_INVALID_PARAMETER, FALSE),
    };
    let Some(window) = window() else { return if lock { fail(ERROR_NOT_SUPPORTED, FALSE) } else { TRUE } };
    let mut locked = locked(&LOCKED);
    if *locked != lock {
        *locked = lock;
        window.native.lock_pointer(lock);
    }
    TRUE
}

pub(crate) fn export(function: &str) -> Option<usize> {
    functions!(function;
        RegisterRawInputDevices, GetRawInputData, GetAsyncKeyState, MapVirtualKeyW, GetCursorPos, ClientToScreen,
        ScreenToClient, WindowFromPoint, IsChild, SetCursor, ClipCursor,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::posted;

    fn body(handle: isize) -> (u32, [u32; 6]) {
        let mut raw = Raw { kind: 9, size: 0, device: 9, wparam: 9, body: [0; 6] };
        let mut size = 0;
        let data = (&raw mut raw).cast();
        // SAFETY: `raw` has the bytes `size` says.
        unsafe {
            assert_eq!(GetRawInputData(handle, 0x1000_0003, data, &mut size, HEADER), u32::MAX);
            assert_eq!(GetRawInputData(handle, 0x1000_0003, std::ptr::null_mut(), &mut size, HEADER), 0);
            assert_eq!(GetRawInputData(handle, 0x1000_0003, data, &mut size, HEADER), size);
        }
        assert_eq!((raw.size, raw.device, raw.wparam), (size, 0, 0));
        (raw.kind, raw.body)
    }

    /// Each message as (message, wparam, lparam), a raw one as (its flags and code, key, message).
    fn seen() -> Vec<(u32, usize, isize)> {
        posted()
            .into_iter()
            .map(|(message, wparam, lparam)| match message {
                WM_INPUT => {
                    let (kind, body) = body(lparam);
                    assert_eq!(kind, KEYBOARD);
                    (body[0], (body[1] >> 16) as usize, body[2] as isize)
                }
                _ => (message, wparam, lparam),
            })
            .collect()
    }

    #[test]
    fn events_become_the_messages_windows_sends() {
        key(b'W', 0x11, true);
        assert_eq!(seen(), [(WM_KEYDOWN, b'W'.into(), 0x11_0001)], "no raw input before it is asked for");
        RAW_FROM.store(0b11, Ordering::Relaxed);
        key(b'W', 0x11, false);
        assert_eq!(seen(), [(0x1_0011, b'W'.into(), 0x101), (WM_KEYUP, b'W'.into(), 0xC011_0001_u32 as i32 as isize)]);

        // Up arrow, an extended key.
        key(0x26, 0xE048, true);
        assert_eq!(seen(), [(0x2_0048, 0x26, 0x100), (WM_KEYDOWN, 0x26, 0x148_0001)]);

        // Alt+Enter, as window_pc.c reads it.
        key(0xA4, 0x38, true);
        key(0x0D, 0x1C, true);
        key(0xA4, 0x38, false);
        key(0x0D, 0x1C, false);
        let system = seen();
        assert_eq!(system[1], (WM_SYSKEYDOWN, 0x12, 0x2038_0001));
        assert_eq!(system[3], (WM_SYSKEYDOWN, 0x0D, 0x201C_0001));
        assert_eq!(system[5], (WM_SYSKEYUP, 0x12, 0xE038_0001_u32 as i32 as isize));
        assert_eq!(system[7].0, WM_KEYUP);

        // Pause: E1 1D, then 45.
        key(0x13, 0xE11D, true);
        assert_eq!(seen()[..2], [(0x4_001D, 0x13, 0x100), (0x45, 0x13, 0x100)]);

        locked(&HELD).pointer = (-3, 5);
        key(0xA1, 0x36, true);
        posted();
        button(Button::X2, true);
        let pressed = posted();
        assert_eq!(body(pressed[0].2), (MOUSE, [0, 0x100, 0, 0, 0, 0]));
        assert_eq!(pressed[1], (WM_XBUTTONDOWN, 0x2_0044, 0x5_FFFD));
        button(Button::X2, false);
        let released = posted();
        assert_eq!(body(released[0].2), (MOUSE, [0, 0x200, 0, 0, 0, 0]));
        assert_eq!(released[1], (WM_XBUTTONDOWN + 1, 0x2_0004, 0x5_FFFD));
        mouse_raw(0x400, -120, (0, 0));
        mouse_raw(0, 0, (-7, 9));
        let moved = posted();
        assert_eq!(body(moved[0].2).1, [0, 0xFF88_0400, 0, 0, 0, 0]);
        assert_eq!(body(moved[1].2).1, [0, 0, 0, -7_i32 as u32, 9, 0]);

        // SAFETY: no data is written.
        let old = unsafe { GetRawInputData(0, 0x1000_0003, std::ptr::null_mut(), &mut 0, HEADER) };
        assert_eq!(old, u32::MAX);
    }
}
