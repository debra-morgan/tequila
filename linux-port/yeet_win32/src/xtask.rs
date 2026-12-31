//! XTaskQueue: ports that run callbacks on the Win32 thread pool, in order, when dispatched, or at
//! once; delayed callbacks; termination. src/runtime/xtask_pc.h declares it for the C, and
//! notes/runtime.md has the design.
//!
//! No lock is held while a title callback runs.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/xasync.rs (GPL-3.0-or-later,
//! rust/pengvin/LICENSE); the changes are in rust/pengvin/PORT-CHANGES.md.

use std::cell::RefCell;
use std::cmp::{Ordering as CmpOrdering, Reverse};
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once, Weak};
use std::time::{Duration, Instant};

use crate::HRESULT;
use crate::sys::{self, locked as lock};
use crate::xgameruntime::{E_ABORT, E_INVALIDARG, E_NOTIMPL, S_OK, log, put};

pub const WORK: u32 = 0;
pub const COMPLETION: u32 = 1;
const INFINITE: u32 = u32::MAX;

/// A queue's id as a pointer; never dereferenced.
pub type QueueHandle = *const c_void;
pub type PortHandle = *const c_void;
pub type Callback = unsafe extern "win64" fn(*mut c_void, bool);
pub type MonitorCallback = unsafe extern "win64" fn(*mut c_void, QueueHandle, u32);
pub type TerminatedCallback = unsafe extern "win64" fn(*mut c_void);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Manual,
    ThreadPool,
    Serialized,
    Immediate,
}

impl Mode {
    fn from_raw(mode: u32) -> Option<Mode> {
        [Mode::Manual, Mode::ThreadPool, Mode::Serialized, Mode::Immediate].get(mode as usize).copied()
    }
}

enum TaskWork {
    Title { context: usize, callback: Callback },
    /// The runtime's own; told whether it is canceled.
    Own(Box<dyn FnOnce(bool) + Send>),
}

/// An accepted callback: counted in its queue's lifecycle until it has run.
struct Task {
    work: TaskWork,
    queue: Arc<Queue>,
    port: u32,
}

