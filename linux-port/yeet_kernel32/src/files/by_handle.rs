//! What a file's handle tells and changes, and its path; copies with a progress routine; what Linux has no
//! counterpart for, refused.

use std::ptr::null_mut;
use std::sync::atomic::Ordering;

use super::*;
use crate::machine::refuse;

const FILE_BASIC_INFO_CLASS: i32 = 0;
const FILE_STANDARD_INFO_CLASS: i32 = 1;
const FILE_NAME_INFO_CLASS: i32 = 2;
const FILE_DISPOSITION_INFO_CLASS: i32 = 4;
const FILE_ALLOCATION_INFO_CLASS: i32 = 5;
const FILE_END_OF_FILE_INFO_CLASS: i32 = 6;
const FILE_ATTRIBUTE_TAG_INFO_CLASS: i32 = 9;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct FILE_BASIC_INFO {
    CreationTime: i64,
    LastAccessTime: i64,
    LastWriteTime: i64,
    ChangeTime: i64,
    FileAttributes: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct FILE_STANDARD_INFO {
    AllocationSize: i64,
    EndOfFile: i64,
    NumberOfLinks: u32,
    DeletePending: u8,
    Directory: u8,
    pad: u16,
}

const _: () = assert!(size_of::<FILE_BASIC_INFO>() == 40 && size_of::<FILE_STANDARD_INFO>() == 24);

/// # Safety
/// `out` is writable for `room` bytes.
unsafe fn write_info<T>(out: *mut c_void, room: u32, info: T) -> Result<(), u32> {
    crate::require(room as usize >= size_of::<T>(), ERROR_BAD_LENGTH)?;
    // SAFETY: room enough; the caller's promise.
    unsafe { out.cast::<T>().write_unaligned(info) };
    Ok(())
}

/// # Safety
/// `info` is readable for `room` bytes.
unsafe fn read_info<T: Copy>(info: *const c_void, room: u32) -> Result<T, u32> {
    crate::require(room as usize >= size_of::<T>(), ERROR_BAD_LENGTH)?;
    // SAFETY: long enough; the caller's promise.
    Ok(unsafe { info.cast::<T>().read_unaligned() })
}

/// # Safety
/// `out` is null or writable for `room` bytes.
pub(super) unsafe extern "win64" fn GetFileInformationByHandleEx(
    file: HANDLE,
    class: i32,
    out: *mut c_void,
    room: u32,
) -> BOOL {
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let (open, meta) = match handle_metadata(file) {
        Ok(found) => found,
        Err(code) => return fail(code, 0),
    };
    let attributes = metadata_attributes(&meta, open.path.file_name());
    // SAFETY: `out` has that room, the caller's promise.
    succeeded(unsafe {
        match class {
            FILE_BASIC_INFO_CLASS => {
                let (made, read, written) = metadata_times(&meta);
                let ticks = |time: FILETIME| time.to_ticks() as i64;
                write_info(
                    out,
                    room,
                    FILE_BASIC_INFO {
                        CreationTime: ticks(made),
                        LastAccessTime: ticks(read),
                        LastWriteTime: ticks(written),
                        ChangeTime: ticks(written),
                        FileAttributes: attributes,
                        pad: 0,
                    },
                )
            }
            FILE_STANDARD_INFO_CLASS => write_info(
                out,
                room,
                FILE_STANDARD_INFO {
                    AllocationSize: (meta.blocks() * 512) as i64,
                    EndOfFile: if meta.is_dir() { 0 } else { meta.len() as i64 },
                    NumberOfLinks: meta.nlink() as u32,
                    DeletePending: u8::from(open.delete_on_close.load(Ordering::Acquire)),
                    Directory: u8::from(meta.is_dir()),
                    pad: 0,
                },
            ),
            FILE_NAME_INFO_CLASS => {
                // The path without its drive, and before it its length in bytes.
                let path: Vec<u16> = host_to_win_path(&open.path).encode_utf16().skip(2).collect();
                let bytes = path.len() * 2;
                write_info(out, room, bytes as u32).and_then(|()| {
                    crate::require(room as usize >= 4 + bytes, ERROR_MORE_DATA)?;
                    out.byte_add(4).cast::<u8>().copy_from_nonoverlapping(path.as_ptr().cast(), bytes);
                    Ok(())
                })
            }
            // No reparse tag: a link is followed when it is opened.
            FILE_ATTRIBUTE_TAG_INFO_CLASS => write_info(out, room, [attributes, 0]),
            _ => return refuse("GetFileInformationByHandleEx of this class", 0),
        }
    })
}

/// # Safety
/// `info` is null or readable for `room` bytes.
pub(super) unsafe extern "win64" fn SetFileInformationByHandle(
    file: HANDLE,
    class: i32,
    info: *const c_void,
    room: u32,
) -> BOOL {
    if info.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let open = match open_to_change(file) {
        Ok(open) => open,
        Err(code) => return fail(code, 0),
    };
    let size = |size: i64| u64::try_from(size).map_err(|_| ERROR_INVALID_PARAMETER);
    // SAFETY: `info` is that long, the caller's promise.
    succeeded(unsafe {
        match class {
            FILE_DISPOSITION_INFO_CLASS => read_info::<u8>(info, room)
                .map(|delete| open.delete_on_close.store(delete != 0, Ordering::Release)),
            FILE_END_OF_FILE_INFO_CLASS => {
                read_info(info, room).and_then(size).and_then(|size| win32(open.file.set_len(size)))
            }
            // Room for more is only a hint; less than there is cuts the file.
            FILE_ALLOCATION_INFO_CLASS => read_info(info, room).and_then(size).and_then(|size| {
                if size < win32(open.file.metadata())?.len() { win32(open.file.set_len(size)) } else { Ok(()) }
            }),
            FILE_BASIC_INFO_CLASS => match read_info::<FILE_BASIC_INFO>(info, room) {
                Ok(info) if info.FileAttributes != 0 => {
                    return refuse("SetFileInformationByHandle of attributes", 0);
                }
                Ok(info) => {
                    // 0 and -1 leave a time as it is.
                    let time = |ticks: i64| (ticks > 0).then(|| FILETIME::from_ticks(ticks as u64));
                    set_times(&open.file, [time(info.LastAccessTime), time(info.LastWriteTime)])
                }
                Err(code) => Err(code),
            },
            _ => return refuse("SetFileInformationByHandle of this class", 0),
        }
    })
}

/// # Safety
/// `out` is null or has room for `cap` units.
pub(super) unsafe extern "win64" fn GetFinalPathNameByHandleW(
    file: HANDLE,
    out: *mut u16,
    cap: u32,
    flags: u32,
) -> u32 {
    const VOLUME_NAME: u32 = 0x7;
    const VOLUME_NAME_NONE: u32 = 0x4;
    let open = match open_handle(file) {
        Ok(open) => open,
        Err(code) => return fail(code, 0),
    };
    let path = std::fs::canonicalize(&open.path).unwrap_or_else(|_| open.path.clone());
    let path = host_to_win_path(&path);
    let path = match flags & VOLUME_NAME {
        0 => format!(r"\\?\{path}"),
        VOLUME_NAME_NONE => path[2..].to_owned(),
        _ => return refuse("GetFinalPathNameByHandleW by volume", 0),
    };
    // SAFETY: the caller's promise.
    unsafe { write_text(&path, out, cap) }
}

/// # Safety
/// The paths are null or NUL-terminated.
pub(super) unsafe extern "win64" fn CopyFileW(from: *const u16, to: *const u16, keep: BOOL) -> BOOL {
    // SAFETY: the caller's promise.
    let (Some(from), Some(to)) = (unsafe { read_text(from) }, unsafe { read_text(to) }) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    copy_file_inner(&from, &to, keep != 0)
}

/// LPPROGRESS_ROUTINE.
type Progress = unsafe extern "win64" fn(i64, i64, i64, i64, u32, u32, HANDLE, HANDLE, *mut c_void) -> u32;

/// The routine is called once, after the copy: Rust's std reads the size from it. It is too late then to
/// stop, so what it answers and `cancel` are not looked at.
///
/// # Safety
/// The paths are null or NUL-terminated; `progress` can be called with `data`.
pub(super) unsafe extern "win64" fn CopyFileExW(
    from: *const u16,
    to: *const u16,
    progress: Option<Progress>,
    data: *mut c_void,
    _cancel: *mut BOOL,
    flags: u32,
) -> BOOL {
    const CALLBACK_CHUNK_FINISHED: u32 = 0;
    // SAFETY: the caller's promise.
    if unsafe { CopyFileW(from, to, (flags & COPY_FILE_FAIL_IF_EXISTS) as BOOL) } == 0 {
        return 0;
    }
    if let Some(progress) = progress {
        // SAFETY: as above, and the caller's routine and data.
        unsafe {
            let copy = read_text(to).and_then(|to| host_metadata(&to).ok());
            let size = copy.map_or(0, |(_, meta)| meta.len() as i64);
            progress(size, size, size, size, 1, CALLBACK_CHUNK_FINISHED, null_mut(), null_mut(), data);
        }
    }
    1
}

pub(super) extern "win64" fn GetLogicalDrives() -> u32 {
    drives().keys().fold(0, |mask, &letter| mask | 1 << (letter as u32 - 'A' as u32))
}

const LOCKFILE_FAIL_IMMEDIATELY: u32 = 1;
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 2;

/// A lock of the open file, so it ends with its last handle as on Windows. Other than there it binds only who
/// asks for one, the same handle may ask again, and it is not taken in the background.
///
/// # Safety
/// `overlapped` is null or the caller's.
pub(super) unsafe extern "win64" fn LockFileEx(
    file: HANDLE,
    flags: u32,
    _reserved: u32,
    low: u32,
    high: u32,
    overlapped: *mut OVERLAPPED,
) -> BOOL {
    if overlapped.is_null() || flags & !(LOCKFILE_FAIL_IMMEDIATELY | LOCKFILE_EXCLUSIVE_LOCK) != 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's; a file's OVERLAPPED holds an offset.
    let at = unsafe { (*overlapped).Anonymous.Anonymous };
    let start = i64::from(at.OffsetHigh) << 32 | i64::from(at.Offset);
    let len = u64::from(high) << 32 | u64::from(low);
    let kind = if flags & LOCKFILE_EXCLUSIVE_LOCK != 0 { libc::F_WRLCK } else { libc::F_RDLCK };
    let command = if flags & LOCKFILE_FAIL_IMMEDIATELY != 0 { libc::F_OFD_SETLK } else { libc::F_OFD_SETLKW };
    succeeded(open_handle(file).and_then(|open| {
        // SAFETY: plain values; zero is valid for all of them.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = kind as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        lock.l_start = start;
        // 0: to the end, wherever that will be.
        lock.l_len = i64::try_from(len).ok().filter(|len| start.checked_add(*len).is_some()).unwrap_or(0);
        loop {
            // SAFETY: an open file and a filled `struct flock`.
            if unsafe { libc::fcntl(open.file.as_raw_fd(), command, &raw const lock) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => {}
                Some(libc::EAGAIN | libc::EACCES) => return Err(ERROR_LOCK_VIOLATION),
                _ => return win32(Err(error)),
            }
        }
    }))
}

/// Calls that take more than registers hold are declared with all of them; none is looked at.
macro_rules! refused {
    ($($name:ident($($arg:ident: $ty:ty),+);)+) => {
        $(pub(super) extern "win64" fn $name($($arg: $ty),+) -> BOOL {
            $(let _ = $arg;)+
            refuse(stringify!($name), 0)
        })+
    };
}

refused! {
    ReadFileEx(file: HANDLE, out: *mut c_void, len: u32, overlapped: *mut OVERLAPPED, routine: *const c_void);
    WriteFileEx(file: HANDLE, from: *const c_void, len: u32, overlapped: *mut OVERLAPPED, routine: *const c_void);
    DeviceIoControl(device: HANDLE, code: u32, input: *const c_void, input_len: u32, out: *mut c_void, room: u32,
        returned: *mut u32, overlapped: *mut OVERLAPPED);
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "win64" fn note(
        total: i64,
        done: i64,
        _: i64,
        _: i64,
        stream: u32,
        _: u32,
        _: HANDLE,
        _: HANDLE,
        data: *mut c_void,
    ) -> u32 {
        // SAFETY: the test's local.
        unsafe { data.cast::<(i64, i64, u32)>().write((total, done, stream)) };
        0
    }

    #[test]
    fn a_lock_keeps_other_handles_out_until_it_is_closed() {
        let path = std::env::temp_dir().join(format!("yeet-lock-{}", std::process::id()));
        let wide: Vec<u16> = host_to_win_path(&path).encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated path, and locals.
        unsafe {
            let open = || CreateFileW(wide.as_ptr(), 0xC000_0000, 7, null_mut(), 4, 0x80, null_mut());
            let lock = |file, flags| {
                let mut whole = OVERLAPPED::default();
                LockFileEx(file, flags, 0, u32::MAX, u32::MAX, &mut whole)
            };
            let (one, two) = (open(), open());
            let now = LOCKFILE_FAIL_IMMEDIATELY;
            assert_eq!((lock(one, now), lock(two, now)), (1, 1), "shared");
            assert_eq!((lock(one, now | LOCKFILE_EXCLUSIVE_LOCK), last_error()), (0, ERROR_LOCK_VIOLATION));
            crate::sync::CloseHandle(two);
            assert_eq!(lock(one, LOCKFILE_EXCLUSIVE_LOCK), 1);
            let three = open();
            assert_eq!((lock(three, now), last_error()), (0, ERROR_LOCK_VIOLATION));
            crate::sync::CloseHandle(one);
            assert_eq!(lock(three, now | LOCKFILE_EXCLUSIVE_LOCK), 1);
            crate::sync::CloseHandle(three);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn information_and_copies() {
        let dir = std::env::temp_dir().join(format!("yeet-by-handle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wide = |path: &Path| -> Vec<u16> { host_to_win_path(path).encode_utf16().chain([0]).collect() };
        let (one, two) = (dir.join("one"), dir.join("two"));
        std::fs::write(&one, b"0123456789").unwrap();
        let (from, to) = (wide(&one), wide(&two));
        // SAFETY: NUL-terminated paths and locals of the sizes given.
        unsafe {
            let mut noted = (0i64, 0i64, 0u32);
            let data = (&raw mut noted).cast();
            assert_eq!(CopyFileExW(from.as_ptr(), to.as_ptr(), Some(note), data, null_mut(), 0), 1);
            assert_eq!(noted, (10, 10, 1));
            assert_eq!(CopyFileW(from.as_ptr(), to.as_ptr(), 1), 0);

            let file = create_file_inner(&host_to_win_path(&two), GENERIC_READ | GENERIC_WRITE, OPEN_ALWAYS, 0);
            // As Rust's std truncates.
            assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
            let set = |class, size: i64| {
                let ok = SetFileInformationByHandle(file, class, (&raw const size).cast(), 8);
                let mut info = FILE_STANDARD_INFO::default();
                let out = (&raw mut info).cast();
                assert_eq!(GetFileInformationByHandleEx(file, FILE_STANDARD_INFO_CLASS, out, 24), 1);
                (ok, info.EndOfFile)
            };
            assert_eq!(set(FILE_ALLOCATION_INFO_CLASS, 100), (1, 10));
            assert_eq!(set(FILE_ALLOCATION_INFO_CLASS, 0), (1, 0));
            assert_eq!(set(FILE_END_OF_FILE_INFO_CLASS, 5), (1, 5));
            assert_eq!(set(FILE_END_OF_FILE_INFO_CLASS, -5), (0, 5));
            let mut path = [0u16; 300];
            let len = GetFinalPathNameByHandleW(file, path.as_mut_ptr(), 300, 0) as usize;
            let real = std::fs::canonicalize(&two).unwrap();
            assert_eq!(String::from_utf16_lossy(&path[..len]), format!(r"\\?\{}", host_to_win_path(&real)));
            assert_eq!(GetFinalPathNameByHandleW(file, path.as_mut_ptr(), 300, 1), 0);
            assert_eq!(last_error(), ERROR_NOT_SUPPORTED);
            let delete = 1u8;
            assert_eq!(SetFileInformationByHandle(file, FILE_DISPOSITION_INFO_CLASS, (&raw const delete).cast(), 1), 1);
            crate::CloseHandle(file);
        }
        assert!(one.exists() && !two.exists());
        assert_ne!(GetLogicalDrives() & 1 << 25, 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
