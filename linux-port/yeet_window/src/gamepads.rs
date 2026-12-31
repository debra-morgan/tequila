//! Gamepads, from the kernel's event nodes (`/dev/input/event*`): up to four, by slot as XInput has them.
//!
//! A pad's state is followed from its events, not asked for: a question waits while another thread's rumble
//! is on its way to the pad.
//!
//! After PengVIn (868b0c8, GPL-3.0-or-later, crates/pengvin-linux/src/input/evdev.rs and pad.rs).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::locked;

pub const SLOTS: usize = 4;

/// XInput's button bits. A, B, X and Y are places: bottom, right, left, top.
const UP: u16 = 0x1;
const DOWN: u16 = 0x2;
const LEFT: u16 = 0x4;
const RIGHT: u16 = 0x8;
const MENU: u16 = 0x10;
const VIEW: u16 = 0x20;
const LEFT_STICK: u16 = 0x40;
const RIGHT_STICK: u16 = 0x80;
const LEFT_SHOULDER: u16 = 0x100;
const RIGHT_SHOULDER: u16 = 0x200;
const A: u16 = 0x1000;
const B: u16 = 0x2000;
const X: u16 = 0x4000;
const Y: u16 = 0x8000;

/// Sticks are -1 to 1, right and up positive; triggers 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gamepad {
    /// `XINPUT_GAMEPAD_*`.
    pub buttons: u16,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left: [f32; 2],
    pub right: [f32; 2],
}

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
const FF_RUMBLE: u16 = 0x50;

const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_C: u16 = 0x132;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_Z: u16 = 0x135;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_TL2: u16 = 0x138;
const BTN_TR2: u16 = 0x139;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;
const KEY_BACK: u16 = 158;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;
const ABS_HAT2X: u16 = 0x14;
const ABS_HAT2Y: u16 = 0x15;

const KEY_BYTES: usize = 0x300 / 8;
const ABS_COUNT: usize = 0x40;
const ABS_BYTES: usize = ABS_COUNT / 8;
const EVENT_BYTES: usize = 24;

const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const fn ioc(direction: u64, number: u64, size: usize) -> u64 {
    direction << 30 | (size as u64) << 16 | (b'E' as u64) << 8 | number
}
const EVIOCGKEY: u64 = ioc(IOC_READ, 0x18, KEY_BYTES);
const EVIOCGBIT_KEY: u64 = ioc(IOC_READ, 0x20 + EV_KEY as u64, KEY_BYTES);
const EVIOCGBIT_ABS: u64 = ioc(IOC_READ, 0x20 + EV_ABS as u64, ABS_BYTES);
const fn eviocgabs(code: usize) -> u64 {
    ioc(IOC_READ, 0x40 + code as u64, size_of::<AbsInfo>())
}
const EVIOCSFF: u64 = ioc(IOC_WRITE, 0x80, size_of::<Effect>());

/// `struct input_absinfo`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// `struct ff_effect` with a `struct ff_rumble_effect`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Effect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger_button: u16,
    trigger_interval: u16,
    /// 0 plays until it is changed.
    replay_length: u16,
    replay_delay: u16,
    hole: u16,
    strong: u16,
    weak: u16,
    pad: [u16; 2],
    rest: [u64; 3],
}
const _: () = assert!(size_of::<AbsInfo>() == 24 && size_of::<Effect>() == 48);

fn bit(bits: &[u8], code: u16) -> bool {
    bits.get(usize::from(code / 8)).is_some_and(|byte| byte & 1 << (code % 8) != 0)
}

/// What a pad's button codes mean. The kernel has one name for two places: `BTN_X` is `BTN_NORTH`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// The left face button is `BTN_X`, as xpad and most drivers have it.
    Xbox,
    /// The left face button is `BTN_WEST`, as the kernel's gamepad.rst has it: Sony's and Nintendo's pads.
    Places,
    /// The codes in the order of the pad's HID buttons with none left out (A, B, X, Y, LB, RB, View, Menu, L3,
    /// R3): Xbox-like Bluetooth pads without a driver of their own.
    Gapless,
}

const SONY: u16 = 0x054c;
const NINTENDO: u16 = 0x057e;
/// The Xbox One S pad over Bluetooth with its first firmware: vendor, product, version.
const GAPLESS_XBOX: [u16; 3] = [0x045e, 0x02e0, 0x0903];

