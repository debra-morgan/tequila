//! The user of the tests: keys and a mouse, and on KWin its task bar.

use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window::{
    self, OrgKdePlasmaWindow,
};
use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window_management::{
    self, OrgKdePlasmaWindowManagement, State,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto as x;
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

pub trait Hands {
    /// An evdev key code.
    fn key(&mut self, evdev: u32, down: bool);
    fn move_by(&mut self, dx: i32, dy: i32);
    fn left_button(&mut self, down: bool);
    /// One notch up.
    fn wheel_up(&mut self);
}

pub struct XTest(pub RustConnection);

impl XTest {
    pub fn new() -> Self {
        Self(RustConnection::connect(None).unwrap().0)
    }

    fn fake(&self, kind: u8, detail: u8, (dx, dy): (i16, i16)) {
        self.0
            .xtest_fake_input(kind, detail, 0, x11rb::NONE, dx, dy, 0)
            .unwrap()
            .check()
            .unwrap();
    }
}

impl Hands for XTest {
    fn key(&mut self, evdev: u32, down: bool) {
        let kind = if down {
            x::KEY_PRESS_EVENT
        } else {
            x::KEY_RELEASE_EVENT
        };
        self.fake(kind, evdev as u8 + 8, (0, 0));
    }
    fn move_by(&mut self, dx: i32, dy: i32) {
        const RELATIVE: u8 = 1;
        self.fake(x::MOTION_NOTIFY_EVENT, RELATIVE, (dx as i16, dy as i16));
    }
    fn left_button(&mut self, down: bool) {
        self.fake(
            if down {
                x::BUTTON_PRESS_EVENT
            } else {
                x::BUTTON_RELEASE_EVENT
            },
            1,
            (0, 0),
        );
    }
    fn wheel_up(&mut self) {
        self.fake(x::BUTTON_PRESS_EVENT, 4, (0, 0));
        self.fake(x::BUTTON_RELEASE_EVENT, 4, (0, 0));
        self.0.flush().unwrap();
    }
}

#[derive(Default)]
struct Globals {
    input: Option<OrgKdeKwinFakeInput>,
    windows: Option<OrgKdePlasmaWindowManagement>,
    window: Option<OrgKdePlasmaWindow>,
}

impl Dispatch<WlRegistry, ()> for Globals {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name, interface, ..
        } = event
        else {
            return;
        };
        if interface == OrgKdeKwinFakeInput::interface().name {
            state.input = Some(registry.bind(name, 4, queue, ()));
        } else if interface == OrgKdePlasmaWindowManagement::interface().name {
            state.windows = Some(registry.bind(name, 13, queue, ()));
        }
    }
}

impl Dispatch<OrgKdePlasmaWindowManagement, ()> for Globals {
    fn event(
        state: &mut Self,
        windows: &OrgKdePlasmaWindowManagement,
        event: org_kde_plasma_window_management::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let org_kde_plasma_window_management::Event::WindowWithUuid { uuid, .. } = event {
            state.window = Some(windows.get_window_by_uuid(uuid, queue, ()));
        }
    }
}

impl Dispatch<OrgKdePlasmaWindow, ()> for Globals {
    fn event(
        _: &mut Self,
        _: &OrgKdePlasmaWindow,
        event: org_kde_plasma_window::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let org_kde_plasma_window::Event::AppIdChanged { app_id } = event {
            assert!(app_id.starts_with("yeet"), "{app_id}");
        }
    }
}

delegate_noop!(Globals: ignore OrgKdeKwinFakeInput);

pub struct Kwin {
    queue: EventQueue<Globals>,
    globals: Globals,
}

impl Kwin {
    pub fn new() -> Self {
        let connection = Connection::connect_to_env().unwrap();
        let mut queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut globals = Globals::default();
        queue.roundtrip(&mut globals).unwrap();
        let input = globals.input.as_ref().expect("KWin's fake input");
        input.authenticate("yeet".into(), "tests".into());
        queue.roundtrip(&mut globals).unwrap();
        Self { queue, globals }
    }

    fn sync(&mut self) {
        self.queue.roundtrip(&mut self.globals).unwrap();
    }

    fn input(&self) -> &OrgKdeKwinFakeInput {
        self.globals.input.as_ref().unwrap()
    }

    /// The window's entry in the task bar; there is one once it is shown.
    fn window(&mut self) -> OrgKdePlasmaWindow {
        while self.globals.window.is_none() {
            self.queue.blocking_dispatch(&mut self.globals).unwrap();
        }
        self.globals.window.clone().unwrap()
    }

    pub fn minimize(&mut self, on: bool) {
        let state = if on {
            State::Minimized as u32
        } else {
            State::Active as u32
        };
        let flags = State::Minimized as u32 | State::Active as u32;
        self.window().set_state(flags, state);
        self.sync();
    }

    pub fn maximize(&mut self, on: bool) {
        let bit = State::Maximized as u32;
        self.window().set_state(bit, if on { bit } else { 0 });
        self.sync();
    }

    pub fn close(&mut self) {
        self.window().close();
        self.sync();
    }
}

impl Hands for Kwin {
    fn key(&mut self, evdev: u32, down: bool) {
        self.input().keyboard_key(evdev, down.into());
        self.sync();
    }
    fn move_by(&mut self, dx: i32, dy: i32) {
        self.input().pointer_motion(dx.into(), dy.into());
        self.sync();
    }
    fn left_button(&mut self, down: bool) {
        const BTN_LEFT: u32 = 0x110;
        self.input().button(BTN_LEFT, down.into());
        self.sync();
    }
    fn wheel_up(&mut self) {
        self.input().axis(0, -15.0);
        self.sync();
    }
}
