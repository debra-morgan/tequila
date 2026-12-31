//! Scripted input for test runs nobody plays, after larp's LARP_INPUT_SCRIPT (its gameinput/
//! script.rs), seconds only. SCARLETT_INPUT_SCRIPT is a file path, or the steps inline separated by
//! ';'. Steps:
//!
//! - `<sec>s press <button> [<ms>]` (down, held <ms>, 150 by default, then up), `<sec>s down
//!   <button>`, `<sec>s up <button>`. <sec> counts from the process's start; '#' starts a comment.
//!   Buttons: A B X Y MENU VIEW UP DOWN LEFT RIGHT LEFT_SHOULDER RIGHT_SHOULDER LEFT_STICK
//!   RIGHT_STICK (any case), or `key <VK>`: a name (ENTER ESC SPACE BACKSPACE TAB UP DOWN LEFT RIGHT
//!   SHIFT CTRL ALT CAPSLOCK F1-F12), one letter or digit, or a number (0x0D). A key is held as the
//!   US keyboard's key for it: the keyboard device reports it and the stand-in pad maps it.
//! - `<sec>s mouse <dx> <dy>` moves the mouse by that many counts at once (y down), as raw input
//!   would while the mouse is taken: mouse look turns by it, taken or not, unless the weapon wheel is
//!   open; where the camera does not take it, it moves the right stick.
//! - On the world map (R92), and only while it is open: `<sec>s cursor <x> <y>` puts the pointer at
//!   x, y (0..1 of the client area), `<sec>s press|down|up mouse <LEFT|RIGHT|MIDDLE|X1|X2> [<ms>]`
//!   clicks there, `<sec>s wheel <notches>` turns the wheel (up positive).
//! - `wait screen <text> [<timeout s>]` or `wait text <text> [<timeout s>]` (R104, no time of its
//!   own) waits, once the steps before it are played, for a UI event containing <text> (any case;
//!   "quoted" if it has spaces; src/ui/ui_watch_pc.h). The times of the steps after it count from
//!   that event. An event counts from the last press (down) before the wait, or from the previous
//!   wait's event if there is none in between. With a timeout the script goes on after that many
//!   seconds of waiting; without one it waits as long as it takes.
//! - `wait pipelines [<timeout s>]` waits until the pipeline pool has had nothing queued or compiling
//!   for `PIPELINES_IDLE_US`, so no press lands while pipelines are still being made.
//!
//! The script's buttons and keys are added focused or not; a bad step refuses the whole script.

use super::gameinput::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};
use super::host;
use super::keys::vk;

const MAX_STEPS: usize = 512; // a test run pressing every 3 s for 4 minutes needs 160 (boot run 76)
const MAX_WAITS: usize = 64;
const MAX_TEXT: usize = 16383;
const PIPELINES_IDLE_US: u64 = 5_000_000;

/// `UI_WATCH_*` of src/ui/ui_watch_pc.h.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(i32)]
pub enum WatchKind {
    Screen = 0,
    Text = 1,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Pad(u32, bool),
    Key(u8, bool),
    Mouse(i32, i32),
    /// The map's pointer, 0..1 of the client area.
    Cursor(f32, f32),
    /// The map's mouse button (0 left, 1 right, 2 middle, 3 X1, 4 X2).
    Button(u32, bool),
    /// The map's wheel, notches up positive.
    Wheel(i32),
}