thread_local! {
    /// The queues whose callbacks this thread is inside of.
    static RUNNING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

impl Task {
    fn port(&self) -> &Arc<Port> {
        &self.queue.ports[self.port as usize]
    }

    fn run(self) {
        let canceled = self.queue.lifecycle.is_terminating() || self.port().is_terminated();
        let Task { work, queue, .. } = self;
        RUNNING.with_borrow_mut(|running| running.push(queue.id));
        match work {
            // SAFETY: the title's callback, with the context it gave.
            TaskWork::Title { context, callback } => unsafe { callback(context as *mut c_void, canceled) },
            TaskWork::Own(work) => work(canceled),
        }
        RUNNING.with_borrow_mut(|running| running.pop());
        queue.lifecycle.finished_one();
    }

    /// To its port, telling the monitors first.
    fn deliver(self) {
        // Copied out: a monitor may unregister itself.
        let monitors = lock(&self.queue.monitors).clone();
        for (_, context, callback) in monitors {
            // SAFETY: the title's callback, with the context it gave.
            unsafe { callback(context as *mut c_void, self.queue.handle(), self.port) };
        }
        let port = Arc::clone(self.port());
        port.submit(self);
    }
}

/// One XTaskQueueTerminate's callback.
struct Term {
    callback: Option<(usize, TerminatedCallback)>,
    done: Arc<AtomicBool>,
}

#[derive(Default)]
struct LifecycleInner {
    /// Accepted callbacks that have not returned.
    outstanding: usize,
    /// In the order Terminate was called.
    terms: Vec<Term>,
    /// Counts callbacks that landed in a Manual port after the termination, for `terminate`'s wait.
    arrivals: u64,
}

#[derive(Default)]
struct QueueLifecycle {
    inner: Mutex<LifecycleInner>,
    changed: Condvar,
    /// Set under `inner`.
    terminating: AtomicBool,
}

impl QueueLifecycle {
    fn is_terminating(&self) -> bool {
        self.terminating.load(Ordering::SeqCst)
    }

    fn accept(&self, port: &Port) -> bool {
        let mut inner = lock(&self.inner);
        if self.is_terminating() || port.is_terminated() {
            return false;
        }
        inner.outstanding += 1;
        true
    }

    fn finished_one(&self) {
        let terms = {
            let mut inner = lock(&self.inner);
            inner.outstanding -= 1;
            if inner.outstanding != 0 || !self.is_terminating() {
                return;
            }
            std::mem::take(&mut inner.terms)
        };
        self.run_terms(terms);
    }

    fn run_terms(&self, terms: Vec<Term>) {
        for Term { callback, done } in terms {
            if let Some((context, callback)) = callback {
                // SAFETY: the title's callback, with the context it gave.
                unsafe { callback(context as *mut c_void) };
            }
            let _inner = lock(&self.inner);
            done.store(true, Ordering::SeqCst);
            self.changed.notify_all();
        }
    }

    fn arrived(&self) {
        let mut inner = lock(&self.inner);
        if self.is_terminating() {
            inner.arrivals += 1;
            self.changed.notify_all();
        }
    }
}

struct Port {
    mode: Mode,
    /// The queue that made the port was terminated (a composite's termination leaves it).
    terminated: AtomicBool,
    /// Manual and Serialized.
    tasks: Mutex<VecDeque<Task>>,
    /// Serialized: a pool callback is running `tasks`. Changed under `tasks`.
    draining: AtomicBool,
    ready: Condvar,
}

impl Port {
    fn new(mode: Mode) -> Arc<Port> {
        Arc::new(Port {
            mode,
            terminated: AtomicBool::new(false),
            tasks: Mutex::default(),
            draining: AtomicBool::new(false),
            ready: Condvar::new(),
        })
    }

    fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::SeqCst)
    }

    fn submit(self: Arc<Self>, task: Task) {
        match self.mode {
            Mode::Immediate => task.run(),
            Mode::ThreadPool => on_pool(move || task.run()),
            Mode::Serialized => {
                let idle = {
                    let mut tasks = lock(&self.tasks);
                    tasks.push_back(task);
                    !self.draining.swap(true, Ordering::Relaxed)
                };
                if idle {
                    on_pool(move || self.drain());
                }
            }
            Mode::Manual => {
                let queue = Arc::clone(&task.queue);
                lock(&self.tasks).push_back(task);
                self.ready.notify_one();
                queue.lifecycle.arrived();
            }
        }
    }

    /// Serialized: one pool callback at a time, in order.
    fn drain(&self) {
        loop {
            let task = {
                let mut tasks = lock(&self.tasks);
                let task = tasks.pop_front();
                self.draining.store(task.is_some(), Ordering::Relaxed);
                task
            };
            match task {
                Some(task) => task.run(),
                None => return,
            }
        }
    }

    fn take(&self, timeout_ms: u32, ended: impl Fn() -> bool) -> Option<Task> {
        let waiting = |t: &mut VecDeque<Task>| t.is_empty() && !ended();
        let tasks = lock(&self.tasks);
        let mut tasks = if timeout_ms == INFINITE {
            self.ready.wait_while(tasks, waiting).unwrap_or_else(|e| e.into_inner())
        } else {
            let timeout = Duration::from_millis(timeout_ms.into());
            self.ready.wait_timeout_while(tasks, timeout, waiting).unwrap_or_else(|e| e.into_inner()).0
        };
        tasks.pop_front()
    }

    /// The first callback of `queue` waiting here (a composite's port has others' too).
    fn take_of(&self, queue: &Arc<Queue>) -> Option<Task> {
        let mut tasks = lock(&self.tasks);
        let at = tasks.iter().position(|task| Arc::ptr_eq(&task.queue, queue))?;
        tasks.remove(at)
    }

    /// Ends the waits under way of a terminated queue. The lock: no wait misses both flag and wake.
    fn wake(&self) {
        let _tasks = lock(&self.tasks);
        self.ready.notify_all();
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// On a thread of the process's default pool; here and now if the pool takes no more.
fn on_pool(job: impl FnOnce() + Send + 'static) {
    if let Err(job) = pool::submit(Box::new(job)) {
        log(&format!("XTaskQueue: the thread pool refused a callback ({}); running it here", sys::last_error()));
        job();
    }
}

#[cfg(windows)]
mod pool {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use super::Job;

    type SimpleCallback = unsafe extern "system" fn(*mut c_void, *mut c_void);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn TrySubmitThreadpoolCallback(run: SimpleCallback, context: *mut c_void, environment: *mut c_void) -> i32;
        fn CallbackMayRunLong(instance: *mut c_void) -> i32;
    }

    unsafe extern "system" fn run(instance: *mut c_void, context: *mut c_void) {
        // Title callbacks may block (XSAPI waits on HTTP); told so, the pool adds threads.
        // SAFETY: the pool's instance; the context is `submit`'s box, run once.
        let job = unsafe {
            CallbackMayRunLong(instance);
            Box::from_raw(context.cast::<Job>())
        };
        job();
    }

    pub fn submit(job: Job) -> Result<(), Job> {
        let context = Box::into_raw(Box::new(job));
        // SAFETY: `run` takes the box back; the null environment is the default pool.
        if unsafe { TrySubmitThreadpoolCallback(run, context.cast(), null_mut()) } != 0 {
            return Ok(());
        }
        // SAFETY: refused, so still ours.
        Err(*unsafe { Box::from_raw(context) })
    }
}

