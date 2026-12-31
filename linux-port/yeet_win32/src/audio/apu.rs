//! XApu (xapu.dll): the title's Opus decoder queue. It connects once (1443aee50: 256 streams, two
//! commands each), queues a packet at a time (144f20ad0) and takes results in 144eaa840. A command
//! runs when queued, so its result is ready at once and results come in command order.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/apu.rs (GPL-3.0-or-later): layouts,
//! codes, checks and the kodecs-opus decoder. From the port's C: no decoder threads, a decoder per
//! active stream, a handle that is our object.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use kodecs_opus::Decoder;

use super::host::Event;
use super::{E_FAIL, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, S_OK, first, guard, log};
use crate::HRESULT;
use crate::sys::locked;

const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

const DECODE_OPUS: u32 = 1;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command option: signal the result event.
const SIGNAL: u32 = 1;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

const RATE: u32 = 48_000;
/// 120 ms, the longest Opus packet.
const MAX_FRAMES: usize = 5760;
const MEMORY_ALIGN: usize = 16;

/// XApuConnectInput.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}
const _: () = assert!(size_of::<ConnectInput>() == 24);

/// XApuConnectOutput.
#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: *mut c_void,
}
const _: () = assert!(size_of::<ConnectOutput>() == 16);

/// XApuCommandId.
#[derive(Clone, Copy, Default)]
#[repr(C, packed)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}
const _: () = assert!(size_of::<CommandId>() == 24 && offset_of!(CommandId, context) == 16);

/// XApuActivate.
#[derive(Clone, Copy)]
#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const u8,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut u8,
}
const _: () = assert!(size_of::<Activate>() == 56 && offset_of!(Activate, channels) == 24);

/// XApuProcess.
#[derive(Clone, Copy)]
#[repr(C, packed)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}
const _: () = assert!(
    size_of::<Process>() == 0x40
        && offset_of!(Process, input_length) == 0x28
        && offset_of!(Process, input) == 0x2c
        && offset_of!(Process, output) == 0x38
);

/// XApuResult.
#[derive(Clone, Copy)]
#[repr(C, packed)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}
const _: () = assert!(
    size_of::<ApuResult>() == 0x50
        && offset_of!(ApuResult, error) == 0x2c
        && offset_of!(ApuResult, output_length) == 0x34
        && offset_of!(ApuResult, input) == 0x48
);

/// The packets and outputs the title writes and reads, ours until disconnect.
struct Memory {
    at: *mut u8,
    layout: Layout,
}

impl Memory {
    fn new(size: usize) -> Option<Memory> {
        let layout = Layout::from_size_align(size, MEMORY_ALIGN).ok()?;
        // SAFETY: connect refuses size 0.
        let at = unsafe { alloc_zeroed(layout) };
        (!at.is_null()).then_some(Memory { at, layout })
    }

    fn contains(&self, ptr: *const u8, len: u32) -> bool {
        (ptr as usize)
            .checked_sub(self.at as usize)
            .and_then(|from| from.checked_add(len as usize))
            .is_some_and(|end| end <= self.layout.size())
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: from `alloc_zeroed` with this layout.
        unsafe { dealloc(self.at, self.layout) };
    }
}

struct Active {
    decoder: Decoder,
    channels: usize,
}

struct State {
    streams: Vec<Option<Active>>,
    /// Results not yet dequeued, per stream.
    queued: Vec<u32>,
    results: VecDeque<ApuResult>,
    commands: u32,
    dequeued: u32,
    pcm: Vec<f32>,
}

