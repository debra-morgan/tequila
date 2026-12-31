//! File descriptors, and the calls on files and folders by name.

use std::ffi::{c_char, c_int, c_uint, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use yeet_kernel32::{ResolveMode, host_to_win_path, invalidate_parent_cache, may_change_entry, may_write, resolve_path};

use crate::error::{refuse, set_host_errno, set_last_errno};
use crate::heap::malloc;
use crate::text::{narrow_string, wide_string};

/// The host's path for one of the title's, as kernel32 finds it, or the host's errno.
pub(crate) fn host_path(path: &str, leaf: ResolveMode) -> Result<PathBuf, c_int> {
    // It fails for what is not there and for a drive that isn't.
    resolve_path(path, leaf).map_err(|_| libc::ENOENT)
}

/// For what kernel32's `may_write` and `may_change_entry` say.
pub(crate) fn allowed(asked: Result<(), u32>) -> Result<(), c_int> {
    asked.map_err(|_| libc::EACCES)
}

fn errno_of(error: io::Error) -> c_int {
    error.raw_os_error().unwrap_or(libc::EIO)
}

fn answer(result: Result<(), c_int>) -> c_int {
    match result {
        Ok(()) => 0,
        Err(errno) => {
            set_host_errno(errno);
            -1
        }
    }
}

/// `body` on the path at `path`, as 0 or -1 and errno.
///
/// # Safety
/// `path` is null or NUL-terminated.
unsafe fn on_path(path: *const u16, body: impl FnOnce(&Path) -> Result<(), c_int>) -> c_int {
    // SAFETY: the caller's promise.
    on_name(unsafe { wide_string(path) }, body)
}

fn on_name(path: Option<String>, body: impl FnOnce(&Path) -> Result<(), c_int>) -> c_int {
    let Some(path) = path else {
        return refuse(libc::EINVAL, -1);
    };
    answer(host_path(&path, ResolveMode::Existing).and_then(|host| body(&host)))
}

/// # Safety
/// As [`on_path`].
unsafe extern "win64" fn _wremove(path: *const u16) -> c_int {
    // SAFETY: the caller's promise.
    unsafe { on_path(path, remove_file) }
}

fn remove_file(host: &Path) -> Result<(), c_int> {
    if host.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(libc::EACCES);
    }
    allowed(may_change_entry(host))?;
    std::fs::remove_file(host).map_err(errno_of)
}

/// # Safety
/// `path` is null or NUL-terminated.
unsafe extern "win64" fn remove(path: *const c_char) -> c_int {
    // SAFETY: the caller's promise.
    on_name(unsafe { narrow_string(path) }, remove_file)
}

/// `struct _stat64`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WinStat64 {
    /// The drive, 0 for A:.
    dev: u32,
    ino: u16,
    mode: u16,
    nlink: i16,
    uid: i16,
    gid: i16,
    rdev: u32,
    size: i64,
    atime: i64,
    mtime: i64,
    /// On Windows when the file was made, which Linux doesn't tell: the inode's change.
    ctime: i64,
}
const _: () = assert!(size_of::<WinStat64>() == 56 && std::mem::offset_of!(WinStat64, size) == 24);

fn stat_of(host: &Path) -> Result<WinStat64, c_int> {
    use std::os::unix::fs::MetadataExt;
    const DIRECTORY: u16 = 0x4000;
    const REGULAR: u16 = 0x8000;
    const READ: u16 = 0o444;
    const WRITE: u16 = 0o222;
    const EXECUTE: u16 = 0o111;
    let about = host.metadata().map_err(errno_of)?;
    let runs = |e: &std::ffi::OsStr| ["exe", "com", "bat", "cmd"].iter().any(|r| e.eq_ignore_ascii_case(r));
    let kind = if about.is_dir() {
        DIRECTORY | EXECUTE
    } else if host.extension().is_some_and(runs) {
        REGULAR | EXECUTE
    } else {
        REGULAR
    };
    let write = if about.permissions().readonly() { 0 } else { WRITE };
    let letter = host_to_win_path(host).bytes().next().unwrap_or(b'A');
    let drive = u32::from(letter.to_ascii_uppercase().wrapping_sub(b'A'));
    Ok(WinStat64 {
        dev: drive,
        mode: kind | READ | write,
        nlink: 1,
        rdev: drive,
        size: if about.is_dir() { 0 } else { about.size() as i64 },
        atime: about.atime(),
        mtime: about.mtime(),
        ctime: about.ctime(),
        ..Default::default()
    })
}

