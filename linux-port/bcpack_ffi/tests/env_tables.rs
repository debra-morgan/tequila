//! The C entry point with tables from SCARLETT_BCPACK_TABLES: synthetic tables written to a temp
//! file (no real tables in tests). Its own process: the tables load once per process.

use bcpack_ffi::{S_OK, TABLES_ENV, TABLES_SIZE, files_pc_bcpack_decode, tables_status};
use fast_bcpack::encode;
use fast_bcpack::format::Mode;

#[test]
fn decodes_with_tables_from_the_env_var() {
    let path = std::env::temp_dir().join(format!("bcpack_ffi-env-{}.bin", std::process::id()));
    std::fs::write(&path, encode::synthetic_tables(11)).unwrap();
    // SAFETY: the only test in this process; nothing else reads the environment meanwhile.
    unsafe { std::env::set_var(TABLES_ENV, &path) };
    let t = fast_bcpack::Tables::parse(&encode::synthetic_tables(11)).unwrap();

    for mode in [
        Mode::Bc1,
        Mode::Bc3,
        Mode::Bc4,
        Mode::Bc5,
        Mode::Bc6h,
        Mode::Bc7,
    ] {
        let bc = mode.codec() / 4;
        let blocks = 1024;
        let (stream, _) = encode::synthetic(mode, 21, blocks, 300, &t);
        let mut want = vec![0; blocks * mode.block_bytes()];
        fast_bcpack::decode(bc, &stream, &mut want, &t).unwrap();
        let mut got = vec![0xa5u8; want.len()];
        // SAFETY: both buffers are live, sized as passed, and distinct.
        let hr = unsafe {
            files_pc_bcpack_decode(
                bc,
                stream.as_ptr(),
                stream.len(),
                got.as_mut_ptr(),
                got.len(),
            )
        };
        assert_eq!(hr, S_OK, "{mode:?}");
        assert_eq!(got, want, "{mode:?}");
    }
    let status = tables_status();
    assert!(status.contains("loaded from"), "{status}");
    assert!(
        status.contains(&format!("({TABLES_SIZE} bytes)")),
        "{status}"
    );
    assert!(status.contains(&path.display().to_string()), "{status}");
    std::fs::remove_file(&path).unwrap();
}
