//! CPU memory (RAM) the port hands out, with Rust's checks (notes/rust-port.md "RAM
//! allocators"). The GPU side (gpu_alloc_pc.c, GPU VAs) is [`crate::alloc`]'s; the pointer
//! type is its [`crate::alloc::CpuPtr`].
//!
//! - [`block`]: [`block::RamBlock`], an owned reservation released on drop, and the ranges and
//!   slices of it. The only place offsets become pointers.
//! - [`zone`]: a first-fit ledger of blocks with checked u32 math; it tells a live block's first
//!   byte from a double free, an interior or a foreign pointer.
//! - [`apu_heap`]: the APU heap (was src/audio/apu_heap_pc.c), exported under the C names of
//!   src/audio/audio_pc.h.

pub mod apu_heap;
pub mod block;
pub mod zone;

use core::sync::atomic::{AtomicU32, Ordering};

/// What [`say`] reports: a pointer the C side got wrong, or a refusal worth seeing in the log.
#[derive(Clone, Copy)]
pub(crate) enum Say {
    DoubleFree,
    FreeOutside,
    CommitRefused,
    LedgerFull,
}

impl Say {
    fn text(self) -> &'static str {
        match self {
            Say::DoubleFree => "double free of a block start: nothing freed",
            Say::FreeOutside => "free of a pointer outside the heap: nothing freed",
            Say::CommitRefused => "the system refused to commit a block: E_OUTOFMEMORY",
            Say::LedgerFull => "the block ledger could not grow: E_OUTOFMEMORY",
        }
    }
}

static SAID: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// One log line (OutputDebugStringA, as pc_gfx_log writes), the first 16 of each kind and then
/// every 4096th. `at` is an offset or address, `n` a size.
pub(crate) fn say(what: Say, at: u64, n: u64) {
    let k = SAID[what as usize].fetch_add(1, Ordering::Relaxed) + 1;
    if k > 16 && !k.is_multiple_of(4096) {
        return;
    }
    let line = format!(
        "audio: apu heap: {} ({at:#x}, {n}; {k} so far)\n\0",
        what.text()
    );
    sys::debug_string(&line);
}

#[cfg(windows)]
mod sys {
    unsafe extern "system" {
        fn OutputDebugStringA(text: *const u8);
    }
    /// `line` ends with a NUL.
    pub fn debug_string(line: &str) {
        // SAFETY: a NUL-terminated byte string that lives through the call.
        unsafe { OutputDebugStringA(line.as_ptr()) }
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn debug_string(line: &str) {
        eprint!("{}", line.trim_end_matches('\0'));
    }
}
