//! `VirtualAlloc` and its family: one table of reservations for the exe, the DLLs and port.dll.
//!
//! A reservation is address space only (`PROT_NONE`, `MAP_NORESERVE`): no page of it is memory before
//! a commit, whatever its size, and a decommit gives the memory back. An address the caller names
//! is taken or refused with ERROR_INVALID_ADDRESS; the block is never put elsewhere. As on
//! Windows it is rounded down to 64 KiB when reserving.
//!
//! Without an address a reservation goes to the lowest free one from 4 GiB up. Windows and Wine hand
//! addresses out from the bottom too, and port.dll needs it: its shaders read the title's memory
//! only below 128 GiB. Below 4 GiB stays free for what the title wants there.
//!
//! Refused, with ERROR_INVALID_PARAMETER and one line in the log: large pages, write watches,
//! placeholders, physical pages, guard pages. PAGE_NOCACHE and PAGE_WRITECOMBINE are remembered and
//! have no effect. `MEM_RESET` keeps the contents, which is allowed.
//!
//! `VirtualQuery` answers for memory that is not from here too, from /proc/self/maps: the images,
//! stacks and the host's heap.
//!
//! The port's own. PengVIn's winmem.rs has the same functions on a table that also serves GPU
//! sharing and write watches.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::io;
use std::ops::Range;
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::sync::{BOOL, CURRENT_PROCESS_HANDLE, FALSE, HANDLE, TRUE};
use crate::winerror::{
    ERROR_BAD_LENGTH, ERROR_INVALID_ADDRESS, ERROR_INVALID_HANDLE, ERROR_INVALID_PARAMETER, ERROR_NOACCESS,
    ERROR_NOT_ENOUGH_MEMORY, ERROR_PARTIAL_COPY, ERROR_SUCCESS,
};
use crate::{guard, locked, put, require};

const PAGE: usize = 4096;
/// Where a reservation may begin.
const GRANULARITY: usize = 64 << 10;
/// The first address and the end of what Windows gives a process.
const LOWEST: usize = GRANULARITY;
const END: usize = 0x7FFF_FFFF_0000;
/// Where blocks without an address go, while they fit.
const LOW: Range<usize> = 1 << 32..1 << 37;

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_FREE: u32 = 0x1_0000;
const MEM_RESET: u32 = 0x8_0000;
const MEM_TOP_DOWN: u32 = 0x10_0000;
const MEM_RESET_UNDO: u32 = 0x100_0000;

const MEM_PRIVATE: u32 = 0x2_0000;
const MEM_MAPPED: u32 = 0x4_0000;
const MEM_IMAGE: u32 = 0x100_0000;

const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_EXECUTE: u32 = 0x10;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
const PAGE_NOCACHE: u32 = 0x200;
const PAGE_WRITECOMBINE: u32 = 0x400;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MEMORY_BASIC_INFORMATION {
    pub BaseAddress: usize,
    pub AllocationBase: usize,
    pub AllocationProtect: u32,
    pub PartitionId: u16,
    pub RegionSize: usize,
    pub State: u32,
    pub Protect: u32,
    pub Type: u32,
}

const _: () = assert!(size_of::<MEMORY_BASIC_INFORMATION>() == 48);

struct Reservation {
    end: usize,
    protect: u32,
    /// The committed pages: start -> (end, protection). Neighbours of one protection are one run.
    committed: BTreeMap<usize, (usize, u32)>,
}

impl Reservation {
    /// The committed run that holds `at`.
    fn run(&self, at: usize) -> Option<(Range<usize>, u32)> {
        let (&start, &(end, protect)) = self.committed.range(..=at).next_back()?;
        (at < end).then_some((start..end, protect))
    }

    fn is_committed(&self, range: &Range<usize>) -> bool {
        let mut at = range.start;
        while at < range.end {
            match self.run(at) {
                Some((run, _)) => at = run.end,
                None => return false,
            }
        }
        true
    }

    /// Takes `range` out of the runs, cutting those that reach over its ends.
    fn clear(&mut self, range: &Range<usize>) {
        if let Some((run, protect)) = self.run(range.start)
            && run.start < range.start
        {
            self.committed.insert(run.start, (range.start, protect));
            if run.end > range.end {
                self.committed.insert(range.end, (run.end, protect));
            }
        }
        while let Some((&start, &(end, protect))) = self.committed.range(range.clone()).next() {
            self.committed.remove(&start);
            if end > range.end {
                self.committed.insert(range.end, (end, protect));
            }
        }
    }

