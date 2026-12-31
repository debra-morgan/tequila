//! The process thread pool: work, timers and waits.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/thread.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::sync::{
    BOOL, CURRENT_PROCESS_HANDLE, CloseHandle, CreateEventW, FALSE, HANDLE, MAXIMUM_WAIT_OBJECTS,
    SetEvent, WAIT_ABANDONED_0, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WaitForSingleObject,
};
use crate::thread::{ThreadLife, run_catching_exit, start};
use crate::time::FILETIME;
use crate::winerror::ERROR_INVALID_PARAMETER;
use crate::{fail, locked};

pub type PTP_WORK_CALLBACK =
    Option<unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WORK)>;
pub type PTP_TIMER_CALLBACK =
    Option<unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_TIMER)>;
pub type PTP_WAIT_CALLBACK =
    Option<unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WAIT, u32)>;

enum PoolJob {
    Work(Arc<TP_WORK>, u64),
    Timer(Arc<TP_TIMER>),
    Wait(Arc<TP_WAIT>, u32),
    /// [`TrySubmitThreadpoolCallback`]'s function and its context.
    Once(unsafe extern "win64" fn(*mut c_void, *mut c_void), usize),
}

impl PoolJob {
    fn begin(&self) -> bool {
        if let Self::Work(work, generation) = self {
            let mut st = work.calls.lock();
            if st.cancel_generation != *generation {
                return false;
            }
            st.pending -= 1;
            st.running += 1;
        }
        true
    }

    fn run(&self, instance: &TP_CALLBACK_INSTANCE) {
        let ptr = instance.as_raw();
        // SAFETY: each object's callback was valid when it was made, by its creator's contract, and is called with
        // this running instance and the live object the job holds a reference to.
        unsafe {
            match self {
                Self::Work(w, _) => (w.callback)(ptr, w.context as _, Arc::as_ptr(w).cast_mut()),
                Self::Once(callback, context) => callback(ptr, *context as _),
                Self::Timer(t) => (t.callback)(ptr, t.context as _, Arc::as_ptr(t).cast_mut()),
                Self::Wait(w, result) => {
                    (w.callback)(ptr, w.context as _, Arc::as_ptr(w).cast_mut(), *result)
                }
            }
        }
    }
}

const POOL_MAX_WORKERS: usize = 500;
const POOL_MIN_WORKERS: usize = 2;
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(5);

struct PoolState {
    queue: VecDeque<PoolJob>,
    workers: usize,
    idle: usize,
}

struct WorkerPool {
    state: Mutex<PoolState>,
    cv: Condvar,
    min_workers: usize,
    max_workers: usize,
    idle_timeout: Duration,
}

impl WorkerPool {
    fn new(min_workers: usize, max_workers: usize, idle_timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PoolState {
                queue: VecDeque::new(),
                workers: 0,
                idle: 0,
            }),
            cv: Condvar::new(),
            min_workers,
            max_workers: max_workers.max(1),
            idle_timeout,
        })
    }

    fn lock_state(&self) -> MutexGuard<'_, PoolState> {
        locked(&self.state)
    }

    fn submit(self: &Arc<Self>, job: PoolJob) {
        let start_worker = {
            let mut st = self.lock_state();
            st.queue.push_back(job);
            // Every idle worker will take one queued job; start another worker
            // only for jobs no idle worker is left for.
            let start = st.queue.len() > st.idle && st.workers < self.max_workers;
            if start {
                st.workers += 1;
            }
            start
        };
        self.cv.notify_one();
        if start_worker {
            self.start_worker();
        }
    }

    fn start_worker(self: &Arc<Self>) {
        let pool = Arc::clone(self);
        let spawned =
            start("title-tp-worker", 0, move || pool.worker_main());
        if spawned.is_err() {
            self.lock_state().workers -= 1;
        }
    }

    fn can_serve_another(&self) -> bool {
        let st = self.lock_state();
        st.idle > 0 || st.workers < self.max_workers
    }

    fn worker_main(self: Arc<Self>) {
        let mut life = ThreadLife::enter();
        loop {
            let job = {
                let mut st = self.lock_state();
                loop {
                    if let Some(job) = st.queue.pop_front() {
                        break Some(job);
                    }
                    st.idle += 1;
                    let (guard, res) = self
                        .cv
                        .wait_timeout(st, self.idle_timeout)
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                    st.idle -= 1;
                    if res.timed_out() && st.queue.is_empty() && st.workers > self.min_workers {
                        st.workers -= 1;
                        break None;
                    }
                }
            };
            let Some(job) = job else { break };
            if !job.begin() {
                continue;
            }
            let instance = TP_CALLBACK_INSTANCE {
                pool: &self,
                running: Cell::new(Some(&job)),
            };
            let result = catch_unwind(AssertUnwindSafe(|| {
                run_catching_exit(|| job.run(&instance))
            }));
            instance.release();
            if let Ok(Err(code)) = result {
                life.exit_code = code;
                let mut st = self.lock_state();
                if st.queue.len() > st.idle {
                    drop(st);
                    self.start_worker();
                } else {
                    st.workers -= 1;
                }
                break;
            }
        }
    }
}

