//! The world map's mouse (larp mapmouse.rs, its default: not direct actions). The title side
//! (map_handler_cam_get, src/input/142324020_*.c, on the map's own thread) tells `seen` when the map
//! is open and applies `take` there. Here: the window's mouse messages while the map is open and the
//! mouse free (`message`, window thread), and the clicks' pad presses (`pad`, the pad poll).
//!
//! The lock is never held while taking another or while asking the system, which may run the window's
//! messages.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::gameinput::{A, B, LEFT_SHOULDER, PadState, RIGHT_SHOULDER, X};
use super::host;
use super::keys::vk;
use super::settings::{MapMode, Settings};
use super::window::{WHEEL_DELTA, client_size, high, low, wm};
use crate::sys::locked;

/// larp MAP_UPDATE_STALE_US: open while it updated this recently.
const STALE_US: u64 = 250_000;
/// larp MAP_DRAG_THRESHOLD_SQ, client pixels squared.
const DRAG_SQ: i64 = 16;
/// larp MAP_CURSOR_ACTIVATE_SQ: motion that gives the mouse the cursor.
const ACTIVATE_SQ: i64 = 4;
// A click's press is held at least this long and for 2 polls (larp PULSE_*).
const PULSE_MIN_US: u64 = 60_000;
const PULSE_MIN_POLLS: u32 = 2;
const PULSE_MAX_US: u64 = 150_000;
/// Without a window.
const SCRIPT_CLIENT: (i32, i32) = (1920, 1080);

/// `InputPcMapInput` of src/input/input_pc.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MapInput {
    pub cursor: bool,
    pub x: f32,
    pub y: f32,
    pub drag: bool,
    pub from_x: f32,
    pub from_y: f32,
    pub to_x: f32,
    pub to_y: f32,
    pub drag_dx: i32,
    pub drag_dy: i32,
    pub wheel: i32,
    pub drag_sens: f32,
    pub drag_invert: bool,
}

const _: () = assert!(size_of::<MapInput>() == 52);

type Pixel = (i32, i32);
/// 0..1 of the client area.
type Place = (f32, f32);

/// What a click presses.
#[derive(Clone, Copy)]
enum Press {
    A,
    B,
    X,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
}

#[derive(Clone, Copy)]
struct Pulse {
    since: u64,
    polls: u32,
}

/// A button held on the map (larp Held): where it went down, or was last seen in a drag.
#[derive(Clone, Copy)]
struct Held {
    dragged: bool,
    at: Pixel,
    place: Place,
}

/// larp DragStep.
#[derive(Clone, Copy)]
struct Drag {
    from: Place,
    to: Place,
    by: Pixel,
}

/// The mouse's own state on the map (larp Ui).
#[derive(Default)]
struct Ui {
    on_map: bool,
    seen: Option<Pixel>,
    /// Left, middle.
    held: [Option<Held>; 2],
    /// Left, right, middle: held as the map opened, theirs until let go.
    swallow: [bool; 3],
    pulses: [Option<Pulse>; 7],
}

const LEFT: u32 = 0;
const RIGHT: u32 = 1;
const MIDDLE: u32 = 2;
const X1: u32 = 3;
const X2: u32 = 4;
/// No button we know: it still follows the map's opening.
const NONE: u32 = 5;

#[derive(Default)]
struct State {
    /// The live map handler.
    handler: usize,
    /// The mouse has the map's cursor (larp CURSOR_ACTIVE), and where.
    cursor: bool,
    place: Place,
    drag: Option<Drag>,
    /// WHEEL_DELTA units waiting (zoom).
    wheel: i32,
    /// A pad was used: start the mouse's state over.
    pad_reset: bool,
    ui: Ui,
    /// The script's pointer.
    script: Pixel,
}

impl State {
    /// larp Ui::new, keeping `on_map` if asked.
    fn reset(&mut self, keep_on_map: bool) {
        self.ui = Ui { on_map: keep_on_map && self.ui.on_map, ..Default::default() };
        self.pad_reset = false;
    }

    /// larp discard_map_inputs: nothing waiting and no button or cursor kept.
    fn discard(&mut self) {
        self.reset(false);
        self.cursor = false;
        self.drag = None;
        self.wheel = 0;
    }