    fn set(&mut self, range: &Range<usize>, protect: u32) {
        self.clear(range);
        let (mut start, mut end) = (range.start, range.end);
        if let Some((&before, &(before_end, same))) = self.committed.range(..start).next_back()
            && before_end == start
            && same == protect
        {
            start = before;
        }
        if let Some(&(after_end, same)) = self.committed.get(&end)
            && same == protect
        {
            self.committed.remove(&end);
            end = after_end;
        }
        self.committed.insert(start, (end, protect));
    }
}

type Table = BTreeMap<usize, Reservation>;

/// Every reservation made here, by its base. Locked over the system call that goes with a change,
/// so that the two never disagree.
static TABLE: Mutex<Table> = Mutex::new(BTreeMap::new());

fn held(table: &mut Table, at: usize) -> Option<(usize, &mut Reservation)> {
    let (&base, reservation) = table.range_mut(..=at).next_back()?;
    (at < reservation.end).then_some((base, reservation))
}

/// The whole pages that hold `[at, at + len)`.
fn pages(at: usize, len: usize) -> Option<Range<usize>> {
    let end = at.checked_add(len)?.checked_next_multiple_of(PAGE)?;
    (len != 0).then_some(at - at % PAGE..end)
}

/// The host's bits for a Windows protection; None: one that is not supported.
fn bits(protect: u32) -> Option<libc::c_int> {
    Some(match protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE) {
        PAGE_NOACCESS => libc::PROT_NONE,
        PAGE_READONLY => libc::PROT_READ,
        PAGE_READWRITE => libc::PROT_READ | libc::PROT_WRITE,
        PAGE_EXECUTE | PAGE_EXECUTE_READ => libc::PROT_READ | libc::PROT_EXEC,
        PAGE_EXECUTE_READWRITE => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        _ => return None,
    })
}

fn protection_of(bits: libc::c_int) -> u32 {
    let has = |bit| bits & bit != 0;
    match (has(libc::PROT_EXEC), has(libc::PROT_WRITE), has(libc::PROT_READ)) {
        (true, true, _) => PAGE_EXECUTE_READWRITE,
        (true, false, _) => PAGE_EXECUTE_READ,
        (false, true, _) => PAGE_READWRITE,
        (false, false, true) => PAGE_READONLY,
        (false, false, false) => PAGE_NOACCESS,
    }
}

/// ERROR_INVALID_PARAMETER for what is not supported, said once.
fn unsupported(what: &'static str, value: u32) -> u32 {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!("{what} {value:#x} is not supported: refused");
    }
    ERROR_INVALID_PARAMETER
}

const SPACE_ONLY: libc::c_int = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE;

fn unmap(range: Range<usize>) {
    if !range.is_empty() {
        // SAFETY: callers pass address space of ours that nobody uses any more.
        unsafe { libc::munmap(range.start as *mut c_void, range.len()) };
    }
}

/// `len` bytes of address space at `at`, or ERROR_INVALID_ADDRESS if anything is there.
fn reserve_at(at: usize, len: usize) -> Result<usize, u32> {
    let end = at.checked_add(len).ok_or(ERROR_INVALID_PARAMETER)?;
    require(at >= LOWEST && end <= END, ERROR_INVALID_ADDRESS)?;
    // SAFETY: MAP_FIXED_NOREPLACE replaces nothing.
    let got = unsafe {
        libc::mmap(at as *mut c_void, len, libc::PROT_NONE, SPACE_ONLY | libc::MAP_FIXED_NOREPLACE, -1, 0)
    };
    if got == libc::MAP_FAILED {
        return Err(match io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOMEM) => ERROR_NOT_ENOUGH_MEMORY,
            _ => ERROR_INVALID_ADDRESS,
        });
    }
    if got as usize != at {
        // A kernel without the flag took the address as a hint.
        unmap(got as usize..got as usize + len);
        return Err(ERROR_INVALID_ADDRESS);
    }
    Ok(at)
}

/// The first room for `len` bytes in [`LOW`] between `taken`, which is in order of address.
fn first_gap(taken: impl Iterator<Item = Range<usize>>, len: usize) -> Option<usize> {
    let mut at = LOW.start;
    for block in taken {
        if block.start >= at && block.start - at >= len {
            break;
        }
        at = at.max(block.end.next_multiple_of(GRANULARITY));
    }
    (at < LOW.end && LOW.end - at >= len).then_some(at)
}

