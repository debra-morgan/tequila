//! The title's input on PC, the C interface of src/input/input_pc.h (notes/input.md). The title
//! reads every controller and keyboard through one IGameInput object, which it gets from
//! `input_pc_create_gameinput`: by default the built-in one of `gameinput`, whose devices are one
//! merged XInput pad (`xinput`) with the keyboard's stand-in pad on top (`pad`), and the keyboard
//! read by physical key (`keys`). The mouse comes from the window's messages (`window`, `mouse`) and
//! turns the camera (`look`), moves the right stick (`stick`) or works the world map (`map`).
//! `script` plays a test run's input.
//!
//! Locks: the hub's (gameinput.rs) is the outermost, held while a device is polled; the window's
//! message hook never takes it. The others are held alone and for a few lines.

mod gameinput;
mod host;
mod keys;
mod look;
mod map;
mod mouse;
mod pad;
mod prompts;
mod script;
mod settings;
mod stick;
#[cfg(test)]
mod tests;
mod window;
mod xinput;

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::sys::locked;
use gameinput::{Hub, KEYBOARD, PadState, Source, Value};
use look::{Look, LookBlock};
use map::{Map, MapInput};
use mouse::{Mouse, MouseFrame};
use settings::{KeysPad, MapMode, MouseStick, Settings};
use stick::Stick;
use window::Window;
use xinput::{Pads, Present};

/// Callers ask for the pad in bursts.
const PAD_POLL_US: u64 = 1000;
/// Keys do not press the pad for this long after a real one was used (SCARLETT_KEYS_PAD unset).
const PAD_PRIORITY_US: u64 = 300_000;

struct Input {
    settings: Settings,
    keys: Mutex<keys::Keys>,
    mouse: Mutex<Mouse>,
    look: Mutex<Look>,
    map: Map,
    window: Window,
    /// Whether the window had the focus at the last latch.
    latched_focus: Mutex<Option<bool>>,
    /// The script holds a button or key down.
    script_pressing: AtomicBool,
    /// The device used last, for the button prompts.
    last: prompts::Last,
}

impl Input {
    fn new(settings: Settings) -> Input {
        Input {
            keys: Mutex::default(),
            mouse: Mutex::default(),
            look: Mutex::default(),
            map: Map::new(&settings),
            window: Window::default(),
            latched_focus: Mutex::default(),
            script_pressing: AtomicBool::new(false),
            last: prompts::Last::default(),
            settings,
        }
    }

    fn wheel_open(&self) -> bool {
        self.window.wheel_open.load(Ordering::SeqCst)
    }

    /// `input_pc_look`'s turn, in counts.
    fn look(&self, block: usize) -> (i32, i32) {
        if self.settings.look_off {
            return (0, 0);
        }
        let (taken, wheel_open) = (self.window.captured(), self.wheel_open());
        locked(&self.look).take(block, host::now_us(), taken, wheel_open)
    }
}

impl script::Stage for Input {
    fn mouse(&self, dx: i32, dy: i32) {
        locked(&self.look).add(dx, dy, true, host::now_us());
        locked(&self.mouse).stick_add((dx, dy), true);
    }
    fn cursor(&self, x: f32, y: f32) {
        self.map.script_cursor(self.window.handle(), (x, y));
    }
    fn button(&self, button: u32, down: bool) {
        self.map.script_button(self.window.handle(), button, down);
    }
    fn wheel(&self, notches: i32) {
        self.map.script_wheel(notches);
    }
}

/// What the devices read, behind the hub's lock.
struct Poll {
    input: &'static Input,
    script: script::Player,
    pads: Pads,
    /// The pad's last poll.
    polled: Option<u64>,
    /// Keys do not press the pad before this.
    pad_until: u64,
    wheel: pad::Wheel,
    stick: Stick,
}

impl Poll {
    fn new(input: &'static Input, pads: Pads) -> Poll {
        Poll {
            input,
            script: script::Player::load(input.settings.script.as_deref()),
            pads,
            polled: None,
            pad_until: 0,
            wheel: pad::Wheel::default(),
            stick: Stick::default(),
        }
    }