impl Action {
    fn is_down(self) -> bool {
        matches!(self, Action::Pad(_, true) | Action::Key(_, true) | Action::Button(_, true))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    /// The waits before the step.
    pub segment: usize,
    /// Its time in the segment.
    pub at_us: u64,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Awaited {
    Event(WatchKind),
    Pipelines,
}

impl Awaited {
    fn name(self) -> &'static str {
        match self {
            Awaited::Event(WatchKind::Screen) => "screen",
            Awaited::Event(WatchKind::Text) => "text",
            Awaited::Pipelines => "pipelines",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Wait {
    pub on: Awaited,
    pub text: String,
    pub timeout_s: Option<f64>,
}

// ---- reading the script

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    pub steps: Vec<Step>,
    pub waits: Vec<Wait>,
}

fn named<T: Copy>(names: &[(&str, T)], word: &str) -> Option<T> {
    names.iter().find(|(name, _)| word.eq_ignore_ascii_case(name)).map(|&(_, value)| value)
}

const BUTTONS: [(&str, u32); 14] = [
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("MENU", MENU),
    ("VIEW", VIEW),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
    ("LEFT_SHOULDER", LEFT_SHOULDER),
    ("RIGHT_SHOULDER", RIGHT_SHOULDER),
    ("LEFT_STICK", LEFT_STICK),
    ("RIGHT_STICK", RIGHT_STICK),
];

/// Shift, Ctrl and Alt are the left ones, as a keyboard reports them.
const KEYS: [(&str, u8); 16] = [
    ("ENTER", vk::RETURN),
    ("RETURN", vk::RETURN),
    ("ESC", vk::ESCAPE),
    ("ESCAPE", vk::ESCAPE),
    ("SPACE", vk::SPACE),
    ("BACKSPACE", vk::BACK),
    ("BACK", vk::BACK),
    ("TAB", vk::TAB),
    ("UP", vk::UP),
    ("DOWN", vk::DOWN),
    ("LEFT", vk::LEFT),
    ("RIGHT", vk::RIGHT),
    ("SHIFT", vk::LSHIFT),
    ("CTRL", vk::LCONTROL),
    ("ALT", vk::LMENU),
    ("CAPSLOCK", vk::CAPITAL),
];

const MOUSE_BUTTONS: [(&str, u32); 5] =
    [("LEFT", 0), ("RIGHT", 1), ("MIDDLE", 2), ("X1", 3), ("X2", 4)];

/// A script's key: its virtual key.
pub fn key_named(word: &str) -> Option<u8> {
    if let Some(key) = named(&KEYS, word) {
        return Some(key);
    }
    if let &[c] = word.as_bytes() {
        return c.is_ascii_alphanumeric().then(|| c.to_ascii_uppercase());
    }
    if let Some(n) = word.strip_prefix(['F', 'f'])
        && n.starts_with(|c: char| matches!(c, '1'..='9'))
    {
        return n.parse().ok().filter(|n| (1..=12).contains(n)).map(|n: u8| vk::F1 + n - 1);
    }
    let digits = word.strip_prefix('+').unwrap_or(word);
    let value = if let Some(hex) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else if digits.starts_with('0') {
        u32::from_str_radix(digits, 8)
    } else {
        digits.parse()
    };
    value.ok().filter(|v| (1..0xFF).contains(v)).map(|v| v as u8)
}

/// A whole number, held to 32 bits.
fn integer(word: &str) -> Option<i32> {
    let value = word.strip_prefix(['+', '-']).unwrap_or(word);
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = value.parse::<i32>().unwrap_or(i32::MAX);
    Some(if word.starts_with('-') { -value } else { value })
}

/// The number `word` starts with; what follows it is ignored.
fn leading_integer(word: &str) -> Option<i32> {
    let sign = usize::from(word.starts_with(['+', '-']));
    let digits = word[sign..].bytes().take_while(u8::is_ascii_digit).count();
    integer(&word[..sign + digits])
}

/// A mouse step's count: at most `most` either way.
fn count(word: &str, most: i32) -> Option<i32> {
    integer(word).filter(|v| (-most..=most).contains(v))
}

fn fraction(word: &str) -> Option<f32> {
    word.parse().ok().filter(|v| (0.0..=1.0).contains(v))
}

/// The seconds `text` starts with, over 0, and what follows them.
fn seconds(text: &str) -> Option<(f64, &str)> {
    let end = text.find(|c: char| !(c.is_ascii_digit() || "+-.eE".contains(c))).unwrap_or(text.len());
    let (value, used) = (1..=end).rev().find_map(|n| Some((text[..n].parse::<f64>().ok()?, n)))?;
    (value > 0.0).then_some((value, &text[used..]))
}

impl Script {
    /// The steps, or the one that is bad.
    pub fn parse(text: &str, separators: &[char]) -> Result<Script, String> {
        let mut script = Script::default();
        for line in text.split(separators) {
            let line = line.split('#').next().unwrap_or_default();
            script.line(line.trim_ascii()).ok_or(line)?;
        }
        script.steps.sort_by_key(|s| (s.segment, s.at_us));
        Ok(script)
    }

    fn line(&mut self, line: &str) -> Option<()> {
        if line.is_empty() {
            return Some(());
        }
        if let Some((word, rest)) = line.split_at_checked(4)
            && word.eq_ignore_ascii_case("wait")
            && rest.starts_with([' ', '\t'])
        {
            return self.wait(rest.trim_ascii_start());
        }
        let (sec, rest) = line.split_once('s')?;
        let sec = sec.parse::<f64>().ok().filter(|s| s.is_finite() && *s >= 0.0)?;
        let at = (sec * 1e6) as u64;
        let words: Vec<&str> = rest.split_ascii_whitespace().collect();
        let is = |word: &str, name: &str| word.eq_ignore_ascii_case(name);
        match words[..] {
            [what, dx, dy, ref more @ ..] if is(what, "mouse") => {
                no_number(more)?;
                self.add(at, Action::Mouse(count(dx, 100_000)?, count(dy, 100_000)?))
            }
            [what, x, y, ref more @ ..] if is(what, "cursor") => {
                no_number(more)?;
                self.add(at, Action::Cursor(fraction(x)?, fraction(y)?))
            }
            [what, notches] if is(what, "wheel") => {
                self.add(at, Action::Wheel(count(notches, 100)?))
            }
            [what, ..] if ["mouse", "cursor", "wheel"].iter().any(|w| is(what, w)) => None,
            [what, device, name, ref more @ ..] if is(device, "mouse") => {
                let button = named(&MOUSE_BUTTONS, name)?;
                self.press(at, what, held(more), |down| Action::Button(button, down))
            }
            [what, device, name, ref more @ ..] if is(device, "key") => {
                let key = key_named(name)?;
                self.press(at, what, held(more), |down| Action::Key(key, down))
            }
            [what, button, ref more @ ..] => {
                let button = named(&BUTTONS, button)?;
                let ms = match more {
                    [] => 150,
                    [ms, more @ ..] => {
                        no_number(more)?;
                        integer(ms)?
                    }
                };
                self.press(at, what, ms, |down| Action::Pad(button, down))
            }
            _ => None,
        }
    }

    fn add(&mut self, at_us: u64, action: Action) -> Option<()> {
        let step = Step { segment: self.waits.len(), at_us, action };
        (self.steps.len() < MAX_STEPS).then(|| self.steps.push(step))
    }

    /// `press`, `down` or `up`.
    fn press(&mut self, at: u64, what: &str, ms: i32, to: impl Fn(bool) -> Action) -> Option<()> {
        let ms = u64::try_from(ms).ok()?;
        match what.to_ascii_lowercase().as_str() {
            "press" => {
                self.add(at, to(true))?;
                self.add(at.saturating_add(ms * 1000), to(false))
            }
            "down" => self.add(at, to(true)),
            "up" => self.add(at, to(false)),
            _ => None,
        }
    }

    /// `text`: what follows `wait`. Ends the segment.
    fn wait(&mut self, text: &str) -> Option<()> {
        let end = text.find(|c: char| c.is_ascii_whitespace()).unwrap_or(text.len());
        let (kind, rest) = text.split_at(end);
        let rest = rest.trim_ascii_start();
        let on = match kind.to_ascii_lowercase().as_str() {
            "screen" => Awaited::Event(WatchKind::Screen),
            "text" => Awaited::Event(WatchKind::Text),
            "pipelines" => Awaited::Pipelines,
            _ => return None,
        };
        let (text, rest) = match (on, rest.strip_prefix('"')) {
            (Awaited::Pipelines, _) => ("pipelines", rest),
            (_, Some(quoted)) => quoted.split_once('"')?,
            (_, None) => {
                let end = rest.find(|c: char| c.is_ascii_whitespace()).unwrap_or(rest.len());
                rest.split_at(end)
            }
        };
        if text.is_empty() || text.len() >= 64 || self.waits.len() == MAX_WAITS {
            return None;
        }
        let rest = rest.trim_ascii_start();
        let mut timeout_s = None;
        if !rest.is_empty() {
            let (value, rest) = seconds(rest)?;
            let rest = rest.strip_prefix('s').unwrap_or(rest);
            if on != Awaited::Pipelines && !rest.trim_ascii().is_empty() {
                return None;
            }
            timeout_s = Some(value);
        }
        self.waits.push(Wait { on, text: text.to_owned(), timeout_s });
        Some(())
    }
}

/// How long a key or mouse button is held; what is no number is ignored.
fn held(words: &[&str]) -> i32 {
    words.first().and_then(|w| leading_integer(w)).unwrap_or(150)
}

/// One number too many makes the step bad; any other word is ignored.
fn no_number(words: &[&str]) -> Option<()> {
    words.first().and_then(|w| leading_integer(w)).is_none().then_some(())
}

// ---- playing it

/// What the script's mouse steps reach.
pub trait Stage {
    fn mouse(&self, dx: i32, dy: i32);
    fn cursor(&self, x: f32, y: f32);
    fn button(&self, button: u32, down: bool);
    fn wheel(&self, notches: i32);
}

/// PC (boot run 112): a scripted pad press of 0.3 s at the account picker was never seen by the
/// title, as if it read no pad reading while the button was down. A button's up waits until the
/// title has been handed this many current pad readings carrying it, for at most `HOLD_MAX_US` past
/// its scripted time; the count is logged with the up.
const MIN_READS: u32 = 3;
const HOLD_MAX_US: u64 = 10_000_000;

pub struct Player {
    script: Script,
    next: usize,
    pub buttons: u32,
    /// Pad buttons a scripted down set that have not gone up yet.
    held: u32,
    /// Current pad readings with every held button handed out since then.
    reads: u32,
    /// When the deferred up first came due.
    up_due: Option<u64>,
    keys: [bool; 256],
    /// The process's start; after a wait, the wait's event.
    t0: u64,
    segment: usize,
    /// When the current wait began waiting.
    waiting_since: Option<u64>,
    pipelines_idle_since: Option<u64>,
}

macro_rules! say {
    ($($arg:tt)*) => { host::debug_line(&format!("input: script: {}", format_args!($($arg)*))) };
}

fn secs(us: u64) -> f64 {
    us as f64 / 1e6
}

impl Player {
    /// `value`: a file, or the steps.
    pub fn load(value: Option<&str>) -> Player {
        let mut script = Script::default();
        if let Some(value) = value {
            let file = std::fs::read(value).ok();
            let bytes = file.as_deref().unwrap_or(value.as_bytes());
            let bytes = bytes.split(|&b| b == 0).next().unwrap_or_default();
            let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_TEXT)]);
            let separators: &[char] = if file.is_some() { &['\n'] } else { &[';', '\n'] };
            match Script::parse(&text, separators) {
                Ok(read) => {
                    script = read;
                    let from = if file.is_some() { "from a file" } else { "inline" };
                    say!("{from} ({} steps)", script.steps.len());
                    if !script.waits.is_empty() {
                        say!("{} waits", script.waits.len());
                    }
                }
                Err(step) => say!("ERROR: bad step \"{step}\"; the whole script is refused"),
            }
        }
        let player = Player {
            script,
            next: 0,
            buttons: 0,
            held: 0,
            reads: 0,
            up_due: None,
            keys: [false; 256],
            t0: host::now_us().saturating_sub(host::process_age_us()),
            segment: 0,
            waiting_since: None,
            pipelines_idle_since: None,
        };
        player.arm();
        player
    }

