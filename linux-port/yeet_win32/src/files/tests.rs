use std::ptr::{null, null_mut};

use super::host::{calls, errno, fail_with, set_errno};
use super::*;
use crate::sys::{last_error, set_last_error, wide_nul, wide_to_string};

fn translated(title: &str) -> Result<String, u32> {
    let mut out = NO_PATH;
    let title = wide_nul(title);
    // SAFETY: NUL-terminated, as is the result.
    unsafe { host_path(title.as_ptr(), &mut out).map(|host| wide_to_string(host).unwrap()) }
}

#[test]
fn console_drives_and_relative_paths_reach_their_folders() {
    for (title, host) in [
        (r"g:\common\a.dat", r"C:\title\common\a.dat"),
        ("G:/a/b", r"C:\title\a\b"),
        (r"\\?\T:\x.log", r"C:\temp\x.log"),
        (r"common\a.dat", r"C:\title\common\a.dat"),
        ("x", r"C:\title\x"),
        // Not ours.
        (r"C:\users\x", r"C:\users\x"),
        (r"\rooted", r"\rooted"),
        (r"\\server\share", r"\\server\share"),
        (r"\\.\pipe\x", r"\\.\pipe\x"),
        ("C:x", "C:x"),
        ("", ""),
    ] {
        assert_eq!(translated(title).as_deref(), Ok(host), "{title}");
    }
}

#[test]
fn a_console_drive_never_reaches_the_users_own() {
    for title in [r"R:\cd", "r:", r"\\?\R:\cd", r"\\.\r:\cd", r"\??\R:\cd", r"g:\..\..\x", r"\\?\t:\..\x"] {
        assert_eq!(translated(title), Err(ERROR_PATH_NOT_FOUND), "{title}");
    }
}

#[test]
fn a_path_has_to_fit() {
    let longest = format!(r"C:\{}", "a".repeat(PATH_CAP - 4));
    assert_eq!(translated(&longest), Ok(longest.clone()));
    assert_eq!(translated(&(longest + "a")), Err(ERROR_FILENAME_EXCED_RANGE));
    // Relative, with "G:\" in front.
    assert_eq!(translated(&"a".repeat(PATH_CAP - 3)), Err(ERROR_FILENAME_EXCED_RANGE));
}

#[test]
fn every_win32_call_gets_the_host_path_and_the_titles_arguments() {
    let (a, b) = (wide_nul(r"g:\a"), wide_nul(r"t:\b"));
    let (a, b) = (a.as_ptr(), b.as_ptr());
    let p = |n: usize| n as *mut c_void;
    // SAFETY: the paths are NUL-terminated; the stand-ins only print the other pointers.
    unsafe {
        assert_eq!(PC_CreateFileW(a, 0xc000_0000, 3, p(1), 2, 0x80, p(5)), p(0x40));
        assert_eq!(PC_DeleteFileW(a), 1);
        assert_eq!(PC_MoveFileExW(a, b, 3), 1);
        assert_eq!(PC_MoveFileExW(a, null(), 4), 1);
        assert_eq!(PC_RemoveDirectoryW(a), 1);
        assert_eq!(PC_CreateDirectoryW(a, p(1)), 1);
        assert_eq!(PC_GetDiskFreeSpaceExW(a, p(1).cast(), p(2).cast(), p(3).cast()), 1);
        assert_eq!(PC_GetFileAttributesW(a), 0x20);
        assert_eq!(PC_GetFileAttributesA(c"g:/a".as_ptr()), 0x20);
        assert_eq!(PC_GetFileAttributesExW(a, 7, p(1)), 1);
        assert_eq!(PC_SetFileAttributesW(a, 0x21), 1);
        assert_eq!(PC_FindFirstFileW(wide_nul(r"g:\d\*").as_ptr(), p(1)), p(0x40));
        assert_eq!(PC_GetFileAttributesW(null()), 0x20);
    }
    assert_eq!(
        calls(),
        [
            r"CreateFileW C:\title\a 0xc0000000 3 0x1 2 0x80 0x5",
            r"DeleteFileW C:\title\a",
            r"MoveFileExW C:\title\a C:\temp\b 3",
            r"MoveFileExW C:\title\a null 4",
            r"RemoveDirectoryW C:\title\a",
            r"CreateDirectoryW C:\title\a 0x1",
            r"GetDiskFreeSpaceExW C:\title\a 0x1 0x2 0x3",
            r"GetFileAttributesW C:\title\a",
            r"GetFileAttributesW C:\title\a",
            r"GetFileAttributesExW C:\title\a 7 0x1",
            r"SetFileAttributesW C:\title\a 0x21",
            r"FindFirstFileW C:\title\d\* 0x1",
            r"GetFileAttributesW null",
        ]
    );
}

