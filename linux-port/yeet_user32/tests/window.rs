//! The window as Windows code sees it, on display servers of the test's own
//! (rust/yeet_window/tests/common/session.rs), which can't reach the desktop or a graphics card.
//!
//! Each `#[ignore]`d `in_...` test is the inside of the one that names it; run by itself it does nothing.

#![cfg(target_os = "linux")]

#[path = "../../yeet_window/tests/common/hands.rs"]
#[allow(dead_code)]
mod hands;
#[path = "../../yeet_window/tests/common/paint.rs"]
mod paint;
#[path = "../../yeet_window/tests/common/session.rs"]
#[allow(dead_code)]
mod session;

use std::ffi::{CStr, c_void};
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ash::vk;
use hands::{Hands, Kwin, XTest};
use paint::Painter;
use session::{SCREEN, Server, X11_SCREEN};
use yeet_kernel32::spawn_title_thread;
use yeet_user32::export;

type Bool = i32;
type Proc = unsafe extern "win64" fn(usize, u32, usize, isize) -> isize;

const WM_NULL: u32 = 0;
const WM_SIZE: u32 = 5;
const WM_ACTIVATE: u32 = 6;
const WM_SETFOCUS: u32 = 7;
const WM_CLOSE: u32 = 0x10;
const WM_ACTIVATEAPP: u32 = 0x1C;
const WM_APP: u32 = 0x8000;

const WS_OVERLAPPEDWINDOW: isize = 0xCF_0000;
const WS_POPUP: isize = 0x8000_0000;
const GWL_STYLE: i32 = -16;

/// user32's function of that name, as `$type`.
macro_rules! user32 {
    ($name:ident: $type:ty) => {{
        let address = export("USER32.dll", stringify!($name)).expect(stringify!($name));
        // SAFETY: the function's type as Windows declares it.
        unsafe { std::mem::transmute::<usize, $type>(address) }
    }};
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// What the window procedure was told, and on which thread.
static TOLD: Mutex<Vec<(std::thread::ThreadId, u32, usize, isize)>> = Mutex::new(Vec::new());

unsafe extern "win64" fn procedure(window: usize, message: u32, wparam: usize, lparam: isize) -> isize {
    TOLD.lock().unwrap().push((std::thread::current().id(), message, wparam, lparam));
    let default = user32!(DefWindowProcW: Proc);
    // SAFETY: the message as it came.
    unsafe { default(window, message, wparam, lparam) }
}

fn told(message: u32, wparam: usize) -> bool {
    TOLD.lock().unwrap().iter().any(|&(_, m, w, _)| (m, w) == (message, wparam))
}

fn client_size(window: usize) -> (i32, i32) {
    let get = user32!(GetClientRect: unsafe extern "win64" fn(usize, *mut [i32; 4]) -> Bool);
    let mut rect = [-1; 4];
    // SAFETY: a RECT.
    assert_eq!(unsafe { get(window, &mut rect) }, 1);
    assert_eq!(rect[..2], [0, 0]);
    (rect[2], rect[3])
}

/// Paints until `done`: a Wayland window is only there, and only takes a new size, with a frame.
fn until(window: usize, painter: &mut Painter, what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        // With a frame after it too: the compositor goes back to the last size it saw a frame of.
        let done = done();
        let (width, height) = client_size(window);
        if width > 0 {
            painter.frame((width as u32, height as u32), [0.0, 1.0, 0.0, 1.0]).unwrap();
        }
        if done {
            return;
        }
        assert!(Instant::now() < end, "no {what}; told: {:?}", TOLD.lock().unwrap());
        std::thread::yield_now();
    }
}

fn painter(window: usize) -> Painter {
    let painter = Painter::new(|get, instance| yeet_user32::surface(window, get, instance)).unwrap();
    assert!(painter.device_name.contains("llvmpipe"), "{}", painter.device_name);
    painter
}

fn near((width, height): (i32, i32), wanted: (u32, u32)) -> bool {
    width.abs_diff(wanted.0 as i32) <= 1 && height.abs_diff(wanted.1 as i32) <= 1
}

