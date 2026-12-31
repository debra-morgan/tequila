//! The window: its class, its making, size, style and state.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::thread::ThreadId;

use ash::vk;
use yeet_loader::thread::set_last_error;
use yeet_window::{Desc, Mode, System};

use crate::{
    Bool, ERROR_INVALID_PARAMETER, ERROR_INVALID_WINDOW_HANDLE, ERROR_NOT_SUPPORTED, FALSE, Hwnd, Point, Rect, TRUE,
    answer, fail, locked, messages,
};

pub(crate) type Proc = unsafe extern "win64" fn(Hwnd, u32, usize, isize) -> isize;

const ERROR_CANNOT_FIND_WND_CLASS: u32 = 1407;
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
const ERROR_RESOURCE_NAME_NOT_FOUND: u32 = 1814;

const WS_POPUP: u32 = 0x8000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;

/// The one window's handle.
pub(crate) const HANDLE: Hwnd = 0x1_0002;

pub(crate) struct Window {
    pub(crate) native: yeet_window::Window,
    pub(crate) procedure: Proc,
    pub(crate) owner: ThreadId,
    owner_id: u32,
    style: AtomicU32,
    ex_style: AtomicU32,
    put_away: AtomicBool,
}

static WINDOW: OnceLock<Window> = OnceLock::new();

pub(crate) fn window() -> Option<&'static Window> {
    WINDOW.get()
}

pub(crate) fn of(handle: Hwnd) -> Result<&'static Window, u32> {
    window().filter(|_| handle == HANDLE).ok_or(ERROR_INVALID_WINDOW_HANDLE)
}

/// Windows' borderless window over its monitor, which is full screen here.
fn full_screen(style: u32) -> bool {
    style & WS_POPUP != 0 && style & WS_CAPTION != WS_CAPTION
}

/// Makes the surface of the window `handle` names: rust/yeet_vkbridge's `SurfaceMaker`.
pub fn surface(
    handle: usize,
    get: vk::PFN_vkGetInstanceProcAddr,
    instance: vk::Instance,
) -> Result<vk::SurfaceKHR, vk::Result> {
    let window = of(handle).map_err(|_| vk::Result::ERROR_INITIALIZATION_FAILED)?;
    // SAFETY: the bridge gives libvulkan's own function and a live instance, made with every surface
    // extension there is. The window is never dropped.
    unsafe { window.native.create_surface(get, instance) }
}

// ---- the class and the window

/// `WNDCLASSEXW`.
#[repr(C)]
struct Class {
    size: u32,
    style: u32,
    procedure: Option<Proc>,
    class_extra: i32,
    window_extra: i32,
    instance: *mut c_void,
    icon: *mut c_void,
    cursor: *mut c_void,
    background: *mut c_void,
    menu: *const u16,
    name: *const u16,
    small_icon: *mut c_void,
}
const _: () = assert!(size_of::<Class>() == 80);

static CLASSES: LazyLock<Mutex<HashMap<String, Proc>>> = LazyLock::new(Mutex::default);