#[test]
fn every_crt_call_gets_the_host_path_wide() {
    let (a, mode) = (wide_nul(r"t:\a"), wide_nul("w"));
    // SAFETY: NUL-terminated strings; the stand-in only prints `out`.
    unsafe {
        assert!(!PC__wfopen(a.as_ptr(), mode.as_ptr()).is_null());
        assert!(!PC_fopen(c"t:/a".as_ptr(), c"r+b".as_ptr()).is_null());
        // Not on a console drive; UTF-8, then not UTF-8.
        assert!(!PC_fopen(c"C:\\\u{e9}".as_ptr(), c"rb".as_ptr()).is_null());
        assert!(!PC_fopen(c"C:\\\xe9".as_ptr(), c"rb".as_ptr()).is_null());
        assert!(!PC_fopen(null(), null()).is_null());
        assert_eq!(PC_remove(c"t:\\a".as_ptr()), 0);
        assert_eq!(PC__wstat64(a.as_ptr(), 1 as *mut c_void), 0);
    }
    assert_eq!(
        calls(),
        [
            r"_wfopen C:\temp\a w",
            r"_wfopen C:\temp\a r+b",
            "_wfopen C:\\\u{e9} rb",
            "_wfopen C:\\\u{e9} rb",
            "_wfopen null null",
            r"_wremove C:\temp\a",
            r"_wstat64 C:\temp\a 0x1",
        ]
    );
}

#[test]
fn a_failed_call_keeps_its_error() {
    const ERROR_SHARING_VIOLATION: u32 = 32;
    let a = wide_nul(r"g:\a");
    fail_with(ERROR_SHARING_VIOLATION);
    // SAFETY: NUL-terminated strings, and nulls the stand-ins take.
    unsafe {
        assert_eq!(PC_CreateFileW(a.as_ptr(), 0, 0, null_mut(), 3, 0, null_mut()), INVALID_HANDLE_VALUE);
        assert_eq!(last_error(), ERROR_SHARING_VIOLATION);
        assert_eq!(PC_GetFileAttributesW(a.as_ptr()), INVALID_FILE_ATTRIBUTES);
        fail_with(13);
        assert!(PC_fopen(c"g:/a".as_ptr(), c"rb".as_ptr()).is_null());
        assert_eq!(errno(), 13);
        assert_eq!(PC_remove(c"g:/a".as_ptr()), -1);
    }
}

#[test]
fn a_refused_path_never_reaches_the_host() {
    let (good, no_drive) = (wide_nul(r"g:\a"), wide_nul(r"R:\cd"));
    let long = std::ffi::CString::new("a".repeat(PATH_CAP)).unwrap();
    // SAFETY: NUL-terminated strings, and nulls the calls take.
    unsafe {
        assert_eq!(PC_DeleteFileW(no_drive.as_ptr()), FALSE);
        assert_eq!(last_error(), ERROR_PATH_NOT_FOUND);
        set_last_error(0);
        assert_eq!(PC_MoveFileExW(good.as_ptr(), no_drive.as_ptr(), 3), FALSE);
        assert_eq!(last_error(), ERROR_PATH_NOT_FOUND);
        assert_eq!(PC_GetFileAttributesA(long.as_ptr()), INVALID_FILE_ATTRIBUTES);
        assert_eq!(last_error(), ERROR_FILENAME_EXCED_RANGE);
        assert_eq!(PC_remove(long.as_ptr()), -1);
        assert_eq!(errno(), ENAMETOOLONG);
        set_errno(0);
        assert!(PC__wfopen(no_drive.as_ptr(), good.as_ptr()).is_null());
        assert_eq!(errno(), ENOENT);
    }
    assert!(calls().is_empty());
}