    /// A button or key is down.
    pub fn pressing(&self) -> bool {
        self.buttons != 0 || self.keys.contains(&true)
    }

    pub fn keys(&self) -> impl Iterator<Item = u8> {
        (1..=u8::MAX).filter(|&vk| self.keys[usize::from(vk)])
    }

    /// The title is handed `pad` as the current reading.
    pub fn handed(&mut self, pad: &PadState) {
        if self.held != 0 && pad.buttons & self.held == self.held {
            self.reads += 1;
        }
    }

    /// Arms the wait that ends the segment now playing, if there is one: its event counts from the
    /// segment's last press, or from the segment's start without one.
    fn arm(&self) {
        let Some(wait) = self.script.waits.get(self.segment) else { return };
        let Awaited::Event(kind) = wait.on else { return };
        let steps = self.script.steps[self.next..].iter();
        let segment = steps.take_while(|s| s.segment == self.segment);
        let since = segment.filter(|s| s.action.is_down()).last().map_or(0, |s| s.at_us);
        host::watch_arm(kind, &wait.text, self.t0 + since);
    }

    /// When nothing had been queued or compiling for `PIPELINES_IDLE_US`.
    fn pipelines_idle(&mut self, now: u64) -> Option<u64> {
        if !host::pipelines_idle() {
            self.pipelines_idle_since = None;
            return None;
        }
        let since = *self.pipelines_idle_since.get_or_insert(now);
        if now - since < PIPELINES_IDLE_US {
            return None;
        }
        self.pipelines_idle_since = None;
        Some(now)
    }

