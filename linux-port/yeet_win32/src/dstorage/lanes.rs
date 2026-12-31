//! What runs next and when a status completes: one lane per queue, all under the pool's lock.
//!
//! Completion stays in order: a status entry is written once every earlier request on its queue has
//! finished, with the first failure since the previous entry.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/dstorage.rs (`Lanes`, `Lane`, `FileRef`, `Status`); the port's
//! changes are in rust/pengvin/PORT-CHANGES.md.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use yeet_com::S_OK;

use super::{Destination, E_PENDING, Instance, PAGE_DESTINATION, PAGES, Request, StatusArray};
use super::{add_ref, host, release, say};
use crate::HRESULT;

pub const DEFAULT_STAGING: u64 = 32 << 20;
/// Source bytes in flight at most (SetStagingBufferSize).
pub static STAGING: AtomicU64 = AtomicU64::new(DEFAULT_STAGING);

/// Priority weights per class (low, normal, high, real-time): about 10x per level, counted against
/// request sizes.
const COST: [u64; 4] = [1000, 100, 10, 1];

pub enum Command {
    Read(Read),
    Status(Status),
}

pub struct Read {
    pub request: Request,
    pub into: Destination,
    pub file: Option<FileRef>,
    overlap_told: bool,
}

impl Read {
    pub fn new(request: Request, into: Destination, file: Option<FileRef>) -> Read {
        Read { request, into, file, overlap_told: false }
    }

    /// Whether starting it issues a file read; the rest needs only the CPU.
    pub fn from_file(&self) -> bool {
        self.file.is_some()
    }

    /// Whether its destination is still a page list, which no pager took.
    pub fn unresolved(&self) -> bool {
        self.request.options & PAGE_DESTINATION != 0 && self.into.kind != PAGES
    }

    /// The memory it writes, as far as known: an upload slice comes only when it runs, and is its own.
    fn write_span(&self) -> Option<Range<usize>> {
        let request = &self.request;
        let mut len = request.destination_size;
        if !request.packed() {
            len = len.min(request.source_size);
        }
        if self.into.cpu.is_null() || self.unresolved() || len == 0 {
            return None;
        }
        let start = self.into.cpu.addr();
        Some(start..start.saturating_add(len as usize))
    }
}

/// A reference on a request's file, held until the request ends: the title may release a file it
/// has just enqueued reads of.
pub struct FileRef(*mut Instance<host::File>);

impl FileRef {
    pub fn of(request: &Request) -> Option<FileRef> {
        request.reads_file().then(|| {
            let file = request.source.cast::<Instance<host::File>>().cast_mut();
            // SAFETY: for these options the source is a file object the title holds.
            unsafe { add_ref(file) };
            FileRef(file)
        })
    }

    pub fn file(&self) -> &host::File {
        // SAFETY: we hold a reference.
        unsafe { &(*self.0).state }
    }
}

impl Drop for FileRef {
    fn drop(&mut self) {
        // SAFETY: gives up our reference.
        unsafe { release(self.0) };
    }
}

pub struct Status {
    array: *mut Instance<StatusArray>,
    index: u32,
}

impl Status {
    /// Makes the entry pending; None if the array has no such entry.
    ///
    /// # Safety
    /// `array` is an array the caller holds.
    pub unsafe fn of(array: *mut Instance<StatusArray>, index: u32) -> Option<Status> {
        // SAFETY: the caller's.
        unsafe {
            (&(*array).state.entries).get(index as usize)?.store(E_PENDING, Ordering::Release);
            add_ref(array);
        }
        Some(Status { array, index })
    }

    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked in `of`.
        unsafe { &(&(*self.array).state.entries)[self.index as usize] }
    }
}

impl Drop for Status {
    fn drop(&mut self) {
        // SAFETY: gives up our reference.
        unsafe { release(self.array) };
    }
}

// SAFETY: requests point into title memory and our own objects, which stay valid until the title
// has seen them complete; files and status arrays count their references atomically; the hooks'
// tokens may be given back on any thread (dstorage_pc.h).
unsafe impl Send for Read {}
unsafe impl Send for Status {}

/// A started request's place in the books.
#[derive(Clone, Copy)]
pub struct Ticket {
    lane: u64,
    seq: u64,
    staged: u64,
    /// Where its span in `Lanes::writes` starts.
    writes: Option<usize>,
    /// Bytes read from the file, and bytes to write.
    source: u32,
    destination: u32,
}

pub struct Job {
    pub ticket: Ticket,
    pub read: Read,
}

pub enum Next {
    Run(Job),
    /// The next request needs the CPU, which the caller does not have to give.
    NeedsCpu,
    Nothing,
}

/// What a queue did, or all of them.
#[derive(Clone, Copy, Default)]
pub struct Totals {
    pub requests: u64,
    pub failed: u64,
    pub read: u64,
    pub written: u64,
}

