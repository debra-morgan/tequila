//! Memory for the images: reserve at an address, commit, protect, release. The port's, with the
//! names of PengVIn's crates/pengvin-linux/src/mem.rs, whose table also serves the title's own
//! memory, GPU sharing and write watches; the images need none of that.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::io;
use std::sync::Mutex;

pub(crate) const PAGE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Read,
    ReadWrite,
    ReadExecute,
    ReadWriteExecute,
}

impl Access {
    fn bits(self) -> libc::c_int {
        match self {
            Access::Read => libc::PROT_READ,
            Access::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
            Access::ReadExecute => libc::PROT_READ | libc::PROT_EXEC,
            Access::ReadWriteExecute => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        }
    }
}

/// Reservations by their base, with their length.
static RESERVED: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

fn map_none(at: usize, len: usize, flags: libc::c_int) -> io::Result<usize> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | flags;
    // SAFETY: an anonymous mapping that replaces nothing: callers pass no flag or
    // MAP_FIXED_NOREPLACE.
    let got = unsafe { libc::mmap(at as *mut c_void, len, libc::PROT_NONE, flags, -1, 0) };
    if got == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(got as usize)
}

/// Holds `len` bytes at `at` if nothing is there, else anywhere at a multiple of `align`.
/// Inaccessible until [`commit`].
pub(crate) fn reserve(at: usize, len: usize, align: usize) -> io::Result<usize> {
    let len = len.next_multiple_of(PAGE);
    if at != 0 && at.is_multiple_of(align) {
        match map_none(at, len, libc::MAP_FIXED_NOREPLACE) {
            Ok(got) if got == at => {
                RESERVED.lock().unwrap_or_else(|e| e.into_inner()).insert(at, len);
                return Ok(at);
            }
            // A kernel without the flag takes the address as a hint.
            // SAFETY: the mapping just made, which nobody has.
            Ok(got) => unsafe {
                libc::munmap(got as *mut c_void, len);
            },
            Err(_) => {}
        }
    }
    let raw = map_none(0, len + align, 0)?;
    let base = raw.next_multiple_of(align);
    for (start, end) in [(raw, base), (base + len, raw + len + align)] {
        if start < end {
            // SAFETY: the unused ends of the mapping just made, which nobody has.
            unsafe { libc::munmap(start as *mut c_void, end - start) };
        }
    }
    RESERVED.lock().unwrap_or_else(|e| e.into_inner()).insert(base, len);
    Ok(base)
}

/// Gives the pages of `[at, at + len)`, inside one reservation, `access`.
///
/// # Safety
/// No Rust reference covers those pages in a way `access` breaks.
pub(crate) unsafe fn protect(at: usize, len: usize, access: Access) -> io::Result<()> {
    let start = at - at % PAGE;
    let end = at
        .checked_add(len)
        .and_then(|end| end.checked_next_multiple_of(PAGE))
        .ok_or(io::ErrorKind::InvalidInput)?;
    let reserved = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    let inside = reserved.range(..=start).next_back().is_some_and(|(base, len)| end <= base + len);
    if !inside {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: pages of a reservation of ours, still held as the table is locked; the rest is the
    // caller's contract.
    if unsafe { libc::mprotect(start as *mut c_void, end - start, access.bits()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Gives the reservation at `base` back.
///
/// # Safety
/// Nothing uses its pages any more.
pub(crate) unsafe fn release(base: usize) {
    if let Some(len) = RESERVED.lock().unwrap_or_else(|e| e.into_inner()).remove(&base) {
        // SAFETY: a reservation of ours, just taken off the table; the caller's contract.
        unsafe { libc::munmap(base as *mut c_void, len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALIGN: usize = 64 << 10;

    #[test]
    fn a_taken_address_gives_another_aligned_one() {
        let first = reserve(0, 3 * PAGE, ALIGN).unwrap();
        let second = reserve(first, 3 * PAGE, ALIGN).unwrap();
        assert_ne!(first, second);
        assert!(first.is_multiple_of(ALIGN) && second.is_multiple_of(ALIGN));
        // SAFETY: both are ours; nothing refers to them.
        unsafe {
            protect(second, PAGE, Access::ReadWrite).unwrap();
            (second as *mut u8).write(7);
            assert!(protect(second, 4 * PAGE, Access::Read).is_err(), "past the reservation");
            release(first);
            release(second);
            assert!(protect(second, PAGE, Access::Read).is_err(), "given back");
        }
    }
}
