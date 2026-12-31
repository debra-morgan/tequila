//! XDsp (chad.dll): the title's reverbs, partitioned convolution on the CPU. The title connects once
//! (145b52600), activates mono 1024-frame streams (1411d4750), submits a block per stream and looks
//! at the status block one block later (144e5b200), where a late command counts as an overrun; a
//! command is complete when its submit returns.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/dsp.rs (GPL-3.0-or-later): layouts,
//! checks and the convolver. From the port's C: no worker thread, the level, silence for what is not
//! convolved, and streams that stay until disconnect, so a stale handle is refused.

mod convolve;

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use super::{E_INVALIDARG, E_OUTOFMEMORY, E_POINTER, S_OK, guard, log};
use crate::HRESULT;
use crate::sys::locked;

const CONVOLUTION: u32 = 1;
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

/// The output's level over the exact convolution. PC: unverified: 2 is larp's inverse scale 2/N,
/// which the port has always had; PengVIn has 1, 6 dB lower, from the title's band gains.
const LEVEL: f32 = 2.0;

/// XDspStreamDesc.
#[derive(Clone, Copy)]
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}
const _: () = assert!(size_of::<StreamDesc>() == 28 && offset_of!(StreamDesc, ir) == 20);

/// XDspStatus: the title reads it while we write.
#[repr(C)]
pub struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: u32,
    result: AtomicI32,
}
const _: () = assert!(
    size_of::<Status>() == 16
        && offset_of!(Status, completed) == 4
        && offset_of!(Status, result) == 12
);

/// XDspCommand.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}
const _: () = assert!(
    size_of::<Command>() == 32
        && offset_of!(Command, input) == 8
        && offset_of!(Command, output) == 16
);

/// XDspPc.
pub struct Dsp {
    max_streams: u32,
    streams: Mutex<Streams>,
}

struct Streams {
    active: u32,
    /// Every stream made, as `Box::into_raw` gave it; freed at disconnect.
    all: Vec<usize>,
}

/// XDspStreamPc.
pub struct Stream {
    dsp: *const Dsp,
    samples: usize,
    status: Status,
    state: Mutex<State>,
}

