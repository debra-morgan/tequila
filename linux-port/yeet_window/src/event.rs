//! What the window tells its owner.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Windowed,
    /// Covers the monitor the window is on.
    Fullscreen,
}

impl Mode {
    pub(crate) fn fullscreen(on: bool) -> Self {
        if on { Mode::Fullscreen } else { Mode::Windowed }
    }
}

/// In the order of the bits of `MouseFrame::buttons` (rust/yeet_win32/src/input/mouse.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    /// Back.
    X1,
    /// Forward.
    X2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The user asked to close the window; it stays until it is dropped.
    CloseRequested,
    /// The client area's new size: the swap chain's.
    Resized {
        width: u32,
        height: u32,
    },
    ModeChanged(Mode),
    /// The keyboard focus. Every key counts as up after either change; no key-ups are sent.
    Focused(bool),
    /// Minimized, or otherwise not shown at all.
    Hidden(bool),
    /// A physical key: the virtual key a US keyboard has there and its scan code (0xE0xx for an
    /// extended key, 0xE11D for Pause). Never a repeat.
    Key {
        vk: u8,
        scan: u32,
        down: bool,
    },
    /// The pointer's place in the client area. None come while the pointer is locked.
    PointerMoved {
        x: i32,
        y: i32,
    },
    PointerLeft,
    /// How far the mouse itself moved, without acceleration. Only while the window has the focus.
    Motion {
        dx: i32,
        dy: i32,
    },
    Button {
        button: Button,
        down: bool,
    },
    /// 120 a notch, up positive.
    Wheel(i32),
    /// The display server is gone; nothing follows.
    ConnectionLost,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Monitor {
    pub width: u32,
    pub height: u32,
    /// Thousandths of a hertz; 0 if unknown.
    pub refresh_mhz: u32,
}

/// Fractions of a count, kept until they make a whole one.
#[derive(Default)]
pub(crate) struct Motion {
    dx: f64,
    dy: f64,
}

impl Motion {
    pub(crate) fn add(&mut self, dx: f64, dy: f64) -> Option<Event> {
        self.dx += dx;
        self.dy += dy;
        let (whole_x, whole_y) = (self.dx.trunc(), self.dy.trunc());
        self.dx -= whole_x;
        self.dy -= whole_y;
        (whole_x != 0.0 || whole_y != 0.0).then_some(Event::Motion {
            dx: whole_x as i32,
            dy: whole_y as i32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_motion_adds_up() {
        let mut motion = Motion::default();
        assert_eq!(motion.add(0.5, -0.25), None);
        assert_eq!(motion.add(0.5, -0.25), Some(Event::Motion { dx: 1, dy: 0 }));
        assert_eq!(motion.add(0.0, -0.5), Some(Event::Motion { dx: 0, dy: -1 }));
        assert_eq!(motion.add(0.0, 0.0), None);
    }
}
