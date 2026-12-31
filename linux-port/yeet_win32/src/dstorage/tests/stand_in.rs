//! `host` without Windows: plain files whose reads go wrong, or wait, as a test plans.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

use crate::HRESULT;
use crate::sys::{locked, wide_to_string};

/// What happens to a file's next read, once each.
#[derive(Clone, Copy)]
pub enum Fault {
    /// It is not taken.
    Refused(u32),
    /// It ends with an error.
    Failed(u32),
    /// It gives at most so many bytes.
    Short(u32),
    /// Its first byte is wrong.
    Garbled,
}

#[derive(Default)]
pub struct Plan {
    pub faults: Mutex<VecDeque<Fault>>,
    /// While Some, finished reads wait here.
    pub held: Mutex<Option<Vec<Packet>>>,
    pub limit: u32,
}

/// By path, for the files a test opens next.
static PLANS: Mutex<Option<HashMap<PathBuf, Arc<Plan>>>> = Mutex::new(None);

pub fn plan(path: PathBuf, plan: Arc<Plan>) {
    locked(&PLANS).get_or_insert_default().insert(path, plan);
}

pub struct File {
    file: Arc<fs::File>,
    plan: Arc<Plan>,
    pub size: u64,
    pub limit: u32,
}

impl File {
    pub unsafe fn open(path: *const u16) -> Result<File, u32> {
        const ERROR_FILE_NOT_FOUND: u32 = 2;
        // SAFETY: the caller's NUL-terminated path.
        let path = PathBuf::from(unsafe { wide_to_string(path) }.unwrap_or_default());
        let plan = locked(&PLANS).get_or_insert_default().get(&path).cloned().unwrap_or_default();
        let file = fs::File::open(path).map_err(|_| ERROR_FILE_NOT_FOUND)?;
        let size = file.metadata().map_err(|_| ERROR_FILE_NOT_FOUND)?.len();
        let limit = plan.limit;
        Ok(File { file: Arc::new(file), plan, size, limit })
    }

    pub fn handle(&self) -> (Arc<fs::File>, Arc<Plan>) {
        (self.file.clone(), self.plan.clone())
    }

    pub fn read_now(&self, out: &mut [u8], offset: u64) -> Result<usize, u32> {
        read_at(&self.file, out, offset).map_err(|_| 5)
    }
}

pub struct Op;

impl Op {
    pub fn new() -> Op {
        Op
    }
}

pub unsafe fn read(
    (file, plan): (Arc<fs::File>, Arc<Plan>),
    op: *mut Op,
    out: *mut u8,
    len: u32,
    offset: u64,
) -> Result<(), u32> {
    let fault = locked(&plan.faults).pop_front();
    let len = match fault {
        Some(Fault::Refused(code)) => return Err(code),
        Some(Fault::Short(most)) => len.min(most),
        _ => len,
    };
    // SAFETY: the caller's.
    let out = unsafe { std::slice::from_raw_parts_mut(out, len as usize) };
    let mut result = read_at(&file, out, offset).map(|n| n as u32).map_err(|_| 5);
    match fault {
        Some(Fault::Failed(code)) => result = Err(code),
        Some(Fault::Garbled) => out[0] ^= 0xff,
        _ => {}
    }
    let packet = Packet::Read(op, result);
    match &mut *locked(&plan.held) {
        Some(held) => held.push(packet),
        None => post(packet),
    }
    Ok(())
}

pub enum Packet {
    Wake,
    Read(*mut Op, Result<u32, u32>),
    #[allow(dead_code, reason = "only Windows' port breaks")]
    Broken(u32),
}
// SAFETY: a read's memory is the request's, for any thread.
unsafe impl Send for Packet {}

static PACKETS: Mutex<VecDeque<Packet>> = Mutex::new(VecDeque::new());
static POSTED: Condvar = Condvar::new();

pub fn post(packet: Packet) {
    locked(&PACKETS).push_back(packet);
    POSTED.notify_one();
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
        post(Packet::Wake);
    }

    pub fn wait(&self) -> Packet {
        let mut packets = locked(&PACKETS);
        loop {
            if let Some(packet) = packets.pop_front() {
                return packet;
            }
            packets = POSTED.wait(packets).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub fn processors() -> u64 {
    0b1111
}

pub fn spawn_worker(run: fn()) -> bool {
    std::thread::Builder::new().stack_size(256 << 10).spawn(run).is_ok()
}

/// The port's decoder on its crate's synthetic tables. Format 15 panics.
/// The tests are built for Windows too (crt/against_wine.rs).
fn read_at(file: &fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::read_at(file, out, offset);
    #[cfg(windows)]
    return std::os::windows::fs::FileExt::seek_read(file, out, offset);
}

pub fn bcpack(bc: u8, source: &[u8], out: &mut [u8]) -> Result<(), HRESULT> {
    assert_ne!(bc, 15, "asked to");
    match bcpack_ffi::decode_with(super::tests::tables(), bc, source, out) {
        0 => Ok(()),
        hr => Err(hr),
    }
}
