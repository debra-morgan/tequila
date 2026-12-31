//! The files, completion port and threads of Windows, and the port's C. The tests have a stand-in.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use crate::{HRESULT, files};
use crate::sys::last_error;

type HANDLE = *mut c_void;

const INVALID_HANDLE_VALUE: HANDLE = -1_isize as HANDLE;
const ERROR_IO_PENDING: u32 = 997;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const OPEN_EXISTING: u32 = 3;
const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct Overlapped {
    status: usize,
    transferred: usize,
    offset: u32,
    offset_high: u32,
    event: usize,
}

impl Overlapped {
    fn at(offset: u64, event: usize) -> Overlapped {
        Overlapped { offset: offset as u32, offset_high: (offset >> 32) as u32, event, ..Default::default() }
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
    fn GetFileSizeEx(file: HANDLE, size: *mut i64) -> i32;
    fn GetFinalPathNameByHandleW(file: HANDLE, path: *mut u16, len: u32, flags: u32) -> u32;
    fn DeviceIoControl(
        device: HANDLE,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn ReadFile(file: HANDLE, out: *mut u8, len: u32, read: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn GetOverlappedResult(file: HANDLE, overlapped: *mut Overlapped, read: *mut u32, wait: i32) -> i32;
    fn CreateIoCompletionPort(file: HANDLE, port: HANDLE, key: usize, concurrency: u32) -> HANDLE;
    fn PostQueuedCompletionStatus(port: HANDLE, bytes: u32, key: usize, overlapped: *mut Overlapped) -> i32;
    fn GetQueuedCompletionStatus(
        port: HANDLE,
        bytes: *mut u32,
        key: *mut usize,
        overlapped: *mut *mut Overlapped,
        milliseconds: u32,
    ) -> i32;
    fn CreateEventW(security: *const c_void, manual: i32, set: i32, name: *const u16) -> HANDLE;
    fn CloseHandle(handle: HANDLE) -> i32;
    fn GetCurrentThread() -> HANDLE;
    fn SetThreadPriority(thread: HANDLE, priority: i32) -> i32;
}

/// The start of src/threads/threads_pc.h `threads_pc_topology`.
#[repr(C)]
struct Topology {
    group: u16,
    process_mask: u64,
}

/// src/cpu/place_pc.h `PC_ROLE_STREAM`.
const PC_ROLE_STREAM: i32 = 5;

unsafe extern "C" {
    fn threads_pc_topo() -> *const Topology;
    fn pc_place_role_mask(role: i32) -> u64;
    fn pc_place_thread(thread: HANDLE, role: i32) -> bool;
    fn files_pc_bcpack_decode(bc: u8, src: *const u8, src_size: usize, dst: *mut u8, dst_size: usize) -> i32;
}

pub fn bcpack(bc: u8, source: &[u8], out: &mut [u8]) -> Result<(), HRESULT> {
    // SAFETY: both slices live through the call.
    match unsafe { files_pc_bcpack_decode(bc, source.as_ptr(), source.len(), out.as_mut_ptr(), out.len()) } {
        hr if hr < 0 => Err(hr),
        _ => Ok(()),
    }
}

/// A handle of ours, closed when dropped.
struct Owned(HANDLE);
// SAFETY: a handle is for every thread.
unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Owned {
    fn new(handle: HANDLE) -> Result<Owned, u32> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE { Err(last_error()) } else { Ok(Owned(handle)) }
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: ours, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// Opened for overlapped reads: each gives its position, so any number run on one handle.
pub struct File {
    handle: Owned,
    pub size: u64,
    /// Reads the device under it takes at once; 0: not told.
    pub limit: u32,
}

impl File {
    /// Through the port's path translation: the title passes a `g:\` path. The error is Windows'.
    ///
    /// # Safety
    /// `path` is NUL-terminated.
    pub unsafe fn open(path: *const u16) -> Result<File, u32> {
        const GENERIC_READ: u32 = 0x8000_0000;
        const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
        let mut host = files::NO_PATH;
        // SAFETY: the caller's path; the host's is NUL-terminated.
        unsafe {
            let path = files::host_path(path, &mut host)?;
            let handle = Owned::new(CreateFileW(
                path,
                GENERIC_READ,
                FILE_SHARE_READ,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            ))?;
            let mut size = 0;
            if GetFileSizeEx(handle.0, &mut size) == 0 {
                return Err(last_error());
            }
            let limit = device_limit(&handle).unwrap_or(0);
            Ok(File { handle, size: size as u64, limit })
        }
    }

    pub fn handle(&self) -> HANDLE {
        self.handle.0
    }

    /// Reads on this thread, past the port. Short only at the end of the file.
    pub fn read_now(&self, out: &mut [u8], offset: u64) -> Result<usize, u32> {
        // SAFETY: an unnamed event with default security.
        let event = Owned::new(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        let mut got = 0;
        while got < out.len() {
            // The event's low bit keeps the read off the completion port.
            let mut overlapped = Overlapped::at(offset + got as u64, event.0 as usize | 1);
            let rest = &mut out[got..];
            let len = u32::try_from(rest.len()).unwrap_or(u32::MAX);
            let mut read = 0;
            // SAFETY: `rest` and `overlapped` outlive the read, which this waits for.
            unsafe {
                if ReadFile(self.handle.0, rest.as_mut_ptr(), len, null_mut(), &mut overlapped) == 0 {
                    let code = last_error();
                    if code != ERROR_IO_PENDING {
                        return Err(code);
                    }
                }
                if GetOverlappedResult(self.handle.0, &mut overlapped, &mut read, 1) == 0 {
                    return Err(last_error());
                }
            }
            if read == 0 {
                break;
            }
            got += read as usize;
        }
        Ok(got)
    }
}

/// How many reads the device under `file` takes at once: the smaller of its volume's disk and
/// adapter counts. None when the host does not say (Wine, a volume over several disks): then only
/// the staging size limits the reads in flight.
fn device_limit(file: &Owned) -> Option<u32> {
    const VOLUME_NAME_GUID: u32 = 1;
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002d_1400;
    const STORAGE_DEVICE_IO_CAPABILITY_PROPERTY: u32 = 48;
    /// STORAGE_PROPERTY_QUERY, a standard query.
    #[repr(C)]
    struct Query {
        property: u32,
        kind: u32,
        more: [u8; 4],
    }
    /// STORAGE_DEVICE_IO_CAPABILITY_DESCRIPTOR.
    #[repr(C)]
    #[derive(Default)]
    struct Capability {
        version: u32,
        size: u32,
        disk: u32,
        adapter: u32,
    }
    // SAFETY: every buffer is ours and as long as it is said to be.
    unsafe {
        let len = GetFinalPathNameByHandleW(file.0, null_mut(), 0, VOLUME_NAME_GUID);
        let mut path = vec![0u16; len as usize + 1];
        let len = GetFinalPathNameByHandleW(file.0, path.as_mut_ptr(), path.len() as u32, VOLUME_NAME_GUID);
        if len == 0 || len as usize >= path.len() {
            return None;
        }
        // \\?\Volume{guid}\dir\file: the volume is what comes before the fourth backslash.
        let fourth = path.iter().enumerate().filter(|(_, c)| **c == u16::from(b'\\')).nth(3)?.0;
        path[fourth] = 0;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let volume = CreateFileW(path.as_ptr(), 0, share, null(), OPEN_EXISTING, 0, null_mut());
        let volume = Owned::new(volume).ok()?;
        let query = Query { property: STORAGE_DEVICE_IO_CAPABILITY_PROPERTY, kind: 0, more: [0; 4] };
        let (mut capability, mut returned) = (Capability::default(), 0);
        let told = DeviceIoControl(
            volume.0,
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of::<Query>() as u32,
            (&raw mut capability).cast(),
            size_of::<Capability>() as u32,
            &mut returned,
            null_mut(),
        );
        if told == 0 || (returned as usize) < size_of::<Capability>() {
            return None;
        }
        [capability.disk, capability.adapter].into_iter().filter(|&n| n != 0).min()
    }
}

/// A read's OVERLAPPED.
#[repr(transparent)]
pub struct Op(Overlapped);

impl Op {
    pub fn new() -> Op {
        Op(Overlapped::default())
    }
}

/// Puts one read in flight. Ok: the port will give `op` back, also when the read is done at once.
///
/// # Safety
/// `op` and the `len` bytes at `out` stay valid until then; `file` is open and on the port.
pub unsafe fn read(file: HANDLE, op: *mut Op, out: *mut u8, len: u32, offset: u64) -> Result<(), u32> {
    let overlapped = op.cast::<Overlapped>();
    // SAFETY: the caller's.
    unsafe {
        overlapped.write(Overlapped::at(offset, 0));
        if ReadFile(file, out, len, null_mut(), overlapped) != 0 {
            return Ok(());
        }
    }
    match last_error() {
        ERROR_IO_PENDING => Ok(()),
        // Never Ok by mistake: nobody would complete the request.
        code => Err(code),
    }
}

pub enum Packet {
    Wake,
    Read(*mut Op, Result<u32, u32>),
    /// The port itself failed. It lives for the process, so this does not pass.
    Broken(u32),
}

pub struct Port(Owned);

impl Port {
    /// At most `workers` run at once; one that blocks (a hook, the lock) lets another go on.
    pub fn new(workers: u32) -> Result<Port, u32> {
        // SAFETY: a new port.
        Owned::new(unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, workers) }).map(Port)
    }

    pub fn attach(&self, file: &File) -> Result<(), u32> {
        // SAFETY: both are open.
        let port = unsafe { CreateIoCompletionPort(file.handle(), self.0.0, 0, 0) };
        if !port.is_null() {
            return Ok(());
        }
        Err(match last_error() {
            0 => ERROR_NOT_ENOUGH_MEMORY,
            code => code,
        })
    }

    pub fn wake(&self) {
        // SAFETY: our port; a wake-up has no OVERLAPPED.
        unsafe { PostQueuedCompletionStatus(self.0.0, 0, 0, null_mut()) };
    }

    pub fn wait(&self) -> Packet {
        const INFINITE: u32 = u32::MAX;
        let (mut bytes, mut key, mut overlapped) = (0, 0, null_mut());
        // SAFETY: our port and locals.
        let ok = unsafe { GetQueuedCompletionStatus(self.0.0, &mut bytes, &mut key, &mut overlapped, INFINITE) };
        match (ok != 0, overlapped.is_null()) {
            (true, true) => Packet::Wake,
            (true, false) => Packet::Read(overlapped.cast(), Ok(bytes)),
            (false, false) => Packet::Read(overlapped.cast(), Err(last_error())),
            (false, true) => Packet::Broken(last_error()),
        }
    }
}

/// The processors the workers run on: the placement manager's set for streaming, which leaves the
/// frame's to the frame (notes/thread-placement.md "For files").
pub fn processors() -> u64 {
    // SAFETY: the port's functions; the topology lives for the process.
    unsafe {
        let process = (*threads_pc_topo()).process_mask;
        match pc_place_role_mask(PC_ROLE_STREAM) & process {
            0 => process,
            set => set,
        }
    }
}

pub fn spawn_worker(run: fn()) -> bool {
    const STACK: usize = 256 << 10;
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
    let body = move || {
        // SAFETY: this thread. Where it shares processors with the frame it takes what that leaves.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            pc_place_thread(GetCurrentThread(), PC_ROLE_STREAM);
        }
        run();
    };
    std::thread::Builder::new().name("files: DirectStorage worker".into()).stack_size(STACK).spawn(body).is_ok()
}
