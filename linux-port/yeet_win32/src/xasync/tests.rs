use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use super::*;
use crate::xtask::tests::{IMMEDIATE, MANUAL, POOL, create, is_over, with_process_queue};
use crate::xtask::{
    XTaskQueueCloseHandle, XTaskQueueDispatch, XTaskQueueSetCurrentProcessTaskQueue, XTaskQueueTerminate,
};

impl XAsyncBlock {
    /// On a queue that runs everything at once, so an *Async call is complete when it returns.
    pub fn new() -> XAsyncBlock {
        static AT_ONCE: OnceLock<usize> = OnceLock::new();
        XAsyncBlock::on(std::ptr::without_provenance(
            *AT_ONCE.get_or_init(|| create(IMMEDIATE, IMMEDIATE).addr()),
        ))
    }

    fn on(queue: QueueHandle) -> XAsyncBlock {
        XAsyncBlock { queue, context: null_mut(), callback: None, internal: [0x5555; 4] }
    }

    pub fn answer_size(&mut self) -> usize {
        let mut size = 0;
        // SAFETY: a live block and a local.
        assert!(unsafe { XAsyncGetResultSize(self, &mut size) } >= 0);
        size
    }

    pub fn wait(&mut self) -> HRESULT {
        // SAFETY: a live block.
        unsafe { XAsyncGetStatus(self, 1) }
    }

    pub fn cancel(&mut self) {
        // SAFETY: a live block.
        unsafe { XAsyncCancel(self) }
    }

    fn now(&mut self) -> HRESULT {
        // SAFETY: a live block.
        unsafe { XAsyncGetStatus(self, 0) }
    }
}

static ID: u8 = 1;
static OTHER: u8 = 2;

fn take(block: &mut XAsyncBlock, id: &'static u8, buffer: &mut [u8]) -> (HRESULT, usize) {
    let mut used = 99;
    // SAFETY: a live block and buffer.
    let hr = unsafe { result(block, id, buffer.len(), buffer.as_mut_ptr().cast(), &mut used) };
    (hr, used)
}

#[test]
fn a_result_is_taken_once_with_the_right_errors() {
    let mut block = XAsyncBlock::new();
    let mut buffer = [0u8; 8];
    // Never begun.
    assert_eq!((block.now(), take(&mut block, &ID, &mut buffer)), (S_OK, (E_INVALIDARG, 0)));
    // SAFETY: null or a live block.
    unsafe {
        assert_eq!(XAsyncGetStatus(null_mut(), 0), E_INVALIDARG);
        assert_eq!(XAsyncGetResultSize(&mut block, null_mut()), E_INVALIDARG);
        assert_eq!(XAsyncSchedule(&mut block, 0), E_INVALIDARG);
        assert_eq!(XAsyncRun(&mut block, None), E_INVALIDARG);
    }
    unsafe fn first(buffer: *mut u8, size: usize) {
        // SAFETY: the answer's bytes.
        unsafe { buffer.write(size as u8) };
    }
    assert_eq!(start(&mut block, &ID, c"test", Some(first), || Ok(b"answer".to_vec())), S_OK);
    assert_eq!((block.wait(), block.answer_size()), (S_OK, 6));
    assert_eq!(take(&mut block, &OTHER, &mut buffer), (E_INVALIDARG, 0));
    assert_eq!(take(&mut block, &ID, &mut buffer[..5]), (E_NOT_SUFFICIENT_BUFFER, 0));
    // SAFETY: a live block.
    assert_eq!(unsafe { result(&mut block, &ID, 9, null_mut(), null_mut()) }, E_INVALIDARG);
    assert_eq!((take(&mut block, &ID, &mut buffer), &buffer[..6]), ((S_OK, 6), &b"\x06nswer"[..]));
    assert_eq!((take(&mut block, &ID, &mut buffer), block.answer_size()), ((S_OK, 0), 0));

    // Failed, or without data.
    assert_eq!(finished(&mut block, &ID, c"test", Err(E_FAIL)), S_OK);
    assert_eq!((block.wait(), take(&mut block, &ID, &mut buffer)), (E_FAIL, (E_FAIL, 0)));
    assert_eq!(finished(&mut block, &ID, c"test", Ok(Vec::new())), S_OK);
    assert_eq!((block.wait(), take(&mut block, &ID, &mut buffer)), (S_OK, (S_OK, 0)));
    assert_eq!(finished(null_mut(), &ID, c"test", Ok(Vec::new())), E_INVALIDARG);
    start(&mut block, &ID, c"test", None, || panic!("no unwind into the title"));
    assert_eq!(block.wait(), E_FAIL);
}