/// The window's thread, as src/window/window_pc.c's: makes the window, tells its handle, reads messages
/// until WM_CLOSE.
fn window_thread(made: std::sync::mpsc::Sender<usize>) {
    let name = wide("test class");
    let mut class = [0usize; 10];
    class[0] = 80;
    class[1] = procedure as *const () as usize;
    class[8] = name.as_ptr().addr();
    let register = user32!(RegisterClassExW: unsafe extern "win64" fn(*const [usize; 10]) -> u16);
    // SAFETY: a WNDCLASSEXW of 80 bytes; its style is 0.
    unsafe {
        assert_ne!(register(&class), 0);
        assert_eq!(register(&class), 0, "a class twice");
    }
    type Create = unsafe extern "win64" fn(
        u32, *const u16, *const u16, u32, i32, i32, i32, i32, usize, usize, usize, usize,
    ) -> usize;
    let create = user32!(CreateWindowExW: Create);
    let other = wide("no such class");
    const DEFAULT: i32 = i32::MIN;
    let make = |class: &[u16]| {
        let title = wide("Test");
        let style = WS_OVERLAPPEDWINDOW as u32;
        // SAFETY: NUL-terminated strings.
        unsafe { create(0, class.as_ptr(), title.as_ptr(), style, DEFAULT, DEFAULT, 640, 360, 0, 0, 0, 0) }
    };
    assert_eq!(make(&other), 0);
    let window = make(&name);
    assert_ne!(window, 0);
    assert_eq!(make(&name), 0, "a second window");
    made.send(window).unwrap();

    let get = user32!(GetMessageW: unsafe extern "win64" fn(*mut [usize; 6], usize, u32, u32) -> Bool);
    let dispatch = user32!(DispatchMessageW: unsafe extern "win64" fn(*const [usize; 6]) -> isize);
    let mut message = [0; 6];
    // SAFETY: a MSG of 48 bytes.
    while unsafe { get(&mut message, 0, 0, 0) } > 0 {
        // SAFETY: the message just read.
        unsafe { dispatch(&message) };
        if message[1] as u32 == WM_CLOSE {
            return;
        }
    }
    panic!("no WM_CLOSE");
}

/// Makes a surface the way port.dll does: vulkan-1.dll's functions, with the window's handle.
fn surface_over_the_bridge(window: usize) {
    type GetProc = unsafe extern "win64" fn(vk::Instance, *const i8) -> *const c_void;
    type CreateInstance =
        unsafe extern "win64" fn(*const vk::InstanceCreateInfo, *const c_void, *mut vk::Instance) -> vk::Result;
    type CreateSurface = unsafe extern "win64" fn(
        vk::Instance,
        *const vk::Win32SurfaceCreateInfoKHR,
        *const c_void,
        *mut vk::SurfaceKHR,
    ) -> vk::Result;
    assert!(yeet_vkbridge::set_surface_maker(Box::new(yeet_user32::surface)));
    let get = yeet_vkbridge::export("vkGetInstanceProcAddr").unwrap();
    // SAFETY: valid usage of the commands, each by its own type.
    unsafe {
        let get: GetProc = std::mem::transmute(get);
        let command = |instance, name: &CStr| {
            let found = get(instance, name.as_ptr().cast());
            assert!(!found.is_null(), "{name:?}");
            found
        };
        let extensions = [c"VK_KHR_surface".as_ptr(), c"VK_KHR_win32_surface".as_ptr()];
        let info = vk::InstanceCreateInfo::default().enabled_extension_names(&extensions);
        let mut instance = vk::Instance::null();
        let create: CreateInstance = std::mem::transmute(command(instance, c"vkCreateInstance"));
        assert_eq!(create(&info, null(), &mut instance), vk::Result::SUCCESS);
        let create: CreateSurface = std::mem::transmute(command(instance, c"vkCreateWin32SurfaceKHR"));
        for (handle, wanted) in [(window, vk::Result::SUCCESS), (1, vk::Result::ERROR_INITIALIZATION_FAILED)] {
            let info = vk::Win32SurfaceCreateInfoKHR { hwnd: handle as isize, ..Default::default() };
            let mut surface = vk::SurfaceKHR::null();
            assert_eq!(create(instance, &info, null(), &mut surface), wanted);
        }
        // Both go with the process.
    }
}