static GLOBAL_POOL: LazyLock<Arc<WorkerPool>> =
    LazyLock::new(|| WorkerPool::new(POOL_MIN_WORKERS, POOL_MAX_WORKERS, POOL_IDLE_TIMEOUT));

struct TP_CALLBACK_INSTANCE<'a> {
    pool: &'a WorkerPool,
    running: Cell<Option<&'a PoolJob>>,
}

impl TP_CALLBACK_INSTANCE<'_> {
    fn release(&self) {
        match self.running.take() {
            Some(PoolJob::Work(work, _)) => work.calls.finish(),
            Some(PoolJob::Timer(timer)) => timer.calls.finish(),
            Some(PoolJob::Wait(wait, _)) => wait.calls.finish(),
            Some(PoolJob::Once(..)) | None => {}
        }
    }

    fn as_raw(&self) -> *mut c_void {
        self as *const Self as *mut c_void
    }
}

trait CallbackState {
    /// Whether a callback is queued or runs. A timer or wait that is only armed has none.
    fn busy(&self) -> bool;
    fn running(&mut self) -> &mut u32;
}

#[derive(Default)]
struct Callbacks<S> {
    state: Mutex<S>,
    idle: Condvar,
}

impl<S: CallbackState> Callbacks<S> {
    fn lock(&self) -> MutexGuard<'_, S> {
        locked(&self.state)
    }

    fn settle(&self, st: &S) {
        if !st.busy() {
            self.idle.notify_all();
        }
    }

    fn finish(&self) {
        let mut st = self.lock();
        *st.running() -= 1;
        self.settle(&st);
    }

    fn wait_idle(&self, st: MutexGuard<'_, S>) {
        drop(
            self.idle
                .wait_while(st, |st| st.busy())
                .unwrap_or_else(|e| e.into_inner()),
        );
    }
}

fn tp_new<T>(object: Option<T>) -> *mut T {
    match object {
        Some(object) => Arc::into_raw(Arc::new(object)).cast_mut(),
        None => fail(ERROR_INVALID_PARAMETER, ptr::null_mut()),
    }
}

unsafe fn tp_share<T>(object: *mut T) -> Arc<T> {
    // SAFETY: the caller's promise: `object` is live, so its count may be raised and that share taken.
    unsafe {
        Arc::increment_strong_count(object);
        Arc::from_raw(object)
    }
}

#[derive(Default)]
struct TpWorkState {
    pending: u32,
    running: u32,
    cancel_generation: u64,
}

impl CallbackState for TpWorkState {
    fn busy(&self) -> bool {
        self.pending > 0 || self.running > 0
    }

    fn running(&mut self) -> &mut u32 {
        &mut self.running
    }
}

pub struct TP_WORK {
    callback: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WORK),
    context: usize,
    calls: Callbacks<TpWorkState>,
}

/// # Safety
///
/// `callback` can be called with `context` until it has run.
pub unsafe extern "win64" fn TrySubmitThreadpoolCallback(
    callback: Option<unsafe extern "win64" fn(*mut c_void, *mut c_void)>,
    context: *mut c_void,
    _environment: *const c_void,
) -> BOOL {
    let Some(callback) = callback else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    GLOBAL_POOL.submit(PoolJob::Once(callback, context as usize));
    1
}

/// # Safety
///
/// `pfnwk` must be a valid `win64` work callback.
pub unsafe extern "win64" fn CreateThreadpoolWork(
    pfnwk: PTP_WORK_CALLBACK,
    pv: *mut c_void,
    _pcbe: *const c_void,
) -> *mut TP_WORK {
    tp_new(pfnwk.map(|callback| TP_WORK {
        callback,
        context: pv as usize,
        calls: Callbacks::default(),
    }))
}

/// # Safety
///
/// `pwk` must be a live pointer returned by [`CreateThreadpoolWork`].
pub unsafe extern "win64" fn SubmitThreadpoolWork(pwk: *mut TP_WORK) {
    if pwk.is_null() {
        return;
    }
    // SAFETY: `pwk` owns an `Arc` ref until `CloseThreadpoolWork`; increment ref
    // count for the queued job without consuming the caller's ref.
    let work = unsafe { tp_share(pwk) };
    let generation = {
        let mut st = work.calls.lock();
        st.pending += 1;
        st.cancel_generation
    };
    GLOBAL_POOL.submit(PoolJob::Work(work, generation));
}

/// # Safety
///
/// `pwk` must be a live pointer returned by [`CreateThreadpoolWork`].
pub unsafe extern "win64" fn WaitForThreadpoolWorkCallbacks(
    pwk: *mut TP_WORK,
    fCancelPendingCallbacks: BOOL,
) {
    // SAFETY: `pwk` is a live `Arc<TP_WORK>` owned by the caller.
    let Some(work) = (unsafe { pwk.as_ref() }) else {
        return;
    };
    let mut st = work.calls.lock();
    if fCancelPendingCallbacks != 0 && st.pending > 0 {
        st.pending = 0;
        st.cancel_generation = st.cancel_generation.wrapping_add(1);
    }
    work.calls.wait_idle(st);
}