impl Totals {
    fn count(&mut self, ticket: &Ticket, ok: bool) {
        self.requests += 1;
        if ok {
            self.read += u64::from(ticket.source);
            self.written += u64::from(ticket.destination);
        } else {
            self.failed += 1;
        }
    }
}

struct Write {
    end: usize,
    offset: u64,
    kind: u32,
}

#[derive(Default)]
pub struct Lanes {
    lanes: HashMap<u64, Lane>,
    next_id: u64,
    next_seq: u64,
    staged: u64,
    /// File reads issued and not yet complete.
    reading: u32,
    /// The memory running requests write, by start; no two overlap.
    writes: BTreeMap<usize, Write>,
    /// Weighted round robin: each class's virtual time (bytes x cost) and the lane clock of the last
    /// start.
    clock: [u64; 4],
    now: u64,
    lane_now: [u64; 4],
    pub totals: Totals,
}

struct Lane {
    class: usize,
    capacity: usize,
    clock: u64,
    unsubmitted: Vec<Command>,
    reads: VecDeque<(u64, Read)>,
    statuses: VecDeque<(u64, Status)>,
    running: BTreeSet<u64>,
    /// The first failure of each stretch between two statuses.
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
    waiting: bool,
    totals: Totals,
}

impl Lanes {
    pub fn open(&mut self, priority: i8, capacity: u16) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.lanes.insert(id, Lane::new(priority, capacity));
        id
    }

    /// The lane to start from: of the class, then the lane, with the least virtual time.
    fn pick(&mut self) -> Option<u64> {
        let (clock, writes) = (&self.clock, &self.writes);
        let (_, id) = self
            .lanes
            .iter_mut()
            .filter_map(|(&id, lane)| {
                let (seq, read) = lane.reads.front_mut()?;
                if let Some(span) = read.write_span()
                    && let Some((start, other)) = overlapping(writes, &span)
                {
                    tell_overlap(read, &span, start, other);
                    return None;
                }
                Some(((clock[lane.class], Reverse(lane.class), lane.clock, *seq), id))
            })
            .min_by_key(|(order, _)| *order)?;
        // The chosen lane waits for room rather than being bypassed; one request always may start.
        let read = &self.lanes[&id].reads.front()?.1;
        let staged = self.staged + u64::from(read.request.source_size);
        if self.staged > 0 && staged > STAGING.load(Ordering::Relaxed) {
            return None;
        }
        // And no more reads at once than the device takes.
        if read.from_file()
            && let Some(limit) = read.file.as_ref().map(|f| f.file().limit)
            && limit != 0
            && self.reading >= limit
        {
            return None;
        }
        Some(id)
    }

    pub fn can_start(&mut self) -> bool {
        self.pick().is_some()
    }

    /// Starts the next request. Without `cpu`, only one that begins with a file read.
    pub fn start(&mut self, cpu: bool) -> Next {
        let Some(id) = self.pick() else { return Next::Nothing };
        let Some(lane) = self.lanes.get_mut(&id) else { return Next::Nothing };
        if !cpu && lane.reads.front().is_some_and(|(_, read)| !read.from_file()) {
            return Next::NeedsCpu;
        }
        let Some((seq, read)) = lane.reads.pop_front() else { return Next::Nothing };
        let request = &read.request;
        let span = read.write_span();
        if let Some(span) = &span {
            let write = Write { end: span.end, offset: request.offset, kind: read.into.kind };
            self.writes.insert(span.start, write);
        }
        lane.running.insert(seq);
        let ticket = Ticket {
            lane: id,
            seq,
            staged: request.source_size.into(),
            writes: span.map(|span| span.start),
            source: if read.from_file() { request.source_size } else { 0 },
            destination: request.destination_size,
        };
        self.staged += ticket.staged;
        self.reading += u32::from(read.from_file());
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        let class = lane.class;
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Next::Run(Job { ticket, read })
    }

    /// A file read is over; its request goes on.
    pub fn read_over(&mut self) {
        self.reading -= 1;
    }

    /// The request is over. True when a thread waits for its queue.
    pub fn finish(&mut self, ticket: Ticket, result: Result<(), HRESULT>) -> bool {
        self.staged -= ticket.staged;
        if let Some(start) = ticket.writes {
            self.writes.remove(&start);
        }
        self.totals.count(&ticket, result.is_ok());
        let Some(lane) = self.lanes.get_mut(&ticket.lane) else { return false };
        lane.totals.count(&ticket, result.is_ok());
        lane.running.remove(&ticket.seq);
        if let Err(hr) = result {
            lane.fail(ticket.seq, hr);
        }
        lane.flush();
        std::mem::take(&mut lane.waiting)
    }

    /// Whether the lane has something new to start.
    pub fn submit(&mut self, id: u64) -> bool {
        let Some(class) = self.lanes.get(&id).filter(|l| !l.closed).map(|l| l.class) else {
            return false;
        };
        // A class that had nothing waiting starts from now, not from the credit it left behind.
        if !self.lanes.values().any(|l| l.class == class && !l.reads.is_empty()) {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else { return false };
        let before = lane.reads.len();
        if before == 0 {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        for command in lane.unsubmitted.drain(..) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(read) => lane.reads.push_back((seq, read)),
                Command::Status(status) => lane.statuses.push_back((seq, status)),
            }
        }
        lane.flush();
        lane.reads.len() > before
    }

    pub fn room(&self, id: u64) -> Room {
        let Some(lane) = self.lanes.get(&id).filter(|l| !l.closed) else { return Room::Closed };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            Room::Free
        } else if !lane.unsubmitted.is_empty() {
            Room::Unsubmitted
        } else {
            Room::Full
        }
    }

    /// Only with room.
    pub fn push(&mut self, id: u64, command: Command) {
        if let Some(lane) = self.lanes.get_mut(&id) {
            lane.unsubmitted.push(command);
        }
    }

    /// The caller is about to wait for the queue.
    pub fn wait_for(&mut self, id: u64) {
        if let Some(lane) = self.lanes.get_mut(&id) {
            lane.waiting = true;
        }
    }

    /// Takes what has not started, to be dropped without the lock: a file's or an array's last
    /// reference may go with it, and the hooks are called.
    pub fn close(&mut self, id: u64) -> Option<(Vec<Command>, VecDeque<(u64, Read)>, VecDeque<(u64, Status)>)> {
        let lane = self.lanes.get_mut(&id)?;
        lane.closed = true;
        Some((
            std::mem::take(&mut lane.unsubmitted),
            std::mem::take(&mut lane.reads),
            std::mem::take(&mut lane.statuses),
        ))
    }

    pub fn busy(&self, id: u64) -> bool {
        self.lanes.get(&id).is_some_and(|lane| !lane.running.is_empty())
    }

    pub fn remove(&mut self, id: u64) -> Option<Totals> {
        self.lanes.remove(&id).map(|lane| lane.totals)
    }
}