/// The lowest free address space in [`LOW`]; None if there is no room.
fn reserve_low(table: &Table, len: usize) -> Option<usize> {
    /// What is there and not from here, the images above all: seen when it was in the way.
    static OTHERS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
    let mut others = locked(&OTHERS);
    loop {
        let mut ours = table.iter().map(|(&base, r)| base..r.end).peekable();
        let mut theirs = others.iter().map(|(&start, &end)| start..end).peekable();
        let taken = std::iter::from_fn(|| match (ours.peek(), theirs.peek()) {
            (Some(a), Some(b)) if b.start < a.start => theirs.next(),
            (Some(_), _) => ours.next(),
            _ => theirs.next(),
        });
        let at = first_gap(taken, len)?;
        match reserve_at(at, len) {
            Ok(at) => return Some(at),
            Err(ERROR_INVALID_ADDRESS) => {}
            Err(_) => return None,
        }
        let mut new = false;
        for m in mappings().ok()?.into_iter().map(|m| m.range).filter(|m| m.start < at + len && at < m.end) {
            new |= others.insert(m.start, m.end) != Some(m.end);
        }
        if !new {
            return None;
        }
    }
}

fn reserve_anywhere(table: &Table, len: usize) -> Result<usize, u32> {
    if let Some(at) = reserve_low(table, len) {
        return Ok(at);
    }
    let room = len.checked_add(GRANULARITY).filter(|&room| room < END).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
    // SAFETY: a new mapping where the kernel has room.
    let raw = unsafe { libc::mmap(null_mut(), room, libc::PROT_NONE, SPACE_ONLY, -1, 0) };
    if raw == libc::MAP_FAILED {
        return Err(ERROR_NOT_ENOUGH_MEMORY);
    }
    let raw = raw as usize;
    let base = raw.next_multiple_of(GRANULARITY);
    unmap(raw..base);
    unmap(base + len..raw + room);
    Ok(base)
}

fn protect_pages(range: &Range<usize>, bits: libc::c_int) -> Result<(), u32> {
    // SAFETY: committed pages of a reservation or an image; the caller asked for this access.
    let failed = unsafe { libc::mprotect(range.start as *mut c_void, range.len(), bits) } != 0;
    require(!failed, ERROR_NOT_ENOUGH_MEMORY)
}

fn commit(base: usize, reservation: &mut Reservation, range: &Range<usize>, protect: u32) -> Result<(), u32> {
    require(range.start >= base && range.end <= reservation.end, ERROR_INVALID_ADDRESS)?;
    protect_pages(range, bits(protect).ok_or(ERROR_INVALID_PARAMETER)?)?;
    reservation.set(range, protect);
    Ok(())
}

fn allocate(at: usize, size: usize, kind: u32, protect: u32) -> Result<usize, u32> {
    let kind = kind & !MEM_TOP_DOWN;
    require(size != 0, ERROR_INVALID_PARAMETER)?;
    if kind == MEM_RESET || kind == MEM_RESET_UNDO {
        let range = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
        let mut table = locked(&TABLE);
        let (_, reservation) = held(&mut table, range.start).ok_or(ERROR_INVALID_ADDRESS)?;
        require(range.end <= reservation.end && reservation.is_committed(&range), ERROR_INVALID_ADDRESS)?;
        return Ok(range.start);
    }
    if kind & !(MEM_COMMIT | MEM_RESERVE) != 0 {
        return Err(unsupported("VirtualAlloc type", kind));
    }
    require(kind != 0, ERROR_INVALID_PARAMETER)?;
    bits(protect).ok_or_else(|| unsupported("page protection", protect))?;

    let mut table = locked(&TABLE);
    if at != 0 && kind & MEM_RESERVE == 0 {
        let range = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
        let (base, reservation) = held(&mut table, range.start).ok_or(ERROR_INVALID_ADDRESS)?;
        commit(base, reservation, &range, protect)?;
        return Ok(range.start);
    }
    // A commit without an address reserves too.
    let start = at - at % GRANULARITY;
    let len = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?.end - start;
    let base = if at == 0 { reserve_anywhere(&table, len)? } else { reserve_at(start, len)? };
    let mut reservation = Reservation { end: base + len, protect, committed: BTreeMap::new() };
    if kind & MEM_COMMIT != 0
        && let Err(code) = commit(base, &mut reservation, &(base..base + len), protect)
    {
        unmap(base..base + len);
        return Err(code);
    }
    table.insert(base, reservation);
    Ok(base)
}

