//! The window on Wayland.
//!
//! All Wayland proxies live on a dedicated `wl_event_queue` (via a `wl_display`
//! wrapper), keeping our event thread isolated from Vulkan WSI's own queue.
//! Once the event loop starts, all proxy mutations are marshalled on that single
//! thread via an `eventfd`-woken command queue.
//!
//! From PengVIn (868b0c8, GPL-3.0-or-later, crates/pengvin-win32/src/wayland.rs); the changes are in
//! rust/pengvin/PORT-CHANGES.md. The port's own is most of `WindowState`: it follows the states and
//! bounds the compositor sends, and turns input into events where PengVIn keeps it to be asked for.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use wayland_client::backend::protocol::{
    wl_argument as WlArgument, wl_interface as WlInterface, wl_message as WlMessage,
};
use wayland_client::protocol::{
    wl_compositor, wl_display, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1, wp_content_type_v1,
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::event::Motion;
use crate::window::{MIN_CLIENT, fit};
use crate::{Button, Desc, Event, Mode, Monitor, NativeWindow, locked};

type WlDisplay = c_void;
type WlEventQueue = c_void;
type WlProxy = c_void;

fn interface<P: wayland_client::Proxy>() -> &'static WlInterface {
    P::interface().c_ptr.expect("Wayland C protocol descriptor")
}

type WlDispatcherFunc = unsafe extern "C" fn(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int;

const WL_MARSHAL_FLAG_DESTROY: u32 = 1 << 0;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;
const BTN_FORWARD: u32 = 0x115;
const BTN_BACK: u32 = 0x116;
/// `wl_pointer.axis`'s vertical scroll, and how far one wheel notch scrolls where the compositor
/// sends no `axis_discrete` (libinput's 15 degrees per notch).
const SCROLL_PER_NOTCH: f64 = 15.0;

struct Wayland {
    display_connect: unsafe extern "C" fn(*const c_char) -> *mut WlDisplay,
    display_disconnect: unsafe extern "C" fn(*mut WlDisplay),
    display_get_fd: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_flush: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_roundtrip_queue: unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    display_dispatch_queue_pending:
        unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    display_prepare_read_queue: unsafe extern "C" fn(*mut WlDisplay, *mut WlEventQueue) -> c_int,
    display_read_events: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_cancel_read: unsafe extern "C" fn(*mut WlDisplay),
    display_get_error: unsafe extern "C" fn(*mut WlDisplay) -> c_int,
    display_create_queue: unsafe extern "C" fn(*mut WlDisplay) -> *mut WlEventQueue,
    event_queue_destroy: unsafe extern "C" fn(*mut WlEventQueue),
    proxy_create_wrapper: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    proxy_wrapper_destroy: unsafe extern "C" fn(*mut c_void),
    proxy_set_queue: unsafe extern "C" fn(*mut WlProxy, *mut WlEventQueue),
    proxy_get_version: unsafe extern "C" fn(*mut WlProxy) -> u32,
    proxy_destroy: unsafe extern "C" fn(*mut WlProxy),
    proxy_add_dispatcher:
        unsafe extern "C" fn(*mut WlProxy, WlDispatcherFunc, *const c_void, *mut c_void) -> c_int,
    proxy_marshal_array_flags: unsafe extern "C" fn(
        *mut WlProxy,
        u32,
        *const WlInterface,
        u32,
        u32,
        *mut WlArgument,
    ) -> *mut WlProxy,

    wl_output_interface: *const WlInterface,
}

// SAFETY: `Wayland` holds only immutable function pointers and `'static`
// protocol descriptors created once during `load()`.
unsafe impl Send for Wayland {}
// SAFETY: as above.
unsafe impl Sync for Wayland {}

impl Wayland {
    /// # Safety
    /// `registry` is live and has a global `name` of this interface.
    unsafe fn bind(
        &self,
        registry: *mut WlProxy,
        name: u32,
        interface: *const WlInterface,
        version: u32,
    ) -> *mut WlProxy {
        // SAFETY: the caller's.
        unsafe {
            let mut args = [
                WlArgument { u: name },
                WlArgument {
                    s: (*interface).name,
                },
                WlArgument { u: version },
                WlArgument { o: ptr::null() },
            ];
            (self.proxy_marshal_array_flags)(
                registry,
                wl_registry::REQ_BIND_OPCODE.into(),
                interface,
                version,
                0,
                args.as_mut_ptr(),
            )
        }
    }

    /// # Safety
    /// `proxy` is live; `args` are what the protocol says for `opcode`, `object` the interface of
    /// the object it makes, else null.
    unsafe fn send(
        &self,
        proxy: *mut WlProxy,
        opcode: u16,
        object: *const WlInterface,
        args: &mut [WlArgument],
    ) -> *mut WlProxy {
        // SAFETY: the caller's.
        unsafe {
            (self.proxy_marshal_array_flags)(
                proxy,
                opcode.into(),
                object,
                (self.proxy_get_version)(proxy),
                0,
                args.as_mut_ptr(),
            )
        }
    }
}

const NOT_FOUND: &str = "libwayland-client.so.0 not found";

fn wayland() -> Result<&'static Wayland, String> {
    static WL: OnceLock<Result<Wayland, String>> = OnceLock::new();
    WL.get_or_init(load).as_ref().map_err(Clone::clone)
}

fn load() -> Result<Wayland, String> {
    // SAFETY: loading a system library by soname; it stays loaded for the
    // life of the process.
    let lib = unsafe {
        libc::dlopen(
            c"libwayland-client.so.0".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL,
        )
    };
    if lib.is_null() {
        return Err(NOT_FOUND.into());
    }
    let sym = |name: &CStr| {
        // SAFETY: `lib` is a live handle; `name` is NUL-terminated.
        let p = unsafe { libc::dlsym(lib, name.as_ptr()) };
        if p.is_null() {
            Err(format!(
                "libwayland-client.so.0 has no {}",
                name.to_string_lossy()
            ))
        } else {
            Ok(p)
        }
    };
    unsafe fn function<F>(p: *mut c_void) -> F {
        assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
        // SAFETY: the caller's contract: `p` is a function of type `F`.
        unsafe { std::mem::transmute_copy(&p) }
    }

    let wl_output_interface = sym(c"wl_output_interface")?.cast::<WlInterface>();

    // SAFETY: each symbol is libwayland-client's function of that name,
    // verified against wayland-client-core.h.
    unsafe {
        Ok(Wayland {
            display_connect: function(sym(c"wl_display_connect")?),
            display_disconnect: function(sym(c"wl_display_disconnect")?),
            display_get_fd: function(sym(c"wl_display_get_fd")?),
            display_flush: function(sym(c"wl_display_flush")?),
            display_roundtrip_queue: function(sym(c"wl_display_roundtrip_queue")?),
            display_dispatch_queue_pending: function(sym(c"wl_display_dispatch_queue_pending")?),
            display_prepare_read_queue: function(sym(c"wl_display_prepare_read_queue")?),
            display_read_events: function(sym(c"wl_display_read_events")?),
            display_cancel_read: function(sym(c"wl_display_cancel_read")?),
            display_get_error: function(sym(c"wl_display_get_error")?),
            display_create_queue: function(sym(c"wl_display_create_queue")?),
            event_queue_destroy: function(sym(c"wl_event_queue_destroy")?),
            proxy_create_wrapper: function(sym(c"wl_proxy_create_wrapper")?),
            proxy_wrapper_destroy: function(sym(c"wl_proxy_wrapper_destroy")?),
            proxy_set_queue: function(sym(c"wl_proxy_set_queue")?),
            proxy_get_version: function(sym(c"wl_proxy_get_version")?),
            proxy_destroy: function(sym(c"wl_proxy_destroy")?),
            proxy_add_dispatcher: function(sym(c"wl_proxy_add_dispatcher")?),
            proxy_marshal_array_flags: function(sym(c"wl_proxy_marshal_array_flags")?),
            wl_output_interface,
        })
    }
}

fn fixed_to_f64(f: i32) -> f64 {
    f64::from(f) / 256.0
}