fn layout(keys: &[u8], driver: &str, id: [u16; 3]) -> Layout {
    if matches!(driver, "playstation" | "sony" | "nintendo" | "wiimote")
        || id[0] == SONY
        || (driver.is_empty() && id[0] == NINTENDO)
    {
        Layout::Places
    } else if (bit(keys, BTN_C) && !bit(keys, BTN_THUMBL)) || id == GAPLESS_XBOX {
        Layout::Gapless
    } else {
        Layout::Xbox
    }
}

/// What the pad last reported.
struct Reported {
    keys: [u8; KEY_BYTES],
    axes: [Option<AbsInfo>; ABS_COUNT],
}

impl Reported {
    /// Asks the pad.
    fn ask(event: &File) -> io::Result<Self> {
        let mut now = Reported { keys: [0; KEY_BYTES], axes: [None; ABS_COUNT] };
        // SAFETY: the kernel writes at most the bytes the request names, the array's size.
        unsafe { ioctl(event, EVIOCGKEY, now.keys.as_mut_ptr())? };
        let mut has = [0; ABS_BYTES];
        // SAFETY: as above.
        unsafe { ioctl(event, EVIOCGBIT_ABS, has.as_mut_ptr())? };
        for (code, axis) in now.axes.iter_mut().enumerate().filter(|(code, _)| bit(&has, *code as u16)) {
            let mut info = AbsInfo::default();
            // SAFETY: as above, a `struct input_absinfo`.
            unsafe { ioctl(event, eviocgabs(code), &raw mut info)? };
            *axis = Some(info);
        }
        Ok(now)
    }

    fn apply(&mut self, kind: u16, code: u16, value: i32) {
        let at = usize::from(code);
        match kind {
            EV_KEY => {
                if let Some(byte) = self.keys.get_mut(at / 8) {
                    let bit = 1 << (at % 8);
                    if value != 0 { *byte |= bit } else { *byte &= !bit }
                }
            }
            EV_ABS => {
                if let Some(Some(axis)) = self.axes.get_mut(at) {
                    axis.value = value;
                }
            }
            _ => {}
        }
    }

    fn axis(&self, code: u16) -> Option<AbsInfo> {
        self.axes[usize::from(code)].filter(|a| a.maximum > a.minimum)
    }

    /// 0 to 1 over the axis's range.
    fn share(&self, code: u16) -> Option<f32> {
        self.axis(code).map(|a| {
            let range = f64::from(a.maximum) - f64::from(a.minimum);
            ((f64::from(a.value) - f64::from(a.minimum)) / range).clamp(0.0, 1.0) as f32
        })
    }

    /// The right stick's axes and the triggers': Rx/Ry and Z/Rz (xpad, hid-playstation), Z/Rz and Brake/Gas (an
    /// Xbox pad over Bluetooth), Rx/Ry and Hat2Y/Hat2X (hid-steam).
    fn right_and_triggers(&self) -> [[u16; 2]; 2] {
        if self.axis(ABS_RX).is_none() {
            [[ABS_Z, ABS_RZ], [ABS_BRAKE, ABS_GAS]]
        } else if self.axis(ABS_Z).is_none() && self.axis(ABS_HAT2Y).is_some_and(|a| a.minimum == 0) {
            [[ABS_RX, ABS_RY], [ABS_HAT2Y, ABS_HAT2X]]
        } else {
            [[ABS_RX, ABS_RY], [ABS_Z, ABS_RZ]]
        }
    }

