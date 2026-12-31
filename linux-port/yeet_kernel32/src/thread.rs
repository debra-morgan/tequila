//! Threads, and what each keeps for itself (Tls, Fls).
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/thread.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use yeet_loader::thread::{last_error, set_last_error};

use crate::linux::clock::Deadline;
use crate::linux::futex;
use crate::schedule::{self, PROCESSOR_NUMBER};
use crate::sync::{
    BOOL, CURRENT_PROCESS_HANDLE, CURRENT_THREAD_HANDLE, CloseHandle, FALSE, HANDLE, HandleEntry,
    TRUE, WaitableObject, abandon_current_thread_mutexes, insert_handle, lookup_thread_handle,
};
use crate::winerror::{
    ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_NOT_ENOUGH_MEMORY, ERROR_SUCCESS,
};
use crate::{fail, guard, locked, put, reading, require, writing};

pub const CREATE_SUSPENDED: u32 = 0x0000_0004;
pub const STACK_SIZE_PARAM_IS_A_RESERVATION: u32 = 0x0001_0000;
pub const STILL_ACTIVE: u32 = 259;

pub const TLS_OUT_OF_INDEXES: u32 = 0xFFFF_FFFF;
pub const FLS_OUT_OF_INDEXES: u32 = 0xFFFF_FFFF;

pub type LPTHREAD_START_ROUTINE = Option<unsafe extern "win64" fn(*mut c_void) -> u32>;
pub type PFLS_CALLBACK_FUNCTION = Option<unsafe extern "win64" fn(*mut c_void)>;

thread_local! {
    static CACHED_TID: Cell<u32> = const { Cell::new(0) };
    static EXIT_FRAME_CTX: Cell<*mut ExitFrame> = const { Cell::new(ptr::null_mut()) };
}

#[repr(C)]
#[derive(Default)]
struct ExitFrame {
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    rsp: u64,
    rip: u64,
    mxcsr: u32,
    fcw: u16,
    _pad: u16,
}

core::arch::global_asm!(
    ".text",
    ".globl yeet_kernel32_thread_enter",
    ".hidden yeet_kernel32_thread_enter",
    ".type yeet_kernel32_thread_enter, @function",
    "yeet_kernel32_thread_enter:",
    // CFI so a stack dump walks through this frame; only the `sub`/`add` of rsp changes it.
    ".cfi_startproc",
    // SysV ABI: rdi = start_fn (extern \"win64\"), rsi = param, rdx = *mut ExitFrame
    "mov [rdx + 0],  rbx",
    "mov [rdx + 8],  rbp",
    "mov [rdx + 16], r12",
    "mov [rdx + 24], r13",
    "mov [rdx + 32], r14",
    "mov [rdx + 40], r15",
    "mov [rdx + 48], rsp",
    "lea rax, [rip + .Lyeet_kernel32_thread_enter_ret]",
    "mov [rdx + 56], rax",
    "stmxcsr dword ptr [rdx + 64]",
    "fnstcw word ptr [rdx + 68]",
    // Entry rsp % 16 == 8; subtract 40 -> 16-byte aligned + 32-byte Win64 shadow space.
    "sub rsp, 40",
    ".cfi_adjust_cfa_offset 40",
    "mov rcx, rsi",
    "call rdi",
    "add rsp, 40",
    ".cfi_adjust_cfa_offset -40",
    // `ExitThread` jumps here with rsp as it was at entry: the same CFA offset as after the `add`.
    ".Lyeet_kernel32_thread_enter_ret:",
    "ret",
    ".cfi_endproc",
    ".size yeet_kernel32_thread_enter, . - yeet_kernel32_thread_enter",
    ".globl yeet_kernel32_thread_exit",
    ".hidden yeet_kernel32_thread_exit",
    ".type yeet_kernel32_thread_exit, @function",
    "yeet_kernel32_thread_exit:",
    // SysV ABI: rdi = *const ExitFrame, esi = exit_code (u32)
    "mov eax, esi",
    "ldmxcsr dword ptr [rdi + 64]",
    "fldcw word ptr [rdi + 68]",
    "mov rbx, [rdi + 0]",
    "mov rbp, [rdi + 8]",
    "mov r12, [rdi + 16]",
    "mov r13, [rdi + 24]",
    "mov r14, [rdi + 32]",
    "mov r15, [rdi + 40]",
    "mov rsp, [rdi + 48]",
    "jmp qword ptr [rdi + 56]",
    ".size yeet_kernel32_thread_exit, . - yeet_kernel32_thread_exit",
);

unsafe extern "C" {
    fn yeet_kernel32_thread_enter(
        start_fn: unsafe extern "win64" fn(*mut c_void) -> u32,
        param: *mut c_void,
        frame: *mut ExitFrame,
    ) -> u32;
    fn yeet_kernel32_thread_exit(frame: *const ExitFrame, exit_code: u32) -> !;
}

