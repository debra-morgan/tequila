//! xinput1_4.dll, as far as port.dll's input code calls it, on rust/yeet_window's gamepads.

use std::sync::Mutex;

use yeet_window::{Gamepad, Gamepads, SLOTS};

use crate::locked;

const ERROR_SUCCESS: u32 = 0;
const ERROR_BAD_ARGUMENTS: u32 = 160;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

/// `XINPUT_STATE`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct State {
    packet: u32,
    buttons: u16,
    triggers: [u8; 2],
    left: [i16; 2],
    right: [i16; 2],
}

static PADS: Gamepads = Gamepads::new();
/// What each slot last answered: the packet number changes with the rest.
static LAST: Mutex<[Option<State>; SLOTS]> = Mutex::new([None; SLOTS]);

fn next(last: Option<State>, pad: Gamepad) -> State {
    let last = last.unwrap_or_default();
    let trigger = |t: f32| (t * 255.0).round() as u8;
    let stick = |s: [f32; 2]| s.map(|v| (v * if v < 0.0 { 32768.0 } else { 32767.0 }).round() as i16);
    let now = State {
        packet: last.packet,
        buttons: pad.buttons,
        triggers: [trigger(pad.left_trigger), trigger(pad.right_trigger)],
        left: stick(pad.left),
        right: stick(pad.right),
    };
    if now == last { now } else { State { packet: last.packet.wrapping_add(1), ..now } }
}

unsafe extern "win64" fn XInputGetState(slot: u32, out: *mut State) -> u32 {
    let at = slot as usize;
    if at >= SLOTS || out.is_null() {
        return ERROR_BAD_ARGUMENTS;
    }
    let Some(pad) = PADS.state(at) else {
        return ERROR_DEVICE_NOT_CONNECTED;
    };
    let last = &mut locked(&LAST)[at];
    let now = next(*last, pad);
    *last = Some(now);
    // SAFETY: not null; the caller's XINPUT_STATE.
    unsafe { out.write_unaligned(now) };
    ERROR_SUCCESS
}

/// `vibration`: the low and the high motor.
unsafe extern "win64" fn XInputSetState(slot: u32, vibration: *const [u16; 2]) -> u32 {
    if slot as usize >= SLOTS || vibration.is_null() {
        return ERROR_BAD_ARGUMENTS;
    }
    // SAFETY: not null; the caller's XINPUT_VIBRATION.
    let [low, high] = unsafe { vibration.read_unaligned() };
    if PADS.rumble(slot as usize, low, high) { ERROR_SUCCESS } else { ERROR_DEVICE_NOT_CONNECTED }
}

/// The `extern "win64"` function that answers one of xinput1_4.dll's, if it is here.
pub fn xinput(function: &str) -> Option<usize> {
    functions!(function; XInputGetState, XInputSetState)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_xinputs() {
        assert_eq!(size_of::<State>(), 16);
        let rest = next(None, Gamepad::default());
        assert_eq!(rest, State::default());
        let pad = Gamepad { buttons: 0x1000, left_trigger: 1.0, right_trigger: 0.0, left: [1.0, -1.0], right: [-0.5, 0.0] };
        let now = next(Some(rest), pad);
        let sticks = ([32767, -32768], [-16384, 0]);
        assert_eq!(now, State { packet: 1, buttons: 0x1000, triggers: [255, 0], left: sticks.0, right: sticks.1 });
        assert_eq!(next(Some(now), pad), now);
    }
}
