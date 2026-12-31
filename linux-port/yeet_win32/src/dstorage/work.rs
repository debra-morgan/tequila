//! The pool: reads in flight on a completion port, and one worker a processor of the streaming set
//! to unpack what they bring (notes/dstorage-workers.md). A read holds no worker.
//!
//! Waiting, submitting, closing and the panic guard are copied from PengVIn (GPL-3.0-or-later,
//! rust/pengvin/LICENSE, commit 868b0c8), crates/pengvin-hle/src/modules/dstorage.rs; the port's
//! changes are in rust/pengvin/PORT-CHANGES.md. Reading and the workers are the port's.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use yeet_com::{E_FAIL, E_INVALIDARG, E_NOTIMPL};

use super::decode::{self, KEPT, Writing};
use super::host::{self, Packet, Port};
use super::lanes::{Command, Job, Lanes, Next, Room, STAGING, Totals};
use super::{BCPACK, END_OF_FILE, MEMORY_SOURCE, ZLIB, from_win32, say};
use crate::HRESULT;
use crate::sys::{locked, log};

/// Bytes of one ReadFile at most.
const CHUNK: u32 = 16 << 20;
/// Lines of a kind before it goes quiet.
const TOLD: u32 = 64;

pub struct Pool {
    lanes: Mutex<Lanes>,
    /// A request of a queue that a thread waits for has finished.
    finished: Condvar,
    pub port: Port,
    buffers: Mutex<Buffers>,
}

static POOL: OnceLock<Option<Pool>> = OnceLock::new();

