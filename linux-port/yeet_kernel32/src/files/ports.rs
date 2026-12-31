//! Completion ports. A read whose bytes are in memory, and every write, is done before its call returns, and its
//! packet is on the port by then; one that fails there gives no packet, as on Windows. Other reads end on a
//! thread of [`readers`], and their packet says how. The number of threads a port lets run at once is not kept.

use std::collections::VecDeque;
use std::ptr::null_mut;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::{readers, INVALID_HANDLE_VALUE, OVERLAPPED, STATUS_END_OF_FILE, STATUS_SUCCESS, open_handle, register_handle, succeeded};
use crate::sync::{BOOL, HANDLE, lookup_external_handle};
use crate::winerror::*;
use crate::{fail, guard, locked, put};

struct Packet {
    bytes: u32,
    key: usize,
    /// The caller's `OVERLAPPED`, handed on by address.
    overlapped: usize,
    /// 0, or how a read that was pending failed.
    error: u32,
}

#[derive(Default)]
pub(super) struct Port {
    queue: Mutex<VecDeque<Packet>>,
    ready: Condvar,
}

impl Port {
    pub(super) fn post(&self, bytes: u32, key: usize, overlapped: *mut OVERLAPPED) {
        self.ended(bytes, key, overlapped, 0);
    }

    pub(super) fn ended(&self, bytes: u32, key: usize, overlapped: *mut OVERLAPPED, error: u32) {
        locked(&self.queue).push_back(Packet { bytes, key, overlapped: overlapped.addr(), error });
        self.ready.notify_one();
    }

    fn take(&self, milliseconds: u32) -> Option<Packet> {
        let queue = locked(&self.queue);
        let empty = |queue: &mut VecDeque<Packet>| queue.is_empty();
        let mut queue = if milliseconds == u32::MAX {
            self.ready.wait_while(queue, empty).unwrap_or_else(|e| e.into_inner())
        } else {
            let limit = Duration::from_millis(milliseconds.into());
            self.ready.wait_timeout_while(queue, limit, empty).unwrap_or_else(|e| e.into_inner()).0
        };
        queue.pop_front()
    }
}

fn port_of(handle: HANDLE) -> Result<Arc<Port>, u32> {
    lookup_external_handle(handle).ok_or(ERROR_INVALID_HANDLE)
}

/// Without a file, a new port; with one, the port its reads and writes report to from now on.
pub(super) extern "win64" fn CreateIoCompletionPort(
    file: HANDLE,
    existing: HANDLE,
    key: usize,
    _threads: u32,
) -> HANDLE {
    guard(null_mut(), || {
        if file == INVALID_HANDLE_VALUE {
            return if existing.is_null() {
                Ok(register_handle(Arc::new(Port::default()), null_mut()))
            } else {
                Err(ERROR_INVALID_PARAMETER)
            };
        }
        let open = open_handle(file)?;
        let (port, handle) = if existing.is_null() {
            let port = Arc::new(Port::default());
            (Arc::clone(&port), register_handle(port, null_mut()))
        } else {
            (port_of(existing)?, existing)
        };
        // A file stays with its first port.
        if !handle.is_null() && open.port.set((port, key)).is_err() {
            if existing.is_null() {
                crate::CloseHandle(handle);
            }
            return Err(ERROR_INVALID_PARAMETER);
        }
        Ok(handle)
    })
}

pub(super) extern "win64" fn PostQueuedCompletionStatus(
    port: HANDLE,
    bytes: u32,
    key: usize,
    overlapped: *mut OVERLAPPED,
) -> BOOL {
    succeeded(port_of(port).map(|port| port.post(bytes, key, overlapped)))
}

