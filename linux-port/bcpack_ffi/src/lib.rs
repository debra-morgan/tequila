//! `files_pc_bcpack_decode` for port.dll (src/files/dstorage_pc.h): BCPack streams of the title's
//! DirectStorage requests decoded by the fast-bcpack crate (MIT OR Apache-2.0), as larp does
//! (larp-hle dstorage.rs:1838-1852, larp-formats bcpack.rs).
//!
//! The format's constant tables are not in the crate, the repo or the DLL. They are read once, at
//! the first BCPack request, from the file named by `SCARLETT_BCPACK_TABLES` (a Windows path; under
//! Wine a `Z:\...` path works) or else from `bcpack-tables.bin` beside the exe. One log line says
//! whether they loaded. With no usable file every BCPack request fails with E_NOTIMPL, as larp's do
//! when its tables do not parse (dstorage.rs:2012-2026). notes/files.md "BCPack decoder".

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

pub use fast_bcpack::{TABLES_SIZE, Tables};

pub const S_OK: i32 = 0;
pub const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
pub const E_FAIL: i32 = 0x8000_4005_u32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
/// A stream the decoder refuses (larp dstorage.rs:61 INVALID_DATA).
pub const INVALID_DATA: i32 = 0x8007_000D_u32 as i32;

/// The environment variable that names the tables file.
pub const TABLES_ENV: &str = "SCARLETT_BCPACK_TABLES";
/// The tables file's name beside the exe, when the variable is not set.
pub const TABLES_FILE: &str = "bcpack-tables.bin";

/// Refused streams logged before going quiet.
const REFUSALS_LOGGED: u32 = 16;

/// Writes one line where yeet_win32's dstorage.rs writes: the debugger output.
pub fn log(line: &str) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OutputDebugStringA(text: *const u8);
        }
        let mut text: Vec<u8> = line.bytes().filter(|&b| b != 0).collect();
        text.extend_from_slice(b"\n\0");
        // SAFETY: `text` is NUL-terminated and lives across the call.
        unsafe { OutputDebugStringA(text.as_ptr()) };
    }
    #[cfg(not(windows))]
    eprintln!("{line}");
}

/// Where the tables are read from: `SCARLETT_BCPACK_TABLES` if set and not empty, else
/// `bcpack-tables.bin` in the exe's folder.
pub fn tables_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os(TABLES_ENV).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("the exe's path is unknown ({e}); set {TABLES_ENV}"))?;
    Ok(exe.with_file_name(TABLES_FILE))
}

/// Reads and checks a tables file: exactly [`TABLES_SIZE`] bytes, and `Tables::parse` accepts it.
pub fn load(path: &Path) -> Result<Tables, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() != TABLES_SIZE {
        return Err(format!(
            "{}: {} bytes, need {TABLES_SIZE}",
            path.display(),
            bytes.len()
        ));
    }
    Tables::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

struct Loaded {
    tables: Option<Tables>,
    /// The line logged at the load.
    status: String,
}

static LOADED: OnceLock<Loaded> = OnceLock::new();

fn loaded() -> &'static Loaded {
    LOADED.get_or_init(|| {
        let result = tables_path().and_then(|p| load(&p).map(|t| (t, p)));
        let (tables, status) = match result {
            Ok((t, p)) => (
                Some(t),
                format!(
                    "files: DirectStorage: BCPack tables loaded from {} ({TABLES_SIZE} bytes)",
                    p.display()
                ),
            ),
            Err(why) => (
                None,
                format!(
                    "files: DirectStorage: BCPack requests fail: no usable tables: {why} \
                     (set {TABLES_ENV} or put {TABLES_FILE} beside the exe)"
                ),
            ),
        };
        log(&status);
        Loaded { tables, status }
    })
}

/// The tables, loading them at the first call; None if they did not load.
pub fn tables() -> Option<&'static Tables> {
    loaded().tables.as_ref()
}

/// The line logged when the tables were loaded (or were not); loads them if not yet tried.
pub fn tables_status() -> &'static str {
    &loaded().status
}

/// Decodes `src`, a stream of BC format `bc` (1-7), into `dst`, whose length gives the block
/// count. S_OK, or INVALID_DATA for anything the decoder refuses (an unknown format, a
/// destination that is not whole blocks, BC2, whose tables are not in the file, or a bad
/// stream), as larp's unpack (dstorage.rs:1848-1850). `dst` is untouched on an error.
pub fn decode_with(tables: &Tables, bc: u8, src: &[u8], dst: &mut [u8]) -> i32 {
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    match fast_bcpack::decode(bc, src, dst, tables) {
        Ok(()) => S_OK,
        Err(e) => {
            if REFUSED.fetch_add(1, Ordering::Relaxed) < REFUSALS_LOGGED {
                log(&format!(
                    "files: DirectStorage: BCPack request refused (BC{bc}, {} -> {} bytes): {e}",
                    src.len(),
                    dst.len()
                ));
            }
            INVALID_DATA
        }
    }
}