    fn play(&mut self) {
        self.script.advance(self.input);
        self.input.script_pressing.store(self.script.pressing(), Ordering::SeqCst);
    }

    fn pad(&mut self, focused: bool, now: u64) -> PadState {
        let mut pad = self.pads.poll(focused);
        self.input.last.pad_there(self.pads.any());
        let on_pad = pad.pressed() || self.script.buttons != 0;
        if on_pad {
            self.input.last.used(prompts::Device::Pad);
        }
        if pad.pressed() {
            // A real pad's, before keys or script.
            self.pad_until = now + PAD_PRIORITY_US;
            self.input.map.pad_used();
            self.input.pad_gesture();
        }
        pad.buttons |= self.script.buttons;
        if self.input.settings.keys_pad == KeysPad::Off {
            return pad;
        }
        // Taps and mouse presses are used up whether they press the pad or not.
        let keys = self.stand_in(focused, on_pad);
        if self.input.settings.keys_pad == KeysPad::Always || now >= self.pad_until {
            pad = pad::with_keys(pad, keys);
        }
        pad
    }

    /// The keyboard's stand-in pad now. `on_pad`: a pad is in use, so held keys are not what the
    /// player used last.
    fn stand_in(&mut self, focused: bool, on_pad: bool) -> PadState {
        let input = self.input;
        let mut held = keys::poll(&input.keys, focused, true, self.script.keys());
        pad::drop_alt_chord(&mut held);
        if !on_pad && !held.is_empty() {
            input.last.used(prompts::Device::Keys);
        }
        let (mut buttons, mut notches) = locked(&input.mouse).pad_take();
        if !input.window.captured() || !host::has_focus() {
            (buttons, notches) = (0, 0);
        }
        if input.map.wheel_presses(notches) {
            notches = 0; // on the map: a zoom, not the d-pad
        }
        let map = input.map.pad();
        let right = self.mouse_stick();
        let mut pad = pad::stand_in(&held, buttons, right);
        pad.buttons |= map.buttons | self.wheel.buttons(notches);
        pad.left_trigger = pad.left_trigger.max(map.left_trigger);
        pad.right_trigger = pad.right_trigger.max(map.right_trigger);
        pad
    }

    /// The mouse's right stick for this pad reading. Takes the motion since the last call either
    /// way: only what was made while the mouse is taken, or the script's.
    fn mouse_stick(&mut self) -> (f32, f32) {
        let input = self.input;
        let set = &input.settings;
        let now = host::now_us();
        let (mut by, scripted) = locked(&input.mouse).stick_take();
        if set.mouse_stick == MouseStick::Off {
            return (0.0, 0.0);
        }
        let taken = scripted || (input.window.captured() && host::has_focus());
        if !taken {
            by = (0.0, 0.0);
        }
        let wheel_open = input.wheel_open();
        let map_open = input.map.open();
        if taken && wheel_open && set.mouse_stick == MouseStick::On && !map_open {
            return self.stick.select(by, set.sens);
        }
        if self.stick.shut() {
            locked(&input.look).clear();
        }
        if !set.look_off && !wheel_open && locked(&input.look).live(now) {
            return (0.0, 0.0); // the camera has it
        }
        if set.map == MapMode::Wheel && map_open {
            return (0.0, 0.0); // larp: moves nothing
        }
        self.stick.smooth(by, now, set.sens, set.invert_y)
    }
}

impl Source for Poll {
    fn sample(&mut self, index: usize) -> Option<Value> {
        let focused = host::has_focus();
        if index == KEYBOARD {
            self.play();
            return Some(Value::Keys(keys::poll(
                &self.input.keys,
                focused,
                false,
                self.script.keys(),
            )));
        }
        let now = host::now_us();
        if self.polled.is_some_and(|last| now.wrapping_sub(last) < PAD_POLL_US) {
            return None;
        }
        self.polled = Some(now);
        self.play();
        Some(Value::Pad(self.pad(focused, now)))
    }