#[inline(never)]
unsafe fn run_start_catching_exit(
    start_fn: unsafe extern "win64" fn(*mut c_void) -> u32,
    param: *mut c_void,
) -> u32 {
    let mut frame = ExitFrame::default();
    // A landing pad inside another (title code that runs a closure through
    // [`run_catching_exit`]) gives the outer one back when it is done.
    let outer = EXIT_FRAME_CTX.with(|c| c.replace(&mut frame as *mut ExitFrame));
    // SAFETY: `frame` lives on this stack frame for the entire call; the
    // trampoline returns normally either when `start_fn` returns or when
    // `ExitThread` jumps through `yeet_kernel32_thread_exit`.
    let code = unsafe { yeet_kernel32_thread_enter(start_fn, param, &mut frame) };
    EXIT_FRAME_CTX.with(|c| c.set(outer));
    code
}

/// What `ExitThread` jumps over is not dropped: `f`'s captures and the frames between leak.
pub fn run_catching_exit<F, T>(f: F) -> Result<T, u32>
where
    F: FnOnce() -> T,
{
    struct Call<F, T> {
        f: Option<F>,
        returned: Option<std::thread::Result<T>>,
    }
    unsafe extern "win64" fn run<F: FnOnce() -> T, T>(param: *mut c_void) -> u32 {
        // SAFETY: `param` is the `Call<F, T>` below, alive for the whole
        // trampoline call.
        let call = unsafe { &mut *param.cast::<Call<F, T>>() };
        if let Some(f) = call.f.take() {
            call.returned = Some(catch_unwind(AssertUnwindSafe(f)));
        }
        0
    }
    let mut call = Call {
        f: Some(f),
        returned: None,
    };
    // SAFETY: `call` outlives the trampoline call, and `run::<F, T>` reads it
    // as the type it is.
    let code = unsafe { run_start_catching_exit(run::<F, T>, (&raw mut call).cast()) };
    match call.returned {
        Some(Ok(value)) => Ok(value),
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => Err(code),
    }
}

/// Starts a thread of this process. Nothing of the title runs on it before [`ThreadLife::enter`].
pub(crate) fn start(name: &str, stack: usize, f: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let mut builder = std::thread::Builder::new().name(name.to_owned());
    if stack > 0 {
        builder = builder.stack_size(stack);
    }
    builder.spawn(f).map(drop)
}

/// A thread that may run the title's code, as `CreateThread`'s do: it has a TEB, `ExitThread` ends
/// it (the `Err` is its exit code), and its end runs the Fls callbacks and abandons its mutexes.
/// `stack` 0 is std's default.
pub fn spawn_title_thread<F, T>(
    name: &str,
    stack: usize,
    f: F,
) -> std::io::Result<std::thread::JoinHandle<Result<T, u32>>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let mut builder = std::thread::Builder::new().name(name.to_owned());
    if stack > 0 {
        builder = builder.stack_size(stack);
    }
    builder.spawn(move || {
        let mut life = ThreadLife::enter();
        let ran = run_catching_exit(f);
        if let Err(code) = ran {
            life.exit_code = code;
        }
        ran
    })
}

/// The calling thread as one that runs the title's code, until this is dropped.
pub(crate) struct ThreadLife {
    pub(crate) exit_code: u32,
}

impl ThreadLife {
    pub(crate) fn enter() -> Self {
        yeet_loader::thread::enter();
        Self { exit_code: 0 }
    }
}

impl Drop for ThreadLife {
    fn drop(&mut self) {
        retire_current_thread(self.exit_code);
    }
}

pub(crate) struct ThreadObj {
    pub(crate) tid: AtomicU32,
    /// How often `ResumeThread` must be called before the thread goes on.
    pub(crate) suspended: AtomicU32,
    pub(crate) waitable: Arc<WaitableObject>,
    startup_ready: AtomicU32,
    pub(crate) apc: crate::apc::ApcQueue,
    /// `THREAD_PRIORITY_*`.
    pub(crate) priority: AtomicI32,
    pub(crate) ideal_processor: Mutex<PROCESSOR_NUMBER>,
}

impl ThreadObj {
    fn new(suspended: u32) -> Self {
        Self {
            tid: AtomicU32::new(0),
            suspended: AtomicU32::new(suspended),
            waitable: Arc::new(WaitableObject::thread()),
            startup_ready: AtomicU32::new(0),
            apc: crate::apc::ApcQueue::new(),
            priority: AtomicI32::new(0),
            ideal_processor: Mutex::default(),
        }
    }

    fn adopt_current(&self) -> u32 {
        let tid = GetCurrentThreadId();
        self.tid.store(tid, Ordering::Release);
        tid
    }

    pub(crate) fn exited(&self) -> bool {
        self.waitable.thread_exit_code().is_some()
    }

    pub(crate) fn wait_resumed(&self) {
        futex_wait_while(&self.suspended, |c| c != 0);
    }

    fn signal_exit(&self, exit_code: u32) {
        self.waitable.signal_thread_exit(exit_code);
    }
}

fn futex_wait_while(word: &AtomicU32, mut keep: impl FnMut(u32) -> bool) -> u32 {
    loop {
        let value = word.load(Ordering::Acquire);
        if !keep(value) {
            return value;
        }
        let _ = futex::wait(word, value, Deadline::Never);
    }
}

static THREADS_BY_TID: LazyLock<RwLock<HashMap<u32, Arc<ThreadObj>>>> =
    LazyLock::new(Default::default);

fn thread_by_tid(tid: u32) -> Option<Arc<ThreadObj>> {
    reading(&THREADS_BY_TID).get(&tid).cloned()
}

