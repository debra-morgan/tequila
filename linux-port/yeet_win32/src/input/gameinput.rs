//! The IGameInput the title gets: PengVIn's object model (its crates/pengvin-hle/src/modules/
//! gameinput.rs), the GameInput v0 ABI as far as the title uses it (notes/input.md lists the
//! callers). Two devices, both always connected, so no device callback runs after registration:
//! one gamepad and one keyboard. A reading is made when the title asks for the current one, a new
//! one per change, `HISTORY` deep per device for next/previous lookups.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::host;
use crate::HRESULT;
use crate::sys::locked;

const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;

pub const KEYBOARD_KIND: u32 = 0x10;
pub const GAMEPAD_KIND: u32 = 0x4_0000;
const CONNECTED: u32 = 0x1;
/// Connected, input enabled.
pub const STATUS: u32 = 0x3;

// GameInputGamepadButtons; the title tests these bits in FUN_1407a4150.
pub const MENU: u32 = 0x1;
pub const VIEW: u32 = 0x2;
pub const A: u32 = 0x4;
pub const B: u32 = 0x8;
pub const X: u32 = 0x10;
pub const Y: u32 = 0x20;
pub const UP: u32 = 0x40;
pub const DOWN: u32 = 0x80;
pub const LEFT: u32 = 0x100;
pub const RIGHT: u32 = 0x200;
pub const LEFT_SHOULDER: u32 = 0x400;
pub const RIGHT_SHOULDER: u32 = 0x800;
pub const LEFT_STICK: u32 = 0x1000;
pub const RIGHT_STICK: u32 = 0x2000;

pub const PAD: usize = 0;
pub const KEYBOARD: usize = 1;
pub const DEVICES: usize = 2;

const HISTORY: usize = 16;
/// The most keys one reading has.
pub const MAX_KEYS: usize = 64;

/// `GameInputGamepadState`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadState {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

