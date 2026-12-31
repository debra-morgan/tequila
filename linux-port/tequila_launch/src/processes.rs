//! A second process of the same program, and memory that both see. tequila has its pipelines compiled by one before play
//! (`tequila-pc/src/render/prepare.rs`): it starts its own exe again with other variables, hands it a sheet of memory and a handle of
//! itself by their numbers, and reads there how far it is.
//!
//! The other process is this launcher again. A handle's number holds the Linux descriptor, which the other one inherits under the same
//! number, so the handle means the same there. yeet's own handles are below 2^31; these are above 2^32, and all others go on to yeet.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use yeet_loader::thread::set_last_error;

type Bool = i32;
type Handle = usize;

const KIND: usize = 0xF_0000_0000;
/// Memory: the number of a memfd.
const MEMORY: usize = 0x5_0000_0000;
/// A process that is only waited for: the number of a pidfd.
const PROCESS: usize = 0x6_0000_0000;
/// One started here: the number of its pidfd, by which [`CHILDREN`] has it.
const CHILD: usize = 0x7_0000_0000;
/// The first thread of one started here. Nothing can be done with it but to close it.
const THREAD: usize = 0x8_0000_0000;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
const ERROR_INVALID_PARAMETER: u32 = 87;
const WAIT_TIMEOUT: u32 = 0x102;
const WAIT_FAILED: u32 = u32::MAX;
const STILL_ACTIVE: u32 = 259;
const ACCESS_VIOLATION: u32 = 0xC000_0005;

static CHILDREN: Mutex<BTreeMap<i32, Child>> = Mutex::new(BTreeMap::new());
/// Views of [`MEMORY`], by address, with their lengths.
static VIEWS: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refuse<T>(code: u32, failed: T) -> T {
    set_last_error(code);
    failed
}

/// Its kind and its descriptor, if it is one of these.
fn ours(handle: Handle) -> Option<(usize, i32)> {
    let kind = handle & KIND;
    (handle >> 36 == 0 && (MEMORY..=THREAD).contains(&kind)).then_some((kind, (handle & 0xFFFF_FFFF) as i32))
}

/// yeet's function of this name, looked up once.
macro_rules! yeets {
    ($name:ident: fn($($argument:ty),*) -> $result:ty) => {{
        static AT: OnceLock<usize> = OnceLock::new();
        let at = *AT.get_or_init(|| yeet_kernel32::export("kernel32.dll", stringify!($name)).expect(concat!("yeet has ", stringify!($name))));
        // SAFETY: the Windows function of this name, as yeet has it.
        unsafe { std::mem::transmute::<usize, extern "win64" fn($($argument),*) -> $result>(at) }
    }};
}

/// Memory without a file that another process may inherit; `None` if something else is asked for.
///
/// # Safety
/// `security` is null or a `SECURITY_ATTRIBUTES`.
pub(crate) unsafe fn inherited_memory(file: Handle, security: usize, bytes: u64, named: bool) -> Option<Handle> {
    /// Where `bInheritHandle` stands.
    const INHERIT: usize = 16;
    // SAFETY: the caller's promise.
    if file != usize::MAX || named || security == 0 || unsafe { ((security + INHERIT) as *const Bool).read_unaligned() } == 0 {
        return None;
    }
    // SAFETY: a name; the descriptor is this function's. (Without MFD_CLOEXEC: it is there to be inherited.)
    let fd = unsafe { libc::memfd_create(c"tequila-shared".as_ptr(), 0) };
    // SAFETY: as above.
    if fd < 0 || unsafe { libc::ftruncate(fd, bytes as i64) } != 0 {
        return Some(refuse(ERROR_NOT_ENOUGH_MEMORY, 0));
    }
    set_last_error(0);
    Some(MEMORY | fd as usize)
}

