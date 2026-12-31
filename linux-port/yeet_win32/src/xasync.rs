//! XAsync: calls on a title's XAsyncBlock, whose provider works on the block's queue
//! (src/runtime/xtask_pc.h declares it for the C), and what the crate's own calls are made of:
//! [`start`] and [`finished`] with the matching *Result through [`result`].
//!
//! The title may free its block as soon as a call has completed. So a provider sees a block of the
//! runtime's own, and the title's is touched by the begin and by the one completion that wins, under the
//! call's lock; a completion that loses reads neither. A thread that completes a call from outside its
//! provider keeps the call itself ([`Pending`]), never a block.
//!
//! No lock is held while a provider or a completion routine runs.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/xasync.rs (GPL-3.0-or-later,
//! rust/pengvin/LICENSE); the changes are in rust/pengvin/PORT-CHANGES.md.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::HRESULT;
use crate::sys::locked as lock;
pub use crate::xgameruntime::E_NOT_SUFFICIENT_BUFFER;
use crate::xgameruntime::{E_ABORT, E_FAIL, E_ILLEGAL_METHOD_CALL, E_INVALIDARG, E_PENDING, S_OK, log, put};
use crate::xtask::{self, COMPLETION, Queue, QueueHandle, WORK};

pub type CompletionRoutine = unsafe extern "win64" fn(*mut XAsyncBlock);
pub type Provider = unsafe extern "win64" fn(u32, *const ProviderData) -> HRESULT;

#[repr(C)]
pub struct XAsyncBlock {
    queue: QueueHandle,
    context: *mut c_void,
    callback: Option<CompletionRoutine>,
    /// The runtime's: the call's id; its HRESULT (E_PENDING in flight), which stays once the call is
    /// gone; nothing; [`BLOCK_MAGIC`].
    internal: [usize; 4],
}

/// `XAsyncProviderData`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProviderData {
    pub block: *mut XAsyncBlock,
    pub buffer_size: usize,
    pub buffer: *mut c_void,
    pub context: *mut c_void,
}

const _: () = assert!(size_of::<XAsyncBlock>() == 0x38 && size_of::<ProviderData>() == 0x20);

/// `XAsyncOp`.
pub mod op {
    pub const BEGIN: u32 = 0;
    pub const DO_WORK: u32 = 1;
    pub const GET_RESULT: u32 = 2;
    pub const CANCEL: u32 = 3;
    pub const CLEANUP: u32 = 4;
}

const BLOCK_MAGIC: usize = 0x5841_5359_4E43_5F31;

/// # Safety
/// `block` is a block alive for as long as the words are used.
unsafe fn internal_words<'a>(block: *mut XAsyncBlock) -> &'a [AtomicUsize; 4] {
    // SAFETY: the caller's; the words are the runtime's alone and read and written atomically.
    unsafe { &*(&raw mut (*block).internal).cast() }
}

/// # Safety
/// As [`internal_words`].
unsafe fn mark(block: *mut XAsyncBlock, id: usize, status: HRESULT) {
    // SAFETY: the caller's.
    let [call, hr, _, magic] = unsafe { internal_words(block) };
    hr.store(status as u32 as usize, Ordering::Release);
    call.store(id, Ordering::Release);
    magic.store(BLOCK_MAGIC, Ordering::Release);
}

/// The result of the block's last call, which is gone; None if there was none.
///
/// # Safety
/// As [`internal_words`].
unsafe fn stored_status(block: *mut XAsyncBlock) -> Option<HRESULT> {
    // SAFETY: the caller's.
    let [_, hr, _, magic] = unsafe { internal_words(block) };
    (magic.load(Ordering::Acquire) == BLOCK_MAGIC).then(|| hr.load(Ordering::Acquire) as u32 as i32)
}

/// The blocks providers see. Never freed, and reused late: a provider that completes its call after the
/// cleanup finds a block without a call.
mod provider_blocks {
    use super::*;

    const REUSE_DELAY: usize = 1024;