impl PadState {
    fn axes(&self) -> [f32; 6] {
        let PadState { buttons: _, left_trigger, right_trigger, left_x, left_y, right_x, right_y } =
            *self;
        [left_trigger, right_trigger, left_x, left_y, right_x, right_y]
    }
    /// A button, or a stick or trigger past a quarter.
    pub fn pressed(&self) -> bool {
        self.buttons != 0 || self.axes().iter().any(|v| v.abs() > 0.25)
    }
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyState {
    pub scan_code: u32,
    pub code_point: u32,
    pub virtual_key: u8,
    pub dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// Where the devices' values come from. Called with the hub's lock held.
pub trait Source: Send {
    /// What device `index` reads now; `None` keeps its newest reading.
    fn sample(&mut self, index: usize) -> Option<Value>;
    /// The title is handed this pad reading as the current one.
    fn handed(&mut self, pad: &PadState);
    fn rumble(&mut self, low: f32, high: f32);
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    pub index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20, FUN_142211d10, FUN_1443a11d0);
/// the rest follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
pub struct DeviceInfo {
    pub size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    pub id: [u8; 32],
    pub root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    pub supported_input: u32,
    pub rumble_motors: u32,
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD { KEYBOARD_KIND } else { GAMEPAD_KIND }
}

impl Device {
    fn new(index: usize) -> Device {
        // Any 32 bytes unique per device; not all zero: FUN_1406aec10 takes that for "none".
        let mut id = [0; 32];
        id[..17].copy_from_slice(b"scarlett-pc-input");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency.
            rumble_motors: if index == PAD { 0x3 } else { 0 },
            ..Default::default()
        };
        Device { vtable: &DEVICE, hub: std::ptr::null(), index, info }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::with`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

impl Value {
    /// Bit for bit, so that a value that is not a number is no change either.
    fn same(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Pad(a), Value::Pad(b)) => {
                a.buttons == b.buttons && a.axes().map(f32::to_bits) == b.axes().map(f32::to_bits)
            }
            (a, b) => a == b,
        }
    }
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "win64" fn(u64, *mut c_void, *const Device, u64, u32, u32);

struct State {
    history: [VecDeque<Ref>; DEVICES],
    /// Of the last reading made, for both devices.
    sequence: u64,
    source: Box<dyn Source>,
}

pub struct Hub {
    pub object: Object,
    pub devices: [Device; DEVICES],
    state: Mutex<State>,
}

// SAFETY: the back pointers are set before the hub is shared and never change; what changes sits
// behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

impl Hub {
    pub fn with(source: Box<dyn Source>) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object { vtable: &INPUT, hub: std::ptr::null() },
            devices: std::array::from_fn(Device::new),
            state: Mutex::new(State { history: Default::default(), sequence: 0, source }),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        let hub = unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        };
        // Every device has a current reading from the start.
        let mut state = hub.state();
        state.update(&hub.devices, PAD, Value::Pad(PadState::default()));
        state.update(&hub.devices, KEYBOARD, Value::Keys(Vec::new()));
        drop(state);
        hub
    }

    fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }

    /// The devices of `kind`, or `device` alone.
    fn matching(&self, device: *const Device, kinds: u32) -> impl DoubleEndedIterator<Item = usize> {
        (0..DEVICES).filter(move |&i| {
            kind(i) & kinds != 0 && (device.is_null() || std::ptr::eq(device, &self.devices[i]))
        })
    }
}

impl State {
    fn update(&mut self, devices: &[Device; DEVICES], index: usize, value: Value) {
        let history = &mut self.history[index];
        if history.back().is_some_and(|r| r.value.same(&value)) {
            return;
        }
        self.sequence += 1;
        if history.len() == HISTORY {
            history.pop_front();
        }
        history.push_back(Ref::new(Reading {
            vtable: &READING,
            refs: AtomicU32::new(1),
            device: &devices[index],
            sequence: self.sequence,
            timestamp: host::now_us(),
            value,
        }));
    }
}

type This = *const Object;
type Out = *mut *const c_void;

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "win64" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    fail(out, E_NOINTERFACE)
}
/// AddRef and Release of what lives as long as the process.
extern "win64" fn add_ref(_: *const c_void) -> u32 {
    1
}
extern "win64" fn not_implemented(_: *const c_void) -> HRESULT {
    E_NOTIMPL
}
extern "win64" fn nothing(_: *const c_void) -> usize {
    0
}

extern "win64" fn timestamp(_: This) -> u64 {
    host::now_us()
}

extern "win64" fn current_reading(
    this: This,
    kinds: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    if out.is_null() || (!device.is_null() && hub.index(device).is_none()) {
        return fail(out, E_INVALIDARG);
    }
    let mut state = hub.state();
    let state = &mut *state;
    for index in hub.matching(device, kinds) {
        if let Some(value) = state.source.sample(index) {
            state.update(&hub.devices, index, value);
        }
    }
    let newest = |i: usize| state.history[i].back();
    // The first of two as new: `max_by_key` takes the last.
    let found = hub.matching(device, kinds).rev().filter_map(newest).max_by_key(|r| r.timestamp);
    if let Some(Value::Pad(pad)) = found.map(|r| &r.value) {
        state.source.handed(pad);
    }
    hand(out, found)
}

/// The reading after (`forward`) or before `reference` on its device. Only the reference's device
/// is walked when `device` is null: the title walks keyboard readings (FUN_1443a1c30) and one pad's
/// previous reading (FUN_142211be0).
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if out.is_null() || reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.history[index];
    if history.front().is_none_or(|oldest| reference.sequence < oldest.sequence) {
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history.iter().filter(|r| r.sequence > reference.sequence).find(wanted)
    } else {
        history.iter().rev().filter(|r| r.sequence < reference.sequence).find(wanted)
    };
    hand(out, found)
}
extern "win64" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "win64" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(2);

fn token(out: *mut u64) -> u64 {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(token) };
    }
    token
}

/// The only calls are the enumeration of the devices already there, made here on the caller's
/// thread with no lock of ours held, for blocking (2) and asynchronous (1) enumeration alike: the
/// title registers with blocking enumeration while it holds a recursive lock its callback takes
/// again (FUN_1459257e0, FUN_1443a0f00). PC: unverified: GameInput would deliver asynchronous
/// enumeration later on its own thread; the title never asks for it.
extern "win64" fn register_device(
    this: This,
    device: *const Device,
    kinds: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let token = token(out);
    if enumeration != 0 && status & CONNECTED != 0 {
        for index in hub.matching(device, kinds) {
            callback(token, context, &hub.devices[index], host::now_us(), STATUS, 0);
        }
    }
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here, the title registers
/// neither.
extern "win64" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out);
    S_OK
}
extern "win64" fn stop_callback(_: This, _token: u64) {}
/// No callback runs after its registration returned, so there is none to wait for.
extern "win64" fn unregister_callback(_: This, _token: u64, _timeout: u64) -> bool {
    true
}
extern "win64" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write(std::ptr::from_ref(device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
extern "win64" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    not_implemented as *const (),     // 0x38 temporal reading
    not_implemented as *const (),     // 0x40 reading callback
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    not_implemented as *const (),     // 0x70 dispatcher
    not_implemented as *const (),     // 0x78 aggregate device
    find_by_id as *const (),          // 0x80
    not_implemented as *const (),     // 0x88 by object
    not_implemented as *const (),     // 0x90 by platform handle
    not_implemented as *const (),     // 0x98 by platform string
    not_implemented as *const (),     // 0xa0 OEM devices
    set_focus_policy as *const (),    // 0xa8
]);

extern "win64" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "win64" fn device_status(_: *const Device) -> u32 {
    STATUS
}
/// `params`: low, high frequency, left, right trigger; XInput has no trigger motors. The title
/// sends them from FUN_1407a4150.
extern "win64" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.index != PAD {
        return;
    }
    // SAFETY: null, or the title's four levels.
    let [low, high, ..] = unsafe { params.as_ref() }.copied().unwrap_or_default();
    device.hub().state().source.rumble(low, high);
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),    // 0x00
    add_ref as *const (),         // 0x08 AddRef
    add_ref as *const (),         // 0x10 Release
    device_info as *const (),     // 0x18
    device_status as *const (),   // 0x20
    nothing as *const (),         // 0x28 battery state
    not_implemented as *const (), // 0x30 force feedback effect
    nothing as *const (),         // 0x38 force feedback powered on
    not_implemented as *const (), // 0x40 force feedback gain
    not_implemented as *const (), // 0x48 haptic motor
    set_rumble as *const (),      // 0x50
    not_implemented as *const (), // 0x58 input synchronization state
    not_implemented as *const (), // 0x60 its hint
    not_implemented as *const (), // 0x68 power off
    not_implemented as *const (), // 0x70 raw device I/O from here
    not_implemented as *const (), // 0x78
    not_implemented as *const (), // 0x80
    not_implemented as *const (), // 0x88
    not_implemented as *const (), // 0x90
    not_implemented as *const (), // 0x98
    not_implemented as *const (), // 0xa0
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "win64" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "win64" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "win64" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "win64" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 { reading.sequence } else { 0 }
}
extern "win64" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "win64" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "win64" fn raw_report(_: *const Reading, out: Out) -> bool {
    fail(out, 0);
    false
}
extern "win64" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "win64" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
/// False, and `out` left as it is, for a keyboard's reading.
extern "win64" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    let Value::Pad(state) = &reading(this).value else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    // SAFETY: checked non-null; the title passes room for a state.
    unsafe { out.write(*state) };
    true
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    raw_report as *const (),        // 0x38
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);
