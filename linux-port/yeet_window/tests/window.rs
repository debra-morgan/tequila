//! The window on servers of the tests' own (tests/common/session.rs): Xvfb, and a virtual KWin for
//! Wayland and Xwayland. They need bwrap, Xvfb, kwin_wayland, Xwayland and lavapipe, and use no
//! graphics card.
//!
//! Each `#[ignore]`d test is the inside of the one that names it; run by itself it does nothing.

#![cfg(target_os = "linux")]

#[path = "common/hands.rs"]
mod hands;
#[path = "common/paint.rs"]
mod paint;
#[path = "common/session.rs"]
mod session;

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use hands::{Hands, Kwin, XTest};
use paint::Painter;
use session::{SCREEN, Server, X11_SCREEN};
use yeet_window::{Button, Desc, Event, Mode, NativeWindow, System, Window};

const COLOUR: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
const W: u32 = 17;
const ALT: u32 = 56;
const ENTER: u32 = 28;

struct Rig {
    painter: Painter,
    events: Receiver<Event>,
    window: Window,
}

impl Rig {
    fn open(system: System, mode: Mode, width: u32, height: u32) -> Self {
        let (send, events) = channel();
        let desc = Desc {
            name: "Test",
            app_id: "yeet-test",
            width,
            height,
            mode,
            system,
            alt_enter: true,
        };
        let window = Window::open(&desc, move |event| {
            let _ = send.send(event);
        })
        .unwrap();
        let mut painter = Painter::new(|get, instance| {
            // SAFETY: the painter's own instance, made with every surface extension there is; the
            // painter goes before the window.
            unsafe { window.create_surface(get, instance) }
        })
        .unwrap();
        assert!(
            painter.device_name.contains("llvmpipe"),
            "{}",
            painter.device_name
        );
        painter.frame(window.client_size(), COLOUR).unwrap();
        Rig {
            painter,
            events,
            window,
        }
    }

    /// Waits for an event `wanted` takes, painting again after each new size as the game would.
    fn until(&mut self, what: &str, mut wanted: impl FnMut(Event) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let Ok(event) = self.events.recv_timeout(left) else {
                panic!("no {what}; came: {seen:?}");
            };
            println!("  {event:?}");
            seen.push(event);
            if let Event::Resized { .. } = event {
                self.painter
                    .frame(self.window.client_size(), COLOUR)
                    .unwrap();
            }
            if wanted(event) {
                return;
            }
        }
    }

    fn until_event(&mut self, event: Event) {
        self.until(&format!("{event:?}"), |e| e == event);
    }

    /// Whole pixels may be lost where the scale is not whole.
    fn until_size(&mut self, (width, height): (u32, u32)) {
        self.until(&format!("size {width}x{height}"), |e| match e {
            Event::Resized {
                width: w,
                height: h,
            } => w.abs_diff(width) <= 1 && h.abs_diff(height) <= 1,
            _ => false,
        });
        let extent = self.painter.extent;
        assert_eq!((extent.width, extent.height), self.window.client_size());
    }

    fn close(self) {
        drop(self.painter);
        drop(self.window);
        assert!(self.events.iter().all(|e| e != Event::ConnectionLost));
    }
}

fn keys(rig: &mut Rig, hands: &mut dyn Hands) {
    hands.key(W, true);
    rig.until_event(Event::Key {
        vk: b'W',
        scan: 0x11,
        down: true,
    });
    assert!(rig.window.key_down(b'W'));
    hands.key(W, false);
    rig.until_event(Event::Key {
        vk: b'W',
        scan: 0x11,
        down: false,
    });
    assert!(!rig.window.key_down(b'W'));
    hands.key(103, true);
    rig.until_event(Event::Key {
        vk: 0x26,
        scan: 0xE048,
        down: true,
    });
    hands.key(103, false);
    assert_eq!(
        rig.window.key_text(b'W', true, false, false).as_deref(),
        Some("W")
    );
    assert_eq!(
        rig.window.key_text(b'W', false, false, false).as_deref(),
        Some("w")
    );
}

/// A held key says nothing more, though the server repeats it.
fn repeats(rig: &mut Rig, hands: &mut dyn Hands) {
    hands.key(W, true);
    rig.until("W", |e| matches!(e, Event::Key { down: true, .. }));
    let quiet = rig.events.recv_timeout(Duration::from_millis(1200));
    assert!(quiet.is_err(), "{quiet:?}");
    assert!(rig.window.key_down(b'W'));
    hands.key(W, false);
    rig.until("W up", |e| matches!(e, Event::Key { down: false, .. }));
}

fn alt_enter(hands: &mut dyn Hands) {
    for (evdev, down) in [(ALT, true), (ENTER, true), (ENTER, false), (ALT, false)] {
        hands.key(evdev, down);
    }
}

