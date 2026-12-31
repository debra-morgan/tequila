//! What the title's passes go into: a queue that PipeWire empties, and a thread that asks the title for
//! the next pass. While PipeWire does not play, that thread empties the queue in its place.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use super::pipewire::{MAX_CYCLE, Stream};
use super::{RATE, log, log_once, rtkit, silent};
use crate::sys::locked;

/// Frames in a pass: the title counts on 256 (141e7f580).
pub const PERIOD: usize = 256;
pub(super) const PASS: Duration = Duration::from_nanos(PERIOD as u64 * 1_000_000_000 / RATE as u64);
/// Frames the title may have queued.
pub(super) const BUFFER: usize = RATE as usize / 25;
/// Frames kept below those, unseen by the title: playing starts once they are there, and a pass that
/// comes late (a busy frame) plays from them instead of leaving a gap. 40 ms.
pub(super) const RESERVE: usize = RATE as usize / 25;

/// The title gives its device up after 100 ms without the event.
const STALLED: Duration = Duration::from_millis(80);
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LAST_RETRY: Duration = Duration::from_secs(5);

/// The nice value of the title's audio thread, whose passes have to come on time in a busy frame.
const HURRIED: i32 = -10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pass {
    Quiet,
    Audible,
    /// A silent pass that was held back.
    HeldSilence,
}

pub(super) struct Ring {
    data: Vec<f32>,
    channels: usize,
    read: usize,
    pub(super) frames: usize,
    /// More frames the queue may hold, as PipeWire takes many passes at once.
    extra: usize,
    primed: bool,
    pass: Pass,
    pub(super) written: u64,
    /// Frames PipeWire took time for, in all and in its last cycle.
    drained: u64,
    cycle: usize,
    pub(super) gaps: u64,
}

impl Ring {
    pub(super) fn new(channels: usize) -> Self {
        Self {
            data: vec![0.0; (MAX_CYCLE + PERIOD + BUFFER + RESERVE) * channels],
            channels,
            read: 0,
            frames: 0,
            extra: 0,
            primed: false,
            pass: Pass::Quiet,
            written: 0,
            drained: 0,
            cycle: 0,
            gaps: 0,
        }
    }

    fn capacity(&self) -> usize {
        self.data.len() / self.channels
    }

    /// Frames the title may still queue. It doesn't see the reserve.
    pub(super) fn room(&self) -> usize {
        BUFFER - self.frames.saturating_sub(RESERVE + self.extra).min(BUFFER)
    }

    fn clear(&mut self) {
        (self.frames, self.extra, self.primed, self.pass) = (0, 0, false, Pass::Quiet);
    }

    /// PipeWire stopped playing: only the reserve is worth keeping.
    pub(super) fn cut(&mut self) {
        self.skip(self.frames.saturating_sub(RESERVE));
        (self.extra, self.pass) = (0, Pass::Quiet);
    }

    pub(super) fn skip(&mut self, frames: usize) {
        let frames = frames.min(self.frames);
        self.read = (self.read + frames) % self.capacity();
        self.frames -= frames;
    }

    /// How often to queue a pass. The title now and then has nothing ready and hands over silence
    /// between two passes of sound. A first silent pass is held back, if there is enough queued: if
    /// sound follows, it was such a hole and is dropped.
    pub(super) fn copies(&mut self, silent: bool) -> usize {
        if !silent {
            self.pass = Pass::Audible;
            return 1;
        }
        if self.pass == Pass::Audible && self.primed && self.frames >= PERIOD && self.room() >= 2 * PERIOD {
            self.pass = Pass::HeldSilence;
            return 0;
        }
        match std::mem::replace(&mut self.pass, Pass::Quiet) {
            Pass::HeldSilence => 2,
            _ => 1,
        }
    }

    pub(super) fn write(&mut self, samples: &[f32]) {
        let frames = (samples.len() / self.channels).min(self.capacity() - self.frames);
        let at = (self.read + self.frames) % self.capacity();
        let first = frames.min(self.capacity() - at);
        let (head, tail) = samples[..frames * self.channels].split_at(first * self.channels);
        self.data[at * self.channels..][..head.len()].copy_from_slice(head);
        self.data[..tail.len()].copy_from_slice(tail);
        self.frames += frames;
        self.written += frames as u64;
    }