pub(crate) extern "win64" fn MapViewOfFile(mapping: Handle, access: u32, high: u32, low: u32, bytes: usize) -> *mut c_void {
    let Some((kind, fd)) = ours(mapping) else {
        return yeets!(MapViewOfFile: fn(Handle, u32, u32, u32, usize) -> *mut c_void)(mapping, access, high, low, bytes);
    };
    // SAFETY: zeroes are a `stat`, which the call fills.
    let mut is: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a local.
    if kind != MEMORY || unsafe { libc::fstat(fd, &mut is) } != 0 {
        return refuse(ERROR_INVALID_HANDLE, std::ptr::null_mut());
    }
    let len = if bytes == 0 { is.st_size as usize } else { bytes };
    if high != 0 || low != 0 || len as i64 > is.st_size {
        return refuse(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
    }
    // SAFETY: a new view, within what is there.
    let at = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
    if at == libc::MAP_FAILED {
        return refuse(ERROR_NOT_ENOUGH_MEMORY, std::ptr::null_mut());
    }
    held(&VIEWS).insert(at as usize, len);
    at
}

/// # Safety
/// Nobody uses the view any more.
pub(crate) unsafe extern "win64" fn UnmapViewOfFile(at: *const c_void) -> Bool {
    let Some(len) = held(&VIEWS).remove(&(at as usize)) else {
        return yeets!(UnmapViewOfFile: fn(*const c_void) -> Bool)(at);
    };
    // SAFETY: a view of ours, once; the caller's promise.
    unsafe { libc::munmap(at.cast_mut(), len) };
    1
}

fn pidfd(pid: u32) -> Option<i32> {
    // SAFETY: plain calls. The descriptor is inherited: whoever is started may wait for this process, too.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) as i32;
        (fd >= 0 && libc::fcntl(fd, libc::F_SETFD, 0) == 0).then_some(fd)
    }
}

/// Only to wait for it.
pub(crate) extern "win64" fn OpenProcess(access: u32, _inherit: Bool, id: u32) -> Handle {
    const SYNCHRONIZE: u32 = 0x10_0000;
    if access != SYNCHRONIZE {
        return refuse(ERROR_ACCESS_DENIED, 0);
    }
    pidfd(id).map_or_else(|| refuse(ERROR_INVALID_PARAMETER, 0), |fd| PROCESS | fd as usize)
}

pub(crate) extern "win64" fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32 {
    let Some((kind, fd)) = ours(handle) else {
        return yeets!(WaitForSingleObject: fn(Handle, u32) -> u32)(handle, milliseconds);
    };
    if kind != PROCESS && kind != CHILD {
        return refuse(ERROR_INVALID_HANDLE, WAIT_FAILED);
    }
    // (-1, which `INFINITE` becomes, is for ever.)
    let mut on = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    loop {
        // SAFETY: a local.
        match unsafe { libc::poll(&mut on, 1, i32::try_from(milliseconds).unwrap_or(-1)) } {
            0 => return WAIT_TIMEOUT,
            1.. => return 0,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return refuse(ERROR_INVALID_HANDLE, WAIT_FAILED),
        }
    }
}

pub(crate) extern "win64" fn CloseHandle(handle: Handle) -> Bool {
    let Some((kind, fd)) = ours(handle) else {
        return yeets!(CloseHandle: fn(Handle) -> Bool)(handle);
    };
    if kind == CHILD {
        // (One that has ended leaves the kernel's list with this.)
        let _ = held(&CHILDREN).remove(&fd).map(|mut child| child.try_wait());
    }
    // SAFETY: a descriptor of ours, once.
    if kind == THREAD || unsafe { libc::close(fd) } == 0 { 1 } else { refuse(ERROR_INVALID_HANDLE, 0) }
}

/// What Windows would say: a crash has the exception's number.
fn code_of(ended: std::process::ExitStatus) -> u32 {
    match ended.signal() {
        Some(libc::SIGKILL | libc::SIGTERM | libc::SIGINT | libc::SIGHUP) => 1,
        Some(_) => ACCESS_VIOLATION,
        None => ended.code().unwrap_or(1) as u32,
    }
}

/// The exit code of one started here; `None` for any other handle.
pub(crate) fn exit_code(handle: Handle) -> Option<u32> {
    let (CHILD, fd) = ours(handle)? else { return None };
    let ended = held(&CHILDREN).get_mut(&fd)?.try_wait();
    Some(ended.ok().flatten().map_or(STILL_ACTIVE, code_of))
}

pub(crate) extern "win64" fn TerminateProcess(handle: Handle, code: u32) -> Bool {
    let Some((kind, fd)) = ours(handle) else {
        return yeets!(TerminateProcess: fn(Handle, u32) -> Bool)(handle, code);
    };
    let killed = kind == CHILD && held(&CHILDREN).get_mut(&fd).is_some_and(|child| child.kill().is_ok());
    if killed { 1 } else { refuse(ERROR_ACCESS_DENIED, 0) }
}

pub(crate) extern "win64" fn GetProcessId(handle: Handle) -> u32 {
    match ours(handle) {
        None => yeets!(GetProcessId: fn(Handle) -> u32)(handle),
        Some((CHILD, fd)) => held(&CHILDREN).get(&fd).map_or(0, Child::id),
        Some(_) => refuse(ERROR_INVALID_HANDLE, 0),
    }
}

