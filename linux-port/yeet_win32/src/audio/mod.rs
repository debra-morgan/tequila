//! The title's audio hardware on PC, the C interface of src/audio/audio_pc.h (notes/audio.md): the
//! SHAPE XMA contexts and their coprocessor (`acp`, decoder `xma`), the Opus decoder queue (`apu`)
//! and the convolution DSP (`dsp`). The title's own mixer and output stay above these.
//!
//! Adapted from PengVIn, commit 868b0c8 (GPL-3.0-or-later, rust/pengvin/LICENSE). PengVIn decodes on
//! threads of its own; here all work is done inside the title's call, as the port's C did it, so a
//! result is ready when the call returns.

mod acp;
mod apu;
mod dsp;
mod host;
#[cfg(target_os = "linux")]
pub mod out;
#[cfg(test)]
mod tests;
// Whole, as PengVIn has it; the port uses one of its ways to carry a stream on.
#[allow(dead_code)]
mod xma;

#[cfg(target_os = "linux")]
pub use {acp::*, apu::*, dsp::*};

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::HRESULT;

const S_OK: HRESULT = 0;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;

/// No panic crosses into the title.
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// One `[audio]` line in the run's log.
fn log(line: &str) {
    crate::sys::debug_line(&format!("[audio] {line}"));
}

/// Whether this is the first time at `flag`: a log line for the first of many events.
fn first(flag: &std::sync::atomic::AtomicBool) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    !flag.load(Relaxed) && !flag.swap(true, Relaxed)
}