/// The string; nothing for null and for an atom.
///
/// # Safety
/// `text` is null, an atom, or NUL-terminated.
unsafe fn wide(text: *const u16) -> Option<String> {
    if text.addr() <= 0xFFFF {
        return None;
    }
    // SAFETY: the caller's promise: every unit up to the NUL is readable.
    let units = (0..).map(|i| unsafe { text.add(i).read_unaligned() }).take_while(|&u| u != 0);
    Some(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}

/// Of the class only the procedure is used.
///
/// # Safety
/// `class` is null or a `WNDCLASSEXW`.
unsafe extern "win64" fn RegisterClassExW(class: *const Class) -> u16 {
    // SAFETY: the caller's promise.
    let Some(class) = (unsafe { class.as_ref() }).filter(|c| c.size as usize == size_of::<Class>()) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    // SAFETY: the caller's class.
    let (Some(procedure), Some(name)) = (class.procedure, unsafe { wide(class.name) }) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    let mut classes = locked(&CLASSES);
    if classes.contains_key(&name) {
        return fail(ERROR_CLASS_ALREADY_EXISTS, 0);
    }
    classes.insert(name, procedure);
    0xC000 + classes.len() as u16
}

/// Opens the window at once, though Windows would leave it hidden: a failure is then this call's. Its
/// size comes with `SetWindowPos`. The procedure hears nothing of the making (no `WM_CREATE`).
///
/// # Safety
/// The strings are null, atoms or NUL-terminated.
#[allow(clippy::too_many_arguments, reason = "Windows' own")]
unsafe extern "win64" fn CreateWindowExW(
    ex_style: u32,
    class: *const u16,
    name: *const u16,
    style: u32,
    _x: i32,
    _y: i32,
    width: i32,
    height: i32,
    parent: Hwnd,
    _menu: *mut c_void,
    _instance: *mut c_void,
    _parameter: *mut c_void,
) -> Hwnd {
    // SAFETY: the caller's promise.
    let (class, name) = unsafe { (wide(class), wide(name).unwrap_or_default()) };
    let Some(procedure) = class.and_then(|c| locked(&CLASSES).get(&c).copied()) else {
        return fail(ERROR_CANNOT_FIND_WND_CLASS, 0);
    };
    // Tequila's own small windows, painted by Windows' text functions: there are none, and it goes on without them.
    const WS_EX_LAYERED: u32 = 0x8_0000;
    if ex_style & WS_EX_LAYERED != 0 {
        tracing::debug!("user32: a layered window is refused");
        return fail(ERROR_NOT_SUPPORTED, 0);
    }
    if parent != 0 || window().is_some() {
        tracing::error!("user32: a second window is refused");
        return fail(ERROR_NOT_SUPPORTED, 0);
    }
    // CW_USEDEFAULT is negative.
    let size = |given: i32, default| u32::try_from(given).ok().filter(|&s| s > 0).unwrap_or(default);
    let desc = Desc {
        name: &name,
        app_id: "yeet",
        width: size(width, 1280),
        height: size(height, 720),
        mode: if full_screen(style) { Mode::Fullscreen } else { Mode::Windowed },
        system: System::Auto,
        // window_pc.c does it, on WM_SYSKEYDOWN.
        alt_enter: false,
    };
    let native = match yeet_window::Window::open(&desc, messages::queue) {
        Ok(native) => native,
        Err(error) => {
            tracing::error!("user32: no window: {error}");
            return fail(ERROR_NOT_SUPPORTED, 0);
        }
    };
    let made = Window {
        native,
        procedure,
        owner: std::thread::current().id(),
        // SAFETY: no arguments.
        owner_id: unsafe { libc::gettid() } as u32,
        style: AtomicU32::new(style),
        ex_style: AtomicU32::new(ex_style),
        put_away: AtomicBool::new(false),
    };
    if WINDOW.set(made).is_err() {
        return fail(ERROR_NOT_SUPPORTED, 0);
    }
    HANDLE
}

// ---- size and place

/// Nothing while minimized, as on Windows.
///
/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn GetClientRect(handle: Hwnd, out: *mut Rect) -> Bool {
    let size = |w: &Window| if w.native.hidden() { (0, 0) } else { w.native.client_size() };
    // SAFETY: the caller's promise.
    unsafe { answer(out, of(handle).map(|w| Rect::of(size(w)))) }
}

/// The frame is the desktop's and counts for nothing here.
extern "win64" fn AdjustWindowRectEx(rect: *mut Rect, _style: u32, _menu: Bool, _ex_style: u32) -> Bool {
    if rect.is_null() { fail(ERROR_INVALID_PARAMETER, FALSE) } else { TRUE }
}

/// The size only: the desktop places the window. A full-screen window has its monitor's.
extern "win64" fn SetWindowPos(
    handle: Hwnd,
    _after: Hwnd,
    _x: i32,
    _y: i32,
    width: i32,
    height: i32,
    flags: u32,
) -> Bool {
    const SWP_NOSIZE: u32 = 1;
    let window = match of(handle) {
        Ok(window) => window,
        Err(code) => return fail(code, FALSE),
    };
    if flags & SWP_NOSIZE == 0 && !full_screen(window.style.load(Ordering::Relaxed)) {
        let (Ok(width @ 1..), Ok(height @ 1..)) = (u32::try_from(width), u32::try_from(height)) else {
            return fail(ERROR_INVALID_PARAMETER, FALSE);
        };
        window.native.set_size(width, height);
    }
    TRUE
}

/// `WINDOWPLACEMENT`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Placement {
    length: u32,
    flags: u32,
    show: u32,
    minimized: Point,
    maximized: Point,
    normal: Rect,
}
const _: () = assert!(size_of::<Placement>() == 44);

