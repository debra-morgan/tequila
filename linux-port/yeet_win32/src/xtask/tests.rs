use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, ThreadId};

use super::*;

pub const MANUAL: u32 = 0;
pub const POOL: u32 = 1;
pub const SERIALIZED: u32 = 2;
pub const IMMEDIATE: u32 = 3;

pub fn create(work: u32, completion: u32) -> QueueHandle {
    let mut out = std::ptr::null();
    // SAFETY: a local to write to.
    assert_eq!(unsafe { XTaskQueueCreate(work, completion, &mut out) }, S_OK);
    out
}

struct Ran {
    what: usize,
    canceled: bool,
    thread: ThreadId,
}

/// Reports what ran, where; `what` is only a number.
struct Report {
    what: usize,
    to: Sender<Ran>,
}

unsafe extern "win64" fn report(context: *mut c_void, canceled: bool) {
    // SAFETY: `submit`'s box, given to one callback.
    let report = unsafe { Box::from_raw(context.cast::<Report>()) };
    let _ = report.to.send(Ran { what: report.what, canceled, thread: thread::current().id() });
}

fn submit(queue: QueueHandle, port: u32, delay: u32, what: usize, to: &Sender<Ran>) -> HRESULT {
    let context = Box::into_raw(Box::new(Report { what, to: to.clone() }));
    let hr = XTaskQueueSubmitDelayedCallback(queue, port, delay, context.cast(), Some(report));
    if hr < 0 {
        // SAFETY: refused, so still ours.
        drop(unsafe { Box::from_raw(context) });
    }
    hr
}

fn all(from: Receiver<Ran>) -> Vec<(usize, bool)> {
    from.into_iter().map(|ran| (ran.what, ran.canceled)).collect()
}

unsafe extern "win64" fn tell(context: *mut c_void) {
    // A sender of its own: the test may end, with its sender, as soon as it has the message.
    // SAFETY: a sender that is there until the message is.
    let to = unsafe { &*context.cast::<Sender<usize>>() }.clone();
    let _ = to.send(0);
}

fn told(to: &Sender<usize>) -> *mut c_void {
    std::ptr::from_ref(to).cast_mut().cast()
}

#[test]
fn a_manual_port_runs_what_is_dispatched_in_order() {
    let queue = create(MANUAL, MANUAL);
    let (to, from) = channel();
    assert!(!XTaskQueueDispatch(queue, WORK, 0));
    for what in 0..3 {
        assert_eq!(submit(queue, WORK, 0, what, &to), S_OK);
    }
    assert!(!XTaskQueueDispatch(queue, COMPLETION, 0) && !XTaskQueueDispatch(queue, 2, 0));
    assert!(from.try_recv().is_err());
    for what in 0..3 {
        assert!(XTaskQueueDispatch(queue, WORK, 0));
        let ran = from.try_recv().unwrap();
        assert_eq!((ran.what, ran.canceled, ran.thread), (what, false, thread::current().id()));
    }
    assert!(!XTaskQueueDispatch(queue, WORK, 1));
    XTaskQueueCloseHandle(queue);
}

#[test]
fn a_waiting_dispatch_gets_a_callback_and_ends_with_the_queue() {
    let queue = create(MANUAL, MANUAL);
    let address = queue.addr();
    let (to, from) = channel();
    let waiter = thread::spawn(move || {
        let queue = std::ptr::without_provenance(address);
        let mut ran = 0;
        while XTaskQueueDispatch(queue, WORK, INFINITE) {
            ran += 1;
        }
        ran
    });
    submit(queue, WORK, 0, 1, &to);
    assert!(!from.recv().unwrap().canceled);
    assert_eq!(XTaskQueueTerminate(queue, 0, null_mut(), None), S_OK);
    assert_eq!(waiter.join().unwrap(), 1);
    XTaskQueueCloseHandle(queue);
}