fn mouse(rig: &mut Rig, hands: &mut dyn Hands, screen: (u32, u32)) {
    // From the corner to near the middle of the screen: where the window is, but not where the
    // pointer was, as Xwayland does not always tell of a short way out of the window.
    hands.move_by(-4000, -4000);
    let (width, height) = rig.window.monitor().map(|m| (m.width, m.height)).unwrap();
    assert_eq!((width, height), screen);
    hands.move_by(width as i32 / 2 + 40, height as i32 / 2 + 20);
    let mut entered = (0, 0);
    rig.until("pointer over the window", |e| {
        if let Event::PointerMoved { x, y } = e {
            entered = (x, y);
        }
        entered != (0, 0)
    });
    // Xwayland adds the whole jump to the place of entry, until the next step puts it right.
    hands.move_by(8, 4);
    rig.until(
        "a step",
        |e| matches!(e, Event::PointerMoved { x, y } if x > entered.0 && y > entered.1),
    );
    hands.left_button(true);
    rig.until_event(Event::Button {
        button: Button::Left,
        down: true,
    });
    assert!(rig.window.button_down(Button::Left));
    hands.left_button(false);
    rig.until_event(Event::Button {
        button: Button::Left,
        down: false,
    });
    hands.wheel_up();
    rig.until_event(Event::Wheel(120));
}

/// Locked, the mouse goes on where the pointer would have stopped at an edge.
fn lock(rig: &mut Rig, hands: &mut dyn Hands) {
    rig.window.lock_pointer(true);
    // The lock is asked for on another thread and answered by the server: move until it holds.
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < end, "the pointer is never locked");
        hands.move_by(1, 0);
        let mut free = false;
        rig.until("motion", |e| {
            free |= matches!(e, Event::PointerMoved { .. });
            matches!(e, Event::Motion { .. })
        });
        if !free && rig.events.recv_timeout(Duration::from_millis(50)).is_err() {
            break;
        }
    }
    let mut sum = (0, 0);
    for _ in 0..50 {
        hands.move_by(100, -20);
    }
    rig.until("5000 counts right, 1000 up", |e| {
        assert!(
            !matches!(e, Event::PointerMoved { .. } | Event::PointerLeft),
            "{e:?}"
        );
        if let Event::Motion { dx, dy } = e {
            sum = (sum.0 + dx, sum.1 + dy);
        }
        sum == (5000, -1000)
    });
    rig.window.lock_pointer(false);
    let end = Instant::now() + Duration::from_secs(10);
    let mut free = false;
    while !free {
        assert!(Instant::now() < end, "the pointer is never let go");
        hands.move_by(1, 1);
        rig.until("motion", |e| {
            free |= matches!(e, Event::PointerMoved { .. });
            free || matches!(e, Event::Motion { .. })
        });
    }
}

/// Everything a window manager is needed for.
fn managed(system: System, whole_scale: bool) {
    let mut hands = Kwin::new();
    let mut rig = Rig::open(system, Mode::Windowed, 640, 360);
    rig.until_event(Event::Focused(true));
    assert!(rig.window.focused());
    let refresh = rig.window.monitor().unwrap().refresh_mhz;
    assert!((59_000..=60_500).contains(&refresh), "{refresh}");
    keys(&mut rig, &mut hands);
    repeats(&mut rig, &mut hands);
    mouse(&mut rig, &mut hands, SCREEN);
    if whole_scale {
        lock(&mut rig, &mut hands);
    }

    println!("full screen and back");
    rig.window.set_mode(Mode::Fullscreen);
    rig.until_size(SCREEN);
    assert_eq!(rig.window.client_size(), SCREEN);
    assert_eq!(rig.window.mode(), Mode::Fullscreen);
    alt_enter(&mut hands);
    rig.until_size((640, 360));
    assert_eq!(rig.window.mode(), Mode::Windowed);

    println!("another size");
    rig.window.set_size(800, 450);
    rig.until_size((800, 450));
    println!("a size while maximized");
    hands.maximize(true);
    rig.until(
        "maximized",
        |e| matches!(e, Event::Resized { width, .. } if width > 1500),
    );
    rig.window.set_size(960, 540);
    println!("larger than the screen");
    hands.maximize(false);
    rig.until(
        "a normal window",
        |e| matches!(e, Event::Resized { width, .. } if width < 1500),
    );
    rig.window.set_size(3840, 2160);
    rig.until("a window that fits", |e| {
        matches!(e, Event::Resized { width, height } if width > 1000 && width <= SCREEN.0
            && height < SCREEN.1 && (width * 9).abs_diff(height * 16) <= 16)
    });

    println!("minimized and back");
    hands.minimize(true);
    rig.until_event(Event::Hidden(true));
    assert!(rig.window.hidden());
    hands.minimize(false);
    rig.until_event(Event::Hidden(false));

    println!("closed");
    hands.close();
    rig.until_event(Event::CloseRequested);
    rig.close();
}