/// The C entry point (src/files/dstorage_pc.h). E_NOTIMPL when the tables did not load,
/// E_INVALIDARG for a NULL pointer with a nonzero size, E_FAIL if the decoder panicked (a panic
/// never unwinds into C), else as [`decode_with`].
///
/// # Safety
/// `src` must be readable for `src_size` bytes and `dst` writable for `dst_size` bytes, and the
/// two ranges must not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn files_pc_bcpack_decode(
    bc: u8,
    src: *const u8,
    src_size: usize,
    dst: *mut u8,
    dst_size: usize,
) -> i32 {
    if (src.is_null() && src_size != 0) || (dst.is_null() && dst_size != 0) {
        return E_INVALIDARG;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let Some(tables) = tables() else {
            return E_NOTIMPL;
        };
        // SAFETY: the caller's contract above; empty slices for a zero size.
        let src = if src_size == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(src, src_size) }
        };
        let dst = if dst_size == 0 {
            &mut [][..]
        } else {
            unsafe { std::slice::from_raw_parts_mut(dst, dst_size) }
        };
        decode_with(tables, bc, src, dst)
    }))
    .unwrap_or(E_FAIL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fast_bcpack::encode;
    use fast_bcpack::format::Mode;

    const BLOCKS: usize = 256;

    fn bc(mode: Mode) -> u8 {
        mode.codec() / 4
    }

    /// Synthetic tables as the file gives them: no BC2 (the file has none).
    fn file_tables(seed: u64) -> Tables {
        Tables::parse(&encode::synthetic_tables(seed)).expect("synthetic tables parse")
    }

    #[test]
    fn every_format_but_bc2_round_trips() {
        let t = file_tables(1);
        for mode in Mode::ALL.into_iter().filter(|&m| m != Mode::Bc2) {
            let (stream, _) = encode::synthetic(mode, 9, BLOCKS, 300, &t);
            let mut want = vec![0; BLOCKS * mode.block_bytes()];
            fast_bcpack::decode(bc(mode), &stream, &mut want, &t).expect("the crate decodes it");
            let mut got = vec![7; want.len()];
            assert_eq!(
                decode_with(&t, bc(mode), &stream, &mut got),
                S_OK,
                "{mode:?}"
            );
            assert_eq!(got, want, "{mode:?}");
            assert!(got.iter().any(|&b| b != 7), "{mode:?}");
        }
    }

    #[test]
    fn refusals_are_invalid_data_and_leave_dst_untouched() {
        let t = file_tables(1);
        let (stream, _) = encode::synthetic(Mode::Bc7, 5, BLOCKS, 300, &t);
        let mut dst = vec![7u8; BLOCKS * 16];
        for bc in [0, 8, 15] {
            assert_eq!(
                decode_with(&t, bc, &stream, &mut dst),
                INVALID_DATA,
                "BC{bc}"
            );
        }
        // BC2: the file has no BC2 tables.
        assert_eq!(decode_with(&t, 2, &stream, &mut dst), INVALID_DATA);
        // Not a whole number of blocks.
        assert_eq!(
            decode_with(&t, 7, &stream, &mut dst[..BLOCKS * 16 - 1]),
            INVALID_DATA
        );
        // A stream that runs out.
        assert_eq!(
            decode_with(&t, 7, &stream[..stream.len() / 2], &mut dst),
            INVALID_DATA
        );
        assert!(dst.iter().all(|&b| b == 7));
    }

    #[test]
    fn load_checks_size_and_parse() {
        let dir = std::env::temp_dir().join(format!("bcpack_ffi-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = encode::synthetic_tables(3);
        let p = dir.join("good.bin");
        std::fs::write(&p, &good).unwrap();
        assert!(load(&p).is_ok());

        let p = dir.join("short.bin");
        std::fs::write(&p, &good[..good.len() - 1]).unwrap();
        let why = load(&p).err().unwrap();
        assert!(
            why.contains(&format!("{} bytes, need {TABLES_SIZE}", TABLES_SIZE - 1)),
            "{why}"
        );

        // The model frequencies must be the MDU's.
        let mut bad = good.clone();
        bad[2] ^= 1;
        let p = dir.join("bad.bin");
        std::fs::write(&p, &bad).unwrap();
        assert!(load(&p).is_err());

        let why = load(&dir.join("missing.bin")).err().unwrap();
        assert!(why.contains("missing.bin"), "{why}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
