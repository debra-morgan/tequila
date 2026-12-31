//! Look, sticks, key tables and settings, against values worked out from the formulas of the C they
//! replace.

use super::*;
use crate::input::settings::Prompts;
use crate::input::gameinput::{LEFT, RIGHT};
use crate::input::keys::{us_scan, us_vk, vk};

fn near((x, y): (f32, f32), (to_x, to_y): (f32, f32)) {
    assert!((x - to_x).abs() < 1e-5 && (y - to_y).abs() < 1e-5, "{x} {y} is not {to_x} {to_y}");
}

#[test]
fn the_smooth_stick() {
    let mut stick = Stick::default();
    let mut at = |now, by| stick.smooth(by, now, 1.0, false);
    near(at(1_000_000, (3.0, -4.0)), (0.273_154_34, 0.364_205_78));
    near(at(1_016_000, (10.0, 0.0)), (0.620_288_5, 0.124_667_21));
    near(at(1_032_000, (0.0, 0.0)), (0.408_283_62, 0.082_057_91));
    near(at(1_055_999, (0.0, 0.0)), (0.287_400_63, 0.057_762_53));
    near(at(1_056_000, (0.0, 0.0)), (0.0, 0.0)); // 40 ms after the last motion
    let inverted = Stick::default().smooth((3.0, -4.0), 1_000_000, 2.0, true);
    near(inverted, (0.402_308_7, -0.536_411_6));
}

#[test]
fn the_weapon_wheels_stick() {
    let mut stick = Stick::default();
    near(stick.select((14.0, 0.0), 1.0), (0.0, 0.0)); // in the dead zone
    near(stick.select((56.0, 0.0), 1.0), (0.593_75, 0.0));
    near(stick.select((0.0, 0.0), 1.0), (0.593_75, 0.0)); // holds at rest
    near(stick.select((0.0, -7000.0), 1.0), (0.009_999_5, 0.999_95));
    assert!(stick.shut() && !stick.shut());
    // Sensitivity held to 5, the range to 35 counts.
    for sens in [5.0, 50.0] {
        near(Stick::default().select((20.0, -15.0), sens), (0.614_285_7, 0.460_714_3));
    }
}

#[test]
fn look_hands_out_fresh_motion_only() {
    let mut look = Look::default();
    let t = 1_000_000;
    look.add(5, 5, false, t);
    assert_eq!(look.take(1, t, true, false), (0, 0)); // the first look: the motion is older
    look.add(3, -2, false, t + 10_000);
    look.add(1, 1, false, t + 12_000);
    assert_eq!(look.take(1, t + 16_000, true, false), (4, -1));
    assert_eq!(look.take(2, t + 17_000, true, false), (4, -1)); // this frame's other camera
    assert_eq!(look.take(1, t + 32_000, true, false), (0, 0));
    // A hitch: motion in the last 100 ms counts, older does not, and none after 250 ms.
    look.add(7, 0, false, t + 150_000);
    assert_eq!(look.take(1, t + 240_000, true, false), (7, 0));
    look.add(7, 0, false, t + 250_000);
    assert_eq!(look.take(1, t + 400_000, true, false), (0, 0));
    look.add(7, 0, false, t + 800_000);
    assert_eq!(look.take(1, t + 801_000, true, false), (0, 0));
    // Only while the mouse is taken, or the script's; not while the wheel is open.
    look.add(7, 0, false, t + 802_000);
    assert_eq!(look.take(1, t + 803_000, false, false), (0, 0));
    look.add(7, 0, true, t + 804_000);
    assert_eq!(look.take(1, t + 805_000, false, false), (7, 0));
    look.add(7, 0, true, t + 806_000);
    assert_eq!(look.take(1, t + 807_000, true, true), (0, 0));
    assert!(look.live(t + 906_000) && !look.live(t + 907_000));
}

#[test]
fn a_turn_in_the_look_block() {
    let turned = |vars: &[(&str, &str)], start: [f32; 2], zoom: [f32; 2]| {
        let settings =
            Settings::read(|n| vars.iter().find(|v| v.0 == n).map(|v| v.1.to_owned()));
        let mut block = [0u32; 0x98 / 4];
        (block[0], block[1]) = (start[0].to_bits(), start[1].to_bits());
        (block[12], block[13]) = (zoom[0].to_bits(), zoom[1].to_bits());
        // SAFETY: a block of the title's size, aligned for its floats.
        unsafe { look::turn(block.as_mut_ptr().cast(), (100, -40), 77, &settings) };
        assert_eq!((f32::from_bits(block[35]), block[36], block[37]), (1.0, 77, 1));
        (f32::from_bits(block[0]), f32::from_bits(block[1]))
    };
    near(turned(&[], [1.0, 0.5], [1.0, 1.0]), (0.85, 0.56));
    near(turned(&[], [f32::NAN, 0.0], [0.5, 9.0]), (-0.075, 0.06)); // a zoom of 9 is no zoom
    let vars = [("SCARLETT_MOUSE_SENS", "2"), ("SCARLETT_MOUSE_INVERT_Y", "1")];
    near(turned(&vars, [0.0, 0.0], [1.0, 1.0]), (-0.3, -0.12));
}