impl Pool {
    /// The process's one pool, started at the first file or queue; None if it cannot be.
    pub fn get() -> Option<&'static Pool> {
        POOL.get_or_init(Pool::new).as_ref()?;
        static WORKERS: OnceLock<u32> = OnceLock::new();
        let started = *WORKERS.get_or_init(start_workers);
        Pool::started().filter(|_| started != 0)
    }

    pub fn started() -> Option<&'static Pool> {
        POOL.get()?.as_ref()
    }

    fn new() -> Option<Pool> {
        let port = Port::new(workers())
            .map_err(|code| say(format_args!("no completion port ({code})")))
            .ok()?;
        Some(Pool { lanes: Mutex::default(), finished: Condvar::new(), port, buffers: Mutex::default() })
    }

    pub fn lock(&self) -> MutexGuard<'_, Lanes> {
        locked(&self.lanes)
    }

    fn wait_for_lane<'a>(&self, mut lanes: MutexGuard<'a, Lanes>, id: u64) -> MutexGuard<'a, Lanes> {
        lanes.wait_for(id);
        self.finished.wait(lanes).unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a command; blocks while the queue is full. A closed queue drops it.
    pub fn enqueue(&self, id: u64, command: Command) {
        // `command` is dropped after the lock is: that may call the hooks.
        let mut lanes = self.lock();
        loop {
            match lanes.room(id) {
                Room::Free => return lanes.push(id, command),
                Room::Closed => return,
                // Or nothing would ever make room.
                Room::Unsubmitted => {
                    if lanes.submit(id) {
                        self.port.wake();
                    }
                }
                Room::Full => lanes = self.wait_for_lane(lanes, id),
            }
        }
    }

    pub fn submit(&self, id: u64) {
        let new = self.lock().submit(id);
        if new {
            self.port.wake();
        }
    }

    /// Ends a queue: what has not started is dropped, its statuses left pending, and this waits for
    /// the running requests, which write title memory.
    pub fn close(&self, id: u64) {
        let mut lanes = self.lock();
        let Some(unstarted) = lanes.close(id) else { return };
        while lanes.busy(id) {
            lanes = self.wait_for_lane(lanes, id);
        }
        let totals = lanes.remove(id);
        drop(lanes);
        self.finished.notify_all();
        let dropped = unstarted.0.len() + unstarted.1.len() + unstarted.2.len();
        drop(unstarted);
        static CLOSED: AtomicU32 = AtomicU32::new(0);
        if let Some(totals) = totals.filter(|t| t.requests != 0)
            && CLOSED.fetch_add(1, Ordering::Relaxed) < 8
        {
            summary("a queue closed", totals, &format!(", {dropped} commands never started"));
        }
    }

    /// Starts what can start: file reads go in flight, and the first request that needs the CPU is
    /// the caller's, or with `cpu` false a woken worker's. A worker is woken too when more can start
    /// than the caller takes.
    fn start(&self, cpu: bool) -> Option<Job> {
        loop {
            let mut lanes = self.lock();
            match lanes.start(cpu) {
                Next::Nothing => return None,
                Next::NeedsCpu => {
                    drop(lanes);
                    self.port.wake();
                    return None;
                }
                Next::Run(job) if !job.read.from_file() => {
                    let more = lanes.can_start();
                    drop(lanes);
                    if more {
                        self.port.wake();
                    }
                    return Some(job);
                }
                Next::Run(job) => {
                    drop(lanes);
                    self.begin_read(job);
                }
            }
        }
    }

    fn begin_read(&self, job: Job) {
        let flight = match Flight::new(job, &self.buffers) {
            Ok(flight) => flight,
            Err((job, hr)) => {
                self.lock().read_over();
                return self.finish(job, Err(hr));
            }
        };
        let over = if flight.left == 0 { Some((flight, Ok(()))) } else { flight.issue() };
        if let Some((flight, result)) = over {
            self.lock().read_over();
            self.unpack(flight, result);
        }
    }

    /// The read has ended: its request unpacks and finishes.
    fn unpack(&self, flight: Box<Flight>, result: Result<(), HRESULT>) {
        let Flight { job, data, .. } = *flight;
        let result = result.and_then(|()| {
            if !job.read.request.packed() {
                return Ok(());
            }
            let source = &data[..job.read.request.source_size as usize];
            guarded(|| decode(&job, source)).or_else(|hr| guarded(|| read_again(&job, source, hr)))
        });
        locked(&self.buffers).put(data);
        self.finish(job, result);
    }

    /// In this order: the bytes are where they belong, the destination's owner knows it, the file is
    /// given back, and only then can the status complete.
    fn finish(&self, job: Job, result: Result<(), HRESULT>) {
        let Job { ticket, read } = job;
        if let Err(hr) = result {
            let request = &read.request;
            say(format_args!(
                "request (offset {}, {} to {} bytes) failed: {hr:#x}",
                request.offset, request.source_size, request.destination_size
            ));
        }
        read.into.landed(result.is_ok());
        drop(read.file);
        let waited_for = self.lock().finish(ticket, result);
        if waited_for {
            self.finished.notify_all();
        }
    }

    fn work(&self) {
        loop {
            match self.port.wait() {
                Packet::Wake => {}
                Packet::Read(op, result) => {
                    // SAFETY: a completed read's Op is the start of its Flight, given to the port
                    // in `issue` and back once.
                    let flight = unsafe { Box::from_raw(op.cast::<Flight>()) };
                    // None: the next chunk is in flight.
                    let Some((flight, result)) = flight.step(result) else { continue };
                    self.lock().read_over();
                    // The read slot is free: other reads go in flight while this one unpacks.
                    self.start(false);
                    self.unpack(flight, result);
                }
                Packet::Broken(code) => {
                    static SAID: AtomicU32 = AtomicU32::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
                        say(format_args!("completion port wait failed: {code}"));
                    }
                    return;
                }
            }
            // Something may start now: a wake-up says so, and a finished request freed staging, a
            // read slot or its memory.
            while let Some(mut job) = self.start(true) {
                let result = run(&mut job);
                self.finish(job, result);
            }
        }
    }
}

/// A panic fails its request, which still completes, instead of leaving the title waiting.
fn guarded(run: impl FnOnce() -> Result<(), HRESULT>) -> Result<(), HRESULT> {
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|_| {
        say(format_args!("a worker panicked on a request"));
        Err(E_FAIL)
    })
}

/// Whether a started request can run as it is.
fn check(job: &Job) -> Result<(), HRESULT> {
    let (request, into) = (&job.read.request, &job.read.into);
    if job.read.unresolved() {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) == 0 {
            say(format_args!("page-destination requests are not supported (options {:#x})", request.options));
        }
        return Err(E_NOTIMPL);
    }
    let unknown = request.options & !(ZLIB | BCPACK | MEMORY_SOURCE | super::PAGE_DESTINATION);
    if unknown != 0 {
        say(format_args!("unsupported options {:#x}", request.options));
        return Err(E_NOTIMPL);
    }
    let too_big = !request.packed() && request.source_size > request.destination_size;
    if request.source.is_null() || request.destination.is_null() || into.cpu.is_null() || too_big {
        return Err(E_INVALIDARG);
    }
    Ok(())
}