/// On Linux, a thread for each callback, which may run the title's code.
#[cfg(not(windows))]
mod pool {
    use std::sync::{Arc, Mutex};

    use super::{Job, lock};

    pub fn submit(job: Job) -> Result<(), Job> {
        // Shared, to have it back if there is no thread.
        let job = Arc::new(Mutex::new(Some(job)));
        let theirs = Arc::clone(&job);
        let take = |job: &Mutex<Option<Job>>| lock(job).take();
        let run = move || {
            if let Some(job) = take(&theirs) {
                job();
            }
        };
        match yeet_kernel32::spawn_title_thread("xtaskqueue", 0, run) {
            Ok(_) => Ok(()),
            Err(_) => take(&job).map_or(Ok(()), Err),
        }
    }
}

struct TimerEntry {
    due: Instant,
    seq: u64,
    task: Task,
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        (self.due, self.seq) == (other.due, other.seq)
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        (self.due, self.seq).cmp(&(other.due, other.seq))
    }
}

struct TimerState {
    entries: BinaryHeap<Reverse<TimerEntry>>,
    next_seq: u64,
    started: bool,
}

struct TimerWheel {
    state: Mutex<TimerState>,
    wake: Condvar,
}

static TIMERS: TimerWheel = TimerWheel {
    state: Mutex::new(TimerState { entries: BinaryHeap::new(), next_seq: 0, started: false }),
    wake: Condvar::new(),
};

impl TimerWheel {
    /// Gives the task back if there is no thread to wait for it.
    fn schedule(&'static self, task: Task, delay_ms: u32) -> Result<(), Task> {
        let mut state = lock(&self.state);
        if !state.started {
            state.started = sys::spawn("xtaskqueue timer", || TIMERS.run());
            if !state.started {
                return Err(task);
            }
        }
        // Checked under the lock: either this sees the termination, or `flush` sees the entry.
        let delay_ms = if task.queue.lifecycle.is_terminating() { 0 } else { delay_ms };
        let due = Instant::now() + Duration::from_millis(delay_ms.into());
        let seq = state.next_seq;
        state.next_seq += 1;
        state.entries.push(Reverse(TimerEntry { due, seq, task }));
        self.wake.notify_one();
        Ok(())
    }

    /// The delayed callbacks of a terminated queue are due now.
    fn flush(&self, queue: &Arc<Queue>) {
        let mut state = lock(&self.state);
        let now = Instant::now();
        let mut entries = std::mem::take(&mut state.entries).into_vec();
        for Reverse(entry) in &mut entries {
            if Arc::ptr_eq(&entry.task.queue, queue) {
                entry.due = entry.due.min(now);
            }
        }
        state.entries = entries.into();
        self.wake.notify_one();
    }