#[test]
fn keys_by_place() {
    for (scan, key) in [
        (0x01, vk::ESCAPE),
        (0x10, b'Q'),
        (0x1E, b'A'),
        (0x2C, b'Z'),
        (0x0B, b'0'),
        (0x0F, vk::TAB),
        (0x2A, vk::LSHIFT),
        (0x36, vk::RSHIFT),
        (0x3A, vk::CAPITAL),
        (0x3B, vk::F1),
        (0x58, vk::F1 + 11),
        (0x64, vk::F1 + 12),
        (0x76, vk::F24),
        (0x47, vk::HOME),
        (0xE047, vk::HOME),
        (0x4C, vk::CLEAR),
        (0x53, vk::DELETE),
        (0xE01D, vk::RCONTROL),
        (0xE038, vk::RMENU),
        (0xE048, vk::UP),
        (0xE05D, vk::APPS),
    ] {
        assert_eq!(us_vk(scan, 7), key, "{scan:#x}");
    }
    for scan in [0, 0x54, 0x7F, 0x80, 0xE010, 0xE111, 0x1010] {
        assert_eq!(us_vk(scan, 7), 7, "{scan:#x}");
    }
    assert_eq!(us_scan(vk::RETURN), Some(0x1C));
    assert_eq!(us_scan(vk::UP), Some(0xE048));
    assert_eq!(us_scan(vk::DELETE), Some(0xE053));
    assert_eq!(us_scan(vk::RCONTROL), Some(0xE01D));
    assert_eq!(us_scan(0xFE), None);
}

#[test]
fn a_notch_is_one_press_and_a_gap() {
    let mut wheel = pad::Wheel::default();
    let shown: Vec<u32> = [2, 0, 0, 0, 0].map(|n| wheel.buttons(n)).to_vec();
    assert_eq!(shown, [LEFT, 0, LEFT, 0, 0]);
    // Turned back: the rest is dropped; at most eight wait.
    assert_eq!([5, -1, 0, 0].map(|n| wheel.buttons(n)), [LEFT, 0, RIGHT, 0]);
    wheel.buttons(-100);
    assert_eq!((0..40).filter(|_| wheel.buttons(0) == RIGHT).count(), 7);
}

#[test]
fn switches() {
    let read = |vars: &[(&str, &str)]| {
        Settings::read(|n| vars.iter().find(|v| v.0 == n).map(|v| v.1.to_owned()))
    };
    let default = Settings {
        keys_pad: KeysPad::Auto,
        sens: 1.0,
        invert_y: false,
        look_off: false,
        mouse_stick: MouseStick::On,
        map: MapMode::Full,
        map_drag_sens: 2.5,
        map_drag_invert: false,
        map_wheel_invert: false,
        claim_pad: true,
        pad_hides_cursor: true,
        runtime: false,
        script: None,
        prompts: Prompts::Auto,
    };
    assert_eq!(read(&[]), default);
    let set = read(&[
        ("SCARLETT_KEYS_PAD", "always"),
        ("SCARLETT_MOUSE_SENS", "0.05"),
        ("SCARLETT_MOUSE_CAMERA", "Stick"),
        ("SCARLETT_MOUSE_STICK", "smooth"),
        ("SCARLETT_MAP_MOUSE", "wheel"),
        ("SCARLETT_MAP_DRAG_SENS", "90"),
        ("SCARLETT_CLAIM_PAD", "off"),
        ("SCARLETT_PAD_HIDES_CURSOR", "0"),
        ("SCARLETT_GAMEINPUT", "1"),
        ("SCARLETT_INPUT_SCRIPT", ""),
        ("SCARLETT_PROMPTS", "Xbox"),
    ]);
    let wanted = Settings {
        keys_pad: KeysPad::Always,
        look_off: true,
        mouse_stick: MouseStick::Smooth,
        map: MapMode::Wheel,
        map_drag_sens: 50.0,
        claim_pad: false,
        pad_hides_cursor: false,
        runtime: true,
        prompts: Prompts::Xbox,
        ..default
    };
    assert_eq!(set, wanted);
}