/// # Safety
/// `out` is null or writable.
unsafe extern "win64" fn GetWindowPlacement(handle: Hwnd, out: *mut Placement) -> Bool {
    const SW_SHOWNORMAL: u32 = 1;
    const SW_SHOWMINIMIZED: u32 = 2;
    let none = Point { x: -1, y: -1 };
    let placement = of(handle).map(|w| Placement {
        length: size_of::<Placement>() as u32,
        flags: 0,
        show: if w.native.hidden() { SW_SHOWMINIMIZED } else { SW_SHOWNORMAL },
        minimized: none,
        maximized: none,
        normal: Rect::of(w.native.client_size()),
    });
    // SAFETY: the caller's promise.
    unsafe { answer(out, placement) }
}

/// The size of the normal window; the rest of it is the desktop's.
///
/// # Safety
/// `placement` is null or a `WINDOWPLACEMENT`.
unsafe extern "win64" fn SetWindowPlacement(handle: Hwnd, placement: *const Placement) -> Bool {
    // SAFETY: the caller's promise.
    let Some(Placement { normal, .. }) = (unsafe { placement.as_ref() }) else {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    };
    SetWindowPos(handle, 0, 0, 0, normal.right - normal.left, normal.bottom - normal.top, 0)
}

// ---- style and state

const GWL_STYLE: i32 = -16;
const GWL_EXSTYLE: i32 = -20;

fn long(window: &Window, index: i32) -> Result<&AtomicU32, u32> {
    match index {
        GWL_STYLE => Ok(&window.style),
        GWL_EXSTYLE => Ok(&window.ex_style),
        _ => Err(ERROR_NOT_SUPPORTED),
    }
}

extern "win64" fn GetWindowLongPtrW(handle: Hwnd, index: i32) -> isize {
    match of(handle).and_then(|w| long(w, index)) {
        Ok(value) => value.load(Ordering::Relaxed) as i32 as isize,
        Err(code) => fail(code, 0),
    }
}

extern "win64" fn SetWindowLongPtrW(handle: Hwnd, index: i32, value: isize) -> isize {
    let (window, place) = match of(handle).and_then(|w| Ok((w, long(w, index)?))) {
        Ok(found) => found,
        Err(code) => return fail(code, 0),
    };
    let value = value as u32;
    let was = place.swap(value, Ordering::Relaxed);
    if index == GWL_STYLE && full_screen(was) != full_screen(value) {
        window.native.set_mode(if full_screen(value) { Mode::Fullscreen } else { Mode::Windowed });
    }
    // 0 may be the old value: the last error tells it from a failure.
    set_last_error(0);
    was as i32 as isize
}

/// The window is on the screen from its making on. Hiding it is for good, as when the title ends; nothing
/// else (minimize, maximize) is done.
extern "win64" fn ShowWindow(handle: Hwnd, show: i32) -> Bool {
    const SW_HIDE: i32 = 0;
    const SW_SHOWNORMAL: i32 = 1;
    const SW_SHOW: i32 = 5;
    const SW_SHOWDEFAULT: i32 = 10;
    let window = match of(handle) {
        Ok(window) => window,
        Err(code) => return fail(code, FALSE),
    };
    let hide = show == SW_HIDE;
    let was_hidden = window.put_away.fetch_or(hide, Ordering::Relaxed);
    if hide && !was_hidden {
        window.native.put_away();
    } else if !hide && (was_hidden || !matches!(show, SW_SHOWNORMAL | SW_SHOW | SW_SHOWDEFAULT)) {
        tracing::warn!("user32: ShowWindow({show}) is not done");
    }
    (!was_hidden).into()
}

