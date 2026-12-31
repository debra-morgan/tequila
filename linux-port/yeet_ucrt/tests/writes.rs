//! `write_only_in` holds for every function of kernel32 and the C runtime that changes a file, called as the
//! title calls them. A test process of its own: the rule is for the whole process.
#![cfg(target_os = "linux")]

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::null;

use yeet_kernel32::{host_to_win_path, write_only_in};

const ACCESS_DENIED: u32 = 5;
const ALREADY_EXISTS: u32 = 183;
const INVALID_HANDLE: *mut c_void = usize::MAX as *mut c_void;
const READ: u32 = 0x8000_0000;
const WRITE: u32 = 0x4000_0000;
const DELETE_ON_CLOSE: u32 = 0x0400_0000;

fn kernel32<F: Copy>(name: &str) -> F {
    function(yeet_kernel32::export("kernel32.dll", name).unwrap_or_else(|| panic!("{name}")))
}

fn crt<F: Copy>(name: &str) -> F {
    function(yeet_ucrt::export("ucrtbase.dll", name).unwrap_or_else(|| panic!("{name}")))
}

fn function<F: Copy>(address: usize) -> F {
    assert_eq!(size_of::<F>(), size_of::<usize>());
    // SAFETY: `F` is the function's type, as written at each use below.
    unsafe { std::mem::transmute_copy(&address) }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

type OnPath = unsafe extern "win64" fn(*const u16) -> i32;
type OnTwo = unsafe extern "win64" fn(*const u16, *const u16, usize) -> i32;

/// Names, contents, modes and times of all below `folder`.
fn state(folder: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, std::fs::Permissions, std::time::SystemTime)> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let about = path.metadata().unwrap();
        if about.is_dir() {
            all.extend(state(&path));
        }
        all.push((path.clone(), std::fs::read(&path).ok(), about.permissions(), about.modified().unwrap()));
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// Each change to `file`, `folder` and what isn't there yet in `into`; true where it was done.
fn changes(file: &str, folder: &str, into: &str, own: &str) -> Vec<(&'static str, bool)> {
    let create: unsafe extern "win64" fn(*const u16, u32, u32, *const c_void, u32, u32, *const c_void) -> *mut c_void =
        kernel32("CreateFileW");
    let close: unsafe extern "win64" fn(*mut c_void) -> i32 = kernel32("CloseHandle");
    let set_time: unsafe extern "win64" fn(*mut c_void, *const u64, *const u64, *const u64) -> i32 = kernel32("SetFileTime");
    let attributes: unsafe extern "win64" fn(*const u16, u32) -> i32 = kernel32("SetFileAttributesW");
    let two = |name: &str, from: &str, to: &str, last: usize| {
        let function: OnTwo = kernel32(name);
        // SAFETY: two NUL-terminated paths; `last` is the function's flags, or null.
        unsafe { function(wide(from).as_ptr(), wide(to).as_ptr(), last) != 0 }
    };
    let copy = |to: &str| {
        let function: unsafe extern "win64" fn(*const u16, *const u16, *const c_void) -> i32 = kernel32("CopyFile2");
        // SAFETY: two NUL-terminated paths and no parameters.
        unsafe { function(wide(own).as_ptr(), wide(to).as_ptr(), null()) == 0 }
    };
    let link = |at: &str| {
        let function: unsafe extern "win64" fn(*const u16, *const u16, u32) -> u8 = kernel32("CreateSymbolicLinkW");
        // SAFETY: two NUL-terminated paths.
        unsafe { function(wide(at).as_ptr(), wide(own).as_ptr(), 0) != 0 }
    };
    let one = |name: &str, path: &str| {
        let function: unsafe extern "win64" fn(*const u16, *const c_void) -> i32 = kernel32(name);
        // SAFETY: a NUL-terminated path, and null attributes where there are any.
        unsafe { function(wide(path).as_ptr(), null()) != 0 }
    };
    let crt_one = |name: &str, path: &str| {
        let function: OnPath = crt(name);
        // SAFETY: a NUL-terminated path.
        unsafe { function(wide(path).as_ptr()) == 0 }
    };
    let open = |path: &str, access: u32, disposition: u32, flags: u32| {
        // SAFETY: a NUL-terminated path.
        let handle = unsafe { create(wide(path).as_ptr(), access, 7, null(), disposition, flags, null()) };
        // SAFETY: open, and not used again.
        handle != INVALID_HANDLE && unsafe { close(handle) } != 0
    };
    let new = |name: &str| format!(r"{into}\{name}");
    let stream = |path: &str, mode: &str| {
        let open: unsafe extern "win64" fn(*const u16, *const u16) -> *mut c_void = crt("_wfopen");
        let close: unsafe extern "win64" fn(*mut c_void) -> i32 = crt("fclose");
        // SAFETY: two NUL-terminated strings, and a stream that isn't used again.
        unsafe {
            let stream = open(wide(path).as_ptr(), wide(mode).as_ptr());
            !stream.is_null() && close(stream) == 0
        }
    };
    let descriptor = |path: &str, flags: i32| {
        let open: unsafe extern "win64" fn(*const u16, i32, i32) -> i32 = crt("_wopen");
        // SAFETY: a NUL-terminated path; the descriptor is the host's.
        unsafe {
            let fd = open(wide(path).as_ptr(), 0x8000 | flags, 0x80);
            fd >= 0 && libc::close(fd) == 0
        }
    };
    let times = {
        // SAFETY: a NUL-terminated path, times on the stack.
        unsafe {
            let handle = create(wide(file).as_ptr(), READ, 7, null(), 3, 0, null());
            assert_ne!(handle, INVALID_HANDLE, "reading is allowed");
            let done = set_time(handle, null(), null(), &133_000_000_000_000_000) != 0;
            close(handle);
            done
        }
    };
    let by_handle = {
        const DISPOSITION: i32 = 4;
        let set: unsafe extern "win64" fn(*mut c_void, i32, *const u8, u32) -> i32 = kernel32("SetFileInformationByHandle");
        // SAFETY: a NUL-terminated path, and a flag of one byte. The deletion is taken back before the handle closes.
        unsafe {
            let handle = create(wide(file).as_ptr(), READ, 7, null(), 3, 0, null());
            assert_ne!(handle, INVALID_HANDLE, "reading is allowed");
            let done = set(handle, DISPOSITION, &1, 1) != 0;
            set(handle, DISPOSITION, &0, 1);
            close(handle);
            done
        }
    };
    vec![
        ("delete by handle", by_handle),
        ("set times", times),
        ("write", open(file, WRITE, 3, 0)),
        ("read and write", open(file, READ | WRITE, 4, 0)),
        ("create always", open(file, READ, 2, 0)),
        ("truncate", open(file, WRITE, 5, 0)),
        ("create new", open(&new("a"), READ, 1, 0)),
        ("open always", open(&new("b"), READ, 4, 0)),
        // SAFETY: a NUL-terminated path.
        ("read only", unsafe { attributes(wide(file).as_ptr(), 1) != 0 }),
        // SAFETY: as above.
        ("writable", unsafe { attributes(wide(file).as_ptr(), 0x80) != 0 }),
        ("make folder", one("CreateDirectoryW", &new("c"))),
        ("remove folder", one("RemoveDirectoryW", folder)),
        ("copy over", copy(file)),
        ("copy in", copy(&new("d"))),
        ("hard link", two("CreateHardLinkW", &format!("{own}.link-{}", into.len()), file, 0)),
        ("symbolic link", link(&new("e"))),
        ("stream w", stream(&new("f"), "wb")),
        ("stream r+", stream(file, "r+b")),
        ("stream a", stream(file, "ab")),
        ("descriptor", descriptor(file, 1)),
        ("new descriptor", descriptor(&new("g"), 0x100)),
        ("rename in", crt_two("_wrename", own, &new("h"))),
        ("rename out", crt_two("_wrename", &new("h"), own)),
        ("move in", two("MoveFileExW", own, &new("i"), 3)),
        ("move out", two("MoveFileExW", &new("i"), own, 3)),
        ("crt remove folder", crt_one("_wrmdir", &new("c"))),
        ("crt remove", crt_one("_wremove", &new("a"))),
        ("delete", one("DeleteFileW", &new("b"))),
        ("delete on close", open(file, READ, 3, DELETE_ON_CLOSE)),
    ]
}

fn crt_two(name: &str, from: &str, to: &str) -> bool {
    let function: unsafe extern "win64" fn(*const u16, *const u16) -> i32 = crt(name);
    // SAFETY: two NUL-terminated paths.
    unsafe { function(wide(from).as_ptr(), wide(to).as_ptr()) == 0 }
}

#[test]
fn nothing_outside_the_folders_changes() {
    let root = std::env::temp_dir().join(format!("yeet-only-{}", std::process::id()));
    for folder in ["data/empty", "title/empty"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    let root = root.canonicalize().unwrap();
    for file in ["data/file", "data/own", "title/file"] {
        std::fs::write(root.join(file), file).unwrap();
    }
    for name in ["file", "empty"] {
        std::os::unix::fs::symlink(root.join("title").join(name), root.join("data").join(format!("linked-{name}"))).unwrap();
    }
    let (data, title) = (root.join("data"), root.join("title"));
    let path = |path: &str| host_to_win_path(&root.join(path));
    assert!(write_only_in(std::slice::from_ref(&data), &[]).unwrap());
    assert!(!write_only_in(&[], &[]).unwrap(), "once");

    let before = state(&title);
    let own = path("data/own");
    for (what, done) in changes(&path("title/file"), &path("title/empty"), &path("title"), &own) {
        assert!(!done, "{what} in the title's folder");
    }
    // The same by a link in the data folder. Deleting the link itself is allowed, and only that.
    for (what, done) in changes(&path("data/linked-file"), &path("title/empty"), &path("data/linked-empty"), &own) {
        assert_eq!(done, what == "delete on close", "{what} by a link");
    }
    assert!(state(&title) == before);
    assert!(!root.join("data/linked-file").exists());

    // The last refusal's error is Windows'.
    let delete: unsafe extern "win64" fn(*const u16) -> i32 = kernel32("DeleteFileW");
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { delete(wide(&path("title/file")).as_ptr()) }, 0);
    assert_eq!(yeet_loader::thread::last_error(), ACCESS_DENIED);
    // A folder that is there is not a refusal, wherever it is.
    let make: unsafe extern "win64" fn(*const u16, *const c_void) -> i32 = kernel32("CreateDirectoryW");
    for there in ["title", "title/empty", "data"] {
        // SAFETY: a NUL-terminated path and no attributes.
        assert_eq!(unsafe { make(wide(&path(there)).as_ptr(), null()) }, 0);
        assert_eq!(yeet_loader::thread::last_error(), ALREADY_EXISTS, "{there}");
    }

    for (what, done) in changes(&path("data/file"), &path("data/empty"), &path("data"), &own) {
        assert!(done, "{what} in the data folder");
    }
    assert!(root.join("data/own").is_file() && !root.join("data/file").exists());
    std::fs::remove_dir_all(&root).unwrap();
}
