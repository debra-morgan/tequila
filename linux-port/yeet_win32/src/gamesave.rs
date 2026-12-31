//! XGameSave over files, in larp's own layout, from PengVIn's pengvin-hle xgamesave.rs
//! (rust/pengvin/PORT-CHANGES.md): the port opens a larp save folder as it is and larp opens ours
//! (notes/storage.md).
//!
//! ```text
//! %LOCALAPPDATA%\game_scarlett_master\saves\0009000000000001\<file_name(config)>\
//!   <file_name(name)[..100]>~<FNV-1a 64 of the exact name, 16 hex>\     one container
//!     v<N>\manifest   u32 LE length + bytes, repeated: name, display name, each blob name
//!     v<N>\blobs      u32 LE number of blob names (tells a manifest cut short from a whole one)
//!     v<N>\0, 1, ...  blob i's data, blobs in exact name order
//!     v<N>.new\       an update being written; removed on sight
//!   <name~hash>.gone\ a delete in progress; removed on sight
//!   <file_name(name)>\ the older layout (blob files by file_name, .display): migrated to v1
//! ```
//!
//! An update writes a whole `v<highest+1>.new` (unchanged blobs hard-linked, else copied), flushes
//! every file, and one rename commits it; then the old version goes. A crash leaves the old version
//! or the new one, never a mix.
//!
//! A new, empty provider folder is filled once: from SCARLETT_SAVES_SEED if set, else from larp's own
//! saves for the title, which are only read.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::HRESULT;
use crate::sys::{self, locked};
use crate::xasync::{self, XAsyncBlock};

const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
// The public API's error codes.
const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

/// Per user and title, and per update, as documented.
const QUOTA: u64 = 256 << 20;
const MAX_UPDATE: usize = 16 << 20;
/// The readable part of a container's folder name, at most.
const READABLE: usize = 100;
/// The one user, `XUID` of online/user.rs.
pub(crate) const USER_FOLDER: &str = "0009000000000001";
const MANIFEST: &str = "manifest";
const COUNT: &str = "blobs";

/// Every save operation holds it, so none sees another's half-made version.
static SAVES: Mutex<()> = Mutex::new(());

fn saves_lock() -> MutexGuard<'static, ()> {
    RETRY_UNTIL.set(0);
    locked(&SAVES)
}

// ---- the [save] log

struct LastLine {
    line: String,
    repeats: u32,
}
static LAST_LINE: Mutex<LastLine> = Mutex::new(LastLine { line: String::new(), repeats: 0 });

/// Wine cuts a debug string at about 300 characters after escaping (a backslash counts twice).
const PIECE: usize = 150;
const LINE: usize = 1500;

fn cut(text: &str, at: usize) -> usize {
    (0..=at.min(text.len())).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0)
}

/// A long line in pieces, broken after a backslash or a space where it can be.
fn pieces(line: &str) -> Vec<&str> {
    let (mut out, mut rest) = (Vec::new(), line);
    while rest.len() > PIECE {
        let most = cut(rest, PIECE);
        let at = rest[..most].rfind(['\\', ' ']).map(|i| i + 1).filter(|&i| i > PIECE / 2);
        let (piece, tail) = rest.split_at(at.unwrap_or(most));
        out.push(piece);
        rest = tail;
    }
    out.push(rest);
    out
}

/// A line repeated back to back is logged once, its count with the next different one.
fn say(line: &str) {
    let line = &line[..cut(line, LINE)];
    let repeats = {
        let mut last = locked(&LAST_LINE);
        if last.line == line {
            last.repeats += 1;
            return;
        }
        last.line = line.to_owned();
        std::mem::take(&mut last.repeats)
    };
    if repeats > 0 {
        sys::debug_line(&format!("[save] (the line before repeated {repeats} more times)"));
    }
    for (i, piece) in pieces(line).into_iter().enumerate() {
        sys::debug_line(&format!("[save] {}{piece}", if i > 0 { "+ " } else { "" }));
    }
}

macro_rules! say {
    ($($arg:tt)*) => { say(&format!($($arg)*)) };
}

/// Without the long-path prefix.
fn shown(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

fn hr_text(hr: HRESULT) -> String {
    let name = match hr {
        S_OK => "S_OK",
        E_INVALIDARG => "E_INVALIDARG",
        INVALID_CONTAINER_NAME => "INVALID_CONTAINER_NAME",
        NO_ACCESS => "NO_ACCESS",
        OUT_OF_LOCAL_STORAGE => "OUT_OF_LOCAL_STORAGE",
        UPDATE_TOO_BIG => "UPDATE_TOO_BIG",
        QUOTA_EXCEEDED => "QUOTA_EXCEEDED",
        BUFFER_TOO_SMALL => "BUFFER_TOO_SMALL",
        BLOB_NOT_FOUND => "BLOB_NOT_FOUND",
        _ => "",
    };
    format!("0x{:08x} {name}", hr as u32)
}

// ---- names

/// Letters, digits, '-' and '_' stay, every other byte is %XX: never a '.', no reserved name with an
/// extension, no separator.
fn file_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The name behind a `file_name`; `None` for any other file.
fn decode(file: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = file.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'%' => {
                let mut digit = || (bytes.next()? as char).to_digit(16);
                let (high, low) = (digit()?, digit()?);
                out.push((high << 4 | low) as u8);
            }
            b'.' | 0x80.. => return None,
            _ => out.push(b),
        }
    }
    if out.is_empty() || out.contains(&0) {
        return None;
    }
    String::from_utf8(out).ok()
}

fn container_folder(name: &str) -> String {
    let hash = name
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let mut folder = file_name(name);
    folder.truncate(READABLE);
    format!("{folder}~{hash:016x}")
}

fn container_dir(root: &Path, name: &str) -> PathBuf {
    root.join(container_folder(name))
}

fn valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn version_number(file: &str) -> Option<u64> {
    let n = file.strip_prefix('v')?.parse::<u64>().ok()?;
    (n > 0 && format!("v{n}") == file).then_some(n)
}

// ---- files