pub(crate) fn current_thread_object() -> Arc<ThreadObj> {
    let tid = GetCurrentThreadId();
    if let Some(obj) = thread_by_tid(tid) {
        return obj;
    }
    let obj = Arc::new(ThreadObj::new(0));
    obj.adopt_current();
    obj.startup_ready.store(1, Ordering::Release);
    Arc::clone(writing(&THREADS_BY_TID).entry(tid).or_insert(obj))
}

pub(crate) fn resolve_thread_obj(hThread: HANDLE) -> Option<Arc<ThreadObj>> {
    if hThread == CURRENT_THREAD_HANDLE {
        Some(current_thread_object())
    } else {
        lookup_thread_handle(hThread)
    }
}

pub(crate) fn live_thread_obj(hThread: HANDLE) -> Option<Arc<ThreadObj>> {
    resolve_thread_obj(hThread).filter(|obj| !obj.exited())
}

pub extern "win64" fn GetCurrentProcess() -> HANDLE {
    CURRENT_PROCESS_HANDLE
}

pub extern "win64" fn GetCurrentProcessId() -> u32 {
    std::process::id()
}

pub extern "win64" fn GetProcessId(Process: HANDLE) -> u32 {
    if Process == CURRENT_PROCESS_HANDLE {
        GetCurrentProcessId()
    } else {
        fail(ERROR_INVALID_HANDLE, 0)
    }
}

pub extern "win64" fn GetCurrentThread() -> HANDLE {
    CURRENT_THREAD_HANDLE
}

pub extern "win64" fn GetCurrentThreadId() -> u32 {
    CACHED_TID.with(|cell| {
        let cached = cell.get();
        if cached != 0 {
            return cached;
        }
        let tid = crate::linux::tid();
        cell.set(tid);
        tid
    })
}

pub extern "win64" fn GetThreadId(Thread: HANDLE) -> u32 {
    if Thread == CURRENT_THREAD_HANDLE {
        return GetCurrentThreadId();
    }
    match lookup_thread_handle(Thread) {
        Some(t) => t.tid.load(Ordering::Acquire),
        None => fail(ERROR_INVALID_HANDLE, 0),
    }
}

pub extern "win64" fn OpenThread(
    _dwDesiredAccess: u32,
    _bInheritHandle: BOOL,
    dwThreadId: u32,
) -> HANDLE {
    guard(ptr::null_mut(), || {
        let obj = if dwThreadId == GetCurrentThreadId() {
            Some(current_thread_object())
        } else {
            thread_by_tid(dwThreadId)
        };
        let obj = obj.ok_or(ERROR_INVALID_PARAMETER)?;
        insert_handle(HandleEntry::Thread(obj)).ok_or(ERROR_NOT_ENOUGH_MEMORY)
    })
}

fn current_stack_limits() -> (usize, usize) {
    yeet_loader::stack().map_or((0, 0), |stack| (stack.start, stack.end))
}

/// # Safety
///
/// `LowLimit` and `HighLimit` must be writable (or null, in which case that
/// output is skipped).
pub unsafe extern "win64" fn GetCurrentThreadStackLimits(
    LowLimit: *mut usize,
    HighLimit: *mut usize,
) {
    let (low, high) = current_stack_limits();
    // SAFETY: caller guarantees `LowLimit` is writable.
    unsafe { put(LowLimit, low) };
    // SAFETY: caller guarantees `HighLimit` is writable.
    unsafe { put(HighLimit, high) };
}

const STACK_RESERVE_GRANULARITY: usize = 64 * 1024;
const STACK_COMMIT_RESERVE_ROUNDING: usize = 1024 * 1024;
const UNSET_DEFAULT_STACK_RESERVE: usize = 2 * 1024 * 1024;
/// No thread gets less than this, whatever it asks for: Wine's floor
/// (`virtual_alloc_thread_stack`, dlls/ntdll/unix/virtual.c). See
/// [`stack_reserve_for`].
const STACK_RESERVE_FLOOR: usize = 1024 * 1024;

static DEFAULT_STACK_RESERVE: AtomicUsize = AtomicUsize::new(0);

pub fn set_default_stack_reserve(bytes: usize) {
    let rounded = bytes
        .checked_next_multiple_of(STACK_RESERVE_GRANULARITY)
        .unwrap_or(usize::MAX & !(STACK_RESERVE_GRANULARITY - 1));
    DEFAULT_STACK_RESERVE.store(rounded, Ordering::Release);
}

pub fn default_stack_reserve() -> usize {
    match DEFAULT_STACK_RESERVE.load(Ordering::Acquire) {
        0 => UNSET_DEFAULT_STACK_RESERVE,
        n => n,
    }
}

/// Windows' stack reserve rule (a commit at or above the default becomes a 1 MiB-rounded reserve,
/// then 64 KiB rounding), plus Wine's 1 MiB floor ([`STACK_RESERVE_FLOOR`]): HLE and Vulkan driver code run on these threads.
fn stack_reserve_for(dw_stack_size: usize, flags: u32, default_reserve: usize) -> Option<usize> {
    let reserve = if flags & STACK_SIZE_PARAM_IS_A_RESERVATION != 0 && dw_stack_size != 0 {
        dw_stack_size
    } else if dw_stack_size >= default_reserve {
        dw_stack_size.checked_next_multiple_of(STACK_COMMIT_RESERVE_ROUNDING)?
    } else {
        default_reserve
    };
    reserve
        .checked_next_multiple_of(STACK_RESERVE_GRANULARITY)
        .map(|r| r.max(STACK_RESERVE_FLOOR))
}