/// # Safety
/// `path` is null or NUL-terminated, `out` null or writable.
unsafe extern "win64" fn _wstat64(path: *const u16, out: *mut WinStat64) -> c_int {
    if out.is_null() {
        return refuse(libc::EINVAL, -1);
    }
    // SAFETY: the caller's promise.
    unsafe { on_path(path, |host| stat_of(host).map(|stat| out.write_unaligned(stat))) }
}

/// # Safety
/// As [`on_path`].
unsafe extern "win64" fn _wrmdir(path: *const u16) -> c_int {
    // SAFETY: the caller's promise.
    unsafe {
        on_path(path, |host| {
            allowed(may_change_entry(host))?;
            std::fs::remove_dir(host).map_err(errno_of)
        })
    }
}

/// # Safety
/// As [`on_path`].
unsafe extern "win64" fn _wchdir(path: *const u16) -> c_int {
    // SAFETY: the caller's promise.
    unsafe { on_path(path, |host| std::env::set_current_dir(host).map_err(errno_of)) }
}

/// Fails if `to` exists. A new name that differs only in case is a new name.
///
/// # Safety
/// As [`on_path`], both.
unsafe extern "win64" fn _wrename(from: *const u16, to: *const u16) -> c_int {
    // SAFETY: the caller's promise.
    let (from, to) = unsafe { (wide_string(from), wide_string(to)) };
    let (Some(from), Some(to)) = (from, to) else {
        return refuse(libc::EINVAL, -1);
    };
    answer((|| {
        let source = host_path(&from, ResolveMode::Existing)?;
        let mut target = host_path(&to, ResolveMode::Create)?;
        if target == source {
            let name = to.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or_default();
            target.set_file_name(name);
        } else if target.symlink_metadata().is_ok() {
            return Err(libc::EEXIST);
        }
        allowed(may_change_entry(&source))?;
        allowed(may_change_entry(&target))?;
        std::fs::rename(&source, &target).map_err(errno_of)?;
        invalidate_parent_cache(&source);
        invalidate_parent_cache(&target);
        Ok(())
    })())
}

/// Into `buf` of `size` characters, or a block the caller frees if that is null.
///
/// # Safety
/// `buf` is null or holds `size` characters.
unsafe extern "win64" fn _wgetcwd(buf: *mut u16, size: c_int) -> *mut u16 {
    let folder = match std::env::current_dir() {
        Ok(folder) => folder,
        Err(error) => {
            set_host_errno(errno_of(error));
            return null_mut();
        }
    };
    let text: Vec<u16> = host_to_win_path(&folder).encode_utf16().chain([0]).collect();
    let size = size.max(0) as usize;
    let out = if buf.is_null() {
        malloc(text.len().max(size) * 2).cast::<u16>()
    } else if size < text.len() {
        return refuse(if size == 0 { libc::EINVAL } else { libc::ERANGE }, null_mut());
    } else {
        buf
    };
    if !out.is_null() {
        // SAFETY: room for all of it, checked above.
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len()) };
    }
    out
}

const O_WRONLY: c_int = 0x0001;
const O_RDWR: c_int = 0x0002;
const O_APPEND: c_int = 0x0008;
const O_CREAT: c_int = 0x0100;
const O_TRUNC: c_int = 0x0200;
const O_EXCL: c_int = 0x0400;
const O_BINARY: c_int = 0x8000;
const S_IWRITE: c_int = 0x0080;

/// A descriptor is the host's own and always binary.
fn open(path: Option<String>, flags: c_int, permissions: c_int) -> c_int {
    let Some(path) = path else {
        return refuse(libc::EINVAL, -1);
    };
    if flags & O_BINARY == 0 {
        eprintln!("yeet_ucrt: _open without _O_BINARY: line ends in {path} are not translated");
    }
    let mut host_flags = libc::O_CLOEXEC
        | match flags & (O_WRONLY | O_RDWR) {
            O_WRONLY => libc::O_WRONLY,
            O_RDWR => libc::O_RDWR,
            _ => libc::O_RDONLY,
        };
    for (theirs, ours) in [
        (O_APPEND, libc::O_APPEND),
        (O_CREAT, libc::O_CREAT),
        (O_TRUNC, libc::O_TRUNC),
        (O_CREAT | O_EXCL, libc::O_EXCL),
    ] {
        if flags & theirs == theirs {
            host_flags |= ours;
        }
    }
    let leaf = if flags & O_CREAT != 0 { ResolveMode::Create } else { ResolveMode::Existing };
    let opened = host_path(&path, leaf).and_then(|host| {
        if host.is_dir() {
            return Err(libc::EACCES);
        }
        if host_flags & (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC) != 0 {
            allowed(may_write(&host))?;
        }
        let name = std::ffi::CString::new(host.as_os_str().as_bytes()).map_err(|_| libc::EINVAL)?;
        let permissions: c_uint = if permissions & S_IWRITE != 0 { 0o644 } else { 0o444 };
        // SAFETY: a NUL-terminated path.
        let fd = unsafe { libc::open(name.as_ptr(), host_flags, permissions) };
        if fd < 0 {
            return Err(errno_of(io::Error::last_os_error()));
        }
        if leaf == ResolveMode::Create {
            invalidate_parent_cache(&host);
        }
        Ok(fd)
    });
    opened.unwrap_or_else(|errno| {
        set_host_errno(errno);
        -1
    })
}