/// The variables of a block: `NAME=value`, each with its NUL, and one more at the end.
///
/// # Safety
/// `block` is such a block.
unsafe fn variables(block: *const u16) -> Vec<(String, String)> {
    let mut all = Vec::new();
    let mut at = block;
    loop {
        let mut line = Vec::new();
        // SAFETY: the caller's promise: up to the empty one at the end.
        unsafe {
            while at.read_unaligned() != 0 {
                line.push(at.read_unaligned());
                at = at.add(1);
            }
            at = at.add(1);
        }
        if line.is_empty() {
            return all;
        }
        // (Windows' own hidden ones begin with `=`.)
        let line = String::from_utf16_lossy(&line);
        all.extend(line.split_once('=').filter(|(name, _)| !name.is_empty()).map(|(name, value)| (name.to_owned(), value.to_owned())));
    }
}

/// `PROCESS_INFORMATION`.
#[repr(C)]
pub(crate) struct Made {
    process: Handle,
    thread: Handle,
    process_id: u32,
    thread_id: u32,
}

/// Starts this program again, and no other: this launcher with the arguments it got, and the variables given.
///
/// # Safety
/// As Windows' own.
#[expect(clippy::too_many_arguments, reason = "Windows' own")]
pub(crate) unsafe extern "win64" fn CreateProcessW(
    application: *const u16, command: *mut u16, _process: *const c_void, _thread: *const c_void, _inherit: Bool, flags: u32,
    environment: *const u16, _folder: *const u16, _startup: *const c_void, made: *mut Made,
) -> Bool {
    const BELOW_NORMAL: u32 = 0x4000;
    const UNICODE_ENVIRONMENT: u32 = 0x400;
    let text = |at: *const u16| {
        // SAFETY: the caller's promise: NUL-terminated.
        let units = (0..).map(|i| unsafe { at.add(i).read_unaligned() }).take_while(|&unit| unit != 0);
        String::from_utf16_lossy(&units.collect::<Vec<_>>())
    };
    let asked = [application, command.cast_const()].into_iter().find(|at| !at.is_null()).map(text).unwrap_or_default();
    if made.is_null() || !environment.is_null() && flags & UNICODE_ENVIRONMENT == 0 {
        return refuse(ERROR_INVALID_PARAMETER, 0);
    }
    let own = std::env::args_os().skip(1).find(|a| a.to_string_lossy().ends_with(".exe"));
    let own = own.and_then(|exe| Some(std::path::Path::new(&exe).file_name()?.to_string_lossy().into_owned()));
    if !own.is_some_and(|own| asked.trim_matches('"').ends_with(&own)) {
        tracing::warn!(asked, "another program than this one is not started");
        return refuse(ERROR_FILE_NOT_FOUND, 0);
    }
    let mut other = Command::new("/proc/self/exe");
    other.args(std::env::args_os().skip(1));
    if !environment.is_null() {
        // SAFETY: the caller's promise.
        other.env_clear().envs(unsafe { variables(environment) });
    }
    match start(other, flags & BELOW_NORMAL != 0) {
        Ok(started) => {
            // SAFETY: the caller's promise.
            unsafe { made.write_unaligned(started) };
            1
        }
        Err(why) => {
            tracing::warn!("a second process: {why}");
            refuse(ERROR_NOT_ENOUGH_MEMORY, 0)
        }
    }
}

fn start(mut other: Command, behind: bool) -> std::io::Result<Made> {
    let mut child = other.spawn()?;
    let id = child.id();
    if behind {
        // SAFETY: a plain call. Its threads take this over from the first one.
        unsafe { libc::setpriority(libc::PRIO_PROCESS, id, 10) };
    }
    let Some(fd) = pidfd(id) else {
        let why = std::io::Error::last_os_error();
        let _ = child.kill().and_then(|()| child.wait());
        return Err(why);
    };
    held(&CHILDREN).insert(fd, child);
    Ok(Made { process: CHILD | fd as usize, thread: THREAD, process_id: id, thread_id: id })
}