    fn run(&self) {
        let mut state = lock(&self.state);
        loop {
            let Some(Reverse(top)) = state.entries.peek() else {
                state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let wait = top.due.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                state = self.wake.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            let entry = state.entries.pop();
            // Callbacks (Immediate ports, monitors) may submit or terminate.
            drop(state);
            if let Some(Reverse(entry)) = entry {
                entry.task.deliver();
            }
            state = lock(&self.state);
        }
    }
}

/// A queue handle is this queue's `id` as a pointer: opaque, resolved through [`LIVE`].
pub struct Queue {
    /// From [`NEXT_QUEUE`], never reused.
    id: usize,
    ports: [Arc<Port>; 2],
    /// False for a composite.
    owns_ports: bool,
    monitors: Mutex<Vec<(u64, usize, MonitorCallback)>>,
    lifecycle: QueueLifecycle,
}

static NEXT_QUEUE: AtomicUsize = AtomicUsize::new(1);

/// Every queue alive, by id, whoever holds it: the title (see [`HANDLES`]) or the runtime itself
/// (a queued callback, an async call, the process queue). A handle resolves through here, so it is
/// usable while the queue lives and refused after, its id never given again.
static LIVE: Mutex<BTreeMap<usize, Weak<Queue>>> = Mutex::new(BTreeMap::new());

impl Queue {
    fn new(ports: [Arc<Port>; 2], owns_ports: bool) -> Arc<Queue> {
        static FIRST: Once = Once::new();
        FIRST.call_once(|| {
            let [work, completion] = [&ports[0], &ports[1]].map(|port| port.mode);
            log(&format!("XTaskQueue: the Rust runtime made its first queue ({work:?}/{completion:?})"));
        });
        let queue = Arc::new(Queue {
            id: NEXT_QUEUE.fetch_add(1, Ordering::Relaxed),
            ports,
            owns_ports,
            monitors: Mutex::default(),
            lifecycle: QueueLifecycle::default(),
        });
        lock(&LIVE).insert(queue.id, Arc::downgrade(&queue));
        queue
    }

    fn handle(&self) -> QueueHandle {
        std::ptr::without_provenance(self.id)
    }

    fn submit_work(self: &Arc<Self>, port: u32, delay_ms: u32, work: TaskWork) -> HRESULT {
        let Some(at) = self.ports.get(port as usize) else {
            return E_INVALIDARG;
        };
        if !self.lifecycle.accept(at) {
            return E_ABORT;
        }
        let task = Task { work, queue: Arc::clone(self), port };
        let due = if delay_ms == 0 { Err(task) } else { TIMERS.schedule(task, delay_ms) };
        if let Err(task) = due {
            if delay_ms != 0 {
                log("XTaskQueue: no thread for delayed callbacks; one runs at once");
            }
            task.deliver();
        }
        S_OK
    }

    /// The runtime's own work; dropped without a run on an error.
    pub fn submit(self: &Arc<Self>, port: u32, delay_ms: u32, work: impl FnOnce(bool) + Send + 'static) -> HRESULT {
        self.submit_work(port, delay_ms, TaskWork::Own(Box::new(work)))
    }

    /// Refuses new callbacks, cancels those waiting, and calls `callback` once the last has returned.
    fn terminate(self: &Arc<Self>, wait: bool, callback: Option<(usize, TerminatedCallback)>) {
        // Inside one of this queue's callbacks a wait would be for itself: the termination ends when
        // that callback returns.
        let wait = wait && !RUNNING.with_borrow(|running| running.contains(&self.id));
        let done = Arc::new(AtomicBool::new(false));
        let term = Term { callback, done: Arc::clone(&done) };
        let (first, over) = {
            let mut inner = lock(&self.lifecycle.inner);
            let first = !self.lifecycle.terminating.swap(true, Ordering::SeqCst);
            if first && self.owns_ports {
                for port in &self.ports {
                    port.terminated.store(true, Ordering::SeqCst);
                }
            }
            if inner.outstanding == 0 {
                (first, Some(term))
            } else {
                inner.terms.push(term);
                (first, None)
            }
        };
        if first {
            TIMERS.flush(self);
            for port in &self.ports {
                port.wake();
            }
        }
        match over {
            Some(term) if wait || callback.is_none() => return self.lifecycle.run_terms(vec![term]),
            Some(term) => {
                // The title is called back after Terminate returns.
                let queue = Arc::clone(self);
                return on_pool(move || queue.lifecycle.run_terms(vec![term]));
            }
            None if !wait => return,
            None => {}
        }
        // Nobody else may run what waits in the Manual ports, so it runs here, until the last callback
        // (perhaps on another thread) has ended the termination.
        loop {
            let seen = lock(&self.lifecycle.inner).arrivals;
            for port in self.ports.iter().filter(|port| port.mode == Mode::Manual) {
                while let Some(task) = port.take_of(self) {
                    task.run();
                }
            }
            let inner = lock(&self.lifecycle.inner);
            let waiting = |inner: &mut LifecycleInner| !done.load(Ordering::SeqCst) && inner.arrivals == seen;
            drop(self.lifecycle.changed.wait_while(inner, waiting));
            if done.load(Ordering::SeqCst) {
                return;
            }
        }
    }
}

/// The last reference is gone. Never drop an `Arc<Queue>` while holding [`LIVE`]: this takes it.
impl Drop for Queue {
    fn drop(&mut self) {
        lock(&LIVE).remove(&self.id);
    }
}

/// The process queue, with a handle of the runtime's own: `None` until first used (then a thread-pool
/// queue), `Some(None)` once the title clears it.
static PROCESS_QUEUE: Mutex<Option<Option<Arc<Queue>>>> = Mutex::new(None);

fn process_queue() -> Option<Arc<Queue>> {
    lock(&PROCESS_QUEUE)
        .get_or_insert_with(|| {
            let queue = Queue::new([Mode::ThreadPool; 2].map(Port::new), true);
            hand_out(Arc::clone(&queue));
            Some(queue)
        })
        .clone()
}

/// The queues with open handles, by id, with their count. Closing the last one terminates the queue.
static HANDLES: Mutex<BTreeMap<usize, (Arc<Queue>, usize)>> = Mutex::new(BTreeMap::new());

fn hand_out(queue: Arc<Queue>) -> QueueHandle {
    let handle = queue.handle();
    lock(&HANDLES).entry(queue.id).or_insert((queue, 0)).1 += 1;
    handle
}

/// The queue of a handle; null is the process queue.
pub fn queue(handle: QueueHandle) -> Option<Arc<Queue>> {
    if handle.is_null() {
        return process_queue();
    }
    let queue = lock(&LIVE).get(&handle.addr()).and_then(Weak::upgrade);
    if queue.is_none() {
        log(&format!("XTaskQueue: invalid queue handle {handle:p}"));
    }
    queue
}

/// A handle of the runtime's own, closed when dropped.
pub struct Held(Arc<Queue>);

impl Held {
    pub fn queue(&self) -> &Arc<Queue> {
        &self.0
    }

