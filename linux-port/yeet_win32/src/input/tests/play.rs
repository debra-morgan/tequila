//! Pad, keyboard, mouse, window and map together.

use super::*;
use crate::input::gameinput::*;
use crate::input::host::{Point, Rect};
use crate::input::keys::vk;
use crate::input::xinput::*;

const PAD_A: XINPUT_GAMEPAD = XINPUT_GAMEPAD {
    wButtons: XINPUT_GAMEPAD_A,
    bLeftTrigger: 0,
    bRightTrigger: 0,
    sThumbLX: 0,
    sThumbLY: 0,
    sThumbRX: 0,
    sThumbRY: 0,
};

#[test]
fn the_pad_used_last_drives_the_one_pad() {
    let world = World::new(&[]);
    assert_eq!(world.pad(), PadState::default()); // no pad: there all the same
    world.plug(1, XINPUT_GAMEPAD { sThumbLX: i16::MIN, bRightTrigger: 255, ..PAD_A });
    let pad = world.pad();
    assert_eq!((pad.buttons, pad.left_x, pad.right_trigger), (A, -1.0, 1.0));
    world.plug(3, XINPUT_GAMEPAD { wButtons: XINPUT_GAMEPAD_START, ..PAD_A });
    assert_eq!(world.pad().buttons, MENU);
    world.plug(1, XINPUT_GAMEPAD::default()); // let go: the other still drives
    assert_eq!(world.pad().buttons, MENU);
    fake(|f| f.focus = false);
    assert_eq!(world.pad(), PadState::default());
    fake(|f| f.focus = true);
    PADS.with_borrow_mut(|p| p.pads[3] = None);
    assert_eq!(world.pad().buttons, 0);
}

#[test]
fn the_pad_is_asked_once_a_millisecond() {
    let world = World::new(&[]);
    world.pad();
    world.plug(0, PAD_A);
    pass(999);
    assert_eq!(world.read(PAD).pad.unwrap().buttons, 0);
    pass(1);
    assert_eq!(world.read(PAD).pad.unwrap().buttons, A);
}

#[test]
fn rumble_goes_to_the_pad_in_use() {
    let world = World::new(&[]);
    let rumble = |index, low, high| {
        let device = world.device(index);
        type Set = extern "win64" fn(*const c_void, *const [f32; 4]);
        slot::<Set>(device, 0x50)(device, &[low, high, 1.0, 1.0]);
    };
    let sent = || PADS.with_borrow_mut(|p| std::mem::take(&mut p.vibrated));
    world.plug(0, PAD_A);
    world.pad();
    sent();
    rumble(PAD, 0.5, 2.0);
    rumble(KEYBOARD, 1.0, 1.0);
    assert_eq!(sent(), [(0, 32767, 65535)]);
    world.plug(2, PAD_A); // moves with the player
    world.pad();
    assert_eq!(sent(), [(0, 0, 0), (2, 32767, 65535)]);
    fake(|f| f.focus = false);
    world.pad();
    assert_eq!(sent(), [(2, 0, 0)]);
    fake(|f| f.focus = true);
    world.pad();
    assert_eq!(sent(), [(2, 32767, 65535)]);
}

#[test]
fn keys_press_the_pad() {
    let world = World::begun(&[]);
    let press = |code, flags| world.key(code, flags);
    press(0x11, 0); // W
    press(0x20, 0); // D
    press(0x39, 0); // space
    press(0x2A, 0); // left Shift
    press(0x2C, 0); // Z
    press(0x17, 0); // I
    press(0x26, 0); // L
    let pad = world.pad();
    assert_eq!((pad.left_x, pad.left_y), (1.0, 1.0)); // not normalized, as larp
    assert_eq!((pad.buttons, pad.left_trigger, pad.right_trigger), (X | A, 1.0, 0.0));
    let half = 0.5f32.sqrt();
    assert!((pad.right_x - half).abs() < 1e-6 && (pad.right_y - half).abs() < 1e-6);
    // Losing the focus lets every key go.
    world.message(wm::KILLFOCUS, 0, 0);
    world.message(wm::SETFOCUS, 0, 0);
    assert_eq!(world.pad(), PadState::default());
    // Alt+Enter is the window's.
    press(0x38, 0);
    press(0x1C, 0);
    assert_eq!(world.pad().buttons, 0);
    assert_eq!(world.read(KEYBOARD).keys.len(), 2);
}