/// tequila's window for that time. Its own is painted with GDI, which isn't here; but it can write what stands in it into a folder instead
/// (`tequila-pc/src/panels/waiting.rs`), and `progress-window.py` shows that. Nothing is started unless tequila has something to show.
///
/// # Safety
/// No other thread runs yet: a variable is set.
pub unsafe fn show_progress() {
    const FOLDER: &str = "TEQUILA_NATIVE_EMBED_DIR";
    const COMPILES: &str = "LARP_PC_RENDER_COMPILE";
    const WINDOW: &str = include_str!("../../progress-window.py");
    /// The game's own window is there long before that.
    const LOOKS: u32 = 3000;
    if std::env::var_os(FOLDER).is_some() || std::env::var_os(COMPILES).is_some() {
        return;
    }
    let own = std::process::id();
    let folder = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, Into::into).join(format!("tequila-{own}"));
    if std::fs::create_dir_all(&folder).is_err() {
        return;
    }
    // SAFETY: the caller's promise.
    unsafe { std::env::set_var(FOLDER, format!("Z:{}", folder.display()).replace('/', "\\")) };
    std::thread::spawn(move || {
        let there = (0..LOOKS).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            folder.join("state.json").exists()
        });
        if there {
            let mut window = Command::new("python3");
            window.args(["-I", "-c", WINDOW]).arg(&folder).args(["--pid", &own.to_string()]).env_remove("LD_LIBRARY_PATH").env_remove("MANGOHUD");
            if let Err(why) = window.status() {
                tracing::warn!("the progress window: {why}");
            }
        }
        let _ = std::fs::remove_dir_all(&folder);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &str = "TEQUILA_TEST_SHEET";

    /// The other side of the test below, which starts it; by itself it does nothing.
    #[test]
    fn the_other_side() {
        let Ok(numbers) = std::env::var(SHEET) else { return };
        let (sheet, process) = numbers.split_once(',').unwrap();
        let at = MapViewOfFile(sheet.parse().unwrap(), 6, 0, 0, 64).cast::<u32>();
        assert!(!at.is_null());
        assert_eq!(WaitForSingleObject(process.parse().unwrap(), 0), WAIT_TIMEOUT, "the one that started this runs");
        // SAFETY: a view of 64 bytes.
        unsafe { at.write_volatile(at.read_volatile() + 1) };
        std::process::exit(7);
    }

    #[test]
    fn two_processes_see_the_same_memory() {
        let security = [24u64, 0, 1];
        // SAFETY: a `SECURITY_ATTRIBUTES` that inherits.
        let sheet = unsafe { inherited_memory(usize::MAX, security.as_ptr() as usize, 64, false) }.unwrap();
        let at = MapViewOfFile(sheet, 6, 0, 0, 64).cast::<u32>();
        // SAFETY: a view of 64 bytes.
        unsafe { at.write_volatile(41) };
        let own = OpenProcess(0x10_0000, 1, std::process::id());
        assert!(own != 0);
        let mut other = Command::new("/proc/self/exe");
        other.args(["--exact", "processes::tests::the_other_side", "--nocapture"]).env(SHEET, format!("{sheet},{own}"));
        let made = start(other, true).unwrap();
        assert_eq!(GetProcessId(made.process), made.process_id);
        assert_eq!(WaitForSingleObject(made.process, 20_000), 0);
        assert_eq!(exit_code(made.process), Some(7));
        // SAFETY: as above.
        assert_eq!(unsafe { at.read_volatile() }, 42);
        // SAFETY: the view is not used any more.
        assert_eq!((unsafe { UnmapViewOfFile(at.cast()) }, CloseHandle(sheet), CloseHandle(own)), (1, 1, 1));
        assert_eq!((CloseHandle(made.thread), CloseHandle(made.process)), (1, 1));
        assert_eq!(exit_code(made.process), None);
    }

    #[test]
    fn one_can_be_ended() {
        let mut other = Command::new("sleep");
        other.arg("60");
        let made = start(other, false).unwrap();
        assert_eq!((WaitForSingleObject(made.process, 0), exit_code(made.process)), (WAIT_TIMEOUT, Some(STILL_ACTIVE)));
        assert_eq!(TerminateProcess(made.process, 1), 1);
        assert_eq!((WaitForSingleObject(made.process, 5000), exit_code(made.process)), (0, Some(1)));
        assert_eq!(CloseHandle(made.process), 1);
    }

    #[test]
    fn a_block_is_read_to_its_end() {
        let block: Vec<u16> = "=C:=C:\\\0A=b=c\0EMPTY=\0\0".encode_utf16().collect();
        // SAFETY: a block with its end.
        let read = unsafe { variables(block.as_ptr()) };
        assert_eq!(read, [("A".to_owned(), "b=c".to_owned()), ("EMPTY".to_owned(), String::new())]);
    }

    #[test]
    fn other_handles_go_on_to_yeet() {
        assert!(ours(0x7FFF_FFFF).is_none() && ours(usize::MAX).is_none() && ours(usize::MAX - 1).is_none());
        let event = yeets!(CreateEventA: fn(usize, Bool, Bool, usize) -> Handle)(0, 1, 1, 0);
        assert_eq!((WaitForSingleObject(event, 0), CloseHandle(event)), (0, 1));
    }
}