/// Why a step failed, as far as a caller acts on it.
#[derive(Debug)]
enum Fail {
    Missing,
    /// Versions exist but none is complete: kept, and refused.
    Invalid,
    Full,
    Io(std::io::Error),
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            ErrorKind::NotFound => Fail::Missing,
            ErrorKind::StorageFull => Fail::Full,
            _ => Fail::Io(e),
        }
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Missing => write!(f, "missing"),
            Fail::Invalid => write!(f, "no complete save version found"),
            Fail::Full => write!(f, "the disk is full"),
            Fail::Io(e) => write!(f, "{e}"),
        }
    }
}

impl Fail {
    fn hr(&self) -> HRESULT {
        if matches!(self, Fail::Full) { OUT_OF_LOCAL_STORAGE } else { NO_ACCESS }
    }
}

type Outcome<T> = Result<T, Fail>;

const RETRY_MS: u64 = 64;
thread_local!(static RETRY_UNTIL: Cell<u64> = const { Cell::new(0) });

/// Tries again while another program holds the file: one budget for the whole save operation, from
/// its first such error.
fn retry<T>(mut step: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    loop {
        let e = match step() {
            Err(e) if sys::transient(&e) => e,
            other => return other,
        };
        let now = sys::tick_ms();
        if RETRY_UNTIL.get() == 0 {
            RETRY_UNTIL.set(now + RETRY_MS);
        }
        if now >= RETRY_UNTIL.get() {
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

fn read_file(path: &Path) -> Outcome<Vec<u8>> {
    let bytes = retry(|| std::fs::read(path))?;
    // The API's size field is a u32.
    if u32::try_from(bytes.len()).is_err() {
        return Err(Fail::Io(ErrorKind::FileTooLarge.into()));
    }
    Ok(bytes)
}

fn write_file(path: &Path, data: &[u8]) -> Outcome<()> {
    let mut file = retry(|| std::fs::File::create(path))?;
    file.write_all(data)?;
    Ok(file.sync_all()?)
}

/// Removes a folder and what is in it, never what a link in it points at.
fn remove_tree(dir: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let (path, kind) = (entry.path(), entry.file_type()?);
        if kind.is_dir() {
            remove_tree(&path)?;
            continue;
        }
        #[cfg(windows)]
        if let Ok(meta) = entry.metadata()
            && meta.permissions().readonly()
        {
            let mut open = meta.permissions();
            open.set_readonly(false);
            let _ = std::fs::set_permissions(&path, open);
        }
        // On Windows a link to a folder goes as a folder.
        retry(|| std::fs::remove_file(&path)).or_else(|e| std::fs::remove_dir(&path).map_err(|_| e))?;
    }
    retry(|| std::fs::remove_dir(dir))
}

/// What stays is garbage that no reader takes; a later look removes it.
fn discard(dir: &Path) {
    if let Err(e) = remove_tree(dir) {
        say!("{} stays for now: {e}", shown(dir));
    }
}

/// Where a test kills the process.
fn step() {
    #[cfg(test)]
    tests::crash_point();
}

// ---- versions

#[derive(Debug, Clone)]
struct Blob {
    name: String,
    size: u64,
}

struct Version {
    dir: PathBuf,
    /// Highest version number in the container's folder, readable or not; the next goes above it.
    highest: u64,
    name: String,
    display: String,
    /// In manifest order: blob `i` is the file `i`.
    blobs: Vec<Blob>,
}

impl Version {
    fn blob(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn size(&self) -> u64 {
        self.blobs.iter().map(|b| b.size).sum()
    }
}

/// Length-prefixed strings (u32 LE): container name, display name, then each blob name.
fn manifest<'a>(name: &'a str, display: &'a str, blobs: impl Iterator<Item = &'a str>) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, display].into_iter().chain(blobs) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let (text, tail) = tail.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        if text.contains(&0) {
            return None;
        }
        out.push(String::from_utf8(text.to_vec()).ok()?);
        rest = tail;
    }
    (out.len() >= 2).then_some(out)
}

