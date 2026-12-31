//! A stream of PipeWire's, whose own thread takes the sound out of the queue. That thread must not
//! wait, allocate or log.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use super::sink::Shared;
use super::{RATE, library, log, speakers};

/// The most frames of a cycle that are filled.
pub const MAX_CYCLE: usize = 8192;
/// The cycle asked for. PipeWire takes the shortest its streams want.
const CYCLE: usize = 512;

type This = *mut c_void;

library! {
    PipeWire = c"libpipewire-0.3.so.0" {
        pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
        pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> This,
        pw_thread_loop_get_loop: unsafe extern "C" fn(This) -> This,
        pw_thread_loop_start: unsafe extern "C" fn(This) -> c_int,
        pw_thread_loop_stop: unsafe extern "C" fn(This),
        pw_thread_loop_destroy: unsafe extern "C" fn(This),
        pw_thread_loop_lock: unsafe extern "C" fn(This),
        pw_thread_loop_unlock: unsafe extern "C" fn(This),
        pw_properties_new_string: unsafe extern "C" fn(*const c_char) -> This,
        pw_stream_new_simple: unsafe extern "C" fn(This, *const c_char, This, *const Events, This) -> This,
        pw_stream_connect: unsafe extern "C" fn(This, c_int, u32, u32, *mut *const c_void, u32) -> c_int,
        pw_stream_disconnect: unsafe extern "C" fn(This) -> c_int,
        pw_stream_destroy: unsafe extern "C" fn(This),
        pw_stream_dequeue_buffer: unsafe extern "C" fn(This) -> *mut Buffer,
        pw_stream_queue_buffer: unsafe extern "C" fn(This, *mut Buffer) -> c_int,
        // Not called. It came with 0.3.50, and `Buffer::requested` with 0.3.49.
        #[expect(dead_code)]
        pw_stream_get_time_n: unsafe extern "C" fn(This, This, usize) -> c_int,
    }
}

static LIBRARY: LazyLock<Result<PipeWire, String>> = LazyLock::new(|| {
    // SAFETY: the types are pipewire.h's. pw_init takes null for no arguments.
    unsafe {
        let library = PipeWire::load()?;
        (library.pw_init)(null_mut(), null_mut());
        Ok(library)
    }
});

// stream.h, param.h.
const DIRECTION_OUTPUT: c_int = 1;
const ID_ANY: u32 = u32::MAX;
const AUTOCONNECT: u32 = 1 << 0;
const MAP_BUFFERS: u32 = 1 << 2;
const RT_PROCESS: u32 = 1 << 4;
const STATE_ERROR: c_int = -1;
const STATE_UNCONNECTED: c_int = 0;

/// `struct pw_stream_events`, version 2.
#[repr(C)]
struct Events {
    version: u32,
    destroy: usize,
    state_changed: unsafe extern "C" fn(This, c_int, c_int, *const c_char),
    /// control_info, io_changed, param_changed, add_buffer, remove_buffer.
    others: [usize; 5],
    process: unsafe extern "C" fn(This),
    /// drained, command, trigger_done.
    last: [usize; 3],
}

static EVENTS: Events =
    Events { version: 2, destroy: 0, state_changed: on_state, others: [0; 5], process: on_process, last: [0; 3] };

#[repr(C)]
struct Buffer {
    buffer: *mut SpaBuffer,
    user: This,
    size: u64,
    requested: u64,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: This,
    datas: *mut SpaData,
}

