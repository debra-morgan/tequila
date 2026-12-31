//! XNetworking as an object of the runtime, for the title's XCurl on Linux: it asks for it by name at
//! `curl_global_init`. The machine is offline. The answers are those of the port's C
//! (src/runtime-extras/runtime_extras_pc.c), but for the certificate check: there Schannel has made
//! it, here nobody has, so it fails.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/xnetworking.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::{self, ThreadId};

use crate::HRESULT;
use crate::sys::locked;
use crate::xasync::{self, XAsyncBlock, XAsyncGetResult, XAsyncGetResultSize};
use crate::xgameruntime::{
    E_INVALIDARG, Guid, Methods, NOT_SUPPORTED, Object, This, add_ref, missing, put, query_interface,
};
use crate::xtask::{self, COMPLETION, QueueHandle};

pub const PROVIDER: Guid =
    Guid { data1: 0x37e5_6907, data2: 0x2f10, data3: 0x41e8, data4: [0xb7, 0x2f, 0x36, 0xed, 0xb1, 0x85, 0x33, 0x1a] };

/// As the title's DLLs (2026) ask for it.
pub const IID_2026: Guid =
    Guid { data1: 0xbf23_46b2, data2: 0x39af, data3: 0x4658, data4: [0xb5, 0xea, 0x44, 0x71, 0x3c, 0x7e, 0x83, 0xb3] };

pub static OBJECT: Object = Object::new(&VTABLE);

/// ERROR_NETWORK_UNREACHABLE.
const UNREACHABLE: HRESULT = 0x8007_04CF_u32 as i32;

const UDP_PORT: u16 = 3074;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ConnectivityHint {
    level: u32,
    cost: u32,
    interface_type: u32,
    initialized: bool,
    approaching_data_limit: bool,
    over_data_limit: bool,
    roaming: bool,
}

/// Initialized, no connectivity (level 1), cost unknown (0).
const OFFLINE: ConnectivityHint = ConnectivityHint {
    level: 1,
    cost: 0,
    interface_type: 0,
    initialized: true,
    approaching_data_limit: false,
    over_data_limit: false,
    roaming: false,
};

unsafe extern "win64" fn udp_port(_: This, out: *mut u16) -> HRESULT {
    // SAFETY: the caller's pointer.
    unsafe { put(out, UDP_PORT) }
}

/// Tells our port queries apart from other calls on the same block.
static PORT: u8 = 0;

extern "win64" fn udp_port_async(_: This, block: *mut XAsyncBlock) -> HRESULT {
    let name = c"XNetworkingQueryPreferredLocalUdpMultiplayerPortAsync";
    xasync::finished(block, &PORT, name, Ok(UDP_PORT.to_le_bytes().to_vec()))
}

unsafe extern "win64" fn udp_port_result(_: This, block: *mut XAsyncBlock, out: *mut u16) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's block, and room for a port.
    unsafe { XAsyncGetResult(block, &raw const PORT as *const c_void, 2, out.cast(), std::ptr::null_mut()) }
}

static SECURITY: u8 = 0;

/// For a URL of either character type: the console's settings for it exist nowhere here.
extern "win64" fn security_info_async(_: This, url: *const c_void, block: *mut XAsyncBlock) -> HRESULT {
    if url.is_null() {
        return E_INVALIDARG;
    }
    xasync::finished(block, &SECURITY, c"XNetworkingQuerySecurityInformationForUrlAsync", Err(NOT_SUPPORTED))
}

unsafe extern "win64" fn security_info_size(_: This, block: *mut XAsyncBlock, out: *mut usize) -> HRESULT {
    // SAFETY: the caller's.
    unsafe { XAsyncGetResultSize(block, out) }
}

/// There is never any, so `info` is null.
unsafe extern "win64" fn security_info_result(
    _: This,
    block: *mut XAsyncBlock,
    size: usize,
    used: *mut usize,
    buffer: *mut u8,
    info: *mut *const c_void,
) -> HRESULT {
    // SAFETY: the caller's pointers, null or writable.
    unsafe {
        put(info, std::ptr::null());
        XAsyncGetResult(block, &raw const SECURITY as *const c_void, size, buffer.cast(), used)
    }
}

/// Nobody has checked the certificate.
extern "win64" fn verify_certificate(_: This, _request: *mut c_void, _info: *const c_void) -> HRESULT {
    UNREACHABLE
}

unsafe extern "win64" fn connectivity_hint(_: This, out: *mut ConnectivityHint) -> HRESULT {
    // SAFETY: the caller's pointer.
    unsafe { put(out, OFFLINE) }
}

static TOKENS: AtomicU64 = AtomicU64::new(0);

type HintChanged = unsafe extern "win64" fn(*mut c_void, *const ConnectivityHint);

/// A connectivity callback until its unregister.
#[derive(Default)]
struct Registration {
    gone: bool,
    /// The thread its callback is running on.
    running: Option<ThreadId>,
}

static REGISTRATIONS: Mutex<BTreeMap<u64, Registration>> = Mutex::new(BTreeMap::new());
static RETURNED: Condvar = Condvar::new();

