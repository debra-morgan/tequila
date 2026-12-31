//! The window, on whichever display server there is.
//!
//! The choice of the server, `fit` and the shape of the X11 key handling are from PengVIn
//! (868b0c8, GPL-3.0-or-later, crates/pengvin-win32/src/window.rs); what the window does beyond
//! PengVIn's is src/window/window_pc.c's.

use std::ffi::{OsString, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::{Button, Event, Mode, Monitor, locked, wayland, x11};

/// The smallest client area (window_pc.c's).
pub(crate) const MIN_CLIENT: (u32, u32) = (320, 180);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum System {
    /// Wayland if there is one, else X11; under gamescope X11. The other one if the first fails.
    #[default]
    Auto,
    Wayland,
    X11,
}

/// The window to make.
#[derive(Clone, Copy, Debug)]
pub struct Desc<'a> {
    /// The title bar's text.
    pub name: &'a str,
    /// The name the desktop groups the window by (`WM_CLASS`, the Wayland app id).
    pub app_id: &'a str,
    /// The client area wanted, in pixels. A windowed window is made smaller, its aspect kept, if
    /// the monitor has no room for it.
    pub width: u32,
    pub height: u32,
    pub mode: Mode,
    pub system: System,
    /// Alt+Enter changes the mode.
    pub alt_enter: bool,
}

/// What a Vulkan surface is made of. Valid while the [`Window`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindow {
    /// `wl_display *` and `wl_surface *`.
    Wayland {
        display: *mut c_void,
        surface: *mut c_void,
    },
    /// `xcb_connection_t *` and the window's id.
    X11 {
        connection: *mut c_void,
        window: u32,
    },
}

/// The display server to open first; `var` reads an environment variable, empty counting as unset.
/// Under gamescope (`GAMESCOPE_WAYLAND_DISPLAY`) with its Xwayland there, `Auto` takes X11:
/// gamescope offers HDR10 to X11 windows only. A `WAYLAND_SOCKET` a parent handed over stays Wayland.
fn first_choice(system: System, var: impl Fn(&str) -> Option<OsString>) -> System {
    let set = |name: &str| var(name).is_some_and(|v| !v.is_empty());
    match system {
        System::Auto if set("WAYLAND_SOCKET") => System::Wayland,
        System::Auto if !set("WAYLAND_DISPLAY") => System::X11,
        System::Auto if set("GAMESCOPE_WAYLAND_DISPLAY") && set("DISPLAY") => System::X11,
        System::Auto => System::Wayland,
        chosen => chosen,
    }
}

/// `size` made to fit `room`, its aspect kept; unchanged if it does.
pub(crate) fn fit(size: (u32, u32), room: (u32, u32)) -> (u32, u32) {
    let ((w, h), (room_w, room_h)) = (size, room);
    if room_w == 0 || room_h == 0 || (w <= room_w && h <= room_h) {
        return size;
    }
    let scale = f64::min(
        f64::from(room_w) / f64::from(w),
        f64::from(room_h) / f64::from(h),
    );
    (
        ((f64::from(w) * scale) as u32).max(MIN_CLIENT.0),
        ((f64::from(h) * scale) as u32).max(MIN_CLIENT.1),
    )
}

#[expect(clippy::large_enum_variant, reason = "there is one")]
enum Display {
    Wayland(wayland::Display),
    X11(x11::Display),
}

impl Display {
    fn open(desc: &Desc) -> Result<Self, String> {
        let open = |system| match system {
            System::Wayland => wayland::Display::open(desc).map(Self::Wayland),
            _ => x11::Display::open(desc).map(Self::X11),
        };
        let first = first_choice(desc.system, |name| std::env::var_os(name));
        let error = match open(first) {
            Ok(display) => return Ok(display),
            Err(error) if desc.system != System::Auto => return Err(error),
            Err(error) => error,
        };
        let other = if first == System::Wayland {
            System::X11
        } else {
            System::Wayland
        };
        tracing::warn!(error, "no window on {first:?}; trying {other:?}");
        open(other).map_err(|e| format!("{first:?}: {error}; {other:?}: {e}"))
    }

    fn wait_event(&self) -> Option<Event> {
        match self {
            Self::Wayland(d) => d.wait_event(),
            Self::X11(d) => d.wait_event(),
        }
    }
}

impl Display {
    fn set_mode(&self, mode: Mode) {
        match self {
            Self::Wayland(d) => d.set_mode(mode),
            Self::X11(d) => d.set_mode(mode),
        }
    }
}

/// What the events so far add up to.
#[derive(Default)]
struct Status {
    size: (u32, u32),
    mode: Mode,
    focused: bool,
    hidden: bool,
    keys: [u64; 4],
    buttons: u8,
    pointer: Option<(i32, i32)>,
}

fn key_bit(vk: u8) -> (usize, u64) {
    (usize::from(vk / 64), 1 << (vk % 64))
}