/// Commands queued from other threads and executed on the Wayland event thread
/// so all Wayland proxies stay owned by one thread.
enum PendingOp {
    ShowCursor(bool),
    LockPointer(bool),
    SetMode(Mode),
    SetSize((u32, u32)),
    Minimize,
    Stop,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Output {
    id: usize,
    mode: Option<(u32, u32)>,
    refresh_mhz: u32,
    transform: i32,
    scale: i32,
}

impl Output {
    /// The output's size in pixels as the desktop shows it: the mode, turned for 90 and 270
    /// degrees (a portrait monitor is driven at 1920x1080 and shows 1080x1920).
    fn pixels(&self) -> Option<(u32, u32)> {
        self.mode.map(|(w, h)| {
            if self.transform & 1 == 1 {
                (h, w)
            } else {
                (w, h)
            }
        })
    }
}

fn shows_at_scale((pw, ph): (u32, u32), (lw, lh): (u32, u32)) -> bool {
    let cross = (u64::from(pw) * u64::from(lh)).abs_diff(u64::from(ph) * u64::from(lw));
    pw >= lw && ph >= lh && cross <= u64::from(pw.max(ph))
}

/// The states of an `xdg_toplevel.configure`.
#[derive(Clone, Copy, Default)]
struct Toplevel {
    size: (i32, i32),
    fullscreen: bool,
    /// Maximized or tiled: the size is the compositor's.
    maximized: bool,
    hidden: bool,
}

/// Sizes are the client area's in pixels, "logical" ones in the compositor's units, 120ths of the
/// scale apart.
struct WindowState {
    outputs: Vec<Output>,
    entered: Option<usize>,
    client: (u32, u32),
    /// The client area wanted for a normal window.
    windowed: (u32, u32),
    pending: Toplevel,
    now: Toplevel,
    configured: bool,
    /// The logical size the compositor gave; `None` where it leaves the size to us.
    given: Option<(u32, u32)>,
    /// The logical room the compositor sees for a normal window; 0 is unknown.
    bounds: (u32, u32),
    has_viewport: bool,
    preferred_scale: Option<u32>,
    destination: Option<(u32, u32)>,
    destination_sent: Option<(u32, u32)>,
    keyboard_focus: bool,
    keys_down: Vec<u32>,
    keyboard_layout: Option<crate::keyboard_layout::Layout>,
    pointer_entered: bool,
    pointer_enter_serial: u32,
    pointer_last: Option<(f64, f64)>,
    scroll: f64,
    frame_discrete: Option<i32>,
    frame_distance: f64,
    cursor_hidden: bool,
    pointer_locked: bool,
    has_relative_pointer: bool,
    motion: Motion,
    events: VecDeque<Event>,
    stopped: bool,
}

impl WindowState {
    fn new(windowed: (u32, u32)) -> Self {
        Self {
            outputs: Vec::new(),
            entered: None,
            client: windowed,
            windowed,
            pending: Toplevel::default(),
            now: Toplevel::default(),
            configured: false,
            given: None,
            bounds: (0, 0),
            has_viewport: false,
            preferred_scale: None,
            destination: None,
            destination_sent: None,
            keyboard_focus: false,
            keys_down: Vec::new(),
            keyboard_layout: None,
            pointer_entered: false,
            pointer_enter_serial: 0,
            pointer_last: None,
            scroll: 0.0,
            frame_discrete: None,
            frame_distance: 0.0,
            cursor_hidden: false,
            pointer_locked: false,
            has_relative_pointer: false,
            motion: Motion::default(),
            events: VecDeque::new(),
            stopped: false,
        }
    }

    // ---- outputs

    fn output_mut(&mut self, id: usize) -> &mut Output {
        if let Some(at) = self.outputs.iter().position(|o| o.id == id) {
            return &mut self.outputs[at];
        }
        self.outputs.push(Output {
            id,
            scale: 1,
            ..Output::default()
        });
        self.outputs.last_mut().expect("just pushed")
    }

    fn on_output_mode(&mut self, id: usize, flags: u32, (width, height): (i32, i32), refresh: i32) {
        if flags & wl_output::Mode::Current.bits() == 0 || width <= 0 || height <= 0 {
            return;
        }
        let output = self.output_mut(id);
        output.mode = Some((width as u32, height as u32));
        output.refresh_mhz = refresh.max(0) as u32;
    }

    fn entered_output(&self) -> Option<&Output> {
        self.outputs.iter().find(|o| Some(o.id) == self.entered)
    }

    /// The output the window is on, else the first.
    fn screen_output(&self) -> Option<&Output> {
        self.entered_output().or(self.outputs.first())
    }

    fn on_surface_enter(&mut self, id: usize) {
        self.entered = Some(id);
        self.refit();
    }

    fn on_surface_leave(&mut self, id: usize) {
        if self.entered == Some(id) {
            self.entered = None;
        }
    }

    // ---- size

    /// The pixels of a full-screen window of this logical size: the output's own, as a fractional
    /// scale does not always give them back exactly.
    fn fullscreen_pixels(&self, logical: (u32, u32)) -> Option<(u32, u32)> {
        if let Some(entered) = self.entered_output() {
            return entered.pixels();
        }
        let mut fits = self
            .outputs
            .iter()
            .filter_map(Output::pixels)
            .filter(|&p| shows_at_scale(p, logical));
        let first = fits.next()?;
        fits.all(|p| p == first).then_some(first)
    }

    /// In 120ths. Without a viewport a buffer pixel is a logical one.
    fn scale(&self) -> u64 {
        if !self.has_viewport {
            return 120;
        }
        let whole = || self.screen_output().map_or(1, |o| o.scale.max(1) as u32) * 120;
        self.preferred_scale.unwrap_or_else(whole).max(1).into()
    }

    fn to_pixels(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let scale = self.scale();
        let pixels = |l: u32| ((u64::from(l) * scale + 60) / 120) as u32;
        (pixels(w), pixels(h))
    }

    /// Down, so the surface never shows larger than the buffer's pixels (a size of 1 stays 1).
    fn to_logical(&self, (w, h): (u32, u32)) -> (u32, u32) {
        let scale = self.scale();
        let logical = |p: u32| ((u64::from(p) * 120 / scale) as u32).max(1);
        (logical(w), logical(h))
    }

    /// The client area and what the compositor shows it at, from everything known now.
    fn refit(&mut self) {
        let logical = match self.given {
            Some(given) => {
                self.client = if self.now.fullscreen && self.has_viewport {
                    self.fullscreen_pixels(given)
                        .unwrap_or_else(|| self.to_pixels(given))
                } else {
                    self.to_pixels(given)
                };
                given
            }
            None => {
                self.client = fit(self.windowed, self.to_pixels(self.bounds));
                self.to_logical(self.client)
            }
        };
        self.destination = (self.has_viewport && logical != self.client).then_some(logical);
        self.say_size();
    }

    fn say_size(&mut self) {
        let (width, height) = self.client;
        self.events.push_back(Event::Resized { width, height });
    }

    fn on_preferred_scale(&mut self, scale: u32) {
        self.preferred_scale = (scale > 0).then_some(scale);
        if self.configured {
            self.refit();
        }
    }

    fn on_surface_configure(&mut self) {
        self.now = self.pending;
        let (w, h) = self.now.size;
        self.given = (w > 0 && h > 0).then_some((w.max(0) as u32, h.max(0) as u32));
        self.configured = true;
        self.events
            .push_back(Event::ModeChanged(Mode::fullscreen(self.now.fullscreen)));
        self.events.push_back(Event::Hidden(self.now.hidden));
        self.refit();
        if self.given.is_some() && !self.now.fullscreen && !self.now.maximized {
            self.windowed = self.client;
        }
    }

    /// Only a normal window takes the size now; `windowed` is where the others go back to if the
    /// compositor leaves that to us.
    fn on_set_size(&mut self, size: (u32, u32)) {
        self.windowed = size;
        if self.configured && !self.now.fullscreen && !self.now.maximized {
            self.given = None;
            self.refit();
        }
    }

    fn take_destination_change(&mut self) -> Option<Option<(u32, u32)>> {
        (self.destination != self.destination_sent).then(|| {
            self.destination_sent = self.destination;
            self.destination
        })
    }

    // ---- keyboard

    fn on_keyboard_focus(&mut self, focused: bool) {
        self.keyboard_focus = focused;
        self.keys_down.clear();
        self.events.push_back(Event::Focused(focused));
    }

    fn on_keyboard_key(&mut self, evdev: u32, state: u32) {
        let down = state != wl_keyboard::KeyState::Released as u32;
        if down == self.keys_down.contains(&evdev) {
            return; // a repeat, or the release of a key pressed before the focus came
        }
        if down {
            self.keys_down.push(evdev);
        } else {
            self.keys_down.retain(|&k| k != evdev);
        }
        if let Some((vk, scan)) = crate::keys::key(evdev) {
            self.events.push_back(Event::Key { vk, scan, down });
        }
    }

    // ---- pointer

    /// From the surface's own units to pixels.
    fn pointer_event(&self, (x, y): (f64, f64)) -> Event {
        let (w, h) = self.destination.unwrap_or(self.client);
        let scaled = |at: f64, pixels: u32, units: u32| {
            (at * f64::from(pixels) / f64::from(units.max(1))) as i32
        };
        Event::PointerMoved {
            x: scaled(x, self.client.0, w),
            y: scaled(y, self.client.1, h),
        }
    }