    fn gamepad(&self, layout: Layout) -> Gamepad {
        let [x, y] = if layout == Layout::Xbox { [BTN_NORTH, BTN_WEST] } else { [BTN_WEST, BTN_NORTH] };
        let named = [
            (BTN_SOUTH, A),
            (BTN_EAST, B),
            (x, X),
            (y, Y),
            (BTN_TL, LEFT_SHOULDER),
            (BTN_TR, RIGHT_SHOULDER),
            (BTN_SELECT, VIEW),
            (BTN_START, MENU),
            (BTN_THUMBL, LEFT_STICK),
            (BTN_THUMBR, RIGHT_STICK),
            // An Xbox pad's View over Bluetooth.
            (KEY_BACK, VIEW),
        ];
        let gapless = [
            (BTN_SOUTH, A),
            (BTN_EAST, B),
            (BTN_C, X),
            (BTN_NORTH, Y),
            (BTN_WEST, LEFT_SHOULDER),
            (BTN_Z, RIGHT_SHOULDER),
            (BTN_TL, VIEW),
            (BTN_TR, MENU),
            (BTN_TL2, LEFT_STICK),
            (BTN_TR2, RIGHT_STICK),
        ];
        let cross = [(BTN_DPAD_UP, UP), (BTN_DPAD_DOWN, DOWN), (BTN_DPAD_LEFT, LEFT), (BTN_DPAD_RIGHT, RIGHT)];
        let table: &[_] = if layout == Layout::Gapless { &gapless } else { &named };
        let held = table.iter().chain(&cross).filter(|(code, _)| bit(&self.keys, *code));
        let mut buttons = held.fold(0, |all, (_, button)| all | button);
        for (axis, [less, more]) in [(ABS_HAT0X, [LEFT, RIGHT]), (ABS_HAT0Y, [UP, DOWN])] {
            buttons |= match self.axis(axis).map_or(0, |a| a.value.signum()) {
                -1 => less,
                1 => more,
                _ => 0,
            };
        }

        let [[rx, ry], triggers] = self.right_and_triggers();
        let sticks = [ABS_X, ABS_Y, rx, ry];
        // Until its first report a pad's axes are all 0, for some the end of the range.
        let unreported = sticks.iter().all(|&code| self.axis(code).is_some_and(|a| a.value == 0 && a.minimum == 0));
        let [lx, ly, rx, ry] = sticks.map(|code| match self.share(code) {
            Some(share) if !unreported => 2.0 * share - 1.0,
            _ => 0.0,
        });
        let trigger = |axis, button| {
            let pressed = layout != Layout::Gapless && bit(&self.keys, button);
            self.share(axis).unwrap_or(if pressed { 1.0 } else { 0.0 })
        };
        Gamepad {
            buttons,
            left_trigger: trigger(triggers[0], BTN_TL2),
            right_trigger: trigger(triggers[1], BTN_TR2),
            left: [lx, -ly],
            right: [rx, -ry],
        }
    }
}