#[test]
fn immediate_runs_inside_the_submit() {
    let queue = create(IMMEDIATE, IMMEDIATE);
    let (to, from) = channel();
    submit(queue, WORK, 0, 7, &to);
    let ran = from.try_recv().unwrap();
    assert_eq!((ran.what, ran.thread), (7, thread::current().id()));
    assert!(!XTaskQueueDispatch(queue, WORK, 0));
    XTaskQueueCloseHandle(queue);
}

#[test]
fn serialized_keeps_the_order_one_at_a_time() {
    static INSIDE: AtomicUsize = AtomicUsize::new(0);
    let queue = queue(create(SERIALIZED, POOL)).unwrap();
    let (to, from) = channel();
    for what in 0..500 {
        let to = to.clone();
        let hr = queue.submit(WORK, 0, move |_| {
            assert_eq!(INSIDE.fetch_add(1, Ordering::SeqCst), 0);
            thread::yield_now();
            INSIDE.fetch_sub(1, Ordering::SeqCst);
            let _ = to.send(what);
        });
        assert_eq!(hr, S_OK);
    }
    drop(to);
    assert_eq!(from.into_iter().collect::<Vec<i32>>(), (0..500).collect::<Vec<_>>());
    XTaskQueueCloseHandle(queue.handle());
}

/// Each waits for all the others, so none may wait for a thread.
#[test]
fn pool_callbacks_run_side_by_side() {
    let queue = queue(create(POOL, POOL)).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(33));
    for _ in 0..32 {
        let barrier = Arc::clone(&barrier);
        queue.submit(WORK, 0, move |_| _ = barrier.wait());
    }
    barrier.wait();
    XTaskQueueCloseHandle(queue.handle());
}

#[test]
fn delayed_callbacks_run_when_due() {
    let queue = create(POOL, MANUAL);
    let (to, from) = channel();
    let start = Instant::now();
    for (what, delay) in [(3, 60), (1, 20), (2, 40)] {
        submit(queue, COMPLETION, delay, what, &to);
    }
    drop(to);
    assert!(!XTaskQueueDispatch(queue, COMPLETION, 0));
    for due in [20, 40, 60] {
        assert!(XTaskQueueDispatch(queue, COMPLETION, INFINITE));
        assert!(start.elapsed() >= Duration::from_millis(due));
    }
    assert_eq!(all(from), [(1, false), (2, false), (3, false)]);
    XTaskQueueCloseHandle(queue);
}

#[test]
fn a_waiting_terminate_cancels_all_that_waits() {
    let queue = create(MANUAL, POOL);
    let ((to, from), (over, ended)) = (channel(), channel());
    submit(queue, WORK, 0, 1, &to);
    submit(queue, WORK, u32::MAX, 2, &to);
    submit(queue, COMPLETION, u32::MAX, 3, &to);
    assert_eq!(XTaskQueueTerminate(queue, 1, told(&over), Some(tell)), S_OK);
    assert_eq!(ended.try_recv(), Ok(0));
    assert_eq!(submit(queue, WORK, 0, 4, &to), E_ABORT);
    drop(to);
    let mut ran = all(from);
    ran.sort_unstable();
    assert_eq!(ran, [(1, true), (2, true), (3, true)]);
    XTaskQueueCloseHandle(queue);
}

/// As the title shuts a queue down (FUN_142212c90).
#[test]
fn a_terminate_ends_with_the_last_dispatched_callback() {
    let queue = create(MANUAL, MANUAL);
    let ((to, from), (over, ended)) = (channel(), channel());
    submit(queue, COMPLETION, 0, 1, &to);
    submit(queue, COMPLETION, 0, 2, &to);
    XTaskQueueTerminate(queue, 0, told(&over), Some(tell));
    XTaskQueueTerminate(queue, 0, told(&over), Some(tell));
    assert!(XTaskQueueDispatch(queue, COMPLETION, 0) && ended.try_recv().is_err());
    assert!(XTaskQueueDispatch(queue, COMPLETION, 0));
    assert_eq!((ended.try_recv(), ended.try_recv()), (Ok(0), Ok(0)));
    assert!(!XTaskQueueDispatch(queue, COMPLETION, INFINITE));
    // Nothing left: told from another thread.
    XTaskQueueTerminate(queue, 0, told(&over), Some(tell));
    assert_eq!(ended.recv(), Ok(0));
    drop(to);
    assert_eq!(all(from), [(1, true), (2, true)]);
    XTaskQueueCloseHandle(queue);
}