    struct Free(VecDeque<*mut XAsyncBlock>);
    // SAFETY: blocks nobody uses.
    unsafe impl Send for Free {}

    static FREE: Mutex<Free> = Mutex::new(Free(VecDeque::new()));

    pub fn take(like: XAsyncBlock) -> *mut XAsyncBlock {
        let old = {
            let mut free = lock(&FREE);
            if free.0.len() > REUSE_DELAY { free.0.pop_front() } else { None }
        };
        let Some(block) = old else { return Box::into_raw(Box::new(like)) };
        // SAFETY: ours, and in no call.
        unsafe { block.write(like) };
        block
    }

    pub fn give_back(block: *mut XAsyncBlock) {
        // SAFETY: `take`'s; its call is over.
        unsafe { internal_words(block)[0].store(0, Ordering::Release) };
        lock(&FREE).0.push_back(block);
    }
}

struct State {
    /// E_PENDING until the call completes.
    status: HRESULT,
    size: usize,
    /// Provider calls running (Begin, DoWork, Cancel, GetResult): the cleanup waits for them.
    active: u32,
    completed: bool,
    /// The completion routine has returned.
    delivered: bool,
    result_taken: bool,
    cleanup_wanted: bool,
    cleanup_claimed: bool,
    cleaned_up: bool,
}

pub struct Call {
    /// Never reused, so a stale block reaches no other call.
    id: usize,
    /// The title's block; [`Call::complete`]'s winner is the last to touch it.
    user_block: *mut XAsyncBlock,
    /// What the provider gets, with the runtime's own block.
    data: ProviderData,
    provider: Provider,
    identity: usize,
    /// The block's queue. This keeps its memory, not a handle: the title closing its last one still
    /// terminates the queue.
    queue: Arc<Queue>,
    /// For a block that names no queue: the process queue, which may be replaced while the call runs.
    _process_queue: Option<xtask::Held>,
    state: Mutex<State>,
    finished: Condvar,
}

// SAFETY: the pointers are the title's and the provider's, whose rules allow any thread.
unsafe impl Send for Call {}
// SAFETY: as above.
unsafe impl Sync for Call {}

impl Drop for Call {
    fn drop(&mut self) {
        provider_blocks::give_back(self.data.block);
    }
}

/// Every call that is not both delivered and cleaned up, by id.
static CALLS: Mutex<BTreeMap<usize, Arc<Call>>> = Mutex::new(BTreeMap::new());

thread_local! {
    /// The call whose completion routine this thread is running.
    static DELIVERING: Cell<usize> = const { Cell::new(0) };
}

/// The block's call, while it has one.
///
/// # Safety
/// `block` is null or alive.
unsafe fn call_of(block: *mut XAsyncBlock) -> Option<Arc<Call>> {
    if block.is_null() {
        return None;
    }
    // SAFETY: the caller's.
    let [id, _, _, magic] = unsafe { internal_words(block) };
    if magic.load(Ordering::Acquire) != BLOCK_MAGIC {
        return None;
    }
    lock(&CALLS).get(&id.load(Ordering::Acquire)).cloned()
}

impl Call {
    fn tell(&self, op: u32) -> HRESULT {
        // SAFETY: the provider's own context, not cleaned up yet.
        unsafe { (self.provider)(op, &self.data) }
    }

    /// Holds the cleanup off for a provider call; false if the call is over.
    fn enter(&self) -> bool {
        let mut state = lock(&self.state);
        if state.completed || state.cleanup_wanted {
            return false;
        }
        state.active += 1;
        true
    }

    fn leave(&self) {
        lock(&self.state).active -= 1;
        self.clean_up_if_idle();
    }

    fn want_cleanup(&self) {
        lock(&self.state).cleanup_wanted = true;
        self.clean_up_if_idle();
    }

