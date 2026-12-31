//! The keyboard by physical key: raw input's scan codes, reported to the title with the virtual key
//! a US keyboard gives for that key, so W A S D are the same keys on every layout.

use super::gameinput::{KeyState, MAX_KEYS};
use super::host::{self, RawKeyboard};

/// Virtual keys.
pub mod vk {
    pub const LBUTTON: u8 = 0x01;
    pub const RBUTTON: u8 = 0x02;
    pub const MBUTTON: u8 = 0x04;
    pub const BACK: u8 = 0x08;
    pub const TAB: u8 = 0x09;
    pub const CLEAR: u8 = 0x0C;
    pub const RETURN: u8 = 0x0D;
    pub const SHIFT: u8 = 0x10;
    pub const CONTROL: u8 = 0x11;
    pub const MENU: u8 = 0x12;
    pub const PAUSE: u8 = 0x13;
    pub const CAPITAL: u8 = 0x14;
    pub const ESCAPE: u8 = 0x1B;
    pub const SPACE: u8 = 0x20;
    pub const PRIOR: u8 = 0x21;
    pub const NEXT: u8 = 0x22;
    pub const END: u8 = 0x23;
    pub const HOME: u8 = 0x24;
    pub const LEFT: u8 = 0x25;
    pub const UP: u8 = 0x26;
    pub const RIGHT: u8 = 0x27;
    pub const DOWN: u8 = 0x28;
    pub const SNAPSHOT: u8 = 0x2C;
    pub const INSERT: u8 = 0x2D;
    pub const DELETE: u8 = 0x2E;
    pub const LWIN: u8 = 0x5B;
    pub const RWIN: u8 = 0x5C;
    pub const APPS: u8 = 0x5D;
    pub const NUMPAD0: u8 = 0x60;
    pub const MULTIPLY: u8 = 0x6A;
    pub const ADD: u8 = 0x6B;
    pub const SUBTRACT: u8 = 0x6D;
    pub const DECIMAL: u8 = 0x6E;
    pub const DIVIDE: u8 = 0x6F;
    pub const F1: u8 = 0x70;
    pub const F4: u8 = 0x73;
    pub const F24: u8 = 0x87;
    pub const NUMLOCK: u8 = 0x90;
    pub const SCROLL: u8 = 0x91;
    pub const LSHIFT: u8 = 0xA0;
    pub const RSHIFT: u8 = 0xA1;
    pub const LCONTROL: u8 = 0xA2;
    pub const RCONTROL: u8 = 0xA3;
    pub const LMENU: u8 = 0xA4;
    pub const RMENU: u8 = 0xA5;
    pub const OEM_1: u8 = 0xBA;
    pub const OEM_PLUS: u8 = 0xBB;
    pub const OEM_COMMA: u8 = 0xBC;
    pub const OEM_MINUS: u8 = 0xBD;
    pub const OEM_PERIOD: u8 = 0xBE;
    pub const OEM_2: u8 = 0xBF;
    pub const OEM_3: u8 = 0xC0;
    pub const OEM_4: u8 = 0xDB;
    pub const OEM_5: u8 = 0xDC;
    pub const OEM_6: u8 = 0xDD;
    pub const OEM_7: u8 = 0xDE;
    pub const OEM_102: u8 = 0xE2;
}
use vk::*;

/// Runs of keys from a scan code up.
const fn table(runs: &[(usize, &[u8])]) -> [u8; 0x80] {
    let mut table = [0; 0x80];
    let mut run = 0;
    while run < runs.len() {
        let (first, keys) = runs[run];
        let mut i = 0;
        while i < keys.len() {
            table[first + i] = keys[i];
            i += 1;
        }
        run += 1;
    }
    table
}

