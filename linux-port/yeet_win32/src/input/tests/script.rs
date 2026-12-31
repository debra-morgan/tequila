//! The input script: every kind of step, bad ones, and its timing on the made-up clock.

use super::*;
use crate::input::gameinput::{A, B, KEYBOARD, MENU, PAD};
use crate::input::keys::vk;
use crate::input::script::{Action, Awaited, Script, Step, Wait, WatchKind, key_named};

const INLINE: &[char] = &[';', '\n'];

fn steps(text: &str) -> Vec<(usize, u64, Action)> {
    let script = Script::parse(text, INLINE).unwrap();
    script.steps.iter().map(|&Step { segment, at_us, action }| (segment, at_us, action)).collect()
}

#[test]
fn every_kind_of_step() {
    use Action::*;
    let text = "1s press A; 2.5s press menu 300 # comment; 4s DOWN b\n4s up B;; \
                5s press key W; 6s down key 0x0D; 7s mouse -30 200; 8s cursor 0.5 1; \
                9s press mouse RIGHT 80; 10s wheel -3";
    assert_eq!(
        steps(text),
        [
            (0, 1_000_000, Pad(A, true)),
            (0, 1_150_000, Pad(A, false)),
            (0, 2_500_000, Pad(MENU, true)),
            (0, 2_800_000, Pad(MENU, false)),
            (0, 4_000_000, Pad(B, true)),
            (0, 4_000_000, Pad(B, false)),
            (0, 5_000_000, Key(b'W', true)),
            (0, 5_150_000, Key(b'W', false)),
            (0, 6_000_000, Key(vk::RETURN, true)),
            (0, 7_000_000, Mouse(-30, 200)),
            (0, 8_000_000, Cursor(0.5, 1.0)),
            (0, 9_000_000, Button(1, true)),
            (0, 9_080_000, Button(1, false)),
            (0, 10_000_000, Wheel(-3)),
        ]
    );
}

#[test]
fn waits_part_the_steps() {
    let text = "3s press A 0;1s press B 0;wait screen main_menu;1s wheel 1;WAIT text \"two words\" \
                20s;wait pipelines 60;0s wheel 2";
    let script = Script::parse(text, INLINE).unwrap();
    let wait = |kind, text: &str, timeout_s| Wait {
        on: Awaited::Event(kind),
        text: text.into(),
        timeout_s,
    };
    let pipelines =
        Wait { on: Awaited::Pipelines, text: "pipelines".into(), timeout_s: Some(60.0) };
    assert_eq!(
        script.waits,
        [
            wait(WatchKind::Screen, "main_menu", None),
            wait(WatchKind::Text, "two words", Some(20.0)),
            pipelines
        ]
    );
    let order: Vec<_> = script.steps.iter().map(|s| (s.segment, s.at_us)).collect();
    let s = 1_000_000;
    assert_eq!(order, [(0, s), (0, s), (0, 3 * s), (0, 3 * s), (1, s), (3, 0)]);
}

#[test]
fn a_bad_step_refuses_the_script() {
    for bad in [
        "press A",
        "1 press A",
        "-1s press A",
        "1s press",
        "1s press Q",
        "1s hold A",
        "1s press A -5",
        "1s press A 5x",
        "1s press key",
        "1s press key F13",
        "1s press key 0xFF",
        "1s mouse 1",
        "1s mouse 1 100001",
        "1s cursor 0.5",
        "1s cursor 0.5 1.5",
        "1s wheel 101",
        "1s wheel 1 2",
        "1s press mouse X3",
        "wait",
        "wait screen",
        "wait screen \"open",
        "wait text a 0",
        "wait text a 5x",
        "wait door a",
    ] {
        let text = format!("1s press A;{bad}");
        assert_eq!(Script::parse(&text, INLINE), Err(bad.to_owned()));
    }
    let long = "x".repeat(64);
    assert!(Script::parse(&format!("wait text {long}"), INLINE).is_err());
    assert!(Script::parse(&"1s up A;".repeat(512), INLINE).is_ok());
    assert!(Script::parse(&"1s up A;".repeat(513), INLINE).is_err());
    assert!(Script::parse(&"wait text a;".repeat(65), INLINE).is_err());
    let world = World::new(&[("SCARLETT_INPUT_SCRIPT", "0s press A;1s press Q # no")]);
    assert_eq!(world.pad().buttons, 0);
    let line = "input: script: ERROR: bad step \"1s press Q \"; the whole script is refused";
    assert_eq!(log(), [line]);
}

#[test]
fn key_names() {
    for (name, key) in [
        ("enter", vk::RETURN),
        ("Esc", vk::ESCAPE),
        ("w", b'W'),
        ("7", b'7'),
        ("F1", vk::F1),
        ("f12", vk::F1 + 11),
        ("0x0D", 13),
        ("015", 13),
        ("13", 13),
        ("SHIFT", vk::LSHIFT),
        ("CTRL", vk::LCONTROL),
        ("ALT", vk::LMENU),
    ] {
        assert_eq!(key_named(name), Some(key), "{name}");
    }
    for name in ["", "F0", "F13", "00", "256", "0x", "wasd", "-1"] {
        assert_eq!(key_named(name), None, "{name}");
    }
}