    /// Once, when it is wanted and no other provider call is running.
    fn clean_up_if_idle(&self) {
        {
            let mut state = lock(&self.state);
            if !state.cleanup_wanted || state.cleanup_claimed || state.active != 0 {
                return;
            }
            state.cleanup_claimed = true;
        }
        self.tell(op::CLEANUP);
        self.advance(|state| state.cleaned_up = true);
    }

    /// Forgets the call once it is delivered and cleaned up; its block keeps the status.
    fn advance(&self, step: impl FnOnce(&mut State)) {
        let over = {
            let mut state = lock(&self.state);
            step(&mut state);
            state.delivered && state.cleaned_up
        };
        if over {
            let gone = lock(&CALLS).remove(&self.id);
            drop(gone);
        }
    }

    /// The first result wins. Until it is set the title keeps its block, so the winner may use it; a loser
    /// has nothing to do with any block.
    fn complete(self: &Arc<Self>, result: HRESULT, size: usize) {
        if result == E_PENDING {
            return;
        }
        let (routine, cleanup) = {
            let mut state = lock(&self.state);
            if state.completed {
                return;
            }
            state.completed = true;
            state.status = result;
            state.size = if result >= 0 { size } else { 0 };
            // SAFETY: the title sees the result only under this lock, so its block is still there.
            let routine = unsafe {
                mark(self.user_block, self.id, result);
                (*self.user_block).callback
            };
            // SAFETY: the runtime's own block.
            unsafe { mark(self.data.block, self.id, result) };
            (routine, state.size == 0)
        };
        if cleanup {
            self.want_cleanup();
        }
        // It runs canceled too, so the title can free its block; here if the queue takes no more.
        if routine.is_some() {
            let call = Arc::clone(self);
            if self.queue.submit(COMPLETION, 0, move |_| call.deliver(routine)) >= 0 {
                return;
            }
        }
        self.deliver(routine);
    }

    fn deliver(&self, routine: Option<CompletionRoutine>) {
        if let Some(routine) = routine {
            let previous = DELIVERING.replace(self.id);
            // SAFETY: the title's routine, with its own block.
            unsafe { routine(self.user_block) };
            DELIVERING.set(previous);
        }
        self.advance(|state| {
            state.delivered = true;
            self.finished.notify_all();
        });
    }

    /// DoWork on the work port.
    fn work(self: &Arc<Self>, canceled: bool) {
        if !self.enter() {
            return;
        }
        let result = if canceled {
            self.tell(op::CANCEL);
            E_ABORT
        } else {
            self.tell(op::DO_WORK)
        };
        self.leave();
        // Nothing new when E_PENDING, or when the provider has completed.
        self.complete(result, 0);
    }
}

/// A call for another thread to complete, whatever became of it and its block meanwhile.
pub struct Pending(Arc<Call>);

impl Pending {
    /// The first result wins, a cancel's too.
    pub fn complete(&self, result: HRESULT, size: usize) {
        self.0.complete(result, size);
    }
}

impl ProviderData {
    /// The call this provider was told about.
    pub fn pending(&self) -> Option<Pending> {
        // SAFETY: the runtime's block, which is never freed.
        unsafe { call_of(self.block) }.map(Pending)
    }
}