#[test]
fn a_terminate_inside_its_own_callback_does_not_wait_for_itself() {
    let queue = queue(create(POOL, POOL)).unwrap();
    let (over, ended) = channel::<usize>();
    let over = Box::leak(Box::new(over));
    let context = told(over) as usize;
    let inner = Arc::clone(&queue);
    queue.submit(WORK, 0, move |_| {
        XTaskQueueTerminate(inner.handle(), 1, context as *mut c_void, Some(tell));
    });
    assert_eq!(ended.recv(), Ok(0));
    XTaskQueueCloseHandle(queue.handle());
}

#[test]
fn racing_submits_run_once_each_or_are_refused() {
    for round in 0..200 {
        let queue = create([MANUAL, POOL, SERIALIZED][round % 3], POOL);
        let address = queue.addr();
        let (to, from) = channel();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let to = to.clone();
                thread::spawn(move || {
                    let queue = std::ptr::without_provenance(address);
                    (0..50).filter(|n| submit(queue, WORK, n % 2, 0, &to) == S_OK).count()
                })
            })
            .collect();
        drop(to);
        XTaskQueueTerminate(queue, 1, null_mut(), None);
        // The wait is over, so nothing is accepted or running.
        let ran = from.try_iter().count();
        let accepted: usize = threads.into_iter().map(|t| t.join().unwrap()).sum();
        assert_eq!((ran, from.into_iter().count()), (accepted, 0));
        XTaskQueueCloseHandle(queue);
    }
}

#[test]
fn a_composite_ends_without_its_owner() {
    let (owner, mut port, mut composite) = (create(MANUAL, MANUAL), std::ptr::null(), std::ptr::null());
    let (to, from) = channel();
    // SAFETY: locals to write to, or null.
    unsafe {
        assert_eq!(XTaskQueueGetPort(owner, 2, &mut port), E_INVALIDARG);
        assert_eq!(XTaskQueueGetPort(owner, WORK, &mut port), S_OK);
        assert_eq!(XTaskQueueCreateComposite(port, null_mut(), &mut composite), E_INVALIDARG);
        assert_eq!(XTaskQueueCreateComposite(port, port, &mut composite), S_OK);
    }
    submit(composite, COMPLETION, 0, 1, &to);
    submit(owner, WORK, 0, 2, &to);
    XTaskQueueTerminate(composite, 1, null_mut(), None);
    assert_eq!(submit(composite, WORK, 0, 3, &to), E_ABORT);
    assert_eq!(submit(owner, WORK, 0, 4, &to), S_OK);
    while XTaskQueueDispatch(owner, WORK, 0) {}
    XTaskQueueTerminate(owner, 1, null_mut(), None);
    drop(to);
    assert_eq!(all(from), [(1, true), (2, false), (4, false)]);
    XTaskQueueCloseHandle(composite);
    XTaskQueueCloseHandle(owner);
}

#[test]
fn the_last_handle_ends_the_queue() {
    let (first, mut second) = (create(MANUAL, MANUAL), std::ptr::null());
    let held = queue(first).unwrap();
    let (to, from) = channel();
    // SAFETY: a local to write to, or null.
    unsafe {
        assert_eq!(XTaskQueueDuplicateHandle(first, null_mut()), E_INVALIDARG);
        assert_eq!(XTaskQueueDuplicateHandle(first, &mut second), S_OK);
    }
    submit(first, WORK, 0, 1, &to);
    XTaskQueueCloseHandle(first);
    assert!(!held.lifecycle.is_terminating());
    XTaskQueueCloseHandle(second);
    assert!(held.lifecycle.is_terminating());
    XTaskQueueCloseHandle(second);
    assert!(XTaskQueueDispatch(second, WORK, 0));
    assert!(from.try_recv().unwrap().canceled);
    drop(held);
    assert_eq!(submit(second, WORK, 0, 2, &to), E_INVALIDARG);
}