/// # Safety
/// `argument` is what the request takes.
unsafe fn ioctl<T>(file: &File, request: u64, argument: *mut T) -> io::Result<()> {
    // SAFETY: the caller's promise.
    match unsafe { libc::ioctl(file.as_raw_fd(), request, argument) } {
        ..0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

struct Pad {
    node: PathBuf,
    event: Arc<File>,
    layout: Layout,
    reported: Reported,
    /// Events were lost: what follows up to the next report is no use.
    lost: bool,
    /// To the thread that sends it; none for a pad that has no rumble.
    rumble: Option<Sender<(u16, u16)>>,
}

impl Pad {
    fn open(node: &Path, device: &Path) -> io::Result<Pad> {
        let open = |write| OpenOptions::new().read(true).write(write).custom_flags(libc::O_NONBLOCK).open(node);
        // Only rumble needs the right to write.
        let (event, writable) = match open(true) {
            Ok(event) => (event, true),
            Err(_) => (open(false)?, false),
        };
        let mut keys = [0; KEY_BYTES];
        // SAFETY: the kernel writes at most the bytes the request names, the array's size.
        unsafe { ioctl(&event, EVIOCGBIT_KEY, keys.as_mut_ptr())? };
        let reported = Reported::ask(&event)?;
        let id = ["vendor", "product", "version"].map(|field| {
            let text = read(&device.join("id").join(field));
            u16::from_str_radix(text.trim(), 16).unwrap_or(0)
        });
        let driver = fs::read_link(device.join("device/driver")).unwrap_or_default();
        let driver = driver.file_name().unwrap_or_default().to_string_lossy();
        let layout = layout(&keys, &driver, id);
        let event = Arc::new(event);
        let can_rumble = writable && has_bit(&read(&device.join("capabilities/ff")), FF_RUMBLE);
        let rumble = can_rumble.then(|| rumbler(event.clone()));
        tracing::info!(node = %node.display(), id = %format_args!("{id:04x?}"), %driver, ?layout, can_rumble, "gamepad");
        Ok(Pad { node: node.to_owned(), event, layout, reported, lost: false, rumble })
    }

    /// An error once the pad is gone.
    fn state(&mut self) -> io::Result<Gamepad> {
        let mut buffer = [0; EVENT_BYTES * 64];
        loop {
            let read = match (&*self.event).read(&mut buffer) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(read) => read,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            for event in buffer[..read].as_chunks::<EVENT_BYTES>().0 {
                let half = |at| u16::from_ne_bytes([event[at], event[at + 1]]);
                let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
                match (half(16), half(18)) {
                    (EV_SYN, SYN_DROPPED) => self.lost = true,
                    (EV_SYN, SYN_REPORT) if self.lost => {
                        self.reported = Reported::ask(&self.event)?;
                        self.lost = false;
                    }
                    (kind, code) if !self.lost => self.reported.apply(kind, code, value),
                    _ => {}
                }
            }
        }
        Ok(self.reported.gamepad(self.layout))
    }
}

/// A thread that sends a pad its rumble, for as long as the sender lives: with some pads that waits for another
/// program (Steam's virtual one).
fn rumbler(event: Arc<File>) -> Sender<(u16, u16)> {
    let (sender, levels) = channel();
    let work = move || {
        let mut effect = Effect { kind: FF_RUMBLE, id: -1, ..Effect::default() };
        while let Ok(first) = levels.recv() {
            (effect.strong, effect.weak) = levels.try_iter().last().unwrap_or(first);
            if let Err(error) = play(&event, &mut effect) {
                tracing::debug!(%error, "gamepad rumble");
            }
        }
    };
    // Without the thread the pad has no rumble.
    let _ = std::thread::Builder::new().name("gamepad rumble".into()).spawn(work);
    sender
}

fn play(mut event: &File, effect: &mut Effect) -> io::Result<()> {
    // SAFETY: a `struct ff_effect`; the kernel writes its id into it.
    unsafe { ioctl(event, EVIOCSFF, &raw mut *effect)? };
    // Started again each time: a playing effect may keep its old levels.
    let mut start = [0; EVENT_BYTES];
    start[16..18].copy_from_slice(&EV_FF.to_ne_bytes());
    start[18..20].copy_from_slice(&effect.id.to_ne_bytes());
    start[20..24].copy_from_slice(&i32::from((effect.strong, effect.weak) != (0, 0)).to_ne_bytes());
    event.write_all(&start)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

/// Whether a bit is set in one of sysfs's capability maps: hex words, the highest first.
fn has_bit(map: &str, code: u16) -> bool {
    let word = map.split_whitespace().rev().nth(usize::from(code / 64));
    word.and_then(|word| u64::from_str_radix(word, 16).ok()).is_some_and(|word| word & 1 << (code % 64) != 0)
}

/// The event nodes of `sys` (`/sys`) that are gamepads: name and device folder. A gamepad has two sticks; some
/// mice and keyboards claim its buttons, with one stick or none.
fn gamepads(sys: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<_> = fs::read_dir(sys.join("class/input"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let number: u32 = name.strip_prefix("event")?.parse().ok()?;
            let device = entry.path().join("device");
            let axes = read(&device.join("capabilities/abs"));
            let stick = |x, y| has_bit(&axes, x) && has_bit(&axes, y);
            (has_bit(&read(&device.join("capabilities/key")), BTN_SOUTH)
                && stick(ABS_X, ABS_Y)
                && (stick(ABS_RX, ABS_RY) || stick(ABS_Z, ABS_RZ)))
            .then_some((number, name, device))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, name, device)| (name, device)).collect()
}

const RESCAN: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Scan {
    last: Option<Instant>,
    /// Nodes that couldn't be opened, each logged once.
    refused: HashSet<PathBuf>,
}

/// The gamepads by slot. A pad keeps its slot until it is unplugged.
pub struct Gamepads {
    pads: Mutex<[Option<Pad>; SLOTS]>,
    scan: Mutex<Option<Scan>>,
}

impl Gamepads {
    pub const fn new() -> Self {
        Gamepads { pads: Mutex::new([const { None }; SLOTS]), scan: Mutex::new(None) }
    }

    /// The pad in a slot. Asking for an empty slot looks for new pads, which takes a while; as on Windows, ask
    /// for those rarely and not on the thread that draws.
    pub fn state(&self, slot: usize) -> Option<Gamepad> {
        let read = |pads: &mut [Option<Pad>; SLOTS]| {
            let pad = pads.get_mut(slot)?;
            Some(pad.as_mut()?.state().map_err(|error| {
                tracing::info!(slot, %error, "gamepad gone");
                *pad = None;
            }))
        };
        if let Some(state) = read(&mut locked(&self.pads)) {
            return state.ok();
        }
        self.find(Path::new("/dev"), Path::new("/sys"));
        read(&mut locked(&self.pads))?.ok()
    }

    /// The low and the high motor. False without a pad in the slot.
    pub fn rumble(&self, slot: usize, low: u16, high: u16) -> bool {
        let pads = locked(&self.pads);
        let Some(Some(pad)) = pads.get(slot) else { return false };
        if let Some(rumble) = &pad.rumble {
            // An error is a thread that didn't start.
            let _ = rumble.send((low, high));
        }
        true
    }

    fn find(&self, dev: &Path, sys: &Path) {
        let mut scan = locked(&self.scan);
        let scan = scan.get_or_insert_default();
        if scan.last.is_some_and(|last| last.elapsed() < RESCAN) {
            return;
        }
        for (name, device) in gamepads(sys) {
            let node = dev.join("input").join(name);
            // Only this function fills a slot, one thread at a time.
            let free = {
                let pads = locked(&self.pads);
                if pads.iter().flatten().any(|pad| pad.node == node) {
                    continue;
                }
                pads.iter().position(Option::is_none)
            };
            let Some(free) = free else { break };
            match Pad::open(&node, &device) {
                Ok(pad) => {
                    scan.refused.remove(&node);
                    locked(&self.pads)[free] = Some(pad);
                }
                Err(error) => {
                    if scan.refused.insert(node.clone()) {
                        tracing::warn!(node = %node.display(), %error, "a gamepad that can't be read");
                    }
                }
            }
        }
        scan.last = Some(Instant::now());
    }
}

impl Default for Gamepads {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(codes: impl IntoIterator<Item = u16>) -> [u8; KEY_BYTES] {
        let mut bits = [0; KEY_BYTES];
        for code in codes {
            bits[usize::from(code / 8)] |= 1 << (code % 8);
        }
        bits
    }

    /// Axes as (code, value, minimum, maximum).
    fn reported(held: &[u16], axes: &[(u16, i32, i32, i32)]) -> Reported {
        let mut now = Reported { keys: keys(held.iter().copied()), axes: [None; ABS_COUNT] };
        for &(code, value, minimum, maximum) in axes {
            now.axes[usize::from(code)] = Some(AbsInfo { value, minimum, maximum, ..AbsInfo::default() });
        }
        now
    }

    #[test]
    fn button_codes_are_read_by_driver() {
        let xbox = keys(0x130..=0x13e);
        assert_eq!(layout(&xbox, "xpad", [0x045e, 0x028e, 0]), Layout::Xbox);
        assert_eq!(layout(&xbox, "playstation", [SONY, 0x0ce6, 0]), Layout::Places);
        assert_eq!(layout(&xbox, "", [NINTENDO, 0x2008, 0]), Layout::Places);
        assert_eq!(layout(&keys(0x130..=0x139), "hid-generic", [0; 3]), Layout::Gapless);
        assert_eq!(layout(&xbox, "hid-generic", GAPLESS_XBOX), Layout::Gapless);

        let held = |layout, code| reported(&[code], &[]).gamepad(layout).buttons;
        assert_eq!((held(Layout::Xbox, BTN_NORTH), held(Layout::Xbox, BTN_WEST)), (X, Y));
        assert_eq!((held(Layout::Places, BTN_NORTH), held(Layout::Places, BTN_WEST)), (Y, X));
        assert_eq!((held(Layout::Gapless, BTN_C), held(Layout::Gapless, BTN_TR)), (X, MENU));
    }

    #[test]
    fn axes_are_read_by_what_the_pad_has() {
        // xpad.
        let stick = |code, value| (code, value, -32768, 32767);
        let sticks = [stick(ABS_X, 32767), stick(ABS_Y, -32768), stick(ABS_RX, -32768), stick(ABS_RY, 32767)];
        let others = [(ABS_Z, 255, 0, 255), (ABS_RZ, 0, 0, 255), (ABS_HAT0X, -1, -1, 1), (ABS_HAT0Y, 1, -1, 1)];
        let pad = reported(&[], &[sticks, others].concat()).gamepad(Layout::Xbox);
        assert_eq!((pad.left, pad.right), ([1.0, 1.0], [-1.0, -1.0]));
        assert_eq!((pad.left_trigger, pad.right_trigger, pad.buttons), (1.0, 0.0, LEFT | DOWN));

        // An Xbox pad over Bluetooth.
        let sticks = [ABS_X, ABS_Y, ABS_Z, ABS_RZ].map(|code| (code, 65535, 0, 65535));
        let triggers = [(ABS_GAS, 1023, 0, 1023), (ABS_BRAKE, 0, 0, 1023)];
        let pad = reported(&[], &[&sticks[..], &triggers].concat()).gamepad(Layout::Xbox);
        assert_eq!((pad.right, pad.left_trigger, pad.right_trigger), ([1.0, -1.0], 0.0, 1.0));

        // A Sony pad: at rest near 128, and all 0 before its first report. Triggers without an axis are buttons.
        let sony = |value| [ABS_X, ABS_Y, ABS_RX, ABS_RY].map(|code| (code, value, 0, 255));
        assert!(reported(&[], &sony(128)).gamepad(Layout::Places).left[0].abs() < 0.01);
        assert_eq!(reported(&[], &sony(0)).gamepad(Layout::Places), Gamepad::default());
        assert_eq!(reported(&[BTN_TR2], &sony(0)).gamepad(Layout::Places).right_trigger, 1.0);
    }

    fn event(kind: u16, code: u16, value: i32) -> [u8; EVENT_BYTES] {
        let mut event = [0; EVENT_BYTES];
        event[16..18].copy_from_slice(&kind.to_ne_bytes());
        event[18..20].copy_from_slice(&code.to_ne_bytes());
        event[20..].copy_from_slice(&value.to_ne_bytes());
        event
    }

    #[test]
    fn a_pad_is_followed_by_its_events_and_leaves_its_slot() {
        let (reader, mut writer) = io::pipe().unwrap();
        let reader = File::from(std::os::fd::OwnedFd::from(reader));
        // SAFETY: sets the flag of a file that is ours.
        assert_eq!(unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }, 0);
        let pads = Gamepads::new();
        // The system's own devices aren't searched.
        locked(&pads.scan).get_or_insert_default().last = Some(Instant::now() + Duration::from_secs(3600));
        let axes = [ABS_X, ABS_Y, ABS_RX, ABS_RY].map(|code| (code, 0, -100, 100));
        locked(&pads.pads)[1] = Some(Pad {
            node: PathBuf::new(),
            event: Arc::new(reader),
            layout: Layout::Xbox,
            reported: reported(&[], &axes),
            lost: false,
            rumble: None,
        });
        assert_eq!(pads.state(1), Some(Gamepad::default()));
        for bytes in [event(EV_KEY, BTN_SOUTH, 1), event(EV_ABS, ABS_RY, -50), event(EV_SYN, SYN_REPORT, 0)] {
            writer.write_all(&bytes).unwrap();
        }
        let held = Gamepad { buttons: A, right: [0.0, 0.5], ..Gamepad::default() };
        assert_eq!((pads.state(1), pads.state(1)), (Some(held), Some(held)));
        writer.write_all(&event(EV_KEY, BTN_SOUTH, 0)).unwrap();
        assert_eq!(pads.state(1).unwrap().buttons, 0);
        assert!(pads.rumble(1, 1, 1));
        drop(writer);
        assert_eq!((pads.state(1), pads.rumble(1, 1, 1)), (None, false));
        assert_eq!((pads.state(0), pads.state(9)), (None, None));
    }

    #[test]
    fn a_gamepad_has_its_buttons_and_two_sticks() {
        let sys = std::env::temp_dir().join(format!("yeet-pads-{}", std::process::id()));
        for (name, keys, axes) in [
            ("event10", "7cdb000000000000 0 0 0 0", "3003f"),
            ("event9", "7fff000000000000 0 0 0 0", "30627"),
            // A mouse with a small stick.
            ("event8", "ff000000000000 0 0 0 0", "30003"),
            ("event2", "3 0 0 0 fffffffffffffffe", "3003f"),
            ("js0", "7cdb000000000000 0 0 0 0", "3003f"),
        ] {
            let folder = sys.join("class/input").join(name).join("device/capabilities");
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("key"), keys).unwrap();
            fs::write(folder.join("abs"), axes).unwrap();
        }
        let names: Vec<_> = gamepads(&sys).into_iter().map(|(name, _)| name).collect();
        fs::remove_dir_all(&sys).unwrap();
        assert_eq!(names, ["event9", "event10"]);
        assert!(has_bit("107030000 0", FF_RUMBLE) && !has_bit("107030000", FF_RUMBLE));
    }
}