fn key_down(vk: i32) -> bool {
    user32!(GetAsyncKeyState: extern "win64" fn(i32) -> i16)(vk) < 0
}

const W: u32 = 17;

/// Moves the pointer over the window, from the corner: where it is at first isn't known.
fn move_over(window: usize, painter: &mut Painter, hands: &mut dyn Hands, (width, height): (u32, u32)) {
    hands.move_by(-4000, -4000);
    hands.move_by(width as i32 / 2 + 40, height as i32 / 2 + 20);
    let position = user32!(GetCursorPos: unsafe extern "win64" fn(*mut [i32; 2]) -> Bool);
    until(window, painter, "pointer over the window", || {
        hands.move_by(1, 0);
        // SAFETY: a POINT.
        unsafe { position(&mut [0; 2]) != 0 }
    });
}

fn input(window: usize, painter: &mut Painter, hands: &mut dyn Hands, screen: (u32, u32)) {
    const WM_INPUT: u32 = 0xFF;
    const WM_SETCURSOR: u32 = 0x20;
    let register = user32!(RegisterRawInputDevices: unsafe extern "win64" fn(*const [u64; 2], u32, u32) -> Bool);
    let device = |usage: u64| [1 | usage << 16, window as u64];
    // SAFETY: RAWINPUTDEVICEs, as many as said.
    unsafe {
        assert_eq!(register(&device(5), 1, 16), 0, "no joysticks");
        assert_eq!(register([device(2), device(6)].as_ptr(), 2, 16), 1);
    }
    hands.key(W, true);
    until(window, painter, "WM_KEYDOWN", || told(0x100, b'W'.into()));
    assert!(told(WM_INPUT, 0) && key_down(b'W'.into()));
    hands.key(W, false);
    until(window, painter, "WM_KEYUP", || told(0x101, b'W'.into()));
    assert!(!key_down(b'W'.into()));

    move_over(window, painter, hands, screen);
    until(window, painter, "WM_MOUSEMOVE", || told(0x200, 0) && told(WM_SETCURSOR, window));
    hands.left_button(true);
    until(window, painter, "WM_LBUTTONDOWN", || told(0x201, 1));
    assert!(key_down(1));
    hands.left_button(false);
    until(window, painter, "WM_LBUTTONUP", || told(0x202, 0));
    hands.wheel_up();
    until(window, painter, "WM_MOUSEWHEEL", || told(0x20A, 120 << 16));

    let clip = user32!(ClipCursor: unsafe extern "win64" fn(*const [i32; 4]) -> Bool);
    // SAFETY: a RECT or null.
    assert_eq!(unsafe { (clip(&[0, 0, 9, 9]), clip(&[5, 5, 6, 6]), clip(null())) }, (1, 1, 1));
}