    /// Whether `step` may play: every wait before it is met or timed out, and its time has come. A
    /// wait passed starts the next segment at its event and `t` becomes the time in it.
    fn due(&mut self, step: Step, t: &mut u64) -> bool {
        while step.segment > self.segment {
            let now = host::now_us();
            let Wait { on, ref text, timeout_s } = self.script.waits[self.segment];
            let kind = on.name();
            let since = *self.waiting_since.get_or_insert_with(|| {
                say!("waiting for {kind} \"{text}\" at {:.2} s", secs(*t));
                now
            });
            let met = match on {
                Awaited::Pipelines => self.pipelines_idle(now),
                Awaited::Event(_) => host::watch_met(),
            };
            if let Some(at) = met {
                self.t0 = at;
                let after = at.wrapping_sub(since) as i64;
                say!("wait {kind} met, {:.2} s after it began", after as f64 / 1e6);
            } else if let Some(limit) = timeout_s.filter(|s| (now - since) as f64 >= s * 1e6) {
                self.t0 = now;
                say!("ERROR: wait {kind} timed out after {limit:.0} s; going on");
            } else {
                return false;
            }
            self.segment += 1;
            self.waiting_since = None;
            self.arm();
            *t = now.saturating_sub(self.t0); // the event may be newer than `now`
        }
        step.at_us <= *t
    }