#[test]
#[ignore = "inside of wayland"]
fn in_wayland() {
    if session::inside() {
        managed(System::Wayland, true);
    }
}

#[test]
fn wayland() {
    session::run_test(Server::Kwin { scale: "1" }, "in_wayland");
}

#[test]
#[ignore = "inside of wayland_scaled"]
fn in_wayland_scaled() {
    if session::inside() {
        managed(System::Wayland, false);
    }
}

#[test]
fn wayland_scaled() {
    session::run_test(Server::Kwin { scale: "1.25" }, "in_wayland_scaled");
}

#[test]
#[ignore = "inside of xwayland"]
fn in_xwayland() {
    if session::inside() {
        managed(System::X11, true);
    }
}

#[test]
fn xwayland() {
    session::run_test(Server::Kwin { scale: "1" }, "in_xwayland");
}

#[test]
#[ignore = "inside of starts_full_screen"]
fn in_starts_full_screen() {
    if !session::inside() {
        return;
    }
    for system in [System::Wayland, System::X11] {
        println!("{system:?}");
        let mut rig = Rig::open(system, Mode::Fullscreen, 640, 360);
        rig.until_event(Event::Focused(true));
        if rig.window.client_size() != SCREEN {
            rig.until_size(SCREEN);
        }
        assert_eq!(rig.window.mode(), Mode::Fullscreen);
        rig.window.set_mode(Mode::Windowed);
        rig.until_size((640, 360));
        assert_eq!(rig.window.mode(), Mode::Windowed);
        rig.close();
    }
}

#[test]
fn starts_full_screen() {
    session::run_test(Server::Kwin { scale: "1" }, "in_starts_full_screen");
}

#[test]
#[ignore = "inside of x11"]
fn in_x11() {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{self as x, ConnectionExt as _};
    if !session::inside() {
        return;
    }
    let mut hands = XTest::new();
    let mut rig = Rig::open(System::Auto, Mode::Windowed, 640, 360);
    rig.until_event(Event::Focused(true));
    keys(&mut rig, &mut hands);
    repeats(&mut rig, &mut hands);
    mouse(&mut rig, &mut hands, X11_SCREEN);
    lock(&mut rig, &mut hands);

    alt_enter(&mut hands);
    rig.until_size(X11_SCREEN);
    assert_eq!(rig.window.mode(), Mode::Fullscreen);
    rig.window.set_mode(Mode::Windowed);
    rig.until_size((640, 360));
    rig.window.set_size(3840, 2160);
    rig.until_size((1280, 720));
    rig.window.set_size(800, 450);
    rig.until_size((800, 450));

    // What was painted is what the screen shows.
    let NativeWindow::X11 { window, .. } = rig.window.native() else {
        panic!()
    };
    let server = &hands.0;
    rig.painter.frame((800, 450), COLOUR).unwrap();
    let format = x::ImageFormat::Z_PIXMAP;
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let shown = server
            .get_image(format, window, 400, 225, 1, 1, !0)
            .unwrap()
            .reply()
            .unwrap();
        if shown.data[..3] == [0, 255, 0] {
            break;
        }
        assert!(Instant::now() < end, "the window shows {:?}", shown.data);
    }

    let root = server.setup().roots[0].root;
    server
        .set_input_focus(x::InputFocus::NONE, root, x11rb::CURRENT_TIME)
        .unwrap();
    server.flush().unwrap();
    rig.until_event(Event::Focused(false));

    let atom = |name: &[u8]| {
        server
            .intern_atom(false, name)
            .unwrap()
            .reply()
            .unwrap()
            .atom
    };
    let (protocols, delete) = (atom(b"WM_PROTOCOLS"), atom(b"WM_DELETE_WINDOW"));
    let ask = x::ClientMessageEvent::new(32, window, protocols, [delete, 0, 0, 0, 0]);
    server
        .send_event(false, window, x::EventMask::NO_EVENT, ask)
        .unwrap();
    server.flush().unwrap();
    rig.until_event(Event::CloseRequested);
    rig.close();
    assert!(
        server.get_geometry(window).unwrap().reply().is_err(),
        "the window is still there"
    );
}

#[test]
fn x11() {
    session::run_test(Server::X11, "in_x11");
}

#[test]
fn the_example() {
    let test = std::env::current_exe().unwrap();
    let mut examples = test
        .ancestors()
        .map(|folder| folder.join("examples/open_window"));
    let program = examples
        .find(|program| program.is_file())
        .expect("the example, built with this");
    for server in [Server::X11, Server::Kwin { scale: "1" }] {
        let output = session::run(server, &program, "1");
        assert!(
            output.contains("Focused(true)") && output.ends_with("closed\n"),
            "{output}"
        );
    }
}
