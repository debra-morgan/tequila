//! Files without Windows. A read is done by the worker that takes it from the queue, so as many are
//! under way as there are workers.

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Condvar, Mutex};

use yeet_com::S_OK;
use yeet_kernel32::{ResolveMode, io_error_to_win32, resolve_path};

use crate::HRESULT;
use crate::sys::{locked, log, wide_to_string};

const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_PARAMETER: u32 = 87;

pub struct File {
    file: Arc<fs::File>,
    pub size: u64,
    /// The device's own limit on reads; 0: not told.
    pub limit: u32,
}

impl File {
    /// By the title's path, whose drives yeet_kernel32 knows. The error is Windows'.
    ///
    /// # Safety
    /// `path` is NUL-terminated.
    pub unsafe fn open(path: *const u16) -> Result<File, u32> {
        // SAFETY: the caller's.
        let path = unsafe { wide_to_string(path) }.ok_or(ERROR_INVALID_PARAMETER)?;
        let path = resolve_path(&path, ResolveMode::Existing)?;
        let told = |error: std::io::Error| io_error_to_win32(&error);
        let file = fs::File::open(path).map_err(told)?;
        let about = file.metadata().map_err(told)?;
        if about.is_dir() {
            return Err(ERROR_ACCESS_DENIED);
        }
        Ok(File { file: Arc::new(file), size: about.len(), limit: 0 })
    }

    pub fn handle(&self) -> Arc<fs::File> {
        self.file.clone()
    }

    /// Short only at the end of the file.
    pub fn read_now(&self, out: &mut [u8], offset: u64) -> Result<usize, u32> {
        let mut got = 0;
        while got < out.len() {
            match read_once(&self.file, &mut out[got..], offset + got as u64)? {
                0 => break,
                read => got += read,
            }
        }
        Ok(got)
    }
}

/// 0 only at the end of the file.
fn read_once(file: &fs::File, out: &mut [u8], offset: u64) -> Result<usize, u32> {
    loop {
        match file.read_at(out, offset) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            result => return result.map_err(|error| io_error_to_win32(&error)),
        }
    }
}

/// Stands for a read; the queue holds what it is.
pub struct Op;

impl Op {
    pub fn new() -> Op {
        Op
    }
}

struct Waiting {
    file: Arc<fs::File>,
    op: *mut Op,
    out: *mut u8,
    len: usize,
    offset: u64,
}
// SAFETY: the read's memory is the request's, for whichever worker takes it.
unsafe impl Send for Waiting {}

enum Job {
    Wake,
    Read(Waiting),
}

/// The process has one pool, and so one queue.
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static ADDED: Condvar = Condvar::new();

fn add(job: Job) {
    locked(&JOBS).push_back(job);
    ADDED.notify_one();
}

/// Queues one read: [`Port::wait`] does it and gives `op` back.
///
/// # Safety
/// `op` and the `len` bytes at `out` stay valid, and the bytes this read's alone, until then.
pub unsafe fn read(file: Arc<fs::File>, op: *mut Op, out: *mut u8, len: u32, offset: u64) -> Result<(), u32> {
    add(Job::Read(Waiting { file, op, out, len: len as usize, offset }));
    Ok(())
}

pub enum Packet {
    Wake,
    Read(*mut Op, Result<u32, u32>),
    #[expect(dead_code, reason = "only Windows' port breaks")]
    Broken(u32),
}

pub struct Port;

impl Port {
    pub fn new(_workers: u32) -> Result<Port, u32> {
        Ok(Port)
    }

    pub fn attach(&self, _: &File) -> Result<(), u32> {
        Ok(())
    }

    pub fn wake(&self) {
        add(Job::Wake);
    }

    pub fn wait(&self) -> Packet {
        let mut jobs = locked(&JOBS);
        let job = loop {
            match jobs.pop_front() {
                Some(job) => break job,
                None => jobs = ADDED.wait(jobs).unwrap_or_else(|e| e.into_inner()),
            }
        };
        drop(jobs);
        match job {
            Job::Wake => Packet::Wake,
            Job::Read(Waiting { file, op, out, len, offset }) => {
                // SAFETY: `read`'s contract.
                let out = unsafe { std::slice::from_raw_parts_mut(out, len) };
                Packet::Read(op, read_once(&file, out, offset).map(|read| read as u32))
            }
        }
    }
}

// sched.h and sys/resource.h as x86-64 Linux has them.
unsafe extern "C" {
    fn sched_getaffinity(pid: i32, size: usize, set: *mut [u64; 16]) -> i32;
    fn setpriority(which: i32, who: u32, nice: i32) -> i32;
}

/// The processors this process may run on, the first 64. The port's placement manager
/// (src/cpu/place_pc.h), which keeps the frame's processors free, has no Linux side yet.
pub fn processors() -> u64 {
    let mut set = [0; 16];
    // SAFETY: the set has the size given.
    if unsafe { sched_getaffinity(0, size_of_val(&set), &mut set) } < 0 || set[0] == 0 {
        return (1u64 << std::thread::available_parallelism().map_or(1, usize::from).min(63)) - 1;
    }
    set[0]
}

pub fn spawn_worker(run: fn()) -> bool {
    const STACK: usize = 256 << 10;
    const PRIO_PROCESS: i32 = 0;
    // Below the title's threads, as on Windows. On Linux 0 is the calling thread alone.
    const BELOW_NORMAL: i32 = 5;
    let body = move || {
        // SAFETY: this thread; one that may not is a normal one.
        unsafe { setpriority(PRIO_PROCESS, 0, BELOW_NORMAL) };
        run();
    };
    std::thread::Builder::new().name("files: storage".into()).stack_size(STACK).spawn(body).is_ok()
}

pub fn bcpack(bc: u8, source: &[u8], out: &mut [u8]) -> Result<(), HRESULT> {
    let Some(tables) = bcpack_ffi::tables() else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| log(bcpack_ffi::tables_status()));
        return Err(yeet_com::E_NOTIMPL);
    };
    match bcpack_ffi::decode_with(tables, bc, source, out) {
        S_OK => Ok(()),
        hr => Err(hr),
    }
}