// The API. Blocks are the title's: null or alive; `out` pointers null or writable.

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncBegin(
    block: *mut XAsyncBlock,
    context: *mut c_void,
    identity: *const c_void,
    name: *const c_char,
    provider: Option<Provider>,
) -> HRESULT {
    static NEXT_CALL_ID: AtomicUsize = AtomicUsize::new(1);
    let Some(provider) = provider.filter(|_| !block.is_null()) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title's block; the runtime's words may hold anything.
    let (handle, old) = unsafe { ((*block).queue, call_of(block)) };
    let process_queue = if handle.is_null() { xtask::hold_process_queue() } else { None };
    // The provider is told which queue it is.
    let (queue, handle) = match &process_queue {
        Some(held) => (Some(Arc::clone(held.queue())), held.handle()),
        None if handle.is_null() => (None, handle),
        None => (xtask::queue(handle), handle),
    };
    let Some(queue) = queue else {
        return E_INVALIDARG;
    };
    if let Some(old) = old {
        if !lock(&old.state).delivered {
            // SAFETY: the caller's name, null or a string.
            let name = if name.is_null() { c"?" } else { unsafe { CStr::from_ptr(name) } };
            log(&format!("XAsyncBegin({}): the block is still in use", name.to_string_lossy()));
            return E_INVALIDARG;
        }
        // Its result was never read.
        old.want_cleanup();
    }
    let id = NEXT_CALL_ID.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the title's block, and one of ours made like it.
    let own_block = unsafe {
        let own = provider_blocks::take(XAsyncBlock {
            queue: handle,
            context: (*block).context,
            callback: (*block).callback,
            internal: [0; 4],
        });
        mark(own, id, E_PENDING);
        own
    };
    let call = Arc::new(Call {
        id,
        user_block: block,
        data: ProviderData { block: own_block, buffer_size: 0, buffer: null_mut(), context },
        provider,
        identity: identity as usize,
        queue,
        _process_queue: process_queue,
        state: Mutex::new(State {
            status: E_PENDING,
            size: 0,
            active: 1, // the begin
            completed: false,
            delivered: false,
            result_taken: false,
            cleanup_wanted: false,
            cleanup_claimed: false,
            cleaned_up: false,
        }),
        finished: Condvar::new(),
    });
    lock(&CALLS).insert(id, Arc::clone(&call));
    // SAFETY: the title's block.
    unsafe { mark(block, id, E_PENDING) };
    let hr = call.tell(op::BEGIN);
    call.leave();
    if hr < 0 {
        call.complete(hr, 0);
    }
    S_OK
}

/// The work belongs to the call that scheduled it: when it runs, the block may hold another.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncSchedule(block: *mut XAsyncBlock, delay_ms: u32) -> HRESULT {
    // SAFETY: the caller's.
    let Some(call) = (unsafe { call_of(block) }) else {
        return E_INVALIDARG;
    };
    if lock(&call.state).completed {
        return E_ABORT;
    }
    let work = Arc::clone(&call);
    call.queue.submit(WORK, delay_ms, move |canceled| work.work(canceled))
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncComplete(block: *mut XAsyncBlock, result: HRESULT, size: usize) {
    // SAFETY: the caller's.
    if let Some(call) = unsafe { call_of(block) } {
        call.complete(result, size);
    }
}

/// A wait ends once the completion routine has returned, except inside that routine.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncGetStatus(block: *mut XAsyncBlock, wait: u8) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's.
    let Some(call) = (unsafe { call_of(block) }) else {
        // SAFETY: as above.
        return unsafe { stored_status(block) }.unwrap_or(S_OK);
    };
    let mut state = lock(&call.state);
    if wait != 0 && DELIVERING.get() != call.id {
        state = call.finished.wait_while(state, |state| !state.delivered).unwrap_or_else(|e| e.into_inner());
    }
    state.status
}

