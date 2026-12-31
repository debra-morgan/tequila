//! user32, kernel32, XInput and GameInput, and the port's C the input code calls.

#![cfg_attr(test, allow(dead_code))]

use std::ffi::{CString, c_char, c_void};
use std::sync::OnceLock;

use super::{Hwnd, Point, Raw, RawKeyboard, RawMouse, Rect};
use crate::input::xinput::{XINPUT_STATE, XINPUT_VIBRATION, XInput};
use crate::sys::wide_nul;

type Module = *mut c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetProcessTimes(
        process: *mut c_void,
        created: *mut u64,
        exited: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
    fn LoadLibraryW(name: *const u16) -> Module;
    fn GetProcAddress(module: Module, name: *const c_char) -> *const c_void;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetForegroundWindow() -> Hwnd;
    fn GetWindowThreadProcessId(window: Hwnd, process: *mut u32) -> u32;
    fn GetAsyncKeyState(vk: i32) -> i16;
    fn MapVirtualKeyW(code: u32, map: u32) -> u32;
    fn GetClientRect(window: Hwnd, rect: *mut Rect) -> i32;
    fn ClientToScreen(window: Hwnd, point: *mut Point) -> i32;
    fn ScreenToClient(window: Hwnd, point: *mut Point) -> i32;
    fn WindowFromPoint(point: Point) -> Hwnd;
    fn IsChild(parent: Hwnd, window: Hwnd) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetCursor(cursor: *mut c_void) -> *mut c_void;
    fn LoadCursorW(instance: Module, name: *const u16) -> *mut c_void;
    fn ClipCursor(rect: *const Rect) -> i32;
    fn PostMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
    fn RegisterRawInputDevices(devices: *const RawInputDevice, count: u32, size: u32) -> i32;
    fn GetRawInputData(
        handle: isize,
        command: u32,
        data: *mut c_void,
        size: *mut u32,
        header: u32,
    ) -> u32;
}

/// `RAWINPUTDEVICE`.
#[repr(C)]
struct RawInputDevice {
    page: u16,
    usage: u16,
    flags: u32,
    target: Hwnd,
}

/// `RAWINPUTHEADER`.
#[repr(C)]
struct RawInputHeader {
    kind: u32,
    size: u32,
    device: usize,
    wparam: usize,
}

#[repr(C)]
union RawInputBody {
    mouse: RawMouse,
    keyboard: RawKeyboard,
}

/// `RAWINPUT`, for a mouse or a keyboard.
#[repr(C)]
struct RawInput {
    header: RawInputHeader,
    body: RawInputBody,
}

const _: () = assert!(
    size_of::<RawInputDevice>() == 16
        && size_of::<RawInputHeader>() == 24
        && size_of::<RawInput>() == 48
);

/// Microseconds of the performance counter, the clock of ui_watch_pc.c too.
pub fn now_us() -> u64 {
    static FREQUENCY: OnceLock<u64> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut f = 0;
        // SAFETY: `f` is ours.
        unsafe { QueryPerformanceFrequency(&mut f) };
        (f as u64).max(1)
    });
    let mut count = 0;
    // SAFETY: `count` is ours.
    unsafe { QueryPerformanceCounter(&mut count) };
    let count = count as u64;
    count / frequency * 1_000_000 + count % frequency * 1_000_000 / frequency
}

/// Microseconds since the process was created.
pub fn process_age_us() -> u64 {
    let (mut created, mut x) = (0, [0; 3]);
    let [exited, kernel, user] = &mut x;
    // SAFETY: four FILETIMEs of ours.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, exited, kernel, user) };
    crate::sys::wall_ticks().saturating_sub(created) / 10
}

/// As larp decides it (gameinput.rs:3070): the foreground window belongs to this process.
pub fn has_focus() -> bool {
    let mut process = 0;
    // SAFETY: any window handle may be asked about; `process` is ours.
    unsafe {
        let window = GetForegroundWindow();
        if window == 0 {
            return false;
        }
        GetWindowThreadProcessId(window, &mut process);
        process == GetCurrentProcessId()
    }
}

pub fn thread_id() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetCurrentThreadId() }
}

pub fn key_down(vk: u8) -> bool {
    // SAFETY: no pointers.
    unsafe { GetAsyncKeyState(vk.into()) < 0 }
}

/// The layout's scan code for `vk`, with the 0xE0 prefix in bits 8-15; 0 if none.
pub fn scan_of(vk: u8) -> u32 {
    const MAPVK_VK_TO_VSC_EX: u32 = 4;
    // SAFETY: no pointers.
    unsafe { MapVirtualKeyW(vk.into(), MAPVK_VK_TO_VSC_EX) }
}