/// # Safety
/// No Rust reference is broken by the access the pages get.
pub unsafe extern "win64" fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void {
    guard(null_mut(), || allocate(at as usize, size, kind, protect).map(|at| at as *mut c_void))
}

fn free(at: usize, size: usize, kind: u32) -> Result<(), u32> {
    let mut table = locked(&TABLE);
    match kind {
        MEM_RELEASE => {
            require(size == 0, ERROR_INVALID_PARAMETER)?;
            let end = table.get(&at).ok_or(ERROR_INVALID_ADDRESS)?.end;
            unmap(at..end);
            table.remove(&at);
            Ok(())
        }
        MEM_DECOMMIT => {
            let (base, reservation) = held(&mut table, at).ok_or(ERROR_INVALID_ADDRESS)?;
            let range = match size {
                // The whole reservation, and only from its base.
                0 if at == base => base..reservation.end,
                0 => return Err(ERROR_INVALID_ADDRESS),
                _ => pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?,
            };
            require(range.end <= reservation.end, ERROR_INVALID_ADDRESS)?;
            // SAFETY: pages of our own reservation, which the caller gives back: fresh address
            // space takes their place, and their memory goes.
            let got = unsafe {
                libc::mmap(
                    range.start as *mut c_void,
                    range.len(),
                    libc::PROT_NONE,
                    SPACE_ONLY | libc::MAP_FIXED,
                    -1,
                    0,
                )
            };
            require(got != libc::MAP_FAILED, ERROR_NOT_ENOUGH_MEMORY)?;
            reservation.clear(&range);
            Ok(())
        }
        _ => Err(ERROR_INVALID_PARAMETER),
    }
}

/// # Safety
/// Nothing uses the pages any more.
pub unsafe extern "win64" fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> BOOL {
    guard(FALSE, || free(at as usize, size, kind).map(|()| TRUE))
}

fn protect(at: usize, size: usize, new: u32) -> Result<u32, u32> {
    let range = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let host = bits(new).ok_or_else(|| unsupported("page protection", new))?;
    let mut table = locked(&TABLE);
    if let Some((_, reservation)) = held(&mut table, range.start) {
        require(range.end <= reservation.end && reservation.is_committed(&range), ERROR_INVALID_ADDRESS)?;
        let (_, old) = reservation.run(range.start).ok_or(ERROR_INVALID_ADDRESS)?;
        protect_pages(&range, host)?;
        reservation.set(&range, new);
        return Ok(old);
    }
    // An image's pages, as for a change of its import table. Nothing else of the host is touched.
    let image = yeet_loader::image_range(range.start).ok_or(ERROR_INVALID_ADDRESS)?;
    require(range.end <= image.end.next_multiple_of(PAGE), ERROR_INVALID_ADDRESS)?;
    let old = mappings()?.into_iter().find(|m| m.range.contains(&range.start)).ok_or(ERROR_INVALID_ADDRESS)?;
    protect_pages(&range, host)?;
    Ok(protection_of(old.bits))
}

/// # Safety
/// `old` is null or writable; no Rust reference is broken by the new access.
pub unsafe extern "win64" fn VirtualProtect(at: *mut c_void, size: usize, new: u32, old: *mut u32) -> BOOL {
    guard(FALSE, || {
        // Windows refuses a null `old` and changes nothing.
        require(!old.is_null(), ERROR_NOACCESS)?;
        let was = protect(at as usize, size, new)?;
        // SAFETY: not null; the caller's promise.
        unsafe { put(old, was) };
        Ok(TRUE)
    })
}

/// A line of /proc/self/maps.
struct Mapping {
    range: Range<usize>,
    bits: libc::c_int,
    file: bool,
}

fn mappings() -> Result<Vec<Mapping>, u32> {
    let text = std::fs::read_to_string("/proc/self/maps").map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
    Ok(text.lines().filter_map(mapping).collect())
}