fn check(managed: bool) {
    let (send, made) = std::sync::mpsc::channel();
    let thread = spawn_title_thread("port: window", 1 << 20, move || window_thread(send)).unwrap();
    let window = made.recv().unwrap();
    surface_over_the_bridge(window);
    let mut painter = painter(window);

    let foreground = user32!(GetForegroundWindow: extern "win64" fn() -> usize);
    until(window, &mut painter, "focus", || told(WM_SETFOCUS, 0));
    assert_eq!(foreground(), window);
    assert!(told(WM_ACTIVATEAPP, 1) && told(WM_ACTIVATE, 1));

    // Only the window's thread has messages.
    let peek = user32!(PeekMessageW: unsafe extern "win64" fn(*mut c_void, usize, u32, u32, u32) -> Bool);
    // SAFETY: nothing is written without a message.
    assert_eq!(unsafe { peek(null_mut(), 0, 0, 0, 1) }, 0);
    let post = user32!(PostMessageW: extern "win64" fn(usize, u32, usize, isize) -> Bool);
    assert_eq!((post(1, WM_NULL, 0, 0), post(window, WM_APP + 1, 7, -9)), (0, 1));
    until(window, &mut painter, "posted message", || told(WM_APP + 1, 7));

    let place = user32!(SetWindowPos: extern "win64" fn(usize, usize, i32, i32, i32, i32, u32) -> Bool);
    assert_eq!(place(window, 0, 5, 5, 800, 450, 0), 1);
    until(window, &mut painter, "new size", || near(client_size(window), (800, 450)));
    until(window, &mut painter, "WM_SIZE", || {
        TOLD.lock().unwrap().iter().any(|&(_, m, w, l)| {
            (m, w) == (WM_SIZE, 0) && near((l as i32 & 0xFFFF, l as i32 >> 16), (800, 450))
        })
    });

    if managed {
        input(window, &mut painter, &mut Kwin::new(), SCREEN);
    } else {
        input(window, &mut painter, &mut XTest::new(), X11_SCREEN);
    }

    if managed {
        let style = user32!(SetWindowLongPtrW: extern "win64" fn(usize, i32, isize) -> isize);
        assert_eq!(style(window, GWL_STYLE, WS_POPUP), WS_OVERLAPPEDWINDOW);
        until(window, &mut painter, "full screen", || near(client_size(window), SCREEN));
        style(window, GWL_STYLE, WS_OVERLAPPEDWINDOW);
        until(window, &mut painter, "window again", || near(client_size(window), (800, 450)));

        let iconic = user32!(IsIconic: extern "win64" fn(usize) -> Bool);
        let mut hands = Kwin::new();
        hands.minimize(true);
        until(window, &mut painter, "minimized window", || told(WM_SIZE, 1));
        assert_eq!((iconic(window), client_size(window)), (1, (0, 0)));
        hands.minimize(false);
        until(window, &mut painter, "restored window", || iconic(window) == 0);
        hands.close();
    } else {
        assert!(yeet_user32::close());
    }
    thread.join().unwrap().unwrap();
    let told = TOLD.lock().unwrap();
    assert!(told.iter().all(|t| t.0 == told[0].0), "the procedure ran on several threads");
    assert_ne!(told[0].0, std::thread::current().id());
}

#[test]
#[ignore = "inside of wayland"]
fn in_wayland() {
    if session::inside() {
        check(true);
    }
}

#[test]
fn wayland() {
    session::run_test(Server::Kwin { scale: "1" }, "in_wayland");
}

#[test]
#[ignore = "inside of x11"]
fn in_x11() {
    if session::inside() {
        check(false);
    }
}

#[test]
fn x11() {
    session::run_test(Server::X11, "in_x11");
}

// ---- port.dll's own window code

/// build/port.dll mapped in this process, and its functions by the names in build/port.pdb.
struct Port {
    base: usize,
    entry: usize,
    symbols: String,
}

struct Answers;

impl yeet_loader::ImportResolver for Answers {
    fn resolve(&self, dll: &str, symbol: &yeet_loader::pe::ImportSymbol) -> yeet_loader::Resolution {
        yeet_loader::FirstOf(&[
            &yeet_kernel32::Kernel32,
            &yeet_ucrt::Ucrt,
            &yeet_win32::linux::Win32,
            &yeet_user32::User32,
            &XInput,
        ])
        .resolve(dll, symbol)
    }
}

/// xinput1_4.dll, with a pad of the test's own in slot 0 once [`PAD`] is set.
struct XInput;
static PAD: AtomicBool = AtomicBool::new(false);

impl yeet_loader::ImportResolver for XInput {
    fn resolve(&self, dll: &str, symbol: &yeet_loader::pe::ImportSymbol) -> yeet_loader::Resolution {
        let name = symbol.to_string();
        let address = match name.as_str() {
            _ if !dll.eq_ignore_ascii_case("xinput1_4.dll") => None,
            "XInputGetState" => Some(get_state as *const () as usize),
            _ => yeet_user32::xinput(&name),
        };
        address.map_or(yeet_loader::Resolution::Missing, |address| yeet_loader::Resolution::Found {
            address,
            provenance: yeet_loader::Provenance::Host,
        })
    }
}

unsafe extern "win64" fn get_state(slot: u32, state: *mut [u32; 4]) -> u32 {
    type GetState = unsafe extern "win64" fn(u32, *mut [u32; 4]) -> u32;
    let real = yeet_user32::xinput("XInputGetState").unwrap();
    // SAFETY: the function of that name, with the caller's XINPUT_STATE.
    let answer = unsafe { std::mem::transmute::<usize, GetState>(real)(slot, state) };
    assert_eq!(answer, 1167, "the session has no devices");
    if slot != 0 || !PAD.load(Ordering::Relaxed) {
        return answer;
    }
    // SAFETY: as above. Button A.
    unsafe { state.write([1, 0x1000, 0, 0]) };
    0
}