/// # Safety
/// `bytes`, `key` and `overlapped` are null or writable.
pub(super) unsafe extern "win64" fn GetQueuedCompletionStatus(
    port: HANDLE,
    bytes: *mut u32,
    key: *mut usize,
    overlapped: *mut *mut OVERLAPPED,
    milliseconds: u32,
) -> BOOL {
    if bytes.is_null() || key.is_null() || overlapped.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let packet = port_of(port).and_then(|port| port.take(milliseconds).ok_or(ERROR_WAIT_TIMEOUT));
    // SAFETY: writable, the caller's promise.
    unsafe {
        put(overlapped, packet.as_ref().map_or(null_mut(), |packet| packet.overlapped as *mut _));
        if let Ok(packet) = &packet {
            put(bytes, packet.bytes);
            put(key, packet.key);
        }
    }
    succeeded(packet.and_then(|packet| if packet.error == 0 { Ok(()) } else { Err(packet.error) }))
}

/// # Safety
/// `overlapped` is null or a started read's or write's, `bytes` null or writable.
pub(super) unsafe extern "win64" fn GetOverlappedResult(
    _file: HANDLE,
    overlapped: *const OVERLAPPED,
    bytes: *mut u32,
    wait: BOOL,
) -> BOOL {
    if overlapped.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's promise.
    let state = match unsafe { readers::result(overlapped, wait != 0) } {
        Ok(state) => state,
        Err(code) => return fail(code, 0),
    };
    // SAFETY: the read has ended; `bytes` is null or writable, the caller's promise.
    unsafe { put(bytes, (*overlapped).InternalHigh as u32) };
    match state {
        STATUS_SUCCESS => 1,
        STATUS_END_OF_FILE => fail(ERROR_HANDLE_EOF, 0),
        _ => fail(ERROR_GEN_FAILURE, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{ReadFile, register_stream};
    use std::fs::File;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};

    #[test]
    fn reads_report_to_the_files_port() {
        // SAFETY: a new file in memory, owned here alone.
        let mut file = unsafe { File::from_raw_fd(libc::memfd_create(c"yeet-port".as_ptr(), 0)) };
        file.write_all(b"0123456789").unwrap();
        let file = register_stream(file, "memory".into());
        let port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 2);
        assert_eq!(CreateIoCompletionPort(file, port, 7, 0), port);
        assert!(CreateIoCompletionPort(file, port, 7, 0).is_null());
        let port_at = port.addr();
        let wait = |milliseconds| {
            let (mut bytes, mut key, mut overlapped) = (0, 0, null_mut());
            let port = port_at as HANDLE;
            // SAFETY: locals.
            let ok = unsafe { GetQueuedCompletionStatus(port, &mut bytes, &mut key, &mut overlapped, milliseconds) };
            (ok, bytes, key, overlapped)
        };
        let mut out = [0u8; 8];
        let into = out.as_mut_ptr();
        // Until its packet is taken an OVERLAPPED is the read's.
        let mut ops = [OVERLAPPED::default(); 3];
        let ops = ops.as_mut_ptr();
        let read = |i: usize, at: u32, event: HANDLE| {
            // SAFETY: an entry no read has; `into` holds 8 bytes, looked at by nobody.
            unsafe {
                let op = ops.add(i);
                (*op).hEvent = event;
                (*op).Anonymous.Anonymous.Offset = at;
                (ReadFile(file, into.cast(), 8, null_mut(), op), yeet_loader::thread::last_error())
            }
        };
        // Done at once, or by a reader: a file system in memory does not say what is in memory.
        assert!(matches!(read(0, 4, null_mut()), (1, _) | (0, ERROR_IO_PENDING)));
        assert_eq!(wait(u32::MAX), (1, 6, 7, ops));
        // The event's low bit keeps a read off the port.
        assert_eq!(read(1, 4, 1 as HANDLE).0, 1);
        let mut count = 0;
        // SAFETY: a read that has ended, and a local.
        assert_eq!((unsafe { GetOverlappedResult(file, ops.add(1), &mut count, 1) }, count), (1, 6));
        // One that fails at once gives no packet; one that was pending says so there.
        match read(2, 10, null_mut()) {
            (0, ERROR_IO_PENDING) => {
                // SAFETY: an entry of `ops`.
                assert_eq!(wait(u32::MAX), (0, 0, 7, unsafe { ops.add(2) }));
                assert_eq!(yeet_loader::thread::last_error(), ERROR_HANDLE_EOF);
            }
            failed => assert_eq!(failed, (0, ERROR_HANDLE_EOF)),
        }
        assert_eq!((wait(0).0, yeet_loader::thread::last_error()), (0, ERROR_WAIT_TIMEOUT));
        std::thread::scope(|scope| {
            scope.spawn(move || PostQueuedCompletionStatus(port_at as HANDLE, 1, 2, null_mut()));
            assert_eq!(wait(u32::MAX), (1, 1, 2, null_mut()));
        });
        crate::CloseHandle(file);
        crate::CloseHandle(port);
    }

    /// A file on the disk whose bytes have left memory.
    #[test]
    fn a_read_from_the_disk_ends_on_the_port() {
        const PART: usize = 64 << 10;
        const PARTS: usize = 200;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target").join(format!("cold-{}", std::process::id()));
        let data: Vec<u8> = (0..PART * PARTS + 100).map(|i| (i as u32).wrapping_mul(0x9e37_79b1).to_be_bytes()[0]).collect();
        std::fs::write(&path, &data).unwrap();
        let host = File::open(&path).unwrap();
        host.sync_all().unwrap();
        // SAFETY: a call about an open file.
        unsafe { libc::posix_fadvise(host.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        std::fs::remove_file(&path).unwrap();
        let file = register_stream(host, path);
        let port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 2);
        assert_eq!(CreateIoCompletionPort(file, port, 7, 0), port);

        // One part more than there is whole, and one past the end.
        let mut out = vec![0u8; PART * (PARTS + 2)];
        let mut ops: Vec<OVERLAPPED> = (0..PARTS + 2)
            .map(|i| {
                let mut op = OVERLAPPED::default();
                op.Anonymous.Anonymous.Offset = (i * PART) as u32;
                op
            })
            .collect();
        let first = ops.as_mut_ptr();
        let (mut pending, mut refused) = (0, 0);
        for i in 0..PARTS + 2 {
            // SAFETY: each its own part of `out` and its own entry, which live until all packets are taken.
            let ok = unsafe {
                ReadFile(file, out.as_mut_ptr().add(i * PART).cast(), PART as u32, null_mut(), first.add(i))
            };
            match (ok, yeet_loader::thread::last_error()) {
                (0, ERROR_IO_PENDING) => pending += 1,
                (0, ERROR_HANDLE_EOF) => refused += 1,
                (ok, _) => assert_eq!(ok, 1),
            }
        }
        // The handle may go: the reads have the file.
        crate::CloseHandle(file);
        // SAFETY: entries as above.
        let last = unsafe { GetOverlappedResult(null_mut(), first.add(PARTS), null_mut(), 1) };
        assert_eq!(last, 1);
        let mut seen = vec![false; PARTS + 2];
        for _ in 0..PARTS + 2 - refused {
            let (mut bytes, mut key, mut overlapped) = (0, 0, null_mut());
            // SAFETY: locals.
            let ok = unsafe { GetQueuedCompletionStatus(port, &mut bytes, &mut key, &mut overlapped, 20_000) };
            assert!(!overlapped.is_null());
            let i = (overlapped.addr() - first.addr()) / size_of::<OVERLAPPED>();
            let want = [PART, 100, 0][i.saturating_sub(PARTS - 1)];
            assert_eq!((ok == 1, bytes as usize, key), (want != 0, want, 7), "part {i}");
            assert!(!std::mem::replace(&mut seen[i], true));
        }
        println!("{pending} reads were pending");
        assert!(out[..data.len()] == data && out[data.len()..].iter().all(|&b| b == 0));
        crate::CloseHandle(port);
    }
}