    /// One cycle of PipeWire's: what is queued goes into `out`, which is silent.
    pub(super) fn cycle(&mut self, out: &mut [f32]) {
        let wanted = out.len() / self.channels;
        self.cycle = wanted;
        self.drained += wanted as u64;
        if !self.primed {
            // For a cycle shorter than a pass, one pass more than the reserve.
            let enough = if wanted < PERIOD { RESERVE + PERIOD } else { RESERVE };
            if self.frames < enough {
                return;
            }
            self.primed = true;
        }
        self.extra = (wanted + PERIOD).saturating_sub(BUFFER);
        let frames = wanted.min(self.frames);
        let first = frames.min(self.capacity() - self.read);
        let (head, tail) = out[..frames * self.channels].split_at_mut(first * self.channels);
        head.copy_from_slice(&self.data[self.read * self.channels..][..head.len()]);
        tail.copy_from_slice(&self.data[..tail.len()]);
        self.skip(frames);
        self.gaps += u64::from(frames < wanted);
    }
}

/// When to ask the title for a pass while PipeWire plays: evenly, not all the passes of a cycle at once.
pub(super) struct Pacer {
    pub(super) next: Instant,
    retry: Instant,
    asked: u64,
    last: Option<(u64, u64, Pass)>,
}

impl Pacer {
    pub(super) fn new(now: Instant) -> Self {
        Self { next: now, retry: now, asked: 0, last: None }
    }

    pub(super) fn ask(&mut self, ring: &Ring, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        let period = PERIOD as u64;
        let (queued, cycle) = (ring.frames as u64, ring.cycle as u64);
        let progress = (ring.drained, ring.written, ring.pass);
        if self.last == Some(progress) {
            return false;
        }
        let refill = queued < RESERVE as u64 + cycle.saturating_sub(period);
        // The title then mixes as fast as it can.
        let behind = ring.primed && queued < RESERVE as u64 / 2;
        let limit = (BUFFER + RESERVE + ring.extra) as u64;
        if limit.saturating_sub(queued) < period {
            self.asked = ring.drained;
            return false;
        }
        if ring.pass == Pass::HeldSilence && now < self.retry && cycle > 0 {
            let since = self.last.map_or(0, |(drained, ..)| drained);
            let available = queued + ring.drained.saturating_sub(since);
            let cycles_of = |frames: u64| frames.div_ceil(cycle) * cycle;
            if available >= cycles_of(period * 3 / 2) && available + period >= cycles_of(period * 5 / 2) {
                self.next = self.retry;
                return false;
            }
        }
        if ring.drained.saturating_sub(self.asked) >= period {
            self.asked = (self.asked + period).max(ring.drained.saturating_sub(limit));
        } else if refill || (cycle > period && queued < cycle) {
            self.asked = ring.drained;
        } else {
            return false;
        }
        self.last = Some(progress);
        self.retry = now + PASS * 3 / 2;
        let earliest = if behind { now } else { now + PASS * 9 / 10 };
        self.next = if refill { earliest } else { (self.next + PASS).max(earliest) };
        true
    }
}

/// What the title's calls, the worker and PipeWire's thread share.
pub(super) struct Shared {
    ring: Mutex<Ring>,
    running: AtomicBool,
    closing: AtomicBool,
    /// PipeWire empties the queue.
    playing: AtomicBool,
    worker: OnceLock<Thread>,
}

impl Shared {
    fn new(channels: usize) -> Self {
        Self {
            ring: Mutex::new(Ring::new(channels)),
            running: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            worker: OnceLock::new(),
        }
    }

    pub(super) fn wake(&self) {
        if let Some(worker) = self.worker.get() {
            worker.unpark();
        }
    }

    /// On PipeWire's thread, which must not wait: the others hold the lock for microseconds, and if
    /// it still isn't free this cycle is silent.
    pub(super) fn cycle(&self, out: &mut [f32]) {
        const TRIES: usize = 256;
        out.fill(0.0);
        if !self.running.load(Ordering::Acquire) {
            return;
        }
        for _ in 0..TRIES {
            match self.ring.try_lock() {
                Ok(mut ring) => return ring.cycle(out),
                Err(TryLockError::Poisoned(ring)) => return ring.into_inner().cycle(out),
                Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
            }
        }
    }
}

/// The way to PipeWire: connected, or tried again now and then.
struct Output {
    speakers: u32,
    stream: Option<Stream>,
    retry_at: Option<Instant>,
    wait: Duration,
    seen: u64,
    heard: Instant,
}

impl Output {
    fn new(speakers: u32) -> Self {
        let now = Instant::now();
        let retry_at = (!silent()).then_some(now);
        Self { speakers, stream: None, retry_at, wait: FIRST_RETRY, seen: 0, heard: now }
    }

    fn retry(&mut self, now: Instant) {
        self.stream = None;
        self.retry_at = Some(now + self.wait);
        self.wait = (self.wait * 2).min(LAST_RETRY);
    }

    fn connect(&mut self, shared: &Arc<Shared>, now: Instant) {
        if self.stream.as_ref().is_some_and(Stream::lost) {
            self.retry(now);
        }
        if self.stream.is_none() && self.retry_at.is_some_and(|at| now >= at) {
            self.seen = 0;
            match Stream::open(shared, self.speakers) {
                Ok(stream) => (self.stream, self.retry_at) = (Some(stream), None),
                Err(why) => {
                    log_once(&format!("output: no PipeWire ({why}); the sound goes nowhere"));
                    self.retry(now);
                }
            }
        }
    }