    pub fn handle(&self) -> QueueHandle {
        self.0.handle()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        XTaskQueueCloseHandle(self.0.handle());
    }
}

/// The process queue, with a handle that keeps it from ending when the title replaces it.
pub fn hold_process_queue() -> Option<Held> {
    loop {
        let queue = process_queue()?;
        let current = lock(&PROCESS_QUEUE);
        // Under the lock its handle is still open: whoever replaces it closes that afterwards.
        if matches!(&*current, Some(Some(now)) if Arc::ptr_eq(now, &queue)) {
            hand_out(Arc::clone(&queue));
            return Some(Held(queue));
        }
    }
}

/// The port behind a port handle from [`XTaskQueueGetPort`], of a live queue.
fn port(handle: PortHandle) -> Option<Arc<Port>> {
    let live = lock(&LIVE).values().filter_map(Weak::upgrade).collect::<Vec<_>>();
    live.iter().flat_map(|queue| &queue.ports).find(|port| Arc::as_ptr(port).cast() == handle).cloned()
}

// The API. `out` pointers are the title's: null or writable.

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueCreate(work: u32, completion: u32, out: *mut QueueHandle) -> HRESULT {
    let (Some(work), Some(completion)) = (Mode::from_raw(work), Mode::from_raw(completion)) else {
        return E_INVALIDARG;
    };
    if out.is_null() {
        return E_INVALIDARG;
    }
    let queue = Queue::new([Port::new(work), Port::new(completion)], true);
    // SAFETY: the caller's pointer.
    unsafe { put(out, hand_out(queue)) }
}

/// A port handle points at the port, which its queue keeps alive.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueGetPort(handle: QueueHandle, port: u32, out: *mut PortHandle) -> HRESULT {
    // SAFETY: the caller's pointer.
    if port > COMPLETION || unsafe { put(out, null_mut::<c_void>().cast_const()) } != S_OK {
        return E_INVALIDARG;
    }
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    // SAFETY: the caller's pointer.
    unsafe { put(out, Arc::as_ptr(&queue.ports[port as usize]).cast()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueCreateComposite(
    work: PortHandle,
    completion: PortHandle,
    out: *mut QueueHandle,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let (Some(work), Some(completion)) = (port(work), port(completion)) else {
        return E_INVALIDARG;
    };
    // SAFETY: the caller's pointer.
    unsafe { put(out, hand_out(Queue::new([work, completion], false))) }
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueDuplicateHandle(handle: QueueHandle, out: *mut QueueHandle) -> HRESULT {
    // SAFETY: the caller's pointer.
    if unsafe { put(out, null_mut::<c_void>().cast_const()) } != S_OK {
        return E_INVALIDARG;
    }
    match queue(handle) {
        // SAFETY: the caller's pointer.
        Some(queue) => unsafe { put(out, hand_out(queue)) },
        None => E_INVALIDARG,
    }
}

/// The last handle terminates the queue without waiting; what is still queued runs canceled.
#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueCloseHandle(handle: QueueHandle) {
    if handle.is_null() {
        return;
    }
    let closed = {
        let mut handles = lock(&HANDLES);
        let Some((_, held)) = handles.get_mut(&handle.addr()) else {
            drop(handles);
            return log(&format!("XTaskQueueCloseHandle: invalid queue handle {handle:p}"));
        };
        *held -= 1;
        if *held == 0 { handles.remove(&handle.addr()) } else { None }
    };
    if let Some((queue, _)) = closed {
        queue.terminate(false, None);
    }
}

/// False if nothing came in time, or the queue was terminated (which ends a wait under way).
#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueDispatch(handle: QueueHandle, port: u32, timeout_ms: u32) -> bool {
    if port > COMPLETION {
        return false;
    }
    let Some(queue) = queue(handle) else {
        return false;
    };
    let port = &queue.ports[port as usize];
    if port.mode != Mode::Manual {
        return false;
    }
    let task = port.take(timeout_ms, || queue.lifecycle.is_terminating() || port.is_terminated());
    task.map(Task::run).is_some()
}

#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueSubmitCallback(
    handle: QueueHandle,
    port: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    XTaskQueueSubmitDelayedCallback(handle, port, 0, context, callback)
}

#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueSubmitDelayedCallback(
    handle: QueueHandle,
    port: u32,
    delay_ms: u32,
    context: *mut c_void,
    callback: Option<Callback>,
) -> HRESULT {
    match (queue(handle), callback) {
        (Some(queue), Some(callback)) => {
            queue.submit_work(port, delay_ms, TaskWork::Title { context: context as usize, callback })
        }
        _ => E_INVALIDARG,
    }
}