#[test]
fn the_c_helper_copies_its_answer() {
    let (mut block, id, mut out) = (XAsyncBlock::new(), std::ptr::from_ref(&ID).cast(), [0u8; 4]);
    let begin = |block: *mut XAsyncBlock, hr, data, size| {
        // SAFETY: a live block and the bytes.
        unsafe { xtask_pc_begin_finished(block, id, c"C".as_ptr(), hr, data, size) }
    };
    assert_eq!(begin(&mut block, S_OK, null_mut(), 4), E_INVALIDARG);
    assert_eq!(begin(&mut block, E_PENDING, null_mut(), 0), E_INVALIDARG);
    assert_eq!(begin(&mut block, S_OK, b"four".as_ptr().cast(), 4), S_OK);
    assert_eq!((take(&mut block, &ID, &mut out), &out), ((S_OK, 4), b"four"));
    assert_eq!(begin(&mut block, E_ABORT, null_mut(), 4), S_OK);
    assert_eq!(block.wait(), E_ABORT);
}

/// The title's block is busy until its routine has run, which Manual ports leave to the title.
#[test]
fn a_call_on_manual_ports_goes_step_by_step() {
    unsafe extern "win64" fn routine(block: *mut XAsyncBlock) {
        // SAFETY: this test's block. A wait inside the routine must not wait for the routine.
        unsafe {
            assert_ne!((*block).wait(), E_PENDING);
            *(*block).context.cast::<u32>() += 1;
        }
    }
    let queue = create(MANUAL, MANUAL);
    let (mut block, mut runs) = (XAsyncBlock::on(queue), 0u32);
    block.context = (&raw mut runs).cast();
    block.callback = Some(routine);
    let block = &mut block;
    assert_eq!(start(block, &ID, c"test", None, || Ok(vec![1])), S_OK);
    assert_eq!((block.now(), take(block, &ID, &mut [0]).0), (E_PENDING, E_PENDING));
    assert!(XTaskQueueDispatch(queue, WORK, 0));
    assert_eq!(block.now(), S_OK);
    assert_eq!(start(block, &ID, c"still in use", None, || Ok(vec![2])), E_INVALIDARG);
    assert!(XTaskQueueDispatch(queue, COMPLETION, 0));
    // The unread result is dropped with its call.
    assert_eq!(start(block, &ID, c"test", None, || Ok(vec![2])), S_OK);
    block.cancel();
    assert_eq!(block.now(), E_ABORT);
    while XTaskQueueDispatch(queue, WORK, 0) || XTaskQueueDispatch(queue, COMPLETION, 0) {}
    // SAFETY: written by the routine, which is done.
    assert_eq!((block.wait(), unsafe { (&raw const runs).read() }), (E_ABORT, 1 + 1));
    XTaskQueueCloseHandle(queue);
}

#[test]
fn a_terminated_queue_cancels_the_call() {
    let queue = create(MANUAL, POOL);
    let mut block = XAsyncBlock::on(queue);
    start(&mut block, &ID, c"test", None, || unreachable!());
    XTaskQueueTerminate(queue, 1, null_mut(), None);
    assert_eq!(block.wait(), E_ABORT);
    XTaskQueueCloseHandle(queue);
}