/// # Safety
///
/// `pwk` must be a live pointer returned by [`CreateThreadpoolWork`], closed
/// at most once.
pub unsafe extern "win64" fn CloseThreadpoolWork(pwk: *mut TP_WORK) {
    if !pwk.is_null() {
        // SAFETY: consumes the `Arc` reference created by `CreateThreadpoolWork`.
        drop(unsafe { Arc::from_raw(pwk) });
    }
}

#[derive(Default)]
struct TpTimerState {
    armed_gen: u64,
    running: u32,
    due_at: Option<Instant>,
    period: Option<Duration>,
    closed: bool,
}

impl TpTimerState {
    fn stands(&self, due: Instant, generation: u64) -> bool {
        !self.closed && self.armed_gen == generation && self.due_at == Some(due)
    }

    fn disarm(&mut self) {
        self.armed_gen = self.armed_gen.wrapping_add(1);
        self.due_at = None;
        self.period = None;
    }
}

impl CallbackState for TpTimerState {
    fn busy(&self) -> bool {
        self.running > 0
    }

    fn running(&mut self) -> &mut u32 {
        &mut self.running
    }
}

pub struct TP_TIMER {
    callback: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_TIMER),
    context: usize,
    calls: Callbacks<TpTimerState>,
}

/// What [`TimerService`] serves. An arm is named by its due time and the timer's generation then.
pub(crate) trait Armed: Send + Sync {
    /// Whether that arm still stands. Called with the service's queue locked.
    fn is_current(&self, due: Instant, generation: u64) -> bool;
    /// Its time has come. Called on the service's thread, with nothing locked.
    fn fire(self: Arc<Self>, due: Instant, generation: u64);
}

struct TimerEntry {
    due: Instant,
    generation: u64,
    timer: Arc<dyn Armed>,
}

impl TimerEntry {
    fn is_current(&self) -> bool {
        self.timer.is_current(self.due, self.generation)
    }
}

/// Must not be called with a lock held that [`Armed::is_current`] takes.
pub(crate) fn schedule_timer(due: Instant, generation: u64, timer: Arc<dyn Armed>) {
    TIMERS.schedule(TimerEntry {
        due,
        generation,
        timer,
    });
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.due == other.due
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.due.cmp(&self.due)
    }
}

struct TimerQueue {
    heap: std::collections::BinaryHeap<TimerEntry>,
    prune_at: usize,
    thread_started: bool,
}

/// The single OS thread that serves every timer from a deadline heap.
/// Lock order: `TIMERS.queue` before any timer's state.
struct TimerService {
    queue: Mutex<TimerQueue>,
    cv: Condvar,
}

const TIMER_PRUNE_MIN: usize = 64;

static TIMERS: LazyLock<Arc<TimerService>> = LazyLock::new(|| {
    Arc::new(TimerService {
        queue: Mutex::new(TimerQueue {
            heap: std::collections::BinaryHeap::new(),
            prune_at: TIMER_PRUNE_MIN,
            thread_started: false,
        }),
        cv: Condvar::new(),
    })
});

impl TimerService {
    /// Adds an arm. Must not be called with a timer's state locked.
    fn schedule(self: &Arc<Self>, entry: TimerEntry) {
        let mut q = locked(&self.queue);
        q.heap.push(entry);
        if q.heap.len() >= q.prune_at {
            q.heap.retain(TimerEntry::is_current);
            q.prune_at = (q.heap.len() * 2).max(TIMER_PRUNE_MIN);
        }
        if !q.thread_started {
            let service = Arc::clone(self);
            let spawned =
                start("title-tp-timer", 0, move || service.run());
            q.thread_started = spawned.is_ok();
        }
        drop(q);
        self.cv.notify_one();
    }

    fn run(&self) {
        let mut q = locked(&self.queue);
        loop {
            let now = Instant::now();
            let next_due = q.heap.peek().map(|e| e.due);
            match next_due {
                None => q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner()),
                Some(due) if due > now => {
                    q = self
                        .cv
                        .wait_timeout(q, due - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                Some(_) => {
                    let entry = q.heap.pop().expect("peeked entry");
                    drop(q);
                    entry.timer.fire(entry.due, entry.generation);
                    q = locked(&self.queue);
                }
            }
        }
    }
}

impl Armed for TP_TIMER {
    fn is_current(&self, due: Instant, generation: u64) -> bool {
        self.calls.lock().stands(due, generation)
    }

