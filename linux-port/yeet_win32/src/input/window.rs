//! The window's side: the message hook, focus, and who has the mouse. Everything here runs on the
//! window's thread but `set_capture`, `pad_gesture` and `latch`, so what is shared is atomic, and the hub's lock
//! is never taken here.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};

use super::host::{self, Hwnd, Point, Raw, Rect};
use super::settings::KeysPad;
use super::{Input, mouse};
use crate::sys::locked;

pub const WHEEL_DELTA: i32 = 120;

/// Window messages.
pub mod wm {
    pub const NULL: u32 = 0x0000;
    pub const DESTROY: u32 = 0x0002;
    pub const MOVE: u32 = 0x0003;
    pub const SIZE: u32 = 0x0005;
    pub const ACTIVATE: u32 = 0x0006;
    pub const SETFOCUS: u32 = 0x0007;
    pub const KILLFOCUS: u32 = 0x0008;
    pub const CLOSE: u32 = 0x0010;
    pub const ACTIVATEAPP: u32 = 0x001C;
    pub const SETCURSOR: u32 = 0x0020;
    pub const DISPLAYCHANGE: u32 = 0x007E;
    pub const INPUT: u32 = 0x00FF;
    pub const KEYDOWN: u32 = 0x0100;
    pub const SYSKEYDOWN: u32 = 0x0104;
    pub const MOUSEMOVE: u32 = 0x0200;
    pub const LBUTTONDOWN: u32 = 0x0201;
    pub const LBUTTONUP: u32 = 0x0202;
    pub const RBUTTONDOWN: u32 = 0x0204;
    pub const RBUTTONUP: u32 = 0x0205;
    pub const MBUTTONDOWN: u32 = 0x0207;
    pub const MBUTTONUP: u32 = 0x0208;
    pub const MOUSEWHEEL: u32 = 0x020A;
    pub const XBUTTONDOWN: u32 = 0x020B;
    pub const DPICHANGED: u32 = 0x02E0;
}
const HTCLIENT: u16 = 1;
const SIZE_MINIMIZED: usize = 1;

pub fn low(v: usize) -> u16 {
    v as u16
}
pub fn high(v: usize) -> u16 {
    (v >> 16) as u16
}

/// The client area's width and height, if it has any.
pub fn client_size(window: Hwnd) -> Option<(i32, i32)> {
    host::client_rect(window).map(|r| (r.right, r.bottom)).filter(|&(w, h)| w > 0 && h > 0)
}

pub struct Window {
    /// The title's window, once its first message came; 0 before.
    handle: AtomicUsize,
    /// The thread its messages run on.
    thread: AtomicU32,
    /// The mouse is taken now.
    captured: AtomicBool,
    /// The title wants mouse look: take the mouse on a click.
    wanted: AtomicBool,
    /// Let go by a focus loss: take back on focus gain.
    retake: AtomicBool,
    /// Let go for a menu: take back when it closes.
    menu_retake: AtomicBool,
    /// The title's weapon wheel is shown.
    pub wheel_open: AtomicBool,
    /// A pad gesture waits for the window's thread.
    gesture: AtomicBool,
    /// Where the pad hid the pointer; only the window's thread uses it.
    hidden_at: Mutex<Option<Point>>,
}

impl Default for Window {
    fn default() -> Self {
        Window {
            handle: AtomicUsize::new(0),
            thread: AtomicU32::new(0),
            captured: AtomicBool::new(false),
            wanted: AtomicBool::new(true),
            retake: AtomicBool::new(false),
            menu_retake: AtomicBool::new(false),
            wheel_open: AtomicBool::new(false),
            gesture: AtomicBool::new(false),
            hidden_at: Mutex::new(None),
        }
    }
}

impl Window {
    pub fn handle(&self) -> Hwnd {
        self.handle.load(SeqCst)
    }
    pub fn captured(&self) -> bool {
        self.captured.load(SeqCst)
    }
    fn on_its_thread(&self) -> bool {
        host::thread_id() == self.thread.load(SeqCst)
    }
    /// The cursor's shape for the capture state, on the window thread (SetCursor is per thread).
    fn show_cursor(&self) {
        host::show_cursor(!self.captured());
    }
}

