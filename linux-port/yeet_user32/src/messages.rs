//! The window's messages. rust/yeet_window's thread only queues its events; the thread that made the
//! window turns them into messages in `GetMessageW`, so the procedure runs on that thread alone.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

use yeet_window::Event;

use crate::input::{self, HTCLIENT, SetCursor, WM_SETCURSOR};
use crate::window::{ARROW, HANDLE, Window, of, window};
use crate::{Bool, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, FALSE, Hwnd, Point, TRUE, fail, locked};

const WM_SIZE: u32 = 0x0005;
const WM_ACTIVATE: u32 = 0x0006;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_CLOSE: u32 = 0x0010;
const WM_QUIT: u32 = 0x0012;
const WM_ACTIVATEAPP: u32 = 0x001C;

/// `MSG`. `time` and `at` are 0.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Message {
    window: Hwnd,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    at: Point,
}
const _: () = assert!(size_of::<Message>() == 48);

struct Queue {
    events: VecDeque<Event>,
    /// What an event was made into, or was posted; given before the next event.
    posted: VecDeque<Message>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { events: VecDeque::new(), posted: VecDeque::new() });
static CAME: Condvar = Condvar::new();

/// On rust/yeet_window's thread, which has no TEB: nothing of port.dll may be called here.
pub(crate) fn queue(event: Event) {
    locked(&QUEUE).events.push_back(event);
    CAME.notify_one();
}

/// Asks the window to close, as its user does: port.dll then ends the title. From any thread, not from a
/// signal handler. False if there is no window.
pub fn close() -> bool {
    let there = window().is_some();
    if there {
        queue(Event::CloseRequested);
    }
    there
}

pub(crate) fn post(message: u32, wparam: usize, lparam: isize) {
    locked(&QUEUE).posted.push_back(Message { window: HANDLE, message, wparam, lparam, ..Default::default() });
    CAME.notify_one();
}

/// Takes the messages posted: number, wparam, lparam.
#[cfg(test)]
pub(crate) fn posted() -> Vec<(u32, usize, isize)> {
    locked(&QUEUE).posted.drain(..).map(|m| (m.message, m.wparam, m.lparam)).collect()
}

/// Calls the procedure now, as Windows does for a message that is sent, not posted. On the window's thread.
pub(crate) fn send(window: &Window, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the class's procedure, on the thread that made the window (`mine`).
    unsafe { (window.procedure)(HANDLE, message, wparam, lparam) }
}

fn take(window: &Window, event: Event) {
    const SIZE_RESTORED: usize = 0;
    const SIZE_MINIMIZED: usize = 1;
    let resized = |(width, height): (u32, u32)| {
        let size = (width & 0xFFFF | height << 16) as isize;
        send(window, WM_SIZE, SIZE_RESTORED, size);
    };
    input::take(window, event);
    match event {
        // While hidden the size is told on the way back.
        Event::Resized { width, height } if !window.native.hidden() => resized((width, height)),
        Event::Hidden(true) => _ = send(window, WM_SIZE, SIZE_MINIMIZED, 0),
        Event::Hidden(false) => resized(window.native.client_size()),
        Event::Focused(true) => {
            send(window, WM_ACTIVATEAPP, 1, 0);
            send(window, WM_ACTIVATE, 1, 0);
            send(window, WM_SETFOCUS, 0, 0);
        }
        Event::Focused(false) => {
            send(window, WM_ACTIVATE, 0, 0);
            send(window, WM_ACTIVATEAPP, 0, 0);
            send(window, WM_KILLFOCUS, 0, 0);
        }
        // Without its server the window is as good as closed.
        Event::CloseRequested | Event::ConnectionLost => post(WM_CLOSE, 0, 0),
        _ => {}
    }
}

/// The next message of `window`, on its thread.
fn next(window: &Window, wait: bool) -> Option<Message> {
    let mut queue = locked(&QUEUE);
    loop {
        if let Some(message) = queue.posted.pop_front() {
            return Some(message);
        }
        if let Some(event) = queue.events.pop_front() {
            drop(queue); // the procedure may post
            take(window, event);
            queue = locked(&QUEUE);
        } else if wait {
            queue = CAME.wait(queue).unwrap_or_else(|e| e.into_inner());
        } else {
            return None;
        }
    }
}

/// The window, if this is its thread.
fn mine() -> Option<&'static Window> {
    window().filter(|w| w.owner == std::thread::current().id())
}

/// For the window's thread, and every message. Any other thread would wait forever: it is refused.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn GetMessageW(out: *mut Message, of: Hwnd, first: u32, last: u32) -> Bool {
    let Some(window) = mine().filter(|_| (of, first, last) == (0, 0, 0)) else {
        return fail(ERROR_NOT_SUPPORTED, -1);
    };
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, -1);
    }
    let Some(message) = next(window, true) else { return -1 };
    // SAFETY: not null; the caller's promise.
    unsafe { out.write(message) };
    (message.message != WM_QUIT).into()
}

/// A thread without a window has no messages: nobody can post one to it.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn PeekMessageW(out: *mut Message, of: Hwnd, first: u32, last: u32, remove: u32) -> Bool {
    const PM_REMOVE: u32 = 1;
    let Some(window) = mine() else { return FALSE };
    if out.is_null() || (of, first, last, remove) != (0, 0, 0, PM_REMOVE) {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let Some(message) = next(window, false) else { return FALSE };
    // SAFETY: not null; the caller's promise.
    unsafe { out.write(message) };
    TRUE
}

/// # Safety
/// `message` is null or a `MSG`.
unsafe extern "win64" fn DispatchMessageW(message: *const Message) -> isize {
    // SAFETY: the caller's promise.
    let Some(message) = (unsafe { message.as_ref() }) else { return fail(ERROR_INVALID_PARAMETER, 0) };
    match mine() {
        Some(window) if message.window == HANDLE => send(window, message.message, message.wparam, message.lparam),
        _ => 0,
    }
}

/// No key becomes a character: nothing here reads text.
extern "win64" fn TranslateMessage(_message: *const Message) -> Bool {
    FALSE
}

extern "win64" fn PostMessageW(to: Hwnd, message: u32, wparam: usize, lparam: isize) -> Bool {
    if let Err(code) = of(to) {
        return fail(code, FALSE);
    }
    post(message, wparam, lparam);
    TRUE
}

/// Shows the arrow over the client area; what else the procedure leaves alone needs nothing done.
extern "win64" fn DefWindowProcW(_window: Hwnd, message: u32, _wparam: usize, lparam: isize) -> isize {
    if message == WM_SETCURSOR && lparam as usize & 0xFFFF == HTCLIENT {
        SetCursor(ARROW);
    }
    0
}

pub(crate) fn export(function: &str) -> Option<usize> {
    functions!(function;
        GetMessageW, PeekMessageW, DispatchMessageW, TranslateMessage, PostMessageW, DefWindowProcW,
    )
}
