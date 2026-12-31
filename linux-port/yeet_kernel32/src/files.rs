//! Files and folders by Windows path: drives, any letter case, attributes, times, searches.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/fs.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString, c_void};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};

use yeet_loader::thread::{last_error, set_last_error};

use crate::sync::{BOOL, HANDLE};
use crate::text::{Text, read_text, write_text};
use crate::time::FILETIME;
use crate::winerror::*;
use crate::writes::{may_change_entry, may_write};
use crate::{fail, put};

mod by_handle;
mod ports;
mod readers;

use by_handle::*;
use ports::*;

const INVALID_HANDLE_VALUE: HANDLE = usize::MAX as HANDLE;
const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
const INVALID_SET_FILE_POINTER: u32 = u32::MAX;
const MAX_PATH: usize = 260;

const STATUS_SUCCESS: usize = 0;
const STATUS_END_OF_FILE: usize = 0xC000_0011;
const STATUS_PENDING: usize = 0x103;
const STATUS_UNSUCCESSFUL: usize = 0xC000_0001;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const GENERIC_ALL: u32 = 0x1000_0000;
const FILE_READ_DATA: u32 = 0x0001;
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_APPEND_DATA: u32 = 0x0004;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
const DELETE: u32 = 0x0001_0000;

const CREATE_NEW: u32 = 1;
const CREATE_ALWAYS: u32 = 2;
const OPEN_EXISTING: u32 = 3;
const OPEN_ALWAYS: u32 = 4;
const TRUNCATE_EXISTING: u32 = 5;

const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

const FILE_BEGIN: u32 = 0;
const FILE_CURRENT: u32 = 1;
const FILE_END: u32 = 2;

const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
const MOVEFILE_COPY_ALLOWED: u32 = 0x0000_0002;

const COPY_FILE_FAIL_IF_EXISTS: u32 = 0x0000_0001;

const GET_FILE_EX_INFO_STANDARD: i32 = 0;

