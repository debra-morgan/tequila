//! Opens the window, paints it on a software Vulkan device, prints every event, and closes it when
//! asked to (or after the number of seconds given):
//!
//!     VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json \
//!         cargo run -p yeet_window --target x86_64-unknown-linux-gnu --example open_window -- 5
//!
//! Alt+Enter is full screen; a click locks the pointer, Escape lets it go. This does open a window
//! on the desktop it is started on; the tests run it on a display of their own.

#[cfg(target_os = "linux")]
#[path = "../tests/common/paint.rs"]
mod paint;

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::{Duration, Instant};
    use yeet_window::{Button, Desc, Event, Mode, System, Window};

    let seconds = std::env::args().nth(1).map(|s| s.parse()).transpose()?;
    let end = seconds.map(|s| Instant::now() + Duration::from_secs(s));

    let (send, events) = channel();
    let desc = Desc {
        name: "yeet_window",
        app_id: "yeet",
        width: 1280,
        height: 720,
        mode: Mode::Windowed,
        system: System::Auto,
        alt_enter: true,
    };
    let window = Window::open(&desc, move |event| {
        let _ = send.send(event);
    })?;
    let mut painter = paint::Painter::new(|get, instance| {
        // SAFETY: the painter's own instance, made with every surface extension there is; the painter
        // goes before the window.
        unsafe { window.create_surface(get, instance) }
    })?;
    println!("{:?} on {}", window.native(), painter.device_name);
    println!(
        "client {:?}, monitor {:?}",
        window.client_size(),
        window.monitor()
    );

    let blue = [0.1, 0.2, 0.5, 1.0];
    painter.frame(window.client_size(), blue)?;
    loop {
        let left = end.map_or(Duration::MAX, |end| {
            end.saturating_duration_since(Instant::now())
        });
        let event = match events.recv_timeout(left.min(Duration::from_secs(3600))) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) if end.is_none() => continue,
            Err(_) => break,
        };
        println!("{event:?}");
        match event {
            Event::CloseRequested | Event::ConnectionLost => break,
            Event::Resized { .. } => painter.frame(window.client_size(), blue)?,
            Event::Button {
                button: Button::Left,
                down: true,
            } => window.lock_pointer(true),
            Event::Key {
                vk: 0x1B,
                down: true,
                ..
            } => window.lock_pointer(false),
            _ => {}
        }
    }
    drop(painter); // the surface before the window
    drop(window);
    println!("closed");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {}