    fn on_pointer_enter(&mut self, serial: u32, sx: i32, sy: i32) {
        self.pointer_entered = true;
        self.pointer_enter_serial = serial;
        self.pointer_last = None;
        self.on_pointer_motion(sx, sy);
    }

    fn on_pointer_leave(&mut self) {
        self.pointer_entered = false;
        self.pointer_last = None;
        self.events.push_back(Event::PointerLeft);
    }

    fn on_pointer_motion(&mut self, sx: i32, sy: i32) {
        let at = (fixed_to_f64(sx), fixed_to_f64(sy));
        if !self.has_relative_pointer
            && let Some(last) = self.pointer_last
        {
            self.on_moved(at.0 - last.0, at.1 - last.1);
        }
        self.pointer_last = Some(at);
        if !self.pointer_locked {
            self.events.push_back(self.pointer_event(at));
        }
    }

    fn on_moved(&mut self, dx: f64, dy: f64) {
        if self.keyboard_focus
            && let Some(event) = self.motion.add(dx, dy)
        {
            self.events.push_back(event);
        }
    }

    fn on_pointer_button(&mut self, button: u32, state: u32) {
        let down = state == wl_pointer::ButtonState::Pressed as u32;
        let button = match button {
            BTN_LEFT => Button::Left,
            BTN_RIGHT => Button::Right,
            BTN_MIDDLE => Button::Middle,
            BTN_SIDE | BTN_BACK => Button::X1,
            BTN_EXTRA | BTN_FORWARD => Button::X2,
            _ => return,
        };
        self.events.push_back(Event::Button { button, down });
    }

    fn on_pointer_axis_discrete(&mut self, axis: u32, discrete: i32) {
        if axis == wl_pointer::Axis::VerticalScroll as u32 {
            self.frame_discrete = Some(self.frame_discrete.unwrap_or(0).saturating_add(discrete));
        }
    }

    fn on_pointer_axis(&mut self, axis: u32, value: i32, framed: bool) {
        if axis == wl_pointer::Axis::VerticalScroll as u32 {
            self.frame_distance += fixed_to_f64(value);
            // Pointers before version 5 have no frame event.
            if !framed {
                self.on_pointer_frame();
            }
        }
    }

    // Hyprland can send distance before the matching discrete count.
    // Wait for both before publishing any scroll.
    fn on_pointer_frame(&mut self) {
        let distance = std::mem::take(&mut self.frame_distance);
        let notches = if let Some(ticks) = self.frame_discrete.take() {
            ticks
        } else {
            self.scroll += distance;
            let notches = (self.scroll / SCROLL_PER_NOTCH).trunc();
            self.scroll -= notches * SCROLL_PER_NOTCH;
            notches as i32
        };
        if notches != 0 {
            self.events
                .push_back(Event::Wheel(notches.saturating_mul(-120)));
        }
    }

    fn cursor_off(&self) -> bool {
        self.cursor_hidden || self.pointer_locked
    }
}

/// Wayland proxies owned by the connection (mutated only during `open`/
/// `create_window` before the event thread starts, and solely by the event
/// thread afterwards).
struct Proxies {
    registry: *mut WlProxy,
    compositor: *mut WlProxy,
    xdg_wm_base: *mut WlProxy,
    decoration_manager: *mut WlProxy,
    relative_pointer_manager: *mut WlProxy,
    pointer_constraints: *mut WlProxy,
    cursor_shape_manager: *mut WlProxy,
    idle_inhibit_manager: *mut WlProxy,
    viewporter: *mut WlProxy,
    fractional_scale_manager: *mut WlProxy,
    content_type_manager: *mut WlProxy,
    seat: *mut WlProxy,
    outputs: Vec<*mut WlProxy>,
    keyboard: *mut WlProxy,
    pointer: *mut WlProxy,
    relative_pointer: *mut WlProxy,
    cursor_shape_device: *mut WlProxy,
    idle_inhibitor: *mut WlProxy,
    locked_pointer: *mut WlProxy,
    surface: *mut WlProxy,
    xdg_surface: *mut WlProxy,
    xdg_toplevel: *mut WlProxy,
    decoration: *mut WlProxy,
    viewport: *mut WlProxy,
    fractional_scale: *mut WlProxy,
    content_type: *mut WlProxy,
}

impl Proxies {
    fn new() -> Self {
        Self {
            registry: ptr::null_mut(),
            compositor: ptr::null_mut(),
            xdg_wm_base: ptr::null_mut(),
            decoration_manager: ptr::null_mut(),
            relative_pointer_manager: ptr::null_mut(),
            pointer_constraints: ptr::null_mut(),
            cursor_shape_manager: ptr::null_mut(),
            idle_inhibit_manager: ptr::null_mut(),
            viewporter: ptr::null_mut(),
            fractional_scale_manager: ptr::null_mut(),
            content_type_manager: ptr::null_mut(),
            seat: ptr::null_mut(),
            outputs: Vec::new(),
            keyboard: ptr::null_mut(),
            pointer: ptr::null_mut(),
            relative_pointer: ptr::null_mut(),
            cursor_shape_device: ptr::null_mut(),
            idle_inhibitor: ptr::null_mut(),
            locked_pointer: ptr::null_mut(),
            surface: ptr::null_mut(),
            xdg_surface: ptr::null_mut(),
            xdg_toplevel: ptr::null_mut(),
            decoration: ptr::null_mut(),
            viewport: ptr::null_mut(),
            fractional_scale: ptr::null_mut(),
            content_type: ptr::null_mut(),
        }
    }
}

/// Heap-pinned shared data whose address is passed as `dispatcher_data` to
/// `libwayland-client`. Never moved while `Display` is alive.
struct Inner {
    wl: &'static Wayland,
    proxies: Mutex<Proxies>,
    state: Mutex<WindowState>,
    pending_ops: Mutex<Vec<PendingOp>>,
    wake_fd: c_int,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, WindowState> {
        locked(&self.state)
    }

    fn proxies(&self) -> MutexGuard<'_, Proxies> {
        locked(&self.proxies)
    }