/// A request that needs only the CPU: a memory source, or one that fails as it is.
fn run(job: &mut Job) -> Result<(), HRESULT> {
    job.read.into.acquire()?;
    check(job)?;
    let request = &job.read.request;
    let (source, size) = (request.source.cast::<u8>(), request.source_size as usize);
    if !request.packed() {
        // SAFETY: the title's source, and a destination that holds at least as much (`check`).
        unsafe { std::ptr::copy(source, job.read.into.cpu, size) };
        return Ok(());
    }
    // SAFETY: the title's source holds `size` bytes until the request completes.
    guarded(|| decode(job, unsafe { std::slice::from_raw_parts(source, size) }))
}

fn decode(job: &Job, source: &[u8]) -> Result<(), HRESULT> {
    let (request, into) = (&job.read.request, &job.read.into);
    let (at, len) = (into.cpu, request.destination_size as usize);
    // SAFETY: `check` passed: the destination holds `len` bytes, which are this request's to write
    // until it completes.
    let out = unsafe { std::slice::from_raw_parts_mut(at, len) };
    let writing = Writing::new(at.addr()..at.addr().saturating_add(len), request.offset);
    let result = decode::unpack(request, source, out);
    drop(writing);
    if let Err(hr) = result {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < TOLD {
            say(format_args!(
                "decode of offset {} failed {hr:#x}: destination kind {} at {:#x} ({len} bytes), source at {:#x}",
                request.offset,
                into.kind,
                at.addr(),
                source.as_ptr().addr()
            ));
        }
    }
    result
}

/// A packed read that does not unpack is read again, into a buffer of its own, and unpacked from
/// that. The line says whether the bytes differ (the read is at fault) or not (the bytes are bad, or
/// something else wrote the destination).
fn read_again(job: &Job, first: &[u8], failed: HRESULT) -> Result<(), HRESULT> {
    let request = &job.read.request;
    let mut result = Err(failed);
    let (mut got, mut code) = (0, 0);
    let (mut differ, mut first_at) = (0, None);
    if let (Ok(mut again), Some(file)) = (decode::buffer(first.len()), &job.read.file) {
        match file.file().read_now(&mut again, request.offset) {
            Ok(n) => got = n,
            Err(e) => code = e,
        }
        if got == first.len() {
            let mut other = first.iter().zip(&again).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i);
            first_at = other.next();
            differ = first_at.map_or(0, |_| 1 + other.count());
            result = decode(job, &again);
        }
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < TOLD {
        say(format_args!(
            "reread of offset {} ({} bytes, options {:#x}): read {got}, err {code}, {differ} bytes differ from \
             the async read (first at {}), decode {failed:#x} -> {:#x}",
            request.offset,
            first.len(),
            request.options,
            first_at.map_or(-1, |at| at as i64),
            result.err().unwrap_or(0)
        ));
    }
    result
}

/// A file read under way. The port gives its `op` back, and with it the rest.
#[repr(C)]
struct Flight {
    op: host::Op,
    job: Job,
    /// A packed source; a plain read goes straight into the destination.
    data: Vec<u8>,
    at: *mut u8,
    left: usize,
    offset: u64,
    chunk: u32,
    retries: u32,
}

impl Flight {
    fn new(mut job: Job, buffers: &Mutex<Buffers>) -> Result<Box<Flight>, (Job, HRESULT)> {
        let ready = job.read.into.acquire().and_then(|()| check(&job));
        let request = &job.read.request;
        let (offset, left) = (request.offset, request.source_size as usize);
        let size = job.read.file.as_ref().map_or(0, |f| f.file().size);
        let data = ready.and_then(|()| {
            if offset > size || left as u64 > size - offset {
                return Err(END_OF_FILE);
            }
            if !request.packed() {
                return Ok(Vec::new());
            }
            // Taken first, so that a new buffer is made without the lock.
            let kept = locked(buffers).take(left);
            kept.map_or_else(|| decode::buffer(left.next_multiple_of(64 << 10)), Ok)
        });
        let mut data = match data {
            Ok(data) => data,
            Err(hr) => return Err((job, hr)),
        };
        let at = if request.packed() { data.as_mut_ptr() } else { job.read.into.cpu };
        Ok(Box::new(Flight { op: host::Op::new(), job, data, at, left, offset, chunk: CHUNK, retries: 0 }))
    }

