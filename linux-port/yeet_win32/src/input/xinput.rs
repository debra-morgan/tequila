//! XInput's types, from PengVIn's pengvin-win32 xinput.rs, and the one merged pad: every XInput pad
//! in one, driven by the pad used last, as larp's single logical device (larp
//! crates/larp-hle/src/modules/gameinput.rs:1620).
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::sync::atomic::{AtomicU32, Ordering};

use super::gameinput::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

pub const XUSER_MAX_COUNT: usize = 4;

pub const XINPUT_GAMEPAD_DPAD_UP: u16 = 0x0001;
pub const XINPUT_GAMEPAD_DPAD_DOWN: u16 = 0x0002;
pub const XINPUT_GAMEPAD_DPAD_LEFT: u16 = 0x0004;
pub const XINPUT_GAMEPAD_DPAD_RIGHT: u16 = 0x0008;
pub const XINPUT_GAMEPAD_START: u16 = 0x0010;
pub const XINPUT_GAMEPAD_BACK: u16 = 0x0020;
pub const XINPUT_GAMEPAD_LEFT_THUMB: u16 = 0x0040;
pub const XINPUT_GAMEPAD_RIGHT_THUMB: u16 = 0x0080;
pub const XINPUT_GAMEPAD_LEFT_SHOULDER: u16 = 0x0100;
pub const XINPUT_GAMEPAD_RIGHT_SHOULDER: u16 = 0x0200;
pub const XINPUT_GAMEPAD_A: u16 = 0x1000;
pub const XINPUT_GAMEPAD_B: u16 = 0x2000;
pub const XINPUT_GAMEPAD_X: u16 = 0x4000;
pub const XINPUT_GAMEPAD_Y: u16 = 0x8000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XINPUT_GAMEPAD {
    pub wButtons: u16,
    pub bLeftTrigger: u8,
    pub bRightTrigger: u8,
    pub sThumbLX: i16,
    pub sThumbLY: i16,
    pub sThumbRX: i16,
    pub sThumbRY: i16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XINPUT_STATE {
    pub dwPacketNumber: u32,
    pub Gamepad: XINPUT_GAMEPAD,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XINPUT_VIBRATION {
    pub wLeftMotorSpeed: u16,
    pub wRightMotorSpeed: u16,
}

const _: () = assert!(
    size_of::<XINPUT_GAMEPAD>() == 12
        && size_of::<XINPUT_STATE>() == 16
        && size_of::<XINPUT_VIBRATION>() == 4
);

const MAP: [(u32, u16); 14] = [
    (MENU, XINPUT_GAMEPAD_START),
    (VIEW, XINPUT_GAMEPAD_BACK),
    (A, XINPUT_GAMEPAD_A),
    (B, XINPUT_GAMEPAD_B),
    (X, XINPUT_GAMEPAD_X),
    (Y, XINPUT_GAMEPAD_Y),
    (UP, XINPUT_GAMEPAD_DPAD_UP),
    (DOWN, XINPUT_GAMEPAD_DPAD_DOWN),
    (LEFT, XINPUT_GAMEPAD_DPAD_LEFT),
    (RIGHT, XINPUT_GAMEPAD_DPAD_RIGHT),
    (LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_SHOULDER),
    (RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_SHOULDER),
    (LEFT_STICK, XINPUT_GAMEPAD_LEFT_THUMB),
    (RIGHT_STICK, XINPUT_GAMEPAD_RIGHT_THUMB),
];

/// XInput to GameInput, raw values, no dead zone: the title applies its own (larp
/// gameinput.rs:2630 convert).
pub fn to_gameinput(pad: &XINPUT_GAMEPAD) -> PadState {
    let stick = |v: i16| if v < -32767 { -1.0 } else { f32::from(v) / 32767.0 };
    PadState {
        buttons: MAP
            .iter()
            .filter(|&&(_, x)| pad.wButtons & x != 0)
            .fold(0, |bits, &(gi, _)| bits | gi),
        left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
        right_trigger: f32::from(pad.bRightTrigger) / 255.0,
        left_x: stick(pad.sThumbLX),
        left_y: stick(pad.sThumbLY),
        right_x: stick(pad.sThumbRX),
        right_y: stick(pad.sThumbRY),
    }
}

/// The system's two XInput calls.
pub trait XInput: Send + Sync {
    /// `None`: no pad in the slot.
    fn state(&self, slot: u32) -> Option<XINPUT_STATE>;
    fn vibrate(&self, slot: u32, vibration: XINPUT_VIBRATION);
}

/// Bit per slot with a pad when last asked. Asking XInput about an empty slot can take ~67 ms (larp
/// gameinput.rs:2585), so a thread of its own asks about empty slots once a second (`probe`); the
/// title's thread asks only about pads there.
#[derive(Default)]
pub struct Present(AtomicU32);

impl Present {
    pub const fn new() -> Self {
        Present(AtomicU32::new(0))
    }
    pub fn probe(&self, xinput: &dyn XInput) {
        for slot in 0..XUSER_MAX_COUNT as u32 {
            if self.0.load(Ordering::Relaxed) & (1 << slot) == 0 && xinput.state(slot).is_some() {
                self.0.fetch_or(1 << slot, Ordering::Relaxed);
            }
        }
    }
    fn has(&self, slot: usize) -> bool {
        self.0.load(Ordering::Relaxed) & (1 << slot) != 0
    }
    fn gone(&self, slot: usize) {
        self.0.fetch_and(!(1 << slot), Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Default)]
struct Slot {
    packet: u32,
    state: PadState,
}

/// The merged pad and its rumble.
pub struct Pads {
    xinput: Option<&'static dyn XInput>,
    present: &'static Present,
    slots: [Slot; XUSER_MAX_COUNT],
    /// The slot that drives the merged pad.
    active: Option<usize>,
    /// Low and high frequency the title asked for.
    rumble: [f32; 2],
    /// The slot rumble was last sent to.
    rumbling: Option<usize>,
    focused: bool,
}

impl Pads {
    pub fn new(xinput: Option<&'static dyn XInput>, present: &'static Present) -> Self {
        Pads {
            xinput,
            present,
            slots: Default::default(),
            active: None,
            rumble: [0.0; 2],
            rumbling: None,
            focused: false,
        }
    }

    /// The merged pad now: the pad that last had input pressed drives it; nothing pressed while the
    /// window lacks focus.
    pub fn poll(&mut self, focused: bool) -> PadState {
        let Some(xinput) = self.xinput else { return PadState::default() };
        for slot in 0..XUSER_MAX_COUNT {
            if !self.present.has(slot) {
                continue;
            }
            let Some(now) = xinput.state(slot as u32) else {
                self.present.gone(slot);
                if self.active == Some(slot) {
                    self.active = None;
                }
                continue;
            };
            let seen = &mut self.slots[slot];
            if now.dwPacketNumber != seen.packet {
                *seen = Slot { packet: now.dwPacketNumber, state: to_gameinput(&now.Gamepad) };
                if seen.state.pressed() {
                    self.active = Some(slot);
                }
            }
            self.active = self.active.or(Some(slot));
        }
        if focused != self.focused || (focused && self.active != self.rumbling) {
            self.apply_rumble(focused);
        }
        self.focused = focused;
        match self.active {
            Some(slot) if focused => self.slots[slot].state,
            _ => PadState::default(),
        }
    }

    /// A pad is connected.
    pub fn any(&self) -> bool {
        self.active.is_some()
    }

    pub fn set_rumble(&mut self, low: f32, high: f32, focused: bool) {
        self.rumble = [low, high].map(|level| level.clamp(0.0, 1.0));
        self.apply_rumble(focused);
    }

    /// Sends the asked-for rumble to the active pad and stops it on any other; none while the window
    /// lacks focus.
    fn apply_rumble(&mut self, focused: bool) {
        let Some(xinput) = self.xinput else { return };
        let target = self.active.filter(|_| focused);
        if let Some(old) = self.rumbling.filter(|_| self.rumbling != target) {
            xinput.vibrate(old as u32, XINPUT_VIBRATION::default());
            self.rumbling = None;
        }
        if let Some(slot) = target {
            let [low, high] = self.rumble.map(|level| (level * 65535.0) as u16);
            let vibration = XINPUT_VIBRATION { wLeftMotorSpeed: low, wRightMotorSpeed: high };
            xinput.vibrate(slot as u32, vibration);
            self.rumbling = target;
        }
    }
}
