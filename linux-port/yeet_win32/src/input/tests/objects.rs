//! The objects: layouts, vtables, readings and their history, devices and callbacks.

use std::mem::offset_of;

use super::*;
use crate::input::gameinput::*;

#[test]
fn layouts() {
    assert_eq!((size_of::<PadState>(), size_of::<KeyState>()), (28, 12));
    assert_eq!(offset_of!(PadState, right_y), 24);
    assert_eq!((offset_of!(KeyState, virtual_key), offset_of!(KeyState, dead_key)), (8, 9));
    assert_eq!((offset_of!(DeviceInfo, id), offset_of!(DeviceInfo, root_id)), (0x20, 0x40));
    assert_eq!(offset_of!(DeviceInfo, supported_input), 0x68);
    assert_eq!(size_of::<DeviceInfo>(), 0x140);
    // src/input/input_pc.h.
    assert_eq!((size_of::<MouseFrame>(), offset_of!(MouseFrame, present)), (36, 32));
    assert_eq!((size_of::<MapInput>(), offset_of!(MapInput, drag_dx)), (52, 32));
    assert_eq!((offset_of!(MapInput, x), offset_of!(MapInput, drag)), (4, 12));
    assert_eq!((offset_of!(MapInput, drag_sens), offset_of!(MapInput, drag_invert)), (44, 48));
}

#[test]
fn every_slot_answers() {
    let world = World::new(&[]);
    let input = world.api.0;
    type Plain<R> = extern "win64" fn(*const c_void) -> R;
    type Query = extern "win64" fn(*const c_void, *const c_void, Out) -> i32;
    let reading = world.api.current(GAMEPAD_KIND, std::ptr::null()).unwrap();
    for object in [input, world.device(PAD), reading] {
        let mut out = std::ptr::dangling();
        let hr = slot::<Query>(object, 0)(object, std::ptr::null(), &mut out);
        assert_eq!((hr, out), (0x8000_4002_u32 as i32, std::ptr::null()));
    }
    for object in [input, world.device(PAD)] {
        assert_eq!(slot::<Plain<u32>>(object, 0x08)(object), 1);
        assert_eq!(slot::<Plain<u32>>(object, 0x10)(object), 1);
    }
    let not_implemented = |object: *const c_void, offsets: &[usize]| {
        for &offset in offsets {
            let hr = slot::<Plain<i32>>(object, offset)(object);
            assert_eq!(hr, 0x8000_4001_u32 as i32, "{offset:#x}");
        }
    };
    not_implemented(input, &[0x38, 0x40, 0x70, 0x78, 0x88, 0x90, 0x98, 0xa0]);
    not_implemented(world.device(PAD), &[0x30, 0x40, 0x48, 0x58, 0x60, 0x68, 0x70, 0xa0]);
    for offset in
        [0x40, 0x48, 0x50, 0x58, 0x60, 0x68, 0x80, 0x88, 0x90, 0x98, 0xa0, 0xa8, 0xb8, 0xc0]
    {
        assert_eq!(slot::<Plain<usize>>(reading, offset)(reading), 0, "{offset:#x}");
    }
    pass(5);
    assert_eq!(slot::<Plain<u64>>(input, 0x18)(input), host::now_us());
    let mut out = std::ptr::dangling();
    assert!(!slot::<extern "win64" fn(*const c_void, Out) -> bool>(reading, 0x38)(
        reading, &mut out
    ));
    assert!(out.is_null());
    slot::<extern "win64" fn(*const c_void, Out)>(reading, 0x30)(reading, &mut out);
    assert_eq!(out, world.device(PAD));
    let unregister: extern "win64" fn(*const c_void, u64, u64) -> bool = slot(input, 0x68);
    assert!(unregister(input, 2, 0));
    release(reading);
}

#[test]
fn devices_say_what_they_are() {
    let world = World::new(&[]);
    let input = world.api.0;
    let find: extern "win64" fn(*const c_void, *const [u8; 32], Out) -> i32 = slot(input, 0x80);
    let mut out = std::ptr::null();
    for (index, kind, motors) in [(PAD, 0x4_0000, 3), (KEYBOARD, 0x10, 0)] {
        let device = world.device(index);
        type Info = extern "win64" fn(*const c_void) -> *const DeviceInfo;
        // SAFETY: a device's info lives as long as the process.
        let info = unsafe { &*slot::<Info>(device, 0x18)(device) };
        assert_eq!((info.size, info.supported_input, info.rumble_motors), (0x140, kind, motors));
        assert!(info.id.starts_with(b"scarlett-pc-input\0") && info.id[31] == index as u8 + 1);
        assert_eq!(info.id, info.root_id);
        assert_eq!(slot::<extern "win64" fn(*const c_void) -> u32>(device, 0x20)(device), 3);
        assert_eq!((find(input, &info.id, &mut out), out), (0, device));
    }
    assert_eq!((find(input, &[1; 32], &mut out), out), (DEVICE_NOT_FOUND, std::ptr::null()));
    assert_eq!(find(input, std::ptr::null(), &mut out), 0x8007_0057_u32 as i32);
}