extern "win64" fn ShowWindowAsync(handle: Hwnd, show: i32) -> Bool {
    if let Err(code) = of(handle) {
        return fail(code, FALSE);
    }
    ShowWindow(handle, show);
    TRUE
}

/// Nothing waits to be painted.
extern "win64" fn UpdateWindow(handle: Hwnd) -> Bool {
    of(handle).map_or_else(|code| fail(code, FALSE), |_| TRUE)
}

extern "win64" fn IsIconic(handle: Hwnd) -> Bool {
    of(handle).map_or_else(|code| fail(code, FALSE), |w| w.native.hidden().into())
}

/// A maximized window isn't told from others: a size set waits until it is a normal one.
extern "win64" fn IsZoomed(handle: Hwnd) -> Bool {
    of(handle).map_or_else(|code| fail(code, FALSE), |_| FALSE)
}

extern "win64" fn GetForegroundWindow() -> Hwnd {
    window().filter(|w| w.native.focused()).map_or(0, |_| HANDLE)
}

/// # Safety
/// `process` is null or writable.
unsafe extern "win64" fn GetWindowThreadProcessId(handle: Hwnd, process: *mut u32) -> u32 {
    let window = match of(handle) {
        Ok(window) => window,
        Err(code) => return fail(code, 0),
    };
    if !process.is_null() {
        // SAFETY: not null; the caller's promise.
        unsafe { process.write(std::process::id()) };
    }
    window.owner_id
}

/// Sizes are pixels already.
extern "win64" fn SetProcessDPIAware() -> Bool {
    TRUE
}

/// There are no icons.
extern "win64" fn LoadIconW(_instance: *mut c_void, _name: *const u16) -> *mut c_void {
    fail(ERROR_RESOURCE_NAME_NOT_FOUND, std::ptr::null_mut())
}

/// `IDC_ARROW`, which is its own handle. There are no other cursors.
pub(crate) const ARROW: usize = 32512;

extern "win64" fn LoadCursorW(instance: *mut c_void, name: usize) -> usize {
    if instance.is_null() && name == ARROW { ARROW } else { fail(ERROR_RESOURCE_NAME_NOT_FOUND, 0) }
}

/// No dialog can be shown.
extern "win64" fn DialogBoxIndirectParamW(
    _instance: *mut c_void,
    _template: *const u32,
    _parent: Hwnd,
    _procedure: *const c_void,
    _parameter: isize,
) -> isize {
    tracing::error!("user32: a dialog is refused");
    fail(ERROR_NOT_SUPPORTED, -1)
}

/// There are no brushes: nothing but the swap chain paints the window.
extern "win64" fn GetStockObject(_which: i32) -> *mut c_void {
    std::ptr::null_mut()
}

pub(crate) fn gdi_export(function: &str) -> Option<usize> {
    functions!(function; GetStockObject)
}

pub(crate) fn export(function: &str) -> Option<usize> {
    functions!(function;
        RegisterClassExW, CreateWindowExW, GetClientRect, AdjustWindowRectEx, SetWindowPos, GetWindowPlacement,
        SetWindowPlacement, GetWindowLongPtrW, SetWindowLongPtrW, ShowWindow, ShowWindowAsync, UpdateWindow,
        IsIconic, IsZoomed, GetForegroundWindow, GetWindowThreadProcessId, SetProcessDPIAware, LoadIconW,
        LoadCursorW, DialogBoxIndirectParamW,
    )
}

// ---- for DXVK's DXGI (tequila_launch's src/host.rs)

pub fn is_window(handle: usize) -> bool {
    of(handle).is_ok()
}

pub fn is_minimized(handle: usize) -> bool {
    of(handle).is_ok_and(|w| w.native.hidden())
}

pub fn client_size(handle: usize) -> Option<(u32, u32)> {
    of(handle).ok().map(|w| w.native.client_size())
}

/// A full-screen window keeps its monitor's size.
pub fn resize(handle: usize, width: u32, height: u32) {
    if let Ok(window) = of(handle)
        && width > 0
        && height > 0
        && !full_screen(window.style.load(Ordering::Relaxed))
    {
        window.native.set_size(width, height);
    }
}

/// The one the window is on.
pub fn monitor() -> Option<yeet_window::Monitor> {
    window()?.native.monitor()
}