    fn pending(&self) -> MutexGuard<'_, Vec<PendingOp>> {
        locked(&self.pending_ops)
    }

    fn wake(&self) {
        let one = 1u64;
        // SAFETY: `wake_fd` is a valid non-blocking eventfd.
        let _ = unsafe { libc::write(self.wake_fd, (&raw const one).cast(), size_of::<u64>()) };
    }

    /// Destroys a proxy via a destructor request (`opcode`) if its version is
    /// at least `since`, otherwise via `wl_proxy_destroy`.
    unsafe fn destroy_proxy(&self, proxy: *mut WlProxy, release_opcode: Option<(u32, u32)>) {
        if proxy.is_null() {
            return;
        }
        // SAFETY: `proxy` is a live wl_proxy owned by `self`.
        unsafe {
            let version = (self.wl.proxy_get_version)(proxy);
            if let Some((opcode, since)) = release_opcode
                && version >= since
            {
                (self.wl.proxy_marshal_array_flags)(
                    proxy,
                    opcode,
                    ptr::null(),
                    version,
                    WL_MARSHAL_FLAG_DESTROY,
                    ptr::null_mut(),
                );
            } else {
                (self.wl.proxy_destroy)(proxy);
            }
        }
    }

    unsafe fn attach_pointer_extensions(&self, proxies: &mut Proxies) {
        let self_ptr = ptr::from_ref(self).cast::<c_void>();
        if proxies.pointer.is_null() {
            return;
        }
        // SAFETY: all non-null proxies are live and bound on our queue.
        unsafe {
            if proxies.relative_pointer.is_null() && !proxies.relative_pointer_manager.is_null() {
                let mut args = [
                    WlArgument { o: ptr::null() },
                    WlArgument { o: proxies.pointer },
                ];
                let rp = self.wl.send(
                    proxies.relative_pointer_manager,
                    zwp_relative_pointer_manager_v1::REQ_GET_RELATIVE_POINTER_OPCODE,
                    interface::<zwp_relative_pointer_v1::ZwpRelativePointerV1>(),
                    &mut args,
                );
                if !rp.is_null() {
                    (self.wl.proxy_add_dispatcher)(
                        rp,
                        dispatch_relative_pointer,
                        self_ptr,
                        self_ptr.cast_mut(),
                    );
                    proxies.relative_pointer = rp;
                    self.state().has_relative_pointer = true;
                }
            }
            if proxies.cursor_shape_device.is_null() && !proxies.cursor_shape_manager.is_null() {
                let mut args = [
                    WlArgument { o: ptr::null() },
                    WlArgument { o: proxies.pointer },
                ];
                let dev = self.wl.send(
                    proxies.cursor_shape_manager,
                    wp_cursor_shape_manager_v1::REQ_GET_POINTER_OPCODE,
                    interface::<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>(),
                    &mut args,
                );
                if !dev.is_null() {
                    proxies.cursor_shape_device = dev;
                }
            }
        }
    }

    /// # Safety
    /// On the event thread.
    unsafe fn apply_cursor(&self) {
        let (entered, serial, hidden) = {
            let st = self.state();
            (st.pointer_entered, st.pointer_enter_serial, st.cursor_off())
        };
        if !entered {
            return;
        }
        let (pointer, cursor_shape_device) = {
            let p = self.proxies();
            (p.pointer, p.cursor_shape_device)
        };
        if pointer.is_null() {
            return;
        }
        // SAFETY: `pointer` (and optional `cursor_shape_device`) are live proxies
        // called on the event thread.
        unsafe {
            if hidden {
                let mut args = [
                    WlArgument { u: serial },
                    WlArgument { o: ptr::null() },
                    WlArgument { i: 0 },
                    WlArgument { i: 0 },
                ];
                self.wl.send(
                    pointer,
                    wl_pointer::REQ_SET_CURSOR_OPCODE,
                    ptr::null(),
                    &mut args,
                );
            } else if !cursor_shape_device.is_null() {
                let mut args = [
                    WlArgument { u: serial },
                    WlArgument {
                        u: wp_cursor_shape_device_v1::Shape::Default as u32,
                    },
                ];
                self.wl.send(
                    cursor_shape_device,
                    wp_cursor_shape_device_v1::REQ_SET_SHAPE_OPCODE,
                    ptr::null(),
                    &mut args,
                );
            }
        }
    }

    /// Locks the pointer or lets it go, and sets the cursor to match.
    ///
    /// # Safety
    /// On the event thread.
    unsafe fn apply_pointer_lock(&self, locked: bool) {
        let self_ptr = ptr::from_ref(self).cast::<c_void>();
        // SAFETY: proxies are mutated only on the event thread.
        unsafe {
            let mut proxies = self.proxies();
            if locked {
                if proxies.locked_pointer.is_null()
                    && !proxies.pointer_constraints.is_null()
                    && !proxies.surface.is_null()
                    && !proxies.pointer.is_null()
                {
                    let mut args = [
                        WlArgument { o: ptr::null() },
                        WlArgument { o: proxies.surface },
                        WlArgument { o: proxies.pointer },
                        WlArgument { o: ptr::null() },
                        WlArgument {
                            u: zwp_pointer_constraints_v1::Lifetime::Persistent as u32,
                        },
                    ];
                    let lp = self.wl.send(
                        proxies.pointer_constraints,
                        zwp_pointer_constraints_v1::REQ_LOCK_POINTER_OPCODE,
                        interface::<zwp_locked_pointer_v1::ZwpLockedPointerV1>(),
                        &mut args,
                    );
                    if !lp.is_null() {
                        (self.wl.proxy_add_dispatcher)(
                            lp,
                            dispatch_locked_pointer,
                            self_ptr,
                            self_ptr.cast_mut(),
                        );
                        proxies.locked_pointer = lp;
                    }
                }
            } else if !proxies.locked_pointer.is_null() {
                let lp = std::mem::replace(&mut proxies.locked_pointer, ptr::null_mut());
                self.destroy_proxy(
                    lp,
                    Some((zwp_locked_pointer_v1::REQ_DESTROY_OPCODE as u32, 1)),
                );
            }
            drop(proxies);
            self.apply_cursor();
        }
    }

    /// Tells the compositor what `WindowState` now shows the client area at.
    ///
    /// # Safety
    /// On the event thread (or in `open`).
    unsafe fn commit_size(&self) {
        let destination = self.state().take_destination_change();
        if let Some(destination) = destination {
            // SAFETY: the caller's.
            unsafe { self.set_destination(destination) };
        }
    }

    /// Sets the surface's `wp_viewport` destination, or unsets it (-1, -1): the compositor scales
    /// the client-size buffer to it from the next commit (the next present).
    ///
    /// # Safety
    /// On the event thread (or in `open`).
    unsafe fn set_destination(&self, destination: Option<(u32, u32)>) {
        let viewport = self.proxies().viewport;
        if viewport.is_null() {
            return;
        }
        let (w, h) = destination.map_or((-1, -1), |(w, h)| (w as i32, h as i32));
        // SAFETY: `viewport` is a live `wp_viewport`.
        unsafe {
            let mut args = [WlArgument { i: w }, WlArgument { i: h }];
            self.wl.send(
                viewport,
                wp_viewport::REQ_SET_DESTINATION_OPCODE,
                ptr::null(),
                &mut args,
            );
        }
    }

    /// A full-screen window goes on the output the compositor chooses: the one it is on.
    ///
    /// # Safety
    /// On the event thread (or in `open`).
    unsafe fn apply_mode(&self, mode: Mode) {
        let toplevel = self.proxies().xdg_toplevel;
        // SAFETY: `toplevel` is a live `xdg_toplevel`.
        unsafe {
            match mode {
                Mode::Fullscreen => {
                    let mut args = [WlArgument { o: ptr::null() }];
                    self.wl.send(
                        toplevel,
                        xdg_toplevel::REQ_SET_FULLSCREEN_OPCODE,
                        ptr::null(),
                        &mut args,
                    )
                }
                Mode::Windowed => self.wl.send(
                    toplevel,
                    xdg_toplevel::REQ_UNSET_FULLSCREEN_OPCODE,
                    ptr::null(),
                    &mut [],
                ),
            };
        }
    }

    /// # Safety
    /// On the event thread.
    unsafe fn apply_idle_inhibit(&self, active: bool) {
        let mut proxies = self.proxies();
        if !active {
            let inhibitor = std::mem::replace(&mut proxies.idle_inhibitor, ptr::null_mut());
            if !inhibitor.is_null() {
                // SAFETY: the inhibitor was created here and lives on this thread.
                unsafe {
                    self.destroy_proxy(
                        inhibitor,
                        Some((zwp_idle_inhibitor_v1::REQ_DESTROY_OPCODE as u32, 1)),
                    )
                };
            }
            return;
        }
        if !proxies.idle_inhibitor.is_null()
            || proxies.idle_inhibit_manager.is_null()
            || proxies.surface.is_null()
        {
            return;
        }
        // SAFETY: the manager and the title's surface are live proxies here.
        unsafe {
            let mut args = [
                WlArgument { o: ptr::null() },
                WlArgument { o: proxies.surface },
            ];
            let inhibitor = self.wl.send(
                proxies.idle_inhibit_manager,
                zwp_idle_inhibit_manager_v1::REQ_CREATE_INHIBITOR_OPCODE,
                interface::<zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1>(),
                &mut args,
            );
            if !inhibitor.is_null() {
                proxies.idle_inhibitor = inhibitor;
            }
        }
    }

    /// # Safety
    /// On the event thread (or in `open`).
    unsafe fn commit_surface(&self) {
        let surface = self.proxies().surface;
        if surface.is_null() {
            return;
        }
        // SAFETY: `surface` is a live `wl_surface`.
        unsafe {
            self.wl
                .send(surface, wl_surface::REQ_COMMIT_OPCODE, ptr::null(), &mut []);
        }
    }

    /// On the event thread.
    fn apply(&self, op: PendingOp) {
        // SAFETY: this is the event thread, and `open` made the window.
        unsafe {
            match op {
                PendingOp::ShowCursor(shown) => {
                    self.state().cursor_hidden = !shown;
                    self.apply_cursor();
                }
                PendingOp::LockPointer(locked) => {
                    self.state().pointer_locked = locked;
                    self.apply_pointer_lock(locked);
                }
                PendingOp::SetMode(mode) => self.apply_mode(mode),
                PendingOp::SetSize(size) => {
                    self.state().on_set_size(size);
                    self.commit_size();
                }
                PendingOp::Minimize => {
                    let toplevel = self.proxies().xdg_toplevel;
                    self.wl.send(
                        toplevel,
                        xdg_toplevel::REQ_SET_MINIMIZED_OPCODE,
                        ptr::null(),
                        &mut [],
                    );
                }
                PendingOp::Stop => self.state().stopped = true,
            }
        }
    }
}

/// # Safety
/// `user_data` is what a dispatcher of ours was registered with.
unsafe fn inner_from_data<'a>(user_data: *const c_void) -> &'a Inner {
    // SAFETY: `dispatcher_data` is always `&Inner` pinned inside `Display`.
    unsafe { &*user_data.cast::<Inner>() }
}