#[test]
fn a_tap_between_two_polls_is_seen_once() {
    let world = World::new(&[]);
    world.message(wm::NULL, 0, 0);
    world.pad();
    world.key(0x13, 0); // R
    world.key(0x13, 1);
    assert_eq!(world.read(KEYBOARD).keys, []);
    assert_eq!(world.pad().buttons, B);
    assert_eq!(world.pad().buttons, 0);
    world.key(0x13, 0);
    world.key(0x13, 1);
    pass(1_000_000); // too long ago
    assert_eq!(world.pad().buttons, 0);
}

#[test]
fn a_pad_in_use_keeps_the_keys_off_for_a_while() {
    // One at a time: the made-up system is the thread's.
    for (setting, shown) in [
        ("auto", [A, 0, Y]),
        ("always", [A | Y, Y, Y]),
        ("0", [A, 0, 0]),
    ] {
        PADS.with_borrow_mut(|p| p.pads = Default::default());
        let world = World::new(&[("SCARLETT_KEYS_PAD", setting)]);
        world.message(wm::NULL, 0, 0);
        world.pad();
        world.key(0x21, 0); // F: Y
        world.plug(0, PAD_A);
        let pressed = world.pad().buttons;
        world.plug(0, XINPUT_GAMEPAD::default());
        pass(200_000);
        let soon = world.pad().buttons;
        pass(100_000);
        assert_eq!([pressed, soon, world.pad().buttons], shown, "{setting}");
    }
}

#[test]
fn the_prompts_follow_the_device_used_last() {
    PADS.with_borrow_mut(|p| p.pads = Default::default());
    let world = World::begun(&[]);
    let on_keys = || world.input.last.on_keys();
    world.pad();
    assert!(on_keys(), "no pad");
    world.plug(0, XINPUT_GAMEPAD::default());
    world.pad();
    assert!(!on_keys(), "a pad there, nothing used");
    world.motion(2, 1);
    assert!(!on_keys(), "a nudge");
    world.motion(3, -1);
    assert!(on_keys(), "the mouse");
    world.plug(0, PAD_A);
    world.pad();
    assert!(!on_keys());
    world.key(0x13, 0);
    world.pad();
    assert!(!on_keys(), "the pad is still pressed");
    world.plug(0, XINPUT_GAMEPAD::default());
    world.pad();
    assert!(on_keys(), "R is held");
}

#[test]
fn without_raw_input_the_layout_says_which_key() {
    let world = World::new(&[]);
    fake(|f| f.down = vec![vk::LBUTTON, vk::SHIFT, b'A', vk::LEFT, vk::NUMPAD0, b'G']);
    let keys = world.read(KEYBOARD).keys;
    let seen: Vec<_> = keys.iter().map(|k| (k.scan_code, k.virtual_key)).collect();
    // The made-up layout has A where a US keyboard has Q, and no G.
    assert_eq!(seen, [(0xE04B, vk::LEFT), (0x10, b'Q'), (0x52, vk::INSERT)]);
}

