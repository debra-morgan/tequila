//! What the title's button prompts show (yeet_prompts draws them): the keys that press each pad
//! control here (`pad`), and which device was used last. A pad counts by its XInput reading, which
//! is Wine's or, in a Linux process, rust/yeet_window's (xinput1_4.dll of rust/yeet_user32). The C
//! interface is src/ui/prompts_pc.h.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use yeet_prompts::pad::PadControl;
use yeet_prompts::prompts::{Style, hook, use_bound_keys, use_printed_letters};

use super::gameinput::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW,
    X, Y,
};
use super::keys::{us_scan, vk};
use super::settings::{KeysPad, MouseStick, Prompts, Settings};
use super::{INPUT, host, mouse, pad};

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Device {
    /// The keyboard or the mouse.
    Keys = 1,
    Pad = 2,
}

/// The device used last.
#[derive(Default)]
pub struct Last {
    /// A `Device`; 0 until one is used.
    device: AtomicU8,
    /// A pad is connected.
    pad: AtomicBool,
}

impl Last {
    pub fn used(&self, device: Device) {
        self.device.store(device as u8, Relaxed);
    }
    pub fn pad_there(&self, there: bool) {
        self.pad.store(there, Relaxed);
    }
    /// Until a device is used: the pad if there is one.
    pub fn on_keys(&self) -> bool {
        match self.device.load(Relaxed) {
            0 => !self.pad.load(Relaxed),
            device => device == Device::Keys as u8,
        }
    }
}

/// The looks to draw; none: the prompts are left alone. Keys that do not press the pad here have no
/// prompts of their own (SCARLETT_KEYS_PAD=0, the PC GameInput runtime).
fn styles(set: &Settings) -> Option<Style> {
    match set.prompts {
        Prompts::Xbox => None,
        Prompts::Always(style) => Some(style),
        Prompts::Auto if set.keys_pad == KeysPad::Off || set.runtime => None,
        Prompts::Auto => Some(Style::KeyCaps),
    }
}

/// The look now; `None` is the title's own.
fn look(set: &Settings, last: &Last) -> Option<Style> {
    styles(set).filter(|_| set.prompts != Prompts::Auto || last.on_keys())
}

/// The keys of each pad control as `pad::stand_in` has them, the one to show first.
fn bound_keys(set: &Settings) -> Vec<(PadControl, Vec<u8>)> {
    use PadControl as C;
    const XBUTTON1: u8 = 0x05;
    const XBUTTON2: u8 = 0x06;
    let mouse_vk = |button: u32| match button {
        mouse::LEFT => vk::LBUTTON,
        mouse::RIGHT => vk::RBUTTON,
        mouse::MIDDLE => vk::MBUTTON,
        mouse::X1 => XBUTTON1,
        _ => XBUTTON2,
    };
    let button = |bit: u32| {
        let keys = pad::KEYS.iter().filter(|&&(_, b)| b == bit).map(|&(key, _)| key);
        let clicks = pad::OF_MOUSE.iter().filter(|&&(_, b)| b == bit).map(|&(m, _)| mouse_vk(m));
        let mut keys: Vec<u8> = keys.chain(clicks).collect();
        // A and B prompts are mostly a menu's confirm and back, not sprint and reload.
        keys.sort_by_key(|key| !matches!(*key, vk::RETURN | vk::BACK));
        keys
    };
    let trigger = |(m, key): (u32, u8)| vec![mouse_vk(m), key];
    // No key: the icon shows the mouse moving.
    let mouse_looks = !set.look_off || set.mouse_stick != MouseStick::Off;
    let look = pad::RIGHT_STICK_KEYS.map(|key| if mouse_looks { vec![] } else { vec![key] });
    let mut bound: Vec<(C, Vec<u8>)> = [
        (C::Menu, MENU),
        (C::View, VIEW),
        (C::A, A),
        (C::B, B),
        (C::X, X),
        (C::Y, Y),
        (C::Up, UP),
        (C::Down, DOWN),
        (C::Left, LEFT),
        (C::Right, RIGHT),
        (C::LeftShoulder, LEFT_SHOULDER),
        (C::RightShoulder, RIGHT_SHOULDER),
        (C::LeftStick, LEFT_STICK),
        (C::RightStick, RIGHT_STICK),
    ]
    .map(|(control, bit)| (control, button(bit)))
    .into();
    bound.push((C::LeftTrigger, trigger(pad::LEFT_TRIGGER)));
    bound.push((C::RightTrigger, trigger(pad::RIGHT_TRIGGER)));
    let stick = [C::LeftStickUp, C::LeftStickDown, C::LeftStickLeft, C::LeftStickRight];
    bound.extend(stick.into_iter().zip(pad::LEFT_STICK_KEYS.map(|key| vec![key])));
    let stick = [C::RightStickUp, C::RightStickDown, C::RightStickLeft, C::RightStickRight];
    bound.extend(stick.into_iter().zip(look));
    bound
}