#[test]
fn registration_calls_back_at_once_for_the_devices_there() {
    type Call = (u64, *const c_void, u32, u32);
    extern "win64" fn record(
        token: u64,
        calls: *mut c_void,
        device: *const Device,
        _: u64,
        now: u32,
        before: u32,
    ) {
        // SAFETY: the test's list, used on its thread only.
        unsafe { (*calls.cast::<Vec<Call>>()).push((token, device.cast(), now, before)) };
    }
    type Callback = extern "win64" fn(u64, *mut c_void, *const Device, u64, u32, u32);
    type Register = extern "win64" fn(
        *const c_void,
        *const c_void,
        u32,
        u32,
        u32,
        *mut c_void,
        Option<Callback>,
        *mut u64,
    ) -> i32;
    let world = World::new(&[]);
    let input = world.api.0;
    let register: Register = slot(input, 0x48);
    let run = |device, kinds, status, enumeration| {
        let (mut calls, mut token) = (Vec::<Call>::new(), 0);
        let context = (&raw mut calls).cast();
        let hr =
            register(input, device, kinds, status, enumeration, context, Some(record), &mut token);
        assert_eq!(hr, 0);
        assert!(token >= 2 && calls.iter().all(|c| c.0 == token && c.2 == 3 && c.3 == 0));
        calls.iter().map(|c| c.1).collect::<Vec<_>>()
    };
    let (pad, keyboard, any) = (world.device(PAD), world.device(KEYBOARD), std::ptr::null());
    assert_eq!(run(any, GAMEPAD_KIND, 1, 2), [pad]);
    assert_eq!(run(any, GAMEPAD_KIND | KEYBOARD_KIND, 3, 1), [pad, keyboard]);
    assert_eq!(run(keyboard, u32::MAX, 1, 2), [keyboard]);
    assert!(run(any, GAMEPAD_KIND, 1, 0).is_empty());
    assert!(run(any, GAMEPAD_KIND, 2, 2).is_empty());
    let mut token = 7;
    let null = std::ptr::null_mut();
    let hr = register(input, any, GAMEPAD_KIND, 1, 2, null, None, &mut token);
    assert_eq!((hr, token), (0x8007_0057_u32 as i32, 7));
}

#[test]
fn a_reading_per_change_kept_sixteen_deep() {
    let world = World::new(&[]);
    let any = std::ptr::null();
    let first = world.api.current(KEYBOARD_KIND, any).unwrap();
    world.message(wm::NULL, 0, 0);
    let mut last = first;
    for i in 0..15 {
        world.key(0x11, i & 1); // W down, up
        pass(100);
        last = world.api.current(KEYBOARD_KIND, any).unwrap();
        let again = world.api.current(KEYBOARD_KIND, any).unwrap();
        assert_eq!(last, again); // nothing changed: the same reading
        assert_eq!((release(again), release(last)), (2, 1)); // the history still holds it
    }
    let count = |forward: bool, from: *const c_void| {
        let (mut n, mut at) = (0, from);
        while let Ok(next) = world.api.relative(forward, at, KEYBOARD_KIND, any) {
            release(next);
            (n, at) = (n + 1, next);
        }
        (n, at)
    };
    assert_eq!(count(true, first), (15, last));
    assert_eq!(count(false, last), (15, first));
    // The kind of another device finds nothing; another device than the reading's is refused.
    let not_found = world.api.relative(true, first, GAMEPAD_KIND, any);
    assert_eq!(not_found, Err(READING_NOT_FOUND));
    let refused = world.api.relative(true, first, KEYBOARD_KIND, world.device(PAD));
    assert_eq!(refused, Err(0x8007_0057_u32 as i32));
    // One more and the first is out of the history, alive only for who holds it.
    world.key(0x1E, 0);
    release(world.api.current(KEYBOARD_KIND, any).unwrap());
    assert_eq!(world.api.relative(true, first, KEYBOARD_KIND, any), Err(REFERENCE_TOO_OLD));
    assert_eq!(see(first).keys, []);
    assert_eq!(release(first), 0);
}

#[test]
fn the_newest_of_both_devices() {
    let world = World::new(&[]);
    let null = std::ptr::null();
    let both = GAMEPAD_KIND | KEYBOARD_KIND;
    let kind = || {
        let reading = world.api.current(both, null).unwrap();
        let kind = see(reading).kind;
        release(reading);
        kind
    };
    assert_eq!(kind(), GAMEPAD_KIND); // the same time: the first device's
    pass(10_000);
    world.message(wm::NULL, 0, 0);
    // Not bound to the pad, so only the keyboard changes.
    world.key(0x23, 0);
    assert_eq!(kind(), KEYBOARD_KIND);
    assert_eq!(world.api.current(0x20, null), Err(READING_NOT_FOUND));
    assert_eq!(world.api.current(both, world.api.0), Err(0x8007_0057_u32 as i32));
}

#[test]
fn values_out_of_a_reading() {
    let world = World::begun(&[]);
    world.key(0x11, 0);
    world.key(0x1E, 0);
    let keys = world.api.current(KEYBOARD_KIND, std::ptr::null()).unwrap();
    let get: extern "win64" fn(*const c_void, u32, *mut KeyState) -> u32 = slot(keys, 0x78);
    let mut out = [KeyState::default(); 3];
    assert_eq!(get(keys, 1, out.as_mut_ptr()), 1);
    assert_eq!(out.map(|k| k.virtual_key), [b'W', 0, 0]);
    assert_eq!(get(keys, 3, out.as_mut_ptr()), 2);
    assert_eq!(get(keys, 3, std::ptr::null_mut()), 0);
    let state: extern "win64" fn(*const c_void, *mut PadState) -> bool = slot(keys, 0xb0);
    let mut pad = PadState { buttons: 9, ..Default::default() };
    assert!(!state(keys, &mut pad));
    assert_eq!(pad.buttons, 9);
    let number: extern "win64" fn(*const c_void, u32) -> u64 = slot(keys, 0x20);
    assert!(number(keys, KEYBOARD_KIND) > 2);
    assert_eq!(number(keys, GAMEPAD_KIND), 0);
    release(keys);
}