    /// Puts the next chunk in flight; Some when the read is over instead. Once it is in flight,
    /// another worker may finish the request before this returns.
    fn issue(mut self: Box<Self>) -> Option<(Box<Self>, Result<(), HRESULT>)> {
        loop {
            let Some(file) = self.job.read.file.as_ref().map(|f| f.file().handle()) else {
                return Some((self, Err(E_INVALIDARG)));
            };
            let len = self.left.min(self.chunk as usize) as u32;
            let (at, offset) = (self.at, self.offset);
            let flight = Box::into_raw(self);
            // SAFETY: `op` comes first in the Flight, which stays put until the port gives it back;
            // so do the `len` bytes at `at`, a buffer of its own or the request's destination.
            let issued = unsafe { host::read(file, flight.cast(), at, len, offset) };
            let Err(code) = issued else { return None };
            // SAFETY: nothing is in flight: ours again.
            self = unsafe { Box::from_raw(flight) };
            if !self.retry(code) {
                return Some((self, Err(from_win32(code))));
            }
        }
    }

    /// A chunk has ended. Some when the read is over.
    fn step(mut self: Box<Self>, result: Result<u32, u32>) -> Option<(Box<Self>, Result<(), HRESULT>)> {
        match result {
            // The file shrank under us.
            Ok(0) => return Some((self, Err(END_OF_FILE))),
            Ok(got) => {
                self.at = self.at.wrapping_add(got as usize);
                self.offset += u64::from(got);
                self.left = self.left.saturating_sub(got as usize);
                self.retries = 0;
                if self.left == 0 {
                    return Some((self, Ok(())));
                }
            }
            Err(code) if !self.retry(code) => return Some((self, Err(from_win32(code)))),
            Err(_) => {}
        }
        self.issue()
    }

    /// A chunk refused for lack of system resources is tried smaller, after a pause: the system has
    /// no event for when it has them again.
    fn retry(&mut self, code: u32) -> bool {
        const ERROR_NO_SYSTEM_RESOURCES: u32 = 1450;
        const ERROR_WORKING_SET_QUOTA: u32 = 1453;
        if !matches!(code, ERROR_NO_SYSTEM_RESOURCES | ERROR_WORKING_SET_QUOTA) || self.retries >= 8 {
            return false;
        }
        if self.chunk > 64 << 10 {
            self.chunk /= 2;
        }
        std::thread::sleep(Duration::from_millis(1 << self.retries));
        self.retries += 1;
        true
    }
}

/// Source buffers kept for the next reads, within the staging size: what was in flight at once.
#[derive(Default)]
struct Buffers {
    free: Vec<Vec<u8>>,
    kept: u64,
}

impl Buffers {
    fn take(&mut self, len: usize) -> Option<Vec<u8>> {
        let at = self.free.iter().position(|b| b.len() >= len)?;
        let data = self.free.swap_remove(at);
        self.kept -= data.len() as u64;
        Some(data)
    }

    fn put(&mut self, data: Vec<u8>) {
        let size = data.len() as u64;
        if size != 0 && data.len() <= KEPT && self.kept + size <= STAGING.load(Ordering::Relaxed) {
            self.kept += size;
            self.free.push(data);
        }
    }
}

/// `SCARLETT_DSTORAGE_WORKERS=<n>`, or one a processor of the streaming set: unpacking is bound by
/// the CPU and grows with every processor. More than the processor group holds add nothing.
fn workers() -> u32 {
    const GROUP: u32 = 64;
    let asked = std::env::var("SCARLETT_DSTORAGE_WORKERS").ok().and_then(|n| n.trim().parse::<u32>().ok());
    match asked {
        Some(n) if n > 0 => n.min(GROUP),
        _ => host::processors().count_ones().max(1),
    }
}

fn start_workers() -> u32 {
    let started = (0..workers()).filter(|_| host::spawn_worker(work)).count() as u32;
    if started == 0 {
        say(format_args!("no worker thread started"));
        return 0;
    }
    say(format_args!("{started} workers for processors {:#x}", host::processors()));
    log("dstorage: the title's files are loaded by the Rust DirectStorage (zlib-rs, fast-bcpack)");
    crate::psm::window_pc_on_exit(Some(at_exit));
    started
}

fn work() {
    if let Some(pool) = Pool::started() {
        pool.work();
    }
}

unsafe extern "C" fn at_exit() {
    if let Some(pool) = Pool::started() {
        summary("total at exit", pool.lock().totals, "");
    }
}

fn summary(what: &str, totals: Totals, more: &str) {
    let Totals { requests, failed, read, written } = totals;
    log(&format!(
        "dstorage: {what}: {requests} requests, {read} bytes read, {written} bytes written, {failed} failed{more}"
    ));
}

/// What a test may look at.
#[cfg(test)]
impl Pool {
    pub fn buffers_kept(&self) -> u64 {
        locked(&self.buffers).kept
    }
}
