//! The whole of the input on a made-up system (host/stand_in.rs), called as the title calls it:
//! through the object's vtables, the message hook and the C interface's functions.

mod maths;
mod objects;
mod play;
mod script;

use std::cell::RefCell;
use std::ffi::c_void;

use super::gameinput::{KeyState, PadState};
use super::host::{self, fake};
use super::xinput::{XINPUT_GAMEPAD, XINPUT_STATE, XINPUT_VIBRATION, XInput};
use super::*;

pub const WINDOW: usize = 1;

/// The tests' XInput: this thread's pads and what was sent to them.
#[derive(Default)]
pub struct FakePads {
    pub pads: [Option<XINPUT_STATE>; 4],
    pub vibrated: Vec<(u32, u16, u16)>,
}
thread_local!(pub static PADS: RefCell<FakePads> = RefCell::default());

struct FakeXInput;
impl XInput for FakeXInput {
    fn state(&self, slot: u32) -> Option<XINPUT_STATE> {
        PADS.with_borrow(|p| p.pads[slot as usize])
    }
    fn vibrate(&self, slot: u32, v: XINPUT_VIBRATION) {
        PADS.with_borrow_mut(|p| p.vibrated.push((slot, v.wLeftMotorSpeed, v.wRightMotorSpeed)));
    }
}

/// An IGameInput and its objects, by vtable offset.
#[derive(Clone, Copy)]
pub struct Api(pub *const c_void);

/// The function at `offset` in `object`'s vtable.
fn slot<F: Copy>(object: *const c_void, offset: usize) -> F {
    assert_eq!(size_of::<F>(), 8);
    // SAFETY: one of our objects; the caller names the slot's type.
    unsafe { object.cast::<*const u8>().read().add(offset).cast::<F>().read() }
}

pub type Out = *mut *const c_void;

impl Api {
    pub fn current(self, kinds: u32, device: *const c_void) -> Result<*const c_void, i32> {
        let f: extern "win64" fn(*const c_void, u32, *const c_void, Out) -> i32 = slot(self.0, 0x20);
        let mut out = std::ptr::dangling();
        match f(self.0, kinds, device, &mut out) {
            0 => Ok(out),
            hr => {
                assert!(out.is_null());
                Err(hr)
            }
        }
    }

    pub fn relative(
        self,
        forward: bool,
        of: *const c_void,
        kinds: u32,
        device: *const c_void,
    ) -> Result<*const c_void, i32> {
        let f: extern "win64" fn(*const c_void, *const c_void, u32, *const c_void, Out) -> i32 =
            slot(self.0, if forward { 0x28 } else { 0x30 });
        let mut out = std::ptr::dangling();
        match f(self.0, of, kinds, device, &mut out) {
            0 => Ok(out),
            hr => {
                assert!(out.is_null());
                Err(hr)
            }
        }
    }
}

pub fn release(reading: *const c_void) -> u32 {
    slot::<extern "win64" fn(*const c_void) -> u32>(reading, 0x10)(reading)
}

/// What the title can ask of a reading.
#[derive(Debug, PartialEq)]
pub struct Seen {
    pub kind: u32,
    pub sequence: u64,
    pub timestamp: u64,
    pub pad: Option<PadState>,
    pub keys: Vec<KeyState>,
}

pub fn see(reading: *const c_void) -> Seen {
    let kind = slot::<extern "win64" fn(*const c_void) -> u32>(reading, 0x18)(reading);
    let mut pad = PadState::default();
    let state: extern "win64" fn(*const c_void, *mut PadState) -> bool = slot(reading, 0xb0);
    let pad = state(reading, &mut pad).then_some(pad);
    let count = slot::<extern "win64" fn(*const c_void) -> u32>(reading, 0x70)(reading);
    let mut keys = vec![KeyState::default(); count as usize];
    let get: extern "win64" fn(*const c_void, u32, *mut KeyState) -> u32 = slot(reading, 0x78);
    assert_eq!(get(reading, count, keys.as_mut_ptr()), count);
    Seen {
        kind,
        sequence: slot::<extern "win64" fn(*const c_void, u32) -> u64>(reading, 0x20)(reading, kind),
        timestamp: slot::<extern "win64" fn(*const c_void) -> u64>(reading, 0x28)(reading),
        pad,
        keys,
    }
}

