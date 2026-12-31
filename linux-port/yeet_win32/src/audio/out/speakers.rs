//! The speakers the title mixes for: stereo, 5.1 or 7.1, as the default output has them. A layout is a
//! mask of Windows' speaker bits, and the channels are in the order of the bits.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use super::{library, log, silent};

pub const SPEAKER_FRONT_LEFT: u32 = 0x1;
pub const SPEAKER_FRONT_RIGHT: u32 = 0x2;
pub const SPEAKER_FRONT_CENTER: u32 = 0x4;
pub const SPEAKER_LOW_FREQUENCY: u32 = 0x8;
pub const SPEAKER_BACK_LEFT: u32 = 0x10;
pub const SPEAKER_BACK_RIGHT: u32 = 0x20;
pub const SPEAKER_BACK_CENTER: u32 = 0x100;
pub const SPEAKER_SIDE_LEFT: u32 = 0x200;
pub const SPEAKER_SIDE_RIGHT: u32 = 0x400;
pub const SPEAKER_TOP_FRONT_LEFT: u32 = 0x1000;
pub const SPEAKER_TOP_FRONT_RIGHT: u32 = 0x4000;
pub const SPEAKER_TOP_BACK_LEFT: u32 = 0x8000;
pub const SPEAKER_TOP_BACK_RIGHT: u32 = 0x2_0000;

const FRONT: u32 = SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT;
const BACK: u32 = SPEAKER_BACK_LEFT | SPEAKER_BACK_RIGHT;
const SIDE: u32 = SPEAKER_SIDE_LEFT | SPEAKER_SIDE_RIGHT;
const FIVE: u32 = FRONT | SPEAKER_FRONT_CENTER | SPEAKER_LOW_FREQUENCY;

pub const STEREO: u32 = FRONT;
pub const SURROUND_51: u32 = FIVE | BACK;
pub const SURROUND_71: u32 = FIVE | BACK | SIDE;

/// How long the sound server may take to answer, on the title's audio thread.
const PATIENCE: Duration = Duration::from_secs(2);

/// Each speaker of a layout, in the order of its channels.
pub fn each(speakers: u32) -> impl Iterator<Item = u32> {
    (0..32).map(|bit| 1u32 << bit).filter(move |s| speakers & s != 0)
}

/// Asked for once: the title keeps what it was told.
pub fn layout() -> u32 {
    static LAYOUT: OnceLock<u32> = OnceLock::new();
    *LAYOUT.get_or_init(|| {
        if silent() {
            return STEREO;
        }
        let (tell, told) = mpsc::channel();
        // On a thread of its own, as a server that hangs is not waited for.
        let asked = std::thread::Builder::new().name("yeet speakers".into()).spawn(move || {
            let _ = tell.send(default_output());
        });
        let answer = match asked {
            Ok(_) => told.recv_timeout(PATIENCE).unwrap_or_else(|_| Err("no answer".into())),
            Err(why) => Err(why.to_string()),
        };
        let (layout, why) = match answer {
            Ok(map) => (layout_for(mask_of(&map)), format!("the default output has {}", map.len())),
            Err(why) => (STEREO, format!("the default output is not known: {why}")),
        };
        log(&format!("output: the title mixes for {} speakers ({why})", layout.count_ones()));
        layout
    })
}

/// What the title mixes for on an output with these speakers.
pub(super) fn layout_for(speakers: u32) -> u32 {
    match (speakers & FIVE == FIVE, speakers & BACK == BACK, speakers & SIDE == SIDE) {
        (true, true, true) => SURROUND_71,
        (true, true, false) => SURROUND_51,
        (true, false, true) => FIVE | SIDE,
        _ => STEREO,
    }
}

/// The speakers PulseAudio (`pa_channel_position_t`) and SPA (`spa_audio_channel`) have numbers for.
const NUMBERS: [(c_int, u32, u32); 9] = [
    (1, 3, SPEAKER_FRONT_LEFT),
    (2, 4, SPEAKER_FRONT_RIGHT),
    (3, 5, SPEAKER_FRONT_CENTER),
    (7, 6, SPEAKER_LOW_FREQUENCY),
    (10, 7, SPEAKER_SIDE_LEFT),
    (11, 8, SPEAKER_SIDE_RIGHT),
    (4, 11, SPEAKER_BACK_CENTER),
    (5, 12, SPEAKER_BACK_LEFT),
    (6, 13, SPEAKER_BACK_RIGHT),
];

pub(super) fn mask_of(pulse_map: &[c_int]) -> u32 {
    NUMBERS.iter().filter(|n| pulse_map.contains(&n.0)).fold(0, |mask, n| mask | n.2)
}