    /// Plays the steps due by now into the script's buttons and keys, and to `stage`.
    pub fn advance(&mut self, stage: &dyn Stage) {
        let mut t = host::now_us().saturating_sub(self.t0);
        while let Some(&step) = self.script.steps.get(self.next)
            && self.due(step, &mut t)
        {
            let at = secs(t);
            match step.action {
                Action::Cursor(x, y) => {
                    stage.cursor(x, y);
                    say!("cursor {x:.3} {y:.3} at {at:.2} s");
                }
                Action::Button(button, down) => {
                    stage.button(button, down);
                    say!("mouse {button} {} at {at:.2} s", word(down));
                }
                Action::Wheel(notches) => {
                    stage.wheel(notches);
                    say!("wheel {notches} at {at:.2} s");
                }
                Action::Mouse(dx, dy) => {
                    stage.mouse(dx, dy);
                    say!("mouse {dx} {dy} at {at:.2} s");
                }
                Action::Key(key, down) => {
                    self.keys[usize::from(key)] = down;
                    say!("key {key:#04X} {} at {at:.2} s", word(down));
                }
                Action::Pad(button, true) => {
                    self.buttons |= button;
                    self.held |= button;
                    self.reads = 0;
                    say!("{button:#X} down at {at:.2} s");
                }
                Action::Pad(button, false) => {
                    if button & self.held != 0 && self.reads < MIN_READS {
                        let now = host::now_us();
                        if now - *self.up_due.get_or_insert(now) < HOLD_MAX_US {
                            return; // held: the title hasn't read it
                        }
                        say!(
                            "ERROR:  the title read the pad {} times in 10 s while the button was \
                             down; letting go",
                            self.reads
                        );
                    }
                    self.buttons &= !button;
                    self.held &= !button;
                    self.up_due = None;
                    say!("{button:#X} up ({} reads) at {at:.2} s", self.reads);
                }
            }
            self.next += 1;
        }
    }
}

fn word(down: bool) -> &'static str {
    if down { "down" } else { "up" }
}
