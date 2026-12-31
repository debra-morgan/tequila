//! The window on X11.
//!
//! libxcb is thread-safe: [`Display::wait_event`] blocks on one thread while others send requests,
//! and Mesa's WSI takes its Present events through its own special queue, never through
//! [`Display::wait_event`] (other drivers not checked).
//!
//! From PengVIn (868b0c8, GPL-3.0-or-later, crates/pengvin-win32/src/x11.rs); the changes are in
//! rust/pengvin/PORT-CHANGES.md. The port's own: sizes, places, the window's state, relative motion
//! (XInput 2) and the pointer lock come as events here; PengVIn asks the server or warps instead.

use std::collections::VecDeque;
use std::sync::Mutex;

use x11rb::{
    NONE,
    connection::Connection,
    protocol::{
        Event as XcbEvent, randr, screensaver, xinput, xkb,
        xproto::{self as x, AtomEnum, ConnectionExt, EventMask, PropMode},
    },
    wrapper::ConnectionExt as _,
    xcb_ffi::{XCBConnection, load_libxcb},
};

use crate::event::Motion;
use crate::window::{MIN_CLIENT, fit};
use crate::{Button, Desc, Event, Mode, Monitor, NativeWindow, keys, locked};

x11rb::atom_manager! { Atoms: AtomCookies {
    wm_protocols: b"WM_PROTOCOLS".as_slice(),
    wm_delete_window: b"WM_DELETE_WINDOW".as_slice(),
    wm_state: b"WM_STATE".as_slice(),
    net_wm_name: b"_NET_WM_NAME".as_slice(),
    net_wm_pid: b"_NET_WM_PID".as_slice(),
    net_wm_state: b"_NET_WM_STATE".as_slice(),
    net_wm_state_fullscreen: b"_NET_WM_STATE_FULLSCREEN".as_slice(),
    net_wm_state_hidden: b"_NET_WM_STATE_HIDDEN".as_slice(),
    net_wm_state_maximized_vert: b"_NET_WM_STATE_MAXIMIZED_VERT".as_slice(),
    net_wm_state_maximized_horz: b"_NET_WM_STATE_MAXIMIZED_HORZ".as_slice(),
    net_frame_extents: b"_NET_FRAME_EXTENTS".as_slice(),
    utf8_string: b"UTF8_STRING".as_slice(),
    net_workarea: b"_NET_WORKAREA".as_slice(),
    net_current_desktop: b"_NET_CURRENT_DESKTOP".as_slice(),
    net_supported: b"_NET_SUPPORTED".as_slice(),
    // Sent to the window by itself: look at the state again.
    wake: b"_YEET_WINDOW_WAKE".as_slice(),
}}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Area {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Area {
    fn contains(&self, (x, y): (i32, i32)) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    fn size(&self) -> (u32, u32) {
        (self.width.max(0) as u32, self.height.max(0) as u32)
    }

    /// What both cover; `self` if that is nothing.
    fn within(&self, other: Area) -> Area {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let width = (self.x + self.width).min(other.x + other.width) - x;
        let height = (self.y + self.height).min(other.y + other.height) - y;
        if width > 0 && height > 0 {
            Area {
                x,
                y,
                width,
                height,
            }
        } else {
            *self
        }
    }

    /// Where a window of this size is centred; its top left corner stays inside.
    fn centre(&self, (width, height): (u32, u32)) -> (i32, i32) {
        let at = |from: i32, room: i32, size: u32| from + (room - size as i32).max(0) / 2;
        (
            at(self.x, self.width, width),
            at(self.y, self.height, height),
        )
    }
}

/// The monitor at `at`, else the primary one, else the first.
fn choose_monitor(monitors: &[(Area, bool)], at: Option<(i32, i32)>) -> Option<Area> {
    at.and_then(|at| monitors.iter().find(|(m, _)| m.contains(at)))
        .or_else(|| monitors.iter().find(|(_, primary)| *primary))
        .or(monitors.first())
        .map(|(m, _)| *m)
}

/// `WM_NORMAL_HINTS`. The place counts as the user's: a window manager keeps to no other.
fn normal_hints((x, y): (i32, i32), min: (u32, u32)) -> [u32; 18] {
    const US_POSITION: u32 = 1 << 0;
    const P_MIN_SIZE: u32 = 1 << 4;
    let mut hints = [0u32; 18];
    hints[0] = US_POSITION | P_MIN_SIZE;
    (hints[1], hints[2]) = (x as u32, y as u32);
    (hints[5], hints[6]) = min;
    hints
}

/// How far the raw valuators 0 and 1 moved.
fn raw_motion(event: &xinput::RawMotionEvent) -> (f64, f64) {
    let mask = event.valuator_mask.first().copied().unwrap_or(0);
    let mut values = event
        .axisvalues_raw
        .iter()
        .map(|v| f64::from(v.integral) + f64::from(v.frac) / 4_294_967_296.0);
    let mut axis = |bit: u32| {
        if mask & bit != 0 {
            values.next().unwrap_or(0.0)
        } else {
            0.0
        }
    };
    (axis(1), axis(2))
}

struct State {
    size: (u32, u32),
    /// The client area asked for a normal window.
    windowed: (u32, u32),
    /// `windowed` is to be applied when the window is a normal one again.
    resize_due: bool,
    mode: Mode,
    maximized: bool,
    held: [bool; 256],
    focused: bool,
    locked: bool,
    cursor_shown: bool,
    motion: Motion,
    events: VecDeque<Event>,
    stopped: bool,
}

pub struct Display {
    xcb: XCBConnection,
    root: u32,
    atoms: Atoms,
    window: u32,
    blank_cursor: u32,
    /// A window manager that knows full screen; without one the window sees to itself.
    managed: bool,
    state: Mutex<State>,
}

// SAFETY: libxcb connections are thread-safe; everything else is plain data.
unsafe impl Send for Display {}
// SAFETY: as above.
unsafe impl Sync for Display {}

impl Display {
    pub fn open(desc: &Desc) -> Result<Self, String> {
        load_libxcb().map_err(|e| e.to_string())?;
        let (xcb, screen) = XCBConnection::connect(None).map_err(|_| {
            format!(
                "cannot connect to the X server ({:?})",
                std::env::var_os("DISPLAY")
            )
        })?;
        let root = xcb.setup().roots[screen].root;
        let atoms = Atoms::new(&xcb)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        let windowed = (desc.width.max(1), desc.height.max(1));
        let mut display = Self {
            xcb,
            root,
            atoms,
            window: 0,
            blank_cursor: 0,
            managed: false,
            state: Mutex::new(State {
                size: windowed,
                windowed,
                resize_due: false,
                mode: Mode::Windowed,
                maximized: false,
                held: [false; 256],
                focused: false,
                locked: false,
                cursor_shown: true,
                motion: Motion::default(),
                events: VecDeque::new(),
                stopped: false,
            }),
        };
        display.managed = display.wm_supports(display.atoms.net_wm_state_fullscreen);
        display.blank_cursor = display.make_blank_cursor().map_err(|e| e.to_string())?;
        display.create_window(screen, desc)?;
        Ok(display)
    }

    fn create_window(&mut self, screen: usize, desc: &Desc) -> Result<(), String> {
        let screen = &self.xcb.setup().roots[screen];
        let (visual, black) = (screen.root_visual, screen.black_pixel);
        let pointer = self
            .xcb
            .query_pointer(self.root)
            .ok()
            .and_then(|r| r.reply().ok())
            .map(|r| (r.root_x.into(), r.root_y.into()));
        let monitor = self.monitor_at(pointer);
        let room = self.room(monitor);
        let windowed = locked(&self.state).windowed;
        let fullscreen = desc.mode == Mode::Fullscreen;
        let area = if fullscreen && !self.managed {
            monitor
        } else {
            let (width, height) = fit(windowed, room.size());
            let (x, y) = room.centre((width, height));
            Area {
                x,
                y,
                width: width as i32,
                height: height as i32,
            }
        };

        let events = EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW
            | EventMask::FOCUS_CHANGE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::PROPERTY_CHANGE;
        let c = &self.xcb;
        let id = c.generate_id().map_err(|e| e.to_string())?;
        c.create_window(
            0,
            id,
            self.root,
            area.x as i16,
            area.y as i16,
            area.width as u16,
            area.height as u16,
            0,
            x::WindowClass::INPUT_OUTPUT,
            visual,
            &x::CreateWindowAux::new()
                .background_pixel(black)
                .event_mask(events),
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| format!("the X server refused the window ({e})"))?;

        let a = &self.atoms;
        let text = |property: u32, kind: u32, text: &[u8]| {
            let _ = c.change_property8(PropMode::REPLACE, id, property, kind, text);
        };
        text(
            AtomEnum::WM_NAME.into(),
            AtomEnum::STRING.into(),
            desc.name.as_bytes(),
        );
        text(a.net_wm_name, a.utf8_string, desc.name.as_bytes());
        let class = format!("{0}\0{0}\0", desc.app_id);
        text(
            AtomEnum::WM_CLASS.into(),
            AtomEnum::STRING.into(),
            class.as_bytes(),
        );
        let words = |property: u32, kind: AtomEnum, words: &[u32]| {
            let _ = c.change_property32(PropMode::REPLACE, id, property, kind, words);
        };
        words(a.net_wm_pid, AtomEnum::CARDINAL, &[std::process::id()]);
        words(a.wm_protocols, AtomEnum::ATOM, &[a.wm_delete_window]);
        let hints = normal_hints((area.x, area.y), MIN_CLIENT);
        words(
            AtomEnum::WM_NORMAL_HINTS.into(),
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        );
        if fullscreen && self.managed {
            words(a.net_wm_state, AtomEnum::ATOM, &[a.net_wm_state_fullscreen]);
        }
        self.window = id;
        self.select_raw_motion();
        self.report_repeats_as_presses();
        {
            let mut state = locked(&self.state);
            state.size = area.size();
            if fullscreen {
                state.mode = Mode::Fullscreen;
                state.events.push_back(Event::ModeChanged(Mode::Fullscreen));
            }
        }
        let c = &self.xcb;
        c.map_window(id).map_err(|e| e.to_string())?;
        c.flush().map_err(|e| e.to_string())
    }

    /// Raw motion comes to the root window, whatever the pointer is over.
    fn select_raw_motion(&self) {
        let selected = xinput::xi_query_version(&self.xcb, 2, 2)
            .ok()
            .and_then(|r| r.reply().ok())
            .and_then(|_| {
                let mask = xinput::EventMask {
                    deviceid: xinput::Device::ALL_MASTER.into(),
                    mask: vec![xinput::XIEventMask::RAW_MOTION],
                };
                xinput::xi_select_events(&self.xcb, self.root, &[mask])
                    .ok()?
                    .check()
                    .ok()
            });
        if selected.is_none() {
            tracing::warn!("no XInput 2.2 on this X server: the mouse gives no relative motion");
        }
    }

    /// A held key repeats as presses alone, not as pairs of a release and a press.
    fn report_repeats_as_presses(&self) {
        let flag = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let none = xkb::BoolCtrl::from(0u32);
        let set = xkb::use_extension(&self.xcb, 1, 0)
            .ok()
            .and_then(|r| r.reply().ok())
            .and_then(|_| {
                let device = xkb::ID::USE_CORE_KBD.into();
                xkb::per_client_flags(&self.xcb, device, flag, flag, none, none, none)
                    .ok()?
                    .reply()
                    .ok()
            })
            .is_some_and(|r| u32::from(r.value) & u32::from(flag) != 0);
        if !set {
            tracing::warn!("this X server repeats held keys as releases: they look let go");
        }
    }

    fn property(&self, window: u32, property: u32, kind: AtomEnum) -> Vec<u32> {
        self.xcb
            .get_property(false, window, property, kind, 0, 4096)
            .ok()
            .and_then(|r| r.reply().ok())
            .and_then(|r| r.value32().map(Iterator::collect))
            .unwrap_or_default()
    }

    fn wm_supports(&self, atom: u32) -> bool {
        self.property(self.root, self.atoms.net_supported, AtomEnum::ATOM)
            .contains(&atom)
    }

    fn send(&self, to: u32, window: u32, mask: EventMask, kind: u32, data: [u32; 5]) {
        let event = x::ClientMessageEvent::new(32, window, kind, data);
        let _ = self.xcb.send_event(false, to, mask, event);
        let _ = self.xcb.flush();
    }

    fn wake(&self) {
        self.send(
            self.window,
            self.window,
            EventMask::NO_EVENT,
            self.atoms.wake,
            [0; 5],
        );
    }

    pub fn stop(&self) {
        locked(&self.state).stopped = true;
        self.wake();
    }

    pub fn native(&self) -> NativeWindow {
        NativeWindow::X11 {
            connection: self.xcb.get_raw_xcb_connection(),
            window: self.window,
        }
    }

    pub fn client_size(&self) -> (u32, u32) {
        locked(&self.state).size
    }

    // ---- monitors

    fn monitors(&self) -> Option<Vec<(Area, bool)>> {
        let v = randr::query_version(&self.xcb, 1, 5).ok()?.reply().ok()?;
        if (v.major_version, v.minor_version) < (1, 5) {
            return None;
        }
        let monitors = randr::get_monitors(&self.xcb, self.root, true)
            .ok()?
            .reply()
            .ok()?
            .monitors;
        let area = |m: &randr::MonitorInfo| Area {
            x: m.x.into(),
            y: m.y.into(),
            width: m.width.into(),
            height: m.height.into(),
        };
        Some(monitors.iter().map(|m| (area(m), m.primary)).collect())
    }

    /// The monitor at a place of the root window; the whole screen if the server lists none.
    fn monitor_at(&self, at: Option<(i32, i32)>) -> Area {
        choose_monitor(&self.monitors().unwrap_or_default(), at).unwrap_or_else(|| {
            let root = self
                .xcb
                .get_geometry(self.root)
                .ok()
                .and_then(|r| r.reply().ok());
            let (width, height) = root.map_or((1920, 1080), |g| (g.width, g.height));
            Area {
                x: 0,
                y: 0,
                width: width.into(),
                height: height.into(),
            }
        })
    }

    fn window_monitor(&self) -> Area {
        let (width, height) = self.client_size();
        let (x, y) = ((width / 2) as i16, (height / 2) as i16);
        let centre = self
            .xcb
            .translate_coordinates(self.window, self.root, x, y)
            .ok()
            .and_then(|r| r.reply().ok())
            .map(|r| (r.dst_x.into(), r.dst_y.into()));
        self.monitor_at(centre)
    }

    /// The part of a monitor that panels leave free.
    fn room(&self, monitor: Area) -> Area {
        let desktop = self.property(
            self.root,
            self.atoms.net_current_desktop,
            AtomEnum::CARDINAL,
        );
        let areas = self.property(self.root, self.atoms.net_workarea, AtomEnum::CARDINAL);
        let at = desktop.first().map_or(0, |d| *d as usize).saturating_mul(4);
        match areas.get(at..).and_then(|a| a.get(..4)) {
            Some(&[x, y, width, height]) => monitor.within(Area {
                x: x as i32,
                y: y as i32,
                width: width as i32,
                height: height as i32,
            }),
            _ => monitor,
        }
    }

    pub fn monitor(&self) -> Option<Monitor> {
        let area = self.window_monitor();
        let (width, height) = area.size();
        Some(Monitor {
            width,
            height,
            refresh_mhz: self.refresh_mhz(area).unwrap_or(0),
        })
    }

    fn refresh_mhz(&self, monitor: Area) -> Option<u32> {
        let resources = randr::get_screen_resources_current(&self.xcb, self.root)
            .ok()?
            .reply()
            .ok()?;
        let mode = resources.crtcs.iter().find_map(|&crtc| {
            let info = randr::get_crtc_info(&self.xcb, crtc, resources.config_timestamp)
                .ok()?
                .reply()
                .ok()?;
            let area = Area {
                x: info.x.into(),
                y: info.y.into(),
                width: info.width.into(),
                height: info.height.into(),
            };
            (area == monitor).then_some(info.mode)
        })?;
        let mode = resources.modes.iter().find(|m| m.id == mode)?;
        let dots = u64::from(mode.htotal) * u64::from(mode.vtotal);
        u32::try_from((u64::from(mode.dot_clock) * 1000).checked_div(dots)?).ok()
    }

    // ---- size and mode

    /// The size and the place for the normal window, its frame counted in.
    fn windowed_area(&self) -> Area {
        let frame = self.property(
            self.window,
            self.atoms.net_frame_extents,
            AtomEnum::CARDINAL,
        );
        let (across, down) = match frame[..] {
            [left, right, top, bottom] => (left + right, top + bottom),
            _ => (0, 0),
        };
        let room = self.room(self.window_monitor());
        let (room_w, room_h) = room.size();
        let windowed = locked(&self.state).windowed;
        let (width, height) = fit(
            windowed,
            (room_w.saturating_sub(across), room_h.saturating_sub(down)),
        );
        let (x, y) = room.centre((width + across, height + down));
        Area {
            x,
            y,
            width: width as i32,
            height: height as i32,
        }
    }

    fn place(&self, area: Area) {
        let to = x::ConfigureWindowAux::new()
            .x(area.x)
            .y(area.y)
            .width(area.width as u32)
            .height(area.height as u32);
        let _ = self.xcb.configure_window(self.window, &to);
        let _ = self.xcb.flush();
    }

    pub fn set_size(&self, width: u32, height: u32) {
        let now = {
            let mut state = locked(&self.state);
            state.windowed = (width.max(1), height.max(1));
            let normal = state.mode == Mode::Windowed && !state.maximized;
            state.resize_due = !normal;
            normal
        };
        if now {
            self.place(self.windowed_area());
        }
    }

    pub fn set_mode(&self, mode: Mode) {
        let fullscreen = mode == Mode::Fullscreen;
        if self.managed {
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            let a = &self.atoms;
            let data = [u32::from(fullscreen), a.net_wm_state_fullscreen, 0, 1, 0];
            self.send(self.root, self.window, mask, a.net_wm_state, data);
            return;
        }
        let area = if fullscreen {
            self.window_monitor()
        } else {
            self.windowed_area()
        };
        {
            let mut state = locked(&self.state);
            state.mode = mode;
            state.events.push_back(Event::ModeChanged(mode));
        }
        self.place(area);
        self.wake();
    }

    /// What the window manager says of the window now.
    fn read_window_state(&self) {
        const ICONIC: u32 = 3;
        let a = &self.atoms;
        let states = self.property(self.window, a.net_wm_state, AtomEnum::ATOM);
        let has = |atom: u32| states.contains(&atom);
        let iconic = self
            .property(self.window, a.wm_state, AtomEnum::ANY)
            .first()
            == Some(&ICONIC);
        let due = {
            let mut state = locked(&self.state);
            state
                .events
                .push_back(Event::Hidden(iconic || has(a.net_wm_state_hidden)));
            if !self.managed {
                return;
            }
            state.mode = Mode::fullscreen(has(a.net_wm_state_fullscreen));
            state.maximized =
                has(a.net_wm_state_maximized_vert) || has(a.net_wm_state_maximized_horz);
            let mode = state.mode;
            state.events.push_back(Event::ModeChanged(mode));
            let normal = mode == Mode::Windowed && !state.maximized;
            normal && std::mem::take(&mut state.resize_due)
        };
        if due {
            self.place(self.windowed_area());
        }
    }

    /// The window manager says how thick the frame is once it has put one on: a window that no
    /// longer fits the monitor with it is made smaller.
    fn frame_known(&self) {
        let area = self.windowed_area();
        let too_big = {
            let state = locked(&self.state);
            let (width, height) = area.size();
            state.mode == Mode::Windowed
                && !state.maximized
                && (state.size.0 > width || state.size.1 > height)
        };
        if too_big {
            self.place(area);
        }
    }

    pub fn unmap(&self) {
        let _ = self.xcb.unmap_window(self.window);
        let _ = self.xcb.flush();
    }

    // ---- pointer and keyboard

    fn make_blank_cursor(&self) -> Result<u32, x11rb::errors::ReplyOrIdError> {
        let c = &self.xcb;
        let (pixmap, gc, cursor) = (c.generate_id()?, c.generate_id()?, c.generate_id()?);
        c.create_pixmap(1, pixmap, self.root, 1, 1)?;
        c.create_gc(gc, pixmap, &x::CreateGCAux::new().foreground(0))?;
        let all = x::Rectangle {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        c.poly_fill_rectangle(pixmap, gc, &[all])?;
        c.free_gc(gc)?;
        c.create_cursor(cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0)?;
        c.free_pixmap(pixmap)?;
        Ok(cursor)
    }

    pub fn show_cursor(&self, shown: bool) {
        locked(&self.state).cursor_shown = shown;
        self.apply_pointer();
    }

    pub fn lock_pointer(&self, lock: bool) {
        locked(&self.state).locked = lock;
        self.apply_pointer();
    }

    /// The cursor's shape, and the pointer kept in the window while it is locked and focused. A
    /// blank cursor also is what makes Xwayland hold the pointer for a client that warps it.
    fn apply_pointer(&self) {
        let (hold, blank) = {
            let state = locked(&self.state);
            (
                state.locked && state.focused,
                state.locked || !state.cursor_shown,
            )
        };
        let cursor = if blank { self.blank_cursor } else { NONE };
        let attributes = x::ChangeWindowAttributesAux::new().cursor(cursor);
        let _ = self.xcb.change_window_attributes(self.window, &attributes);
        if hold {
            let events =
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
            let grabbed = self
                .xcb
                .grab_pointer(
                    // With owner_events, raw motion comes twice.
                    false,
                    self.window,
                    events,
                    x::GrabMode::ASYNC,
                    x::GrabMode::ASYNC,
                    self.window,
                    cursor,
                    x11rb::CURRENT_TIME,
                )
                .ok()
                .and_then(|r| r.reply().ok());
            if grabbed
                .as_ref()
                .is_none_or(|r| r.status != x::GrabStatus::SUCCESS)
            {
                tracing::warn!(status = ?grabbed.map(|r| r.status), "the pointer is not held");
            }
            self.warp_to_centre();
        } else {
            let _ = self.xcb.ungrab_pointer(x11rb::CURRENT_TIME);
        }
        let _ = self.xcb.flush();
    }

    fn warp_to_centre(&self) {
        let (width, height) = self.client_size();
        let (x, y) = ((width / 2) as i16, (height / 2) as i16);
        let _ = self.xcb.warp_pointer(NONE, self.window, 0, 0, 0, 0, x, y);
        let _ = self.xcb.flush();
    }

    /// `None` without XKB on the server or xkbcommon-x11 here.
    pub fn key_text(&self, vk: u8, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
        // SAFETY: this display owns a live, thread-safe XCB connection.
        unsafe {
            crate::keyboard_layout::x11_layout(self.xcb.get_raw_xcb_connection(), |layout| {
                layout.text(vk, shift, ctrl, alt)
            })
        }
    }

    /// Keeps the screen on; the server drops it with the connection.
    fn keep_display_on(&self, on: bool) {
        let _ = screensaver::suspend(&self.xcb, u32::from(on)).map(|cookie| cookie.check());
    }

    // ---- events

    /// The next event; `None` once stopped or without a connection.
    pub fn wait_event(&self) -> Option<Event> {
        loop {
            {
                let mut state = locked(&self.state);
                if state.stopped {
                    return None;
                }
                if let Some(event) = state.events.pop_front() {
                    return Some(event);
                }
            }
            let event = self.xcb.wait_for_event().ok()?;
            self.take(&event);
        }
    }

    fn take(&self, event: &XcbEvent) {
        let push = |event| locked(&self.state).events.push_back(event);
        match event {
            XcbEvent::ConfigureNotify(e) if e.window == self.window => {
                let (width, height) = (e.width.into(), e.height.into());
                locked(&self.state).size = (width, height);
                push(Event::Resized { width, height });
            }
            XcbEvent::PropertyNotify(e) if e.window == self.window => {
                if e.atom == self.atoms.net_wm_state || e.atom == self.atoms.wm_state {
                    self.read_window_state();
                } else if e.atom == self.atoms.net_frame_extents {
                    self.frame_known();
                }
            }
            XcbEvent::MapNotify(e) if e.window == self.window && !self.managed => {
                let to = x::InputFocus::PARENT;
                let _ = self
                    .xcb
                    .set_input_focus(to, self.window, x11rb::CURRENT_TIME);
                let _ = self.xcb.flush();
            }
            XcbEvent::ClientMessage(e) if e.type_ == self.atoms.wm_protocols => {
                if e.format == 32 && e.data.as_data32()[0] == self.atoms.wm_delete_window {
                    push(Event::CloseRequested);
                }
            }
            XcbEvent::FocusIn(e) if e.detail != x::NotifyDetail::POINTER => self.focus(true),
            XcbEvent::FocusOut(e) if e.detail != x::NotifyDetail::POINTER => self.focus(false),
            XcbEvent::KeyPress(e) => self.key(e.detail, true),
            XcbEvent::KeyRelease(e) => self.key(e.detail, false),
            XcbEvent::ButtonPress(e) => self.button(e.detail, true),
            XcbEvent::ButtonRelease(e) => self.button(e.detail, false),
            XcbEvent::EnterNotify(e) => self.pointer_at(e.event_x.into(), e.event_y.into()),
            XcbEvent::MotionNotify(e) => self.pointer_at(e.event_x.into(), e.event_y.into()),
            XcbEvent::LeaveNotify(e) if e.mode == x::NotifyMode::NORMAL => {
                push(Event::PointerLeft);
            }
            XcbEvent::XinputRawMotion(e) => {
                let (dx, dy) = raw_motion(e);
                let mut state = locked(&self.state);
                if state.focused
                    && let Some(moved) = state.motion.add(dx, dy)
                {
                    state.events.push_back(moved);
                }
            }
            XcbEvent::Error(e) => tracing::warn!(?e, "X request refused"),
            _ => {}
        }
    }

    fn focus(&self, focused: bool) {
        {
            let mut state = locked(&self.state);
            state.focused = focused;
            state.held = [false; 256];
            state.events.push_back(Event::Focused(focused));
        }
        self.apply_pointer();
        self.keep_display_on(focused);
    }

    fn key(&self, keycode: u8, down: bool) {
        let mut state = locked(&self.state);
        let was = std::mem::replace(&mut state.held[usize::from(keycode)], down);
        if was == down {
            return; // a repeat, or the release of a key pressed before the focus came
        }
        if let Some((vk, scan)) = keycode.checked_sub(8).and_then(|c| keys::key(c.into())) {
            state.events.push_back(Event::Key { vk, scan, down });
        }
    }

    fn button(&self, button: u8, down: bool) {
        let button = match button {
            1 => Button::Left,
            2 => Button::Middle,
            3 => Button::Right,
            8 => Button::X1,
            9 => Button::X2,
            4 | 5 if down => {
                let turn = if button == 4 { 120 } else { -120 };
                locked(&self.state).events.push_back(Event::Wheel(turn));
                return;
            }
            _ => return,
        };
        locked(&self.state)
            .events
            .push_back(Event::Button { button, down });
    }

    fn pointer_at(&self, x: i32, y: i32) {
        let far = {
            let mut state = locked(&self.state);
            if !(state.locked && state.focused) {
                state.events.push_back(Event::PointerMoved { x, y });
                return;
            }
            let (width, height) = (state.size.0 as i32, state.size.1 as i32);
            (x - width / 2).abs() > width / 4 || (y - height / 2).abs() > height / 4
        };
        if far {
            self.warp_to_centre();
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        let _ = self.xcb.destroy_window(self.window);
        let _ = self.xcb.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Area = Area {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    const RIGHT: Area = Area {
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
    };

    #[test]
    fn the_monitor_at_a_place_else_the_primary() {
        let both = [(LEFT, false), (RIGHT, true)];
        assert_eq!(choose_monitor(&both, Some((100, 100))), Some(LEFT));
        assert_eq!(choose_monitor(&both, Some((1920, 1439))), Some(RIGHT));
        assert_eq!(choose_monitor(&both, Some((100, 1200))), Some(RIGHT));
        assert_eq!(choose_monitor(&[(LEFT, false)], None), Some(LEFT));
        assert_eq!(choose_monitor(&[], None), None);
    }

    #[test]
    fn panels_take_room() {
        let work = Area {
            x: 0,
            y: 40,
            width: 4480,
            height: 1400,
        };
        let room = LEFT.within(work);
        assert_eq!(
            room,
            Area {
                x: 0,
                y: 40,
                width: 1920,
                height: 1040
            }
        );
        assert_eq!(room.centre((1280, 720)), (320, 200));
        assert_eq!(room.centre((4000, 4000)), (0, 40));
        assert_eq!(LEFT.within(RIGHT), LEFT);
    }
}