/// Set 1 scan code to the virtual key of that key on a US keyboard. Keypad keys give what Windows
/// gives with Num Lock off (keypad 7 = Home without the 0xE0 prefix): the title turns those back
/// into keypad keys from the missing prefix (FUN_1443a1f60), and keypad 5 = VK_CLEAR, which it maps
/// to VK_NUMPAD5 there.
#[rustfmt::skip]
static US_PLAIN: [u8; 0x80] = table(&[
    (0x01, &[ESCAPE]),
    (0x02, b"1234567890"),
    (0x0C, &[OEM_MINUS, OEM_PLUS, BACK, TAB]),
    (0x10, b"QWERTYUIOP"),
    (0x1A, &[OEM_4, OEM_6, RETURN, LCONTROL]),
    (0x1E, b"ASDFGHJKL"),
    (0x27, &[OEM_1, OEM_7, OEM_3, LSHIFT, OEM_5]),
    (0x2C, b"ZXCVBNM"),
    (0x33, &[OEM_COMMA, OEM_PERIOD, OEM_2, RSHIFT, MULTIPLY, LMENU, SPACE, CAPITAL]),
    (0x3B, &[F1, F1 + 1, F1 + 2, F1 + 3, F1 + 4, F1 + 5, F1 + 6, F1 + 7, F1 + 8, F1 + 9]),
    (0x45, &[NUMLOCK, SCROLL]),
    (0x47, &[HOME, UP, PRIOR, SUBTRACT, LEFT, CLEAR, RIGHT, ADD, END, DOWN, NEXT, INSERT, DELETE]),
    (0x56, &[OEM_102, F1 + 10, F1 + 11]),
    (0x64, &[F1 + 12, F1 + 13, F1 + 14, F1 + 15, F1 + 16, F1 + 17, F1 + 18, F1 + 19, F1 + 20,
             F1 + 21, F1 + 22]),
    (0x76, &[F24]),
]);
/// With the 0xE0 prefix.
#[rustfmt::skip]
static US_E0: [u8; 0x80] = table(&[
    (0x1C, &[RETURN, RCONTROL]),
    (0x35, &[DIVIDE]),
    (0x37, &[SNAPSHOT, RMENU]),
    (0x45, &[PAUSE]), // PC: unverified: Pause stored as E0 45, see `Keys::raw`
    (0x47, &[HOME, UP, PRIOR]),
    (0x4B, &[LEFT]),
    (0x4D, &[RIGHT]),
    (0x4F, &[END, DOWN, NEXT, INSERT, DELETE]),
    (0x5B, &[LWIN, RWIN, APPS]),
]);

/// `input_pc_us_vk`: `fallback` for a code no US keyboard has.
pub fn us_vk(scan_code: u32, fallback: u8) -> u8 {
    let low = (scan_code & 0xFF) as usize;
    let vk = match scan_code >> 8 {
        0 => US_PLAIN.get(low),
        0xE0 => US_E0.get(low),
        _ => None,
    };
    vk.copied().filter(|&vk| vk != 0).unwrap_or(fallback)
}

/// The physical key a US keyboard has for `vk` (with 0xE000 for the 0xE0 prefix): the main
/// keyboard's Enter and the arrow / navigation block, not the keypad's.
pub fn us_scan(vk: u8) -> Option<u32> {
    let find = |table: &[u8; 0x80], prefix: u32| {
        table.iter().position(|&k| k == vk && k != 0).map(|scan| scan as u32 | prefix)
    };
    let (plain, e0) = (|| find(&US_PLAIN, 0), || find(&US_E0, 0xE000));
    if matches!(vk, PRIOR..=DOWN | INSERT | DELETE) {
        e0().or_else(plain)
    } else {
        plain().or_else(e0)
    }
}

/// Keypad scan codes are fixed: Wine's MapVirtualKeyW answers 0 for these (larp gameinput.rs:2740).
/// Keys two physical keys share (Enter, navigation) count as the main keyboard's.
fn keypad_scan(vk: u8) -> Option<u32> {
    const DIGITS: [u32; 10] = [0x52, 0x4F, 0x50, 0x51, 0x4B, 0x4C, 0x4D, 0x47, 0x48, 0x49];
    Some(match vk {
        NUMPAD0..MULTIPLY => DIGITS[usize::from(vk - NUMPAD0)],
        MULTIPLY => 0x37,
        ADD => 0x4E,
        SUBTRACT => 0x4A,
        DECIMAL => 0x53,
        DIVIDE => 0xE035,
        RETURN => 0x1C,
        NUMLOCK => 0x45,
        PAUSE => 0xE045,
        _ => return None,
    })
}

/// Without raw input (no window attached yet): the virtual keys Windows says are down, each turned
/// into its physical key (the layout's own scan code for it), then reported as that key's US
/// virtual key like raw input's.
fn async_keys() -> Vec<KeyState> {
    (BACK..=0xFE)
        .filter(|vk| !(SHIFT..=MENU).contains(vk)) // left/right ones only, as keyboards say
        .filter(|&vk| host::key_down(vk))
        .filter_map(|vk| {
            let scan = keypad_scan(vk).unwrap_or_else(|| host::scan_of(vk));
            (scan != 0).then(|| key(scan, us_vk(scan, vk)))
        })
        .take(MAX_KEYS)
        .collect()
}

