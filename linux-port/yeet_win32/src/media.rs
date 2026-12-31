//! mfplat.dll and mfreadwrite.dll: the title's MP4 movie player (H.264, AAC), refused. The player's
//! thread asks `MFStartup` first; told no, it sets its ended state and leaves (notes/media.md).
//! Nothing here opens a file or an address.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/media.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use crate::HRESULT;
use crate::sys::log;
use std::ffi::c_void;

pub const S_OK: HRESULT = 0;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const MF_E_PLATFORM_NOT_INITIALIZED: HRESULT = 0xC00D_36B0_u32 as i32;

fn refuse(function: &str) {
    log(&format!("{function}: Media Foundation is not played; refused"));
}

fn clear_out(out: *mut *mut c_void) -> Option<()> {
    if out.is_null() {
        return None;
    }
    // SAFETY: non-null out-pointer from the title, valid for one pointer write.
    unsafe { out.write_unaligned(std::ptr::null_mut()) };
    Some(())
}

#[unsafe(export_name = "pw32_MFStartup")]
pub extern "win64" fn MFStartup(version: u32, flags: u32) -> HRESULT {
    log(&format!(
        "MFStartup(version {version:#x}, flags {flags}): the title's movie player asked to start; \
         refused, Media Foundation is not played"
    ));
    E_NOTIMPL
}

#[unsafe(export_name = "pw32_MFShutdown")]
pub extern "win64" fn MFShutdown() -> HRESULT {
    log("MFShutdown: the title's movie player shut Media Foundation down");
    S_OK
}

#[unsafe(export_name = "pw32_MFCreateAttributes")]
pub unsafe extern "win64" fn MFCreateAttributes(
    attributes: *mut *mut c_void,
    initial_size: u32,
) -> HRESULT {
    refuse(&format!("MFCreateAttributes(cInitialSize {initial_size})"));
    match clear_out(attributes) {
        Some(()) => E_NOTIMPL,
        None => E_POINTER,
    }
}

#[unsafe(export_name = "pw32_MFCreateMediaType")]
pub unsafe extern "win64" fn MFCreateMediaType(media_type: *mut *mut c_void) -> HRESULT {
    refuse("MFCreateMediaType");
    match clear_out(media_type) {
        Some(()) => E_NOTIMPL,
        None => E_POINTER,
    }
}

#[unsafe(export_name = "pw32_MFCreateSourceResolver")]
pub unsafe extern "win64" fn MFCreateSourceResolver(resolver: *mut *mut c_void) -> HRESULT {
    refuse("MFCreateSourceResolver");
    match clear_out(resolver) {
        Some(()) => MF_E_PLATFORM_NOT_INITIALIZED,
        None => E_POINTER,
    }
}

#[unsafe(export_name = "pw32_MFCreateSourceReaderFromMediaSource")]
pub unsafe extern "win64" fn MFCreateSourceReaderFromMediaSource(
    source: *mut c_void,
    attributes: *mut c_void,
    reader: *mut *mut c_void,
) -> HRESULT {
    refuse(&format!(
        "MFCreateSourceReaderFromMediaSource(source {source:p}, attributes {attributes:p})"
    ));
    match clear_out(reader) {
        Some(()) => E_NOTIMPL,
        None => E_POINTER,
    }
}

/// 100 ns units, which are the counter's ticks (time.rs).
#[unsafe(export_name = "pw32_MFGetSystemTime")]
pub extern "win64" fn MFGetSystemTime() -> i64 {
    let mut ticks = 0;
    // SAFETY: a local to write to.
    unsafe { crate::time::QueryPerformanceCounter(&mut ticks) };
    ticks
}

/// SCARLETT_TEST_MOVIE=<frame> (a test switch): at that frame the title's movie player is started
/// the way its movie queue starts it (FUN_140dc0ec0), with a file that does not exist, and 60
/// frames later it is stopped with the title's own call. The title itself asks for an MP4 in few
/// scenes, and test runs reach none.
#[cfg(windows)]
mod test_movie {
    use super::log;
    use std::ffi::{c_char, c_void};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    unsafe extern "C" {
        /// The exe's load address.
        static title_base: usize;
    }

