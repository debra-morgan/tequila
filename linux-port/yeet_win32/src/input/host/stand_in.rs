//! The tests' system: one per thread, so tests run side by side.

use std::cell::RefCell;
use std::ffi::c_void;

use super::{Hwnd, MessageHook, Point, Raw, Rect};
use crate::input::script::WatchKind;
use crate::input::xinput::XInput;

pub struct Fake {
    pub now: u64,
    pub age: u64,
    pub focus: bool,
    pub thread: u32,
    pub down: Vec<u8>,
    pub client: Option<Rect>,
    /// The client area's corner on the screen.
    pub origin: Point,
    pub cursor: Option<Point>,
    pub over: bool,
    pub shown: Option<bool>,
    pub clip: Option<Rect>,
    pub posted: Vec<Hwnd>,
    pub registered: Vec<Hwnd>,
    pub raw: Option<Raw>,
    pub hook: Option<MessageHook>,
    pub armed: Option<(WatchKind, String, u64)>,
    pub met: Option<u64>,
    pub pipelines_idle: bool,
    pub log: Vec<String>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            now: 1_000_000_000,
            age: 0,
            focus: true,
            thread: 1,
            down: Vec::new(),
            client: Some(Rect { left: 0, top: 0, right: 1000, bottom: 500 }),
            origin: Point::default(),
            cursor: Some(Point::default()),
            over: true,
            shown: None,
            clip: None,
            posted: Vec::new(),
            registered: Vec::new(),
            raw: None,
            hook: None,
            armed: None,
            met: None,
            pipelines_idle: false,
            log: Vec::new(),
        }
    }
}

thread_local!(static FAKE: RefCell<Fake> = RefCell::new(Fake::default()));

/// Reads or changes this thread's system.
pub fn fake<R>(f: impl FnOnce(&mut Fake) -> R) -> R {
    FAKE.with_borrow_mut(f)
}

pub fn now_us() -> u64 {
    fake(|f| f.now)
}
pub fn process_age_us() -> u64 {
    fake(|f| f.age)
}
pub fn has_focus() -> bool {
    fake(|f| f.focus)
}
pub fn thread_id() -> u32 {
    fake(|f| f.thread)
}
pub fn key_down(vk: u8) -> bool {
    fake(|f| f.down.contains(&vk))
}
/// Not every key: a made-up layout where Q and A are swapped, as on AZERTY.
pub fn scan_of(vk: u8) -> u32 {
    match vk {
        b'A' => 0x10,
        b'Q' => 0x1E,
        b'W' => 0x11,
        0x25 => 0xE04B,
        0xA0 => 0x2A,
        _ => 0,
    }
}
pub fn client_rect(window: Hwnd) -> Option<Rect> {
    fake(|f| f.client).filter(|_| window != 0)
}
pub fn client_to_screen(_: Hwnd, p: Point) -> Option<Point> {
    fake(|f| Some(Point { x: p.x + f.origin.x, y: p.y + f.origin.y }))
}
pub fn screen_to_client(_: Hwnd, p: Point) -> Option<Point> {
    fake(|f| Some(Point { x: p.x - f.origin.x, y: p.y - f.origin.y }))
}
pub fn is_under(_: Hwnd, _: Point) -> bool {
    fake(|f| f.over)
}
pub fn cursor_pos() -> Option<Point> {
    fake(|f| f.cursor)
}
pub fn show_cursor(shown: bool) {
    fake(|f| f.shown = Some(shown));
}
pub fn clip_cursor(to: Option<Rect>) {
    fake(|f| f.clip = to);
}
pub fn post_null(window: Hwnd) {
    fake(|f| f.posted.push(window));
}
pub fn register_raw(window: Hwnd) {
    fake(|f| f.registered.push(window));
}
pub fn raw_input(_: isize) -> Option<Raw> {
    fake(|f| f.raw)
}
pub fn load_xinput() -> Option<&'static dyn XInput> {
    None
}
pub fn create_runtime() -> *mut c_void {
    std::ptr::null_mut()
}
pub fn set_message_hook(hook: MessageHook) {
    fake(|f| f.hook = Some(hook));
}
pub fn watch_arm(kind: WatchKind, pattern: &str, since_us: u64) {
    fake(|f| {
        f.armed = Some((kind, pattern.to_owned(), since_us));
        f.met = None;
    });
}
pub fn watch_met() -> Option<u64> {
    fake(|f| f.met)
}
pub fn pipelines_idle() -> bool {
    fake(|f| f.pipelines_idle)
}
pub fn debug_line(line: &str) {
    fake(|f| f.log.push(line.to_owned()));
}