/// Variadic on Windows: `permissions` is there only with `_O_CREAT`, and in the same register.
///
/// # Safety
/// `path` is null or NUL-terminated.
unsafe extern "win64" fn _open(path: *const c_char, flags: c_int, permissions: c_int) -> c_int {
    // SAFETY: the caller's promise.
    open(unsafe { narrow_string(path) }, flags, permissions)
}

/// # Safety
/// As [`_open`].
unsafe extern "win64" fn _wopen(path: *const u16, flags: c_int, permissions: c_int) -> c_int {
    // SAFETY: the caller's promise.
    open(unsafe { wide_string(path) }, flags, permissions)
}

fn is_open(fd: c_int) -> bool {
    // SAFETY: only reads the descriptor's flags.
    if fd >= 0 && unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1 {
        return true;
    }
    refuse(libc::EBADF, false)
}

/// The answer to a read or write that needs no call to the host.
fn settled(fd: c_int, buf: *const c_void, count: u32) -> Option<c_int> {
    if !is_open(fd) {
        return Some(-1);
    }
    if count == 0 {
        return Some(0);
    }
    if buf.is_null() || count > i32::MAX as u32 {
        return Some(refuse(libc::EINVAL, -1));
    }
    None
}

/// # Safety
/// `buf` holds `count` bytes.
unsafe extern "win64" fn _read(fd: c_int, buf: *mut c_void, count: u32) -> c_int {
    if let Some(answer) = settled(fd, buf, count) {
        return answer;
    }
    loop {
        // SAFETY: the caller's promise.
        let n = unsafe { libc::read(fd, buf, count as usize) };
        if n >= 0 {
            return n as c_int;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            set_last_errno();
            return -1;
        }
    }
}

/// # Safety
/// `buf` is `count` bytes.
unsafe extern "win64" fn _write(fd: c_int, buf: *const c_void, count: u32) -> c_int {
    if let Some(answer) = settled(fd, buf, count) {
        return answer;
    }
    let mut done = 0usize;
    while done < count as usize {
        // SAFETY: the caller's `count` bytes, from `done` on.
        let n = unsafe { libc::write(fd, buf.cast::<u8>().add(done).cast(), count as usize - done) };
        if n > 0 {
            done += n as usize;
            continue;
        }
        let error = if n == 0 { io::Error::from_raw_os_error(libc::ENOSPC) } else { io::Error::last_os_error() };
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if done == 0 {
            set_host_errno(errno_of(error));
            return -1;
        }
        break;
    }
    done as c_int
}

/// Descriptors 0 to 2 are the host's own output too: they stay open, and the call succeeds.
extern "win64" fn _close(fd: c_int) -> c_int {
    if !is_open(fd) {
        return -1;
    }
    // SAFETY: a descriptor the title holds. Not tried again on EINTR: Linux closes it anyway.
    if fd > 2 && unsafe { libc::close(fd) } != 0 {
        set_last_errno();
        return -1;
    }
    0
}