impl Port {
    /// Before the threads that run it: one made earlier has no TEB.
    fn map() -> Self {
        use yeet_loader::{NativeTitleDlls, map_native_title};
        yeet_loader::serve_module("xinput1_4.dll");
        // SAFETY: an empty folder; the answers are those port.dll is bound to.
        unsafe { yeet_kernel32::set_library_folder("/tmp/run".into(), &Answers) };
        let build = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build");
        let path = build.join("port.dll");
        let bytes = std::fs::read(&path).expect("build/port.dll (tools/quick.sh)");
        // SAFETY: nothing else is mapped in this process.
        let title = unsafe { map_native_title(&path, &bytes, &|_| false) }.unwrap();
        title.bind(&NativeTitleDlls { inner: &Answers, dlls: &title.dlls }).unwrap();
        // SAFETY: bound above; no code of it has run.
        unsafe { title.finish() }.unwrap();
        let base = title.main.image_base as usize;
        let entry = base + title.main.info.entry_rva as usize;
        std::mem::forget(title);
        let publics = std::process::Command::new("llvm-pdbutil")
            .args(["dump", "--publics"])
            .arg(build.join("port.pdb"))
            .output()
            .expect("llvm-pdbutil");
        Port { base, entry, symbols: String::from_utf8(publics.stdout).unwrap() }
    }

    fn start(&self) {
        use yeet_loader::{DLL_PROCESS_ATTACH, run_module_tls_callbacks};
        run_module_tls_callbacks(self.base, DLL_PROCESS_ATTACH);
        // SAFETY: port.dll's entry point, on a thread with a TEB.
        let dll_main: extern "win64" fn(usize, u32, usize) -> i32 = unsafe { std::mem::transmute(self.entry) };
        assert_eq!(dll_main(self.base, DLL_PROCESS_ATTACH, 1), 1);
    }

    /// The address of a function in port.dll's first section.
    fn function(&self, name: &str) -> usize {
        const TEXT: usize = 0x1000;
        let mut lines = self.symbols.lines().skip_while(|l| !l.ends_with(&format!("`{name}`")));
        let place = lines.nth(1).unwrap_or_else(|| panic!("no {name} in port.pdb"));
        let offset = place.split("addr = 0001:").nth(1).expect("a function in .text");
        self.base + TEXT + offset.trim().parse::<usize>().unwrap()
    }
}

macro_rules! port {
    ($port:ident.$name:ident: $type:ty) => {
        // SAFETY: the function's type in src/window/window_pc.h or src/cpu/clock_pc.h.
        unsafe { std::mem::transmute::<usize, $type>($port.function(stringify!($name))) }
    };
}

extern "win64" fn resized(width: u32, height: u32) {
    *RESIZED.lock().unwrap() = (width as i32, height as i32);
}
static RESIZED: Mutex<(i32, i32)> = Mutex::new((0, 0));

#[repr(C)]
struct Desc {
    name: *const i8,
    width: u32,
    height: u32,
    show: i32,
}

/// The object's method at an offset of its table.
///
/// # Safety
/// `F` is the method's type.
unsafe fn method<F: Copy>(object: *const c_void, offset: usize) -> F {
    // SAFETY: an object starts with its table; the caller's type.
    unsafe { object.cast::<*const u8>().read().add(offset).cast::<F>().read() }
}

/// Asks IGameInput (rust/yeet_win32/src/input/gameinput.rs) for the reading of a kind now.
fn reading(game_input: *const c_void, kind: u32, use_it: impl FnOnce(*const c_void)) {
    type Current = unsafe extern "win64" fn(*const c_void, u32, *const c_void, *mut *const c_void) -> i32;
    let mut reading = null();
    // SAFETY: GetCurrentReading, and Release once it is used.
    unsafe {
        assert_eq!(method::<Current>(game_input, 0x20)(game_input, kind, null(), &mut reading), 0);
        use_it(reading);
        method::<unsafe extern "win64" fn(*const c_void) -> u32>(reading, 0x10)(reading);
    }
}