    const LOCK_ENTER: usize = 0x4b40;
    const LOCK_LEAVE: usize = 0x4d9_dab0;
    const START: usize = 0x33a_7600;
    const STOP: usize = 0x33a_6750;
    /// The movie queue's lock, and its player: 0 started, -1 none.
    const QUEUE_LOCK: usize = 0x875_9fc8;
    const PLAYER: usize = 0x6b1_99f0;
    const PLAYER_STATE: usize = 0x875_9f28;

    static FRAME: AtomicU64 = AtomicU64::new(0);

    /// A frame was presented; on the title's presenting thread.
    #[unsafe(no_mangle)]
    pub extern "C" fn pw32_test_movie_frame() {
        static AT: OnceLock<u64> = OnceLock::new();
        let at = *AT.get_or_init(|| {
            std::env::var("SCARLETT_TEST_MOVIE").ok().and_then(|v| v.parse().ok()).unwrap_or(0)
        });
        if at == 0 {
            return;
        }
        let frame = FRAME.fetch_add(1, Relaxed) + 1;
        if frame != at && frame != at + 60 {
            return;
        }
        // SAFETY: the title's own functions and data at their fixed places in the loaded exe,
        // called on one of its threads under the lock its queue holds for the same calls.
        unsafe {
            let at_rva = |rva: usize| title_base + rva;
            let enter: extern "win64" fn(*mut c_void) = std::mem::transmute(at_rva(LOCK_ENTER));
            let leave: extern "win64" fn(*mut c_void) = std::mem::transmute(at_rva(LOCK_LEAVE));
            let queue_lock = at_rva(QUEUE_LOCK) as *mut c_void;
            let player = at_rva(PLAYER) as *mut i32;
            let state = at_rva(PLAYER_STATE) as *const i32;
            enter(queue_lock);
            if frame == at {
                if player.read_volatile() == -1 {
                    let start: extern "win64" fn(*const c_char) -> i32 =
                        std::mem::transmute(at_rva(START));
                    let started = start(c"yeet-test-movie.mp4".as_ptr());
                    player.write_volatile(started);
                    log(&format!(
                        "test movie: the title's player started: {started} (0 yes), state {}",
                        state.read_volatile()
                    ));
                } else {
                    log("test movie: the title is playing one itself; not started");
                }
            } else {
                let before = (player.read_volatile(), state.read_volatile());
                let stop: extern "win64" fn(*mut i32) = std::mem::transmute(at_rva(STOP));
                stop(player);
                log(&format!(
                    "test movie: 60 frames later the player was {before:?}; stopped: {:?}",
                    (player.read_volatile(), state.read_volatile())
                ));
            }
            leave(queue_lock);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    /// The title's FUN_1433a41d0: it goes on only with 3.
    fn title_state(hr: HRESULT) -> u32 {
        !(hr as u32) >> 30 | 1
    }

    #[test]
    fn the_player_is_told_no_at_the_start() {
        assert_eq!(title_state(MFStartup(0x20070, 1)), 1);
        assert_eq!(title_state(S_OK), 3);
        assert_eq!(MFShutdown(), S_OK);
    }

    #[test]
    fn a_refusal_leaves_no_object() {
        let stale = 0x1234 as *mut c_void;
        // SAFETY: a local out-pointer, or null, which each call answers for.
        unsafe {
            let mut out = stale;
            assert_eq!(MFCreateAttributes(&mut out, 3), E_NOTIMPL);
            assert!(out.is_null());
            out = stale;
            assert_eq!(MFCreateMediaType(&mut out), E_NOTIMPL);
            assert!(out.is_null());
            out = stale;
            assert_eq!(MFCreateSourceResolver(&mut out), MF_E_PLATFORM_NOT_INITIALIZED);
            assert!(out.is_null());
            out = stale;
            assert_eq!(MFCreateSourceReaderFromMediaSource(stale, stale, &mut out), E_NOTIMPL);
            assert!(out.is_null());
            assert_eq!(MFCreateAttributes(null_mut(), 3), E_POINTER);
            assert_eq!(MFCreateMediaType(null_mut()), E_POINTER);
            assert_eq!(MFCreateSourceResolver(null_mut()), E_POINTER);
            assert_eq!(MFCreateSourceReaderFromMediaSource(stale, stale, null_mut()), E_POINTER);
        }
    }

    #[test]
    fn the_clock_runs_forward() {
        let first = MFGetSystemTime();
        assert!(first > 0 && MFGetSystemTime() >= first);
    }
}
