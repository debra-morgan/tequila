//! The current folder and full paths.
//!
//! There is no Windows folder: asking for it fails.

use std::ptr::null_mut;

use crate::files::host_to_win_path;
use crate::text::{read_lossy, write_text};
use crate::winerror::*;
use crate::{fail, guard, require};

fn current_folder() -> Result<String, u32> {
    let folder = std::env::current_dir().map_err(|e| crate::io_error_to_win32(&e))?;
    Ok(host_to_win_path(&folder))
}

/// # Safety
/// `buf` is null or has room for `size` units.
unsafe extern "win64" fn GetCurrentDirectoryW(size: u32, buf: *mut u16) -> u32 {
    // SAFETY: the caller's promise.
    guard(0, || Ok(unsafe { write_text(&current_folder()?, buf, size) }))
}

extern "win64" fn GetWindowsDirectoryW(_buf: *mut u16, _size: u32) -> u32 {
    fail(ERROR_PATH_NOT_FOUND, 0)
}

extern "win64" fn GetSystemDirectoryW(_buf: *mut u16, _size: u32) -> u32 {
    fail(ERROR_PATH_NOT_FOUND, 0)
}

/// `path` from the root of its drive or share, without `.` and `..`; the disk is not looked at.
/// A `\\?\` path stays as it is.
fn full_path(path: &str, current: impl FnOnce() -> Result<String, u32>) -> Result<String, u32> {
    require(!path.is_empty(), ERROR_INVALID_NAME)?;
    if path.starts_with(r"\\?\") {
        return Ok(path.to_owned());
    }
    let path = path.replace('/', "\\");
    let letter = |path: &str| path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic();
    let (root, rest) = if let Some(share) = path.strip_prefix(r"\\") {
        // The root is the server and its share.
        let end = share.match_indices('\\').nth(1).map_or(share.len(), |(at, _)| at);
        (format!(r"\\{}", share[..end].trim_end_matches('\\')), share[end..].to_owned())
    } else if letter(&path) && path[2..].starts_with('\\') {
        (path[..2].to_owned(), path[2..].to_owned())
    } else {
        let current = current()?;
        if path.starts_with('\\') {
            (current[..2].to_owned(), path)
        } else if letter(&path) {
            // Relative to the drive's own folder: known for the current drive alone.
            let base = if current[..2].eq_ignore_ascii_case(&path[..2]) { &current[2..] } else { "" };
            (path[..2].to_owned(), format!("{base}\\{}", &path[2..]))
        } else {
            (current[..2].to_owned(), format!("{}\\{path}", &current[2..]))
        }
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            // Windows drops the dots and spaces a name ends with.
            part => parts.push(part.trim_end_matches(['.', ' '])),
        }
    }
    let end = if rest.ends_with('\\') && !parts.is_empty() { "\\" } else { "" };
    Ok(format!("{root}\\{}{end}", parts.join("\\")))
}

/// # Safety
/// `path` is null or NUL-terminated; `buf` is null or has room for `size` units; `name` is null or
/// writable.
unsafe extern "win64" fn GetFullPathNameW(path: *const u16, size: u32, buf: *mut u16, name: *mut *mut u16) -> u32 {
    guard(0, || {
        // SAFETY: the caller's promise.
        let path = unsafe { read_lossy(path) }.ok_or(ERROR_INVALID_NAME)?;
        let full = full_path(&path, current_folder)?;
        // SAFETY: the caller's promise.
        let len = unsafe { write_text(&full, buf, size) };
        let written = !buf.is_null() && len < size;
        let at = full.rfind('\\').map_or(0, |at| at + 1);
        let last = if written && at < full.len() {
            // SAFETY: inside the text just written.
            unsafe { buf.add(full[..at].encode_utf16().count()) }
        } else {
            null_mut()
        };
        // SAFETY: the caller's promise.
        unsafe { crate::put(name, last) };
        Ok(len)
    })
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        GetCurrentDirectoryW, GetWindowsDirectoryW, GetSystemDirectoryW, GetFullPathNameW,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn full_paths_without_the_disk() {
        let full = |path: &str| full_path(path, || Ok(r"Z:\run\here".to_owned()));
        for (path, expected) in [
            (r"C:\a\.\b\..\c.txt", r"C:\a\c.txt"),
            (r"C:\..\..\a", r"C:\a"),
            ("C:/a//b/", r"C:\a\b\"),
            (r"C:\", r"C:\"),
            (r"\x", r"Z:\x"),
            ("x. ", r"Z:\run\here\x"),
            (r"..\x", r"Z:\run\x"),
            (r"z:x", r"z:\run\here\x"),
            (r"D:x", r"D:\x"),
            (r"\\server\share\a\..\..\b", r"\\server\share\b"),
            (r"\\?\C:\a\..", r"\\?\C:\a\.."),
        ] {
            assert_eq!(full(path).as_deref(), Ok(expected), "{path}");
        }
        assert_eq!(full(""), Err(ERROR_INVALID_NAME));

        let mut out = [0u16; 64];
        let mut name = null_mut();
        let path = wide(r"C:\a\b.txt");
        // SAFETY: a NUL-terminated path, a buffer of the size given and a local.
        unsafe {
            assert_eq!(GetFullPathNameW(path.as_ptr(), 64, out.as_mut_ptr(), &mut name), 10);
            assert_eq!(read_lossy(name.cast_const()).as_deref(), Some("b.txt"));
            assert_eq!(GetFullPathNameW(path.as_ptr(), 10, out.as_mut_ptr(), &mut name), 11);
            assert!(name.is_null());
        }
    }
}