    fn fire(self: Arc<Self>, due: Instant, generation: u64) {
        let next = {
            let mut st = self.calls.lock();
            if !st.stands(due, generation) {
                return;
            }
            st.due_at = st.period.map(|period| Instant::now() + period);
            st.running += 1;
            st.due_at
        };
        if let Some(due) = next {
            schedule_timer(due, generation, Arc::clone(&self) as Arc<dyn Armed>);
        }
        GLOBAL_POOL.submit(PoolJob::Timer(self));
    }
}

pub(crate) fn filetime_to_due_instant(ft: FILETIME) -> Instant {
    let raw = ft.to_ticks() as i64;
    if raw == 0 {
        return Instant::now();
    }
    if raw < 0 {
        let ns = raw.unsigned_abs().saturating_mul(100);
        return Instant::now() + Duration::from_nanos(ns);
    }
    let mut now_ft = FILETIME::default();
    // SAFETY: `now_ft` is on our stack.
    unsafe { crate::time::GetSystemTimeAsFileTime(&mut now_ft) };
    let delta_ticks = (raw as u64).saturating_sub(now_ft.to_ticks());
    Instant::now() + Duration::from_nanos(delta_ticks.saturating_mul(100))
}

/// # Safety
///
/// `pfnti` must be a valid `win64` timer callback.
pub unsafe extern "win64" fn CreateThreadpoolTimer(
    pfnti: PTP_TIMER_CALLBACK,
    pv: *mut c_void,
    _pcbe: *const c_void,
) -> *mut TP_TIMER {
    tp_new(pfnti.map(|callback| TP_TIMER {
        callback,
        context: pv as usize,
        calls: Callbacks::default(),
    }))
}

/// # Safety
///
/// `pti` must be a live pointer from [`CreateThreadpoolTimer`]; `pftDueTime`
/// must be null or readable.
pub unsafe extern "win64" fn SetThreadpoolTimer(
    pti: *mut TP_TIMER,
    pftDueTime: *const FILETIME,
    msPeriod: u32,
    _msWindowLength: u32,
) {
    // SAFETY: `pti` is a live `Arc<TP_TIMER>`.
    let Some(timer) = (unsafe { pti.as_ref() }) else {
        return;
    };
    let arm = {
        let mut st = timer.calls.lock();
        st.disarm();
        if pftDueTime.is_null() {
            timer.calls.settle(&st);
            None
        } else {
            // SAFETY: caller guarantees `pftDueTime` is readable.
            let due = filetime_to_due_instant(unsafe { pftDueTime.read_unaligned() });
            st.due_at = Some(due);
            st.period = (msPeriod > 0).then(|| Duration::from_millis(u64::from(msPeriod)));
            Some((due, st.armed_gen))
        }
    };
    if let Some((due, generation)) = arm {
        // SAFETY: `pti` is a live `Arc<TP_TIMER>`; the heap entry takes its own ref.
        schedule_timer(due, generation, unsafe { tp_share::<TP_TIMER>(pti) });
    }
}

/// # Safety
///
/// `pti` must be a live pointer from [`CreateThreadpoolTimer`].
pub unsafe extern "win64" fn WaitForThreadpoolTimerCallbacks(
    pti: *mut TP_TIMER,
    fCancelPendingCallbacks: BOOL,
) {
    // SAFETY: `pti` is a live `Arc<TP_TIMER>`.
    let Some(timer) = (unsafe { pti.as_ref() }) else {
        return;
    };
    let mut st = timer.calls.lock();
    if fCancelPendingCallbacks != 0 {
        st.disarm();
    }
    timer.calls.wait_idle(st);
}

/// # Safety
///
/// `pti` must be a live pointer from [`CreateThreadpoolTimer`], closed at most once.
pub unsafe extern "win64" fn CloseThreadpoolTimer(pti: *mut TP_TIMER) {
    if pti.is_null() {
        return;
    }
    // SAFETY: consumes caller's `Arc` ref from `CreateThreadpoolTimer`.
    let timer = unsafe { Arc::from_raw(pti) };
    let mut st = timer.calls.lock();
    st.closed = true;
    st.disarm();
    timer.calls.settle(&st);
}

#[derive(Default)]
struct TpWaitState {
    generation: u64,
    pending: bool,
    running: u32,
}

impl TpWaitState {
    fn stands(&self, generation: u64) -> bool {
        self.pending && self.generation == generation
    }

    fn disarm(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = false;
    }
}

impl CallbackState for TpWaitState {
    fn busy(&self) -> bool {
        self.running > 0
    }