#[test]
fn a_click_takes_the_mouse_and_focus_gives_it_back() {
    let world = World::new(&[]);
    let input = world.input;
    fake(|f| f.origin = Point { x: 100, y: 50 });
    world.message(wm::NULL, 0, 0);
    assert_eq!(fake(|f| (f.registered.clone(), f.clip)), (vec![WINDOW], None));
    world.message(wm::LBUTTONDOWN, 1, 0);
    let centre = Some(Rect { left: 600, top: 300, right: 601, bottom: 301 });
    assert_eq!(fake(|f| (f.clip, f.shown)), (centre, Some(false)));
    assert!(world.message(wm::SETCURSOR, 0, 1) && !world.message(wm::SETCURSOR, 0, 2));
    world.message(wm::ACTIVATE, 0, 0);
    assert_eq!(fake(|f| (f.clip, f.shown)), (None, Some(true)));
    world.message(wm::ACTIVATE, 1, 0);
    assert_eq!(fake(|f| f.clip), centre);
    // A menu lets it go; closing it takes it back, from another thread too.
    fake(|f| f.thread = 2);
    input.set_hud(true, false);
    assert_eq!(fake(|f| (f.clip, std::mem::take(&mut f.posted))), (None, vec![WINDOW]));
    world.message(wm::LBUTTONDOWN, 1, 0); // not while the menu is open
    assert!(!input.window.captured());
    input.set_hud(false, false);
    assert_eq!(fake(|f| f.clip), centre);
    // Closed while another window is in front: when the focus is back.
    input.set_hud(true, false);
    fake(|f| f.focus = false);
    input.set_hud(false, false);
    assert!(!input.window.captured());
    fake(|f| f.focus = true);
    world.message(wm::SETFOCUS, 0, 0);
    assert!(input.window.captured());
    world.message(wm::CLOSE, 0, 0);
    world.message(wm::SETFOCUS, 0, 0);
    assert!(!input.window.captured());
}

#[test]
fn mouse_frames() {
    let world = World::new(&[]);
    fake(|f| f.cursor = Some(Point { x: 250, y: 125 }));
    assert_eq!(world.input.latch(), MouseFrame::default()); // no window yet
    world.message(wm::NULL, 0, 0);
    assert!(world.input.latch().present); // the focus is new: starts over
    world.motion(5, -3);
    world.motion(1, 1);
    world.mouse(0x0001 | 0x0400, -240); // left down, wheel
    world.raw(host::Raw::Mouse(host::RawMouse { flags: 1, last_x: 900, ..Default::default() }));
    let frame = world.input.latch();
    let wanted = MouseFrame {
        dx: 6.0,
        dy: -2.0,
        wheel: -2.0,
        buttons: 1,
        pressed: 1,
        released: 0,
        x: 0.25,
        y: 0.25,
        present: true,
        captured: false,
    };
    assert_eq!(frame, wanted);
    world.message(wm::LBUTTONDOWN, 1, 0);
    let frame = world.input.latch();
    assert_eq!((frame.pressed, frame.buttons, frame.x, frame.captured), (0, 1, 0.5, true));
    fake(|f| f.focus = false); // no message came: the latch sees it
    let frame = world.input.latch();
    assert_eq!((frame.released, frame.buttons, frame.present), (1, 0, false));
    assert!(!world.input.window.captured());
}

#[test]
fn the_mouse_turns_the_camera_or_moves_the_stick() {
    let world = World::taken(&[]);
    world.pad();
    world.motion(30, 0);
    let pad = world.pad(); // no camera: the right stick
    assert!(pad.right_x > 0.3 && pad.right_y == 0.0);
    world.input.look(1);
    pass(16_000);
    world.motion(30, 5);
    assert_eq!(world.input.look(1), (30, 5));
    assert_eq!(world.pad().right_x, 0.0);
    // The weapon wheel: the stick points and holds, the camera gets nothing.
    world.input.set_hud(false, true);
    world.motion(140, 0);
    assert_eq!(world.input.look(1), (0, 0));
    assert_eq!((world.pad().right_x, world.pad().right_x), (1.0, 1.0));
    world.input.set_hud(false, false);
    assert_eq!(world.pad().right_x, 0.0);
    // Buttons and notches press the pad.
    world.mouse(0x0001 | 0x0004 | 0x0400, 120);
    let pad = world.pad();
    assert_eq!((pad.left_trigger, pad.right_trigger, pad.buttons), (1.0, 1.0, LEFT));
}

