//! The C entry point with no tables file: every request fails with E_NOTIMPL and the status
//! names the path tried. Its own process: the tables load once per process.

use bcpack_ffi::{E_INVALIDARG, E_NOTIMPL, TABLES_ENV, files_pc_bcpack_decode, tables_status};

#[test]
fn a_missing_file_fails_every_request() {
    let path = std::env::temp_dir().join(format!("bcpack_ffi-none-{}.bin", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // SAFETY: the only test in this process; nothing else reads the environment meanwhile.
    unsafe { std::env::set_var(TABLES_ENV, &path) };
    let src = [0u8; 64];
    let mut dst = [7u8; 64];
    for _ in 0..2 {
        // SAFETY: both buffers are live, sized as passed, and distinct.
        let hr = unsafe { files_pc_bcpack_decode(7, src.as_ptr(), 64, dst.as_mut_ptr(), 64) };
        assert_eq!(hr, E_NOTIMPL);
    }
    assert!(dst.iter().all(|&b| b == 7));
    let status = tables_status();
    assert!(status.contains("requests fail"), "{status}");
    assert!(status.contains(&path.display().to_string()), "{status}");
    // SAFETY: NULL with a nonzero size is refused before anything is read.
    let hr = unsafe { files_pc_bcpack_decode(7, std::ptr::null(), 64, dst.as_mut_ptr(), 64) };
    assert_eq!(hr, E_INVALIDARG);
}