    fn handed(&mut self, pad: &PadState) {
        self.script.handed(pad);
    }

    fn rumble(&mut self, low: f32, high: f32) {
        self.pads.set_rumble(low, high, host::has_focus());
    }
}

// ---- the process's input and the C interface

static INPUT: LazyLock<Input> = LazyLock::new(|| Input::new(Settings::from_env()));

fn built_in() -> &'static Hub {
    static HUB: OnceLock<&'static Hub> = OnceLock::new();
    static PRESENT: Present = Present::new();
    HUB.get_or_init(|| {
        let xinput = host::load_xinput();
        if let Some(xinput) = xinput {
            let probe = move || {
                loop {
                    PRESENT.probe(xinput);
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            };
            // Without the thread no pad is ever found; the keyboard still works.
            let _ = std::thread::Builder::new().name("xinput probe".into()).spawn(probe);
        }
        Hub::with(Box::new(Poll::new(&INPUT, Pads::new(xinput, &PRESENT))))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_create_gameinput() -> *mut c_void {
    input_pc_install(); // keys and mouse come from the window's raw input with either backend
    if INPUT.settings.runtime {
        let runtime = host::create_runtime();
        if !runtime.is_null() {
            return runtime;
        }
    }
    std::ptr::from_ref(&built_in().object).cast_mut().cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_has_focus() -> bool {
    host::has_focus()
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_script_pressing() -> bool {
    INPUT.script_pressing.load(Ordering::SeqCst)
}

extern "C" fn message_hook(
    window: *mut c_void,
    message: u32,
    wparam: usize,
    lparam: isize,
    result: *mut isize,
) -> i32 {
    let consumed = INPUT.message(window.addr(), message, wparam, lparam);
    if consumed {
        // SAFETY: the window procedure's own result.
        unsafe { result.write(1) };
    }
    consumed.into()
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_install() {
    host::set_message_hook(message_hook);
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_set_capture(wanted: bool) {
    INPUT.set_capture(wanted);
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_set_hud(menu_open: bool, wheel_open: bool) {
    INPUT.set_hud(menu_open, wheel_open);
}

/// # Safety
/// `block` is null or the title's look block.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn input_pc_look(block: *mut c_void, engine_ms: u32) {
    if block.is_null() {
        return;
    }
    let by = INPUT.look(block.addr());
    if by != (0, 0) {
        // SAFETY: the caller's.
        unsafe { look::turn(block.cast::<LookBlock>(), by, engine_ms, &INPUT.settings) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_us_vk(scan_code: u32, fallback: u8) -> u8 {
    keys::us_vk(scan_code, fallback)
}

/// The latched frame. Written and read on the title's input update thread only.
struct Latched(UnsafeCell<MouseFrame>);
// SAFETY: one thread uses it (src/input/input_pc.h).
unsafe impl Sync for Latched {}
static LATCHED: Latched = Latched(UnsafeCell::new(MouseFrame {
    dx: 0.0,
    dy: 0.0,
    wheel: 0.0,
    buttons: 0,
    pressed: 0,
    released: 0,
    x: 0.0,
    y: 0.0,
    present: false,
    captured: false,
}));

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_mouse_latch() {
    let frame = INPUT.latch();
    // SAFETY: only the input update thread is here.
    unsafe { LATCHED.0.get().write(frame) };
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_mouse_frame() -> *const MouseFrame {
    LATCHED.0.get()
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_map_mode() -> i32 {
    INPUT.map.mode as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_map_seen(handler: *const c_void, bound: bool, open: bool) -> bool {
    INPUT.map.seen(handler.addr(), bound, open)
}

/// # Safety
/// `out` has room for an `InputPcMapInput`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn input_pc_map_take(out: *mut MapInput) -> bool {
    let (input, some) = INPUT.map.take();
    // SAFETY: the caller's.
    unsafe { out.write(input) };
    some
}

#[unsafe(no_mangle)]
pub extern "C" fn input_pc_claim_pad() -> bool {
    INPUT.settings.claim_pad
}