/// # Safety
///
/// `lpStartAddress` must be a valid callable `win64` thread entrypoint,
/// `lpParameter` must remain valid as required by that entrypoint, and
/// `lpThreadId` (if non-null) must be writable.
pub unsafe extern "win64" fn CreateThread(
    _lpThreadAttributes: *const c_void,
    dwStackSize: usize,
    lpStartAddress: LPTHREAD_START_ROUTINE,
    lpParameter: *mut c_void,
    dwCreationFlags: u32,
    lpThreadId: *mut u32,
) -> HANDLE {
    let mut attempt = 0u32;
    loop {
        // SAFETY: forwarding the caller's arguments.
        let handle = unsafe {
            create_thread_with(
                dwStackSize,
                lpStartAddress,
                lpParameter,
                dwCreationFlags,
                lpThreadId,
            )
        };
        if !handle.is_null() {
            return handle;
        }
        let error = last_error();
        if error != ERROR_NOT_ENOUGH_MEMORY || attempt >= 2 {
            if attempt > 0 || error == ERROR_NOT_ENOUGH_MEMORY {
                tracing::error!(
                    error,
                    stack = dwStackSize,
                    attempt,
                    "CreateThread: the title's thread could not be started"
                );
            }
            return handle;
        }
        attempt += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// # Safety
///
/// Same requirements as [`CreateThread`].
unsafe fn create_thread_with(
    dwStackSize: usize,
    lpStartAddress: LPTHREAD_START_ROUTINE,
    lpParameter: *mut c_void,
    dwCreationFlags: u32,
    lpThreadId: *mut u32,
) -> HANDLE {
    guard(ptr::null_mut(), || {
        let start_fn = lpStartAddress.ok_or(ERROR_INVALID_PARAMETER)?;
        let stack = stack_reserve_for(dwStackSize, dwCreationFlags, default_stack_reserve())
            .ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        let suspended = (dwCreationFlags & CREATE_SUSPENDED) != 0;
        let obj = Arc::new(ThreadObj::new(u32::from(suspended)));
        let handle =
            insert_handle(HandleEntry::Thread(Arc::clone(&obj))).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        let param_raw = lpParameter as usize;
        let child_obj = Arc::clone(&obj);
        let spawned = start("title thread", stack, move || {
            let tid = child_obj.adopt_current();
            schedule::born(tid);
            writing(&THREADS_BY_TID).insert(tid, Arc::clone(&child_obj));
            child_obj.startup_ready.store(1, Ordering::Release);
            futex::wake(&child_obj.startup_ready, 1);
            child_obj.wait_resumed();
            let mut life = ThreadLife::enter();
            // SAFETY: `run_start_catching_exit` gives `ExitThread` a place to
            // land before it calls `start_fn`, which the caller promised is callable with this parameter.
            life.exit_code = unsafe { run_start_catching_exit(start_fn, param_raw as *mut c_void) };
        });
        if spawned.is_err() {
            let _ = CloseHandle(handle);
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        futex_wait_while(&obj.startup_ready, |ready| ready == 0);
        // SAFETY: caller guarantees `lpThreadId` is writable.
        unsafe { put(lpThreadId, obj.tid.load(Ordering::Acquire)) };
        Ok(handle)
    })
}

pub extern "win64" fn ExitThread(dwExitCode: u32) -> ! {
    let frame = EXIT_FRAME_CTX.with(Cell::get);
    if !frame.is_null() {
        // SAFETY: `frame` was populated by `yeet_kernel32_thread_enter` above
        // us on this thread's stack.
        unsafe { yeet_kernel32_thread_exit(frame, dwExitCode) };
    }
    retire_current_thread(dwExitCode);
    // SAFETY: terminates only the calling external thread.
    unsafe { libc::pthread_exit(dwExitCode as usize as *mut c_void) };
}

/// # Safety
///
/// `lpExitCode` must be null or point to a writable `u32`.
pub unsafe extern "win64" fn GetExitCodeThread(hThread: HANDLE, lpExitCode: *mut u32) -> BOOL {
    guard(FALSE, || {
        require(!lpExitCode.is_null(), ERROR_INVALID_PARAMETER)?;
        let obj = resolve_thread_obj(hThread).ok_or(ERROR_INVALID_HANDLE)?;
        let code = obj.waitable.thread_exit_code().unwrap_or(STILL_ACTIVE);
        // SAFETY: caller guarantees `lpExitCode` is writable.
        unsafe { lpExitCode.write_unaligned(code) };
        Ok(TRUE)
    })
}

/// For a thread made suspended, or one that stopped itself.
pub extern "win64" fn ResumeThread(hThread: HANDLE) -> u32 {
    let Some(obj) = live_thread_obj(hThread) else {
        return fail(ERROR_INVALID_HANDLE, u32::MAX);
    };
    let resumed = obj.suspended.try_update(Ordering::SeqCst, Ordering::Relaxed, |c| c.checked_sub(1));
    if resumed == Ok(1) {
        futex::wake(&obj.suspended, u32::MAX);
    }
    resumed.unwrap_or(0)
}

const MAX_TLS_SLOTS: usize = 1088; // Windows: 64 direct + 1024 expansion slots.
const MAX_FLS_SLOTS: usize = 1024;

#[derive(Clone, Copy)]
struct LocalSlot {
    value: *mut c_void,
    generation: u32,
}

impl LocalSlot {
    const EMPTY: Self = Self {
        value: ptr::null_mut(),
        generation: 0,
    };
}

/// Odd generation = allocated; even generation = free.
static TLS_GENERATIONS: [AtomicU32; MAX_TLS_SLOTS] = [const { AtomicU32::new(0) }; MAX_TLS_SLOTS];
static TLS_ALLOC_LOCK: Mutex<()> = Mutex::new(());

thread_local! {
    static TLS_VALUES: RefCell<Vec<LocalSlot>> = const { RefCell::new(Vec::new()) };
}

type LocalValues = std::thread::LocalKey<RefCell<Vec<LocalSlot>>>;

fn claim_local(generations: &[AtomicU32]) -> Option<u32> {
    let (idx, slot) = generations
        .iter()
        .enumerate()
        .find(|(_, slot)| (slot.load(Ordering::Relaxed) & 1) == 0)?;
    slot.fetch_add(1, Ordering::Release);
    Some(idx as u32)
}

fn release_local(generations: &[AtomicU32], index: u32) -> Option<u32> {
    let slot = generations.get(index as usize)?;
    let generation = slot.load(Ordering::Relaxed);
    if (generation & 1) == 0 {
        return None;
    }
    // Advance to the next even generation so any thread holding a cached value
    // from this allocation will observe a mismatch if the slot is reused.
    slot.store(generation.wrapping_add(1), Ordering::Release);
    Some(generation)
}

fn local_value(generations: &[AtomicU32], values: &'static LocalValues, index: u32) -> *mut c_void {
    let Some(slot) = generations.get(index as usize) else {
        return fail(ERROR_INVALID_PARAMETER, ptr::null_mut());
    };
    let generation = slot.load(Ordering::Acquire);
    set_last_error(ERROR_SUCCESS);
    if (generation & 1) == 0 {
        return ptr::null_mut();
    }
    values.with(|vals| {
        let vals = vals.borrow();
        match vals.get(index as usize) {
            Some(entry) if entry.generation == generation => entry.value,
            _ => ptr::null_mut(),
        }
    })
}

fn set_local_value(
    generations: &[AtomicU32],
    values: &'static LocalValues,
    index: u32,
    value: *mut c_void,
) -> BOOL {
    let idx = index as usize;
    let generation = generations
        .get(idx)
        .map_or(0, |slot| slot.load(Ordering::Acquire));
    if (generation & 1) == 0 {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    values.with(|vals| {
        let mut vals = vals.borrow_mut();
        if vals.len() <= idx {
            vals.resize(idx + 1, LocalSlot::EMPTY);
        }
        vals[idx] = LocalSlot { value, generation };
    });
    TRUE
}

pub extern "win64" fn TlsAlloc() -> u32 {
    let _g = locked(&TLS_ALLOC_LOCK);
    claim_local(&TLS_GENERATIONS)
        .unwrap_or_else(|| fail(ERROR_NOT_ENOUGH_MEMORY, TLS_OUT_OF_INDEXES))
}

pub extern "win64" fn TlsFree(dwTlsIndex: u32) -> BOOL {
    let _g = locked(&TLS_ALLOC_LOCK);
    match release_local(&TLS_GENERATIONS, dwTlsIndex) {
        Some(_) => TRUE,
        None => fail(ERROR_INVALID_PARAMETER, FALSE),
    }
}

pub extern "win64" fn TlsGetValue(dwTlsIndex: u32) -> *mut c_void {
    local_value(&TLS_GENERATIONS, &TLS_VALUES, dwTlsIndex)
}

pub extern "win64" fn TlsSetValue(dwTlsIndex: u32, lpTlsValue: *mut c_void) -> BOOL {
    set_local_value(&TLS_GENERATIONS, &TLS_VALUES, dwTlsIndex, lpTlsValue)
}

static FLS_CALLBACKS: Mutex<[PFLS_CALLBACK_FUNCTION; MAX_FLS_SLOTS]> =
    Mutex::new([None; MAX_FLS_SLOTS]);
static FLS_GENERATIONS: [AtomicU32; MAX_FLS_SLOTS] = [const { AtomicU32::new(0) }; MAX_FLS_SLOTS];

thread_local! {
    static FLS_VALUES: RefCell<Vec<LocalSlot>> = const { RefCell::new(Vec::new()) };
}

/// # Safety
///
/// `lpCallback`, if `Some`, must be a valid `win64` FLS destructor callback.
pub unsafe extern "win64" fn FlsAlloc(lpCallback: PFLS_CALLBACK_FUNCTION) -> u32 {
    let mut callbacks = locked(&FLS_CALLBACKS);
    let Some(idx) = claim_local(&FLS_GENERATIONS) else {
        return fail(ERROR_NOT_ENOUGH_MEMORY, FLS_OUT_OF_INDEXES);
    };
    callbacks[idx as usize] = lpCallback;
    idx
}

pub extern "win64" fn FlsFree(dwFlsIndex: u32) -> BOOL {
    let idx = dwFlsIndex as usize;
    let (old_gen, callback) = {
        let mut callbacks = locked(&FLS_CALLBACKS);
        let Some(old_gen) = release_local(&FLS_GENERATIONS, dwFlsIndex) else {
            return fail(ERROR_INVALID_PARAMETER, FALSE);
        };
        (old_gen, callbacks[idx].take())
    };
    let val = FLS_VALUES.with(|vals| {
        let mut vals = vals.borrow_mut();
        match vals.get_mut(idx) {
            Some(entry) if entry.generation == old_gen => {
                std::mem::replace(entry, LocalSlot::EMPTY).value
            }
            _ => ptr::null_mut(),
        }
    });
    if !val.is_null()
        && let Some(cb) = callback
    {
        // SAFETY: invoking caller-registered FLS destructor on non-null value.
        unsafe { cb(val) };
    }
    TRUE
}

pub extern "win64" fn FlsGetValue(dwFlsIndex: u32) -> *mut c_void {
    local_value(&FLS_GENERATIONS, &FLS_VALUES, dwFlsIndex)
}

pub extern "win64" fn FlsSetValue(dwFlsIndex: u32, lpFlsData: *mut c_void) -> BOOL {
    set_local_value(&FLS_GENERATIONS, &FLS_VALUES, dwFlsIndex, lpFlsData)
}

fn run_fls_callbacks_for_current_thread() {
    let snapshot: Vec<(usize, *mut c_void, u32)> = FLS_VALUES.with(|vals| {
        let mut vals = vals.borrow_mut();
        let mut out = Vec::new();
        for (idx, entry) in vals.iter_mut().enumerate() {
            if !entry.value.is_null() && (entry.generation & 1) == 1 {
                out.push((idx, entry.value, entry.generation));
                *entry = LocalSlot::EMPTY;
            }
        }
        out
    });
    if snapshot.is_empty() {
        return;
    }
    let callbacks: Vec<(PFLS_CALLBACK_FUNCTION, *mut c_void)> = {
        let registered = locked(&FLS_CALLBACKS);
        snapshot
            .into_iter()
            .filter_map(|(idx, val, generation)| {
                (FLS_GENERATIONS[idx].load(Ordering::Relaxed) == generation)
                    .then_some((registered[idx], val))
            })
            .collect()
    };
    for (cb, val) in callbacks {
        if let Some(cb) = cb {
            // SAFETY: invoking caller-registered FLS destructor on thread exit.
            unsafe { cb(val) };
        }
    }
}

fn retire_current_thread(exit_code: u32) {
    let tid = GetCurrentThreadId();
    run_fls_callbacks_for_current_thread();
    abandon_current_thread_mutexes(tid);
    yeet_loader::thread::leave();
    let obj = writing(&THREADS_BY_TID).remove(&tid);
    if let Some(obj) = obj {
        obj.signal_exit(exit_code);
    }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        GetCurrentProcess, GetCurrentProcessId, GetProcessId, GetCurrentThread, GetCurrentThreadId,
        GetThreadId, OpenThread, GetCurrentThreadStackLimits, CreateThread, ExitThread,
        GetExitCodeThread, ResumeThread, TlsAlloc, TlsFree, TlsGetValue, TlsSetValue, FlsAlloc, FlsFree, FlsGetValue,
        FlsSetValue,
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    use super::*;
    use crate::sync::{
        CreateEventW, CreateMutexW, ReleaseMutex, SetEvent, WAIT_ABANDONED_0, WAIT_OBJECT_0,
        WAIT_TIMEOUT, WaitForSingleObject, parked,
    };
    use crate::time::INFINITE;

    type Start = unsafe extern "win64" fn(*mut c_void) -> u32;

    fn start<T>(routine: Start, param: *const T, flags: u32) -> (HANDLE, u32) {
        let mut tid = 0u32;
        let param = param.cast_mut().cast();
        // SAFETY: a routine of the test, given what outlives the thread.
        let thread = unsafe { CreateThread(ptr::null(), 0, Some(routine), param, flags, &mut tid) };
        assert!(!thread.is_null());
        (thread, tid)
    }

    fn joined(thread: HANDLE) -> u32 {
        assert_eq!(WaitForSingleObject(thread, INFINITE), WAIT_OBJECT_0);
        let code = exit_code(thread);
        assert_eq!(CloseHandle(thread), TRUE);
        code
    }

    fn exit_code(thread: HANDLE) -> u32 {
        let mut code = 0u32;
        // SAFETY: a local.
        assert_eq!(unsafe { GetExitCodeThread(thread, &mut code) }, TRUE);
        code
    }

    pub(crate) fn event(manual: BOOL) -> HANDLE {
        // SAFETY: an unnamed event.
        let event = unsafe { CreateEventW(ptr::null(), manual, FALSE, ptr::null()) };
        assert!(!event.is_null());
        event
    }

    #[test]
    fn a_thread_can_be_waited_on_opened_and_asked_its_exit_code() {
        unsafe extern "win64" fn worker(gate: *mut c_void) -> u32 {
            assert_eq!(WaitForSingleObject(gate, INFINITE), WAIT_OBJECT_0);
            42
        }
        let gate = event(TRUE);
        let (thread, tid) = start(worker, gate, 0);
        assert_ne!(tid, 0);
        assert_ne!(tid, GetCurrentThreadId());
        assert_eq!(GetThreadId(thread), tid);
        let opened = OpenThread(0, FALSE, tid);
        assert_eq!(GetThreadId(opened), tid);
        assert_eq!(WaitForSingleObject(thread, 5), WAIT_TIMEOUT);
        assert_eq!(exit_code(thread), STILL_ACTIVE);

        assert_eq!(SetEvent(gate), TRUE);
        assert_eq!(joined(thread), 42);
        assert_eq!(joined(opened), 42);
        assert!(OpenThread(0, FALSE, tid).is_null(), "it has ended");
        assert_eq!(CloseHandle(gate), TRUE);
    }

    #[test]
    fn a_suspended_thread_starts_when_resumed() {
        static RAN: AtomicBool = AtomicBool::new(false);
        unsafe extern "win64" fn worker(_: *mut c_void) -> u32 {
            RAN.store(true, Ordering::SeqCst);
            7
        }
        let (thread, tid) = start(worker, ptr::null::<c_void>(), CREATE_SUSPENDED);
        parked::on_futex(tid);
        assert!(!RAN.load(Ordering::SeqCst));
        assert_eq!(ResumeThread(thread), 1, "the count before");
        assert_eq!(joined(thread), 7);
        assert!(RAN.load(Ordering::SeqCst));
        assert_eq!(ResumeThread(GetCurrentThread()), 0, "not suspended");
    }

    #[test]
    fn exit_thread_ends_the_thread_from_any_depth() {
        #[inline(never)]
        fn deeper(n: u32) -> u32 {
            if n == 0 {
                ExitThread(99);
            }
            std::hint::black_box(deeper(n - 1)) + 1
        }
        unsafe extern "win64" fn worker(_: *mut c_void) -> u32 {
            deeper(20)
        }
        let (thread, _) = start(worker, ptr::null::<c_void>(), 0);
        assert_eq!(joined(thread), 99);
        let ours = spawn_title_thread("test", 0, || -> u32 { ExitThread(5) }).unwrap();
        assert_eq!(ours.join().unwrap(), Err(5));
        assert_eq!(spawn_title_thread("test", 0, || 6).unwrap().join().unwrap(), Ok(6));
    }

    /// The thread's own Fls values go to their callbacks on that thread, before anyone who waits
    /// for the thread hears that it ended. A null value, a freed slot and a slot without a
    /// callback run nothing.
    #[test]
    fn fls_callbacks_run_as_the_thread_ends() {
        static CALLS: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
        static SLOTS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        unsafe extern "win64" fn callback(value: *mut c_void) {
            // Long enough that a thread signalled too early would be seen.
            std::thread::sleep(std::time::Duration::from_millis(20));
            locked(&CALLS).push((value as usize, GetCurrentThreadId()));
        }
        unsafe extern "win64" fn worker(how: *mut c_void) -> u32 {
            let slots = locked(&SLOTS).clone();
            let value = |n: usize| n as *mut c_void;
            assert!(FlsGetValue(slots[0]).is_null(), "a new thread has no values");
            assert_eq!(FlsSetValue(slots[0], value(0x10 + how as usize)), TRUE);
            assert_eq!(FlsSetValue(slots[1], value(0)), TRUE);
            assert_eq!(FlsSetValue(slots[2], value(0x30)), TRUE);
            assert_eq!(FlsSetValue(slots[3], value(0x40)), TRUE);
            assert_eq!(FlsFree(slots[3]), TRUE, "runs the callback for this thread's value");
            assert_eq!(locked(&CALLS).pop().map(|c| c.0), Some(0x40));
            if how as usize == 1 {
                ExitThread(1);
            }
            0
        }
        for how in 0..2 {
            // SAFETY: a callback of the test, or none.
            let slots = [Some(callback as _), Some(callback as _), None, Some(callback as _)]
                .map(|callback| unsafe { FlsAlloc(callback) });
            assert!(!slots.contains(&FLS_OUT_OF_INDEXES));
            *locked(&SLOTS) = slots.to_vec();
            let (thread, tid) = start(worker, how as *const c_void, 0);
            assert_eq!(joined(thread), how as u32);
            assert_eq!(std::mem::take(&mut *locked(&CALLS)), [(0x10 + how, tid)]);
            for slot in &slots[..3] {
                assert_eq!(FlsFree(*slot), TRUE);
            }
            assert_eq!(FlsFree(slots[3]), FALSE, "freed already");
        }
    }

    #[test]
    fn a_mutex_whose_owner_ended_is_abandoned_to_one_waiter() {
        unsafe extern "win64" fn worker(mutex: *mut c_void) -> u32 {
            assert_eq!(WaitForSingleObject(mutex, INFINITE), WAIT_OBJECT_0);
            0
        }
        // SAFETY: an unnamed mutex nobody owns.
        let mutex = unsafe { CreateMutexW(ptr::null(), FALSE, ptr::null()) };
        let (thread, _) = start(worker, mutex, 0);
        joined(thread);
        assert_eq!(WaitForSingleObject(mutex, 1000), WAIT_ABANDONED_0);
        assert_eq!(WaitForSingleObject(mutex, 0), WAIT_OBJECT_0, "owned now, and recursive");
        let (tell, told) = mpsc::channel();
        let address = mutex as usize;
        std::thread::spawn(move || tell.send(WaitForSingleObject(address as HANDLE, 5)).unwrap());
        assert_eq!(told.recv().unwrap(), WAIT_TIMEOUT);
        assert_eq!(ReleaseMutex(mutex), TRUE);
        assert_eq!(ReleaseMutex(mutex), TRUE);
        assert_eq!(ReleaseMutex(mutex), FALSE, "not owned any more");
        assert_eq!(CloseHandle(mutex), TRUE);
    }

    #[test]
    fn create_thread_stack_is_the_windows_reserve() {
        const K: usize = 1024;
        const M: usize = 1024 * 1024;

        unsafe extern "win64" fn report_stack(param: *mut c_void) -> u32 {
            let mut low = 0usize;
            let mut high = 0usize;
            // SAFETY: two locals.
            unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
            let local = (&low as *const usize) as usize;
            let size = if low < local && local < high {
                high - low
            } else {
                0
            };
            // SAFETY: the test passes a live `AtomicUsize` and joins the thread.
            unsafe { &*(param as *const AtomicUsize) }.store(size, Ordering::SeqCst);
            0
        }
        let stack_of = |size: usize, flags: u32| -> usize {
            let got = AtomicUsize::new(usize::MAX);
            // SAFETY: a routine of the test, given a local that outlives the thread.
            let th = unsafe {
                CreateThread(
                    ptr::null(),
                    size,
                    Some(report_stack),
                    &got as *const AtomicUsize as *mut c_void,
                    flags,
                    ptr::null_mut(),
                )
            };
            assert!(!th.is_null());
            assert_eq!(WaitForSingleObject(th, INFINITE), WAIT_OBJECT_0);
            assert_eq!(CloseHandle(th), TRUE);
            got.load(Ordering::SeqCst)
        };

        // glibc hands a new thread the smallest cached stack of an exited
        // thread that is at least the size asked for and at most 4 times it,
        // and the test harness and the other tests leave 2 MiB stacks there,
        // so a 1 MiB request can come back as 2 MiB. Every size asked for
        // below is over 2 MiB, and they run in ascending order so none of our
        // own earlier stacks fits a later one.
        const DEFAULT: usize = 2 * M + 256 * K;
        set_default_stack_reserve(DEFAULT);
        let results = [
            (0, 0, DEFAULT),
            (64 * K, 0, DEFAULT),
            (5 * M / 2, STACK_SIZE_PARAM_IS_A_RESERVATION, 5 * M / 2),
            (5 * M / 2, 0, 3 * M),
        ]
        .map(|(size, flags, want)| (size, flags, want, stack_of(size, flags)));
        // The floor, last: a 256 KiB reservation must get at least 1 MiB. The
        // glibc cache may hand it a larger stack, so only the lower bound is
        // exact here.
        let floored = stack_of(256 * K, STACK_SIZE_PARAM_IS_A_RESERVATION);
        set_default_stack_reserve(0);
        assert!(
            floored + 64 * K >= M,
            "a 256 KiB reservation got a {floored:#x} stack, below the 1 MiB floor"
        );

        // glibc reports exactly the size it was given; the slack only allows
        // a libc that leaves its guard page or static TLS out of the report.
        const SLACK: usize = 64 * K;
        for (size, flags, want, got) in results {
            assert!(
                got.abs_diff(want) <= SLACK,
                "dwStackSize {size:#x} flags {flags:#x}: stack {got:#x}, want {want:#x}"
            );
        }
    }

    #[test]
    fn tls_isolation_and_slot_reuse_safety() {
        let slot = TlsAlloc();
        assert_ne!(slot, TLS_OUT_OF_INDEXES);

        set_last_error(1234);
        assert!(TlsGetValue(slot).is_null());
        assert_eq!(
            last_error(),
            ERROR_SUCCESS,
            "TlsGetValue must clear LastError"
        );

        assert_eq!(TlsSetValue(slot, 0x1111usize as *mut c_void), TRUE);
        assert_eq!(TlsGetValue(slot), 0x1111usize as *mut c_void);

        let other = std::thread::spawn(move || {
            assert!(TlsGetValue(slot).is_null());
            assert_eq!(TlsSetValue(slot, 0x2222usize as *mut c_void), TRUE);
            assert_eq!(TlsGetValue(slot), 0x2222usize as *mut c_void);
        });
        other.join().unwrap();
        assert_eq!(TlsGetValue(slot), 0x1111usize as *mut c_void);

        assert_eq!(TlsFree(slot), TRUE);
        let reused = TlsAlloc();
        assert_ne!(reused, TLS_OUT_OF_INDEXES);
        assert!(TlsGetValue(reused).is_null());
        assert_eq!(TlsFree(reused), TRUE);
    }
}