const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WIN32_FILE_ATTRIBUTE_DATA {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BY_HANDLE_FILE_INFORMATION {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub dwVolumeSerialNumber: u32,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub nNumberOfLinks: u32,
    pub nFileIndexHigh: u32,
    pub nFileIndexLow: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WIN32_FIND_DATA<T> {
    pub dwFileAttributes: u32,
    pub ftCreationTime: FILETIME,
    pub ftLastAccessTime: FILETIME,
    pub ftLastWriteTime: FILETIME,
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub dwReserved0: u32,
    pub dwReserved1: u32,
    pub cFileName: [T; MAX_PATH],
    pub cAlternateFileName: [T; 14],
}

pub type WIN32_FIND_DATAW = WIN32_FIND_DATA<u16>;

pub type WIN32_FIND_DATAA = WIN32_FIND_DATA<u8>;

impl<T: Copy + Default> Default for WIN32_FIND_DATA<T> {
    fn default() -> Self {
        Self {
            dwFileAttributes: 0,
            ftCreationTime: FILETIME::default(),
            ftLastAccessTime: FILETIME::default(),
            ftLastWriteTime: FILETIME::default(),
            nFileSizeHigh: 0,
            nFileSizeLow: 0,
            dwReserved0: 0,
            dwReserved1: 0,
            cFileName: [T::default(); MAX_PATH],
            cAlternateFileName: [T::default(); 14],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OVERLAPPED_0_0 {
    pub Offset: u32,
    pub OffsetHigh: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union OVERLAPPED_0 {
    pub Anonymous: OVERLAPPED_0_0,
    pub Pointer: *mut c_void,
}

#[cfg(test)]
impl Default for OVERLAPPED_0 {
    fn default() -> Self {
        Self { Anonymous: OVERLAPPED_0_0::default() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OVERLAPPED {
    pub Internal: usize,
    pub InternalHigh: usize,
    pub Anonymous: OVERLAPPED_0,
    pub hEvent: HANDLE,
}

#[cfg(test)]
impl Default for OVERLAPPED {
    fn default() -> Self {
        Self { Internal: 0, InternalHigh: 0, Anonymous: OVERLAPPED_0::default(), hEvent: std::ptr::null_mut() }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CREATEFILE2_EXTENDED_PARAMETERS {
    pub dwSize: u32,
    pub dwFileAttributes: u32,
    pub dwFileFlags: u32,
    pub dwSecurityQosFlags: u32,
    pub lpSecurityAttributes: *mut c_void,
    pub hTemplateFile: HANDLE,
}

fn errno_to_win32(errno: i32) -> u32 {
    match errno {
        0 => ERROR_SUCCESS,
        libc::ENOENT => ERROR_FILE_NOT_FOUND,
        libc::ENOTDIR => ERROR_PATH_NOT_FOUND,
        libc::EACCES | libc::EPERM | libc::EROFS | libc::EISDIR => ERROR_ACCESS_DENIED,
        libc::EEXIST => ERROR_ALREADY_EXISTS,
        libc::EBADF => ERROR_INVALID_HANDLE,
        libc::ENOMEM => ERROR_NOT_ENOUGH_MEMORY,
        libc::EMFILE | libc::ENFILE => ERROR_TOO_MANY_OPEN_FILES,
        libc::EINVAL => ERROR_INVALID_PARAMETER,
        libc::ENOSPC | libc::EDQUOT => ERROR_DISK_FULL,
        libc::ENOTEMPTY => ERROR_DIR_NOT_EMPTY,
        libc::ENAMETOOLONG => ERROR_FILENAME_EXCED_RANGE,
        libc::ETIMEDOUT => ERROR_WAIT_TIMEOUT,
        _ => ERROR_INVALID_PARAMETER,
    }
}

fn win32<T>(result: io::Result<T>) -> Result<T, u32> {
    result.map_err(|error| io_error_to_win32(&error))
}

fn last_os_error() -> u32 {
    io_error_to_win32(&io::Error::last_os_error())
}

fn report<T>(result: Result<T, u32>, failed: T) -> T {
    set_last_error(result.as_ref().err().copied().unwrap_or(ERROR_SUCCESS));
    result.unwrap_or(failed)
}

fn succeeded(result: Result<(), u32>) -> BOOL {
    report(result.map(|()| 1), 0)
}

/// The Win32 code for an error of the host.
pub fn io_error_to_win32(error: &io::Error) -> u32 {
    if let Some(code) = error.raw_os_error() {
        return errno_to_win32(code);
    }
    match error.kind() {
        io::ErrorKind::NotFound => ERROR_FILE_NOT_FOUND,
        io::ErrorKind::PermissionDenied => ERROR_ACCESS_DENIED,
        io::ErrorKind::AlreadyExists => ERROR_ALREADY_EXISTS,
        io::ErrorKind::InvalidInput => ERROR_INVALID_PARAMETER,
        io::ErrorKind::TimedOut => ERROR_WAIT_TIMEOUT,
        io::ErrorKind::UnexpectedEof => ERROR_HANDLE_EOF,
        _ => ERROR_INVALID_PARAMETER,
    }
}

/// `Z:` defaults to `/` (matching Wine) unless remounted with [`mount_at`].
static DRIVES: LazyLock<Mutex<HashMap<char, PathBuf>>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    map.insert('Z', PathBuf::from("/"));
    Mutex::new(map)
});

fn drives() -> MutexGuard<'static, HashMap<char, PathBuf>> {
    DRIVES.lock().unwrap_or_else(|e| e.into_inner())
}

fn canonical_root(root: &Path) -> PathBuf {
    let base = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };
    let abs = std::path::absolute(base).unwrap_or_else(|_| base.to_owned());
    let bytes = abs.as_os_str().as_bytes();
    let mut end = bytes.len();
    while end > 1 && bytes[end - 1] == b'/' {
        end -= 1;
    }
    PathBuf::from(OsStr::from_bytes(&bytes[..end]))
}

pub fn mount(root: &Path) -> Option<char> {
    let root = canonical_root(root);
    let mut table = drives();
    if let Some((&letter, _)) = table.iter().find(|(_, r)| **r == root) {
        return Some(letter);
    }
    let letter = (b'D'..=b'Z')
        .rev()
        .map(char::from)
        .find(|l| !table.contains_key(l))?;
    table.insert(letter, root);
    Some(letter)
}

pub fn mount_at(letter: char, root: &Path) {
    let letter = letter.to_ascii_uppercase();
    if !letter.is_ascii_uppercase() {
        return;
    }
    let root = canonical_root(root);
    drives().insert(letter, root);
}

#[cfg(test)]
fn unmount(letter: char) -> Option<PathBuf> {
    drives().remove(&letter.to_ascii_uppercase())
}

fn drive_root(letter: char) -> Option<PathBuf> {
    drives().get(&letter.to_ascii_uppercase()).cloned()
}

const DIR_CACHE_CAP: usize = 4096;

struct CachedDir {
    /// Any lookup against a cached directory whose `mtime` still matches is
    /// authoritative for both positive hits and negative misses.
    mtime: (i64, i64),
    entries: HashMap<String, OsString>,
}

static DIR_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedDir>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn dir_cache() -> MutexGuard<'static, HashMap<PathBuf, CachedDir>> {
    DIR_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

fn dir_mtime(dir: &Path) -> Option<(i64, i64)> {
    let meta = std::fs::metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    Some((meta.mtime(), meta.mtime_nsec()))
}

fn lookup_dir_entry(dir: &Path, component: &str) -> Option<OsString> {
    let mtime = dir_mtime(dir)?;
    let key = component.to_lowercase();

    if let Some(cached) = dir_cache().get(dir)
        && cached.mtime == mtime
    {
        return cached.entries.get(&key).cloned();
    }

    // Scan outside the global cache mutex.
    let mut map = HashMap::new();
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_lowercase();
        map.entry(lower).or_insert(name);
    }
    let found = map.get(&key).cloned();
    // Re-read mtime after scanning so a concurrent mutation during `read_dir`
    // is not cached under a stale timestamp.
    if dir_mtime(dir).unwrap_or(mtime) == mtime {
        let mut cache = dir_cache();
        if cache.len() >= DIR_CACHE_CAP && !cache.contains_key(dir) {
            cache.clear();
        }
        cache.insert(
            dir.to_owned(),
            CachedDir {
                mtime,
                entries: map,
            },
        );
    }
    found
}

/// After a file was made or renamed on the host, so that its folder is read again.
pub fn invalidate_parent_cache(path: &Path) {
    if let Some(parent) = path.parent() {
        dir_cache().remove(parent);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveMode {
    /// To read what is there.
    Existing,
    /// Parent directories must exist (resolved case-insensitively); the final
    /// leaf resolves to an existing case-variant if present, else keeps the
    /// caller's casing.
    Create,
}

fn drive_letter(path: &str) -> Option<char> {
    match path.as_bytes() {
        [letter, b':', ..] if letter.is_ascii_alphabetic() => {
            Some(letter.to_ascii_uppercase().into())
        }
        _ => None,
    }
}

/// `..` stops at the root of a drive; a relative path can leave the current folder.
fn parse_win_path(raw: &str) -> Result<(PathBuf, Vec<String>), u32> {
    if raw.is_empty() {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    let s = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\??\"))
        .or_else(|| raw.strip_prefix(r"\\.\"))
        .unwrap_or(raw);

    let mut relative = false;
    let (mut anchor, tail) = if let Some(letter) = drive_letter(s) {
        (drive_root(letter).ok_or(ERROR_PATH_NOT_FOUND)?, &s[2..])
    } else if let Some(rest) = s.strip_prefix('/') {
        (PathBuf::from("/"), rest)
    } else if let Some(rest) = s.strip_prefix('\\') {
        (PathBuf::from("/"), rest)
    } else {
        let cwd = win32(std::env::current_dir())?;
        relative = true;
        (cwd, s)
    };

    let mut parts: Vec<String> = Vec::new();
    for seg in tail.split(['\\', '/']) {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() && relative {
                    anchor.pop();
                }
            }
            other => parts.push(other.to_owned()),
        }
    }
    Ok((anchor, parts))
}

fn joined(anchor: &Path, parts: &[String]) -> PathBuf {
    let mut path = anchor.to_owned();
    path.extend(parts);
    path
}

fn resolve_on_disk(anchor: PathBuf, parts: &[String], mode: ResolveMode) -> Result<PathBuf, u32> {
    if parts.is_empty() {
        return if anchor.exists() {
            Ok(anchor)
        } else {
            Err(ERROR_PATH_NOT_FOUND)
        };
    }

    let exact = joined(&anchor, parts);
    if exact.symlink_metadata().is_ok() {
        return Ok(exact);
    }
    let leaf = parts.len() - 1;
    match walk(anchor, parts) {
        Ok(path) => Ok(path),
        Err((mut cur, idx)) if idx == leaf && mode == ResolveMode::Create => {
            if !cur.is_dir() {
                return Err(ERROR_PATH_NOT_FOUND);
            }
            cur.push(&parts[idx]);
            Ok(cur)
        }
        // Missing intermediate component -> PATH_NOT_FOUND; missing leaf -> FILE_NOT_FOUND.
        Err((_, idx)) if idx < leaf => Err(ERROR_PATH_NOT_FOUND),
        Err(_) => Err(ERROR_FILE_NOT_FOUND),
    }
}

fn walk(mut cur: PathBuf, parts: &[String]) -> Result<PathBuf, (PathBuf, usize)> {
    for (idx, part) in parts.iter().enumerate() {
        let direct = cur.join(part);
        if direct.symlink_metadata().is_ok() {
            cur = direct;
        } else if let Some(actual) = lookup_dir_entry(&cur, part) {
            cur.push(actual);
        } else {
            return Err((cur, idx));
        }
    }
    Ok(cur)
}

/// The host's path for one of the title's, or a Win32 error.
pub fn resolve_path(win_path: &str, mode: ResolveMode) -> Result<PathBuf, u32> {
    let (anchor, parts) = parse_win_path(win_path)?;
    resolve_on_disk(anchor, &parts, mode)
}

fn lexical_path(raw: &str) -> Result<PathBuf, u32> {
    let (mut path, parts) = parse_win_path(raw)?;
    path.extend(parts);
    Ok(path)
}

pub fn host_to_win_path(path: &Path) -> String {
    let table = drives();
    let mut best: Option<(char, usize, &Path)> = None;
    for (&letter, root) in table.iter() {
        if let Ok(rel) = path.strip_prefix(root) {
            let root_len = root.as_os_str().as_bytes().len();
            if best.is_none_or(|(_, len, _)| root_len > len) {
                best = Some((letter, root_len, rel));
            }
        }
    }
    if let Some((letter, _, rel)) = best {
        let tail = rel.to_string_lossy().replace('/', "\\");
        if tail.is_empty() {
            format!("{letter}:\\")
        } else {
            format!("{letter}:\\{tail}")
        }
    } else {
        let s = path.to_string_lossy().replace('/', "\\");
        format!("Z:{s}")
    }
}

struct OpenFile {
    file: File,
    path: PathBuf,
    is_dir: bool,
    delete_on_close: AtomicBool,
    /// The completion port of its reads and writes, with the key it was given.
    port: OnceLock<(Arc<ports::Port>, usize)>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        if *self.delete_on_close.get_mut() {
            if self.is_dir {
                let _ = std::fs::remove_dir(&self.path);
            } else {
                let _ = std::fs::remove_file(&self.path);
            }
            invalidate_parent_cache(&self.path);
        }
    }
}

impl OpenFile {
    fn new(file: File, path: PathBuf, is_dir: bool, delete_on_close: bool) -> Self {
        Self { file, path, is_dir, delete_on_close: AtomicBool::new(delete_on_close), port: OnceLock::new() }
    }

    fn read(&self, buf: &mut [u8], offset: Option<u64>) -> Result<usize, u32> {
        loop {
            let read = match offset {
                Some(offset) => self.file.read_at(buf, offset),
                None => (&self.file).read(buf),
            };
            match read {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                read => return win32(read),
            }
        }
    }
}

struct FindEntry {
    name: OsString,
    meta: Metadata,
}

struct FindHandle {
    entries: Vec<FindEntry>,
    index: usize,
}

impl FindHandle {
    fn next<T: Text>(&mut self, out: &mut WIN32_FIND_DATA<T>) -> Result<(), u32> {
        let entry = self.entries.get(self.index).ok_or(ERROR_NO_MORE_FILES)?;
        fill_find_data(entry, out);
        self.index += 1;
        Ok(())
    }
}

fn register_handle<T: Send + Sync + 'static>(object: Arc<T>, failed: HANDLE) -> HANDLE {
    crate::sync::register_external_handle(object).unwrap_or_else(|| {
        set_last_error(ERROR_NOT_ENOUGH_MEMORY);
        failed
    })
}

/// A handle to a stream of the host's; `path` is what names it.
pub(crate) fn register_stream(file: File, path: PathBuf) -> HANDLE {
    register_handle(Arc::new(OpenFile::new(file, path, false, false)), std::ptr::null_mut())
}

fn get_file(handle: HANDLE) -> Option<Arc<OpenFile>> {
    crate::sync::lookup_external_handle::<OpenFile>(handle)
}

/// The file under `handle` to map, and its length.
pub(crate) fn shared_file(handle: HANDLE) -> Result<(File, u64), u32> {
    let file = win32(open_handle(handle)?.file.try_clone())?;
    let len = win32(file.metadata())?.len();
    Ok((file, len))
}

fn open_handle(handle: HANDLE) -> Result<Arc<OpenFile>, u32> {
    get_file(handle).ok_or(ERROR_INVALID_HANDLE)
}

/// [`open_handle`] for a call that changes the file or deletes it.
fn open_to_change(handle: HANDLE) -> Result<Arc<OpenFile>, u32> {
    let open = open_handle(handle)?;
    may_write(&open.path)?;
    may_change_entry(&open.path)?;
    Ok(open)
}

fn get_find(handle: HANDLE) -> Option<Arc<Mutex<FindHandle>>> {
    crate::sync::lookup_external_handle::<Mutex<FindHandle>>(handle)
}

fn unix_timespec_to_filetime(secs: i64, nsecs: i64) -> FILETIME {
    let ticks = secs
        .saturating_mul(10_000_000)
        .saturating_add(nsecs / 100)
        .saturating_add(FILETIME_UNIX_EPOCH as i64);
    FILETIME::from_ticks(ticks.max(0) as u64)
}

fn filetime_to_timespec(ft: FILETIME) -> libc::timespec {
    let ticks = ft.to_ticks();
    if ticks <= FILETIME_UNIX_EPOCH {
        return libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
    }
    let delta = ticks - FILETIME_UNIX_EPOCH;
    libc::timespec {
        tv_sec: (delta / 10_000_000) as libc::time_t,
        tv_nsec: ((delta % 10_000_000) * 100) as libc::c_long,
    }
}

fn metadata_attributes(meta: &Metadata, name: Option<&OsStr>) -> u32 {
    let mut attrs = 0u32;
    if meta.is_dir() {
        attrs |= FILE_ATTRIBUTE_DIRECTORY;
    }
    if meta.file_type().is_symlink() {
        attrs |= FILE_ATTRIBUTE_REPARSE_POINT;
    }
    if meta.permissions().readonly() && !meta.is_dir() {
        attrs |= FILE_ATTRIBUTE_READONLY;
    }
    if let Some(n) = name
        && n.as_bytes().starts_with(b".")
        && n != "."
        && n != ".."
    {
        attrs |= FILE_ATTRIBUTE_HIDDEN;
    }
    if attrs == 0 {
        attrs = FILE_ATTRIBUTE_NORMAL;
    }
    attrs
}

fn metadata_times(meta: &Metadata) -> (FILETIME, FILETIME, FILETIME) {
    let ctime = unix_timespec_to_filetime(meta.ctime(), meta.ctime_nsec());
    let atime = unix_timespec_to_filetime(meta.atime(), meta.atime_nsec());
    let mtime = unix_timespec_to_filetime(meta.mtime(), meta.mtime_nsec());
    (ctime, atime, mtime)
}

fn attribute_data(meta: &Metadata, name: Option<&OsStr>) -> WIN32_FILE_ATTRIBUTE_DATA {
    let (c, a, m) = metadata_times(meta);
    let size = if meta.is_dir() { 0 } else { meta.len() };
    WIN32_FILE_ATTRIBUTE_DATA {
        dwFileAttributes: metadata_attributes(meta, name),
        ftCreationTime: c,
        ftLastAccessTime: a,
        ftLastWriteTime: m,
        nFileSizeHigh: (size >> 32) as u32,
        nFileSizeLow: size as u32,
    }
}

fn fill_find_data<T: Text>(entry: &FindEntry, out: &mut WIN32_FIND_DATA<T>) {
    let data = attribute_data(&entry.meta, Some(&entry.name));
    *out = WIN32_FIND_DATA {
        dwFileAttributes: data.dwFileAttributes,
        ftCreationTime: data.ftCreationTime,
        ftLastAccessTime: data.ftLastAccessTime,
        ftLastWriteTime: data.ftLastWriteTime,
        nFileSizeHigh: data.nFileSizeHigh,
        nFileSizeLow: data.nFileSizeLow,
        ..WIN32_FIND_DATA::default()
    };
    let units = if size_of::<T>() == 1 {
        entry.name.as_bytes().iter().map(|&b| T::from_wide(b.into())).collect()
    } else {
        T::encode(&entry.name.to_string_lossy())
    };
    let count = units.len().min(MAX_PATH - 1);
    out.cFileName[..count].copy_from_slice(&units[..count]);
}

fn wildcard_matches(pattern: &str, name: &str) -> bool {
    if pattern == "*" || pattern == "*.*" {
        return true;
    }
    let pat: Vec<char> = pattern.to_lowercase().chars().collect();
    let txt: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    // Windows quirk: trailing `.*` matches a filename without an extension.
    while pi < pat.len() {
        if pat[pi] == '*' {
            pi += 1;
        } else if pat[pi] == '.' && pi + 1 < pat.len() && pat[pi + 1] == '*' && !txt.contains(&'.')
        {
            pi += 2;
        } else {
            break;
        }
    }
    pi == pat.len()
}

/// Note: Linux `open(2)` does not enforce Win32 `dwShareMode` sharing
/// conflicts, so `_dwShareMode` is intentionally ignored and
/// `ERROR_SHARING_VIOLATION` is not returned.
fn create_file_inner(path: &str, access: u32, disposition: u32, flags: u32) -> HANDLE {
    match open_file(path, access, disposition, flags) {
        Ok((open, code)) => {
            set_last_error(code);
            register_handle(Arc::new(open), INVALID_HANDLE_VALUE)
        }
        Err(code) => {
            set_last_error(code);
            INVALID_HANDLE_VALUE
        }
    }
}

fn open_file(
    path: &str,
    access: u32,
    disposition: u32,
    flags: u32,
) -> Result<(OpenFile, u32), u32> {
    let want_read = access & (GENERIC_READ | GENERIC_ALL | FILE_READ_DATA) != 0;
    let want_write = access
        & (GENERIC_WRITE
            | GENERIC_ALL
            | FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_ATTRIBUTES
            | DELETE)
        != 0;
    let want_append = access & FILE_APPEND_DATA != 0
        && access & (GENERIC_WRITE | GENERIC_ALL | FILE_WRITE_DATA) == 0;

    let mode = match disposition {
        CREATE_NEW | CREATE_ALWAYS | OPEN_ALWAYS => ResolveMode::Create,
        OPEN_EXISTING | TRUNCATE_EXISTING => ResolveMode::Existing,
        _ => return Err(ERROR_INVALID_PARAMETER),
    };
    let host = resolve_path(path, mode)?;
    let existed = host.symlink_metadata().is_ok();
    let is_dir = existed && host.is_dir();
    let writes = match disposition {
        CREATE_NEW => !existed,
        CREATE_ALWAYS | TRUNCATE_EXISTING => true,
        OPEN_ALWAYS => want_write || !existed,
        _ => want_write && !is_dir,
    };
    if writes {
        may_write(&host)?;
    }
    if flags & FILE_FLAG_DELETE_ON_CLOSE != 0 {
        may_change_entry(&host)?;
    }

    let mut opts = OpenOptions::new();
    let mut custom = 0;
    if is_dir {
        if flags & FILE_FLAG_BACKUP_SEMANTICS == 0
            || !matches!(disposition, OPEN_EXISTING | OPEN_ALWAYS)
        {
            return Err(ERROR_ACCESS_DENIED);
        }
        opts.read(true);
        custom |= libc::O_DIRECTORY;
    } else {
        // Attribute-only opens (access == 0) open read-only on Linux so fstat works.
        if want_write {
            opts.write(true).read(want_read);
            if want_append {
                // Not `append`, which std refuses together with `truncate`.
                custom |= libc::O_APPEND;
            }
        } else {
            opts.read(true);
        }
        match disposition {
            CREATE_NEW => {
                opts.create_new(true).write(true);
            }
            CREATE_ALWAYS => {
                opts.create(true).truncate(true).write(true);
            }
            OPEN_ALWAYS if want_write || !existed => {
                opts.create(true).write(true);
            }
            TRUNCATE_EXISTING if !want_write => return Err(ERROR_INVALID_PARAMETER),
            TRUNCATE_EXISTING => {
                opts.truncate(true);
            }
            _ => {}
        }
        if flags & FILE_FLAG_WRITE_THROUGH != 0 {
            custom |= libc::O_SYNC;
        }
    }
    opts.custom_flags(custom);

    let file = opts.open(&host).map_err(|e| {
        if disposition == CREATE_NEW && e.kind() == io::ErrorKind::AlreadyExists {
            ERROR_FILE_EXISTS
        } else {
            io_error_to_win32(&e)
        }
    })?;
    if !existed {
        invalidate_parent_cache(&host);
    }
    let code = if existed && matches!(disposition, CREATE_ALWAYS | OPEN_ALWAYS) {
        ERROR_ALREADY_EXISTS
    } else {
        ERROR_SUCCESS
    };
    let open = OpenFile::new(file, host, is_dir, flags & FILE_FLAG_DELETE_ON_CLOSE != 0);
    Ok((open, code))
}

macro_rules! path_pair {
    ($wide:ident, $ansi:ident $args:tt -> $result:ty $(, $failure:expr)? => $call:expr) => {
        path_pair!(@entry $wide, u16, $args -> $result $(, $failure)? => $call);
        path_pair!(@entry $ansi, u8, $args -> $result $(, $failure)? => $call);
    };
    (@entry $name:ident, $unit:ty,
        ($($path:ident),+ $(; $($arg:ident: $type:ty),+ $(,)?)?)
        -> $result:ty $(, $failure:expr)? => $call:expr
    ) => {
        /// # Safety
        /// Each path is null or NUL-terminated; other pointers are null or writable.
        pub unsafe extern "win64" fn $name($($path: *const $unit,)+ $($($arg: $type),+)?) -> $result {
            // SAFETY: each path is null or NUL-terminated, as Windows asks of the caller.
            let paths = ($(unsafe { read_text($path) },)+);
            path_pair!(@apply paths, ($($path),+) $(, $failure)? => $call)
        }
    };
    (@apply $paths:ident, ($($path:ident),+), $failure:expr => $call:expr) => {{
        let ($(Some($path),)+) = $paths else {
            return fail(ERROR_INVALID_PARAMETER, $failure);
        };
        $call
    }};
    (@apply $paths:ident, ($($path:ident),+) => $call:expr) => {{
        let ($($path,)+) = $paths;
        $call
    }};
}

path_pair!(CreateFileW, CreateFileA(path; access: u32, _share: u32, _security: *const c_void,
    disposition: u32, flags: u32, _template: HANDLE) -> HANDLE, INVALID_HANDLE_VALUE =>
    create_file_inner(&path, access, disposition, flags));

/// # Safety
/// `lpFileName` must be null or point to a NUL-terminated UTF-16 string;
/// `pCreateExParams` must be null or point to a readable
/// [`CREATEFILE2_EXTENDED_PARAMETERS`].
pub unsafe extern "win64" fn CreateFile2(
    lpFileName: *const u16,
    dwDesiredAccess: u32,
    _dwShareMode: u32,
    dwCreationDisposition: u32,
    pCreateExParams: *const CREATEFILE2_EXTENDED_PARAMETERS,
) -> HANDLE {
    // SAFETY: caller's promise.
    let Some(path) = (unsafe { read_text(lpFileName) }) else {
        return fail(ERROR_INVALID_PARAMETER, INVALID_HANDLE_VALUE);
    };
    let flags = if pCreateExParams.is_null() {
        0
    } else {
        // SAFETY: caller's promise.
        let p = unsafe { &*pCreateExParams };
        p.dwFileFlags | p.dwFileAttributes
    };
    create_file_inner(&path, dwDesiredAccess, dwCreationDisposition, flags)
}

fn overlapped_event(h_event: HANDLE) -> Option<HANDLE> {
    let raw = ((h_event as usize) & !1) as HANDLE;
    (!raw.is_null()).then_some(raw)
}

/// # Safety
/// `done` is null or writable.
unsafe fn start_transfer(done: *mut u32, buffer: *const c_void, len: u32) -> bool {
    // SAFETY: null or writable, the caller's promise.
    unsafe { put(done, 0) };
    let valid = !buffer.is_null() || len == 0;
    if !valid {
        set_last_error(ERROR_INVALID_PARAMETER);
    }
    valid
}

/// # Safety
/// `overlapped` is null or readable.
unsafe fn overlapped_offset(overlapped: *mut OVERLAPPED) -> Option<u64> {
    // SAFETY: null or readable, the caller's promise.
    let ov = unsafe { overlapped.as_ref() }?;
    if let Some(event) = overlapped_event(ov.hEvent) {
        let _ = crate::sync::ResetEvent(event);
    }
    // SAFETY: reading Offset/OffsetHigh fields of the union.
    let at = unsafe { ov.Anonymous.Anonymous };
    Some((u64::from(at.OffsetHigh) << 32) | u64::from(at.Offset))
}

/// # Safety
/// `overlapped` and `done` are null or writable.
unsafe fn transfer(
    handle: HANDLE,
    overlapped: *mut OVERLAPPED,
    done: *mut u32,
    ends: bool,
    op: impl FnOnce(&OpenFile, Option<u64>) -> Result<usize, u32>,
) -> BOOL {
    let open = get_file(handle);
    let result = match open.as_deref() {
        // SAFETY: the caller's promise about `overlapped`.
        Some(open) => op(open, unsafe { overlapped_offset(overlapped) }),
        None => Err(ERROR_INVALID_HANDLE),
    };
    let count = match result {
        Ok(count) => count,
        Err(code) => {
            return fail(code, 0);
        }
    };
    // SAFETY: null or writable, the caller's promise.
    unsafe { put(done, count as u32) };
    // SAFETY: null or writable, and this call's alone, the caller's promise.
    if let Some(ov) = unsafe { overlapped.as_mut() } {
        let eof = ends && count == 0;
        ov.Internal = if eof {
            STATUS_END_OF_FILE
        } else {
            STATUS_SUCCESS
        };
        ov.InternalHigh = count;
        if let Some(event) = overlapped_event(ov.hEvent) {
            let _ = crate::sync::SetEvent(event);
        }
        if eof {
            return fail(ERROR_HANDLE_EOF, 0);
        }
        // An event's low bit keeps the transfer off the port. Posted last: whoever takes it owns `ov` then.
        if (ov.hEvent.addr() & 1) == 0
            && let Some((port, key)) = open.as_ref().and_then(|open| open.port.get())
        {
            port.post(count as u32, *key, overlapped);
        }
    }
    set_last_error(ERROR_SUCCESS);
    1
}

/// # Safety
/// `lpBuffer` must be writable for `nNumberOfBytesToRead` bytes; non-null
/// `lpNumberOfBytesRead` and `lpOverlapped` must be valid writable pointers.
pub unsafe extern "win64" fn ReadFile(
    hFile: HANDLE,
    lpBuffer: *mut c_void,
    nNumberOfBytesToRead: u32,
    lpNumberOfBytesRead: *mut u32,
    lpOverlapped: *mut OVERLAPPED,
) -> BOOL {
    // SAFETY: the caller's promise.
    if !unsafe { start_transfer(lpNumberOfBytesRead, lpBuffer, nNumberOfBytesToRead) } {
        return 0;
    }
    let len = nNumberOfBytesToRead as usize;
    // An event's low bit keeps the read off the port, and then it is done here.
    // SAFETY: null or readable, the caller's promise.
    let on_port = len > 0 && unsafe { lpOverlapped.as_ref() }.is_some_and(|ov| (ov.hEvent.addr() & 1) == 0);
    if on_port
        && let Some(open) = get_file(hFile).filter(|open| open.port.get().is_some())
        // SAFETY: null or readable, as above.
        && let Some(offset) = unsafe { overlapped_offset(lpOverlapped) }
    {
        // SAFETY: the caller's promise, which for a pending read holds until its packet is taken.
        let read = unsafe { readers::read(&open, lpBuffer.cast(), len, offset, lpOverlapped) };
        let Some(count) = read else { return fail(ERROR_IO_PENDING, 0) };
        // SAFETY: the caller's promise.
        return unsafe { transfer(hFile, lpOverlapped, lpNumberOfBytesRead, true, |_, _| Ok(count)) };
    }
    // SAFETY: caller promises `lpBuffer` is writable for `len` bytes.
    let buf = if len == 0 {
        &mut [][..]
    } else {
        // SAFETY: not null for a length; the caller's promise.
        unsafe { std::slice::from_raw_parts_mut(lpBuffer.cast::<u8>(), len) }
    };
    let read = |open: &OpenFile, offset| open.read(buf, offset);
    // SAFETY: the caller's promise.
    unsafe { transfer(hFile, lpOverlapped, lpNumberOfBytesRead, len > 0, read) }
}

/// # Safety
/// `lpBuffer` must be readable for `nNumberOfBytesToWrite` bytes; non-null
/// `lpNumberOfBytesWritten` and `lpOverlapped` must be valid writable pointers.
pub unsafe extern "win64" fn WriteFile(
    hFile: HANDLE,
    lpBuffer: *const c_void,
    nNumberOfBytesToWrite: u32,
    lpNumberOfBytesWritten: *mut u32,
    lpOverlapped: *mut OVERLAPPED,
) -> BOOL {
    // SAFETY: the caller's promise.
    if !unsafe { start_transfer(lpNumberOfBytesWritten, lpBuffer, nNumberOfBytesToWrite) } {
        return 0;
    }
    let len = nNumberOfBytesToWrite as usize;
    // SAFETY: caller promises `lpBuffer` is readable for `len` bytes.
    let buf = if len == 0 {
        &[][..]
    } else {
        // SAFETY: not null for a length; the caller's promise.
        unsafe { std::slice::from_raw_parts(lpBuffer.cast::<u8>(), len) }
    };
    let write = |open: &OpenFile, offset| match offset {
        // Win32 convention: Offset == 0xFFFF_FFFF_FFFF_FFFF appends to EOF.
        Some(u64::MAX) => {
            let end = win32(open.file.metadata())?.len();
            win32(open.file.write_at(buf, end))
        }
        Some(offset) => win32(open.file.write_at(buf, offset)),
        None => win32((&open.file).write(buf)),
    };
    // SAFETY: the caller's promise.
    unsafe { transfer(hFile, lpOverlapped, lpNumberOfBytesWritten, false, write) }
}

/// # Safety
/// Non-null `lpNewFilePointer` must be writable.
pub unsafe extern "win64" fn SetFilePointerEx(
    hFile: HANDLE,
    liDistanceToMove: i64,
    lpNewFilePointer: *mut i64,
    dwMoveMethod: u32,
) -> BOOL {
    succeeded(open_handle(hFile).and_then(|open| {
        let seek = match dwMoveMethod {
            FILE_BEGIN if liDistanceToMove < 0 => return Err(ERROR_INVALID_PARAMETER),
            FILE_BEGIN => SeekFrom::Start(liDistanceToMove as u64),
            FILE_CURRENT => SeekFrom::Current(liDistanceToMove),
            FILE_END => SeekFrom::End(liDistanceToMove),
            _ => return Err(ERROR_INVALID_PARAMETER),
        };
        let pos = win32((&open.file).seek(seek))?;
        // SAFETY: caller's promise.
        unsafe { put(lpNewFilePointer, pos as i64) };
        Ok(())
    }))
}

/// # Safety
/// Non-null `lpDistanceToMoveHigh` must be readable and writable.
pub unsafe extern "win64" fn SetFilePointer(
    hFile: HANDLE,
    lDistanceToMove: i32,
    lpDistanceToMoveHigh: *mut i32,
    dwMoveMethod: u32,
) -> u32 {
    let dist = if lpDistanceToMoveHigh.is_null() {
        i64::from(lDistanceToMove)
    } else {
        // SAFETY: caller's promise.
        let hi = unsafe { *lpDistanceToMoveHigh };
        (i64::from(hi) << 32) | i64::from(lDistanceToMove as u32)
    };
    let mut new_pos = 0i64;
    // SAFETY: `new_pos` is a valid local pointer.
    if unsafe { SetFilePointerEx(hFile, dist, &mut new_pos, dwMoveMethod) } == 0 {
        return INVALID_SET_FILE_POINTER;
    }
    // SAFETY: caller's promise.
    unsafe { put(lpDistanceToMoveHigh, (new_pos >> 32) as i32) };
    new_pos as u32
}

fn handle_metadata(handle: HANDLE) -> Result<(Arc<OpenFile>, Metadata), u32> {
    let open = open_handle(handle)?;
    let meta = win32(open.file.metadata())?;
    Ok((open, meta))
}

/// # Safety
/// `lpFileSize` must be a valid writable pointer.
pub unsafe extern "win64" fn GetFileSizeEx(hFile: HANDLE, lpFileSize: *mut i64) -> BOOL {
    if lpFileSize.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: not null, so writable: the caller's promise.
    succeeded(handle_metadata(hFile).map(|(_, meta)| unsafe { *lpFileSize = meta.len() as i64 }))
}

/// # Safety
/// `hFile` must be a valid handle (or invalid, which returns 0).
pub unsafe extern "win64" fn FlushFileBuffers(hFile: HANDLE) -> BOOL {
    succeeded(open_handle(hFile).and_then(|open| win32(open.file.sync_all())))
}

/// # Safety
/// `hFile` must be a valid handle (or invalid, which returns 0).
pub unsafe extern "win64" fn SetEndOfFile(hFile: HANDLE) -> BOOL {
    succeeded(open_handle(hFile).and_then(|open| {
        let pos = win32((&open.file).stream_position())?;
        win32(open.file.set_len(pos))
    }))
}

fn file_kind(handle: HANDLE) -> Result<libc::mode_t, u32> {
    let open = open_handle(handle)?;
    let fd = open.file.as_raw_fd();
    // SAFETY: valid fd and zeroed stat buffer.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    // SAFETY: `open` keeps the fd open; `st` is a live local.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(last_os_error());
    }
    Ok(st.st_mode & libc::S_IFMT)
}

/// # Safety
/// Non-null output pointers must be writable.
pub unsafe extern "win64" fn GetFileTime(
    hFile: HANDLE,
    lpCreationTime: *mut FILETIME,
    lpLastAccessTime: *mut FILETIME,
    lpLastWriteTime: *mut FILETIME,
) -> BOOL {
    succeeded(handle_metadata(hFile).map(|(_, meta)| {
        let (c, a, m) = metadata_times(&meta);
        // SAFETY: caller's promise for each non-null pointer.
        unsafe {
            put(lpCreationTime, c);
            put(lpLastAccessTime, a);
            put(lpLastWriteTime, m);
        }
    }))
}

fn set_times(file: &File, times: [Option<FILETIME>; 2]) -> Result<(), u32> {
    let omit = libc::timespec {
        tv_sec: 0,
        tv_nsec: libc::UTIME_OMIT,
    };
    let times = times.map(|time| time.map_or(omit, filetime_to_timespec));
    // SAFETY: valid fd and 2-element timespec array.
    if unsafe { libc::futimens(file.as_raw_fd(), times.as_ptr()) } != 0 {
        return Err(last_os_error());
    }
    Ok(())
}

/// # Safety
/// Non-null timestamp pointers must be readable.
pub unsafe extern "win64" fn SetFileTime(
    hFile: HANDLE,
    _lpCreationTime: *const FILETIME,
    lpLastAccessTime: *const FILETIME,
    lpLastWriteTime: *const FILETIME,
) -> BOOL {
    succeeded(open_handle(hFile).and_then(|open| {
        // SAFETY: caller's promise for non-null pointers.
        let times = unsafe { [lpLastAccessTime.as_ref(), lpLastWriteTime.as_ref()] };
        may_write(&open.path)?;
        set_times(&open.file, times.map(|time| time.copied()))
    }))
}

/// # Safety
/// `lpFileInformation` must be a valid writable pointer.
pub unsafe extern "win64" fn GetFileInformationByHandle(
    hFile: HANDLE,
    lpFileInformation: *mut BY_HANDLE_FILE_INFORMATION,
) -> BOOL {
    if lpFileInformation.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    succeeded(handle_metadata(hFile).map(|(open, meta)| {
        let data = attribute_data(&meta, open.path.file_name());
        let ino = meta.ino();
        // SAFETY: caller's promise.
        unsafe {
            *lpFileInformation = BY_HANDLE_FILE_INFORMATION {
                dwFileAttributes: data.dwFileAttributes,
                ftCreationTime: data.ftCreationTime,
                ftLastAccessTime: data.ftLastAccessTime,
                ftLastWriteTime: data.ftLastWriteTime,
                dwVolumeSerialNumber: meta.dev() as u32,
                nFileSizeHigh: data.nFileSizeHigh,
                nFileSizeLow: data.nFileSizeLow,
                nNumberOfLinks: meta.nlink() as u32,
                nFileIndexHigh: (ino >> 32) as u32,
                nFileIndexLow: ino as u32,
            };
        }
    }))
}

fn change(path: &str, mode: ResolveMode, op: impl FnOnce(&Path) -> Result<(), u32>) -> BOOL {
    let changed = resolve_path(path, mode).and_then(|host| {
        may_change_entry(&host)?;
        op(&host)?;
        invalidate_parent_cache(&host);
        Ok(())
    });
    succeeded(changed)
}

path_pair!(DeleteFileW, DeleteFileA(path) -> BOOL, 0 =>
    change(&path, ResolveMode::Existing, |host| win32(std::fs::remove_file(host))));

path_pair!(CreateDirectoryW, CreateDirectoryA(path; _security: *const c_void) -> BOOL, 0 =>
    create_dir_inner(&path));

fn create_dir_inner(path: &str) -> BOOL {
    // One that is there is no refused write: who makes a path makes all its parts and goes on after this error.
    if resolve_path(path, ResolveMode::Create).is_ok_and(|host| host.symlink_metadata().is_ok()) {
        return fail(ERROR_ALREADY_EXISTS, 0);
    }
    change(path, ResolveMode::Create, |host| win32(std::fs::create_dir(host)))
}

fn remove_dir_inner(host: &Path) -> Result<(), u32> {
    win32(std::fs::remove_dir(host))?;
    dir_cache().remove(host);
    Ok(())
}

path_pair!(RemoveDirectoryW, RemoveDirectoryA(path) -> BOOL, 0 =>
    change(&path, ResolveMode::Existing, remove_dir_inner));

/// `mode` is what `op` does to `from`.
fn change_pair(
    from: &str,
    mode: ResolveMode,
    to: &str,
    op: impl FnOnce(&Path, &Path) -> Result<(), u32>,
) -> BOOL {
    match resolve_path(from, mode) {
        Ok(src) => change(to, ResolveMode::Create, |dst| op(&src, dst)),
        Err(code) => succeeded(Err(code)),
    }
}

fn move_file_inner(from: &str, to: &str, flags: u32) -> BOOL {
    change_pair(from, ResolveMode::Existing, to, |src, dst| {
        if flags & MOVEFILE_REPLACE_EXISTING == 0 && dst.symlink_metadata().is_ok() && src != dst {
            return Err(ERROR_ALREADY_EXISTS);
        }
        may_change_entry(src)?;
        match std::fs::rename(src, dst) {
            Err(e)
                if e.raw_os_error() == Some(libc::EXDEV) && flags & MOVEFILE_COPY_ALLOWED != 0 =>
            {
                may_write(dst)?;
                win32(std::fs::copy(src, dst))?;
                let _ = std::fs::remove_file(src);
            }
            result => win32(result)?,
        }
        invalidate_parent_cache(src);
        Ok(())
    })
}

path_pair!(MoveFileExW, MoveFileExA(from, to; flags: u32) -> BOOL, 0 => move_file_inner(&from, &to, flags));

fn copy_file_inner(from: &str, to: &str, fail_if_exists: bool) -> BOOL {
    change_pair(from, ResolveMode::Existing, to, |src, dst| {
        if fail_if_exists && dst.symlink_metadata().is_ok() {
            return Err(ERROR_FILE_EXISTS);
        }
        // A file onto itself (or a hard link of it): `std::fs::copy` would
        // truncate it first. Wine (`copy_file`) refuses it as a sharing violation.
        if let (Ok(s), Ok(d)) = (std::fs::metadata(src), std::fs::metadata(dst))
            && (s.dev(), s.ino()) == (d.dev(), d.ino())
        {
            return Err(ERROR_SHARING_VIOLATION);
        }
        may_write(dst)?;
        win32(std::fs::copy(src, dst)).map(drop)
    })
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct COPYFILE2_EXTENDED_PARAMETERS {
    pub dwSize: u32,
    pub dwCopyFlags: u32,
    pub pfCancel: *mut BOOL,
    pub pProgressRoutine: *const c_void,
    pub pvCallbackContext: *mut c_void,
}

impl Default for COPYFILE2_EXTENDED_PARAMETERS {
    fn default() -> Self {
        // SAFETY: plain integers and raw pointers; all-zero is valid.
        unsafe { core::mem::zeroed() }
    }
}

fn hresult_from_win32(code: u32) -> i32 {
    if code == 0 {
        0
    } else {
        ((code & 0xFFFF) | 0x8007_0000) as i32
    }
}

/// Native `CopyFile2`: [`CopyFileW`] with `COPY_FILE_FAIL_IF_EXISTS` from the
/// parameters, as an `HRESULT` (`S_OK`, or `HRESULT_FROM_WIN32` of the last
/// error). As Wine (`copy_file`), the progress routine is never called, the
/// cancel flag never read, and the other copy flags are ignored.
/// # Safety
/// `pwszExistingFileName` and `pwszNewFileName` must be null or NUL-terminated
/// UTF-16; `pExtendedParameters` null or readable.
pub unsafe extern "win64" fn CopyFile2(
    pwszExistingFileName: *const u16,
    pwszNewFileName: *const u16,
    pExtendedParameters: *const COPYFILE2_EXTENDED_PARAMETERS,
) -> i32 {
    let flags = if pExtendedParameters.is_null() {
        0
    } else {
        // SAFETY: caller's promise.
        unsafe { pExtendedParameters.read_unaligned() }.dwCopyFlags
    };
    // SAFETY: caller's promise.
    let (Some(from), Some(to)) = (unsafe { read_text(pwszExistingFileName) }, unsafe {
        read_text(pwszNewFileName)
    }) else {
        return fail(ERROR_INVALID_PARAMETER, hresult_from_win32(ERROR_INVALID_PARAMETER));
    };
    if copy_file_inner(&from, &to, flags & COPY_FILE_FAIL_IF_EXISTS != 0) != 0 {
        0
    } else {
        hresult_from_win32(last_error())
    }
}

/// A hard link to `lpExistingFileName` at `lpFileName`. Never replaces (`ERROR_ALREADY_EXISTS`, as Windows); a
/// directory cannot be linked (`ERROR_ACCESS_DENIED`). The security
/// attributes are ignored.
/// # Safety
/// `lpFileName` and `lpExistingFileName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn CreateHardLinkW(
    lpFileName: *const u16,
    lpExistingFileName: *const u16,
    _lpSecurityAttributes: *const c_void,
) -> BOOL {
    // SAFETY: caller's promise.
    let (Some(new), Some(existing)) = (unsafe { read_text(lpFileName) }, unsafe {
        read_text(lpExistingFileName)
    }) else {
        // Wine: a path that does not convert is `ERROR_PATH_NOT_FOUND`.
        return fail(ERROR_PATH_NOT_FOUND, 0);
    };
    change_pair(&existing, ResolveMode::Existing, &new, |src, dst| {
        may_write(src)?;
        win32(std::fs::hard_link(src, dst))
    })
}

/// Where a symbolic link to the Windows path `target` points on Linux: a
/// relative target stays relative (`\` made `/`), as Wine keeps it; an
/// absolute one is resolved, or, if it does not exist (Windows allows a
/// dangling link), mapped component by component without the lookup.
fn symlink_target(target: &str) -> Result<PathBuf, u32> {
    if drive_letter(target).is_none() && !target.starts_with(['\\', '/']) {
        return Ok(PathBuf::from(target.replace('\\', "/")));
    }
    if let Ok(path) = resolve_path(target, ResolveMode::Existing) {
        return Ok(path);
    }
    lexical_path(target)
}

/// Native `CreateSymbolicLinkW`: `symlink(2)` at `lpSymlinkFileName` to
/// `lpTargetFileName`. Returns a `BOOLEAN`. `SYMBOLIC_LINK_FLAG_DIRECTORY`
/// and `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE` are accepted (a Linux
/// link has no kind and needs no privilege); other flags are ignored, as
/// Wine does. An existing name is `ERROR_ALREADY_EXISTS`.
/// # Safety
/// `lpSymlinkFileName` and `lpTargetFileName` must be null or NUL-terminated
/// UTF-16.
pub unsafe extern "win64" fn CreateSymbolicLinkW(
    lpSymlinkFileName: *const u16,
    lpTargetFileName: *const u16,
    _dwFlags: u32,
) -> u8 {
    // SAFETY: caller's promise.
    let (Some(link), Some(target)) = (unsafe { read_text(lpSymlinkFileName) }, unsafe {
        read_text(lpTargetFileName)
    }) else {
        return fail(ERROR_PATH_NOT_FOUND, 0);
    };
    let linked = change(&link, ResolveMode::Create, |at| {
        win32(std::os::unix::fs::symlink(symlink_target(&target)?, at))
    });
    linked as u8
}

/// No pipe can be opened here ([`WaitNamedPipeW`]), so a handle to a file is `ERROR_INVALID_PARAMETER`
/// and any other `ERROR_INVALID_HANDLE`; a host's pipe opened by its path takes byte mode, waiting.
/// # Safety
/// `lpMode` must be null or readable.
pub unsafe extern "win64" fn SetNamedPipeHandleState(
    hNamedPipe: HANDLE,
    lpMode: *const u32,
    _lpMaxCollectionCount: *const u32,
    _lpCollectDataTimeout: *const u32,
) -> BOOL {
    // SAFETY: caller's promise.
    let mode = if lpMode.is_null() { 0 } else { unsafe { lpMode.read_unaligned() } };
    succeeded(file_kind(hNamedPipe).and_then(|kind| match kind {
        libc::S_IFIFO | libc::S_IFSOCK if mode == 0 => Ok(()),
        _ => Err(ERROR_INVALID_PARAMETER),
    }))
}

/// There is no `\\.\pipe` here: every pipe is `ERROR_FILE_NOT_FOUND`, as Windows says of one that
/// nobody made.
/// # Safety
/// `lpNamedPipeName` must be null or NUL-terminated UTF-16.
pub unsafe extern "win64" fn WaitNamedPipeW(lpNamedPipeName: *const u16, _nTimeOut: u32) -> BOOL {
    // SAFETY: caller's promise.
    let Some(name) = (unsafe { read_text(lpNamedPipeName) }) else {
        return fail(ERROR_PATH_NOT_FOUND, 0);
    };
    let lower = name.to_ascii_lowercase();
    let is_pipe = [r"\\.\pipe\", r"\\?\pipe\"]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    set_last_error(if is_pipe {
        ERROR_FILE_NOT_FOUND
    } else {
        ERROR_PATH_NOT_FOUND
    });
    0
}

fn host_metadata(path: &str) -> Result<(PathBuf, Metadata), u32> {
    let host = resolve_path(path, ResolveMode::Existing)?;
    let meta = win32(std::fs::metadata(&host))?;
    Ok((host, meta))
}

path_pair!(GetFileAttributesW, GetFileAttributesA(path) -> u32, INVALID_FILE_ATTRIBUTES => report(
    host_metadata(&path).map(|(host, meta)| metadata_attributes(&meta, host.file_name())),
    INVALID_FILE_ATTRIBUTES,
));

fn get_attrs_ex_inner(path: &str, level: i32, out: *mut WIN32_FILE_ATTRIBUTE_DATA) -> BOOL {
    if level != GET_FILE_EX_INFO_STANDARD || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let data = host_metadata(path).map(|(host, meta)| attribute_data(&meta, host.file_name()));
    // SAFETY: caller guarantees `out` is writable.
    succeeded(data.map(|data| unsafe { *out = data }))
}

path_pair!(GetFileAttributesExW, GetFileAttributesExA(path; level: i32, out: *mut c_void) -> BOOL, 0 =>
    get_attrs_ex_inner(&path, level, out.cast()));

fn set_attrs_inner(path: &str, attributes: u32) -> BOOL {
    succeeded(resolve_path(path, ResolveMode::Existing).and_then(|host| {
        let meta = win32(std::fs::metadata(&host))?;
        if meta.is_dir() {
            return Ok(());
        }
        may_write(&host)?;
        let mut perms = meta.permissions();
        let mode = perms.mode();
        let new_mode = if attributes & FILE_ATTRIBUTE_READONLY != 0 {
            mode & !0o222
        } else {
            mode | 0o200
        };
        perms.set_mode(new_mode);
        win32(std::fs::set_permissions(&host, perms))
    }))
}

path_pair!(SetFileAttributesW, SetFileAttributesA(path; attributes: u32) -> BOOL, 0 => set_attrs_inner(&path, attributes));

fn disk_space(dir: &Path) -> Result<(u64, u64, u64), u32> {
    let c_path = CString::new(dir.as_os_str().as_bytes()).ok().ok_or(ERROR_INVALID_NAME)?;
    // SAFETY: NUL-terminated path and zeroed `statvfs` struct.
    let mut vfs: libc::statvfs = unsafe { core::mem::zeroed() };
    // SAFETY: NUL-terminated; `vfs` is a live local.
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) } != 0 {
        return Err(last_os_error());
    }
    let frsize = if vfs.f_frsize > 0 {
        vfs.f_frsize
    } else {
        vfs.f_bsize
    };
    let avail = vfs.f_bavail.saturating_mul(frsize);
    let total = vfs.f_blocks.saturating_mul(frsize);
    let free = vfs.f_bfree.saturating_mul(frsize);
    Ok((avail, total, free))
}

fn disk_dir(path: Option<&str>) -> Result<PathBuf, u32> {
    match path {
        Some(path) => resolve_path(path, ResolveMode::Existing),
        None => win32(std::env::current_dir()),
    }
}

fn disk_free_ex_inner(
    path: Option<&str>,
    available: *mut u64,
    total: *mut u64,
    free: *mut u64,
) -> BOOL {
    let space = disk_dir(path).and_then(|dir| disk_space(&dir));
    // SAFETY: caller promises non-null output pointers are writable.
    succeeded(space.map(|(a, t, f)| unsafe {
        put(available, a);
        put(total, t);
        put(free, f);
    }))
}

path_pair!(GetDiskFreeSpaceExW, GetDiskFreeSpaceExA(path; available: *mut u64, total: *mut u64, free: *mut u64) -> BOOL =>
    disk_free_ex_inner(path.as_deref(), available, total, free));

/// # Safety
/// `lpBuffer` must be writable for `nBufferLength` UTF-16 code units.
pub unsafe extern "win64" fn GetTempPathW(nBufferLength: u32, lpBuffer: *mut u16) -> u32 {
    let path = if drive_root('T').is_some() {
        r"T:\".to_owned()
    } else {
        let mut s = host_to_win_path(&std::env::temp_dir());
        if !s.ends_with('\\') {
            s.push('\\');
        }
        s
    };
    set_last_error(ERROR_SUCCESS);
    // SAFETY: the caller's promise.
    unsafe { write_text(&path, lpBuffer, nBufferLength) }
}

fn start_find(pattern_path: &str) -> Result<FindHandle, u32> {
    let (anchor, parts) = parse_win_path(pattern_path)?;
    let Some((pattern, dir_parts)) = parts.split_last() else {
        return Err(ERROR_FILE_NOT_FOUND);
    };
    let dir = walk(anchor, dir_parts).map_err(|_| ERROR_PATH_NOT_FOUND)?;
    let mut entries = Vec::new();
    for de in win32(std::fs::read_dir(&dir))?.flatten() {
        let name = de.file_name();
        if !wildcard_matches(pattern, &name.to_string_lossy()) {
            continue;
        }
        // A link to a file is that file, with its size, as Wine shows it. One to a folder stays a link.
        let target = std::fs::metadata(de.path()).ok().filter(Metadata::is_file);
        if let Some(meta) = target.or_else(|| de.metadata().ok()) {
            entries.push(FindEntry { name, meta });
        }
    }
    if entries.is_empty() {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(FindHandle { entries, index: 0 })
}

/// # Safety
/// `name` is null or NUL-terminated; `data` is null or writable.
unsafe fn find_first<T: Text>(name: *const T, data: *mut WIN32_FIND_DATA<T>) -> HANDLE {
    let path = (!data.is_null())
        // SAFETY: null or NUL-terminated, the caller's promise.
        .then(|| unsafe { read_text(name) })
        .flatten();
    let Some(path) = path else {
        return fail(ERROR_INVALID_PARAMETER, INVALID_HANDLE_VALUE);
    };
    let found =
        // SAFETY: `data` is not null, so writable: the caller's promise.
        start_find(&path).and_then(|mut find| find.next(unsafe { &mut *data }).map(|()| find));
    match found {
        Ok(find) => {
            set_last_error(ERROR_SUCCESS);
            register_handle(Arc::new(Mutex::new(find)), INVALID_HANDLE_VALUE)
        }
        Err(code) => {
            set_last_error(code);
            INVALID_HANDLE_VALUE
        }
    }
}

/// # Safety
/// `data` is null or writable.
unsafe fn find_next<T: Text>(find: HANDLE, data: *mut WIN32_FIND_DATA<T>) -> BOOL {
    if data.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let find = get_find(find).ok_or(ERROR_INVALID_HANDLE);
    succeeded(find.and_then(|find| {
        let mut find = find.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: not null, so writable: the caller's promise.
        find.next(unsafe { &mut *data })
    }))
}

/// # Safety
/// `name` is null or NUL-terminated; `data` is null or writable.
pub unsafe extern "win64" fn FindFirstFileW(name: *const u16, data: *mut WIN32_FIND_DATAW) -> HANDLE {
    // SAFETY: the caller's promise.
    unsafe { find_first(name, data) }
}

/// # Safety
/// `name` is null or NUL-terminated; `data` is null or writable.
pub unsafe extern "win64" fn FindFirstFileA(name: *const u8, data: *mut WIN32_FIND_DATAA) -> HANDLE {
    // SAFETY: the caller's promise.
    unsafe { find_first(name, data) }
}

/// # Safety
/// `lpFileName` must be null or NUL-terminated UTF-16; `lpFindFileData` must
/// point to a writable [`WIN32_FIND_DATAW`].
pub unsafe extern "win64" fn FindFirstFileExW(
    lpFileName: *const u16,
    _fInfoLevelId: i32,
    lpFindFileData: *mut c_void,
    _fSearchOp: i32,
    _lpSearchFilter: *const c_void,
    _dwAdditionalFlags: u32,
) -> HANDLE {
    // SAFETY: forwarded with caller's pointers.
    unsafe { FindFirstFileW(lpFileName, lpFindFileData.cast()) }
}

/// # Safety
/// `data` is null or writable.
pub unsafe extern "win64" fn FindNextFileW(find: HANDLE, data: *mut WIN32_FIND_DATAW) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { find_next(find, data) }
}

/// # Safety
/// `data` is null or writable.
pub unsafe extern "win64" fn FindNextFileA(find: HANDLE, data: *mut WIN32_FIND_DATAA) -> BOOL {
    // SAFETY: the caller's promise.
    unsafe { find_next(find, data) }
}

/// # Safety
/// `hFindFile` must be a handle returned by `FindFirstFile*` (or invalid).
pub unsafe extern "win64" fn FindClose(hFindFile: HANDLE) -> BOOL {
    if get_find(hFindFile).is_none() {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    crate::sync::CloseHandle(hFindFile)
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports!(name;
        CreateFileW, CreateFileA, CreateFile2, ReadFile, WriteFile, SetFilePointerEx, SetFilePointer,
        GetFileSizeEx, FlushFileBuffers, SetEndOfFile, GetFileTime, SetFileTime,
        GetFileInformationByHandle, DeleteFileW, DeleteFileA, CreateDirectoryW, CreateDirectoryA,
        RemoveDirectoryW, RemoveDirectoryA, MoveFileExW, MoveFileExA, CopyFile2, CreateHardLinkW,
        CreateSymbolicLinkW, SetNamedPipeHandleState, WaitNamedPipeW, GetFileAttributesW,
        GetFileAttributesA, GetFileAttributesExW, GetFileAttributesExA, SetFileAttributesW,
        SetFileAttributesA, GetDiskFreeSpaceExW, GetDiskFreeSpaceExA, GetTempPathW, FindFirstFileW,
        FindFirstFileA, FindFirstFileExW, FindNextFileW, FindNextFileA, FindClose,
        CreateIoCompletionPort, PostQueuedCompletionStatus, GetQueuedCompletionStatus, GetOverlappedResult,
        GetFileInformationByHandleEx, SetFileInformationByHandle, GetFinalPathNameByHandleW, CopyFileW,
        CopyFileExW, GetLogicalDrives, LockFileEx, ReadFileEx, WriteFileEx, DeviceIoControl,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "yeet-kernel32-files-{tag}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn create(path: &[u16], access: u32, disposition: u32, flags: u32) -> HANDLE {
        // SAFETY: strings are NUL-terminated and live through the call; the rest are live locals.
        unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                0,
                std::ptr::null(),
                disposition,
                flags,
                std::ptr::null_mut(),
            )
        }
    }

    /// Reads into `buf`: overlapped at `at`, or else at the file position.
    fn read_at(h: HANDLE, buf: &mut [u8], at: Option<u64>) -> (BOOL, u32) {
        let mut ov = OVERLAPPED::default();
        let ov_ptr = match at {
            Some(at) => {
                ov.Anonymous.Anonymous.Offset = at as u32;
                ov.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
                &raw mut ov
            }
            None => std::ptr::null_mut(),
        };
        let mut n = 0u32;
        // SAFETY: `buf` is writable for its length; `n` and `ov` are live locals.
        let ok =
            unsafe { ReadFile(h, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n, ov_ptr) };
        (ok, n)
    }

    #[test]
    fn a_relative_path_can_leave_the_current_folder() {
        let here = std::env::current_dir().unwrap();
        let (above, name) = (here.parent().unwrap(), here.file_name().unwrap().to_str().unwrap());
        let found = |path: &str| resolve_path(path, ResolveMode::Existing);
        assert_eq!(found(".."), Ok(above.to_owned()));
        assert_eq!(found(&format!(r"src\..\..\{name}\Cargo.toml")), Ok(here.join("Cargo.toml")));
        assert_eq!(found(&r"..\".repeat(40)), Ok("/".into()));
        assert_eq!(found(r"Z:\..\.."), Ok("/".into()), "a drive has no parent");
    }

    #[test]
    fn mounts_drives_and_resolves_case_insensitively() {
        let dir = TempDir::new("case");
        std::fs::create_dir_all(dir.path().join("SubDir/Nested")).unwrap();
        std::fs::write(dir.path().join("SubDir/Nested/Data.RPF"), b"hello").unwrap();

        let letter = mount(dir.path()).unwrap();
        assert_eq!(mount(dir.path()), Some(letter));

        let p1 = resolve_path(
            &format!(r"{letter}:\subdir\NESTED\data.rpf"),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(p1, dir.path().join("SubDir/Nested/Data.RPF"));

        let p2 = resolve_path(
            &format!(r"\\?\{letter}:/../../SUBDIR/./nested/DATA.RPF"),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(p2, dir.path().join("SubDir/Nested/Data.RPF"));

        let p3 = resolve_path(
            &format!(r"{letter}:\SUBDIR\nested\NewFile.bin"),
            ResolveMode::Create,
        )
        .unwrap();
        assert_eq!(p3, dir.path().join("SubDir/Nested/NewFile.bin"));

        let z_path = resolve_path(
            &format!(
                "Z:{}",
                dir.path()
                    .join("SubDir/Nested/Data.RPF")
                    .to_string_lossy()
                    .replace('/', "\\")
            ),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(z_path, dir.path().join("SubDir/Nested/Data.RPF"));

        std::fs::write(dir.path().join("SubDir/Nested/Late.bin"), b"late").unwrap();
        let p4 = resolve_path(
            &format!(r"{letter}:\subdir\nested\LATE.BIN"),
            ResolveMode::Existing,
        )
        .unwrap();
        assert_eq!(p4, dir.path().join("SubDir/Nested/Late.bin"));

        unmount(letter);
    }

    #[test]
    fn create_read_write_seek_and_overlapped_pread() {
        let dir = TempDir::new("rw");
        let letter = mount(dir.path()).unwrap();
        let path = w(&format!(r"{letter}:\io.bin"));

        // SAFETY: strings are NUL-terminated and live through the call; the rest are live locals.
        unsafe {
            let h = create(&path, GENERIC_READ, OPEN_EXISTING, 0);
            assert_eq!(h, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_FILE_NOT_FOUND);

            let both = GENERIC_READ | GENERIC_WRITE;
            let h = create(&path, both, CREATE_NEW, FILE_ATTRIBUTE_NORMAL);
            assert_ne!(h, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_SUCCESS);

            let dup = create(&path, both, CREATE_NEW, 0);
            assert_eq!(dup, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_FILE_EXISTS);

            let data = b"0123456789ABCDEF";
            let mut written = 0u32;
            assert_eq!(
                WriteFile(
                    h,
                    data.as_ptr().cast(),
                    data.len() as u32,
                    &mut written,
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(written, 16);

            let mut size = 0i64;
            assert_eq!(GetFileSizeEx(h, &mut size), 1);
            assert_eq!(size, 16);

            let mut buf = [0u8; 4];
            let mut read = 0u32;
            assert_eq!(read_at(h, &mut buf, Some(6)), (1, 4));
            assert_eq!(&buf, b"6789");

            let mut cur = 0i64;
            assert_eq!(SetFilePointerEx(h, 0, &mut cur, FILE_CURRENT), 1);
            assert_eq!(cur, 16);

            let mut eof_ov = OVERLAPPED::default();
            eof_ov.Anonymous.Anonymous.Offset = 32;
            assert_eq!(
                ReadFile(h, buf.as_mut_ptr().cast(), 4, &mut read, &mut eof_ov),
                0
            );
            assert_eq!(last_error(), ERROR_HANDLE_EOF);
            assert_eq!(eof_ov.Internal, STATUS_END_OF_FILE);

            assert_eq!(SetFilePointerEx(h, 10, &mut cur, FILE_BEGIN), 1);
            assert_eq!(SetEndOfFile(h), 1);
            assert_eq!(GetFileSizeEx(h, &mut size), 1);
            assert_eq!(size, 10);

            assert_eq!(FlushFileBuffers(h), 1);
            assert_eq!(crate::sync::CloseHandle(h), 1);

            let h2 = create(&path, GENERIC_READ, OPEN_ALWAYS, 0);
            assert_ne!(h2, INVALID_HANDLE_VALUE);
            assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            assert_eq!(GetFileInformationByHandle(h2, &mut info), 1);
            assert_eq!(info.nFileSizeLow, 10);
            assert_eq!(crate::sync::CloseHandle(h2), 1);
        }
        unmount(letter);
    }

    #[test]
    fn find_files_wildcards_and_directory_ops() {
        let dir = TempDir::new("find");
        let letter = mount(dir.path()).unwrap();
        let sub = w(&format!(r"{letter}:\Pack"));

        // SAFETY: strings are NUL-terminated and live through the call; the rest are live locals.
        unsafe {
            assert_eq!(CreateDirectoryW(sub.as_ptr(), std::ptr::null()), 1);
            std::fs::write(dir.path().join("Pack/Alpha.rpf"), b"123").unwrap();
            std::fs::write(dir.path().join("Pack/beta.RPF"), b"4567").unwrap();
            std::fs::write(dir.path().join("Pack/readme"), b"ok").unwrap();

            let mut data = WIN32_FIND_DATAW::default();
            let pat = w(&format!(r"{letter}:\pack\*.rpf"));
            let fh = FindFirstFileW(pat.as_ptr(), &mut data);
            assert_ne!(fh, INVALID_HANDLE_VALUE);
            let mut names = Vec::new();
            loop {
                let end = data
                    .cFileName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(MAX_PATH);
                names.push(String::from_utf16_lossy(&data.cFileName[..end]));
                if FindNextFileW(fh, &mut data) == 0 {
                    assert_eq!(last_error(), ERROR_NO_MORE_FILES);
                    break;
                }
            }
            assert_eq!(FindClose(fh), 1);
            assert_eq!(names, ["Alpha.rpf", "beta.RPF"]);

            assert!(wildcard_matches("*.*", "readme"));
            assert!(wildcard_matches("?lpha.*", "Alpha.rpf"));
            assert!(!wildcard_matches("*.txt", "Alpha.rpf"));

            let from = w(&format!(r"{letter}:\pack\alpha.rpf"));
            let to = w(&format!(r"{letter}:\pack\moved.rpf"));
            assert_eq!(
                MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING),
                1
            );
            assert_eq!(GetFileAttributesW(from.as_ptr()), INVALID_FILE_ATTRIBUTES);
            assert_ne!(GetFileAttributesW(to.as_ptr()), INVALID_FILE_ATTRIBUTES);

            let mut ex = WIN32_FILE_ATTRIBUTE_DATA::default();
            assert_eq!(
                GetFileAttributesExW(to.as_ptr(), GET_FILE_EX_INFO_STANDARD, (&raw mut ex).cast()),
                1
            );
            assert_eq!(ex.nFileSizeLow, 3);

            assert_eq!(DeleteFileW(to.as_ptr()), 1);
            assert_eq!(
                DeleteFileW(w(&format!(r"{letter}:\pack\beta.rpf")).as_ptr()),
                1
            );
            assert_eq!(
                DeleteFileW(w(&format!(r"{letter}:\pack\readme")).as_ptr()),
                1
            );
            assert_eq!(RemoveDirectoryW(sub.as_ptr()), 1);
        }
        unmount(letter);
    }

    #[test]
    fn a_log_opened_to_append_starts_empty_and_a_closed_scratch_file_is_gone() {
        let dir = TempDir::new("append");
        let host = dir.path().join("log.txt");
        std::fs::write(&host, b"old").unwrap();
        let path = w(&host_to_win_path(&host));
        let write = |h: HANDLE, text: &[u8]| {
            let mut n = 0;
            // SAFETY: `text` is readable for its length; `n` is a live local.
            let ok = unsafe { WriteFile(h, text.as_ptr().cast(), text.len() as u32, &mut n, std::ptr::null_mut()) };
            assert_eq!((ok, n as usize), (1, text.len()));
        };
        let h = create(&path, FILE_APPEND_DATA, CREATE_ALWAYS, 0);
        assert_ne!(h, INVALID_HANDLE_VALUE);
        write(h, b"one ");
        // SAFETY: no pointers but a null one.
        unsafe { SetFilePointerEx(h, 0, std::ptr::null_mut(), FILE_BEGIN) };
        write(h, b"two");
        assert_eq!(std::fs::read(&host).unwrap(), b"one two");
        assert_eq!(crate::sync::CloseHandle(h), 1);
        assert_eq!(crate::sync::CloseHandle(h), 0);

        let h = create(&path, GENERIC_READ, OPEN_EXISTING, FILE_FLAG_DELETE_ON_CLOSE);
        assert_ne!(h, INVALID_HANDLE_VALUE);
        assert!(host.exists());
        assert_eq!(crate::sync::CloseHandle(h), 1);
        assert!(!host.exists());
    }

    #[test]
    fn links_copies_and_errors() {
        let dir = TempDir::new("links");
        let name = |file: &str| w(&host_to_win_path(&dir.path().join(file)));
        std::fs::write(dir.path().join("a"), b"text").unwrap();
        let (a, b, c, none) = (name("a"), name("b"), name("c"), name("none"));
        // SAFETY: strings are NUL-terminated and live through the call; the rest are live locals.
        unsafe {
            assert_eq!(CopyFile2(a.as_ptr(), b.as_ptr(), std::ptr::null()), 0);
            assert_eq!(std::fs::read(dir.path().join("b")).unwrap(), b"text");
            assert_eq!(CopyFile2(none.as_ptr(), b.as_ptr(), std::ptr::null()) as u32, 0x8007_0002);
            assert_eq!(CreateHardLinkW(c.as_ptr(), a.as_ptr(), std::ptr::null()), 1);
            assert_eq!(CreateHardLinkW(c.as_ptr(), a.as_ptr(), std::ptr::null()), 0);
            assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
            assert_eq!(CreateSymbolicLinkW(name("s").as_ptr(), w("a").as_ptr(), 0), 1);
            assert_eq!(std::fs::read(dir.path().join("s")).unwrap(), b"text");
            assert_eq!(MoveFileExW(a.as_ptr(), b.as_ptr(), 0), 0);
            assert_eq!(last_error(), ERROR_ALREADY_EXISTS);
            assert_eq!(GetFileAttributesW(name("no/file").as_ptr()), INVALID_FILE_ATTRIBUTES);
            assert_eq!(last_error(), ERROR_PATH_NOT_FOUND);
            assert_eq!(WaitNamedPipeW(w(r"\\.\pipe\x").as_ptr(), 0), 0);
            assert_eq!(last_error(), ERROR_FILE_NOT_FOUND);
            // A file's handle is nothing to wait for, and an event's is no file.
            let h = create(&b, GENERIC_READ, OPEN_EXISTING, 0);
            assert_eq!(crate::sync::WaitForSingleObject(h, 0), u32::MAX);
            assert_eq!(SetNamedPipeHandleState(h, std::ptr::null(), std::ptr::null(), std::ptr::null()), 0);
            assert_eq!(crate::sync::CloseHandle(h), 1);
            let event = crate::sync::CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            assert_eq!(GetFileSizeEx(event, &mut 0), 0);
            assert_eq!(last_error(), ERROR_INVALID_HANDLE);
            assert_eq!(crate::sync::CloseHandle(event), 1);
        }
    }

    #[test]
    fn a_linked_file_is_found_as_the_file() {
        let dir = TempDir::new("linked");
        std::fs::write(dir.path().join("real.bin"), [0; 1234]).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real.bin"), dir.path().join("link.dat")).unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("around")).unwrap();
        let find = |name: &str| {
            let found = start_find(&host_to_win_path(&dir.path().join(name))).unwrap();
            let entry = &found.entries[0];
            (entry.meta.len(), metadata_attributes(&entry.meta, None))
        };
        assert_eq!(find("link.dat"), (1234, FILE_ATTRIBUTE_NORMAL));
        assert_ne!(find("around").1 & FILE_ATTRIBUTE_REPARSE_POINT, 0);
    }
}
