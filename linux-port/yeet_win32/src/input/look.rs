//! Mouse look (larp mousehook.rs: its direct camera, on by default). Raw motion waits here until
//! the title asks for the camera (look_pull calls input_pc_look). larp's rules: the camera is live
//! if the title asked within `LIVE_US`, or within `HITCH_US` with motion in the last `LIVE_US` (a
//! short frame hitch); motion from a time it was not live is dropped, so a menu's mouse moves cannot
//! jump the view afterwards. A second camera asking within `BLEND_US` gets the same turn.

use super::settings::Settings;

const LIVE_US: u64 = 100_000;
const HITCH_US: u64 = 250_000;
const BLEND_US: u64 = 1500;
/// larp DEFAULT_CAMERA_SENS, at sensitivity 1.0.
const RADIANS_PER_COUNT: f32 = 0.0015;

/// Whether a look at `gap` after the last one may use motion `age` old (larp motion_fresh).
fn fresh(gap: u64, age: u64) -> bool {
    gap < LIVE_US || (gap < HITCH_US && age < LIVE_US)
}

#[derive(Default)]
pub struct Look {
    /// Counts not yet handed out.
    motion: (i32, i32),
    /// The last motion's time (0: none since the last clear).
    last_us: u64,
    /// Some of it came from the input script.
    scripted: bool,
    /// When the title last asked (0: never).
    asked_us: u64,
    /// The last hand-out, for the second camera: to which block, when, what.
    latch: (usize, u64, (i32, i32)),
}

impl Look {
    pub fn add(&mut self, dx: i32, dy: i32, scripted: bool, now: u64) {
        if dx == 0 && dy == 0 {
            return;
        }
        self.motion = (self.motion.0.wrapping_add(dx), self.motion.1.wrapping_add(dy));
        self.last_us = now;
        self.scripted |= scripted;
    }

    /// Drops the motion not handed out (the mouse was let go).
    pub fn clear(&mut self) {
        self.motion = (0, 0);
        self.last_us = 0;
        self.scripted = false;
    }

    /// The turn for `block`'s look at `now`, in counts (larp take_motion_at): motion is used only
    /// while `taken` (the mouse is taken) or if the script made it, never while the wheel is open.
    /// Every call counts as the title asking.
    pub fn take(&mut self, block: usize, now: u64, taken: bool, wheel_open: bool) -> (i32, i32) {
        let last = std::mem::replace(&mut self.asked_us, now);
        if wheel_open || (!taken && !self.scripted) {
            self.clear();
            return (0, 0);
        }
        let (latched, at, turn) = self.latch;
        if latched != 0 && block != latched && now.wrapping_sub(at) < BLEND_US {
            return turn; // the second camera of this frame
        }
        let gap = now.wrapping_sub(last);
        let age = match self.last_us {
            _ if gap < LIVE_US => 0,
            0 => u64::MAX,
            at => now.wrapping_sub(at),
        };
        let motion = std::mem::take(&mut self.motion);
        let turn = if last != 0 && fresh(gap, age) { motion } else { (0, 0) };
        self.scripted = false;
        self.latch = (block, now, turn);
        turn
    }

    /// The title asked for the camera lately enough that the mouse turns it (larp mousehook.rs
    /// camera_live).
    pub fn live(&self, now: u64) -> bool {
        let last = self.asked_us;
        if last == 0 || last >= now {
            return last != 0; // asked on another thread since `now` was read
        }
        let gap = now - last;
        let age = match self.last_us {
            _ if gap < LIVE_US => 0,
            0 => u64::MAX,
            at => now.saturating_sub(at),
        };
        fresh(gap, age)
    }
}

/// The title's look block, as far as it is known.
#[repr(C)]
pub struct LookBlock {
    /// Radians, Z up, right handed.
    pub heading: f32,
    pub pitch: f32,
    _08: [u8; 0x28],
    /// The zoom's scale for each.
    pub zoom: [f32; 2],
    _38: [u8; 0x54],
    // The "looked lately" fields, as a stick that moved.
    pub looked: f32,
    pub engine_ms: u32,
    pub looking: u8,
}

const _: () = {
    use std::mem::offset_of;
    assert!(offset_of!(LookBlock, zoom) == 0x30 && offset_of!(LookBlock, looked) == 0x8C);
    assert!(offset_of!(LookBlock, engine_ms) == 0x90 && offset_of!(LookBlock, looking) == 0x94);
};

/// The mouse right turns clockwise (-heading), the mouse up raises the pitch (larp look_returned).
///
/// # Safety
/// `block` is the title's look block.
pub unsafe fn turn(block: *mut LookBlock, (dx, dy): (i32, i32), engine_ms: u32, set: &Settings) {
    let sens = RADIANS_PER_COUNT * set.sens;
    // larp's sane range.
    let zoom = |z: f32| if (0.02..=2.0).contains(&z) { z } else { 1.0 };
    let add = |to: f32, by: f32| if to.is_finite() { to + by } else { by };
    let up = if set.invert_y { dy as f32 } else { -(dy as f32) };
    // SAFETY: the caller's.
    unsafe {
        let [zoom_x, zoom_y] = (*block).zoom;
        (*block).heading = add((*block).heading, -(dx as f32) * sens * zoom(zoom_x));
        (*block).pitch = add((*block).pitch, up * sens * zoom(zoom_y));
        (*block).looked = 1.0;
        (*block).engine_ms = engine_ms;
        (*block).looking = 1;
    }
}