pub fn client_rect(window: Hwnd) -> Option<Rect> {
    let mut rect = Rect::default();
    // SAFETY: `rect` is ours.
    (window != 0 && unsafe { GetClientRect(window, &mut rect) } != 0).then_some(rect)
}

pub fn client_to_screen(window: Hwnd, mut p: Point) -> Option<Point> {
    // SAFETY: `p` is ours.
    (unsafe { ClientToScreen(window, &mut p) } != 0).then_some(p)
}

pub fn screen_to_client(window: Hwnd, mut p: Point) -> Option<Point> {
    // SAFETY: `p` is ours.
    (unsafe { ScreenToClient(window, &mut p) } != 0).then_some(p)
}

/// The window under a screen point is `window` or a child of it.
pub fn is_under(window: Hwnd, p: Point) -> bool {
    // SAFETY: window handles only.
    unsafe {
        let under = WindowFromPoint(p);
        under != 0 && (under == window || IsChild(window, under) != 0)
    }
}

pub fn cursor_pos() -> Option<Point> {
    let mut p = Point::default();
    // SAFETY: `p` is ours.
    (unsafe { GetCursorPos(&mut p) } != 0).then_some(p)
}

/// The arrow, or no cursor, for the windows of this thread.
pub fn show_cursor(shown: bool) {
    const IDC_ARROW: *const u16 = std::ptr::without_provenance(32512);
    let null = std::ptr::null_mut();
    // SAFETY: a system cursor by its number, or none.
    unsafe { SetCursor(if shown { LoadCursorW(null, IDC_ARROW) } else { null }) };
}

pub fn clip_cursor(to: Option<Rect>) {
    // SAFETY: null or a rect that outlives the call.
    unsafe { ClipCursor(to.as_ref().map_or(std::ptr::null(), std::ptr::from_ref)) };
}

/// Posts WM_NULL, which wakes the hook on the window's thread.
pub fn post_null(window: Hwnd) {
    // SAFETY: no pointers.
    unsafe { PostMessageW(window, 0, 0, 0) };
}

/// The generic desktop mouse and keyboard, foreground only (no RIDEV_INPUTSINK); no
/// RIDEV_NOLEGACY, so WM_KEYDOWN and WM_SYSKEYDOWN still come (Alt+Enter, Alt+F4).
pub fn register_raw(window: Hwnd) {
    const RIDEV_DEVNOTIFY: u32 = 0x2000;
    let device = |usage| RawInputDevice { page: 1, usage, flags: RIDEV_DEVNOTIFY, target: window };
    let devices = [device(2), device(6)];
    // SAFETY: two devices of the size given.
    unsafe { RegisterRawInputDevices(devices.as_ptr(), 2, size_of::<RawInputDevice>() as u32) };
}

/// What a WM_INPUT's lParam stands for, if it is a mouse's or a keyboard's.
pub fn raw_input(handle: isize) -> Option<Raw> {
    const RID_INPUT: u32 = 0x1000_0003;
    let mut size = size_of::<RawInput>() as u32;
    // SAFETY: plain integers.
    let mut input: RawInput = unsafe { std::mem::zeroed() };
    // SAFETY: `input` holds `size` bytes.
    let got = unsafe {
        let to = std::ptr::from_mut(&mut input).cast();
        GetRawInputData(handle, RID_INPUT, to, &mut size, size_of::<RawInputHeader>() as u32)
    };
    if got == u32::MAX {
        return None;
    }
    // SAFETY: the header says which; both are plain integers.
    unsafe {
        match input.header.kind {
            0 => Some(Raw::Mouse(input.body.mouse)),
            1 => Some(Raw::Keyboard(input.body.keyboard)),
            _ => None,
        }
    }
}

// ---- DLLs loaded at run time

fn library(name: &str) -> Option<Module> {
    // SAFETY: NUL-terminated.
    let module = unsafe { LoadLibraryW(wide_nul(name).as_ptr()) };
    (!module.is_null()).then_some(module)
}

fn symbol(module: Module, name: &str) -> Option<*const c_void> {
    let name = CString::new(name).ok()?;
    // SAFETY: a loaded module, never freed.
    let address = unsafe { GetProcAddress(module, name.as_ptr()) };
    (!address.is_null()).then_some(address)
}

type GetState = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;
type SetState = unsafe extern "system" fn(u32, *mut XINPUT_VIBRATION) -> u32;

struct SystemXInput {
    get: GetState,
    set: SetState,
}