/// The hint never changes, but whoever registers is told it once, on `queue`: XCurl starts no transfer
/// before that call.
unsafe extern "win64" fn register_hint(
    _: This,
    queue: QueueHandle,
    context: *mut c_void,
    callback: Option<HintChanged>,
    token: *mut u64,
) -> HRESULT {
    let (Some(callback), Some(queue), false) = (callback, xtask::queue(queue), token.is_null()) else {
        return E_INVALIDARG;
    };
    let new = TOKENS.fetch_add(1, Ordering::Relaxed) + 1;
    locked(&REGISTRATIONS).insert(new, Registration::default());
    // SAFETY: not null; the caller's promise.
    unsafe { token.write(new) };
    let context = context as usize;
    let hr = queue.submit(COMPLETION, 0, move |canceled| {
        {
            let mut all = locked(&REGISTRATIONS);
            match all.get_mut(&new) {
                Some(this) if !canceled => this.running = Some(thread::current().id()),
                _ => return,
            }
        }
        // SAFETY: the title's callback and its context, there until the unregister.
        unsafe { callback(context as *mut c_void, &OFFLINE) };
        let mut all = locked(&REGISTRATIONS);
        if let Some(this) = all.get_mut(&new) {
            this.running = None;
            if this.gone {
                all.remove(&new);
            }
        }
        RETURNED.notify_all();
    });
    if hr < 0 {
        locked(&REGISTRATIONS).remove(&new);
    }
    hr
}

/// With `wait`, a callback under way on another thread has returned afterwards.
extern "win64" fn unregister_hint(_: This, token: u64, wait: bool) -> bool {
    let mut all = locked(&REGISTRATIONS);
    match all.get_mut(&token) {
        None | Some(Registration { gone: true, .. }) => return false,
        Some(this) if this.running.is_some() => this.gone = true,
        Some(_) => _ = all.remove(&token),
    }
    let me = thread::current().id();
    let busy = |all: &mut BTreeMap<u64, Registration>| {
        all.get(&token).is_some_and(|this| this.running.is_some_and(|thread| thread != me))
    };
    if wait {
        drop(RETURNED.wait_while(all, busy));
    }
    true
}

/// The preferred port never changes, so its callback is never called.
unsafe extern "win64" fn register_port(
    _: This,
    _queue: QueueHandle,
    _context: *mut c_void,
    callback: *const c_void,
    token: *mut u64,
) -> HRESULT {
    if callback.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's pointer.
    unsafe { put(token, TOKENS.fetch_add(1, Ordering::Relaxed) + 1) }
}

extern "win64" fn unregister_port(_: This, token: u64, _wait: bool) -> bool {
    token != 0 && token <= TOKENS.load(Ordering::Relaxed)
}

static VTABLE: Methods<29> = Methods([
    query_interface as *const (),
    add_ref as *const (),
    add_ref as *const (),
    udp_port as *const (),             // 0x18
    udp_port_async as *const (),       // 0x20
    udp_port_result as *const (),      // 0x28
    register_port as *const (),        // 0x30 port changed
    unregister_port as *const (),      // 0x38
    security_info_async as *const (),  // 0x40
    security_info_size as *const (),   // 0x48
    security_info_result as *const (), // 0x50
    security_info_async as *const (),  // 0x58 utf-16
    security_info_size as *const (),   // 0x60
    security_info_result as *const (), // 0x68
    verify_certificate as *const (),   // 0x70
    connectivity_hint as *const (),    // 0x78
    register_hint as *const (),        // 0x80 hint changed
    unregister_hint as *const (),      // 0x88
    missing::<18> as *const (),
    missing::<19> as *const (),
    missing::<20> as *const (),
    missing::<21> as *const (),
    missing::<22> as *const (),
    missing::<23> as *const (),
    missing::<24> as *const (),
    missing::<25> as *const (),
    missing::<26> as *const (),
    missing::<27> as *const (),
    missing::<28> as *const (),
]);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xtask::tests::{MANUAL, create};
    use crate::xtask::{XTaskQueueCloseHandle, XTaskQueueDispatch};

    #[test]
    fn the_network_is_down_and_no_certificate_is_good() {
        let mut hint = ConnectivityHint { level: 9, ..OFFLINE };
        // SAFETY: a live local.
        assert_eq!((unsafe { connectivity_hint(&OBJECT, &mut hint) }, hint), (0, OFFLINE));
        assert!(verify_certificate(&OBJECT, std::ptr::dangling_mut(), std::ptr::dangling()) < 0);

        let (mut block, mut port) = (XAsyncBlock::new(), 0u16);
        assert_eq!(udp_port_async(&OBJECT, &mut block), 0);
        // SAFETY: a live block and local.
        assert_eq!((unsafe { udp_port_result(&OBJECT, &mut block, &mut port) }, port), (0, UDP_PORT));
        assert_eq!(security_info_async(&OBJECT, std::ptr::dangling(), &mut block), 0);
        assert_eq!(block.wait(), NOT_SUPPORTED);
    }

    #[test]
    fn a_connectivity_callback_hears_the_hint_once_unless_unregistered() {
        unsafe extern "win64" fn changed(context: *mut c_void, hint: *const ConnectivityHint) {
            // SAFETY: the test's local and the runtime's hint.
            unsafe { (*context.cast::<Vec<ConnectivityHint>>()).push(*hint) };
        }
        let queue = create(MANUAL, MANUAL);
        let (mut heard, mut tokens) = (Vec::<ConnectivityHint>::new(), [0u64; 2]);
        let context = (&raw mut heard).cast();
        for token in &mut tokens {
            // SAFETY: live locals; the callback has its type.
            assert_eq!(unsafe { register_hint(&OBJECT, queue, context, Some(changed), token) }, 0);
        }
        assert!(unregister_hint(&OBJECT, tokens[0], true));
        while XTaskQueueDispatch(queue, COMPLETION, 0) {}
        assert!(unregister_hint(&OBJECT, tokens[1], true) && !unregister_hint(&OBJECT, tokens[1], true));
        XTaskQueueCloseHandle(queue);
        // SAFETY: written by the callback, which is over.
        assert_eq!(unsafe { &*context.cast::<Vec<ConnectivityHint>>() }, &[OFFLINE]);
    }
}