/// 0 bytes once the result is taken.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncGetResultSize(block: *mut XAsyncBlock, out: *mut usize) -> HRESULT {
    if block.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's.
    let (hr, size) = match unsafe { call_of(block) } {
        Some(call) => {
            let state = lock(&call.state);
            (state.status, if state.result_taken { 0 } else { state.size })
        }
        // SAFETY: as above.
        None => (unsafe { stored_status(block) }.unwrap_or(S_OK), 0),
    };
    // SAFETY: not null.
    unsafe { out.write(size) };
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncCancel(block: *mut XAsyncBlock) {
    // SAFETY: the caller's.
    if let Some(call) = unsafe { call_of(block) }
        && call.enter()
    {
        call.tell(op::CANCEL);
        call.leave();
        call.complete(E_ABORT, 0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncGetResult(
    block: *mut XAsyncBlock,
    identity: *const c_void,
    buffer_size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> HRESULT {
    // SAFETY: the caller's pointer; null is no error.
    unsafe { put(used, 0) };
    if block.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's.
    let Some(call) = (unsafe { call_of(block) }) else {
        // No result data, failed, or already read.
        // SAFETY: as above.
        return unsafe { stored_status(block) }.unwrap_or(E_INVALIDARG);
    };
    let size = {
        let mut state = lock(&call.state);
        let identity = identity as usize;
        if !state.completed {
            return E_PENDING;
        }
        // PC: unverified: a null identity on either side matches (the GDK compares exactly).
        if identity != 0 && call.identity != 0 && identity != call.identity {
            return E_INVALIDARG;
        }
        if state.status < 0 || state.size == 0 {
            return state.status;
        }
        if state.result_taken || state.cleanup_wanted {
            return E_ILLEGAL_METHOD_CALL;
        }
        if buffer.is_null() {
            return E_INVALIDARG;
        }
        if buffer_size < state.size {
            return E_NOT_SUFFICIENT_BUFFER;
        }
        state.result_taken = true;
        state.active += 1;
        state.size
    };
    let data = ProviderData { buffer_size, buffer, ..call.data };
    // SAFETY: the provider's own context, not cleaned up yet.
    let hr = unsafe { (call.provider)(op::GET_RESULT, &data) };
    if hr >= 0 {
        // SAFETY: as above.
        unsafe { put(used, size) };
    }
    call.leave();
    call.want_cleanup();
    hr
}

pub type RunWork = unsafe extern "win64" fn(*mut XAsyncBlock) -> HRESULT;

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XAsyncRun(block: *mut XAsyncBlock, work: Option<RunWork>) -> HRESULT {
    unsafe extern "win64" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime's data; the context is the `RunWork` below.
        unsafe {
            let data = &*data;
            match op {
                op::BEGIN => XAsyncSchedule(data.block, 0),
                op::DO_WORK => std::mem::transmute::<*mut c_void, RunWork>(data.context)(data.block),
                _ => S_OK,
            }
        }
    }
    let Some(work) = work else {
        return E_INVALIDARG;
    };
    let identity = XAsyncRun as *const c_void;
    // SAFETY: the caller's block.
    unsafe { XAsyncBegin(block, work as *mut c_void, identity, c"XAsyncRun".as_ptr(), Some(provider)) }
}

/// For the C's offline answers: [`finished`] with a copy of `data`.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn xtask_pc_begin_finished(
    block: *mut XAsyncBlock,
    identity: *const c_void,
    name: *const c_char,
    result: HRESULT,
    data: *const c_void,
    size: usize,
) -> HRESULT {
    let answer = if result < 0 {
        Err(result)
    } else if size == 0 {
        Ok(Vec::new())
    } else if data.is_null() {
        return E_INVALIDARG;
    } else {
        // SAFETY: the caller's `size` bytes.
        Ok(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) }.to_vec())
    };
    if result == E_PENDING {
        return E_INVALIDARG;
    }
    start_as(block, identity, name, None, move || answer)
}

// The crate's own calls.

/// Runs on the title's buffer after the copy, with the size of the answer.
pub type Fixup = unsafe fn(*mut u8, usize);

type Work = Box<dyn FnOnce() -> Result<Vec<u8>, HRESULT> + Send>;

/// What a *Result call hands back, once the work has made it.
struct Own {
    work: Mutex<Option<Work>>,
    answer: OnceLock<Vec<u8>>,
    fixup: Option<Fixup>,
}

/// The work runs on the block's work port, never inside this call (unless the port is Immediate): the
/// title sets its "in progress" flags after it (FUN_141dbc550).
pub fn start(
    block: *mut XAsyncBlock,
    identity: &'static u8,
    name: &'static CStr,
    fixup: Option<Fixup>,
    work: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    start_as(block, std::ptr::from_ref(identity).cast(), name.as_ptr(), fixup, work)
}

