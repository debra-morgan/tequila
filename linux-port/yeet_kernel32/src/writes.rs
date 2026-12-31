//! Where the title may write. Without [`write_only_in`] that is wherever the user may; with it, only below the
//! folders given. Everything here that changes a file asks first, by the file's real path: a link in an allowed
//! folder to a file elsewhere is no way out.
//!
//! - [`may_write`] before a file's content, size, attributes or times change, also through a link to it, and before
//!   a hard link gives it another name.
//! - [`may_change_entry`] before a name in a folder is made, removed or replaced. A link there is the entry itself.
//!
//! Both log a refusal once for each file, and give `ERROR_ACCESS_DENIED`. They are not a sandbox: a link
//! that changes between the question and the write, or a Linux library that writes by itself, is not seen.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};

use crate::files::io_error_to_win32;
use crate::locked;
use crate::winerror::ERROR_ACCESS_DENIED;

/// Real paths; a file, or a folder with all below it. The path itself counts: a switch may name a file to make.
#[derive(Default)]
struct Writes {
    only: Vec<PathBuf>,
    never: Vec<PathBuf>,
}

static WRITES: OnceLock<Writes> = OnceLock::new();

/// Allows writes to `only` and what is below, except to `never` and what is below. The last part of a path need
/// not exist. Once for the process, before title code runs: `Ok(false)` if it was called before.
pub fn write_only_in(only: &[PathBuf], never: &[PathBuf]) -> io::Result<bool> {
    let real = |paths: &[PathBuf]| paths.iter().map(|path| real_path(path)).collect::<io::Result<Vec<_>>>();
    Ok(WRITES.set(Writes { only: real(only)?, never: real(never)? }).is_ok())
}

pub fn may_write(host: &Path) -> Result<(), u32> {
    WRITES.get().map_or(Ok(()), |writes| writes.ask(host, real_path(host)))
}

pub fn may_change_entry(host: &Path) -> Result<(), u32> {
    WRITES.get().map_or(Ok(()), |writes| writes.ask(host, real_entry(host)))
}

impl Writes {
    fn allow(&self, real: &Path) -> bool {
        let below = |folders: &[PathBuf]| folders.iter().any(|folder| real.starts_with(folder));
        real == Path::new("/dev/null") || below(&self.only) && !below(&self.never)
    }

    fn ask(&self, asked: &Path, real: io::Result<PathBuf>) -> Result<(), u32> {
        let real = real.map_err(|e| io_error_to_win32(&e))?;
        if self.allow(&real) {
            return Ok(());
        }
        static TOLD: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);
        const MOST: usize = 1000;
        let mut told = locked(&TOLD);
        if told.len() < MOST && told.insert(real.clone()) {
            tracing::warn!(path = %asked.display(), file = %real.display(), "write refused: outside the title's data folder");
        }
        Err(ERROR_ACCESS_DENIED)
    }
}

/// The folder's links followed, not the last part's.
fn real_entry(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    match (path.parent(), path.file_name()) {
        (Some(folder), Some(name)) => Ok(folder.canonicalize()?.join(name)),
        // `/`, or a path that ends in `..`.
        _ => path.canonicalize(),
    }
}

/// All links followed. What isn't there yet is where it would be made; a link to nowhere is an error, as a file
/// made through it would be out of sight.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound && path.symlink_metadata().is_err() => real_entry(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(io::ErrorKind::PermissionDenied.into()),
        found => found,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn a_file_counts_where_it_really_is() {
        let root = std::env::temp_dir().join(format!("yeet-writes-{}", std::process::id()));
        for folder in ["data/title", "title", "database"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("title/shipped"), "").unwrap();
        symlink(root.join("title/shipped"), root.join("data/shipped")).unwrap();
        symlink(root.join("title"), root.join("data/folder")).unwrap();
        symlink(root.join("title/new"), root.join("data/nowhere")).unwrap();
        symlink(root.join("data"), root.join("alias")).unwrap();
        let writes = Writes { only: vec![root.join("data")], never: vec![root.join("data/title")] };
        let write = |path: &str| writes.ask(&root.join(path), real_path(&root.join(path))).is_ok();
        let entry = |path: &str| writes.ask(&root.join(path), real_entry(&root.join(path))).is_ok();
        for (path, content, name) in [
            ("data/new", true, true),
            ("alias/new", true, true),
            ("data", true, true),
            ("data/shipped", false, true),
            ("data/folder", false, true),
            ("data/folder/shipped", false, false),
            ("data/folder/new", false, false),
            ("data/nowhere", false, true),
            ("data/../title/shipped", false, false),
            ("data/title/new", false, false),
            ("title/shipped", false, false),
            ("database/new", false, false),
            ("data/none/new", false, false),
        ] {
            assert_eq!((write(path), entry(path)), (content, name), "{path}");
        }
        assert!(writes.allow(Path::new("/dev/null")) && !writes.allow(Path::new("/dev/nvme0")));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