/// `None` where only a confirmed absence can be: a missing file is not a version, any other error
/// is an error.
fn present<T>(step: Outcome<T>) -> Outcome<Option<T>> {
    match step {
        Ok(value) => Ok(Some(value)),
        Err(Fail::Missing) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The version in `dir` of the container folder `folder`, if it is whole.
fn load(dir: &Path, folder: &str) -> Outcome<Option<(String, String, Vec<Blob>)>> {
    let Some(bytes) = present(read_file(&dir.join(MANIFEST)))? else {
        return Ok(None);
    };
    let Some(mut names) = parse_manifest(&bytes) else {
        return Ok(None);
    };
    let blobs = names.split_off(2);
    // A manifest cut at a string's end parses with fewer names; the count, written before it, tells.
    // No count file: a version from before the count.
    if let Some(count) = present(read_file(&dir.join(COUNT)))?
        && count != (blobs.len() as u32).to_le_bytes()
    {
        return Ok(None);
    }
    let (Some(display), Some(name)) = (names.pop(), names.pop()) else {
        return Ok(None);
    };
    // Not another name's folder.
    if !container_folder(&name).eq_ignore_ascii_case(folder) {
        return Ok(None);
    }
    let mut whole = true;
    let mut sized = Vec::with_capacity(blobs.len());
    for (i, name) in blobs.into_iter().enumerate() {
        let path = dir.join(i.to_string());
        match present(retry(|| std::fs::metadata(&path)).map_err(Fail::from))? {
            Some(meta) if meta.is_file() => sized.push(Blob { name, size: meta.len() }),
            // Look on: an access error at a later blob still stops the recovery.
            _ => whole = false,
        }
    }
    Ok(whole.then_some((name, display, sized)))
}

/// The highest whole version in the container folder `dir`. Removes what a crash left: unfinished
/// versions, and older ones once a whole one is found. A broken newer one keeps its number but not
/// its priority; an error other than an absence stops before any older version is removed.
fn current(dir: &Path) -> Outcome<Option<Version>> {
    let mut committed = Vec::new();
    let mut highest = 0;
    for entry in retry(|| std::fs::read_dir(dir))? {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if let Some(n) = version_number(&file) {
            highest = highest.max(n);
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                committed.push(n);
            }
        } else if file.strip_suffix(".new").and_then(version_number).is_some() {
            discard(&entry.path());
        }
    }
    if highest == 0 {
        return Ok(None);
    }
    committed.sort_unstable_by(|a, b| b.cmp(a));
    let folder = dir.file_name().unwrap_or_default().to_string_lossy();
    for (at, number) in committed.iter().enumerate() {
        let version = dir.join(format!("v{number}"));
        let Some((name, display, blobs)) = load(&version, &folder)? else {
            continue;
        };
        for old in &committed[at + 1..] {
            discard(&dir.join(format!("v{old}")));
        }
        return Ok(Some(Version { dir: version, highest, name, display, blobs }));
    }
    Err(Fail::Invalid)
}

/// `None` for a missing container, or another name's that hashes alike.
fn current_named(dir: &Path, name: &str) -> Outcome<Option<Version>> {
    Ok(present(current(dir))?.flatten().filter(|v| v.name == name))
}

#[derive(Clone)]
enum Source<'a> {
    Data(&'a [u8]),
    /// The current version's file, and its size.
    Kept(PathBuf, u64),
}

type Sources<'a> = Vec<(&'a str, Source<'a>)>;

fn stage(staged: &Path, name: &str, display: &str, blobs: &Sources<'_>) -> Outcome<()> {
    let manifest = manifest(name, display, blobs.iter().map(|(n, _)| *n));
    // Links first: only what could not be linked needs room while the old version is still there.
    let mut needed = (manifest.len() + 4) as u64;
    let mut copies = Vec::new();
    for (i, (_, source)) in blobs.iter().enumerate() {
        match source {
            Source::Data(data) => needed += data.len() as u64,
            // Files are never changed in place, so sharing one is safe.
            Source::Kept(from, size) => {
                if std::fs::hard_link(from, staged.join(i.to_string())).is_err() {
                    needed += size;
                    copies.push((i, from));
                }
            }
        }
        step();
    }
    if !copies.is_empty() && needed > sys::disk_free(staged) {
        return Err(Fail::Full);
    }
    for (i, from) in copies {
        write_file(&staged.join(i.to_string()), &read_file(from)?)?;
        step();
    }
    for (i, (_, source)) in blobs.iter().enumerate() {
        if let Source::Data(data) = source {
            write_file(&staged.join(i.to_string()), data)?;
            step();
        }
    }
    write_file(&staged.join(COUNT), &(blobs.len() as u32).to_le_bytes())?;
    step();
    write_file(&staged.join(MANIFEST), &manifest)?;
    step();
    Ok(())
}

/// Writes version `number` of the container in `dir` and commits it with one rename.
fn commit(dir: &Path, number: u64, name: &str, display: &str, blobs: &Sources<'_>) -> Outcome<()> {
    let staged = dir.join(format!("v{number}.new"));
    remove_tree(&staged)?;
    std::fs::create_dir_all(&staged)?;
    let committed = stage(&staged, name, display, blobs)
        .and_then(|()| Ok(retry(|| sys::move_path(&staged, &dir.join(format!("v{number}"))))?));
    if committed.is_err() {
        discard(&staged);
    }
    step();
    // A file gone from under us is not "no such container".
    committed.map_err(|e| match e {
        Fail::Missing => Fail::Io(ErrorKind::NotFound.into()),
        e => e,
    })
}

// ---- containers

/// What listing and quota need of a version.
struct Summary {
    name: String,
    display: String,
    version: PathBuf,
    count: u32,
    total: u64,
}

impl Summary {
    fn of(v: &Version) -> Summary {
        Summary {
            name: v.name.clone(),
            display: v.display.clone(),
            version: v.dir.clone(),
            count: v.blobs.len() as u32,
            total: v.size(),
        }
    }
}

/// Moves a container of the older layout (`old`: blob files by `file_name`, a .display file) into
/// version 1 of `dir`. Every blob is read or nothing is moved. `None` when `old` is gone.
fn migrate(dir: &Path, name: &str, old: &Path, remove_old: bool) -> Outcome<Option<Version>> {
    let mut version = current_named(dir, name)?;
    if version.is_none() {
        let display = present(read_file(&old.join(".display")))?.unwrap_or_default();
        let display = String::from_utf8_lossy(&display).replace('\0', "");
        let Some(entries) = present(std::fs::read_dir(old).map_err(Fail::from))? else {
            return Ok(None);
        };
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let Some(blob) = decode(&entry.file_name().to_string_lossy()) else {
                continue;
            };
            if entry.file_type()?.is_dir() {
                continue;
            }
            let data = read_file(&entry.path()).map_err(|e| {
                say!("migrate {name}: blob {blob} not read ({}): not moved yet", shown(&entry.path()));
                match e {
                    Fail::Missing => Fail::Io(ErrorKind::NotFound.into()),
                    e => e,
                }
            })?;
            blobs.push((blob, data));
        }
        blobs.sort();
        let sources = blobs.iter().map(|(n, d)| (n.as_str(), Source::Data(d))).collect();
        commit(dir, 1, name, &display, &sources)?;
        version = Some(current_named(dir, name)?.ok_or(Fail::Invalid)?);
        say!("migrate {name}: older layout {} -> v1 ({} blobs)", shown(old), blobs.len());
    }
    if remove_old && let Err(e) = remove_tree(old) {
        say!("migrate {name}: versioned, but the old folder could not be removed yet: {e}");
    }
    Ok(version)
}