pub enum Room {
    Free,
    /// Full, with commands that wait for a Submit.
    Unsubmitted,
    Full,
    Closed,
}

fn overlapping<'a>(writes: &'a BTreeMap<usize, Write>, span: &Range<usize>) -> Option<(usize, &'a Write)> {
    // They do not overlap each other, so the last one to start before our end ends last too.
    writes.range(..span.end).next_back().filter(|(_, w)| w.end > span.start).map(|(&start, w)| (start, w))
}

/// Two requests under way for the same memory: the later one waits. Said once per request.
fn tell_overlap(read: &mut Read, span: &Range<usize>, start: usize, other: &Write) {
    static SAID: AtomicU32 = AtomicU32::new(0);
    if std::mem::replace(&mut read.overlap_told, true) || SAID.fetch_add(1, Ordering::Relaxed) >= 64 {
        return;
    }
    say(format_args!(
        "decode destination overlap: offset {} (kind {}, {:#x}+{}) waits for offset {} (kind {}, {start:#x}+{})",
        read.request.offset,
        read.into.kind,
        span.start,
        span.len(),
        other.offset,
        other.kind,
        other.end - start,
    ));
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: (priority.clamp(-1, 2) + 1) as usize,
            capacity: capacity.into(),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeSet::new(),
            failures: BTreeMap::new(),
            closed: false,
            waiting: false,
            totals: Totals::default(),
        }
    }

    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Notes a failure, unless an earlier request that the same status reports failed too: a queue
    /// without statuses must not gather them.
    fn fail(&mut self, seq: u64, hr: HRESULT) {
        let status = self.statuses.partition_point(|&(s, _)| s < seq);
        let from = status.checked_sub(1).map_or(0, |before| self.statuses[before].0);
        let to = self.statuses.get(status).map_or(u64::MAX, |s| s.0);
        let kept = self.failures.range(from..to).next().map(|(&at, _)| at);
        if kept.is_some_and(|at| at < seq) {
            return;
        }
        if let Some(later) = kept {
            self.failures.remove(&later);
        }
        self.failures.insert(seq, hr);
    }

    /// Completes the statuses at the front with nothing left before them.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first().copied()).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else { return };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later).into_values().next();
            // Release: all that the requests before it wrote comes first.
            status.entry().store(first.unwrap_or(S_OK), Ordering::Release);
        }
    }
}

/// What a test may look at.
#[cfg(test)]
impl Lanes {
    /// Work and failures on the books; zero when idle.
    pub fn held(&self) -> usize {
        self.staged as usize
            + self.reading as usize
            + self.writes.len()
            + self.lanes.values().map(|l| l.failures.len()).sum::<usize>()
    }

    pub fn running(&self, id: u64) -> usize {
        self.lanes[&id].running.len()
    }

    pub fn waited_for(&self, id: u64) -> bool {
        self.lanes[&id].waiting
    }
}

#[cfg(test)]
impl Ticket {
    pub fn lane(&self) -> u64 {
        self.lane
    }
}