impl Status {
    /// Takes the event in. False: it says nothing new and is not passed on.
    fn apply(&mut self, event: &Event) -> bool {
        fn set<T: PartialEq>(to: &mut T, value: T) -> bool {
            let new = *to != value;
            *to = value;
            new
        }
        match *event {
            Event::Resized { width, height } => set(&mut self.size, (width, height)),
            Event::ModeChanged(mode) => set(&mut self.mode, mode),
            Event::Hidden(hidden) => set(&mut self.hidden, hidden),
            Event::Focused(focused) => {
                self.keys = [0; 4];
                if !focused {
                    self.buttons = 0;
                }
                set(&mut self.focused, focused)
            }
            Event::Key { vk, down, .. } => {
                let (word, bit) = key_bit(vk);
                if down {
                    self.keys[word] |= bit;
                } else {
                    self.keys[word] &= !bit;
                }
                true
            }
            Event::Button { button, down } => {
                let bit = 1 << button as u8;
                if down {
                    self.buttons |= bit;
                } else {
                    self.buttons &= !bit;
                }
                true
            }
            Event::PointerMoved { x, y } => set(&mut self.pointer, Some((x, y))),
            Event::PointerLeft => set(&mut self.pointer, None),
            Event::CloseRequested
            | Event::Motion { .. }
            | Event::Wheel(_)
            | Event::ConnectionLost => true,
        }
    }
}

impl Status {
    /// The other mode, if the event is Enter going down while Alt is held.
    fn asks_for(&self, event: &Event) -> Option<Mode> {
        const ENTER: u32 = 0x1C;
        let enter = matches!(event, Event::Key { scan: ENTER, down: true, .. });
        let alt = [0xA4, 0xA5].map(key_bit).iter().any(|&(word, bit)| self.keys[word] & bit != 0);
        (enter && alt).then(|| Mode::fullscreen(self.mode == Mode::Windowed))
    }
}

struct Shared {
    display: Display,
    status: Mutex<Status>,
    closing: AtomicBool,
}

/// The window. Dropping it closes it, once what was made of [`Window::native`] is gone (the swap
/// chain and the surface first).
pub struct Window {
    shared: Arc<Shared>,
    events: Option<JoinHandle<()>>,
}