/// Every container under `root`, in exact name order. `checked`: a container folder whose version
/// the caller has read already, so that quota counts the same one.
fn containers(root: &Path, checked: Option<(&Path, Option<&Version>)>) -> Outcome<Vec<Summary>> {
    let mut out: Vec<Summary> = Vec::new();
    let mut older = Vec::new();
    let Some(entries) = present(std::fs::read_dir(root).map_err(Fail::from))? else {
        return Ok(out);
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let file = entry.file_name().to_string_lossy().into_owned();
        if file.ends_with(".gone") {
            discard(&path);
        } else if file.contains('~') {
            if let Some((dir, version)) = checked
                && dir == path
            {
                out.extend(version.map(Summary::of));
                continue;
            }
            match current(&path) {
                Ok(version) => out.extend(version.as_ref().map(Summary::of)),
                // No saves; but a real I/O error must never drop out of the quota.
                Err(Fail::Missing | Fail::Invalid) => {}
                Err(e) => return Err(e),
            }
        } else if let Some(name) = decode(&file) {
            older.push((name, path));
        }
    }
    for (name, old) in older {
        let dir = container_dir(root, &name);
        // A crash after a migration's commit leaves both layouts: count it once.
        if let Some(done) = out.iter().find(|s| s.version.parent() == Some(&dir)) {
            if done.name == name {
                discard(&old);
            }
            continue;
        }
        out.extend(migrate(&dir, &name, &old, true)?.as_ref().map(Summary::of));
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// One container, without a look at its siblings.
fn container_summary(root: &Path, name: &str) -> Outcome<Option<Summary>> {
    let dir = container_dir(root, name);
    match current(&dir) {
        Ok(Some(v)) => return Ok((v.name == name).then(|| Summary::of(&v))),
        Err(Fail::Invalid) => return Ok(None),
        Ok(None) | Err(Fail::Missing) => {}
        Err(e) => return Err(e),
    }
    let old = root.join(file_name(name));
    if !old.is_dir() {
        return Ok(None);
    }
    Ok(migrate(&dir, name, &old, true)?.as_ref().map(Summary::of))
}

fn used_bytes(root: &Path, checked: Option<(&Path, Option<&Version>)>) -> Outcome<u64> {
    Ok(containers(root, checked)?.iter().map(|s| s.total).sum())
}

fn say_containers(what: &str, root: &Path, found: &Outcome<Vec<Summary>>) {
    match found {
        Ok(list) => {
            let each: Vec<String> = list
                .iter()
                .map(|s| format!("{} (\"{}\", {} blobs, {} bytes)", s.name, s.display, s.count, s.total))
                .collect();
            let colon = if list.is_empty() { "" } else { ": " };
            say!("{what} {}: {} containers{colon}{}", shown(root), list.len(), each.join(", "));
        }
        Err(e) => say!("{what} {}: scan failed: {e}", shown(root)),
    }
}

// ---- seeding and the port's earlier layout

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<u32> {
    std::fs::create_dir_all(to)?;
    let mut files = 0;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            files += copy_tree(&entry.path(), &to)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &to)?;
            files += 1;
        }
    }
    Ok(files)
}

/// `dir` with `suffix` after its last name.
fn beside(dir: &Path, suffix: &str) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Copies a provider folder into the empty `root`: staged beside it and renamed in one step.
fn seed(from: &Path, root: &Path, what: &str) {
    let staged = beside(root, ".seed");
    let copied = remove_tree(&staged).and_then(|()| {
        let files = copy_tree(from, &staged)?;
        std::fs::remove_dir(root)?;
        retry(|| sys::move_path(&staged, root))?;
        Ok(files)
    });
    match copied {
        Ok(files) => say!(
            "seed from {what} {} -> {}: {files} files copied (the source is only read)",
            shown(from),
            shown(root)
        ),
        Err(e) => {
            discard(&staged);
            let _ = std::fs::create_dir_all(root);
            say!("seed from {what} {}: failed ({e}); nothing copied", shown(from));
        }
    }
}

/// A path from the environment; a Unix one through Wine's Z:.
fn env_path(name: &str) -> Option<PathBuf> {
    let value = std::env::var(name).ok().filter(|v| !v.is_empty())?;
    if !cfg!(windows) {
        return Some(value.into());
    }
    let drive = if value.starts_with('/') { "Z:" } else { "" };
    Some(format!("{drive}{}", value.replace('/', "\\")).into())
}

/// `given` may be a saves folder, a user's folder or a provider's.
fn seed_folder(given: &Path, config: &str) -> Option<PathBuf> {
    let deeper = [given.join(USER_FOLDER).join(config), given.join(config)];
    deeper.into_iter().chain([given.to_owned()]).find(|p| p.is_dir())
}

fn seed_from_larp(title_folder: Option<PathBuf>, config: &str, root: &Path) {
    let Some(larp) = title_folder else {
        say!(
            "larp import: no larp data folder for the title (LARP_DATA_DIR, LOCALAPPDATA\\larp, \
             Z:$XDG_DATA_HOME, Z:$HOME/.local/share); nothing to import"
        );
        return;
    };
    let from = larp.join("saves").join(USER_FOLDER).join(config);
    if from.is_dir() {
        seed(&from, root, "larp's saves");
    } else {
        say!("larp import: {} does not exist; nothing to import", shown(&from));
    }
}