/// The provider learns the process queue, and has it until the call is over, though the title has
/// replaced it. The title's block still names none.
#[test]
fn a_call_without_a_queue_keeps_the_process_queue() {
    unsafe extern "win64" fn provider(what: u32, data: *const ProviderData) -> HRESULT {
        // SAFETY: the runtime's data; the context is the test's local.
        unsafe {
            let data = &*data;
            if what == op::BEGIN {
                *data.context.cast::<usize>() = (*data.block).queue.addr();
                return XAsyncSchedule(data.block, 0);
            }
        }
        S_OK
    }
    with_process_queue(|| {
        let queue = create(MANUAL, MANUAL);
        XTaskQueueSetCurrentProcessTaskQueue(queue);
        XTaskQueueCloseHandle(queue);
        let (mut block, mut told) = (XAsyncBlock::on(std::ptr::null()), 0usize);
        let context = (&raw mut told).cast();
        // SAFETY: a live block and context until the call is over.
        assert_eq!(unsafe { XAsyncBegin(&mut block, context, null_mut(), std::ptr::null(), Some(provider)) }, S_OK);
        assert_eq!((told, block.queue), (queue.addr(), std::ptr::null()));

        XTaskQueueSetCurrentProcessTaskQueue(std::ptr::null());
        assert_eq!(block.now(), E_PENDING);
        assert!(XTaskQueueDispatch(queue, WORK, 0));
        assert_eq!(block.now(), S_OK, "not canceled by the replacement");
        while XTaskQueueDispatch(queue, COMPLETION, 0) {}
        assert!(is_over(queue), "the call held the last handle");

        // With no process queue there is nothing to run on.
        // SAFETY: as above.
        assert_eq!(unsafe { XAsyncBegin(&mut block, context, null_mut(), std::ptr::null(), Some(provider)) }, E_INVALIDARG);
    });
}

/// 32 calls each wait for one of their own inside their work.
#[test]
fn calls_wait_for_calls_of_their_own() {
    unsafe extern "win64" fn inner(_: *mut XAsyncBlock) -> HRESULT {
        thread::yield_now();
        S_OK
    }
    unsafe extern "win64" fn outer(block: *mut XAsyncBlock) -> HRESULT {
        // SAFETY: the runtime's block, like the title's.
        let mut own = XAsyncBlock::on(unsafe { (*block).queue });
        // SAFETY: a live block until the wait is over.
        unsafe { XAsyncRun(&mut own, Some(inner)) };
        own.wait()
    }
    let queue = create(POOL, POOL);
    let mut blocks: Vec<_> = (0..32).map(|_| XAsyncBlock::on(queue)).collect();
    for block in &mut blocks {
        // SAFETY: a live block until the wait is over.
        assert_eq!(unsafe { XAsyncRun(block, Some(outer)) }, S_OK);
    }
    assert!(blocks.iter_mut().all(|block| block.wait() == S_OK));
    XTaskQueueCloseHandle(queue);
}

// ---- a cancel against a completion from another thread

struct Outside {
    to: Sender<Pending>,
    cleanups: Arc<AtomicUsize>,
}

/// Hands its call to another thread, as the text dialog does.
unsafe extern "win64" fn outside(what: u32, data: *const ProviderData) -> HRESULT {
    // SAFETY: the runtime's data; the context is `begin_outside`'s box until the cleanup.
    unsafe {
        let data = &*data;
        let own = data.context.cast::<Outside>();
        match what {
            op::BEGIN => (*own).to.send(data.pending().unwrap()).unwrap(),
            op::CLEANUP => _ = Box::from_raw(own).cleanups.fetch_add(1, Ordering::SeqCst),
            _ => {}
        }
    }
    S_OK
}

fn begin_outside(block: &mut XAsyncBlock, cleanups: &Arc<AtomicUsize>) -> Pending {
    let (to, from) = channel();
    let context = Box::into_raw(Box::new(Outside { to, cleanups: Arc::clone(cleanups) }));
    // SAFETY: a live block, and the context the provider expects.
    assert_eq!(unsafe { begin(block, context.cast(), &ID, c"outside", outside) }, S_OK);
    from.recv().unwrap()
}

type Complete = fn(&Pending, usize);

