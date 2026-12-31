//! XUser, XStore and XGameUi for an offline PC with one player (notes/online.md). Nothing here opens
//! a connection, and nothing can be bought.
//!
//! The title's thunks (src/online/1455d*.c, 1455e*.c) call the `online_pc_` functions; their C
//! prototypes are in src/online/online_pc.h.
//!
//! From PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/{xuser,xstore,xgameui,xgameruntime}.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

mod store;
mod ui;
mod user;

use std::ffi::{CStr, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::HRESULT;
use crate::sys::{self, locked};
use crate::xasync::{self, XAsyncBlock};
use crate::xgameruntime::{E_INVALIDARG, S_OK, put, put_string};

/// The runtime's fixed handles and call identities: only their addresses mean anything.
type Handle = *const c_void;

fn handle(of: &'static u8) -> Handle {
    std::ptr::from_ref(of).cast()
}

/// Logs the first call of each function; `name` starts the line.
fn note(name: &CStr, answer: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let name = name.to_string_lossy();
    let mut said = locked(&SAID);
    if !said.iter().any(|s| *s == name) {
        sys::log(&format!("online: {name}: {answer}"));
        said.push(name.into_owned());
    }
}

/// Takes the answer of an async call, which is a `T`.
///
/// # Safety
/// `block` is the title's, `out` null or room for `count` of `T`.
unsafe fn take<T>(block: *mut XAsyncBlock, identity: &'static u8, count: usize, out: *mut T) -> HRESULT {
    let size = count * size_of::<T>();
    if out.is_null() && size != 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's.
    unsafe { xasync::result(block, identity, size, out.cast(), std::ptr::null_mut()) }
}

/// The answer that is one handle.
fn handle_bytes(of: &'static u8) -> Vec<u8> {
    (handle(of) as usize).to_ne_bytes().to_vec()
}

/// A registration for an event that never comes.
///
/// # Safety
/// `out` is null or writable.
unsafe fn register(out: *mut u64) -> HRESULT {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's.
    unsafe { put(out, NEXT.fetch_add(1, Ordering::Relaxed)) }
}

#[cfg(test)]
mod tests;
