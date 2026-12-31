//! XGameUi: the profile card closes at once; text entry asks in a small dialog on a thread of its own,
//! so neither the caller nor the queue's worker waits for the player.
//!
//! OK completes the call with the typed text (UTF-8 with its NUL). Everything else, `XAsyncCancel`
//! too, completes it with E_ABORT, which the title takes as cancelled (FUN_143dae860).
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/xgameui.rs (GPL-3.0-or-later). From the
//! port's C: the dialog and its cancelling.

mod dialog;

use std::ffi::{CStr, c_char};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};

use super::{E_INVALIDARG, Handle, S_OK, note, put, take};
use crate::HRESULT;
use crate::xasync::{self, Pending, ProviderData, XAsyncBlock, op};
use crate::xgameruntime::{E_ABORT, E_FAIL};

static PROFILE: u8 = 0;
static TEXT: u8 = 0;

/// There is no profile to show.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XGameUiShowPlayerProfileCardAsync(
    block: *mut XAsyncBlock,
    _user: Handle,
    _target: u64,
) -> HRESULT {
    let name = c"XGameUiShowPlayerProfileCardAsync";
    note(name, "nothing to show");
    xasync::finished(block, &PROFILE, name, Ok(Vec::new()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XGameUiShowPlayerProfileCardResult(block: *mut XAsyncBlock) -> HRESULT {
    // SAFETY: the title's; there is no answer to copy.
    unsafe { take::<u8>(block, &PROFILE, 0, null_mut()) }
}

// `Entry::state`. It only closes the dialog: which result the call gets is the runtime's to decide.
const OPEN: u32 = 0;
/// XAsyncCancel came first.
const CANCELLED: u32 = 1;
/// The dialog closed first.
const DONE: u32 = 2;

/// Asks the player; the text ends with its NUL. None: dismissed.
type Ask = fn(&Entry) -> Option<Vec<u8>>;

/// Held by the async call until its cleanup, and by the dialog's thread: a cancelled call is cleaned
/// up while the dialog is still open.
#[cfg_attr(not(windows), allow(dead_code, reason = "only the Windows dialog reads the texts"))]
pub struct Entry {
    title: String,
    description: String,
    initial: String,
    /// In characters; 0: no limit.
    max_length: u32,
    ask: Ask,
    /// The dialog's window while it is open, else 0.
    dialog: AtomicUsize,
    state: AtomicU32,
    typed: OnceLock<Vec<u8>>,
}

impl Entry {
    #[cfg(any(windows, test))]
    pub fn is_open(&self) -> bool {
        self.state.load(SeqCst) == OPEN
    }

    fn claim(&self, state: u32) -> bool {
        self.state.compare_exchange(OPEN, state, SeqCst, SeqCst).is_ok()
    }

    /// The dialog's thread. A cancel may win at any point, and the title then frees its block: `call`
    /// takes no result after that and touches no block.
    fn run(&self, call: Pending) {
        let typed = (self.ask)(self);
        self.dialog.store(0, SeqCst);
        if !self.claim(DONE) {
            return;
        }
        match typed {
            Some(text) => call.complete(S_OK, self.typed.get_or_init(|| text).len()),
            None => call.complete(E_ABORT, 0),
        }
    }
}

unsafe extern "win64" fn provider(what: u32, data: *const ProviderData) -> HRESULT {
    // SAFETY: the runtime's, with the context `begin` gave it, which lives until the cleanup.
    let (data, entry) = unsafe { (&*data, &*(*data).context.cast_const().cast::<Entry>()) };
    match what {
        op::BEGIN => {
            let Some(call) = data.pending() else { return E_FAIL };
            // SAFETY: made by `Arc::into_raw`; the count of the call's own reference stays.
            let ours = unsafe { Arc::increment_strong_count(entry); Arc::from_raw(entry) };
            let thread = std::thread::Builder::new().name("text entry".into());
            if thread.spawn(move || ours.run(call)).is_ok() { S_OK } else { E_ABORT }
        }
        op::GET_RESULT => {
            let typed = entry.typed.get().map_or(&[][..], Vec::as_slice);
            // SAFETY: the runtime checked the buffer's size.
            unsafe { data.buffer.cast::<u8>().copy_from(typed.as_ptr(), typed.len()) };
            S_OK
        }
        op::CANCEL => {
            if entry.claim(CANCELLED) {
                dialog::close(entry.dialog.load(SeqCst));
            }
            S_OK
        }
        op::CLEANUP => {
            // SAFETY: the call's reference, given up once.
            drop(unsafe { Arc::from_raw(std::ptr::from_ref(entry)) });
            S_OK
        }
        _ => S_OK,
    }
}

fn begin(block: *mut XAsyncBlock, texts: [String; 3], max_length: u32, ask: Ask) -> HRESULT {
    let [title, description, initial] = texts;
    let entry = Arc::into_raw(Arc::new(Entry {
        title,
        description,
        initial,
        max_length,
        ask,
        dialog: AtomicUsize::new(0),
        state: AtomicU32::new(OPEN),
        typed: OnceLock::new(),
    }));
    // SAFETY: the title's block; the context is a reference the cleanup gives up.
    let hr = unsafe {
        xasync::begin(block, entry.cast_mut().cast(), &TEXT, c"XGameUiShowTextEntryAsync", provider)
    };
    if hr < 0 {
        // SAFETY: XAsyncBegin fails only before it calls the provider, so the reference is still ours.
        drop(unsafe { Arc::from_raw(entry) });
    }
    hr
}

/// # Safety
/// `text` is null or ends with a NUL.
unsafe fn text(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller's.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XGameUiShowTextEntryAsync(
    block: *mut XAsyncBlock,
    title: *const c_char,
    description: *const c_char,
    initial: *const c_char,
    _input_scope: u32,
    max_length: u32,
) -> HRESULT {
    note(c"XGameUiShowTextEntryAsync", "a dialog");
    // SAFETY: the title's strings.
    let texts = unsafe { [text(title), text(description), text(initial)] };
    begin(block, texts, max_length, dialog::ask)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XGameUiShowTextEntryResultSize(
    block: *mut XAsyncBlock,
    out: *mut u32,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut size = 0;
    // SAFETY: the title's block and pointer.
    unsafe {
        let hr = xasync::result_size(block, &mut size);
        if hr < 0 { hr } else { put(out, size as u32) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XGameUiShowTextEntryResult(
    block: *mut XAsyncBlock,
    size: u32,
    buffer: *mut u8,
    used: *mut u32,
) -> HRESULT {
    let mut written = 0;
    // SAFETY: the title's block, buffer and pointer.
    unsafe {
        let hr = xasync::result(block, &TEXT, size as usize, buffer.cast(), &mut written);
        if hr >= 0 && !used.is_null() {
            used.write(written as u32);
        }
        hr
    }
}

#[cfg(test)]
mod tests;
