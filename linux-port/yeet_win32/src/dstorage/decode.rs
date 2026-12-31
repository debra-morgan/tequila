//! Unpacking: zlib, then BCPack. And which memory the decodes under way write, for the pager.
//!
//! The order and the errors are PengVIn's (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8,
//! crates/pengvin-hle/src/modules/dstorage.rs); the rest is the port's.

use std::alloc::Layout;
use std::cell::RefCell;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::Mutex;

use yeet_com::E_OUTOFMEMORY;
use zlib_rs::{InflateConfig, ReturnCode, decompress_slice};

use super::{BCPACK, INVALID_DATA, Request, ZLIB, host};
use crate::HRESULT;
use crate::sys::locked;

/// Buffers up to this size are kept between requests.
pub const KEPT: usize = 4 << 20;

/// `len` zero bytes, or an error: the system's fresh pages are zero already, so nothing is written.
pub fn buffer(len: usize) -> Result<Vec<u8>, HRESULT> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let layout = Layout::array::<u8>(len).map_err(|_| E_OUTOFMEMORY)?;
    // SAFETY: not of size 0.
    let bytes = unsafe { std::alloc::alloc_zeroed(layout) };
    if bytes.is_null() {
        return Err(E_OUTOFMEMORY);
    }
    // SAFETY: from the global allocator with a Vec's layout; `len` zero bytes.
    Ok(unsafe { Vec::from_raw_parts(bytes, len, len) })
}

/// Unpacks `source` into `out`.
pub fn unpack(request: &Request, source: &[u8], out: &mut [u8]) -> Result<(), HRESULT> {
    // Between the two stages, one a worker.
    thread_local!(static STAGE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
    let bc = ((request.options & BCPACK) >> 1) as u8;
    let zlib = request.options & ZLIB != 0;
    if bc == 0 {
        return inflate(source, out).map(drop);
    }
    if !zlib {
        return host::bcpack(bc, source, out);
    }
    STAGE.with_borrow_mut(|stage| {
        let size = request.intermediate_size as usize;
        if stage.len() < size {
            *stage = Vec::new();
            *stage = buffer(size)?;
        }
        let result = inflate(source, &mut stage[..size]).and_then(|n| host::bcpack(bc, &stage[..n], out));
        if stage.len() > KEPT {
            *stage = Vec::new();
        }
        result
    })
}

/// Inflates one zlib stream, checksum and all, and returns its length. One that ends short of `out`
/// passes; one that would run past it fails.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match decompress_slice(out, source, InflateConfig::default()) {
        (written, ReturnCode::Ok) => Ok(written.len()),
        _ => Err(INVALID_DATA),
    }
}

/// The memory being decoded into now, with each request's file offset: one entry a worker at most.
static WRITES: Mutex<Vec<(Range<usize>, u64)>> = Mutex::new(Vec::new());

/// Says that `span` is decoded into, until dropped.
pub struct Writing(usize);

impl Writing {
    pub fn new(span: Range<usize>, offset: u64) -> Writing {
        let start = span.start;
        locked(&WRITES).push((span, offset));
        Writing(start)
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        let mut writes = locked(&WRITES);
        if let Some(at) = writes.iter().position(|(span, _)| span.start == self.0) {
            writes.swap_remove(at);
        }
    }
}

/// Whether a packed decode writes into `[p, p + len)` now; `offset` gets its file offset. For the
/// pager, before it discards RAM.
///
/// # Safety
/// `offset` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn files_pc_decode_writes(p: *const c_void, len: u64, offset: *mut u64) -> bool {
    let asked = p.addr()..p.addr().saturating_add(len as usize);
    let hit = locked(&WRITES)
        .iter()
        .find(|(span, _)| len != 0 && span.start < asked.end && asked.start < span.end)
        .map(|(_, at)| *at);
    // SAFETY: the caller's.
    if let (Some(at), Some(offset)) = (hit, unsafe { offset.as_mut() }) {
        *offset = at;
    }
    hit.is_some()
}