impl XInput for SystemXInput {
    fn state(&self, slot: u32) -> Option<XINPUT_STATE> {
        let mut state = XINPUT_STATE::default();
        // SAFETY: `state` is ours.
        (unsafe { (self.get)(slot, &mut state) } == 0).then_some(state)
    }
    fn vibrate(&self, slot: u32, mut vibration: XINPUT_VIBRATION) {
        // SAFETY: `vibration` is ours.
        unsafe { (self.set)(slot, &mut vibration) };
    }
}

/// xinput1_4 on Windows 8 and later and on Wine, else 9_1_0.
pub fn load_xinput() -> Option<&'static dyn XInput> {
    let module = library("xinput1_4.dll").or_else(|| library("xinput9_1_0.dll"))?;
    let (get, set) = (symbol(module, "XInputGetState")?, symbol(module, "XInputSetState")?);
    // SAFETY: the documented signatures of these two exports.
    let system = unsafe {
        SystemXInput {
            get: std::mem::transmute::<*const c_void, GetState>(get),
            set: std::mem::transmute::<*const c_void, SetState>(set),
        }
    };
    Some(Box::leak(Box::new(system)))
}

/// GameInputCreate of the PC runtime (the v0 contract the title was built against: no IID, vtable
/// as names/d3d12x_methods.tsv). PC: unverified: that the installed GameInput.dll still exports it
/// next to the newer GameInputInitialize(REFIID, void **); and that its keyboard readings carry
/// layout-independent scan codes the title's VK table can use (it reads the reading's virtual key,
/// FUN_1443a1f60), which the built-in one makes sure of.
pub fn create_runtime() -> *mut c_void {
    type Create = unsafe extern "system" fn(*mut *mut c_void) -> i32;
    type SetFocusPolicy = unsafe extern "system" fn(*mut c_void, u32);
    let mut input: *mut c_void = std::ptr::null_mut();
    let Some(create) = library("GameInput.dll").and_then(|m| symbol(m, "GameInputCreate")) else {
        return input;
    };
    // SAFETY: the v0 signature; on success `input` is an object with the v0 vtable.
    unsafe {
        let create: Create = std::mem::transmute(create);
        if create(&mut input) < 0 || input.is_null() {
            return std::ptr::null_mut();
        }
        // SetFocusPolicy(DisableBackgroundInput | DisableBackgroundGuideButton |
        // DisableBackgroundShareButton). PC: unverified: the v0 GameInputFocusPolicy values 0x1,
        // 0x4, 0x10. The title never calls it (larp's slot 0xa8 is a no-op, gameinput.rs:2325).
        let vtable: *const [*const c_void; 22] = input.cast::<*const [*const c_void; 22]>().read();
        let set: SetFocusPolicy = std::mem::transmute((*vtable)[21]);
        set(input, 0x1 | 0x4 | 0x10);
    }
    input
}

// ---- the port's C and vk_list

#[cfg(not(test))]
mod port {
    use super::*;
    use crate::input::host::MessageHook;
    use crate::input::script::WatchKind;

    unsafe extern "C" {
        fn window_pc_set_message_hook(hook: Option<MessageHook>);
        fn ui_watch_arm(kind: i32, pattern: *const c_char, since_us: u64);
        fn ui_watch_met(at_us: *mut u64) -> bool;
        fn pc_vk_pso_idle() -> i32;
    }

    pub fn set_message_hook(hook: MessageHook) {
        // SAFETY: src/window/window_pc.h.
        unsafe { window_pc_set_message_hook(Some(hook)) }
    }

    /// Arms the one wait: the first event at or after `since_us` that contains `pattern`.
    pub fn watch_arm(kind: WatchKind, pattern: &str, since_us: u64) {
        let pattern = CString::new(pattern).unwrap_or_default();
        // SAFETY: NUL-terminated; src/ui/ui_watch_pc.c copies it.
        unsafe { ui_watch_arm(kind as i32, pattern.as_ptr(), since_us) }
    }

    /// When the armed wait's event came.
    pub fn watch_met() -> Option<u64> {
        let mut at = 0;
        // SAFETY: `at` is ours.
        unsafe { ui_watch_met(&mut at) }.then_some(at)
    }

    /// No pipeline is queued or compiling.
    pub fn pipelines_idle() -> bool {
        // SAFETY: no arguments; rust/vk_list/src/pso.rs.
        unsafe { pc_vk_pso_idle() != 0 }
    }

    pub use crate::sys::debug_line;
}
#[cfg(not(test))]
pub use port::*;