unsafe extern "C" fn dispatch_registry(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != wl_registry::EVT_GLOBAL_OPCODE as u32 {
        return 0;
    }
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    let (name, iface_ptr, version) = unsafe { ((*args).u, (*args.add(1)).s, (*args.add(2)).u) };
    if iface_ptr.is_null() {
        return 0;
    }
    // SAFETY: not null, and NUL-terminated by libwayland-client.
    let iface = unsafe { CStr::from_ptr(iface_ptr) }.to_bytes();
    let wl = inner.wl;

    // SAFETY: `target` is the live registry, `name` a global it just announced.
    let bind = |interface, version| unsafe { wl.bind(target, name, interface, version) };
    let mut proxies = inner.proxies();
    // SAFETY: each proxy bound is live and takes the dispatcher of its own interface.
    unsafe {
        match iface {
            b"wl_compositor" if proxies.compositor.is_null() => {
                proxies.compositor =
                    bind(interface::<wl_compositor::WlCompositor>(), version.min(4));
            }
            b"xdg_wm_base" if proxies.xdg_wm_base.is_null() => {
                let p = bind(interface::<xdg_wm_base::XdgWmBase>(), version.min(6));
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(
                        p,
                        dispatch_xdg_wm_base,
                        user_data,
                        user_data.cast_mut(),
                    );
                    proxies.xdg_wm_base = p;
                }
            }
            b"zxdg_decoration_manager_v1" if proxies.decoration_manager.is_null() => {
                proxies.decoration_manager = bind(
                    interface::<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>(),
                    version.min(1),
                );
            }
            b"zwp_relative_pointer_manager_v1" if proxies.relative_pointer_manager.is_null() => {
                proxies.relative_pointer_manager = bind(
                    interface::<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>(),
                    version.min(1),
                );
                inner.attach_pointer_extensions(&mut proxies);
            }
            b"zwp_pointer_constraints_v1" if proxies.pointer_constraints.is_null() => {
                proxies.pointer_constraints = bind(
                    interface::<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>(),
                    version.min(1),
                );
            }
            b"wp_cursor_shape_manager_v1" if proxies.cursor_shape_manager.is_null() => {
                proxies.cursor_shape_manager = bind(
                    interface::<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>(),
                    version.min(1),
                );
                inner.attach_pointer_extensions(&mut proxies);
            }
            b"zwp_idle_inhibit_manager_v1" if proxies.idle_inhibit_manager.is_null() => {
                proxies.idle_inhibit_manager = bind(
                    interface::<zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1>(),
                    version.min(1),
                );
            }
            b"wp_viewporter" if proxies.viewporter.is_null() => {
                proxies.viewporter =
                    bind(interface::<wp_viewporter::WpViewporter>(), version.min(1));
            }
            b"wp_fractional_scale_manager_v1" if proxies.fractional_scale_manager.is_null() => {
                proxies.fractional_scale_manager = bind(
                    interface::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>(),
                    version.min(1),
                );
            }
            b"wp_content_type_manager_v1" if proxies.content_type_manager.is_null() => {
                proxies.content_type_manager = bind(
                    interface::<wp_content_type_manager_v1::WpContentTypeManagerV1>(),
                    version.min(1),
                );
            }
            b"wl_seat" if proxies.seat.is_null() => {
                let p = bind(interface::<wl_seat::WlSeat>(), version.min(5));
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(p, dispatch_seat, user_data, user_data.cast_mut());
                    proxies.seat = p;
                }
            }
            b"wl_output" => {
                let known = (*wl.wl_output_interface).version.max(1) as u32;
                let p = bind(wl.wl_output_interface, version.min(4).min(known));
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(p, dispatch_output, user_data, user_data.cast_mut());
                    proxies.outputs.push(p);
                }
            }
            _ => {}
        }
    }
    0
}

unsafe extern "C" fn dispatch_output(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    let id = target as usize;
    let mut state = inner.state();
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    unsafe {
        match opcode as u16 {
            wl_output::EVT_GEOMETRY_OPCODE => state.output_mut(id).transform = (*args.add(7)).i,
            wl_output::EVT_MODE_OPCODE => {
                let size = ((*args.add(1)).i, (*args.add(2)).i);
                state.on_output_mode(id, (*args).u, size, (*args.add(3)).i);
            }
            wl_output::EVT_SCALE_OPCODE => state.output_mut(id).scale = (*args).i,
            _ => {}
        }
    }
    0
}

unsafe extern "C" fn dispatch_fractional_scale(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != wp_fractional_scale_v1::EVT_PREFERRED_SCALE_OPCODE as u32 {
        return 0;
    }
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: preferred_scale(scale: u).
    let scale = unsafe { (*args).u };
    inner.state().on_preferred_scale(scale);
    // SAFETY: on the event thread.
    unsafe { inner.commit_size() };
    0
}

unsafe extern "C" fn dispatch_surface(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    let output = unsafe { (*args).o } as usize;
    if output == 0 {
        return 0;
    }
    match opcode as u16 {
        wl_surface::EVT_ENTER_OPCODE => inner.state().on_surface_enter(output),
        wl_surface::EVT_LEAVE_OPCODE => inner.state().on_surface_leave(output),
        _ => {}
    }
    // SAFETY: on the event thread.
    unsafe { inner.commit_size() };
    0
}

unsafe extern "C" fn dispatch_xdg_wm_base(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != xdg_wm_base::EVT_PING_OPCODE as u32 {
        return 0;
    }
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    let serial = unsafe { (*args).u };
    // SAFETY: respond immediately with `pong(serial)` on the live xdg_wm_base.
    unsafe {
        let mut pong_args = [WlArgument { u: serial }];
        inner.wl.send(
            target,
            xdg_wm_base::REQ_PONG_OPCODE,
            ptr::null(),
            &mut pong_args,
        );
    }
    0
}

unsafe extern "C" fn dispatch_xdg_surface(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != xdg_surface::EVT_CONFIGURE_OPCODE as u32 {
        return 0;
    }
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    let serial = unsafe { (*args).u };
    // SAFETY: `target` is the live `xdg_surface`.
    unsafe {
        let mut ack_args = [WlArgument { u: serial }];
        inner.wl.send(
            target,
            xdg_surface::REQ_ACK_CONFIGURE_OPCODE,
            ptr::null(),
            &mut ack_args,
        );
    }
    inner.state().on_surface_configure();
    // SAFETY: on the event thread, or in `open`.
    unsafe { inner.commit_size() };
    0
}