/// An operation that is decided already.
pub fn finished(
    block: *mut XAsyncBlock,
    identity: &'static u8,
    name: &'static CStr,
    answer: Result<Vec<u8>, HRESULT>,
) -> HRESULT {
    start(block, identity, name, None, move || answer)
}

fn start_as(
    block: *mut XAsyncBlock,
    identity: *const c_void,
    name: *const c_char,
    fixup: Option<Fixup>,
    work: impl FnOnce() -> Result<Vec<u8>, HRESULT> + Send + 'static,
) -> HRESULT {
    unsafe extern "win64" fn provider(op: u32, data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime's data; the context is the box below until the cleanup.
        let (data, own) = unsafe { (&*data, &*(*data).context.cast::<Own>()) };
        match op {
            // SAFETY: the runtime's block.
            op::BEGIN => return unsafe { XAsyncSchedule(data.block, 0) },
            op::DO_WORK => {
                let work = lock(&own.work).take();
                match work.map_or(Err(E_ABORT), |work| catch_unwind(AssertUnwindSafe(work)).unwrap_or(Err(E_FAIL))) {
                    Ok(bytes) => {
                        let size = own.answer.get_or_init(|| bytes).len();
                        // SAFETY: the runtime's block.
                        unsafe { XAsyncComplete(data.block, S_OK, size) };
                    }
                    Err(hr) => return hr,
                }
            }
            // SAFETY: the runtime checked the buffer's size.
            op::GET_RESULT => unsafe {
                let answer = own.answer.get().map_or(&[][..], Vec::as_slice);
                data.buffer.cast::<u8>().copy_from(answer.as_ptr(), answer.len());
                if let Some(fixup) = own.fixup {
                    fixup(data.buffer.cast(), answer.len());
                }
            },
            // SAFETY: the box below; nothing runs after the cleanup.
            op::CLEANUP => drop(unsafe { Box::from_raw(data.context.cast::<Own>()) }),
            // Work is short and is not interrupted.
            _ => {}
        }
        S_OK
    }
    let own = Own { work: Mutex::new(Some(Box::new(work))), answer: OnceLock::new(), fixup };
    let context = Box::into_raw(Box::new(own));
    // SAFETY: the title's block.
    let hr = unsafe { XAsyncBegin(block, context.cast(), identity, name, Some(provider)) };
    if hr < 0 {
        // SAFETY: XAsyncBegin fails only before it calls the provider, so the box is still ours.
        drop(unsafe { Box::from_raw(context) });
    }
    hr
}

/// An operation with a provider of its own. An error means the provider was not called.
///
/// # Safety
/// `block` is the title's; `context` is what the provider expects, until its cleanup.
pub unsafe fn begin(
    block: *mut XAsyncBlock,
    context: *mut c_void,
    identity: &'static u8,
    name: &'static CStr,
    provider: Provider,
) -> HRESULT {
    // SAFETY: the caller's.
    unsafe { XAsyncBegin(block, context, std::ptr::from_ref(identity).cast(), name.as_ptr(), Some(provider)) }
}

/// # Safety
/// `block` is null or the title's.
pub unsafe fn status(block: *mut XAsyncBlock) -> HRESULT {
    // SAFETY: the caller's.
    unsafe { XAsyncGetStatus(block, 0) }
}

/// # Safety
/// `block` is null or the title's, `size` null or writable.
pub unsafe fn result_size(block: *mut XAsyncBlock, size: *mut usize) -> HRESULT {
    // SAFETY: the caller's.
    unsafe { XAsyncGetResultSize(block, size) }
}

/// # Safety
/// `block` is the title's; `buffer` holds `size` bytes.
pub unsafe fn result(
    block: *mut XAsyncBlock,
    identity: &'static u8,
    size: usize,
    buffer: *mut c_void,
    used: *mut usize,
) -> HRESULT {
    // SAFETY: the caller's.
    unsafe { XAsyncGetResult(block, std::ptr::from_ref(identity).cast(), size, buffer, used) }
}

#[cfg(test)]
mod tests;