/// The keys the title's keyboard poll sees, as (scan code, virtual key).
fn keys_held(game_input: *const c_void) -> Vec<(u32, u32)> {
    type Count = unsafe extern "win64" fn(*const c_void) -> u32;
    type State = unsafe extern "win64" fn(*const c_void, u32, *mut [u32; 3]) -> u32;
    let mut keys = Vec::new();
    reading(game_input, 0x10, |reading| {
        // SAFETY: IGameInputReading::GetKeyCount and GetKeyState.
        unsafe {
            let count = method::<Count>(reading, 0x70)(reading);
            keys.resize(count as usize, [0; 3]);
            method::<State>(reading, 0x78)(reading, count, keys.as_mut_ptr());
        }
    });
    keys.iter().map(|k| (k[0], k[2] & 0xFF)).collect()
}

/// `InputPcMouseFrame` of src/input/input_pc.h.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct MouseFrame {
    motion: [f32; 2],
    wheel: f32,
    buttons: [u32; 3],
    at: [f32; 2],
    present: bool,
    captured: bool,
}

/// The buttons the title's pad poll sees, GameInput's bits.
fn pad_buttons(game_input: *const c_void) -> u32 {
    type State = unsafe extern "win64" fn(*const c_void, *mut [u32; 7]) -> bool;
    let mut state = [0; 7];
    reading(game_input, 0x4_0000, |reading| {
        // SAFETY: IGameInputReading::GetGamepadState.
        assert!(unsafe { method::<State>(reading, 0xB0)(reading, &mut state) });
    });
    state[0]
}

fn input_of_port_dll(port: &Port, game_input: *const c_void, window: usize, painter: &mut Painter) {
    let mut hands = Kwin::new();
    assert_eq!(pad_buttons(game_input), 0);
    PAD.store(true, Ordering::Relaxed);
    until(window, painter, "the pad's A", || pad_buttons(game_input) == 4);
    PAD.store(false, Ordering::Relaxed);
    until(window, painter, "no pad", || pad_buttons(game_input) == 0);

    assert_eq!(keys_held(game_input), []);
    hands.key(W, true);
    until(window, painter, "W", || keys_held(game_input) == [(0x11, b'W'.into())]);
    hands.key(W, false);
    until(window, painter, "no key", || keys_held(game_input).is_empty());

    let latch = port!(port.input_pc_mouse_latch: extern "win64" fn());
    let frame = port!(port.input_pc_mouse_frame: extern "win64" fn() -> *const MouseFrame);
    let mouse = || {
        latch();
        // SAFETY: the latched frame, which only this thread changes.
        unsafe { frame().read() }
    };
    let position = user32!(GetCursorPos: unsafe extern "win64" fn(*mut [i32; 2]) -> Bool);
    let place = || {
        let mut at = [0; 2];
        // SAFETY: a POINT.
        (unsafe { position(&mut at) } != 0).then_some(at)
    };
    move_over(window, painter, &mut hands, SCREEN);
    until(window, painter, "a free mouse", || {
        let now = mouse();
        now.present && !now.captured && now.at.iter().all(|a| (0.0..1.0).contains(a)) && now.at != [0.0; 2]
    });
    // A click takes the mouse; it then goes on where an edge would have stopped the pointer.
    hands.left_button(true);
    until(window, painter, "a taken mouse", || mouse().captured);
    hands.left_button(false);
    until(window, painter, "a button let go", || mouse().buttons[0] == 0);
    until(window, painter, "a held pointer", || {
        let before = place();
        hands.move_by(1, 0);
        std::thread::sleep(Duration::from_millis(20));
        place() == before
    });
    mouse();
    let mut moved = 0.0;
    for _ in 0..50 {
        hands.move_by(100, 0);
    }
    until(window, painter, "5000 counts to the right", || {
        moved += mouse().motion[0];
        moved >= 5000.0
    });
    // A menu opens.
    port!(port.input_pc_set_hud: extern "win64" fn(bool, bool))(true, false);
    assert!(!mouse().captured);
    until(window, painter, "a free pointer", || {
        let before = place();
        hands.move_by(-1, 0);
        std::thread::sleep(Duration::from_millis(20));
        place() != before
    });

    // window_pc.c changes the mode, and once.
    let mode = port!(port.window_pc_mode: extern "win64" fn() -> i32);
    for (wanted, size) in [(1, SCREEN), (0, (960, 540))] {
        for (key, down) in [(ALT, true), (ENTER, true), (ENTER, false), (ALT, false)] {
            hands.key(key, down);
        }
        until(window, painter, "the other mode", || mode() == wanted && near(client_size(window), size));
    }
}
const ALT: u32 = 56;
const ENTER: u32 = 28;