struct State {
    live: bool,
    /// `None` for what is not convolved.
    convolver: Option<Box<convolve::Convolver>>,
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xdsp_pc_connect(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    // The title's memory block is not used: the console's DSP keeps its state there.
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    guard(E_OUTOFMEMORY, || {
        log(&format!("reverb DSP connected: {max_streams} streams, responses to {ir_seconds} s"));
        let streams = Mutex::new(Streams { active: 0, all: Vec::new() });
        // SAFETY: checked non-null.
        unsafe { out.write(Box::into_raw(Box::new(Dsp { max_streams, streams }))) };
        S_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xdsp_pc_disconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    guard(S_OK, || {
        // SAFETY: made by connect; the title disconnects once, after its last call on a stream.
        let dsp = unsafe { Box::from_raw(dsp) };
        for &stream in &locked(&dsp.streams).all {
            // SAFETY: made by activate, freed only here.
            drop(unsafe { Box::from_raw(stream as *mut Stream) });
        }
        S_OK
    })
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

/// Mono convolutions only.
///
/// # Safety
/// `desc.ir` is null or holds `desc.ir_floats` floats, read here and not kept.
unsafe fn convolver(desc: &StreamDesc) -> Option<Box<convolve::Convolver>> {
    let (floats, ir, block) = (desc.ir_floats as usize, desc.ir, desc.frames as usize);
    if desc.kind != CONVOLUTION || desc.channels != 1 || floats == 0 || !ir.is_aligned() {
        return None;
    }
    if ir.is_null() {
        return None;
    }
    let fft = convolve::Fft::new(2 * block);
    // SAFETY: the caller's.
    let ir = unsafe { std::slice::from_raw_parts(ir, floats) };
    let response = convolve::response(ir, block, &fft)?;
    Some(Box::new(convolve::Convolver::new(&response, block, fft)))
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xdsp_pc_activate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut Stream,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title's description, any alignment; its connection.
    let (desc, dsp) = unsafe { (desc.read_unaligned(), &*dsp) };
    if !valid(&desc) {
        return E_INVALIDARG;
    }
    guard(E_OUTOFMEMORY, || {
        if locked(&dsp.streams).active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        // Not under the lock: a long response takes a while.
        // SAFETY: the title's response, readable during this call.
        let convolver = unsafe { convolver(&desc) };
        let (kind, frames, channels, floats) =
            (desc.kind, desc.frames, desc.channels, desc.ir_floats);
        let partitions = convolver.as_ref().map(|c| c.partitions());
        let mut streams = locked(&dsp.streams);
        if streams.active >= dsp.max_streams {
            return E_OUTOFMEMORY;
        }
        streams.active += 1;
        let first = streams.all.is_empty();
        let new = Box::into_raw(Box::new(Stream {
            dsp,
            samples: (frames * channels) as usize,
            status: Status {
                submitted: AtomicU32::new(0),
                completed: AtomicU32::new(0),
                reserved: 0,
                result: AtomicI32::new(S_OK),
            },
            state: Mutex::new(State { live: true, convolver }),
        }));
        streams.all.push(new as usize);
        drop(streams);
        if first || partitions.is_none() {
            log(&format!(
                "reverb stream: kind {kind}, {channels} channels of {frames} frames, {floats} response \
                 floats, {}",
                partitions.map_or("silent: not convolved".into(), |n| format!("{n} partitions"))
            ));
        }
        // SAFETY: checked non-null; `new` lives until disconnect.
        unsafe {
            status.write(&raw const (*new).status);
            stream.write(new);
        }
        S_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xdsp_pc_deactivate(stream: *mut Stream) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    guard(E_INVALIDARG, || {
        // SAFETY: from activate; streams and their connection live until disconnect.
        let stream = unsafe { &*stream };
        let was = std::mem::replace(
            &mut *locked(&stream.state),
            State { live: false, convolver: None },
        );
        if !was.live {
            return E_INVALIDARG;
        }
        // SAFETY: as above.
        locked(unsafe { &(*stream.dsp).streams }).active -= 1;
        S_OK
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xdsp_pc_submit(
    stream: *mut Stream,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    guard(E_INVALIDARG, || {
        // SAFETY: from activate, lives until disconnect; the title's command.
        let (stream, command) = unsafe { (&*stream, command.read_unaligned()) };
        let samples = stream.samples;
        let mut state = locked(&stream.state);
        if !state.live {
            return E_INVALIDARG;
        }
        if let Some(convolver) = &mut state.convolver {
            // A copy: input and output may be one buffer.
            let input = convolver.input_scratch_mut();
            if command.input.is_null() {
                input.fill(0.0);
            } else {
                // SAFETY: the title's input holds one block of the stream.
                unsafe {
                    let to = input.as_mut_ptr().cast::<u8>();
                    std::ptr::copy(command.input.cast::<u8>(), to, samples * 4);
                }
            }
            let output = (!command.output.is_null() && command.output.is_aligned())
                // SAFETY: the title's output holds one block; `input` above was copied.
                .then(|| unsafe { std::slice::from_raw_parts_mut(command.output, samples) });
            convolver.process_scratch(output, command.gains.map(|g| g * LEVEL));
        } else if !command.output.is_null() {
            // SAFETY: the title's output holds one block of the stream.
            unsafe { command.output.cast::<u8>().write_bytes(0, samples * 4) };
        }
        let status = &stream.status;
        let next = status.submitted.load(Ordering::Relaxed).wrapping_add(1);
        status.submitted.store(next, Ordering::Relaxed);
        status.result.store(S_OK, Ordering::Relaxed);
        // The output is visible before the ticket is.
        status.completed.store(next, Ordering::Release);
        drop(state);
        if !ticket.is_null() {
            // SAFETY: optional out parameter.
            unsafe { ticket.write(next) };
        }
        S_OK
    })
}

#[cfg(test)]
mod tests;