extern "win64" fn _lseeki64(fd: c_int, offset: i64, origin: c_int) -> i64 {
    if !is_open(fd) {
        return -1;
    }
    if !(libc::SEEK_SET..=libc::SEEK_END).contains(&origin) {
        return refuse(libc::EINVAL, -1);
    }
    // SAFETY: moves the descriptor's position; `SEEK_*` are the same numbers.
    let at = unsafe { libc::lseek(fd, offset, origin) };
    if at < 0 {
        set_last_errno();
    }
    at
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        remove, _wstat64, _wremove, _wrmdir, _wchdir, _wrename, _wgetcwd, _open, _wopen, _read, _write, _close, _lseeki64;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A folder of a test's own, gone after it.
    pub(crate) struct Folder(PathBuf);

    impl Folder {
        pub(crate) fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("yeet-ucrt-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        pub(crate) fn windows(&self, name: &str) -> String {
            format!("Z:{}\\{name}", self.0.to_str().unwrap().replace('/', "\\"))
        }

        pub(crate) fn read(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.0.join(name)).unwrap()
        }

        pub(crate) fn write(&self, name: &str, bytes: &[u8]) {
            std::fs::write(self.0.join(name), bytes).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn names_are_found_in_any_case() {
        let folder = Folder::new("case");
        std::fs::create_dir(folder.0.join("Data")).unwrap();
        folder.write("Data/File.TXT", b"");
        let found = |name: &str, leaf| host_path(&folder.windows(name), leaf);
        assert_eq!(found(r"DATA\file.txt", ResolveMode::Existing), Ok(folder.0.join("Data/File.TXT")));
        assert_eq!(found(r"no\..\data/New", ResolveMode::Create), Ok(folder.0.join("Data/New")));
        assert_eq!(found(r"data\New", ResolveMode::Existing), Err(libc::ENOENT));
        assert_eq!(found(r"no\New", ResolveMode::Create), Err(libc::ENOENT));
        assert_eq!(host_path(r"Q:\x", ResolveMode::Create), Err(libc::ENOENT));
        assert_eq!(host_path(r"\\?\Z:\", ResolveMode::Existing), Ok("/".into()));
        let above = std::env::current_dir().unwrap().parent().unwrap().to_owned();
        assert_eq!(host_path("..", ResolveMode::Existing), Ok(above));
    }

    #[test]
    fn rename_and_remove() {
        let folder = Folder::new("rename");
        folder.write("a", b"a");
        folder.write("b", b"b");
        let path = |name: &str| wide(&folder.windows(name));
        // SAFETY: NUL-terminated paths.
        unsafe {
            assert_eq!(_wrename(path("a").as_ptr(), path("b").as_ptr()), -1);
            assert_eq!(crate::errno(), 17);
            assert_eq!(_wrename(path("a").as_ptr(), path("A").as_ptr()), 0);
            assert_eq!(folder.read("A"), b"a");
            assert_eq!(_wremove(path("b").as_ptr()), 0);
            assert_eq!(_wremove(path("").as_ptr()), -1, "a folder");
            assert_eq!(crate::errno(), 13);
            assert_eq!(_wrmdir(path("").as_ptr()), -1, "not empty");
            assert_eq!(crate::errno(), 41);
        }
    }

    #[test]
    fn about_a_file() {
        let folder = Folder::new("stat");
        folder.write("Data.bin", b"12345");
        folder.write("run.EXE", b"");
        let stat = |name: &str| {
            let mut out = WinStat64::default();
            // SAFETY: a NUL-terminated path and our own struct.
            let hr = unsafe { _wstat64(wide(&folder.windows(name)).as_ptr(), &mut out) };
            (hr, out)
        };
        let (hr, file) = stat("data.BIN");
        assert_eq!((hr, file.dev, file.mode, file.size), (0, 25, 0o100666, 5));
        let host = std::fs::metadata(folder.0.join("Data.bin")).unwrap().modified().unwrap();
        assert_eq!(file.mtime as u64, host.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
        assert_eq!((stat("run.exe").1.mode, stat("").1.mode), (0o100777, 0o040777));
        assert_eq!((stat("none").0, crate::errno()), (-1, 2));
        let path = std::ffi::CString::new(folder.windows("DATA.bin")).unwrap();
        // SAFETY: a NUL-terminated path.
        unsafe { assert_eq!((remove(path.as_ptr()), remove(path.as_ptr())), (0, -1)) };
    }

    #[test]
    fn descriptors() {
        let folder = Folder::new("fd");
        let path = wide(&folder.windows("f"));
        // SAFETY: a NUL-terminated path and buffers of the sizes given.
        unsafe {
            let fd = _wopen(path.as_ptr(), O_RDWR | O_CREAT | O_EXCL | O_BINARY, S_IWRITE);
            assert!(fd > 2);
            assert_eq!(_write(fd, c"a\nb".as_ptr().cast(), 3), 3);
            assert_eq!(_lseeki64(fd, 1, 0), 1);
            let mut out = [0u8; 8];
            assert_eq!(_read(fd, out.as_mut_ptr().cast(), 8), 2);
            assert_eq!(&out[..2], b"\nb");
            assert_eq!(_close(fd), 0);
            assert_eq!(_wopen(path.as_ptr(), O_RDWR | O_CREAT | O_EXCL | O_BINARY, S_IWRITE), -1);
            assert_eq!(crate::errno(), 17);
        }
    }

    #[test]
    fn the_current_folder() {
        // SAFETY: a null buffer, and the block this makes.
        unsafe {
            let at = _wgetcwd(null_mut(), 0);
            let host = host_path(&wide_string(at).unwrap(), ResolveMode::Existing);
            crate::heap::free(at.cast());
            assert_eq!(host, Ok(std::env::current_dir().unwrap()));
        }
    }
}