    fn running(&mut self) -> &mut u32 {
        &mut self.running
    }
}

pub struct TP_WAIT {
    callback: unsafe extern "win64" fn(*mut c_void, *mut c_void, *mut TP_WAIT, u32),
    context: usize,
    calls: Callbacks<TpWaitState>,
}

/// # Safety
///
/// `pfnwa` must be a valid `win64` wait callback.
pub unsafe extern "win64" fn CreateThreadpoolWait(
    pfnwa: PTP_WAIT_CALLBACK,
    pv: *mut c_void,
    _pcbe: *const c_void,
) -> *mut TP_WAIT {
    tp_new(pfnwa.map(|callback| TP_WAIT {
        callback,
        context: pv as usize,
        calls: Callbacks::default(),
    }))
}

/// # Safety
///
/// `pwa` must be a live pointer from [`CreateThreadpoolWait`]; `pftTimeout`
/// must be null or readable.
pub unsafe extern "win64" fn SetThreadpoolWait(
    pwa: *mut TP_WAIT,
    h: HANDLE,
    pftTimeout: *const FILETIME,
) {
    // SAFETY: `pwa` is a live `Arc<TP_WAIT>` owned by the caller.
    let Some(armed) = (unsafe { pwa.as_ref() }) else {
        return;
    };
    let generation = {
        let mut st = armed.calls.lock();
        st.disarm();
        st.pending = !h.is_null();
        armed.calls.settle(&st);
        st.generation
    };
    kick_wait_groups();
    if h.is_null() {
        return;
    }
    // SAFETY: `pwa` is a live `Arc<TP_WAIT>`; the armed entry takes its own ref.
    let wait = unsafe { tp_share(pwa) };
    // SAFETY: caller guarantees `pftTimeout` is readable.
    let deadline = (!pftTimeout.is_null())
        .then(|| filetime_to_due_instant(unsafe { pftTimeout.read_unaligned() }));
    // The wait thread waits on its own duplicate, as the kernel holds its own
    // reference to the object for a pending wait.
    let mut dup: HANDLE = ptr::null_mut();
    // SAFETY: `dup` is on our stack.
    let duplicated = unsafe {
        crate::sync::DuplicateHandle(
            CURRENT_PROCESS_HANDLE,
            h,
            CURRENT_PROCESS_HANDLE,
            &mut dup,
            0,
            FALSE,
            crate::sync::DUPLICATE_SAME_ACCESS,
        )
    };
    if duplicated == FALSE {
        fire_wait(wait, generation, WAIT_FAILED);
        return;
    }
    let entry = WaitEntry {
        wait,
        generation,
        handle: dup as usize,
        deadline,
    };
    if let Err(entry) = add_wait(entry) {
        entry.fire(WAIT_FAILED);
    }
}

const WAIT_GROUP_CAPACITY: usize = MAXIMUM_WAIT_OBJECTS as usize - 1;

struct WaitEntry {
    wait: Arc<TP_WAIT>,
    generation: u64,
    handle: usize,
    deadline: Option<Instant>,
}

impl WaitEntry {
    fn is_current(&self) -> bool {
        self.wait.calls.lock().stands(self.generation)
    }

