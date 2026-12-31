//! The VRAM allocator wrapper: Rust types around the port's D3D12 buffer allocator
//! (src/memory/gpu_alloc_pc.c), so that the mistakes behind the recent GPU faults are type errors
//! in Rust and loud refusals at the C boundary, not NVIDIA Xid 31s.
//!
//! - [`addr`]: [`GpuVa`] / [`TitleVa`] / [`CpuPtr`] newtypes and checked u64 offset math. Only
//!   [`GpuVa`] reaches the GPU, and a number becomes one only through the ledger (r206/r210: a
//!   pager window A address handed to the GPU).
//! - [`ledger`]: every allocation made through the wrapper, its GPU pieces indexed by VA, live or
//!   freed-and-waiting; double and unknown frees, overlaps and reuse before the retire are
//!   reported.
//! - [`retire`]: [`Retired<T>`] and [`RetireQueue`]: freed memory comes back only through the
//!   fence gate (reuse before the GPU finished).
//! - The ledger also holds the port's other GPU memory (pager windows, tile and alias heaps, the
//!   transient and upload pools), who freed each piece, and the pieces it forgot, so that
//!   [`crate::track::explain`] names who made and who freed the memory at a faulting address.
//! - [`retire_ffi`]: the C boundary of [`RetireQueue`] for the port's other retire lists
//!   (src/memory/retire_rs_pc.h; notes/rust-port.md "Retire lists").
//! - [`list_pages`]: which upload page a recording list writes into, and when a page is written
//!   again; [`homes`]: which buffers share one GPU copy of pager RAM. Their C names
//!   (upload_ring_pc.h, gbuf_ram_pc.h) are in `list_pages_ffi` and `homes_ffi` (Windows only).
//! - `ffi` (Windows only): `pc_gpu_alloc_buffer` / `pc_gpu_free` (through their C shims, which
//!   keep the caller address the logs name) and the retire FIFO of gpu_alloc_pc.c.
//!
//! The D3D12 work itself stays in the C (CreateCommittedResource, blocks, own-buffer pool,
//! uploads): this wraps it, it does not replace it.

pub mod addr;
pub mod homes;
pub mod ledger;
pub mod list_pages;
pub mod retire;

#[cfg(windows)]
mod ffi;
#[cfg(windows)]
mod homes_ffi;
#[cfg(windows)]
mod list_pages_ffi;
pub mod retire_ffi;
pub mod staging_blocks;

pub use addr::{CpuPtr, GpuRange, GpuVa, TitleVa};
pub use ledger::{
    AllocKey, Allocation, Conflict, FreeError, Hit, Ledger, MemClass, Miss, NewAlloc, Owner, Piece,
    REGION_KEY, Role, State, TOMBS, Tomb, Window,
};
pub use retire::{Completed, FenceGate, Gate, Reclaimed, RetireQueue, RetireStamp, Retired};

/// The port's one translation of a number the title hands the GPU (A164: src/memory/addr_pc.h
/// `pc_title_gpu_va`): a GPU VA of ours as it is, a title address in a registered region or an
/// allocation's key range as its GPU twin, else `None` (no GPU memory behind it: pager window A,
/// a freed or wild number). The C does the lookups (its region table and allocator index are
/// C); the result is GPU memory by that lookup, so it is made a [`GpuVa`] here, in the allocator
/// module. Thread-safe.
#[cfg(windows)]
pub fn title_gpu_va(t: TitleVa) -> Option<GpuVa> {
    unsafe extern "C" {
        /// src/memory/addr_pc.h: `gpu_va_t pc_title_gpu_va(title_va_t)`. Both are structs of one
        /// uint64_t, passed and returned in one register as the u64 (Windows x64).
        fn pc_title_gpu_va(at: u64) -> u64;
    }
    // SAFETY: a lookup of a number; it reads only the port's own tables, under their locks.
    GpuVa::known(unsafe { pc_title_gpu_va(t.get()) })
}