/// The port's first layout: `saves\<config>\<container>\` in the older layout, whole when it has a
/// .commit file. What `root` does not have yet is migrated; the old folder stays as
/// `<config>.pre-r111`.
fn migrate_port_layout(saves: &Path, config: &str, root: &Path) {
    let old = saves.join(config);
    let Ok(entries) = std::fs::read_dir(&old) else {
        return;
    };
    let (mut moved, mut all) = (0, true);
    for entry in entries {
        let Ok(entry) = entry else {
            all = false;
            break;
        };
        let from = entry.path();
        let Some(name) = decode(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        if !from.is_dir() || !valid_container(&name) {
            continue;
        }
        if !from.join(".commit").exists() {
            say!("port layout: {name} has no .commit (incomplete); left as it is");
            continue;
        }
        match migrate(&container_dir(root, &name), &name, &from, false) {
            Ok(Some(_)) => moved += 1,
            Ok(None) => all = false,
            Err(e) => {
                all = false;
                say!("port layout: {name} not migrated ({e})");
            }
        }
    }
    let kept = beside(&old, ".pre-r111");
    if all && retry(|| sys::move_path(&old, &kept)).is_ok() {
        say!("port layout: {moved} containers checked; old folder kept as {}", shown(&kept));
    }
}

// ---- what the title holds

pub struct Provider {
    root: PathBuf,
}
pub struct Container {
    root: PathBuf,
    name: String,
    dir: PathBuf,
}
type Change = (String, Option<Arc<[u8]>>);
pub struct Update {
    container: Arc<Container>,
    /// `None` keeps the old one.
    display: Option<String>,
    changes: Mutex<Vec<Change>>,
}

/// Where a new provider's saves come from.
struct Seeds {
    given: Option<PathBuf>,
    larp: fn() -> Option<PathBuf>,
}

impl Provider {
    fn open(saves: &Path, config: Option<&str>, seeds: &Seeds) -> Result<Provider, HRESULT> {
        // An empty id as a folder name would be the user's folder itself.
        let config = file_name(config.filter(|c| !c.is_empty()).unwrap_or("default"));
        let root = saves.join(USER_FOLDER).join(&config);
        let _saves = saves_lock();
        if let Err(e) = std::fs::create_dir_all(&root) {
            say!("open provider {}: {e} -> {}", shown(&root), hr_text(NO_ACCESS));
            return Err(NO_ACCESS);
        }
        if std::fs::read_dir(&root).is_ok_and(|mut files| files.next().is_none()) {
            match seeds.given.as_deref().and_then(|given| seed_folder(given, &config)) {
                Some(from) => seed(&from, &root, "SCARLETT_SAVES_SEED"),
                None => seed_from_larp((seeds.larp)(), &config, &root),
            }
        }
        migrate_port_layout(saves, &config, &root);
        say_containers("open provider", &root, &containers(&root, None));
        Ok(Provider { root })
    }

    /// What the quota leaves, never more than the disk has free.
    fn remaining(&self) -> u64 {
        let _saves = saves_lock();
        let used = used_bytes(&self.root, None);
        let left = used.as_ref().map_or(0, |used| QUOTA.saturating_sub(*used)).min(sys::disk_free(&self.root));
        match used {
            Ok(used) => say!("GetRemainingQuota: used {used}, left {left}"),
            Err(e) => say!("GetRemainingQuota: scan failed: {e}"),
        }
        left
    }

    fn container(&self, name: &str) -> Container {
        Container { root: self.root.clone(), name: name.to_owned(), dir: container_dir(&self.root, name) }
    }
}

/// Past the quota; or past the disk's `free` bytes, where what is replaced does not count: the new
/// version is written before the old one goes.
fn no_room(written: u64, replaced: u64, used: u64, free: u64) -> Option<HRESULT> {
    if written > QUOTA.saturating_sub(used) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if written > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

/// The blobs after `changes`, as one new version. The text is for the log.
fn submit(c: &Container, display: Option<&str>, changes: &[Change]) -> Result<String, (HRESULT, String)> {
    let _saves = saves_lock();
    let failed = |e: Fail| (e.hr(), e.to_string());
    let current = present(current(&c.dir)).map_err(failed)?.flatten();
    if let Some(v) = &current
        && v.name != c.name
    {
        // Another container's name hashes alike: never mix the two.
        return Err((NO_ACCESS, format!("folder holds \"{}\"", v.name)));
    }
    let mut blobs: Sources<'_> = Vec::new();
    if let Some(v) = &current {
        let kept = v.blobs.iter().enumerate();
        blobs.extend(kept.map(|(i, b)| (b.name.as_str(), Source::Kept(v.blob(i), b.size))));
    }
    for (name, data) in changes {
        blobs.retain(|(n, _)| n != name);
        blobs.extend(data.as_deref().map(|data| (name.as_str(), Source::Data(data))));
    }
    blobs.sort_by(|a, b| a.0.cmp(b.0));
    let written: usize = blobs.iter().map(|(_, s)| if let Source::Data(d) = s { d.len() } else { 0 }).sum();
    if written > MAX_UPDATE {
        return Err((UPDATE_TOO_BIG, format!("{written} bytes")));
    }
    let replaced: u64 = current
        .iter()
        .flat_map(|v| &v.blobs)
        .filter(|b| changes.iter().any(|(name, _)| *name == b.name))
        .map(|b| b.size)
        .sum();
    let used = used_bytes(&c.root, Some((&c.dir, current.as_ref()))).map_err(failed)?;
    if let Some(hr) = no_room(written as u64, replaced, used, sys::disk_free(&c.root)) {
        return Err((hr, format!("{written} bytes to write, {used} used")));
    }
    let number = match current.as_ref().map_or(Some(1), |v| v.highest.checked_add(1)) {
        Some(number) => number,
        None => return Err((NO_ACCESS, "no version number left".into())),
    };
    let display = display.or(current.as_ref().map(|v| v.display.as_str())).unwrap_or("");
    commit(&c.dir, number, &c.name, display, &blobs).map_err(failed)?;
    // Garbage now; a crash here leaves it for the next look.
    if let Some(old) = &current {
        discard(&old.dir);
        step();
    }
    let each: Vec<String> = blobs
        .iter()
        .map(|(name, source)| match source {
            Source::Data(data) => format!("{name}={}", data.len()),
            Source::Kept(_, size) => format!("{name}={size} kept"),
        })
        .collect();
    Ok(format!(
        "v{number}, {} blobs ({}) written {written}, used before {used}, {}",
        blobs.len(),
        each.join(", "),
        shown(&c.dir)
    ))
}

/// Renamed away in one step, then removed. A missing container is no error.
fn delete(root: &Path, name: &str) -> HRESULT {
    let _saves = saves_lock();
    let dir = container_dir(root, name);
    let gone = beside(&dir, ".gone");
    let deleted = current_named(&dir, name).and_then(|found| {
        if found.is_none() {
            return Ok(false);
        }
        discard(&gone);
        step();
        retry(|| sys::move_path(&dir, &gone))?;
        step();
        discard(&gone);
        Ok(true)
    });
    let (what, hr) = match &deleted {
        Ok(true) => ("existed".to_owned(), S_OK),
        Ok(false) => ("not there".to_owned(), S_OK),
        Err(e) => (e.to_string(), e.hr()),
    };
    say!("DeleteContainer {name} ({what}) {} -> {}", shown(&dir), hr_text(hr));
    hr
}

type Blobs = Vec<(String, Vec<u8>)>;

/// The named blobs, or all in manifest order. The text is for the log.
fn read(c: &Container, names: Option<&[String]>) -> (Result<Blobs, HRESULT>, String) {
    let _saves = saves_lock();
    let version = match current_named(&c.dir, &c.name) {
        Ok(Some(version)) => version,
        Ok(None) => return (Err(BLOB_NOT_FOUND), format!("no container {}", shown(&c.dir))),
        Err(e) => return (Err(e.hr()), e.to_string()),
    };
    let wanted: Vec<&str> = match names {
        Some(names) => names.iter().map(String::as_str).collect(),
        None => version.blobs.iter().map(|b| b.name.as_str()).collect(),
    };
    let mut out: Blobs = Vec::with_capacity(wanted.len());
    for name in wanted {
        let Some(i) = version.blobs.iter().position(|b| b.name == name) else {
            return (Err(BLOB_NOT_FOUND), format!("blob \"{name}\" not in {}", c.name));
        };
        match read_file(&version.blob(i)) {
            Ok(data) => out.push((name.to_owned(), data)),
            Err(e) => return (Err(e.hr()), format!("blob \"{name}\": {e}")),
        }
    }
    let each: Vec<String> = out.iter().map(|(n, d)| format!("{n}={}", d.len())).collect();
    (Ok(out), format!("{} from {}", each.join(", "), shown(&version.dir)))
}

/// One XGameSaveBlob: name pointer, u32 size and padding, data pointer.
const BLOB: usize = 24;

/// Blob array, then each name (NUL-terminated) and its data, nothing between, with pointers `base`
/// plus offset. The title sizes its buffer as exactly that.
fn layout(blobs: &Blobs, base: usize) -> Vec<u8> {
    let mut out = vec![0u8; blobs.len() * BLOB];
    for (i, (name, data)) in blobs.iter().enumerate() {
        let name_at = base + out.len();
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        let data_at = base + out.len();
        out.extend_from_slice(data);
        let entry = &mut out[i * BLOB..(i + 1) * BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    out
}

fn names_text(names: Option<&[String]>) -> String {
    names.map_or("(all)".into(), |names| {
        names.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(",")
    })
}

// ---- the C interface (src/storage/storage_pc.h)

#[repr(C)]
pub struct ContainerInfo {
    name: *const c_char,
    display_name: *const c_char,
    blob_count: u32,
    total_size: u64,
    last_modified: i64,
    needs_sync: bool,
}

#[repr(C)]
pub struct BlobInfo {
    name: *const c_char,
    size: u32,
}

/// Zero ends the listing.
type ContainerCallback = unsafe extern "C" fn(*const ContainerInfo, *mut c_void) -> u8;
type BlobCallback = unsafe extern "C" fn(*const BlobInfo, *mut c_void) -> u8;

/// One address per call, so that a *Result call only takes its own operation.
static CALLS: [u8; 5] = [0; 5];
const INIT: usize = 0;
const QUOTA_LEFT: usize = 1;
const DELETE: usize = 2;
const READ: usize = 3;
const SUBMIT: usize = 4;

fn text(text: *const c_char) -> Option<String> {
    // SAFETY: the title's NUL-terminated string.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned())
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// The title's handle, held for as long as we use it: it may close it from a callback or while the
/// work runs.
fn hold<T>(handle: *const T) -> Option<Arc<T>> {
    if handle.is_null() {
        return None;
    }
    // SAFETY: a handle `give` made and the title has not closed.
    unsafe {
        Arc::increment_strong_count(handle);
        Some(Arc::from_raw(handle))
    }
}

fn give<T>(value: T) -> *const T {
    Arc::into_raw(Arc::new(value))
}

fn close<T>(handle: *const T) {
    if !handle.is_null() {
        // SAFETY: as in `hold`; closing ends the title's hold.
        drop(unsafe { Arc::from_raw(handle) });
    }
}

#[cfg(all(windows, not(test)))]
mod folders {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    const CAP: usize = 2048;
    unsafe extern "C" {
        fn storage_pc_folder(sub: *const u16, out: *mut u16, cap: usize) -> bool;
        fn storage_pc_larp_title_folder(out: *mut u16, cap: usize) -> bool;
    }

    fn folder(ask: impl FnOnce(*mut u16) -> bool) -> Option<PathBuf> {
        let mut out = vec![0u16; CAP];
        if !ask(out.as_mut_ptr()) {
            return None;
        }
        let len = out.iter().position(|&c| c == 0)?;
        Some(std::ffi::OsString::from_wide(&out[..len]).into())
    }

    /// In long-path form, so escaped names never meet MAX_PATH.
    pub fn saves() -> Option<PathBuf> {
        let sub = sys::wide_nul("saves");
        // SAFETY: a NUL-terminated name and a buffer of CAP units.
        let saves = folder(|out| unsafe { storage_pc_folder(sub.as_ptr(), out, CAP) })?;
        let text = saves.to_str()?;
        Some(if text.starts_with(r"\\?\") { saves } else { format!(r"\\?\{text}").into() })
    }

    pub fn larp() -> Option<PathBuf> {
        // SAFETY: a buffer of CAP units.
        folder(|out| unsafe { storage_pc_larp_title_folder(out, CAP) })
    }
}

#[cfg(any(test, not(windows)))]
mod folders {
    use super::*;

    pub fn saves() -> Option<PathBuf> {
        env_path("SCARLETT_SAVES")
    }

    pub fn larp() -> Option<PathBuf> {
        None
    }
}

/// One PC account is the user. Offline there is no cloud copy, so nothing ever needs a sync.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveInitializeProviderAsync(
    user: *mut c_void,
    config: *const c_char,
    sync_on_demand: u8,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let config = text(config);
    say!(
        "InitializeProviderAsync user={user:p} config={} syncOnDemand={sync_on_demand}",
        config.as_deref().unwrap_or("(null)")
    );
    xasync::start(block, &CALLS[INIT], c"XGameSaveInitializeProviderAsync", None, move || {
        let seeds = Seeds { given: env_path("SCARLETT_SAVES_SEED"), larp: folders::larp };
        let provider = match folders::saves() {
            Some(saves) => Provider::open(&saves, config.as_deref(), &seeds)?,
            None => {
                say!("open provider: no saves folder -> {}", hr_text(NO_ACCESS));
                return Err(NO_ACCESS);
            }
        };
        Ok((give(provider) as usize).to_ne_bytes().to_vec())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveInitializeProviderResult(
    block: *mut XAsyncBlock,
    out: *mut *const Provider,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title's block, and its pointer to a handle.
    let hr = unsafe { xasync::result(block, &CALLS[INIT], size_of::<usize>(), out.cast(), std::ptr::null_mut()) };
    // SAFETY: as above; written when the call succeeded.
    let provider = if hr >= 0 { unsafe { *out } } else { std::ptr::null() };
    say!("InitializeProviderResult -> {} provider={provider:p}", hr_text(hr));
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveCloseProvider(provider: *const Provider) {
    say!("CloseProvider {provider:p}");
    close(provider);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveGetRemainingQuotaAsync(
    provider: *const Provider,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let Some(provider) = hold(provider) else {
        return E_INVALIDARG;
    };
    xasync::start(block, &CALLS[QUOTA_LEFT], c"XGameSaveGetRemainingQuotaAsync", None, move || {
        Ok((provider.remaining() as i64).to_ne_bytes().to_vec())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveGetRemainingQuotaResult(block: *mut XAsyncBlock, out: *mut i64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title's block and its i64.
    unsafe { xasync::result(block, &CALLS[QUOTA_LEFT], size_of::<i64>(), out.cast(), std::ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveDeleteContainerAsync(
    provider: *const Provider,
    name: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let (Some(provider), Some(name)) = (hold(provider), text(name)) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        say!("DeleteContainer {name} -> {}", hr_text(INVALID_CONTAINER_NAME));
        return INVALID_CONTAINER_NAME;
    }
    xasync::start(block, &CALLS[DELETE], c"XGameSaveDeleteContainerAsync", None, move || {
        match delete(&provider.root, &name) {
            S_OK => Ok(Vec::new()),
            hr => Err(hr),
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveDeleteContainerResult(block: *mut XAsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    // SAFETY: the title's block; no answer to copy.
    unsafe { xasync::result(block, &CALLS[DELETE], 0, none, none.cast()) }
}

/// Never called under our lock: the callback may call us.
fn report(found: &[Summary], context: *mut c_void, callback: ContainerCallback) {
    // The last change is the manifest's.
    let modified = |s: &Summary| {
        let time = std::fs::metadata(s.version.join(MANIFEST)).ok()?.modified().ok()?;
        Some(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64)
    };
    let modified: Vec<i64> = found.iter().map(|s| modified(s).unwrap_or(0)).collect();
    for (s, last_modified) in found.iter().zip(modified) {
        let (name, display) = (cstring(&s.name), cstring(&s.display));
        let info = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: s.count,
            total_size: s.total,
            last_modified,
            needs_sync: false,
        };
        // SAFETY: the title's callback; `info` lives through the call.
        if unsafe { callback(&info, context) } == 0 {
            break;
        }
    }
}

/// A missing container is no error: the callback does not run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveGetContainerInfo(
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(provider), Some(name), Some(callback)) = (hold(provider), text(name), callback) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        say!("GetContainerInfo {name} -> {}", hr_text(INVALID_CONTAINER_NAME));
        return INVALID_CONTAINER_NAME;
    }
    let found = {
        let _saves = saves_lock();
        container_summary(&provider.root, &name)
    };
    match found {
        Ok(Some(s)) => {
            let version = shown(&s.version);
            say!("GetContainerInfo {name}: found, {} blobs, {} bytes, {version} -> {}", s.count, s.total, hr_text(S_OK));
            report(&[s], context, callback);
            S_OK
        }
        Ok(None) => {
            say!("GetContainerInfo {name}: not there -> {} (no callback)", hr_text(S_OK));
            S_OK
        }
        Err(e) => {
            say!("GetContainerInfo {name}: {e} -> {}", hr_text(e.hr()));
            e.hr()
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveEnumerateContainerInfo(
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(provider), Some(callback)) = (hold(provider), callback) else {
        return E_INVALIDARG;
    };
    let found = {
        let _saves = saves_lock();
        containers(&provider.root, None)
    };
    say_containers("EnumerateContainerInfo", &provider.root, &found);
    match found {
        Ok(found) => {
            report(&found, context, callback);
            S_OK
        }
        Err(e) => e.hr(),
    }
}

/// Only a handle: the container exists once an update to it is submitted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveCreateContainer(
    provider: *const Provider,
    name: *const c_char,
    out: *mut *const Container,
) -> HRESULT {
    let (Some(provider), Some(name), false) = (hold(provider), text(name), out.is_null()) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        say!("CreateContainer {name} -> {}", hr_text(INVALID_CONTAINER_NAME));
        return INVALID_CONTAINER_NAME;
    }
    let container = provider.container(&name);
    let dir = shown(&container.dir);
    let handle = give(container);
    // SAFETY: the title's pointer to a handle.
    unsafe { *out = handle };
    say!("CreateContainer {name} -> {handle:p} {dir}");
    S_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveCloseContainer(container: *const Container) {
    close(container);
}

/// Errors read as no blobs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveEnumerateBlobInfoByName(
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let (Some(c), Some(callback)) = (hold(container), callback) else {
        return E_INVALIDARG;
    };
    let prefix = text(prefix).unwrap_or_default();
    let version = {
        let _saves = saves_lock();
        current_named(&c.dir, &c.name).ok().flatten()
    };
    let place = version.as_ref().map_or("(no container)".into(), |v| shown(&v.dir));
    let mut blobs = version.map(|v| v.blobs).unwrap_or_default();
    blobs.retain(|b| b.name.starts_with(&prefix));
    let each: Vec<String> = blobs.iter().map(|b| format!("{}={}", b.name, b.size)).collect();
    say!(
        "EnumerateBlobInfoByName {} prefix=\"{prefix}\": {} blobs: {} {place}",
        c.name,
        blobs.len(),
        each.join(", ")
    );
    for blob in &blobs {
        // One past u32 has no honest size: left out, not wrapped.
        let Ok(size) = u32::try_from(blob.size) else {
            continue;
        };
        let name = cstring(&blob.name);
        let info = BlobInfo { name: name.as_ptr(), size };
        // SAFETY: the title's callback; `info` lives through the call.
        if unsafe { callback(&info, context) } == 0 {
            break;
        }
    }
    S_OK
}

/// # Safety
/// `names` is null or `count` strings.
unsafe fn blob_names(names: *const *const c_char, count: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    // SAFETY: the caller's.
    let names = unsafe { std::slice::from_raw_parts(names, count as usize) };
    Some(names.iter().map(|&n| text(n).unwrap_or_default()).collect())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveReadBlobData(
    container: *const Container,
    names: *const *const c_char,
    count: *mut u32,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    // SAFETY: the title's count.
    let (Some(c), Some(count)) = (hold(container), unsafe { count.as_mut() }) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title passes `count` names.
    let names = unsafe { blob_names(names, *count) };
    let (blobs, what) = read(&c, names.as_deref());
    let read = blobs.map(|blobs| (blobs.len() as u32, layout(&blobs, out as usize)));
    let need = read.as_ref().map_or(0, |(_, bytes)| bytes.len());
    let read = read.and_then(|r| if out.is_null() || size < need { Err(BUFFER_TOO_SMALL) } else { Ok(r) });
    let hr = read.as_ref().err().copied().unwrap_or(S_OK);
    let asked = names_text(names.as_deref());
    say!("ReadBlobData {} names={asked} buffer={size} need={need}: {what} -> {}", c.name, hr_text(hr));
    if let Ok((found, bytes)) = read {
        // SAFETY: the buffer holds `size >= need` bytes, checked above.
        unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
        *count = found;
    }
    hr
}

/// Laid out from 0; the pointers become the title's buffer's here.
unsafe fn rebase(buffer: *mut u8, size: usize) {
    if size < BLOB {
        return;
    }
    // SAFETY: the runtime has just filled the buffer with the answer of `size` bytes.
    unsafe {
        // The first name follows the blob array, so its offset gives the count.
        let blobs = buffer.cast::<usize>().read_unaligned() / BLOB;
        for i in 0..blobs {
            for field in [0, 16] {
                let pointer = buffer.add(i * BLOB + field).cast::<usize>();
                pointer.write_unaligned(pointer.read_unaligned() + buffer as usize);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveReadBlobDataAsync(
    container: *const Container,
    names: *const *const c_char,
    count: u32,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let Some(c) = hold(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title passes `count` names.
    let names = unsafe { blob_names(names, count) };
    xasync::start(block, &CALLS[READ], c"XGameSaveReadBlobDataAsync", Some(rebase), move || {
        let (blobs, what) = read(&c, names.as_deref());
        let bytes = blobs.map(|blobs| layout(&blobs, 0));
        let need = bytes.as_ref().map_or(0, Vec::len);
        let hr = bytes.as_ref().err().copied().unwrap_or(S_OK);
        let asked = names_text(names.as_deref());
        say!("ReadBlobDataAsync {} names={asked} need={need}: {what} -> {}", c.name, hr_text(hr));
        bytes
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveReadBlobDataResult(
    block: *mut XAsyncBlock,
    size: usize,
    out: *mut u8,
    count: *mut u32,
) -> HRESULT {
    let mut used = 0;
    // SAFETY: the title's block and its buffer of `size` bytes.
    let hr = unsafe { xasync::result(block, &CALLS[READ], size, out.cast(), &mut used) };
    // The documented error; the answer stays for a retry with a larger buffer.
    let hr = if hr == xasync::E_NOT_SUFFICIENT_BUFFER { BUFFER_TOO_SMALL } else { hr };
    let blobs = if hr >= 0 && used >= BLOB && !out.is_null() {
        // SAFETY: the answer holds at least one entry, whose name follows the array.
        (unsafe { out.cast::<usize>().read_unaligned() } - out as usize) / BLOB
    } else {
        0
    };
    say!("ReadBlobDataResult buffer={size} used={used} blobs={blobs} -> {}", hr_text(hr));
    // SAFETY: null or the title's count.
    if hr >= 0
        && let Some(count) = unsafe { count.as_mut() }
    {
        *count = blobs as u32;
    }
    if hr >= 0 { S_OK } else { hr }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveCreateUpdate(
    container: *const Container,
    display: *const c_char,
    out: *mut *const Update,
) -> HRESULT {
    let (Some(container), false) = (hold(container), out.is_null()) else {
        return E_INVALIDARG;
    };
    let display = text(display);
    let shown = display.as_ref().map_or("(keep)".into(), |d| format!("\"{d}\""));
    let name = container.name.clone();
    let handle = give(Update { container, display, changes: Mutex::default() });
    // SAFETY: the title's pointer to a handle.
    unsafe { *out = handle };
    say!("CreateUpdate {name} display={shown} -> {handle:p}");
    S_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveCloseUpdate(update: *const Update) {
    close(update);
}

fn add_change(update: *const Update, blob: *const c_char, data: Result<Option<Arc<[u8]>>, HRESULT>) -> (String, HRESULT) {
    let blob = text(blob).unwrap_or_default();
    let Some(update) = hold(update) else {
        return (format!("? blob=\"{blob}\""), E_INVALIDARG);
    };
    let what = format!("{} blob=\"{blob}\"", update.container.name);
    if blob.is_empty() {
        return (what, E_INVALIDARG);
    }
    match data {
        Ok(data) => {
            locked(&update.changes).push((blob, data));
            (what, S_OK)
        }
        Err(hr) => (what, hr),
    }
}

/// The data is copied now: the title may use its buffer again at once. The update's total is checked
/// when it is submitted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveSubmitBlobWrite(
    update: *const Update,
    blob: *const c_char,
    data: *const u8,
    size: usize,
) -> HRESULT {
    let data = if data.is_null() && size > 0 {
        Err(E_INVALIDARG)
    } else if size > MAX_UPDATE {
        Err(UPDATE_TOO_BIG)
    } else if size == 0 {
        Ok(Some(Arc::default()))
    } else {
        // SAFETY: the title passes `size` bytes.
        Ok(Some(Arc::from(unsafe { std::slice::from_raw_parts(data, size) })))
    };
    let (what, hr) = add_change(update, blob, data);
    say!("SubmitBlobWrite {what} {size} bytes -> {}", hr_text(hr));
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveSubmitBlobDelete(update: *const Update, blob: *const c_char) -> HRESULT {
    let (what, hr) = add_change(update, blob, Ok(None));
    say!("SubmitBlobDelete {what} -> {}", hr_text(hr));
    hr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveSubmitUpdateAsync(update: *const Update, block: *mut XAsyncBlock) -> HRESULT {
    let Some(update) = hold(update) else {
        return E_INVALIDARG;
    };
    let changes = locked(&update.changes).clone();
    xasync::start(block, &CALLS[SUBMIT], c"XGameSaveSubmitUpdateAsync", None, move || {
        let (what, hr) = match submit(&update.container, update.display.as_deref(), &changes) {
            Ok(what) => (what, S_OK),
            Err((hr, what)) => (what, hr),
        };
        say!("SubmitUpdate {}: {what} -> {}", update.container.name, hr_text(hr));
        if hr == S_OK { Ok(Vec::new()) } else { Err(hr) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PC_XGameSaveSubmitUpdateResult(block: *mut XAsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    // SAFETY: the title's block; no answer to copy.
    unsafe { xasync::result(block, &CALLS[SUBMIT], 0, none, none.cast()) }
}

#[cfg(test)]
mod tests;