    fn fire(self, result: u32) {
        let _ = crate::sync::CloseHandle(self.handle as HANDLE);
        fire_wait(self.wait, self.generation, result);
    }
}

/// A wait thread: one `WaitForMultipleObjects` wait-any over its control event
/// and up to [`WAIT_GROUP_CAPACITY`] armed handles. Setting the control event
/// makes it rebuild its handle list (new, re-armed or cancelled waits).
/// Lock order: `WAIT_GROUPS`, then `WaitGroup::entries`, then `TP_WAIT::state`.
struct WaitGroup {
    control: usize,
    entries: Mutex<Vec<WaitEntry>>,
}

static WAIT_GROUPS: Mutex<Vec<Arc<WaitGroup>>> = Mutex::new(Vec::new());

fn kick_wait_groups() {
    for group in locked(&WAIT_GROUPS).iter() {
        SetEvent(group.control as HANDLE);
    }
}

fn add_wait(entry: WaitEntry) -> Result<(), WaitEntry> {
    let mut groups = locked(&WAIT_GROUPS);
    let mut stale = Vec::new();
    let mut entry = Some(entry);
    for g in groups.iter() {
        let mut entries = locked(&g.entries);
        if entries.len() >= WAIT_GROUP_CAPACITY {
            entries.retain(|e| {
                let keep = e.is_current();
                if !keep {
                    stale.push(e.handle);
                }
                keep
            });
        }
        if entries.len() < WAIT_GROUP_CAPACITY {
            entries.extend(entry.take());
            drop(entries);
            SetEvent(g.control as HANDLE);
            break;
        }
    }
    let result = match entry {
        None => Ok(()),
        Some(entry) => start_wait_group(&mut groups, entry),
    };
    drop(groups);
    for h in stale {
        let _ = CloseHandle(h as HANDLE);
    }
    result
}

fn start_wait_group(groups: &mut Vec<Arc<WaitGroup>>, entry: WaitEntry) -> Result<(), WaitEntry> {
    // SAFETY: anonymous auto-reset event; null name/attributes are valid.
    let control = unsafe { CreateEventW(ptr::null(), FALSE, FALSE, ptr::null()) };
    if control.is_null() {
        return Err(entry);
    }
    let group = Arc::new(WaitGroup {
        control: control as usize,
        entries: Mutex::new(vec![entry]),
    });
    let runner = Arc::clone(&group);
    let spawned =
        start("title-tp-wait", 0, move || wait_group_main(&runner));
    if spawned.is_ok() {
        groups.push(group);
        return Ok(());
    }
    let _ = CloseHandle(control);
    Err(locked(&group.entries).pop().expect("entry just added"))
}

fn fire_wait(wait: Arc<TP_WAIT>, generation: u64, result: u32) {
    {
        let mut st = wait.calls.lock();
        if !st.stands(generation) {
            return;
        }
        st.pending = false;
        st.running += 1;
    }
    GLOBAL_POOL.submit(PoolJob::Wait(wait, result));
}

fn wait_group_main(group: &WaitGroup) {
    let mut handles: Vec<HANDLE> = Vec::with_capacity(MAXIMUM_WAIT_OBJECTS as usize);
    loop {
        let mut due = Vec::new();
        let mut stale = Vec::new();
        let mut next_deadline: Option<Instant> = None;
        handles.clear();
        handles.push(group.control as HANDLE);
        {
            let now = Instant::now();
            let mut entries = locked(&group.entries);
            let mut i = 0;
            while i < entries.len() {
                if !entries[i].is_current() {
                    stale.push(entries.swap_remove(i).handle);
                } else if entries[i].deadline.is_some_and(|d| d <= now) {
                    due.push(entries.swap_remove(i));
                } else {
                    handles.push(entries[i].handle as HANDLE);
                    if let Some(d) = entries[i].deadline {
                        next_deadline = Some(next_deadline.map_or(d, |n| n.min(d)));
                    }
                    i += 1;
                }
            }
        }
        for h in stale {
            let _ = crate::sync::CloseHandle(h as HANDLE);
        }
        if !due.is_empty() {
            for e in due {
                let result = WaitForSingleObject(e.handle as HANDLE, 0);
                e.fire(result);
            }
            continue;
        }

        let timeout_ms = next_deadline.map_or(crate::time::INFINITE, |d| {
            let rem = d.saturating_duration_since(Instant::now());
            // Round up so the wait never ends just short of the deadline.
            let ms = rem.as_nanos().div_ceil(1_000_000);
            ms.min(u128::from(crate::time::INFINITE - 1)) as u32
        });
        // SAFETY: `handles` holds `handles.len()` (1..=64) handles.
        let r = unsafe {
            crate::sync::WaitForMultipleObjects(
                handles.len() as u32,
                handles.as_ptr(),
                FALSE,
                timeout_ms,
            )
        };
        let n = handles.len() as u32;
        let signaled = match r {
            WAIT_OBJECT_0 | WAIT_TIMEOUT => None,
            r if r > WAIT_OBJECT_0 && r < WAIT_OBJECT_0 + n => {
                Some((handles[(r - WAIT_OBJECT_0) as usize], WAIT_OBJECT_0))
            }
            r if r > WAIT_ABANDONED_0 && r < WAIT_ABANDONED_0 + n => {
                Some((handles[(r - WAIT_ABANDONED_0) as usize], WAIT_ABANDONED_0))
            }
            _ => {
                // A handle that cannot be waited on: find it (and any that are
                // signaled) one by one; the callback gets the failure.
                let mut fired = Vec::new();
                {
                    let mut entries = locked(&group.entries);
                    let mut i = 0;
                    while i < entries.len() {
                        let r = WaitForSingleObject(entries[i].handle as HANDLE, 0);
                        if r == WAIT_TIMEOUT {
                            i += 1;
                        } else {
                            fired.push((entries.swap_remove(i), r));
                        }
                    }
                }
                for (e, r) in fired {
                    e.fire(r);
                }
                None
            }
        };
        if let Some((handle, result)) = signaled {
            let entry = {
                let mut entries = locked(&group.entries);
                entries
                    .iter()
                    .position(|e| e.handle == handle as usize)
                    .map(|i| entries.swap_remove(i))
            };
            if let Some(e) = entry {
                e.fire(result);
            }
        }
    }
}

/// # Safety
///
/// `pwa` must be a live pointer from [`CreateThreadpoolWait`].
pub unsafe extern "win64" fn WaitForThreadpoolWaitCallbacks(
    pwa: *mut TP_WAIT,
    fCancelPendingCallbacks: BOOL,
) {
    // SAFETY: `pwa` is a live `Arc<TP_WAIT>`.
    let Some(wait) = (unsafe { pwa.as_ref() }) else {
        return;
    };
    let mut st = wait.calls.lock();
    if fCancelPendingCallbacks != 0 && st.pending {
        st.disarm();
        drop(st);
        kick_wait_groups();
        st = wait.calls.lock();
    }
    wait.calls.wait_idle(st);
}

/// # Safety
///
/// `pwa` must be a live pointer from [`CreateThreadpoolWait`], closed at most once.
pub unsafe extern "win64" fn CloseThreadpoolWait(pwa: *mut TP_WAIT) {
    if pwa.is_null() {
        return;
    }
    // SAFETY: consumes caller's `Arc` ref from `CreateThreadpoolWait`.
    let wait = unsafe { Arc::from_raw(pwa) };
    {
        let mut st = wait.calls.lock();
        st.disarm();
        wait.calls.settle(&st);
    }
    drop(wait);
    kick_wait_groups();
}

pub extern "win64" fn CallbackMayRunLong(pci: *mut c_void) -> BOOL {
    // SAFETY: `pci` is the live instance passed to the running callback, and
    // its pool outlives the callback (the worker holds an `Arc`).
    match unsafe { pci.cast::<TP_CALLBACK_INSTANCE>().as_ref() } {
        Some(instance) => BOOL::from(instance.pool.can_serve_another()),
        None => FALSE,
    }
}

pub extern "win64" fn DisassociateCurrentThreadFromCallback(pci: *mut c_void) {
    // SAFETY: `pci` is the live instance passed to the running callback; only
    // that callback's thread uses it.
    if let Some(instance) = unsafe { pci.cast::<TP_CALLBACK_INSTANCE>().as_ref() } {
        instance.release();
    }
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        TrySubmitThreadpoolCallback, CreateThreadpoolWork, SubmitThreadpoolWork, WaitForThreadpoolWorkCallbacks,
        CloseThreadpoolWork, CreateThreadpoolTimer, SetThreadpoolTimer,
        WaitForThreadpoolTimerCallbacks, CloseThreadpoolTimer, CreateThreadpoolWait,
        SetThreadpoolWait, WaitForThreadpoolWaitCallbacks, CloseThreadpoolWait, CallbackMayRunLong,
        DisassociateCurrentThreadFromCallback,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::thread::tests::event;
    use crate::thread::{ExitThread, FlsAlloc, FlsFree, FlsSetValue};

    const TEN_SECONDS: u32 = 10_000;

    /// Due `ms` from now.
    fn from_now(ms: i64) -> FILETIME {
        FILETIME::from_ticks((-ms * 10_000) as u64)
    }

    #[test]
    fn threadpool_work_items_waiting_on_each_other_all_run() {
        const ITEMS: u32 = 32;
        struct Rendezvous {
            started: Mutex<u32>,
            all_started: Condvar,
            met: AtomicU32,
        }
        unsafe extern "win64" fn cb(_inst: *mut c_void, ctx: *mut c_void, _w: *mut TP_WORK) {
            // SAFETY: `ctx` is the `Rendezvous` the test keeps alive.
            let r = unsafe { &*(ctx as *const Rendezvous) };
            let mut started = r.started.lock().unwrap();
            *started += 1;
            r.all_started.notify_all();
            let (started, waited) = r
                .all_started
                .wait_timeout_while(started, Duration::from_secs(10), |n| *n < ITEMS)
                .unwrap();
            drop(started);
            if !waited.timed_out() {
                r.met.fetch_add(1, Ordering::SeqCst);
            }
        }
        let r = Rendezvous {
            started: Mutex::new(0),
            all_started: Condvar::new(),
            met: AtomicU32::new(0),
        };
        // SAFETY: a callback of the test, given a local that outlives the work.
        let work = unsafe {
            CreateThreadpoolWork(
                Some(cb),
                &r as *const Rendezvous as *mut c_void,
                ptr::null(),
            )
        };
        assert!(!work.is_null());
        for _ in 0..ITEMS {
            // SAFETY: a live work.
            unsafe { SubmitThreadpoolWork(work) };
        }
        // SAFETY: a live work, closed once.
        unsafe {
            WaitForThreadpoolWorkCallbacks(work, FALSE);
            CloseThreadpoolWork(work);
        }
        assert_eq!(r.met.load(Ordering::SeqCst), ITEMS);
    }

    #[test]
    fn cancelled_work_does_not_run() {
        static RAN: AtomicU32 = AtomicU32::new(0);
        unsafe extern "win64" fn callback(_: *mut c_void, gate: *mut c_void, _: *mut TP_WORK) {
            RAN.fetch_add(1, Ordering::SeqCst);
            assert_eq!(WaitForSingleObject(gate, TEN_SECONDS), WAIT_OBJECT_0);
        }
        let gate = event(1);
        let pool = WorkerPool::new(1, 1, POOL_IDLE_TIMEOUT);
        // SAFETY: a callback of the test, and a live work that is closed once.
        unsafe {
            let work = CreateThreadpoolWork(Some(callback), gate, ptr::null());
            for _ in 0..5 {
                (*work).calls.lock().pending += 1;
                pool.submit(PoolJob::Work(tp_share(work), 0));
            }
            crate::sync::parked::until("one callback runs", || RAN.load(Ordering::SeqCst) == 1);
            let address = work as usize;
            let waiter = std::thread::spawn(move || {
                WaitForThreadpoolWorkCallbacks(address as *mut TP_WORK, 1);
            });
            crate::sync::parked::until("the rest is cancelled", || (*work).calls.lock().pending == 0);
            assert!(!waiter.is_finished(), "it waits for the callback that runs");
            assert_eq!(SetEvent(gate), 1);
            waiter.join().unwrap();
            CloseThreadpoolWork(work);
        }
        crate::sync::parked::until("the queue is empty", || pool.lock_state().idle == 1);
        assert_eq!(RAN.load(Ordering::SeqCst), 1);
        assert_eq!(CloseHandle(gate), 1);
    }

    /// The callback tells its context, an auto-reset event, and leaves by `ExitThread`: the pool
    /// goes on, and the thread's Fls callbacks ran.
    #[test]
    fn a_callback_may_exit_its_thread() {
        static FREED: AtomicU32 = AtomicU32::new(0);
        static SLOT: AtomicU32 = AtomicU32::new(0);
        unsafe extern "win64" fn freed(event: *mut c_void) {
            FREED.fetch_add(1, Ordering::SeqCst);
            SetEvent(event);
        }
        unsafe extern "win64" fn callback(_: *mut c_void, event: *mut c_void, _: *mut TP_WORK) {
            FlsSetValue(SLOT.load(Ordering::SeqCst), event);
            ExitThread(3);
        }
        let ended = event(0);
        // SAFETY: callbacks of the test, and a live work that is closed once.
        unsafe {
            SLOT.store(FlsAlloc(Some(freed)), Ordering::SeqCst);
            let work = CreateThreadpoolWork(Some(callback), ended, ptr::null());
            for n in 1..=3 {
                SubmitThreadpoolWork(work);
                assert_eq!(WaitForSingleObject(ended, TEN_SECONDS), WAIT_OBJECT_0);
                assert_eq!(FREED.load(Ordering::SeqCst), n);
            }
            WaitForThreadpoolWorkCallbacks(work, FALSE);
            CloseThreadpoolWork(work);
        }
        assert_eq!(FlsFree(SLOT.load(Ordering::SeqCst)), 1);
        assert_eq!(CloseHandle(ended), 1);
    }

    #[test]
    fn a_timer_fires_when_due_and_again_each_period() {
        unsafe extern "win64" fn callback(_: *mut c_void, event: *mut c_void, _: *mut TP_TIMER) {
            SetEvent(event);
        }
        let fired = event(0);
        // SAFETY: a callback of the test, and a live timer that is closed once.
        unsafe {
            let timer = CreateThreadpoolTimer(Some(callback), fired, ptr::null());
            let start = Instant::now();
            SetThreadpoolTimer(timer, &from_now(30), 0, 0);
            assert_eq!(WaitForSingleObject(fired, TEN_SECONDS), WAIT_OBJECT_0);
            assert!(start.elapsed() >= Duration::from_millis(30), "{:?}", start.elapsed());
            assert_eq!(WaitForSingleObject(fired, 30), WAIT_TIMEOUT, "no period");

            let start = Instant::now();
            SetThreadpoolTimer(timer, &from_now(5), 10, 0);
            for _ in 0..4 {
                assert_eq!(WaitForSingleObject(fired, TEN_SECONDS), WAIT_OBJECT_0);
            }
            assert!(start.elapsed() >= Duration::from_millis(35), "{:?}", start.elapsed());
            // It is armed for as long as it lives; only a callback is waited for.
            WaitForThreadpoolTimerCallbacks(timer, FALSE);
            SetThreadpoolTimer(timer, ptr::null(), 0, 0);
            WaitForThreadpoolTimerCallbacks(timer, 1);
            WaitForSingleObject(fired, 0);
            assert_eq!(WaitForSingleObject(fired, 40), WAIT_TIMEOUT, "stopped");
            CloseThreadpoolTimer(timer);
        }
        assert_eq!(CloseHandle(fired), 1);
    }

    #[test]
    fn a_wait_runs_its_callback_once_when_signalled_or_timed_out() {
        static RESULT: AtomicU32 = AtomicU32::new(u32::MAX);
        unsafe extern "win64" fn callback(_: *mut c_void, done: *mut c_void, _: *mut TP_WAIT, result: u32) {
            RESULT.store(result, Ordering::SeqCst);
            SetEvent(done);
        }
        let (object, done) = (event(0), event(0));
        // SAFETY: a callback of the test, and a live wait that is closed once.
        unsafe {
            let wait = CreateThreadpoolWait(Some(callback), done, ptr::null());
            SetThreadpoolWait(wait, object, ptr::null());
            WaitForThreadpoolWaitCallbacks(wait, FALSE);
            assert_eq!(WaitForSingleObject(done, 20), WAIT_TIMEOUT, "not signalled");
            SetEvent(object);
            assert_eq!(WaitForSingleObject(done, TEN_SECONDS), WAIT_OBJECT_0);
            assert_eq!(RESULT.load(Ordering::SeqCst), WAIT_OBJECT_0);
            SetEvent(object);
            assert_eq!(WaitForSingleObject(done, 20), WAIT_TIMEOUT, "one arm, one callback");
            assert_eq!(WaitForSingleObject(object, 0), WAIT_OBJECT_0, "its signal is untouched");

            SetThreadpoolWait(wait, object, &from_now(20));
            assert_eq!(WaitForSingleObject(done, TEN_SECONDS), WAIT_OBJECT_0);
            assert_eq!(RESULT.load(Ordering::SeqCst), WAIT_TIMEOUT);

            SetThreadpoolWait(wait, object, ptr::null());
            SetThreadpoolWait(wait, ptr::null_mut(), ptr::null());
            WaitForThreadpoolWaitCallbacks(wait, 1);
            SetEvent(object);
            assert_eq!(WaitForSingleObject(done, 20), WAIT_TIMEOUT, "disarmed");
            CloseThreadpoolWait(wait);
        }
        assert_eq!(CloseHandle(object), 1);
        assert_eq!(CloseHandle(done), 1);
    }
}