impl Window {
    /// Makes the window and shows it. On Wayland nothing is seen, and no focus comes, before the
    /// first present. `on_event` runs on the window's own thread: it is to be short, and events
    /// come to it from before this returns.
    pub fn open(
        desc: &Desc,
        mut on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<Self, String> {
        let display = Display::open(desc)?;
        let size = match &display {
            Display::Wayland(d) => d.client_size(),
            Display::X11(d) => d.client_size(),
        };
        let shared = Arc::new(Shared {
            display,
            status: Mutex::new(Status {
                size,
                ..Status::default()
            }),
            closing: AtomicBool::new(false),
        });
        let on_thread = shared.clone();
        let alt_enter = desc.alt_enter;
        let events = std::thread::Builder::new()
            .name("port: window".into())
            .spawn(move || {
                let shared = on_thread;
                loop {
                    let event = shared.display.wait_event();
                    if shared.closing.load(Ordering::Acquire) {
                        return;
                    }
                    let event = event.unwrap_or(Event::ConnectionLost);
                    let (new, other_mode) = {
                        let mut status = locked(&shared.status);
                        (status.apply(&event), status.asks_for(&event))
                    };
                    if alt_enter && let Some(mode) = other_mode {
                        shared.display.set_mode(mode);
                    }
                    if new {
                        on_event(event);
                    }
                    if event == Event::ConnectionLost {
                        return;
                    }
                }
            })
            .map_err(|e| format!("no thread for the window: {e}"))?;
        Ok(Self {
            shared,
            events: Some(events),
        })
    }

    pub fn native(&self) -> NativeWindow {
        match &self.shared.display {
            Display::Wayland(d) => d.native(),
            Display::X11(d) => d.native(),
        }
    }

    /// The client area. A swap chain takes this size where the surface has none of its own
    /// (Wayland).
    pub fn client_size(&self) -> (u32, u32) {
        locked(&self.shared.status).size
    }

    pub fn mode(&self) -> Mode {
        locked(&self.shared.status).mode
    }

    pub fn focused(&self) -> bool {
        locked(&self.shared.status).focused
    }

    pub fn hidden(&self) -> bool {
        locked(&self.shared.status).hidden
    }

    /// Whether the key a US keyboard gives `vk` is held, as far as this window was told.
    pub fn key_down(&self, vk: u8) -> bool {
        let (word, bit) = key_bit(vk);
        locked(&self.shared.status).keys[word] & bit != 0
    }

    pub fn button_down(&self, button: Button) -> bool {
        locked(&self.shared.status).buttons & (1 << button as u8) != 0
    }

    /// The pointer's place in the client area, if it is over it.
    pub fn pointer(&self) -> Option<(i32, i32)> {
        locked(&self.shared.status).pointer
    }

    /// The monitor the window is on, else the one it is likely to be on.
    pub fn monitor(&self) -> Option<Monitor> {
        match &self.shared.display {
            Display::Wayland(d) => d.monitor(),
            Display::X11(d) => d.monitor(),
        }
    }

    /// Asks for the mode; [`Event::ModeChanged`] says when it is there. Alt+Enter does the same, if [`Desc::alt_enter`].
    pub fn set_mode(&self, mode: Mode) {
        self.shared.display.set_mode(mode);
    }

    /// Asks for another client area, for now or, if the window is full screen or maximized, for when
    /// it is a normal window again. [`Event::Resized`] says what came of it.
    pub fn set_size(&self, width: u32, height: u32) {
        match &self.shared.display {
            Display::Wayland(d) => d.set_size(width, height),
            Display::X11(d) => d.set_size(width, height),
        }
    }

    /// Shows or hides the pointer over the window.
    pub fn show_cursor(&self, shown: bool) {
        match &self.shared.display {
            Display::Wayland(d) => d.show_cursor(shown),
            Display::X11(d) => d.show_cursor(shown),
        }
    }

    /// Holds the pointer where it is, hidden, so that [`Event::Motion`] never stops at an edge. A
    /// lock lasts over a loss of the focus: it holds again when the focus is back.
    pub fn lock_pointer(&self, locked: bool) {
        match &self.shared.display {
            Display::Wayland(d) => d.lock_pointer(locked),
            Display::X11(d) => d.lock_pointer(locked),
        }
    }

    /// Takes the window off the screen for good, as the title ends; it may still be presented to.
    pub fn put_away(&self) {
        match &self.shared.display {
            Display::Wayland(d) => d.minimize(),
            Display::X11(d) => d.unmap(),
        }
    }

    /// The text `vk` types in the desktop's layout with these Windows modifiers held (Ctrl with Alt
    /// is AltGr). `None` if the layout is not known.
    pub fn key_text(&self, vk: u8, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
        match &self.shared.display {
            Display::Wayland(d) => d.key_text(vk, shift, ctrl, alt),
            Display::X11(d) => d.key_text(vk, shift, ctrl, alt),
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        match &self.shared.display {
            Display::Wayland(d) => d.stop(),
            Display::X11(d) => d.stop(),
        }
        // Dropped by its own hook, the thread ends after it, and the window with the thread.
        if let Some(events) = self.events.take()
            && events.thread().id() != std::thread::current().id()
        {
            let _ = events.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(system: System, set: &[&str]) -> System {
        first_choice(system, |name| set.contains(&name).then(|| "x".into()))
    }

    #[test]
    fn the_server_comes_from_the_environment() {
        assert_eq!(choice(System::Auto, &["DISPLAY"]), System::X11);
        assert_eq!(
            choice(System::Auto, &["DISPLAY", "WAYLAND_DISPLAY"]),
            System::Wayland
        );
        let gamescope = ["DISPLAY", "WAYLAND_DISPLAY", "GAMESCOPE_WAYLAND_DISPLAY"];
        assert_eq!(choice(System::Auto, &gamescope), System::X11);
        assert_eq!(choice(System::Auto, &gamescope[1..]), System::Wayland);
        assert_eq!(
            choice(System::Auto, &["DISPLAY", "WAYLAND_SOCKET"]),
            System::Wayland
        );
        assert_eq!(choice(System::Wayland, &["DISPLAY"]), System::Wayland);
        assert_eq!(first_choice(System::Auto, |_| Some("".into())), System::X11);
    }

    #[test]
    fn a_window_fits_its_monitor() {
        assert_eq!(fit((1280, 720), (1920, 1080)), (1280, 720));
        assert_eq!(fit((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((1920, 1080), (1920, 1040)), (1848, 1040));
        assert_eq!(fit((1920, 1080), (200, 100)), MIN_CLIENT);
        assert_eq!(fit((1920, 1080), (0, 0)), (1920, 1080));
    }

    #[test]
    fn a_focus_change_lets_the_keys_go() {
        let mut status = Status::default();
        assert!(status.apply(&Event::Focused(true)));
        assert!(status.apply(&Event::Key {
            vk: b'W',
            scan: 0x11,
            down: true
        }));
        assert_eq!(status.keys[1], 1 << (b'W' - 64));
        assert!(!status.apply(&Event::Focused(true)));
        assert_eq!(status.keys, [0; 4]);
        assert!(status.apply(&Event::Button {
            button: Button::X2,
            down: true
        }));
        assert!(status.apply(&Event::Focused(false)));
        assert_eq!(status.buttons, 0);
    }

    #[test]
    fn what_is_known_is_not_said_again() {
        let mut status = Status::default();
        assert!(status.apply(&Event::Resized {
            width: 640,
            height: 360
        }));
        assert!(!status.apply(&Event::Resized {
            width: 640,
            height: 360
        }));
        assert!(!status.apply(&Event::ModeChanged(Mode::Windowed)));
        assert!(!status.apply(&Event::PointerLeft));
    }
}