#[test]
fn a_pad_press_hides_the_free_pointer() {
    let world = World::new(&[]);
    let over = Point { x: 10, y: 10 };
    fake(|f| f.cursor = Some(over));
    world.message(wm::NULL, 0, 0);
    world.plug(0, PAD_A);
    world.pad();
    assert_eq!(fake(|f| std::mem::take(&mut f.posted)), [WINDOW]);
    world.message(wm::NULL, 0, 0);
    assert!(world.message(wm::SETCURSOR, 0, 1));
    assert!(!world.message(wm::MOUSEMOVE, 0, at(10, 10))); // it stayed
    assert!(world.message(wm::SETCURSOR, 0, 1));
    fake(|f| f.cursor = Some(Point { x: 11, y: 10 }));
    assert!(!world.message(wm::SETCURSOR, 0, 1));
    fake(|f| f.cursor = Some(over));
    assert!(!world.message(wm::SETCURSOR, 0, 1)); // shown until the next press
    PADS.with_borrow_mut(|p| p.pads = Default::default());
    let kept = World::new(&[("SCARLETT_PAD_HIDES_CURSOR", "0")]);
    fake(|f| f.posted.clear());
    kept.message(wm::NULL, 0, 0);
    kept.plug(0, PAD_A);
    kept.pad();
    assert_eq!(fake(|f| f.posted.clone()), []);
}

// ---- the world map

const HANDLER: usize = 0x100;

fn map_open(vars: &[(&str, &str)]) -> World {
    let world = World::new(vars);
    world.message(wm::NULL, 0, 0);
    assert!(world.input.map.seen(HANDLER, true, true));
    world.input.set_hud(false, false); // the title's HUD, each frame: the map lets the mouse go
    world
}

/// `n` pad readings 16 ms apart, the map open all along.
fn pads(world: &World, n: usize) -> Vec<u32> {
    let one = |_| {
        world.input.map.seen(HANDLER, true, true);
        world.pad().buttons
    };
    (0..n).map(one).collect()
}

#[test]
fn a_click_on_the_map_is_a_short_press() {
    let world = map_open(&[]);
    assert_eq!(log(), ["input: the world map is open (mouse cursor, click, drag, wheel)"]);
    world.message(wm::MOUSEMOVE, 0, at(500, 250));
    assert!(!world.input.map.take().1); // it has not moved yet: the pad's cursor stays
    world.message(wm::LBUTTONDOWN, 1, at(500, 250));
    let (input, some) = world.input.map.take();
    assert_eq!((some, input.cursor, input.x, input.y), (true, true, 0.5, 0.5));
    assert_eq!(pads(&world, 1), [0]); // on the up, not the down
    world.message(wm::LBUTTONUP, 0, at(501, 250));
    assert_eq!(pads(&world, 5), [A, A, A, 0, 0]); // 60 ms
    assert!(!world.input.window.captured()); // the click did not take the mouse for the camera
    for (down, up, wparam, button) in [
        (wm::RBUTTONDOWN, wm::RBUTTONUP, 0, B),
        (wm::MBUTTONDOWN, wm::MBUTTONUP, 0, X),
        (wm::XBUTTONDOWN, 0x20C, 1 << 16, LEFT_SHOULDER),
        (wm::XBUTTONDOWN, 0x20C, 2 << 16, RIGHT_SHOULDER),
    ] {
        world.message(down, wparam, at(500, 250));
        world.message(up, wparam, at(500, 250));
        assert_eq!(pads(&world, 5), [button, button, button, 0, 0]);
    }
}

#[test]
fn a_click_lasts_two_polls_when_they_are_far_apart() {
    let world = map_open(&[]);
    world.message(wm::RBUTTONDOWN, 0, at(5, 5));
    pass(70_000 - 16_000); // 70 ms at the first poll
    assert_eq!(pads(&world, 3), [B, B, 0]);
    world.message(wm::RBUTTONDOWN, 0, at(5, 5));
    pass(150_000 - 16_000); // too old
    assert_eq!(pads(&world, 1), [0]);
}