    fn push(&mut self, press: Press) {
        self.ui.pulses[press as usize] = Some(Pulse { since: host::now_us(), polls: 0 });
    }

    fn cursor_at(&mut self, (x, y): Place) {
        self.place = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
        self.cursor = true;
    }

    /// larp WM_MOUSEMOVE, Ui::moved and accumulate_drag.
    fn moved(&mut self, at: Pixel, place: Place) {
        let far = |a: Pixel, b: Pixel| {
            let (dx, dy) = (i64::from(a.0) - i64::from(b.0), i64::from(a.1) - i64::from(b.1));
            dx * dx + dy * dy
        };
        let mut moved = false;
        match self.ui.seen {
            Some(seen) if far(at, seen) < ACTIVATE_SQ => {}
            seen => {
                moved = seen.is_some();
                self.ui.seen = Some(at);
            }
        }
        if !self.cursor && !moved && self.ui.held.iter().all(Option::is_none) {
            return;
        }
        self.cursor_at(place);
        let place = self.place;
        let mut step = None; // one moves it
        for held in self.ui.held.iter_mut().flatten() {
            held.dragged |= far(at, held.at) >= DRAG_SQ;
            if held.dragged {
                step = step.or(Some((held.place, (at.0 - held.at.0, at.1 - held.at.1))));
                held.at = at;
                held.place = place;
            }
        }
        let Some((from, by)) = step.filter(|&(_, by)| by != (0, 0)) else { return };
        let drag = self.drag.get_or_insert(Drag { from, to: place, by: (0, 0) });
        drag.to = place;
        drag.by = (drag.by.0.wrapping_add(by.0), drag.by.1.wrapping_add(by.1));
    }

    /// larp on_message. Buttons as the script numbers them.
    fn button(&mut self, button: u32, down: bool, at: Pixel, place: Place) {
        match button {
            LEFT | MIDDLE => {
                let (held, press) =
                    if button == LEFT { (0, Press::A) } else { (1, Press::X) };
                if down {
                    self.cursor_at(place);
                    if !self.ui.swallow[button as usize] {
                        self.ui.held[held] = Some(Held { dragged: false, at, place: self.place });
                    }
                } else {
                    self.ui.swallow[button as usize] = false;
                    // A click (no drag), at the cursor.
                    if self.ui.held[held].take().is_some_and(|h| !h.dragged) {
                        self.push(press);
                    }
                }
            }
            RIGHT if down => {
                if !self.ui.swallow[RIGHT as usize] {
                    self.push(Press::B);
                }
            }
            RIGHT => self.ui.swallow[RIGHT as usize] = false,
            X1 if down => self.push(Press::LeftShoulder),
            X2 if down => self.push(Press::RightShoulder),
            _ => {}
        }
    }

    fn wheel(&mut self, delta: i32) {
        const MOST: i32 = 12 * WHEEL_DELTA;
        self.cursor = true; // larp: the wheel zooms around the mouse's place
        self.wheel = (self.wheel + delta).clamp(-MOST, MOST);
    }
}

pub struct Map {
    pub mode: MapMode,
    drag_sens: f32,
    drag_invert: bool,
    wheel_invert: bool,
    /// The last open update, 0: shut.
    open_us: AtomicU64,
    state: Mutex<State>,
}

impl Map {
    pub fn new(set: &Settings) -> Map {
        Map {
            mode: set.map,
            drag_sens: set.map_drag_sens,
            drag_invert: set.map_drag_invert,
            wheel_invert: set.map_wheel_invert,
            open_us: AtomicU64::new(0),
            state: Mutex::default(),
        }
    }

    pub fn open(&self) -> bool {
        let last = self.open_us.load(Ordering::SeqCst);
        last != 0 && self.mode != MapMode::Off && host::now_us().saturating_sub(last) <= STALE_US
    }

    /// The map lets the mouse go: open, and not wheel-only.
    pub fn frees_mouse(&self) -> bool {
        self.mode == MapMode::Full && self.open()
    }