/// Closing the window ends the process with code 0, before libtest can say anything.
const CLOSING: &str = "all well; closing";

fn window_of_port_dll(port: &Port) {
    port.start();
    let hwnd = port!(port.window_pc_hwnd: extern "win64" fn() -> usize);
    let set_resize = port!(port.window_pc_set_resize_hook: extern "win64" fn(extern "win64" fn(u32, u32)));
    let create = port!(port.window_pc_create: unsafe extern "win64" fn(*const Desc) -> i32);
    assert_eq!(hwnd(), 0);
    let game_input = port!(port.input_pc_create_gameinput: extern "win64" fn() -> *const c_void)();
    set_resize(resized);
    let desc = Desc { name: c"Test".as_ptr().cast(), width: 1280, height: 720, show: 1 };
    // SAFETY: a window_pc_desc.
    assert_eq!(unsafe { create(&desc) }, 1);
    let window = hwnd();
    assert_ne!(window, 0);
    let mut painter = painter(window);

    let focused = port!(port.window_pc_focused: extern "win64" fn() -> i32);
    until(window, &mut painter, "focus", || focused() == 1);
    let size = port!(port.window_pc_client_size: extern "win64" fn(&mut u32, &mut u32));
    let client = || {
        let (mut width, mut height) = (0, 0);
        size(&mut width, &mut height);
        (width as i32, height as i32)
    };
    until(window, &mut painter, "the size asked for", || near(client(), (1280, 720)));
    let monitor = port!(port.window_pc_monitor_size: extern "win64" fn(&mut u32, &mut u32));
    let mut screen = (0, 0);
    monitor(&mut screen.0, &mut screen.1);
    assert_eq!(screen, SCREEN);
    let refresh = port!(port.clock_pc_refresh: extern "win64" fn(&mut u32, &mut u32) -> bool);
    let (mut numerator, mut denominator) = (0, 0);
    assert!(refresh(&mut numerator, &mut denominator));
    let hertz = f64::from(numerator) / f64::from(denominator);
    assert!((59.0..60.5).contains(&hertz), "{numerator}/{denominator}");

    let set_mode = port!(port.window_pc_set_mode: extern "win64" fn(i32));
    set_mode(1);
    until(window, &mut painter, "borderless window", || client() == (SCREEN.0 as i32, SCREEN.1 as i32));
    assert_eq!(*RESIZED.lock().unwrap(), client());
    set_mode(0);
    until(window, &mut painter, "windowed window", || near(client(), (1280, 720)));
    let output = port!(port.window_pc_output_size_changed: extern "win64" fn(u32, u32));
    output(960, 540);
    until(window, &mut painter, "the new output size", || near(client(), (960, 540)));
    let pump = port!(port.window_pc_pump: extern "win64" fn() -> u32);
    assert_eq!(pump(), 0);

    input_of_port_dll(port, game_input, window, &mut painter);

    let exiting = port!(port.window_pc_exiting: extern "win64" fn() -> i32);
    assert_eq!(exiting(), 0);
    println!("{CLOSING}");
    Kwin::new().close();
    loop {
        std::thread::park();
    }
}

#[test]
#[ignore = "inside of port_dll"]
fn in_port_dll() {
    if session::inside() {
        let port = Port::map();
        spawn_title_thread("title main", 8 << 20, move || window_of_port_dll(&port)).unwrap().join().unwrap().unwrap();
    }
}

#[test]
#[ignore = "runs build/port.dll (tools/quick.sh), and needs llvm-pdbutil"]
fn port_dll() {
    let test = std::env::current_exe().unwrap();
    let output = session::run(Server::Kwin { scale: "1" }, &test, "--exact in_port_dll --ignored --nocapture");
    println!("{output}");
    assert!(output.contains(CLOSING));
}
