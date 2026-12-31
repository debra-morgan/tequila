//! The mouse as the right stick (larp mouse.rs mnk_pad, smooth_mouse_stick). Where the camera does
//! not take the mouse (the title has not asked for the camera lately, a cutscene, a minigame, a menu
//! that keeps the mouse, SCARLETT_MOUSE_CAMERA=off) its motion moves the right stick, through larp's
//! velocity filter. While the weapon wheel is open it is larp's positional selector instead: the
//! pointer's place on the unit disc holds while the mouse rests.

#[derive(Default)]
pub struct Stick {
    /// larp LookFilter.
    velocity: (f32, f32),
    last_us: u64,
    motion_us: u64,
    /// The wheel selector is on, and its place on the unit disc.
    selecting: bool,
    place: (f32, f32),
}

impl Stick {
    /// larp smooth_mouse_stick: ~20 ms exponential smoothing of the counts per second (1.0 at about
    /// 800 counts/s at sensitivity 1), back to the centre 40 ms after the last motion, then the
    /// title's ~0.24 right-stick dead zone cleared radially, keeping the angle.
    pub fn smooth(&mut self, (dx, dy): (f32, f32), now: u64, sens: f32, invert_y: bool) -> (f32, f32) {
        let dt = if self.last_us != 0 && now > self.last_us {
            (now - self.last_us) as f32 / 1e6
        } else {
            0.004
        };
        let dt = dt.clamp(0.001, 0.05);
        self.last_us = now;
        if dx != 0.0 || dy != 0.0 {
            self.motion_us = now;
        }
        if self.motion_us == 0 || now.wrapping_sub(self.motion_us) >= 40_000 {
            self.velocity = (0.0, 0.0);
            return (0.0, 0.0);
        }
        let weight = 1.0 - (-dt / 0.020).exp();
        let scale = sens * 0.00125 / dt;
        let (vx, vy) = &mut self.velocity;
        *vx += weight * (dx * scale - *vx);
        *vy += weight * (dy * if invert_y { 1.0 } else { -1.0 } * scale - *vy);
        let len = vx.hypot(*vy);
        if len <= 0.001 {
            return (0.0, 0.0);
        }
        let gain = (0.24 + 0.76 * len.min(1.0)) / len;
        ((*vx * gain).clamp(-1.0, 1.0), (*vy * gain).clamp(-1.0, 1.0))
    }

    /// larp poll_radial_wheel / advance_radial_wheel: from the centre, the counts (dx, -dy, never
    /// inverted) over the range move a point held on the unit disc; out of a 0.2 dead zone the
    /// stick points at it with 0.35 to 1 of its length.
    pub fn select(&mut self, (dx, dy): (f32, f32), sens: f32) -> (f32, f32) {
        self.selecting = true;
        let range = (140.0 / sens.clamp(0.2, 5.0)).clamp(35.0, 500.0);
        let (x, y) = &mut self.place;
        *x += dx / range;
        *y -= dy / range;
        let mut len = x.hypot(*y);
        if len > 1.0 {
            *x /= len;
            *y /= len;
            len = 1.0;
        }
        if len < 0.20 {
            return (0.0, 0.0);
        }
        let out = 0.35 + 0.65 * ((len - 0.20) / 0.80);
        (*x / len * out, *y / len * out)
    }

    /// The wheel is not open: true if it just shut, and then nothing it moved goes on.
    pub fn shut(&mut self) -> bool {
        let was = self.selecting;
        if was {
            *self = Stick::default();
        }
        was
    }
}
