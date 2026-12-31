//! Reads that go on after `ReadFile` returns: those of a file with a completion port, when the bytes are not
//! in memory yet. Threads that only read do them, so that the caller, one of DirectStorage's workers, can
//! unpack meanwhile. The packet on the port says how the read ended (notes/native-loader.md).

use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::{OVERLAPPED, OpenFile, STATUS_END_OF_FILE, STATUS_PENDING, STATUS_SUCCESS, STATUS_UNSUCCESSFUL};
use super::{io_error_to_win32, overlapped_event};
use crate::locked;
use crate::winerror::{ERROR_HANDLE_EOF, ERROR_IO_INCOMPLETE};

/// Reads under way at most; more wait here.
const READERS: usize = 32;

struct Read {
    open: Arc<OpenFile>,
    /// The caller's; both are this read's until it ends.
    into: *mut u8,
    overlapped: *mut OVERLAPPED,
    len: usize,
    /// Of `len`, already there.
    done: usize,
    offset: u64,
}
// SAFETY: the memory stays valid until the read ends, on whichever thread (`ReadFile`'s contract).
unsafe impl Send for Read {}

struct Queue {
    reads: VecDeque<Read>,
    threads: usize,
    idle: usize,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { reads: VecDeque::new(), threads: 0, idle: 0 });
static ADDED: Condvar = Condvar::new();

/// For those who wait in [`result`].
static ENDING: Mutex<()> = Mutex::new(());
static ENDED: Condvar = Condvar::new();

/// What memory has of the file from `offset` on, without waiting for the disk; true if that is all there is.
///
/// # Safety
/// `into` is writable for `len` bytes.
unsafe fn from_memory(file: &File, into: *mut u8, len: usize, offset: u64) -> (usize, bool) {
    let mut done = 0;
    while done < len {
        // SAFETY: the rest of the caller's bytes.
        let part = unsafe { libc::iovec { iov_base: into.add(done).cast(), iov_len: len - done } };
        let Ok(at) = libc::off_t::try_from(offset.saturating_add(done as u64)) else { return (done, false) };
        // SAFETY: one part, of memory to write.
        match unsafe { libc::preadv2(file.as_raw_fd(), &part, 1, at, libc::RWF_NOWAIT) } {
            0 => return (done, true),
            // Not in memory, or a file system that cannot say. A reader finds out about errors.
            ..0 => return (done, false),
            read => done += read as usize,
        }
    }
    (done, true)
}

/// Reads now if that needs no waiting: the count. None once the read is on its way.
///
/// # Safety
/// `into` is writable for `len` bytes and `overlapped` writable. If this gives None both are the read's until
/// its packet is taken.
pub(super) unsafe fn read(
    open: &Arc<OpenFile>,
    into: *mut u8,
    len: usize,
    offset: u64,
    overlapped: *mut OVERLAPPED,
) -> Option<usize> {
    // SAFETY: the caller's promise.
    let (done, whole) = unsafe { from_memory(&open.file, into, len, offset) };
    if whole {
        return Some(done);
    }
    // SAFETY: writable, and no other thread's yet.
    unsafe { (&raw mut (*overlapped).Internal).write(STATUS_PENDING) };
    let read = Read { open: Arc::clone(open), into, overlapped, len, done, offset };
    let mut queue = locked(&QUEUE);
    if queue.idle <= queue.reads.len() && queue.threads < READERS {
        let thread = std::thread::Builder::new().name("files: reader".into()).stack_size(128 << 10);
        if thread.spawn(work).is_ok() {
            queue.threads += 1;
        }
    }
    if queue.threads == 0 {
        drop(queue);
        read.run();
        return None;
    }
    queue.reads.push_back(read);
    drop(queue);
    ADDED.notify_one();
    None
}

fn work() {
    let mut queue = locked(&QUEUE);
    loop {
        if let Some(read) = queue.reads.pop_front() {
            drop(queue);
            read.run();
            queue = locked(&QUEUE);
        } else {
            queue.idle += 1;
            queue = ADDED.wait(queue).unwrap_or_else(|e| e.into_inner());
            queue.idle -= 1;
        }
    }
}

impl Read {
    fn run(self) {
        let Read { open, into, overlapped, len, mut done, offset } = self;
        let mut error = 0;
        while done < len {
            // SAFETY: the rest of the read's bytes; `pread` accepts memory that nobody has written yet.
            let read = unsafe {
                let at = offset.saturating_add(done as u64) as libc::off_t;
                libc::pread(open.file.as_raw_fd(), into.add(done).cast(), len - done, at)
            };
            match read {
                0 => break,
                1.. => done += read as usize,
                _ => match std::io::Error::last_os_error() {
                    interrupted if interrupted.kind() == std::io::ErrorKind::Interrupted => {}
                    failed => {
                        error = io_error_to_win32(&failed);
                        break;
                    }
                },
            }
        }
        if error == 0 && done == 0 {
            error = ERROR_HANDLE_EOF;
        }
        let status = match error {
            0 => STATUS_SUCCESS,
            ERROR_HANDLE_EOF => STATUS_END_OF_FILE,
            _ => STATUS_UNSUCCESSFUL,
        };
        // SAFETY: the read's until the state is not pending and its packet is there.
        let event = unsafe {
            (&raw mut (*overlapped).InternalHigh).write(done);
            let event = overlapped_event((&raw const (*overlapped).hEvent).read());
            let _ending = locked(&ENDING);
            AtomicUsize::from_ptr(&raw mut (*overlapped).Internal).store(status, Ordering::Release);
            event
        };
        ENDED.notify_all();
        if let Some(event) = event {
            let _ = crate::sync::SetEvent(event);
        }
        // Last: whoever takes the packet owns the OVERLAPPED.
        if let Some((port, key)) = open.port.get() {
            port.ended(done as u32, *key, overlapped, error);
        }
    }
}

/// The state of `overlapped` once its read has ended.
///
/// # Safety
/// `overlapped` is a started read's or write's, and stays valid until this returns.
pub(super) unsafe fn result(overlapped: *const OVERLAPPED, wait: bool) -> Result<usize, u32> {
    // SAFETY: the caller's promise; a reader writes it as an atomic.
    let state = || unsafe {
        AtomicUsize::from_ptr((&raw const (*overlapped).Internal).cast_mut()).load(Ordering::Acquire)
    };
    match state() {
        STATUS_PENDING if !wait => Err(ERROR_IO_INCOMPLETE),
        STATUS_PENDING => {
            let ending = locked(&ENDING);
            drop(ENDED.wait_while(ending, |()| state() == STATUS_PENDING).unwrap_or_else(|e| e.into_inner()));
            Ok(state())
        }
        state => Ok(state),
    }
}