#[test]
fn a_monitor_is_told_before_the_callback_runs() {
    unsafe extern "win64" fn seen(context: *mut c_void, _: QueueHandle, port: u32) {
        // SAFETY: the test's counter.
        unsafe { &*context.cast::<AtomicUsize>() }.fetch_add(1 + port as usize * 100, Ordering::SeqCst);
    }
    let queue = create(IMMEDIATE, MANUAL);
    let (count, mut token) = (AtomicUsize::new(0), 9);
    let context = std::ptr::from_ref(&count).cast_mut().cast();
    // SAFETY: a local to write to, or null.
    unsafe {
        assert_eq!(XTaskQueueRegisterMonitor(queue, context, None, &mut token), E_INVALIDARG);
        assert_eq!(token, 0);
        assert_eq!(XTaskQueueRegisterMonitor(queue, context, Some(seen), null_mut()), E_INVALIDARG);
        assert_eq!(XTaskQueueRegisterMonitor(queue, context, Some(seen), &mut token), S_OK);
        assert_eq!(XTaskQueueRegisterWaiter(queue, 0, null_mut(), null_mut(), None, null_mut()), E_NOTIMPL);
    }
    let (to, from) = channel();
    submit(queue, COMPLETION, 0, 1, &to);
    assert_eq!(count.load(Ordering::SeqCst), 101);
    XTaskQueueUnregisterMonitor(queue, token);
    submit(queue, WORK, 0, 1, &to);
    assert_eq!((count.load(Ordering::SeqCst), from.try_iter().count()), (101, 1));
    XTaskQueueCloseHandle(queue);
}

/// Its last handle is closed. The queue may live a little longer: `port` looks through all of them.
pub fn is_over(handle: QueueHandle) -> bool {
    queue(handle).is_none_or(|queue| queue.lifecycle.is_terminating())
}

/// Runs a test that uses the process queue: alone, and with none made yet.
pub fn with_process_queue(test: impl FnOnce()) {
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = lock(&ALONE);
    let old = lock(&PROCESS_QUEUE).take();
    drop(old);
    test();
}

#[test]
fn the_process_queue_is_made_replaced_and_cleared() {
    with_process_queue(process_queue_steps);
}

fn process_queue_steps() {
    let (mut first, mut second, mut none) = (std::ptr::null(), std::ptr::null(), std::ptr::null());
    // SAFETY: locals to write to, or null.
    unsafe {
        assert!(!XTaskQueueGetCurrentProcessTaskQueue(null_mut()));
        assert!(XTaskQueueGetCurrentProcessTaskQueue(&mut first));
        assert!(XTaskQueueGetCurrentProcessTaskQueue(&mut second));
        assert_eq!(first, second);
        XTaskQueueCloseHandle(first);
        XTaskQueueCloseHandle(first);
        let own = create(MANUAL, MANUAL);
        XTaskQueueSetCurrentProcessTaskQueue(own);
        XTaskQueueCloseHandle(own);
        assert!(!queue(null_mut()).unwrap().lifecycle.is_terminating());
        assert!(XTaskQueueGetCurrentProcessTaskQueue(&mut second) && second == own);
        XTaskQueueSetCurrentProcessTaskQueue(null_mut());
        assert!(!queue(own).unwrap().lifecycle.is_terminating());
        XTaskQueueCloseHandle(second);
        assert!(is_over(own));
        assert!(!XTaskQueueGetCurrentProcessTaskQueue(&mut none) && none.is_null());
        let (to, _from) = channel();
        assert_eq!(submit(null_mut(), WORK, 0, 1, &to), E_INVALIDARG);
    }
}