    /// Whether PipeWire asked for sound lately. It asks for none while it has no output, or changes it.
    fn plays(&mut self, now: Instant, cycle: usize) -> bool {
        let Some(stream) = &self.stream else { return false };
        let cycles = stream.cycles();
        if cycles != self.seen {
            (self.seen, self.heard) = (cycles, now);
            self.wait = FIRST_RETRY;
        }
        self.seen > 0 && now < self.heard + stalled(cycle)
    }
}

fn stalled(cycle: usize) -> Duration {
    STALLED.max(PASS * (cycle * 3 / 2) as u32 / PERIOD as u32)
}

fn work(shared: &Arc<Shared>, speakers: u32, ask: impl Fn()) {
    let mut output = Output::new(speakers);
    let mut pacer = Pacer::new(Instant::now());
    let mut silent_next = Instant::now();
    output.connect(shared, Instant::now());
    while !shared.closing.load(Ordering::Acquire) {
        if !shared.running.load(Ordering::Acquire) {
            thread::park();
            silent_next = Instant::now();
            continue;
        }
        output.connect(shared, Instant::now());
        let now = Instant::now();
        let mut ring = locked(&shared.ring);
        let plays = output.plays(now, ring.cycle);
        if plays != shared.playing.swap(plays, Ordering::AcqRel) {
            log(if plays { "output: PipeWire plays" } else { "output: PipeWire takes no sound; it is dropped" });
            if !plays {
                ring.cut();
                silent_next = now;
            }
        }
        let (due, deadline) = if plays {
            let due = pacer.ask(&ring, now);
            let stall = output.heard + stalled(ring.cycle);
            (due, if pacer.next > now { pacer.next.min(stall) } else { stall })
        } else if now >= silent_next {
            ring.skip(PERIOD);
            // Late wakes are caught up on, but not a long stop.
            silent_next = if now > silent_next + STALLED { now + PASS } else { silent_next + PASS };
            (true, silent_next)
        } else {
            (false, silent_next)
        };
        drop(ring);
        if due {
            ask();
        }
        thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

pub struct Sink {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<Result<(), u32>>>,
}

impl Sink {
    /// `event` is signalled each time a pass is wanted, until this is dropped.
    pub fn open(speakers: u32, event: *mut c_void) -> Option<Self> {
        let shared = Arc::new(Shared::new(speakers.count_ones() as usize));
        let (theirs, event) = (Arc::clone(&shared), event as usize);
        let worker = yeet_kernel32::spawn_title_thread("yeet sound", 0, move || {
            work(&theirs, speakers, || {
                yeet_kernel32::SetEvent(event as *mut c_void);
            });
        });
        let worker = worker.inspect_err(|why| log(&format!("output: no thread: {why}"))).ok()?;
        let _ = shared.worker.set(worker.thread().clone());
        Some(Self { shared, worker: Some(worker) })
    }

    fn ring(&self) -> MutexGuard<'_, Ring> {
        locked(&self.shared.ring)
    }

    /// False if it runs already.
    pub fn start(&self) -> bool {
        let started = !self.shared.running.swap(true, Ordering::AcqRel);
        self.shared.wake();
        started
    }

    pub fn stop(&self) {
        self.shared.running.store(false, Ordering::Release);
    }

    /// Drops what is queued. False if it runs.
    pub fn reset(&self) -> bool {
        let stopped = !self.shared.running.load(Ordering::Acquire);
        if stopped {
            self.ring().clear();
        }
        stopped
    }

    pub fn has_room(&self) -> bool {
        self.ring().room() >= PERIOD
    }

    pub fn write(&self, pass: &[f32]) {
        let playing = self.shared.playing.load(Ordering::Acquire);
        let silent = pass.iter().all(|&s| s == 0.0);
        let mut ring = self.ring();
        let copies = if playing { ring.copies(silent) } else { 1 };
        for _ in 0..copies {
            ring.write(pass);
        }
        drop(ring);
        // The next one may be due.
        self.shared.wake();
    }

    /// Raises the calling thread's priority, once, if anybody hears it.
    pub fn hurry_this_thread(&self) {
        thread_local!(static HURRIES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if self.shared.playing.load(Ordering::Acquire) && !HURRIES.replace(true) {
            rtkit::raise_this_thread(HURRIED);
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.stop();
        self.shared.closing.store(true, Ordering::Release);
        self.shared.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let ring = self.ring();
        log(&format!("output: closed after {} frames, {} gaps", ring.written, ring.gaps));
    }
}