#[repr(C)]
struct SpaData {
    kind: u32,
    flags: u32,
    fd: i64,
    offset: u32,
    max_size: u32,
    data: *mut f32,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

/// What the callbacks get.
struct State {
    library: &'static PipeWire,
    shared: Arc<Shared>,
    stream: AtomicPtr<c_void>,
    channels: usize,
    /// Of `on_process` alone.
    interleaved: UnsafeCell<Vec<f32>>,
    cycles: AtomicU64,
    lost: AtomicBool,
    closing: AtomicBool,
}

pub struct Stream {
    library: &'static PipeWire,
    thread_loop: This,
    state: *mut State,
}

/// The format as a POD, SPA's binary form: an object of properties, 6 words each (key, flags, size,
/// type, value, padding), then the speaker of each channel. EnumFormat, as a stream that offers a
/// fixed Format stays paused.
pub(super) fn format_pod(speakers: u32) -> Vec<u32> {
    const OBJECT: u32 = 15;
    const FORMAT: u32 = 0x40003;
    const ENUM_FORMAT: u32 = 3;
    const ID: u32 = 3;
    const INT: u32 = 4;
    const ARRAY: u32 = 13;
    const F32_PLANAR: u32 = 0x206;
    let mut body = vec![FORMAT, ENUM_FORMAT];
    for (key, kind, value) in [
        (1, ID, 1), // audio
        (2, ID, 1), // raw
        (0x10001, ID, F32_PLANAR),
        (0x10003, INT, RATE),
        (0x10004, INT, speakers.count_ones()),
    ] {
        body.extend([key, 0, 4, kind, value, 0]);
    }
    let positions = speakers::spa_positions(speakers);
    body.extend([0x10005, 0, 8 + 4 * positions.len() as u32, ARRAY, 4, ID]);
    body.extend(&positions);
    body.resize(body.len().next_multiple_of(2), 0);
    let mut pod = vec![4 * body.len() as u32, OBJECT];
    pod.extend(body);
    pod
}

impl Stream {
    /// Connects. PipeWire starts to play later, if it has an output: [`Stream::cycles`] tells.
    pub(super) fn open(shared: &Arc<Shared>, speakers: u32) -> Result<Self, String> {
        let library = LIBRARY.as_ref().map_err(Clone::clone)?;
        let channels = speakers.count_ones() as usize;
        let properties = format!(
            "media.type=Audio media.category=Playback media.role=Game application.name=yeet node.name=yeet \
             node.latency={CYCLE}/{RATE}"
        );
        let properties = CString::new(properties).map_err(|e| e.to_string())?;
        // SAFETY: the calls in the order stream.h gives. The strings are NUL-terminated and copied.
        unsafe {
            let thread_loop = (library.pw_thread_loop_new)(c"yeet-audio".as_ptr(), null());
            if thread_loop.is_null() {
                return Err("no thread loop".into());
            }
            let state = Box::into_raw(Box::new(State {
                library,
                shared: Arc::clone(shared),
                stream: AtomicPtr::new(null_mut()),
                channels,
                interleaved: UnsafeCell::new(vec![0.0; MAX_CYCLE * channels]),
                cycles: AtomicU64::new(0),
                lost: AtomicBool::new(false),
                closing: AtomicBool::new(false),
            }));
            // From here on dropping it takes everything down.
            let made = Self { library, thread_loop, state };
            let stream = (library.pw_stream_new_simple)(
                (library.pw_thread_loop_get_loop)(thread_loop),
                c"yeet sound".as_ptr(),
                (library.pw_properties_new_string)(properties.as_ptr()),
                &EVENTS,
                state.cast(),
            );
            if stream.is_null() {
                return Err("no stream".into());
            }
            (*state).stream.store(stream, Ordering::Release);
            let pod = format_pod(speakers);
            let mut formats = [pod.as_ptr().cast::<c_void>()];
            let flags = AUTOCONNECT | MAP_BUFFERS | RT_PROCESS;
            let connected =
                (library.pw_stream_connect)(stream, DIRECTION_OUTPUT, ID_ANY, flags, formats.as_mut_ptr(), 1);
            if connected < 0 {
                return Err(std::io::Error::from_raw_os_error(-connected).to_string());
            }
            if (library.pw_thread_loop_start)(thread_loop) < 0 {
                return Err("its thread doesn't start".into());
            }
            Ok(made)
        }
    }

    fn state(&self) -> &State {
        // SAFETY: freed only when this is dropped.
        unsafe { &*self.state }
    }

    /// How often PipeWire asked for sound.
    pub fn cycles(&self) -> u64 {
        self.state().cycles.load(Ordering::Acquire)
    }