/// What the player's keyboard has printed where a US one has A to Z: keys are read by their place.
fn printed_letters(scan_of: impl Fn(u8) -> u32) -> [u8; 26] {
    let printed: Vec<(u8, u32)> = (b'A'..=b'Z').map(|vk| (vk, scan_of(vk))).collect();
    std::array::from_fn(|i| {
        let us = b'A' + i as u8;
        let here = us_scan(us);
        printed.iter().find(|&&(_, scan)| Some(scan) == here).map_or(us, |&(vk, _)| vk)
    })
}

fn pick() -> Option<Style> {
    static SHOWN: AtomicU8 = AtomicU8::new(0);
    let style = look(&INPUT.settings, &INPUT.last);
    let code = style.map_or(1, |style| 2 + style as u8);
    if SHOWN.load(Relaxed) != code && SHOWN.swap(code, Relaxed) != code {
        let shown = match style {
            None => "the title's Xbox pictures",
            Some(Style::KeyCaps) => "key caps",
            Some(Style::PlayStation) => "PlayStation symbols",
            Some(Style::Nintendo) => "Nintendo labels",
        };
        crate::sys::debug_line(&format!("prompts: showing {shown}"));
    }
    style
}

/// sf_url_build (0x141a30040): `build` is the title's function, `assign` its string assignment.
/// `live`: larp_ApplicationDomain_getDefinition is replaced, so it runs `prompts_pc_class`.
///
/// # Safety
/// The title's functions and the title's arguments.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn prompts_pc_movie(
    build: hook::BuildAddress,
    assign: hook::AssignString,
    live: bool,
    this: *mut c_void,
    out: *mut hook::UiString,
    location: *const hook::Location,
) {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        let set = &INPUT.settings;
        let Some(style) = styles(set) else { return false };
        yeet_prompts::log_to(crate::sys::debug_line);
        use_printed_letters(printed_letters(host::scan_of));
        use_bound_keys(bound_keys(set));
        hook::install(build, assign, vec![style], Box::new(pick), live);
        true
    });
    // SAFETY: the caller's.
    unsafe {
        if on { hook::movie_address(this, out, location) } else { build(this, out, location) }
    }
}

/// larp_ApplicationDomain_getDefinition (0x1458f2b90): `lookup` is the title's function.
///
/// # Safety
/// As `prompts_pc_movie`.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn prompts_pc_class(
    lookup: hook::ClassLookup,
    vm: usize,
    domain: usize,
    out: *mut u32,
    name: *const u8,
    len: u32,
) {
    hook::set_class_lookup(lookup);
    // SAFETY: the caller's.
    unsafe { hook::class_lookup(vm, domain, out, name, len) }
}

#[cfg(test)]
mod tests {
    use super::super::gameinput::{KeyState, PadState};
    use super::*;

    fn settings(vars: &[(&str, &str)]) -> Settings {
        Settings::read(|name| {
            vars.iter().find(|(var, _)| *var == name).map(|(_, value)| (*value).to_owned())
        })
    }

