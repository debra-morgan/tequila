//! What raw input says of the mouse, gathered for the title's mouse sources (a frame per input
//! update) and for the stand-in pad (only what was made while the mouse is taken).

use super::host::RawMouse;
use super::window::WHEEL_DELTA;

pub const RIGHT: u32 = 0x02;
pub const LEFT: u32 = 0x01;
pub const MIDDLE: u32 = 0x04;
pub const X1: u32 = 0x08;
pub const X2: u32 = 0x10;

const MOVE_ABSOLUTE: u16 = 0x01;
const WHEEL: u16 = 0x0400;

/// `InputPcMouseFrame` of src/input/input_pc.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MouseFrame {
    pub dx: f32,
    pub dy: f32,
    pub wheel: f32,
    pub buttons: u32,
    pub pressed: u32,
    pub released: u32,
    pub x: f32,
    pub y: f32,
    pub present: bool,
    pub captured: bool,
}

const _: () = assert!(size_of::<MouseFrame>() == 36);

/// Relative motion; tablets and remote desktop send places, which are none.
pub fn motion(m: &RawMouse) -> (i32, i32) {
    if m.flags & MOVE_ABSOLUTE != 0 { (0, 0) } else { (m.last_x, m.last_y) }
}

/// Whether the player means this: a button, the wheel, or motion a nudged desk does not make
/// (larp mouse.rs DELIBERATE_MOTION_COUNTS).
pub fn deliberate(m: &RawMouse) -> bool {
    const ANY_BUTTON_DOWN: u16 = 0x0155;
    let (dx, dy) = motion(m);
    m.button_flags & (ANY_BUTTON_DOWN | WHEEL) != 0
        || dx.saturating_abs().saturating_add(dy.saturating_abs()) >= 4
}

fn add((x, y): &mut (i32, i32), (dx, dy): (i32, i32)) {
    *x = x.wrapping_add(dx);
    *y = y.wrapping_add(dy);
}

#[derive(Default)]
pub struct Mouse {
    motion: (i32, i32),
    wheel: i32,
    buttons: u32,
    pressed: u32,
    released: u32,
    /// For the stand-in pad.
    pad_held: u32,
    pad_pressed: u32,
    pad_wheel: i32,
    /// Counts the right stick has not taken yet; some came from the script.
    stick: (i32, i32),
    scripted: bool,
}

impl Mouse {
    /// Everything up and still, but for the right stick's counts.
    pub fn reset(&mut self) {
        *self = Mouse {
            released: self.released | self.buttons,
            pressed: self.pressed,
            stick: self.stick,
            scripted: self.scripted,
            ..Default::default()
        };
    }

    pub fn raw(&mut self, m: &RawMouse, taken: bool) {
        add(&mut self.motion, motion(m));
        for i in 0..5 {
            let bit = 1 << i;
            if m.button_flags & (1 << (2 * i)) != 0 {
                self.buttons |= bit;
                self.pressed |= bit;
                if taken {
                    self.pad_held |= bit;
                    self.pad_pressed |= bit;
                }
            }
            if m.button_flags & (2 << (2 * i)) != 0 {
                self.buttons &= !bit;
                self.released |= bit;
                self.pad_held &= !bit;
            }
        }
        if m.button_flags & WHEEL != 0 {
            let turn = i32::from(m.button_data as i16);
            self.wheel = self.wheel.wrapping_add(turn);
            if taken {
                self.pad_wheel = self.pad_wheel.wrapping_add(turn);
            }
        }
    }

    pub fn stick_add(&mut self, by: (i32, i32), scripted: bool) {
        if by != (0, 0) {
            add(&mut self.stick, by);
            self.scripted |= scripted;
        }
    }

    /// The counts since the last call, and whether the script made some.
    pub fn stick_take(&mut self) -> ((f32, f32), bool) {
        let (dx, dy) = std::mem::take(&mut self.stick);
        ((dx as f32, dy as f32), std::mem::take(&mut self.scripted))
    }

    /// The mouse buttons held, or pressed since the last call and up again (as larp's
    /// polled_mouse_buttons), and whole wheel notches since the last call (up positive).
    pub fn pad_take(&mut self) -> (u32, i32) {
        let notches = self.pad_wheel / WHEEL_DELTA;
        self.pad_wheel -= notches * WHEEL_DELTA;
        (self.pad_held | std::mem::take(&mut self.pad_pressed), notches)
    }

    /// Motion, wheel and button edges since the last call.
    pub fn frame(&mut self) -> MouseFrame {
        let (dx, dy) = std::mem::take(&mut self.motion);
        MouseFrame {
            dx: dx as f32,
            dy: dy as f32,
            wheel: std::mem::take(&mut self.wheel) as f32 / WHEEL_DELTA as f32,
            buttons: self.buttons,
            pressed: std::mem::take(&mut self.pressed),
            released: std::mem::take(&mut self.released),
            ..Default::default()
        }
    }
}