/// A world whose process is `age` seconds old.
fn playing(script: &str, age: u64) -> World {
    fake(|f| f.age = age * 1_000_000);
    World::new(&[("SCARLETT_INPUT_SCRIPT", script)])
}

#[test]
fn times_count_from_the_start_of_the_process() {
    let world = playing("10s press A 100; 10s press key W 50", 9);
    fake(|f| f.focus = false); // focused or not
    assert_eq!(world.pad().buttons, 0);
    assert!(!world.input.script_pressing.load(Ordering::SeqCst));
    pass(984_000);
    let pad = world.pad();
    assert_eq!((pad.buttons, pad.left_y), (A, 1.0));
    assert!(world.input.script_pressing.load(Ordering::SeqCst));
    let keys = world.read(KEYBOARD).keys;
    assert_eq!((keys.len(), keys[0].scan_code, keys[0].virtual_key), (1, 0x11, b'W'));
    // The up waits for the third reading that has the button.
    pass(200_000);
    assert_eq!(world.read(PAD).pad.unwrap().buttons, A);
    assert_eq!(world.pad().buttons, A);
    assert_eq!(world.pad(), PadState::default());
    assert!(!world.input.script_pressing.load(Ordering::SeqCst));
    assert_eq!(
        log(),
        [
            "input: script: inline (4 steps)",
            "input: script: 0x4 down at 10.02 s",
            "input: script: key 0x57 down at 10.02 s",
            "input: script: key 0x57 up at 10.22 s",
            "input: script: 0x4 up (3 reads) at 10.25 s",
        ]
    );
}

#[test]
fn a_button_nobody_reads_goes_up_after_ten_seconds() {
    let world = playing("0s press A 0", 1);
    // Only the keyboard is read.
    world.read(KEYBOARD);
    pass(9_999_999);
    world.read(KEYBOARD);
    assert!(world.input.script_pressing.load(Ordering::SeqCst));
    pass(1);
    world.read(KEYBOARD);
    assert!(!world.input.script_pressing.load(Ordering::SeqCst));
    assert_eq!(
        log()[2..],
        [
            "input: script: ERROR:  the title read the pad 0 times in 10 s while the button was \
             down; letting go",
            "input: script: 0x4 up (0 reads) at 11.00 s",
        ]
    );
}

#[test]
fn a_wait_for_a_screen_starts_the_clock_at_its_event() {
    let world = playing("1s wheel 1;2s down key W;3s up key W;wait screen menu;0.5s wheel 2", 0);
    let start = fake(|f| f.now);
    // Armed from the last press before it.
    assert_eq!(
        fake(|f| f.armed.clone()),
        Some((WatchKind::Screen, "menu".into(), start + 2_000_000))
    );
    pass(4_000_000);
    world.read(KEYBOARD);
    pass(60_000_000);
    world.read(KEYBOARD);
    fake(|f| f.met = Some(f.now - 400_000));
    world.read(KEYBOARD);
    pass(100_000);
    world.read(KEYBOARD);
    assert_eq!(
        log()[2..],
        [
            "input: script: wheel 1 at 4.00 s",
            "input: script: key 0x57 down at 4.00 s",
            "input: script: key 0x57 up at 4.00 s",
            "input: script: waiting for screen \"menu\" at 4.00 s",
            "input: script: wait screen met, 59.60 s after it began",
            "input: script: wheel 2 at 0.50 s",
        ]
    );
}

#[test]
fn a_wait_times_out_and_the_next_is_armed() {
    let world = playing("wait text a 5s;1s down key W;wait text b;0s wheel 1", 0);
    world.read(KEYBOARD);
    pass(4_999_999);
    world.read(KEYBOARD);
    assert_eq!(log().len(), 3);
    pass(1);
    world.read(KEYBOARD);
    assert_eq!(log(), ["input: script: ERROR: wait text timed out after 5 s; going on"]);
    let now = fake(|f| f.now);
    assert_eq!(fake(|f| f.armed.clone()), Some((WatchKind::Text, "b".into(), now + 1_000_000)));
}

#[test]
fn a_wait_for_pipelines_needs_five_idle_seconds() {
    let world = playing("wait pipelines;0s wheel 1", 0);
    world.read(KEYBOARD);
    fake(|f| f.pipelines_idle = true);
    world.read(KEYBOARD);
    pass(4_000_000);
    fake(|f| f.pipelines_idle = false); // more to compile: over again
    world.read(KEYBOARD);
    fake(|f| f.pipelines_idle = true);
    pass(1_000_000);
    world.read(KEYBOARD);
    pass(4_999_999);
    world.read(KEYBOARD);
    log();
    pass(1);
    world.read(KEYBOARD);
    assert_eq!(
        log(),
        [
            "input: script: wait pipelines met, 10.00 s after it began",
            "input: script: wheel 1 at 0.00 s",
        ]
    );
}

#[test]
fn a_script_from_a_file() {
    let name = format!("yeet_win32-input-script-{}", std::process::id());
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, "# a run\r\n0s down key W\r\n1s up key W\r\nwait screen a\r\n").unwrap();
    World::new(&[("SCARLETT_INPUT_SCRIPT", path.to_str().unwrap())]);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(log(), ["input: script: from a file (2 steps)", "input: script: 1 waits"]);
}