fn mapping(line: &str) -> Option<Mapping> {
    let mut fields = line.split_ascii_whitespace();
    let (start, end) = fields.next()?.split_once('-')?;
    let access = fields.next()?.as_bytes();
    let inode = fields.nth(2)?;
    let bit = |i: usize, letter: u8, bit| if access.get(i) == Some(&letter) { bit } else { 0 };
    Some(Mapping {
        range: usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?,
        bits: bit(0, b'r', libc::PROT_READ) | bit(1, b'w', libc::PROT_WRITE) | bit(2, b'x', libc::PROT_EXEC),
        file: inode != "0",
    })
}

fn query(at: usize) -> Result<MEMORY_BASIC_INFORMATION, u32> {
    require(at < END, ERROR_INVALID_PARAMETER)?;
    let page = at - at % PAGE;
    let free = MEMORY_BASIC_INFORMATION {
        BaseAddress: page,
        AllocationBase: 0,
        AllocationProtect: 0,
        PartitionId: 0,
        RegionSize: 0,
        State: MEM_FREE,
        Protect: PAGE_NOACCESS,
        Type: 0,
    };
    let mut table = locked(&TABLE);
    if let Some((base, reservation)) = held(&mut table, page) {
        let ours = MEMORY_BASIC_INFORMATION {
            AllocationBase: base,
            AllocationProtect: reservation.protect,
            Type: MEM_PRIVATE,
            ..free
        };
        return Ok(match reservation.run(page) {
            Some((run, protect)) => {
                MEMORY_BASIC_INFORMATION { RegionSize: run.end - page, State: MEM_COMMIT, Protect: protect, ..ours }
            }
            None => {
                let next = reservation.committed.range(page..).next().map_or(reservation.end, |(&start, _)| start);
                MEMORY_BASIC_INFORMATION { RegionSize: next - page, State: MEM_RESERVE, Protect: 0, ..ours }
            }
        });
    }
    // The kernel shows neighbours as one mapping: the table's own are cut off.
    let before = table.range(..page).next_back().map_or(0, |(_, r)| r.end);
    let after = table.range(page..).next().map_or(END, |(&base, _)| base);
    let maps = mappings()?;
    let Some(found) = maps.iter().find(|m| m.range.end > page) else {
        return Ok(MEMORY_BASIC_INFORMATION { RegionSize: after - page, ..free });
    };
    if found.range.start > page {
        return Ok(MEMORY_BASIC_INFORMATION { RegionSize: found.range.start.min(after) - page, ..free });
    }
    let image = yeet_loader::image_range(page);
    let end = found.range.end.min(after).min(image.as_ref().map_or(END, |i| i.end.next_multiple_of(PAGE)));
    let protect = protection_of(found.bits);
    // Address space the host holds without access counts as reserved.
    let space = image.is_none() && !found.file && found.bits == libc::PROT_NONE;
    Ok(MEMORY_BASIC_INFORMATION {
        AllocationBase: image.as_ref().map_or(found.range.start.max(before), |i| i.start),
        AllocationProtect: if image.is_some() { PAGE_EXECUTE_WRITECOPY } else { protect },
        RegionSize: end - page,
        State: if space { MEM_RESERVE } else { MEM_COMMIT },
        Protect: if space { 0 } else { protect },
        Type: match (image.is_some(), found.file) {
            (true, _) => MEM_IMAGE,
            (false, true) => MEM_MAPPED,
            (false, false) => MEM_PRIVATE,
        },
        ..free
    })
}

/// # Safety
/// `out` is null or holds `len` writable bytes.
pub unsafe extern "win64" fn VirtualQuery(
    at: *const c_void,
    out: *mut MEMORY_BASIC_INFORMATION,
    len: usize,
) -> usize {
    guard(0, || {
        require(!out.is_null(), ERROR_NOACCESS)?;
        require(len >= size_of::<MEMORY_BASIC_INFORMATION>(), ERROR_BAD_LENGTH)?;
        let info = query(at as usize)?;
        // SAFETY: not null and long enough; the caller's promise.
        unsafe { put(out, info) };
        Ok(size_of::<MEMORY_BASIC_INFORMATION>())
    })
}

/// Only this process.
///
/// # Safety
/// As [`VirtualQuery`].
pub unsafe extern "win64" fn VirtualQueryEx(
    process: HANDLE,
    at: *const c_void,
    out: *mut MEMORY_BASIC_INFORMATION,
    len: usize,
) -> usize {
    if process != CURRENT_PROCESS_HANDLE {
        return crate::fail(ERROR_INVALID_HANDLE, 0);
    }
    // SAFETY: the caller's promise.
    unsafe { VirtualQuery(at, out, len) }
}