/// How the dialog's thread did it: through the title's block, whatever is there by now.
fn by_address(_: &Pending, block: usize) {
    // SAFETY: these tests keep the memory.
    unsafe { XAsyncComplete(block as *mut XAsyncBlock, S_OK, 5) }
}

fn by_call(call: &Pending, _: usize) {
    call.complete(S_OK, 5);
}

/// The title cancels, gets its block back and begins another call in the same memory; only then comes the
/// first call's completion. What that did to the second call.
fn late_completion(complete: Complete) -> HRESULT {
    let cleanups = Arc::new(AtomicUsize::new(0));
    let mut block = XAsyncBlock::new();
    let first = begin_outside(&mut block, &cleanups);
    block.cancel();
    assert_eq!(block.wait(), E_ABORT);
    let second = begin_outside(&mut block, &cleanups);
    complete(&first, (&raw mut block) as usize);
    let status = block.now();
    second.complete(E_ABORT, 0);
    block.wait();
    status
}

#[test]
fn a_late_completion_leaves_the_blocks_next_call_alone() {
    assert_eq!(late_completion(by_call), E_PENDING);
    // The old order ends a call that is not its own: the test sees the bug.
    assert_eq!(late_completion(by_address), S_OK);
}

/// Rounds in which a completion racing the cancel ended the call that came next in the same block.
fn race(complete: Complete) -> usize {
    const ROUNDS: usize = 3000;
    let threads: Vec<_> = (0..8)
        .map(|_| {
            thread::spawn(move || {
                let queue = create(POOL, POOL);
                let cleanups = Arc::new(AtomicUsize::new(0));
                let mut wrong = 0;
                let (to, calls): (Sender<(Pending, usize)>, Receiver<_>) = channel();
                let (done, completed) = channel();
                let completer = thread::spawn(move || {
                    for (call, block) in calls {
                        complete(&call, block);
                        let _ = done.send(());
                    }
                });
                let mut block = XAsyncBlock::on(queue);
                for round in 0..ROUNDS {
                    let first = begin_outside(&mut block, &cleanups);
                    to.send((first, (&raw mut block) as usize)).unwrap();
                    for _ in 0..round % 64 * 8 {
                        std::hint::spin_loop();
                    }
                    block.cancel();
                    let hr = block.wait();
                    assert!(hr == S_OK || hr == E_ABORT);
                    // One winner: the size goes with the status.
                    let mut size = 9;
                    // SAFETY: a live block and a local.
                    assert_eq!(unsafe { result_size(&mut block, &mut size) }, hr);
                    assert_eq!(size, if hr == S_OK { 5 } else { 0 });
                    // The block is the title's again.
                    block.internal = [0; 4];
                    let second = begin_outside(&mut block, &cleanups);
                    completed.recv().unwrap();
                    wrong += usize::from(block.now() != E_PENDING);
                    second.complete(E_ABORT, 0);
                    block.wait();
                }
                drop(to);
                completer.join().unwrap();
                XTaskQueueCloseHandle(queue);
                wrong
            })
        })
        .collect();
    threads.into_iter().map(|thread| thread.join().unwrap()).sum()
}

#[test]
fn a_cancel_racing_a_completion_ends_one_call_once() {
    assert_eq!(race(by_call), 0);
}

/// Every call is cleaned up once, whoever wins, also when its result is never read.
#[test]
fn each_call_is_cleaned_up_once() {
    let queue = create(POOL, POOL);
    let cleanups = Arc::new(AtomicUsize::new(0));
    let mut block = XAsyncBlock::on(queue);
    for round in 1..=2000 {
        let call = begin_outside(&mut block, &cleanups);
        let completer = thread::spawn(move || call.complete(S_OK, 5));
        block.cancel();
        block.wait();
        completer.join().unwrap();
        // The next begin drops an unread result.
        finished(&mut block, &OTHER, c"next", Ok(Vec::new()));
        block.wait();
        assert_eq!(cleanups.load(Ordering::SeqCst), round);
    }
    XTaskQueueCloseHandle(queue);
}