unsafe extern "C" fn dispatch_xdg_toplevel(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    match opcode as u16 {
        xdg_toplevel::EVT_CONFIGURE_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (w, h) = unsafe { ((*args).i, (*args.add(1)).i) };
            // SAFETY: the third argument is an array of u32 states, live during the event.
            let states = unsafe {
                match (*args.add(2)).a.as_ref() {
                    Some(array) if !array.data.is_null() => std::slice::from_raw_parts(
                        array.data.cast::<u32>(),
                        array.size / size_of::<u32>(),
                    ),
                    _ => &[],
                }
            };
            use xdg_toplevel::State;
            let has = |state: State| states.contains(&state.into());
            inner.state().pending = Toplevel {
                size: (w, h),
                fullscreen: has(State::Fullscreen),
                maximized: [
                    State::Maximized,
                    State::TiledLeft,
                    State::TiledRight,
                    State::TiledTop,
                    State::TiledBottom,
                ]
                .into_iter()
                .any(has),
                hidden: has(State::Suspended),
            };
        }
        xdg_toplevel::EVT_CLOSE_OPCODE => {
            inner.state().events.push_back(Event::CloseRequested);
        }
        xdg_toplevel::EVT_CONFIGURE_BOUNDS_OPCODE => {
            // SAFETY: configure_bounds(width: i, height: i).
            let (w, h) = unsafe { ((*args).i, (*args.add(1)).i) };
            inner.state().bounds = (w.max(0) as u32, h.max(0) as u32);
        }
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_seat(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != wl_seat::EVT_CAPABILITIES_OPCODE as u32 {
        return 0;
    }
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    let caps = unsafe { (*args).u };
    let wl = inner.wl;
    let mut proxies = inner.proxies();

    // SAFETY: `target` is the live seat; the other proxies are live or null.
    unsafe {
        if caps & wl_seat::Capability::Keyboard.bits() != 0 {
            if proxies.keyboard.is_null() {
                let mut a = [WlArgument { o: ptr::null() }];
                let kb = wl.send(
                    target,
                    wl_seat::REQ_GET_KEYBOARD_OPCODE,
                    interface::<wl_keyboard::WlKeyboard>(),
                    &mut a,
                );
                if !kb.is_null() {
                    (wl.proxy_add_dispatcher)(
                        kb,
                        dispatch_keyboard,
                        user_data,
                        user_data.cast_mut(),
                    );
                    proxies.keyboard = kb;
                }
            }
        } else if !proxies.keyboard.is_null() {
            let kb = std::mem::replace(&mut proxies.keyboard, ptr::null_mut());
            inner.destroy_proxy(
                kb,
                Some((
                    wl_keyboard::REQ_RELEASE_OPCODE as u32,
                    wl_keyboard::REQ_RELEASE_SINCE,
                )),
            );
            inner.state().on_keyboard_focus(false);
        }

        if caps & wl_seat::Capability::Pointer.bits() != 0 {
            if proxies.pointer.is_null() {
                let mut a = [WlArgument { o: ptr::null() }];
                let ptr_proxy = wl.send(
                    target,
                    wl_seat::REQ_GET_POINTER_OPCODE,
                    interface::<wl_pointer::WlPointer>(),
                    &mut a,
                );
                if !ptr_proxy.is_null() {
                    (wl.proxy_add_dispatcher)(
                        ptr_proxy,
                        dispatch_pointer,
                        user_data,
                        user_data.cast_mut(),
                    );
                    proxies.pointer = ptr_proxy;
                    inner.attach_pointer_extensions(&mut proxies);
                }
            }
        } else if !proxies.pointer.is_null() {
            let lp = std::mem::replace(&mut proxies.locked_pointer, ptr::null_mut());
            inner.destroy_proxy(
                lp,
                Some((zwp_locked_pointer_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            let csd = std::mem::replace(&mut proxies.cursor_shape_device, ptr::null_mut());
            inner.destroy_proxy(
                csd,
                Some((wp_cursor_shape_device_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            let rp = std::mem::replace(&mut proxies.relative_pointer, ptr::null_mut());
            inner.destroy_proxy(
                rp,
                Some((zwp_relative_pointer_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            let ptr_proxy = std::mem::replace(&mut proxies.pointer, ptr::null_mut());
            inner.destroy_proxy(
                ptr_proxy,
                Some((
                    wl_pointer::REQ_RELEASE_OPCODE as u32,
                    wl_pointer::REQ_RELEASE_SINCE,
                )),
            );
            let mut st = inner.state();
            st.has_relative_pointer = false;
            st.frame_distance = 0.0;
            st.frame_discrete = None;
            st.scroll = 0.0;
            st.on_pointer_leave();
        }
    }
    0
}

unsafe extern "C" fn dispatch_keyboard(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    match opcode as u16 {
        // keymap(format: u, fd: h, size: u). Keep physical gameplay keys,
        // and retain the compositor's layout separately for typing.
        wl_keyboard::EVT_KEYMAP_OPCODE => {
            use std::os::fd::FromRawFd;
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let format = unsafe { (*args).u };
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let fd = unsafe { (*args.add(1)).h };
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let size = unsafe { (*args.add(2)).u };
            let layout = if fd < 0 {
                Err("no file descriptor".to_owned())
            } else {
                // SAFETY: wl_keyboard transfers ownership of this descriptor.
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                crate::keyboard_layout::Layout::from_file(&file, format, size)
            };
            if let Err(why) = &layout {
                tracing::warn!(
                    format,
                    size,
                    "the compositor's keyboard layout could not be read, typing as US QWERTY: {why}"
                );
            }
            inner.state().keyboard_layout = layout.ok();
        }
        wl_keyboard::EVT_ENTER_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let surface = unsafe { (*args.add(1)).o };
            let our_surface = inner.proxies().surface;
            if surface == our_surface.cast_const() && !our_surface.is_null() {
                inner.state().on_keyboard_focus(true);
                // SAFETY: runs on the event thread owning the proxies.
                unsafe { inner.apply_idle_inhibit(true) };
            }
        }
        wl_keyboard::EVT_LEAVE_OPCODE => {
            inner.state().on_keyboard_focus(false);
            // SAFETY: runs on the event thread owning the proxies.
            unsafe { inner.apply_idle_inhibit(false) };
        }
        wl_keyboard::EVT_KEY_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (key, state) = unsafe { ((*args.add(2)).u, (*args.add(3)).u) };
            inner.state().on_keyboard_key(key, state);
        }
        wl_keyboard::EVT_MODIFIERS_OPCODE => {
            let mut state = inner.state();
            if let Some(layout) = &mut state.keyboard_layout {
                // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
                let (depressed, latched, locked, group) = unsafe {
                    (
                        (*args.add(1)).u,
                        (*args.add(2)).u,
                        (*args.add(3)).u,
                        (*args.add(4)).u,
                    )
                };
                layout.modifiers(depressed, latched, locked, group);
            }
        }
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_pointer(
    user_data: *const c_void,
    target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    match opcode as u16 {
        wl_pointer::EVT_ENTER_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (serial, surface, sx, sy) = unsafe {
                (
                    (*args).u,
                    (*args.add(1)).o,
                    (*args.add(2)).f,
                    (*args.add(3)).f,
                )
            };
            let our_surface = inner.proxies().surface;
            if surface == our_surface.cast_const() && !our_surface.is_null() {
                inner.state().on_pointer_enter(serial, sx, sy);
                // SAFETY: on the event thread.
                unsafe { inner.apply_cursor() };
            }
        }
        wl_pointer::EVT_LEAVE_OPCODE => {
            inner.state().on_pointer_leave();
        }
        wl_pointer::EVT_MOTION_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (sx, sy) = unsafe { ((*args.add(1)).f, (*args.add(2)).f) };
            inner.state().on_pointer_motion(sx, sy);
        }
        wl_pointer::EVT_BUTTON_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (button, state) = unsafe { ((*args.add(2)).u, (*args.add(3)).u) };
            inner.state().on_pointer_button(button, state);
        }
        wl_pointer::EVT_AXIS_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (axis, value) = unsafe { ((*args.add(1)).u, (*args.add(2)).f) };
            // SAFETY: the dispatcher receives the live wl_pointer proxy.
            let framed = unsafe { (inner.wl.proxy_get_version)(target) } >= 5;
            inner.state().on_pointer_axis(axis, value, framed);
        }
        wl_pointer::EVT_FRAME_OPCODE => {
            inner.state().on_pointer_frame();
        }
        wl_pointer::EVT_AXIS_DISCRETE_OPCODE => {
            // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
            let (axis, discrete) = unsafe { ((*args).u, (*args.add(1)).i) };
            inner.state().on_pointer_axis_discrete(axis, discrete);
        }
        _ => {}
    }
    0
}

unsafe extern "C" fn dispatch_relative_pointer(
    user_data: *const c_void,
    _target: *mut c_void,
    opcode: u32,
    _msg: *const WlMessage,
    args: *mut WlArgument,
) -> c_int {
    if opcode != zwp_relative_pointer_v1::EVT_RELATIVE_MOTION_OPCODE as u32 {
        return 0;
    }
    // SAFETY: registered with our `Inner`.
    let inner = unsafe { inner_from_data(user_data) };
    // SAFETY: libwayland-client passes the event's arguments as the protocol types them.
    let (dx_unaccel, dy_unaccel) = unsafe { ((*args.add(4)).f, (*args.add(5)).f) };
    inner
        .state()
        .on_moved(fixed_to_f64(dx_unaccel), fixed_to_f64(dy_unaccel));
    0
}

unsafe extern "C" fn dispatch_locked_pointer(
    _user_data: *const c_void,
    _target: *mut c_void,
    _opcode: u32,
    _msg: *const WlMessage,
    _args: *mut WlArgument,
) -> c_int {
    // `locked` (0) and `unlocked` (1) notifications; persistent locks reactivate
    // automatically when focus returns.
    0
}

pub struct Display {
    wl: &'static Wayland,
    display: *mut WlDisplay,
    display_wrapper: *mut c_void,
    queue: *mut WlEventQueue,
    inner: Box<Inner>,
}

// SAFETY: `Display` synchronizes shared state through `Mutex`/`Atomic*`, and
// Wayland proxy operations after `wait_event` starts are funneled onto the
// event thread via `pending_ops` + `wake_fd`.
unsafe impl Send for Display {}
// SAFETY: as above.
unsafe impl Sync for Display {}

impl Display {
    pub fn open(desc: &Desc) -> Result<Self, String> {
        let windowed = (desc.width.max(1), desc.height.max(1));
        let wl = wayland()?;
        // SAFETY: `NULL` uses `$WAYLAND_SOCKET` / `$WAYLAND_DISPLAY`.
        let display = unsafe { (wl.display_connect)(ptr::null()) };
        if display.is_null() {
            return Err(format!(
                "cannot connect to the Wayland compositor ({:?})",
                std::env::var_os("WAYLAND_DISPLAY")
            ));
        }

        // SAFETY: made above and used by nothing else yet.
        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            // SAFETY: made above and used by nothing else yet.
            unsafe { (wl.display_disconnect)(display) };
            return Err("failed to create Wayland wake eventfd".into());
        }

        // SAFETY: the live connection.
        let queue = unsafe { (wl.display_create_queue)(display) };
        if queue.is_null() {
            // SAFETY: made above and used by nothing else yet.
            unsafe {
                libc::close(wake_fd);
                (wl.display_disconnect)(display);
            }
            return Err("wl_display_create_queue failed".into());
        }

        // SAFETY: the live connection.
        let display_wrapper = unsafe { (wl.proxy_create_wrapper)(display) };
        if display_wrapper.is_null() {
            // SAFETY: made above and used by nothing else yet.
            unsafe {
                (wl.event_queue_destroy)(queue);
                libc::close(wake_fd);
                (wl.display_disconnect)(display);
            }
            return Err("wl_proxy_create_wrapper failed".into());
        }
        // SAFETY: the live connection.
        unsafe { (wl.proxy_set_queue)(display_wrapper, queue) };

        let d = Self {
            wl,
            display,
            display_wrapper,
            queue,
            inner: Box::new(Inner {
                wl,
                proxies: Mutex::new(Proxies::new()),
                state: Mutex::new(WindowState::new(windowed)),
                pending_ops: Mutex::new(Vec::new()),
                wake_fd,
            }),
        };

        let inner_ptr = ptr::from_ref(&*d.inner).cast::<c_void>();
        // SAFETY: `display_wrapper` is live and attached to `queue`; `inner` is
        // heap-pinned and outlives all proxies (see `Drop`).
        unsafe {
            let mut args = [WlArgument { o: ptr::null() }];
            let registry = wl.send(
                d.display_wrapper,
                wl_display::REQ_GET_REGISTRY_OPCODE,
                interface::<wl_registry::WlRegistry>(),
                &mut args,
            );
            if registry.is_null() {
                return Err("wl_display_get_registry failed".into());
            }
            (wl.proxy_add_dispatcher)(registry, dispatch_registry, inner_ptr, inner_ptr.cast_mut());
            d.inner.proxies().registry = registry;

            if (wl.display_roundtrip_queue)(d.display, d.queue) < 0 {
                return Err("Wayland initial roundtrip failed".into());
            }
            if (wl.display_roundtrip_queue)(d.display, d.queue) < 0 {
                return Err("Wayland globals roundtrip failed".into());
            }
        }

        let (has_compositor, has_xdg) = {
            let p = d.inner.proxies();
            (!p.compositor.is_null(), !p.xdg_wm_base.is_null())
        };
        if !has_compositor {
            return Err("Wayland compositor did not advertise wl_compositor".into());
        }
        if !has_xdg {
            return Err("Wayland compositor did not advertise xdg_wm_base".into());
        }
        d.create_window(desc)?;
        d.map()?;
        Ok(d)
    }

    pub fn native(&self) -> NativeWindow {
        NativeWindow::Wayland {
            display: self.display,
            surface: self.inner.proxies().surface,
        }
    }

    pub fn client_size(&self) -> (u32, u32) {
        self.inner.state().client
    }

    pub fn monitor(&self) -> Option<Monitor> {
        let state = self.inner.state();
        let output = state.screen_output()?;
        let (width, height) = output.pixels()?;
        Some(Monitor {
            width,
            height,
            refresh_mhz: output.refresh_mhz,
        })
    }

    fn create_window(&self, desc: &Desc) -> Result<(), String> {
        let wl = self.wl;
        let inner_ptr = ptr::from_ref(&*self.inner).cast::<c_void>();
        let mut proxies = self.inner.proxies();

        // SAFETY: `compositor` and `xdg_wm_base` are verified non-null in `open()`.
        unsafe {
            let mut a = [WlArgument { o: ptr::null() }];
            let surface = wl.send(
                proxies.compositor,
                wl_compositor::REQ_CREATE_SURFACE_OPCODE,
                interface::<wl_surface::WlSurface>(),
                &mut a,
            );
            if surface.is_null() {
                return Err("wl_compositor_create_surface failed".into());
            }
            (wl.proxy_add_dispatcher)(surface, dispatch_surface, inner_ptr, inner_ptr.cast_mut());

            let mut xdg_args = [WlArgument { o: ptr::null() }, WlArgument { o: surface }];
            let xdg_surface = wl.send(
                proxies.xdg_wm_base,
                xdg_wm_base::REQ_GET_XDG_SURFACE_OPCODE,
                interface::<xdg_surface::XdgSurface>(),
                &mut xdg_args,
            );
            if xdg_surface.is_null() {
                self.inner
                    .destroy_proxy(surface, Some((wl_surface::REQ_DESTROY_OPCODE as u32, 1)));
                return Err("xdg_wm_base_get_xdg_surface failed".into());
            }
            (wl.proxy_add_dispatcher)(
                xdg_surface,
                dispatch_xdg_surface,
                inner_ptr,
                inner_ptr.cast_mut(),
            );

            let mut tl_args = [WlArgument { o: ptr::null() }];
            let xdg_toplevel = wl.send(
                xdg_surface,
                xdg_surface::REQ_GET_TOPLEVEL_OPCODE,
                interface::<xdg_toplevel::XdgToplevel>(),
                &mut tl_args,
            );
            if xdg_toplevel.is_null() {
                self.inner.destroy_proxy(
                    xdg_surface,
                    Some((xdg_surface::REQ_DESTROY_OPCODE as u32, 1)),
                );
                self.inner
                    .destroy_proxy(surface, Some((wl_surface::REQ_DESTROY_OPCODE as u32, 1)));
                return Err("xdg_surface_get_toplevel failed".into());
            }
            (wl.proxy_add_dispatcher)(
                xdg_toplevel,
                dispatch_xdg_toplevel,
                inner_ptr,
                inner_ptr.cast_mut(),
            );

            let title = CString::new(desc.name).unwrap_or_default();
            let mut title_args = [WlArgument { s: title.as_ptr() }];
            wl.send(
                xdg_toplevel,
                xdg_toplevel::REQ_SET_TITLE_OPCODE,
                ptr::null(),
                &mut title_args,
            );

            let app_id = CString::new(desc.app_id).unwrap_or_default();
            let mut app_id_args = [WlArgument { s: app_id.as_ptr() }];
            wl.send(
                xdg_toplevel,
                xdg_toplevel::REQ_SET_APP_ID_OPCODE,
                ptr::null(),
                &mut app_id_args,
            );

            if !proxies.decoration_manager.is_null() {
                let mut dec_args = [
                    WlArgument { o: ptr::null() },
                    WlArgument { o: xdg_toplevel },
                ];
                let dec = wl.send(
                    proxies.decoration_manager,
                    zxdg_decoration_manager_v1::REQ_GET_TOPLEVEL_DECORATION_OPCODE,
                    interface::<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>(),
                    &mut dec_args,
                );
                if !dec.is_null() {
                    let mut mode_args = [WlArgument {
                        u: zxdg_toplevel_decoration_v1::Mode::ServerSide as u32,
                    }];
                    wl.send(
                        dec,
                        zxdg_toplevel_decoration_v1::REQ_SET_MODE_OPCODE,
                        ptr::null(),
                        &mut mode_args,
                    );
                    proxies.decoration = dec;
                }
            }

            if !proxies.viewporter.is_null() {
                let mut vp_args = [WlArgument { o: ptr::null() }, WlArgument { o: surface }];
                proxies.viewport = wl.send(
                    proxies.viewporter,
                    wp_viewporter::REQ_GET_VIEWPORT_OPCODE,
                    interface::<wp_viewport::WpViewport>(),
                    &mut vp_args,
                );
            }
            if !proxies.viewport.is_null() && !proxies.fractional_scale_manager.is_null() {
                let mut fs_args = [WlArgument { o: ptr::null() }, WlArgument { o: surface }];
                let p = wl.send(
                    proxies.fractional_scale_manager,
                    wp_fractional_scale_manager_v1::REQ_GET_FRACTIONAL_SCALE_OPCODE,
                    interface::<wp_fractional_scale_v1::WpFractionalScaleV1>(),
                    &mut fs_args,
                );
                if !p.is_null() {
                    (wl.proxy_add_dispatcher)(
                        p,
                        dispatch_fractional_scale,
                        inner_ptr,
                        inner_ptr.cast_mut(),
                    );
                    proxies.fractional_scale = p;
                }
            }

            if !proxies.content_type_manager.is_null() {
                let mut ct_args = [WlArgument { o: ptr::null() }, WlArgument { o: surface }];
                let ct = wl.send(
                    proxies.content_type_manager,
                    wp_content_type_manager_v1::REQ_GET_SURFACE_CONTENT_TYPE_OPCODE,
                    interface::<wp_content_type_v1::WpContentTypeV1>(),
                    &mut ct_args,
                );
                if !ct.is_null() {
                    let mut type_args = [WlArgument {
                        u: wp_content_type_v1::Type::Game as u32,
                    }];
                    wl.send(
                        ct,
                        wp_content_type_v1::REQ_SET_CONTENT_TYPE_OPCODE,
                        ptr::null(),
                        &mut type_args,
                    );
                    proxies.content_type = ct;
                }
            }

            proxies.surface = surface;
            proxies.xdg_surface = xdg_surface;
            proxies.xdg_toplevel = xdg_toplevel;
            self.inner.state().has_viewport = !proxies.viewport.is_null();
            drop(proxies);

            let (min_w, min_h) = self.inner.state().to_logical(MIN_CLIENT);
            let mut min = [
                WlArgument { i: min_w as i32 },
                WlArgument { i: min_h as i32 },
            ];
            wl.send(
                xdg_toplevel,
                xdg_toplevel::REQ_SET_MIN_SIZE_OPCODE,
                ptr::null(),
                &mut min,
            );
            if desc.mode == Mode::Fullscreen {
                self.inner.apply_mode(Mode::Fullscreen);
            }
            Ok(())
        }
    }

    /// The first commit, which asks for the first configure, and the wait for it. Before the event
    /// thread starts.
    fn map(&self) -> Result<(), String> {
        // SAFETY: nothing else uses the proxies yet.
        unsafe { self.inner.commit_surface() };
        self.pump(Some(Instant::now() + Duration::from_secs(2)), || {
            self.inner.state().configured.then_some(())
        })
        .ok_or_else(|| "the Wayland compositor did not configure the window".into())
    }

    /// Hands `op` to the event thread, at its next wait if it has not started.
    fn submit(&self, op: PendingOp) {
        let mut pending = self.inner.pending();
        pending.push(op);
        if pending.len() == 1 {
            self.inner.wake();
        }
    }

    /// `None` until the compositor sent a keymap.
    pub fn key_text(&self, vk: u8, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
        let state = self.inner.state();
        state
            .keyboard_layout
            .as_ref()
            .map(|layout| layout.text(vk, shift, ctrl, alt))
    }

    pub fn show_cursor(&self, shown: bool) {
        self.submit(PendingOp::ShowCursor(shown));
    }

    pub fn lock_pointer(&self, locked: bool) {
        self.submit(PendingOp::LockPointer(locked));
    }

    pub fn set_mode(&self, mode: Mode) {
        self.submit(PendingOp::SetMode(mode));
    }

    pub fn set_size(&self, width: u32, height: u32) {
        self.submit(PendingOp::SetSize((width.max(1), height.max(1))));
    }

    pub fn minimize(&self) {
        self.submit(PendingOp::Minimize);
    }

    pub fn stop(&self) {
        self.submit(PendingOp::Stop);
    }

    /// The next event; `None` once stopped or without a connection.
    pub fn wait_event(&self) -> Option<Event> {
        self.pump(None, || {
            let ops = std::mem::take(&mut *self.inner.pending());
            for op in ops {
                self.inner.apply(op);
            }
            let mut state = self.inner.state();
            if state.stopped {
                return Some(None);
            }
            state.events.pop_front().map(Some)
        })
        .flatten()
    }

    fn pump<T>(
        &self,
        deadline: Option<Instant>,
        mut ready: impl FnMut() -> Option<T>,
    ) -> Option<T> {
        let wl = self.wl;
        // SAFETY: the live connection.
        let wl_fd = unsafe { (wl.display_get_fd)(self.display) };
        let wake_fd = self.inner.wake_fd;
        loop {
            if let Some(value) = ready() {
                return Some(value);
            }
            let timeout = match deadline {
                Some(end) => end
                    .checked_duration_since(Instant::now())?
                    .as_millis()
                    .min(i32::MAX as u128) as c_int,
                None => -1,
            };
            // SAFETY: canonical libwayland-client thread-safe read sequence on
            // our private `wl_event_queue`. Every `prepare_read_queue == 0` is
            // paired with either `read_events` or `cancel_read`.
            unsafe {
                if (wl.display_get_error)(self.display) != 0 {
                    return None;
                }
                if (wl.display_prepare_read_queue)(self.display, self.queue) != 0 {
                    if (wl.display_dispatch_queue_pending)(self.display, self.queue) < 0 {
                        return None;
                    }
                    continue;
                }
                let mut need_pollout = false;
                if (wl.display_flush)(self.display) < 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if err == libc::EAGAIN {
                        need_pollout = true;
                    } else {
                        (wl.display_cancel_read)(self.display);
                        return None;
                    }
                }

                let mut fds = [
                    libc::pollfd {
                        fd: wl_fd,
                        events: libc::POLLIN | if need_pollout { libc::POLLOUT } else { 0 },
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let rc = libc::poll(fds.as_mut_ptr(), 2, timeout);
                if rc == 0 {
                    (wl.display_cancel_read)(self.display);
                    return None;
                }
                if rc < 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    (wl.display_cancel_read)(self.display);
                    if err == libc::EINTR {
                        continue;
                    }
                    return None;
                }

                if fds[1].revents & libc::POLLIN != 0 {
                    let mut counter = 0u64;
                    let _ = libc::read(wake_fd, (&raw mut counter).cast(), size_of::<u64>());
                }

                if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                    if (wl.display_read_events)(self.display) < 0 {
                        return None;
                    }
                    if (wl.display_dispatch_queue_pending)(self.display, self.queue) < 0 {
                        return None;
                    }
                } else {
                    (wl.display_cancel_read)(self.display);
                }
            }
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // Destroy all proxies, wrapper, queue, and display BEFORE `self.inner`
        // drops so no dispatcher callback can fire after `Inner` is freed.
        let mut p = self.inner.proxies();
        // SAFETY: every proxy is ours, live or null, and nothing runs on the queue any more.
        unsafe {
            self.inner.destroy_proxy(
                p.idle_inhibitor,
                Some((zwp_idle_inhibitor_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.idle_inhibit_manager,
                Some((zwp_idle_inhibit_manager_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.locked_pointer,
                Some((zwp_locked_pointer_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.cursor_shape_device,
                Some((wp_cursor_shape_device_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.relative_pointer,
                Some((zwp_relative_pointer_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.keyboard,
                Some((
                    wl_keyboard::REQ_RELEASE_OPCODE as u32,
                    wl_keyboard::REQ_RELEASE_SINCE,
                )),
            );
            self.inner.destroy_proxy(
                p.pointer,
                Some((
                    wl_pointer::REQ_RELEASE_OPCODE as u32,
                    wl_pointer::REQ_RELEASE_SINCE,
                )),
            );
            self.inner.destroy_proxy(
                p.content_type,
                Some((wp_content_type_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.fractional_scale,
                Some((wp_fractional_scale_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.viewport,
                Some((wp_viewport::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.decoration,
                Some((zxdg_toplevel_decoration_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.xdg_toplevel,
                Some((xdg_toplevel::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.xdg_surface,
                Some((xdg_surface::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner
                .destroy_proxy(p.surface, Some((wl_surface::REQ_DESTROY_OPCODE as u32, 1)));
            for out in p.outputs.drain(..) {
                self.inner.destroy_proxy(
                    out,
                    Some((
                        wl_output::REQ_RELEASE_OPCODE as u32,
                        wl_output::REQ_RELEASE_SINCE,
                    )),
                );
            }
            self.inner.destroy_proxy(
                p.seat,
                Some((
                    wl_seat::REQ_RELEASE_OPCODE as u32,
                    wl_seat::REQ_RELEASE_SINCE,
                )),
            );
            self.inner.destroy_proxy(
                p.viewporter,
                Some((wp_viewporter::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.fractional_scale_manager,
                Some((wp_fractional_scale_manager_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.content_type_manager,
                Some((wp_content_type_manager_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.cursor_shape_manager,
                Some((wp_cursor_shape_manager_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.pointer_constraints,
                Some((zwp_pointer_constraints_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.relative_pointer_manager,
                Some((
                    zwp_relative_pointer_manager_v1::REQ_DESTROY_OPCODE as u32,
                    1,
                )),
            );
            self.inner.destroy_proxy(
                p.decoration_manager,
                Some((zxdg_decoration_manager_v1::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(
                p.xdg_wm_base,
                Some((xdg_wm_base::REQ_DESTROY_OPCODE as u32, 1)),
            );
            self.inner.destroy_proxy(p.compositor, None);
            self.inner.destroy_proxy(p.registry, None);
            drop(p);

            (self.wl.proxy_wrapper_destroy)(self.display_wrapper);
            (self.wl.event_queue_destroy)(self.queue);
            (self.wl.display_disconnect)(self.display);
            libc::close(self.inner.wake_fd);
        }
    }
}