/// Holds the cursor on one pixel at the client centre (relative look comes from raw input, so it
/// never stalls at a window edge: larp mouse.rs:12, notes/window.md "For input"), or lets it go.
fn clip(window: Hwnd, take: bool) {
    let Some(r) = host::client_rect(window).filter(|_| take) else {
        return host::clip_cursor(None);
    };
    let centre = Point { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
    if let Some(Point { x, y }) = host::client_to_screen(window, centre) {
        host::clip_cursor(Some(Rect { left: x, top: y, right: x + 1, bottom: y + 1 }));
    }
}

fn over_client(window: Hwnd, p: Point) -> bool {
    host::is_under(window, p)
        && host::client_rect(window)
            .zip(host::screen_to_client(window, p))
            .is_some_and(|(client, p)| client.contains(p))
}

impl Input {
    fn take_mouse(&self, window: Hwnd, take: bool) {
        self.window.captured.store(take, SeqCst);
        if !take {
            locked(&self.look).clear();
        }
        clip(window, take);
        if self.window.on_its_thread() {
            self.window.show_cursor();
        } else if window != 0 {
            host::post_null(window); // the hook sets the cursor on its own thread
        }
    }

    /// Every key and button up, on focus loss and on focus gain alike (no key-up comes for a key
    /// held while the focus changes, Alt of Alt+Tab included); the real state comes from the next
    /// WM_INPUT. Loss lets the mouse go; gain takes it back if a loss let it go (a pad player never
    /// clicks for it: larp mouse.rs:290). Twice for one change is harmless.
    pub fn on_focus(&self, window: Hwnd, gained: bool) {
        let state = &self.window;
        locked(&self.keys).reset();
        locked(&self.mouse).reset();
        if !gained {
            if state.captured.swap(false, SeqCst) {
                state.retake.store(true, SeqCst);
            }
            locked(&self.look).clear();
            self.map.focus_lost();
            host::clip_cursor(None);
            if state.on_its_thread() {
                state.show_cursor();
            }
            return;
        }
        if window != 0 && state.on_its_thread() {
            host::register_raw(window); // larp mouse.rs:3941
        }
        if state.retake.swap(false, SeqCst) && state.wanted.load(SeqCst) {
            self.take_mouse(window, true);
        }
    }

    /// `input_pc_set_capture`. Only a change does something. Clearing lets the mouse go and
    /// remembers whether it was taken (or let go by a focus loss, to be taken back); setting takes
    /// it back then, at once if the window has focus, else on focus gain. A mouse never taken stays
    /// free until a click.
    pub fn set_capture(&self, wanted: bool) {
        let state = &self.window;
        if state.wanted.swap(wanted, SeqCst) == wanted {
            return;
        }
        let window = state.handle();
        if !wanted {
            let retake = state.retake.swap(false, SeqCst);
            let captured = state.captured();
            state.menu_retake.store(retake || captured, SeqCst);
            if captured {
                self.take_mouse(window, false);
            }
        } else if state.menu_retake.swap(false, SeqCst) {
            if window != 0 && host::has_focus() {
                self.take_mouse(window, true);
            } else {
                state.retake.store(true, SeqCst);
            }
        }
    }

    /// `input_pc_set_hud`. The open map lets the mouse go for its own cursor (larp connection.rs,
    /// mapmouse.rs); wheel-only keeps it.
    pub fn set_hud(&self, menu_open: bool, wheel_open: bool) {
        self.window.wheel_open.store(wheel_open, SeqCst);
        self.set_capture(!menu_open && !self.map.frees_mouse());
    }

    /// A real pad's press while the mouse is free (a menu, the map) and the keys are in auto mode
    /// hides the pointer over the client area for as long as it stays where it was; moving the
    /// mouse, a click, a key or a focus change shows it again (larp mouse/pad_cursor.rs). The pad
    /// poll asks; the window thread hides.
    pub fn pad_gesture(&self) {
        let window = self.window.handle();
        let set = &self.settings;
        if !set.pad_hides_cursor
            || set.keys_pad != KeysPad::Auto
            || self.window.captured()
            || window == 0
        {
            return;
        }
        if !self.window.gesture.swap(true, SeqCst) {
            host::post_null(window);
        }
    }

    /// The window thread's part: true if the message is consumed (WM_SETCURSOR while hidden).
    fn pointer(&self, window: Hwnd, message: u32, wparam: usize, lparam: isize) -> bool {
        let state = &self.window;
        match message {
            wm::NULL => {
                if state.gesture.swap(false, SeqCst)
                    && !state.captured()
                    && host::has_focus()
                    && let Some(at) = host::cursor_pos()
                    && over_client(window, at)
                {
                    *locked(&state.hidden_at) = Some(at);
                    host::show_cursor(false);
                }
            }
            wm::SETCURSOR | wm::MOUSEMOVE => {
                let hidden_at = *locked(&state.hidden_at);
                if hidden_at.is_none() {
                    return false;
                }
                if state.captured() || host::cursor_pos() != hidden_at {
                    // Moved: DefWindowProc shows the class's arrow.
                    *locked(&state.hidden_at) = None;
                } else if message == wm::SETCURSOR && low(lparam as usize) == HTCLIENT {
                    host::show_cursor(false);
                    return true;
                }
            }
            wm::ACTIVATE if low(wparam) != 0 => {}
            wm::ACTIVATE
            | wm::KILLFOCUS
            | wm::DESTROY
            | wm::LBUTTONDOWN
            | wm::RBUTTONDOWN
            | wm::MBUTTONDOWN
            | wm::XBUTTONDOWN
            | wm::MOUSEWHEEL
            | wm::KEYDOWN
            | wm::SYSKEYDOWN => *locked(&state.hidden_at) = None,
            _ => {}
        }
        false
    }

    fn raw_input(&self, raw: Raw) {
        match raw {
            Raw::Keyboard(key) => locked(&self.keys).raw(&key, host::now_us()),
            Raw::Mouse(m) => {
                let taken = self.window.captured();
                let motion = mouse::motion(&m);
                if mouse::deliberate(&m) {
                    self.last.used(super::prompts::Device::Keys);
                }
                if taken {
                    locked(&self.look).add(motion.0, motion.1, false, host::now_us());
                }
                let mut mouse = locked(&self.mouse);
                if taken {
                    mouse.stick_add(motion, false);
                }
                mouse.raw(&m, taken);
            }
        }
    }

    /// Runs on the window thread before the window's own handling. True: the message is consumed,
    /// with TRUE for its result; only WM_SETCURSOR over the client area while the mouse is taken or
    /// hidden. Everything else goes on (WM_INPUT to DefWindowProc, which frees its data).
    pub fn message(&self, window: Hwnd, message: u32, wparam: usize, lparam: isize) -> bool {
        let state = &self.window;
        if state.handle() != window {
            // The first message: raw input goes to this window from now on.
            state.thread.store(host::thread_id(), SeqCst);
            state.handle.store(window, SeqCst);
            host::register_raw(window);
        }
        if self.pointer(window, message, wparam, lparam) {
            return true;
        }
        if !state.captured() && self.map.frees_mouse() {
            self.map.message(window, message, wparam, lparam);
        }
        match message {
            wm::ACTIVATE => self.on_focus(window, low(wparam) != 0),
            wm::ACTIVATEAPP => self.on_focus(window, wparam != 0),
            wm::SETFOCUS => self.on_focus(window, true),
            wm::KILLFOCUS => self.on_focus(window, false),
            wm::INPUT => {
                if host::has_focus()
                    && let Some(raw) = host::raw_input(lparam)
                {
                    self.raw_input(raw);
                }
            }
            // A click in the client area takes the mouse (larp mouse.rs:8).
            wm::LBUTTONDOWN => {
                if state.wanted.load(SeqCst) && !state.captured() && host::has_focus() {
                    self.take_mouse(window, true);
                }
            }
            wm::SIZE if wparam == SIZE_MINIMIZED => self.on_focus(window, false),
            wm::SIZE | wm::MOVE | wm::DPICHANGED | wm::DISPLAYCHANGE => {
                if state.captured() {
                    clip(window, true);
                }
            }
            // Let go before the window's close handling.
            wm::CLOSE | wm::DESTROY => {
                state.retake.store(false, SeqCst);
                self.take_mouse(window, false);
            }
            // take_mouse from another thread.
            wm::NULL => state.show_cursor(),
            // Taken, or the map draws its own cursor (larp mapmouse.rs on_set_cursor).
            wm::SETCURSOR
                if (state.captured() || self.map.frees_mouse())
                    && low(lparam as usize) == HTCLIENT =>
            {
                host::show_cursor(false);
                return true;
            }
            _ => {}
        }
        false
    }

    /// `input_pc_mouse_latch`: the mouse for this input update.
    pub fn latch(&self) -> mouse::MouseFrame {
        let window = self.window.handle();
        let focused = window != 0 && host::has_focus();
        let was = locked(&self.latched_focus).replace(focused);
        if was.is_some_and(|was| was != focused) {
            self.on_focus(window, focused); // a missed message
        }
        let mut frame = {
            let mut mouse = locked(&self.mouse);
            if !focused {
                mouse.reset();
            }
            mouse.frame()
        };
        frame.present = focused;
        frame.captured = focused && self.window.captured();
        if frame.captured {
            clip(window, true); // Windows drops the clip on some events (larp keep_clipped)
            (frame.x, frame.y) = (0.5, 0.5); // held at the client centre
        } else if focused
            && let Some(at) = host::cursor_pos().and_then(|p| host::screen_to_client(window, p))
            && let Some((w, h)) = client_size(window)
        {
            (frame.x, frame.y) = (at.x as f32 / w as f32, at.y as f32 / h as f32);
        }
        frame
    }
}