    /// `control` is pressed in `pad`, and nothing else.
    fn only(control: PadControl, pad: PadState) -> bool {
        use PadControl as C;
        let (mut want, on) = (PadState::default(), 1.0);
        match control {
            C::Menu => want.buttons = MENU,
            C::View => want.buttons = VIEW,
            C::A => want.buttons = A,
            C::B => want.buttons = B,
            C::X => want.buttons = X,
            C::Y => want.buttons = Y,
            C::Up => want.buttons = UP,
            C::Down => want.buttons = DOWN,
            C::Left => want.buttons = LEFT,
            C::Right => want.buttons = RIGHT,
            C::LeftShoulder => want.buttons = LEFT_SHOULDER,
            C::RightShoulder => want.buttons = RIGHT_SHOULDER,
            C::LeftStick => want.buttons = LEFT_STICK,
            C::RightStick => want.buttons = RIGHT_STICK,
            C::LeftTrigger => want.left_trigger = on,
            C::RightTrigger => want.right_trigger = on,
            C::LeftStickUp => want.left_y = on,
            C::LeftStickDown => want.left_y = -on,
            C::LeftStickLeft => want.left_x = -on,
            C::LeftStickRight => want.left_x = on,
            C::RightStickUp => want.right_y = on,
            C::RightStickDown => want.right_y = -on,
            C::RightStickLeft => want.right_x = -on,
            C::RightStickRight => want.right_x = on,
        }
        pad == want
    }

    #[test]
    fn every_key_shown_presses_its_control() {
        let set = settings(&[("SCARLETT_MOUSE_CAMERA", "off"), ("SCARLETT_MOUSE_STICK", "off")]);
        let bound = bound_keys(&set);
        assert_eq!(bound.len(), PadControl::ALL.len());
        for (control, keys) in bound {
            assert!(!keys.is_empty(), "{control:?}");
            for key in keys {
                let button = match key {
                    0x01 => mouse::LEFT,
                    0x02 => mouse::RIGHT,
                    0x04 => mouse::MIDDLE,
                    0x05 => mouse::X1,
                    0x06 => mouse::X2,
                    _ => 0,
                };
                // Keyboards say which Shift or Ctrl.
                let virtual_key = match key {
                    vk::SHIFT => vk::LSHIFT,
                    vk::CONTROL => vk::LCONTROL,
                    key => key,
                };
                let held = [KeyState { virtual_key, ..Default::default() }];
                let held = if button == 0 { &held[..] } else { &[] };
                let pad = pad::stand_in(held, button, (0.0, 0.0));
                assert!(only(control, pad), "{control:?} {key:#x}: {pad:?}");
            }
        }
    }

    #[test]
    fn the_first_keys() {
        let bound = bound_keys(&settings(&[]));
        let keys = |control| &bound.iter().find(|(c, _)| *c == control).unwrap().1;
        assert_eq!(keys(PadControl::A)[0], vk::RETURN);
        assert_eq!(keys(PadControl::B)[0], vk::BACK);
        assert_eq!(keys(PadControl::X), &[vk::SPACE]);
        assert_eq!(keys(PadControl::Right), &[b'E', vk::RIGHT, b'4']);
        assert_eq!(keys(PadControl::RightTrigger)[0], vk::LBUTTON);
        assert!(keys(PadControl::RightStickUp).is_empty(), "the mouse");
    }

    #[test]
    fn the_look_follows_the_device() {
        let (auto, last) = (settings(&[]), Last::default());
        assert_eq!(look(&auto, &last), Some(Style::KeyCaps), "nothing connected or used");
        last.pad_there(true);
        assert_eq!(look(&auto, &last), None);
        last.used(Device::Keys);
        assert_eq!(look(&auto, &last), Some(Style::KeyCaps));
        last.used(Device::Pad);
        last.pad_there(false);
        assert_eq!(look(&auto, &last), None);
        let keys = settings(&[("SCARLETT_PROMPTS", "keys")]);
        assert_eq!(look(&keys, &last), Some(Style::KeyCaps));
        last.used(Device::Keys);
        for off in [("SCARLETT_PROMPTS", "xbox"), ("SCARLETT_KEYS_PAD", "0")] {
            assert_eq!(look(&settings(&[off]), &last), None, "{off:?}");
        }
    }

    #[test]
    fn letters_are_those_printed() {
        let us = printed_letters(|vk| us_scan(vk).unwrap());
        assert_eq!(&us, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ");
        // A and Q swapped, the rest unknown to the layout.
        let azerty = printed_letters(|vk| match vk {
            b'A' => 0x10,
            b'Q' => 0x1E,
            _ => 0,
        });
        assert_eq!(&azerty, b"QBCDEFGHIJKLMNOPARSTUVWXYZ");
    }
}