/// One process's input.
#[derive(Clone, Copy)]
pub struct World {
    pub input: &'static Input,
    pub hub: &'static Hub,
    pub api: Api,
    pub present: &'static Present,
}

impl World {
    pub fn new(vars: &[(&str, &str)]) -> World {
        let settings = Settings::read(|name| {
            vars.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string())
        });
        let input: &'static Input = Box::leak(Box::new(Input::new(settings)));
        let present: &'static Present = Box::leak(Box::new(Present::new()));
        let hub = Hub::with(Box::new(Poll::new(input, Pads::new(Some(&FakeXInput), present))));
        World { input, hub, api: Api(std::ptr::from_ref(&hub.object).cast()), present }
    }

    /// After the window's first message and the title's first keyboard poll, which starts the
    /// keys over (the focus is new to it).
    pub fn begun(vars: &[(&str, &str)]) -> World {
        let world = World::new(vars);
        world.message(wm::NULL, 0, 0);
        world.read(gameinput::KEYBOARD);
        world
    }

    /// With the window's first message and the mouse taken by a click.
    pub fn taken(vars: &[(&str, &str)]) -> World {
        let world = World::new(vars);
        world.message(wm::LBUTTONDOWN, 1, 0);
        assert!(world.input.window.captured());
        world
    }

    pub fn device(&self, index: usize) -> *const c_void {
        std::ptr::from_ref(&self.hub.devices[index]).cast()
    }

    pub fn message(&self, message: u32, wparam: usize, lparam: isize) -> bool {
        self.input.message(WINDOW, message, wparam, lparam)
    }

    /// The reading the title gets from device `index` now.
    pub fn read(&self, index: usize) -> Seen {
        let reading = self.api.current(u32::MAX, self.device(index)).unwrap();
        let seen = see(reading);
        release(reading);
        seen
    }

    /// The pad 16 ms from now.
    pub fn pad(&self) -> PadState {
        pass(16_000);
        self.read(gameinput::PAD).pad.unwrap()
    }

    pub fn plug(&self, slot: usize, pad: XINPUT_GAMEPAD) {
        PADS.with_borrow_mut(|p| {
            let packet = p.pads[slot].map_or(1, |s| s.dwPacketNumber + 1);
            p.pads[slot] = Some(XINPUT_STATE { dwPacketNumber: packet, Gamepad: pad });
        });
        self.present.probe(&FakeXInput);
    }

    pub fn raw(&self, raw: host::Raw) {
        fake(|f| f.raw = Some(raw));
        self.message(wm::INPUT, 0, 0);
    }

    pub fn key(&self, make_code: u16, flags: u16) {
        self.raw(host::Raw::Keyboard(host::RawKeyboard { make_code, flags, ..Default::default() }));
    }

    pub fn motion(&self, last_x: i32, last_y: i32) {
        self.raw(host::Raw::Mouse(host::RawMouse { last_x, last_y, ..Default::default() }));
    }

    pub fn mouse(&self, button_flags: u16, wheel: i16) {
        let button_data = wheel as u16;
        self.raw(host::Raw::Mouse(host::RawMouse {
            button_flags,
            button_data,
            ..Default::default()
        }));
    }
}

pub use super::window::wm;

pub fn pass(us: u64) {
    fake(|f| f.now += us);
}

pub fn log() -> Vec<String> {
    fake(|f| std::mem::take(&mut f.log))
}

pub fn at(x: i32, y: i32) -> isize {
    (x & 0xFFFF | y << 16) as isize
}