fn key(scan_code: u32, virtual_key: u8) -> KeyState {
    KeyState { scan_code, virtual_key, ..Default::default() }
}

/// larp taps.rs KEEP: longer than a busy scene's frame.
const TAP_KEEP_US: u64 = 1_000_000;

/// Keys held, by physical key: index = scan code low byte, +0x100 with the 0xE0 prefix. Written
/// from the window's WM_INPUT, read by the title's keyboard poll.
pub struct Keys {
    down: [bool; 0x200],
    /// When the key last went down, if no pad reading had it yet; 0: none.
    tap_us: [u64; 0x200],
    /// A raw keyboard message has arrived: `down` is the source.
    raw: bool,
    /// An E1 1D (Pause's prefix) came; its 45 follows.
    pause_next: bool,
    /// At the last poll.
    focused: Option<bool>,
}

impl Default for Keys {
    fn default() -> Self {
        Keys { down: [false; 0x200], tap_us: [0; 0x200], raw: false, pause_next: false, focused: None }
    }
}

impl Keys {
    /// Every key up.
    pub fn reset(&mut self) {
        self.down = [false; 0x200];
        self.tap_us = [0; 0x200];
        self.pause_next = false;
    }

    pub fn raw(&mut self, k: &RawKeyboard, now: u64) {
        const BREAK: u16 = 1;
        const E0: u16 = 2;
        const E1: u16 = 4;
        let code = usize::from(k.make_code);
        if code == 0 || code >= 0x80 {
            return; // 0xFF: keyboard overrun
        }
        self.raw = true;
        if k.flags & E1 != 0 {
            // Pause: E1 1D, then 45 (both make, then both break)
            self.pause_next = code == 0x1D;
            return;
        }
        let e0 = k.flags & E0 != 0;
        let pause = std::mem::take(&mut self.pause_next) && code == 0x45;
        if !pause && e0 && matches!(code, 0x2A | 0x36) {
            return; // fake shift
        }
        let index = if pause || e0 { code | 0x100 } else { code }; // PC: unverified: raw Pause
        self.down[index] = k.flags & BREAK == 0;
        if self.down[index] {
            self.tap_us[index] = now;
        }
    }

    /// The raw keys held; `None` before the first raw message.
    fn held(&mut self, focused: bool, taps: bool, now: u64) -> Option<Vec<KeyState>> {
        if self.focused.replace(focused) != Some(focused) {
            self.reset(); // either way: no key-ups came
        }
        if !focused {
            return Some(Vec::new());
        }
        if !self.raw {
            return None;
        }
        let mut out = Vec::new();
        for i in 0..self.down.len() {
            if out.len() == MAX_KEYS {
                break;
            }
            let mut tapped = false;
            if taps {
                let at = std::mem::take(&mut self.tap_us[i]);
                tapped = at != 0 && now.wrapping_sub(at) < TAP_KEEP_US;
            }
            if self.down[i] || tapped {
                let scan = (i & 0xFF) as u32 | if i & 0x100 != 0 { 0xE000 } else { 0 };
                // A key with no US meaning: none for the title.
                match us_vk(scan, 0) {
                    0 => {}
                    vk => out.push(key(scan, vk)),
                }
            }
        }
        Some(out)
    }
}

/// Keys held now, as GameInput has them. `taps` (the stand-in pad's poll) also gives each key
/// pressed since the last such poll that is up again, so a press and release between two of the
/// title's pad reads still reaches one, and takes those presses. The script's keys are added
/// focused or not.
pub fn poll(
    keys: &std::sync::Mutex<Keys>,
    focused: bool,
    taps: bool,
    scripted: impl Iterator<Item = u8>,
) -> Vec<KeyState> {
    let now = host::now_us();
    let held = crate::sys::locked(keys).held(focused, taps, now);
    let mut out = held.unwrap_or_else(async_keys);
    for vk in scripted {
        let Some(scan) = us_scan(vk) else { continue };
        if out.len() < MAX_KEYS && out.iter().all(|k| k.scan_code != scan) {
            out.push(key(scan, vk));
        }
    }
    out
}