    /// The server is gone or refused: only a new stream can play.
    pub fn lost(&self) -> bool {
        self.state().lost.load(Ordering::Acquire)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let library = self.library;
        self.state().closing.store(true, Ordering::Release);
        let stream = self.state().stream.load(Ordering::Acquire);
        // SAFETY: the stream goes under the loop's lock and the loop stops without it, as thread-loop.h
        // wants; a loop that never started may be stopped. No callback is left when the state goes.
        unsafe {
            (library.pw_thread_loop_lock)(self.thread_loop);
            if !stream.is_null() {
                (library.pw_stream_disconnect)(stream);
                (library.pw_stream_destroy)(stream);
            }
            (library.pw_thread_loop_unlock)(self.thread_loop);
            (library.pw_thread_loop_stop)(self.thread_loop);
            (library.pw_thread_loop_destroy)(self.thread_loop);
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe extern "C" fn on_state(state: This, old: c_int, new: c_int, error: *const c_char) {
    // SAFETY: the state given to pw_stream_new_simple, which outlives the stream.
    let state = unsafe { &*state.cast::<State>() };
    let gone = new == STATE_ERROR || (new == STATE_UNCONNECTED && old > STATE_UNCONNECTED);
    if !gone || state.closing.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: null or a NUL-terminated string.
    let why = unsafe { (!error.is_null()).then(|| CStr::from_ptr(error).to_string_lossy()) };
    log(&format!("output: lost PipeWire ({})", why.as_deref().unwrap_or("it closed the stream")));
    state.lost.store(true, Ordering::Release);
    state.shared.wake();
}

unsafe extern "C" fn on_process(state: This) {
    // SAFETY: as in `on_state`.
    let state = unsafe { &*state.cast::<State>() };
    let stream = state.stream.load(Ordering::Acquire);
    // SAFETY: our stream, on its own thread; the buffer is ours until it is queued again.
    unsafe {
        let buffer = (state.library.pw_stream_dequeue_buffer)(stream);
        if buffer.is_null() {
            return;
        }
        let filled = fill(state, buffer);
        (state.library.pw_stream_queue_buffer)(stream, buffer);
        if filled {
            state.cycles.fetch_add(1, Ordering::Release);
            state.shared.wake();
        }
    }
}

/// # Safety
/// `buffer` was dequeued on the thread this runs on, the only one here.
unsafe fn fill(state: &State, buffer: *mut Buffer) -> bool {
    // SAFETY: the caller's buffer, as stream.h describes it; the samples are of this thread alone.
    let (datas, requested, interleaved) = unsafe {
        let Buffer { buffer, requested, .. } = *buffer;
        let count = (*buffer).n_datas as usize;
        if (*buffer).datas.is_null() || count == 0 {
            return false;
        }
        (std::slice::from_raw_parts((*buffer).datas, count), requested as usize, &mut *state.interleaved.get())
    };
    if datas.iter().any(|d| d.data.is_null() || d.chunk.is_null()) {
        return false;
    }
    let room = datas.iter().map(|d| d.max_size as usize / 4).min().unwrap_or(0);
    let wanted = if requested > 0 { requested } else { CYCLE };
    let planes = datas.len() == state.channels;
    let frames = if planes { wanted.min(room).min(MAX_CYCLE) } else { 0 };
    let interleaved = &mut interleaved[..frames * state.channels];
    if frames > 0 {
        state.shared.cycle(interleaved);
    }
    for (channel, data) in datas.iter().enumerate() {
        // SAFETY: a plane has room for `max_size` bytes, at least `frames` samples, and its chunk is ours.
        unsafe {
            let plane = std::slice::from_raw_parts_mut(data.data, frames);
            for (out, frame) in plane.iter_mut().zip(interleaved.chunks_exact(state.channels)) {
                *out = if frame[channel].is_finite() { frame[channel].clamp(-1.0, 1.0) } else { 0.0 };
            }
            data.chunk.write(SpaChunk { offset: 0, size: frames as u32 * 4, stride: 4, flags: 0 });
        }
    }
    frames > 0
}