/// Nothing in the title waits on a handle through a queue.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueRegisterWaiter(
    _: QueueHandle,
    _port: u32,
    _wait_handle: *mut c_void,
    _context: *mut c_void,
    _callback: Option<Callback>,
    token: *mut u64,
) -> HRESULT {
    // SAFETY: the caller's pointer.
    unsafe { put(token, 0) };
    log("XTaskQueueRegisterWaiter: not implemented (no caller in the title)");
    E_NOTIMPL
}

#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueUnregisterWaiter(_: QueueHandle, _token: u64) {}

#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueTerminate(
    handle: QueueHandle,
    wait: u8,
    context: *mut c_void,
    callback: Option<TerminatedCallback>,
) -> HRESULT {
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    queue.terminate(wait != 0, callback.map(|callback| (context as usize, callback)));
    S_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueRegisterMonitor(
    handle: QueueHandle,
    context: *mut c_void,
    callback: Option<MonitorCallback>,
    token: *mut u64,
) -> HRESULT {
    static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
    // SAFETY: the caller's pointer.
    let (Some(callback), S_OK) = (callback, unsafe { put(token, 0) }) else {
        return E_INVALIDARG;
    };
    let Some(queue) = queue(handle) else {
        return E_INVALIDARG;
    };
    let id = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    lock(&queue.monitors).push((id, context as usize, callback));
    // SAFETY: the caller's pointer.
    unsafe { put(token, id) }
}

#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueUnregisterMonitor(handle: QueueHandle, token: u64) {
    if let Some(queue) = queue(handle) {
        lock(&queue.monitors).retain(|m| m.0 != token);
    }
}

/// A new handle, which the caller closes.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn XTaskQueueGetCurrentProcessTaskQueue(out: *mut QueueHandle) -> bool {
    // SAFETY: the caller's pointer.
    unsafe { XTaskQueueDuplicateHandle(null_mut(), out) == S_OK }
}

/// The runtime keeps a handle of its own; null clears the process queue.
#[unsafe(no_mangle)]
pub extern "win64" fn XTaskQueueSetCurrentProcessTaskQueue(handle: QueueHandle) {
    let new = if handle.is_null() {
        None
    } else {
        let Some(queue) = queue(handle) else { return };
        hand_out(Arc::clone(&queue));
        Some(queue)
    };
    let old = lock(&PROCESS_QUEUE).replace(new);
    if let Some(Some(old)) = old {
        XTaskQueueCloseHandle(old.handle());
    }
}

#[cfg(test)]
pub mod tests;
