//! The keyboard's stand-in pad: keys press buttons of the merged pad, as larp's default keyboard
//! play does (LARP_CONTROLS unset, keyboard and mouse on). larp found the title's actions bound to
//! pad sources (0x30xx, its actions.rs CATALOG); its direct actions, which bind keys to the title's
//! actions through larp_input_set_action 0x144be3840 instead, are opt-in there and not ported
//! (notes/input.md "Keyboard play"). larp adds the keys to every pad the title reads, so they work
//! with a pad connected as well (gameinput.rs:1626-1640). The table is larp's default on-foot one
//! (mouse.rs build_bindings, 1379-1430, and its focus key, 1446); the sticks, triggers and mouse
//! buttons are its mnk_pad defaults. Not here: larp's driving and flight overrides.

use super::gameinput::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};
use super::keys::vk;
use super::mouse;

/// Shift and Ctrl match either side.
pub const KEYS: [(u8, u32); 24] = [
    (vk::ESCAPE, MENU),
    (b'P', MENU),              // pause
    (b'V', VIEW),              // view
    (b'M', MENU),              // map (larp: Menu unless `map` is bound, then View)
    (vk::SHIFT, A),            // sprint
    (vk::RETURN, A),           // confirm
    (vk::SPACE, X),            // jump
    (b'R', B),                 // reload
    (vk::BACK, B),             // cancel
    (b'F', Y),                 // enter_vehicle
    (b'E', RIGHT),             // interact
    (vk::TAB, LEFT_SHOULDER),  // weapon_wheel
    (b'Q', RIGHT_SHOULDER),    // cover
    (vk::CONTROL, LEFT_STICK), // crouch
    (b'C', RIGHT_STICK),       // look_behind
    (vk::UP, UP),
    (vk::DOWN, DOWN),
    (vk::LEFT, LEFT),
    (vk::RIGHT, RIGHT),
    (b'1', UP),
    (b'2', DOWN),
    (b'3', LEFT),
    (b'4', RIGHT),
    (vk::CAPITAL, LEFT_STICK | RIGHT_STICK), // focus
];

/// Mouse buttons that press the pad's.
pub const OF_MOUSE: [(u32, u32); 3] =
    [(mouse::MIDDLE, RIGHT_STICK), (mouse::X1, LEFT_SHOULDER), (mouse::X2, RIGHT_SHOULDER)];
/// The sticks' keys: up, down, left, right.
pub const LEFT_STICK_KEYS: [u8; 4] = *b"WSAD";
pub const RIGHT_STICK_KEYS: [u8; 4] = *b"IKJL";
/// The triggers' mouse button and key.
pub const LEFT_TRIGGER: (u32, u8) = (mouse::RIGHT, b'Z');
pub const RIGHT_TRIGGER: (u32, u8) = (mouse::LEFT, b'X');

fn is(bound: u8, key: u8) -> bool {
    match bound {
        vk::SHIFT => matches!(key, vk::LSHIFT | vk::RSHIFT),
        vk::CONTROL => matches!(key, vk::LCONTROL | vk::RCONTROL),
        _ => key == bound,
    }
}

/// Drops the keys of a Windows Alt chord (Alt+Enter, Alt+Tab, Alt+F4) held now, so those do not
/// press the pad (larp mouse.rs is_alt_system_chord / bound_vk_held).
pub fn drop_alt_chord(keys: &mut Vec<KeyState>) {
    let alt = |k: &KeyState| matches!(k.virtual_key, vk::LMENU | vk::RMENU);
    let chord = |k: &KeyState| matches!(k.virtual_key, vk::RETURN | vk::TAB | vk::F4);
    if keys.iter().any(alt) && keys.iter().any(chord) {
        keys.retain(|k| !alt(k) && !chord(k));
    }
}

/// The wheel as d-pad presses (larp mouse.rs wheel_scroll_buttons: up Left, down Right): one
/// reading down per notch, then one up before the next, at most 8 waiting (larp WHEEL_BACKLOG).
#[derive(Default)]
pub struct Wheel {
    backlog: i32,
    /// The last reading had it down.
    shown: bool,
}

impl Wheel {
    pub fn buttons(&mut self, notches: i32) -> u32 {
        if notches != 0 {
            if (notches > 0) != (self.backlog > 0) {
                self.backlog = 0; // reversed: drop the rest
            }
            self.backlog = self.backlog.saturating_add(notches).clamp(-8, 8);
        }
        if std::mem::take(&mut self.shown) || self.backlog == 0 {
            return 0;
        }
        self.shown = true;
        let up = self.backlog > 0;
        self.backlog -= self.backlog.signum();
        if up { LEFT } else { RIGHT }
    }
}

/// What the keys and the mouse press: larp's mnk_pad defaults. W A S D the left stick (not
/// normalized, as larp), I J K L the right stick (normalized to the unit circle, mouse.rs
/// keyboard_right_stick) unless the mouse moves it (`right`), Z or the right mouse button LT (aim),
/// X or the left button RT (shoot), middle R3, X1 LB, X2 RB (mouse.rs 4458-4490).
pub fn stand_in(keys: &[KeyState], buttons: u32, right: (f32, f32)) -> PadState {
    let held = |vk: u8| keys.iter().any(|k| is(vk, k.virtual_key));
    let axis = |plus: u8, minus: u8| f32::from(held(plus)) - f32::from(held(minus));
    let trigger =
        |(button, key): (u32, u8)| f32::from(held(key) || buttons & button != 0);
    let [up, down, left, right_key] = LEFT_STICK_KEYS;
    let [look_up, look_down, look_left, look_right] = RIGHT_STICK_KEYS;
    let mut pad = PadState {
        left_x: axis(right_key, left),
        left_y: axis(up, down),
        right_x: axis(look_right, look_left),
        right_y: axis(look_up, look_down),
        left_trigger: trigger(LEFT_TRIGGER),
        right_trigger: trigger(RIGHT_TRIGGER),
        buttons: 0,
    };
    let pressed = KEYS.iter().filter(|(vk, _)| held(*vk)).map(|(_, b)| b);
    let clicked = OF_MOUSE.iter().filter(|(m, _)| buttons & m != 0).map(|(_, b)| b);
    pad.buttons = pressed.chain(clicked).fold(0, |all, b| all | b);
    if right != (0.0, 0.0) {
        (pad.right_x, pad.right_y) = right; // larp: the keys only if the mouse is still
    } else {
        let len = (pad.right_x * pad.right_x + pad.right_y * pad.right_y).sqrt();
        if len > 1.0 {
            pad.right_x /= len;
            pad.right_y /= len;
        }
    }
    pad
}

/// `keys` on top of `pad`: its buttons added; a stick or trigger it drives takes its value while
/// held (larp gameinput.rs with_keys).
pub fn with_keys(pad: PadState, keys: PadState) -> PadState {
    let over = |pad: f32, key: f32| if key != 0.0 { key } else { pad };
    PadState {
        buttons: pad.buttons | keys.buttons,
        left_trigger: over(pad.left_trigger, keys.left_trigger),
        right_trigger: over(pad.right_trigger, keys.right_trigger),
        left_x: over(pad.left_x, keys.left_x),
        left_y: over(pad.left_y, keys.left_y),
        right_x: over(pad.right_x, keys.right_x),
        right_y: over(pad.right_y, keys.right_y),
    }
}