    /// larp active_ui / Ui::sync: follows the map opening and shutting; the state while it is open.
    /// A map just opened starts without the mouse's cursor (a pad-opened map keeps its own).
    fn active(&self) -> Option<MutexGuard<'_, State>> {
        let open = self.open();
        let mut state = locked(&self.state);
        if state.ui.on_map != open {
            drop(state);
            let swallow =
                [vk::LBUTTON, vk::RBUTTON, vk::MBUTTON].map(|vk| open && host::key_down(vk));
            state = locked(&self.state);
            if state.ui.on_map != open {
                state.reset(false);
                state.ui.on_map = open;
                state.ui.swallow = swallow;
                state.cursor &= !open;
            }
        }
        open.then_some(state)
    }

    /// `input_pc_map_seen`.
    pub fn seen(&self, handler: usize, bound: bool, open: bool) -> bool {
        if self.mode == MapMode::Off {
            return false;
        }
        let mut state = locked(&self.state);
        // larp observe_map_handler / map_unbind: only the live handler's going counts.
        if !bound && state.handler != handler {
            return false;
        }
        if !bound || !open || state.handler != handler {
            self.open_us.store(0, Ordering::SeqCst);
            state.discard();
            state.handler = if bound { handler } else { 0 };
        }
        if !bound || !open {
            return false;
        }
        let was = self.open_us.swap(host::now_us().max(1), Ordering::SeqCst);
        drop(state);
        if was == 0 {
            host::debug_line(if self.mode == MapMode::Wheel {
                "input: the world map is open (mouse wheel: LT / RT)"
            } else {
                "input: the world map is open (mouse cursor, click, drag, wheel)"
            });
        }
        true
    }

    /// `input_pc_map_take`: false if there is nothing to apply.
    pub fn take(&self) -> (MapInput, bool) {
        let mut out = MapInput {
            drag_sens: self.drag_sens,
            drag_invert: self.drag_invert,
            ..Default::default()
        };
        let mut state = locked(&self.state);
        let wheel = std::mem::take(&mut state.wheel);
        if self.mode == MapMode::Full {
            out.cursor = state.cursor;
            (out.x, out.y) = state.place;
            if let Some(Drag { from, to, by }) = state.drag.take() {
                out.drag = true;
                (out.from_x, out.from_y) = from;
                (out.to_x, out.to_y) = to;
                (out.drag_dx, out.drag_dy) = by;
            }
            out.wheel = wheel;
        }
        (out, out.cursor || out.drag || out.wheel != 0)
    }

    fn turned(&self, wheel: i32) -> i32 {
        if self.wheel_invert { -wheel } else { wheel }
    }

    /// The window's mouse messages while the map is open and the mouse free (window thread). The
    /// picture fills the client area (the swap chain stretches to it, notes/window.md), so a client
    /// pixel's share of the client is its share of the map. Nothing is consumed: the messages go on.
    pub fn message(&self, window: host::Hwnd, message: u32, wparam: usize, lparam: isize) {
        let button = match message {
            wm::MOUSEMOVE | wm::MOUSEWHEEL => None,
            wm::LBUTTONDOWN => Some((LEFT, true)),
            wm::LBUTTONUP => Some((LEFT, false)),
            wm::RBUTTONDOWN => Some((RIGHT, true)),
            wm::RBUTTONUP => Some((RIGHT, false)),
            wm::MBUTTONDOWN => Some((MIDDLE, true)),
            wm::MBUTTONUP => Some((MIDDLE, false)),
            wm::XBUTTONDOWN => match high(wparam) {
                1 => Some((X1, true)),
                2 => Some((X2, true)),
                _ => Some((NONE, true)),
            },
            _ => return,
        };
        let Some(client) = client_size(window) else { return };
        let Some(mut state) = self.active() else { return };
        let at = (i32::from(low(lparam as usize) as i16), i32::from(high(lparam as usize) as i16));
        let place = share(at, client);
        if message == wm::MOUSEWHEEL {
            state.wheel(self.turned((high(wparam) as i16).into()));
        } else if let Some((button, down)) = button {
            state.button(button, down, at, place);
        } else {
            // A button let go outside the window sent no up (larp Ui::drop_released). MK_LBUTTON,
            // MK_RBUTTON, MK_MBUTTON.
            for (i, mask) in [0x01, 0x02, 0x10].into_iter().enumerate() {
                if wparam & mask == 0 {
                    state.ui.swallow[i] = false;
                }
            }
            for (i, mask) in [0x01, 0x10].into_iter().enumerate() {
                if wparam & mask == 0 {
                    state.ui.held[i] = None;
                }
            }
            state.moved(at, place);
        }
    }

    fn scripted(&self) -> Option<MutexGuard<'_, State>> {
        if self.mode == MapMode::Full { self.active() } else { None }
    }

    // The script's map steps (the pad poll's thread): the same as the messages.

    pub fn script_cursor(&self, window: host::Hwnd, place: Place) {
        let (w, h) = client_size(window).unwrap_or(SCRIPT_CLIENT);
        let at = ((place.0 * w as f32) as i32, (place.1 * h as f32) as i32);
        locked(&self.state).script = at;
        if let Some(mut state) = self.scripted() {
            state.moved(at, place);
        }
    }

    pub fn script_button(&self, window: host::Hwnd, button: u32, down: bool) {
        let client = client_size(window).unwrap_or(SCRIPT_CLIENT);
        if let Some(mut state) = self.scripted() {
            let at = state.script;
            state.button(button, down, at, share(at, client));
        }
    }

    pub fn script_wheel(&self, notches: i32) {
        if let Some(mut state) = self.scripted() {
            state.wheel(self.turned(notches * WHEEL_DELTA));
        }
    }

    /// With SCARLETT_MAP_MOUSE=wheel, on the open map: a turn presses RT (up, in) or LT (down, out),
    /// one press a poll that had notches (larp wheel_press), instead of the d-pad. False otherwise.
    pub fn wheel_presses(&self, notches: i32) -> bool {
        if self.mode != MapMode::Wheel {
            return false;
        }
        let Some(mut state) = self.active() else { return false };
        match self.turned(notches) {
            0 => {}
            1.. => state.push(Press::RightTrigger),
            _ => state.push(Press::LeftTrigger),
        }
        true
    }

    /// The clicks' presses for one pad reading (larp mapmouse.rs pad): buttons and triggers.
    pub fn pad(&self) -> PadState {
        const BUTTONS: [u32; 7] = [A, B, X, LEFT_SHOULDER, RIGHT_SHOULDER, 0, 0];
        let mut out = PadState::default();
        if self.mode == MapMode::Off {
            return out;
        }
        let now = host::now_us();
        {
            let mut state = locked(&self.state);
            if state.pad_reset {
                state.reset(true);
                state.drag = None;
            }
        }
        let Some(mut state) = self.active() else { return out };
        for (pulse, button) in state.ui.pulses.iter_mut().zip(BUTTONS) {
            let Some(p) = pulse else { continue };
            let age = now.saturating_sub(p.since);
            if age >= PULSE_MAX_US || (age >= PULSE_MIN_US && p.polls >= PULSE_MIN_POLLS) {
                *pulse = None;
                continue;
            }
            p.polls += 1;
            out.buttons |= button;
        }
        let on = |press: Press| state.ui.pulses[press as usize].map_or(0.0, |_| 1.0);
        out.left_trigger = on(Press::LeftTrigger);
        out.right_trigger = on(Press::RightTrigger);
        out
    }

    /// A real pad was used (larp on_pad_activity): the map's cursor goes back to the pad, and the
    /// mouse's state starts over at the next poll.
    pub fn pad_used(&self) {
        if self.mode == MapMode::Off || self.open_us.load(Ordering::SeqCst) == 0 {
            return;
        }
        let mut state = locked(&self.state);
        state.cursor = false;
        state.wheel = 0;
        state.pad_reset = true;
    }

    /// The window lost the focus: no button-up messages are coming (larp on_focus_lost).
    pub fn focus_lost(&self) {
        let mut state = locked(&self.state);
        state.reset(true);
        state.drag = None;
        state.wheel = 0;
    }
}

fn share((x, y): Pixel, (w, h): (i32, i32)) -> Place {
    (x as f32 / w as f32, y as f32 / h as f32)
}