/// The contents go, the pages stay committed (here they read as zero). Returns the error itself.
///
/// # Safety
/// Nothing needs the contents.
pub unsafe extern "win64" fn DiscardVirtualMemory(at: *mut c_void, size: usize) -> u32 {
    let start = at as usize;
    let Some(range) = pages(start, size).filter(|r| *r == (start..start + size)) else {
        return ERROR_INVALID_PARAMETER;
    };
    let mut table = locked(&TABLE);
    if !held(&mut table, start).is_some_and(|(_, r)| range.end <= r.end && r.is_committed(&range)) {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: committed private pages of ours whose contents the caller gives up.
    match unsafe { libc::madvise(at, size, libc::MADV_DONTNEED) } {
        0 => ERROR_SUCCESS,
        _ => ERROR_NOT_ENOUGH_MEMORY,
    }
}

/// Only this process. An address that cannot be read is an error, not a fault.
///
/// # Safety
/// `out` holds `len` writable bytes; `read` is null or writable.
pub unsafe extern "win64" fn ReadProcessMemory(
    process: HANDLE,
    at: *const c_void,
    out: *mut c_void,
    len: usize,
    read: *mut usize,
) -> BOOL {
    guard(FALSE, || {
        require(process == CURRENT_PROCESS_HANDLE, ERROR_INVALID_HANDLE)?;
        let to = libc::iovec { iov_base: out, iov_len: len };
        let from = libc::iovec { iov_base: at.cast_mut(), iov_len: len };
        // SAFETY: the kernel checks both ranges; `out` is the caller's to write.
        let got = unsafe { libc::process_vm_readv(libc::getpid(), &to, 1, &from, 1, 0) };
        let got = usize::try_from(got).unwrap_or(0);
        // SAFETY: the caller's promise.
        unsafe { put(read, got) };
        require(got == len, ERROR_PARTIAL_COPY)?;
        Ok(TRUE)
    })
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        VirtualAlloc, VirtualFree, VirtualProtect, VirtualQuery, VirtualQueryEx, DiscardVirtualMemory,
        ReadProcessMemory,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    use yeet_loader::thread::last_error;

    fn alloc(at: usize, size: usize, kind: u32, protect: u32) -> usize {
        // SAFETY: the tests touch only what they allocated.
        unsafe { VirtualAlloc(at as *mut c_void, size, kind, protect) as usize }
    }

    fn give(at: usize, size: usize, kind: u32) -> BOOL {
        // SAFETY: as above.
        unsafe { VirtualFree(at as *mut c_void, size, kind) }
    }

    fn ask(at: usize) -> MEMORY_BASIC_INFORMATION {
        let mut info = std::mem::MaybeUninit::uninit();
        // SAFETY: a buffer of the length given, read when filled.
        unsafe {
            assert_eq!(VirtualQuery(at as *const c_void, info.as_mut_ptr(), 48), 48);
            info.assume_init()
        }
    }

    fn resident() -> usize {
        let text = std::fs::read_to_string("/proc/self/statm").unwrap();
        text.split(' ').nth(1).unwrap().parse::<usize>().unwrap() * PAGE
    }

    #[test]
    fn a_large_reservation_is_no_memory_and_a_commit_is_part_of_it() {
        const SIZE: usize = 512 << 30;
        let before = resident();
        let base = alloc(0, SIZE, MEM_RESERVE, PAGE_READWRITE);
        assert!(base != 0 && base.is_multiple_of(GRANULARITY));
        let info = ask(base + 5);
        assert_eq!((info.BaseAddress, info.RegionSize, info.State, info.Protect), (base, SIZE, MEM_RESERVE, 0));

        // Past the reservation nothing is committed; inside, whole pages are.
        assert_eq!(alloc(base + SIZE - PAGE, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE), 0);
        assert_eq!(last_error(), ERROR_INVALID_ADDRESS);
        let at = base + (300 << 30);
        assert_eq!(alloc(at + 1, PAGE, MEM_COMMIT, PAGE_READWRITE), at);
        // SAFETY: committed just now.
        unsafe { (at as *mut u8).write_bytes(7, 2 * PAGE) };
        let info = ask(at);
        assert_eq!((info.AllocationBase, info.RegionSize, info.State), (base, 2 * PAGE, MEM_COMMIT));
        assert_eq!(info.Protect, PAGE_READWRITE);
        assert_eq!(ask(at - 1).State, MEM_RESERVE);
        assert!(resident() < before + (256 << 20), "the reservation took memory");

        // A commit of committed pages keeps what they hold; a decommit doesn't.
        assert_eq!(alloc(at, PAGE, MEM_COMMIT, PAGE_READWRITE), at);
        // SAFETY: committed.
        assert_eq!(unsafe { *(at as *const u8) }, 7);
        assert_eq!(give(at, PAGE, MEM_DECOMMIT), TRUE);
        assert_eq!((ask(at).State, ask(at + PAGE).State), (MEM_RESERVE, MEM_COMMIT));
        assert_eq!(alloc(at, PAGE, MEM_COMMIT, PAGE_READWRITE), at);
        // SAFETY: committed again.
        assert_eq!(unsafe { *(at as *const u8) }, 0);

        assert_eq!((give(base, SIZE, MEM_RELEASE), last_error()), (FALSE, ERROR_INVALID_PARAMETER));
        assert_eq!((give(at, 0, MEM_RELEASE), last_error()), (FALSE, ERROR_INVALID_ADDRESS));
        assert_eq!(give(base, 0, MEM_RELEASE), TRUE);
        assert_eq!((give(base, 0, MEM_RELEASE), last_error()), (FALSE, ERROR_INVALID_ADDRESS));
    }

    #[test]
    fn blocks_go_to_the_lowest_room() {
        let taken = [LOW.start..LOW.start + 0x1000, LOW.start + 0x3_0000..LOW.start + 0x4_0000];
        let gap = |len| first_gap(taken.iter().cloned(), len);
        assert_eq!(gap(0x2_0000), Some(LOW.start + 0x1_0000));
        assert_eq!(gap(0x2_1000), Some(LOW.start + 0x4_0000));
        assert_eq!(gap(LOW.end - LOW.start), None);
        assert_eq!(first_gap(std::iter::empty(), LOW.end - LOW.start), Some(LOW.start));

        // Another's mapping in the way is stepped over.
        const THEIRS: usize = LOW.end - (1 << 30);
        assert_eq!(reserve_at(THEIRS, 1 << 30), Ok(THEIRS));
        let near = alloc(0, 16 << 30, MEM_RESERVE, PAGE_NOACCESS);
        assert!(LOW.contains(&near) && near + (16 << 30) <= THEIRS, "{near:#x}");
        let far = alloc(0, LOW.end - LOW.start - (16 << 30), MEM_RESERVE, PAGE_NOACCESS);
        assert!(far >= LOW.end, "no room below: {far:#x}");
        for at in [near, far] {
            assert_eq!(give(at, 0, MEM_RELEASE), TRUE);
        }
        unmap(THEIRS..LOW.end);
    }

    #[test]
    fn a_named_address_is_taken_or_refused() {
        // Far below where the kernel puts mappings of its own choice, so no other test is there.
        const AT: usize = 0x200_0000_0000;
        assert_eq!(ask(AT).State, MEM_FREE);
        assert_eq!(alloc(AT + 0x1234, 0x1_0000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE), AT, "rounded down to 64 KiB");
        assert_eq!(ask(AT).RegionSize, 0x1_2000);
        for taken in [AT, AT - GRANULARITY] {
            let got = alloc(taken, 2 * GRANULARITY, MEM_RESERVE, PAGE_NOACCESS);
            assert_eq!((got, last_error()), (0, ERROR_INVALID_ADDRESS));
        }
        assert_eq!(give(AT, 0, MEM_RELEASE), TRUE);

        // What isn't ours is refused as well, and stays.
        let word = Box::new(5u64);
        let theirs = &raw const *word as usize;
        assert_eq!((alloc(theirs, 8, MEM_RESERVE, PAGE_NOACCESS), last_error()), (0, ERROR_INVALID_ADDRESS));
        assert_eq!((give(theirs, 8, MEM_DECOMMIT), last_error()), (FALSE, ERROR_INVALID_ADDRESS));
        assert_eq!((*word, ask(theirs).State), (5, MEM_COMMIT));
        for outside in [PAGE, END] {
            let got = alloc(outside, 8, MEM_RESERVE, PAGE_NOACCESS);
            assert_eq!((got, last_error()), (0, ERROR_INVALID_ADDRESS), "{outside:#x}");
        }
    }

    #[test]
    fn a_walk_finds_free_space_below_4_gib_as_the_port_does() {
        let (mut at, mut free) = (LOWEST, None);
        while at < 1 << 32 {
            let info = ask(at);
            assert!(info.RegionSize != 0 && info.BaseAddress == at);
            let start = at.next_multiple_of(GRANULARITY);
            if info.State == MEM_FREE && start + GRANULARITY <= at + info.RegionSize {
                free = Some(start);
                break;
            }
            at += info.RegionSize;
        }
        let at = free.expect("free space below 4 GiB");
        assert_eq!(alloc(at, GRANULARITY, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE), at);
        assert_eq!(give(at, 0, MEM_RELEASE), TRUE);
    }

    #[test]
    fn protection_changes_split_and_join_runs() {
        let base = alloc(0, 8 * PAGE, MEM_COMMIT, PAGE_READWRITE);
        let set = |at: usize, len: usize, to: u32| {
            let mut old = 0;
            // SAFETY: our pages.
            (unsafe { VirtualProtect(at as *mut c_void, len, to, &mut old) }, old)
        };
        assert_eq!(set(base + 2 * PAGE, 2 * PAGE, PAGE_READONLY), (TRUE, PAGE_READWRITE));
        assert_eq!(ask(base).RegionSize, 2 * PAGE);
        assert_eq!((ask(base + 2 * PAGE).RegionSize, ask(base + 2 * PAGE).Protect), (2 * PAGE, PAGE_READONLY));
        assert_eq!(ask(base + 4 * PAGE).RegionSize, 4 * PAGE);
        assert_eq!(set(base + 2 * PAGE, 2 * PAGE, PAGE_READWRITE), (TRUE, PAGE_READONLY));
        assert_eq!(ask(base).RegionSize, 8 * PAGE);
        assert_eq!(set(base, PAGE, 0x104).0, FALSE, "a guard page");
        assert_eq!(give(base + PAGE, PAGE, MEM_DECOMMIT), TRUE);
        assert_eq!((set(base, 2 * PAGE, PAGE_READONLY).0, last_error()), (FALSE, ERROR_INVALID_ADDRESS));

        // SAFETY: committed; its contents are not needed.
        unsafe {
            (base as *mut u8).write(9);
            assert_eq!(DiscardVirtualMemory(base as *mut c_void, PAGE), ERROR_SUCCESS);
            assert_eq!(DiscardVirtualMemory(base as *mut c_void, 2 * PAGE), ERROR_INVALID_PARAMETER);
            (base as *mut u8).write(9);
        }

        let mut out = [0u8; 2 * PAGE];
        let mut read = |len: usize| {
            let mut got = 0;
            // SAFETY: a buffer of at least `len` bytes; the source is checked.
            let ok = unsafe {
                ReadProcessMemory(CURRENT_PROCESS_HANDLE, base as *const c_void, out.as_mut_ptr().cast(), len, &mut got)
            };
            (ok, got)
        };
        assert_eq!(read(16), (TRUE, 16));
        assert_eq!((read(2 * PAGE), last_error()), ((FALSE, PAGE), ERROR_PARTIAL_COPY));
        assert_eq!(out[0], 9);
        assert_eq!(give(base, 0, MEM_RELEASE), TRUE);
    }

    #[test]
    fn runs_agree_with_a_page_by_page_model() {
        const PAGES: usize = 24;
        let mut reservation = Reservation { end: PAGES * PAGE, protect: 0, committed: BTreeMap::new() };
        let mut model = [0u32; PAGES];
        let mut seed = 1u64;
        let mut next = |below: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % below
        };
        for _ in 0..20_000 {
            let start = next(PAGES);
            let end = start + 1 + next(PAGES - start);
            let protect = [0, PAGE_READONLY, PAGE_READWRITE][next(3)];
            let range = start * PAGE..end * PAGE;
            if protect == 0 { reservation.clear(&range) } else { reservation.set(&range, protect) }
            model[start..end].fill(protect);
            for (page, want) in model.iter().enumerate() {
                assert_eq!(reservation.run(page * PAGE).map_or(0, |(_, p)| p), *want);
            }
            let runs = model.chunk_by(|a, b| a == b).filter(|run| run[0] != 0).count();
            assert_eq!(reservation.committed.len(), runs);
        }
    }
}