/// SPA's number of each channel's speaker.
pub(super) fn spa_positions(speakers: u32) -> Vec<u32> {
    const UNKNOWN: u32 = 0;
    each(speakers).map(|s| NUMBERS.iter().find(|n| n.2 == s).map_or(UNKNOWN, |n| n.1)).collect()
}

type This = *mut c_void;

library! {
    Pulse = c"libpulse.so.0" {
        pa_mainloop_new: unsafe extern "C" fn() -> This,
        pa_mainloop_get_api: unsafe extern "C" fn(This) -> This,
        pa_mainloop_iterate: unsafe extern "C" fn(This, c_int, *mut c_int) -> c_int,
        pa_mainloop_free: unsafe extern "C" fn(This),
        pa_context_new: unsafe extern "C" fn(This, *const c_char) -> This,
        pa_context_connect: unsafe extern "C" fn(This, *const c_char, c_int, *const c_void) -> c_int,
        pa_context_get_state: unsafe extern "C" fn(This) -> c_int,
        pa_context_disconnect: unsafe extern "C" fn(This),
        pa_context_unref: unsafe extern "C" fn(This),
        pa_context_get_sink_info_by_name: unsafe extern "C" fn(This, *const c_char, SinkInfoFn, This) -> This,
        pa_operation_get_state: unsafe extern "C" fn(This) -> c_int,
        pa_operation_unref: unsafe extern "C" fn(This),
    }
}

type SinkInfoFn = unsafe extern "C" fn(This, *const SinkInfo, c_int, This);

const CONTEXT_READY: c_int = 4;
const CONTEXT_FAILED: c_int = 5;
const CONTEXT_TERMINATED: c_int = 6;
const NO_AUTOSPAWN: c_int = 1;
const OPERATION_RUNNING: c_int = 0;
const DEFAULT_SINK: &CStr = c"@DEFAULT_SINK@";

/// The head of `pa_sink_info`.
#[repr(C)]
struct SinkInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    /// `pa_sample_spec`: format, rate, channels.
    sample: (c_int, u32, u8),
    channels: u8,
    map: [c_int; 32],
}

unsafe extern "C" fn on_sink(_context: This, info: *const SinkInfo, _end: c_int, out: This) {
    // SAFETY: null or the server's description; `out` is the map `default_output` waits for.
    unsafe {
        if let Some(info) = info.as_ref() {
            *out.cast::<Vec<c_int>>() = info.map[..usize::from(info.channels).min(32)].to_vec();
        }
    }
}

/// The speakers of the default output, from PipeWire's PulseAudio server or PulseAudio itself.
fn default_output() -> Result<Vec<c_int>, String> {
    // SAFETY: the types are pulse/*.h's, and the calls in the order those give. What is made here is
    // freed here; a main loop is one thread's.
    unsafe {
        let pulse = Pulse::load()?;
        let main_loop = (pulse.pa_mainloop_new)();
        let context = (pulse.pa_context_new)((pulse.pa_mainloop_get_api)(main_loop), c"yeet".as_ptr());
        let map = ask_for_map(&pulse, main_loop, context);
        (pulse.pa_context_disconnect)(context);
        (pulse.pa_context_unref)(context);
        (pulse.pa_mainloop_free)(main_loop);
        map
    }
}

/// # Safety
/// A context, not connected yet, on this main loop.
unsafe fn ask_for_map(pulse: &Pulse, main_loop: This, context: This) -> Result<Vec<c_int>, String> {
    // SAFETY: the caller's. The map outlives the operation, which ends with the context.
    unsafe {
        if (pulse.pa_context_connect)(context, null(), NO_AUTOSPAWN, null()) < 0 {
            return Err("no sound server".into());
        }
        let wait = || (pulse.pa_mainloop_iterate)(main_loop, 1, null_mut()) >= 0;
        loop {
            match (pulse.pa_context_get_state)(context) {
                CONTEXT_READY => break,
                CONTEXT_FAILED | CONTEXT_TERMINATED => return Err("the sound server refused".into()),
                _ if !wait() => return Err("the sound server went away".into()),
                _ => {}
            }
        }
        let mut map = Vec::<c_int>::new();
        let operation =
            (pulse.pa_context_get_sink_info_by_name)(context, DEFAULT_SINK.as_ptr(), on_sink, (&raw mut map).cast());
        if operation.is_null() {
            return Err("the sound server was not asked".into());
        }
        while (pulse.pa_operation_get_state)(operation) == OPERATION_RUNNING && wait() {}
        (pulse.pa_operation_unref)(operation);
        if map.is_empty() { Err("there is none".into()) } else { Ok(map) }
    }
}