/// XApuPc.
pub struct Connection {
    memory: Memory,
    event: Option<Event>,
    options: u32,
    per_stream: u32,
    state: Mutex<State>,
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xapu_pc_connect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title's.
    let input = unsafe { input.read_unaligned() };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // The converting kinds (2, 3) are not done; the title connects for none.
    if input.process != DECODE_OPUS {
        return E_NOTIMPL;
    }
    if input.frames_per_output != 0 {
        return E_INVALIDARG;
    }
    guard(E_OUTOFMEMORY, || {
        let Some(memory) = Memory::new(input.memory as usize) else {
            return E_OUTOFMEMORY;
        };
        let event = if input.options & RESULT_EVENT != 0 {
            let Some(event) = Event::create() else {
                return E_OUTOFMEMORY;
            };
            Some(event)
        } else {
            None
        };
        let streams = input.streams as usize;
        let made = ConnectOutput {
            memory: memory.at.cast(),
            result_event: event.as_ref().map_or(std::ptr::null_mut(), Event::handle),
        };
        let connection = Connection {
            memory,
            event,
            options: input.options,
            per_stream: input.commands_per_stream,
            state: Mutex::new(State {
                streams: (0..streams).map(|_| None).collect(),
                queued: vec![0; streams],
                results: VecDeque::with_capacity(streams * input.commands_per_stream as usize),
                commands: 0,
                dequeued: 0,
                pcm: vec![0.0; MAX_FRAMES * 2],
            }),
        };
        log(&format!("Opus decoder connected: {streams} streams, {:#x} bytes", input.memory));
        // SAFETY: checked non-null.
        unsafe {
            output.write_unaligned(made);
            handle.write(Box::into_raw(Box::new(connection)));
        }
        S_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xapu_pc_disconnect(handle: *mut Connection) -> HRESULT {
    if handle.is_null() {
        return E_INVALIDARG;
    }
    guard(S_OK, || {
        // SAFETY: made by connect; the title disconnects once, after its last call.
        drop(unsafe { Box::from_raw(handle) });
        S_OK
    })
}

fn new_decoder(channels: u32) -> Option<Active> {
    let mapping = kodecs_opus::Mapping::family0(channels as u8).ok()?;
    let decoder = Decoder::new(RATE, &mapping).ok()?;
    Some(Active { decoder, channels: channels as usize })
}

/// One packet into the command's output: frames from `first_frame` on, at most `frame_count`.
///
/// # Safety
/// `command` is the title's; its input and output are checked against `memory`.
unsafe fn process(
    connection: &Connection,
    active: &mut Active,
    pcm: &mut [f32],
    command: &Process,
    result: &mut ApuResult,
) {
    let (input, output) = (command.input, command.output);
    let (input_length, output_length) = (command.input_length, command.output_length);
    let channels = active.channels;
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    let memory = &connection.memory;
    if input_length == 0
        || !memory.contains(input, input_length)
        || !memory.contains(output, output_length)
    {
        result.error = E_INVALIDARG;
        return;
    }
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicBool = AtomicBool::new(false);
    // SAFETY: inside the connection's memory. A copy, as the title may write the next packet.
    let packet = unsafe { std::slice::from_raw_parts(input, input_length as usize) }.to_vec();
    let decoded = match active.decoder.decode_float(&packet, pcm) {
        Ok(frames) => frames,
        Err(e) => {
            if first(&REFUSED) {
                log(&format!("first Opus packet refused: {e}, {input_length} bytes"));
            }
            result.error = BAD_PACKET;
            return;
        }
    };
    let room = output_length as usize / (4 * channels);
    let from = (command.first_frame as usize).min(decoded);
    let frames = (decoded - from).min(room).min(command.frame_count as usize);
    let samples = &pcm[from * channels..(from + frames) * channels];
    // SAFETY: `frames` fit in the output, which is in the connection's memory; f32 has no invalid
    // bits and the writes need no alignment.
    unsafe {
        let output = output.cast::<f32>();
        if connection.options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            for (i, pair) in samples.as_chunks::<2>().0.iter().enumerate() {
                output.add(i).write_unaligned(pair[0]);
                output.add(frames + i).write_unaligned(pair[1]);
            }
        } else {
            let bytes = samples.as_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(bytes, output.cast(), samples.len() * 4);
        }
    }
    if first(&DECODED) {
        let peak = samples.iter().fold(0f32, |peak, s| peak.max(s.abs()));
        log(&format!("first Opus packet decoded: {frames} frames, {channels} channels, peak {peak}"));
    }
    result.frames = frames as u32;
    result.output_length = (frames * channels * 4) as u32;
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xapu_pc_enqueue(
    handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    guard(E_FAIL, || {
        // SAFETY: from connect; the title's command, any alignment.
        let (connection, id) = unsafe { (&*handle, command.read_unaligned()) };
        let index = id.stream as usize;
        let mut state = locked(&connection.state);
        let state = &mut *state;
        let Some(stream) = state.streams.get_mut(index) else {
            return INVALID_STREAM;
        };
        if state.queued[index] >= connection.per_stream {
            return QUEUE_FULL;
        }
        let mut result = ApuResult {
            id,
            state: 0,
            state_data: 0,
            usec: 0,
            error: S_OK,
            frames: 0,
            output_length: 0,
            output: std::ptr::null_mut(),
            pitch: 1.0,
            input_length: 0,
            input: std::ptr::null(),
        };
        match id.kind {
            ACTIVATE => {
                // SAFETY: an activate command is that long.
                let channels = unsafe { command.cast::<Activate>().read_unaligned() }.channels;
                if stream.is_some() {
                    result.error = ALREADY_ACTIVE;
                } else if !(1..=2).contains(&channels) {
                    result.error = E_INVALIDARG;
                } else {
                    *stream = new_decoder(channels);
                    if stream.is_none() {
                        result.error = E_INVALIDARG;
                    }
                }
            }
            DEACTIVATE => *stream = None,
            // The decoder only or all: these streams have nothing else to reset.
            RESET => {
                if let Some(active) = stream {
                    if active.decoder.reset().is_err() {
                        result.error = E_FAIL;
                    }
                }
            }
            NOTIFY => {}
            PROCESS => match stream {
                // SAFETY: a process command is that long.
                Some(active) => unsafe {
                    let command = command.cast::<Process>().read_unaligned();
                    process(connection, active, &mut state.pcm, &command, &mut result);
                },
                None => result.error = INVALID_STREAM,
            },
            _ => return INVALID_COMMAND,
        }
        state.queued[index] += 1;
        state.commands = state.commands.wrapping_add(1);
        state.results.push_back(result);
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(state.commands) };
        }
        if id.options & SIGNAL != 0
            && let Some(event) = &connection.event
        {
            event.signal();
        }
        S_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xapu_pc_dequeue(handle: *mut Connection, out: *mut ApuResult) -> HRESULT {
    if handle.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    guard(PENDING_RESULTS, || {
        // SAFETY: from connect.
        let mut state = locked(unsafe { &(*handle).state });
        let Some(result) = state.results.pop_front() else {
            return PENDING_RESULTS;
        };
        state.queued[result.id.stream as usize] -= 1;
        state.dequeued = state.dequeued.wrapping_add(1);
        // SAFETY: checked non-null; packed.
        unsafe { out.write(result) };
        S_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xapu_pc_result_count(handle: *mut Connection, total: *mut u32) -> u32 {
    if handle.is_null() {
        return 0;
    }
    guard(0, || {
        // SAFETY: from connect.
        let state = locked(unsafe { &(*handle).state });
        if !total.is_null() {
            // SAFETY: optional out parameter.
            unsafe { total.write(state.dequeued) };
        }
        state.results.len() as u32
    })
}

#[cfg(test)]
mod tests;