#[test]
fn a_drag_adds_up_until_it_is_taken() {
    let world = map_open(&[("SCARLETT_MAP_DRAG_INVERT", "1")]);
    let map = &world.input.map;
    world.message(wm::LBUTTONDOWN, 1, at(100, 100));
    world.message(wm::MOUSEMOVE, 1, at(103, 100)); // 3 pixels: no drag yet
    assert!(!map.take().0.drag);
    world.message(wm::MOUSEMOVE, 1, at(110, 100));
    world.message(wm::MOUSEMOVE, 1, at(150, 125));
    let input = map.take().0;
    assert!(input.drag && input.drag_invert && input.drag_sens == 2.5);
    assert_eq!((input.from_x, input.from_y, input.to_x, input.to_y), (0.1, 0.2, 0.15, 0.25));
    assert_eq!((input.drag_dx, input.drag_dy), (50, 25));
    assert!(!map.take().0.drag);
    world.message(wm::LBUTTONUP, 0, at(150, 125));
    assert_eq!(pads(&world, 1), [0]); // a drag is no click
    // An up outside the window is never told: the next move without the button ends it.
    world.message(wm::LBUTTONDOWN, 1, at(100, 100));
    world.message(wm::MOUSEMOVE, 0, at(200, 200));
    assert!(!map.take().0.drag);
}

#[test]
fn the_wheel_zooms() {
    let world = map_open(&[]);
    let wheel = |delta: i16| world.message(wm::MOUSEWHEEL, usize::from(delta as u16) << 16, 0);
    wheel(120);
    wheel(60);
    assert_eq!(world.input.map.take().0.wheel, 180);
    for _ in 0..20 {
        wheel(-120);
    }
    assert_eq!(world.input.map.take().0.wheel, -1440);
    let world = map_open(&[("SCARLETT_MAP_MOUSE", "wheel")]);
    world.message(wm::LBUTTONDOWN, 1, 0);
    assert!(world.input.window.captured()); // wheel-only: the mouse stays the camera's
    world.mouse(0x0400, 120);
    let pad = world.pad();
    assert_eq!((pad.right_trigger, pad.left_trigger, pad.buttons), (1.0, 0.0, 0));
}

#[test]
fn who_has_the_map() {
    let world = map_open(&[]);
    let map = &world.input.map;
    let point = || {
        world.message(wm::MOUSEMOVE, 0, at(10, 10));
        world.message(wm::MOUSEMOVE, 0, at(20, 20));
        map.take().0.cursor
    };
    assert!(point());
    assert!(world.message(wm::SETCURSOR, 0, 1)); // the map draws its own
    world.plug(0, PAD_A); // a pad takes the cursor back
    world.pad();
    assert!(!map.take().0.cursor);
    assert!(point());
    // Another handler's going changes nothing; the live one's does.
    assert!(!map.seen(HANDLER + 1, false, false));
    assert!(map.take().0.cursor && map.open());
    assert!(!map.seen(HANDLER, false, false));
    assert!(!map.take().0.cursor && !map.open());
    // Not updated for 250 ms: shut.
    map.seen(HANDLER, true, true);
    pass(250_000);
    assert!(map.open());
    pass(1);
    assert!(!map.open());
    let off = World::new(&[("SCARLETT_MAP_MOUSE", "0")]);
    assert!(!off.input.map.seen(HANDLER, true, true));
}

#[test]
fn a_button_held_as_the_map_opens_is_not_the_maps() {
    let world = World::begun(&[]);
    fake(|f| f.down = vec![vk::LBUTTON]);
    world.input.map.seen(HANDLER, true, true);
    world.input.set_hud(false, false);
    world.message(wm::LBUTTONDOWN, 1, at(5, 5));
    world.message(wm::LBUTTONUP, 0, at(5, 5));
    assert_eq!(pads(&world, 1), [0]);
    world.message(wm::LBUTTONDOWN, 1, at(5, 5));
    world.message(wm::LBUTTONUP, 0, at(5, 5));
    assert_eq!(pads(&world, 1), [A]);
}

#[test]
fn the_script_works_the_map() {
    let script = "0s cursor 0.5 0.5;0.001s press mouse left 0;0.002s wheel 2";
    let world = World::new(&[("SCARLETT_INPUT_SCRIPT", script)]);
    world.message(wm::NULL, 0, 0);
    world.input.map.seen(HANDLER, true, true);
    assert_eq!(world.pad().buttons, A);
    let input = world.input.map.take().0;
    assert_eq!((input.cursor, input.x, input.y, input.wheel), (true, 0.5, 0.5, 240));
}
