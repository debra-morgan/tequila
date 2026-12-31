use std::sync::{Condvar, Mutex};

use super::*;
use crate::xasync::E_NOT_SUFFICIENT_BUFFER;
use crate::sys::locked;

fn texts() -> [String; 3] {
    ["Title", "Describe", "before"].map(String::from)
}

fn taken(block: &mut XAsyncBlock, size: u32) -> (HRESULT, Vec<u8>) {
    let (mut buffer, mut used) = (vec![0xffu8; size as usize], 0);
    // SAFETY: the buffer has the size it is given.
    let hr = unsafe { online_pc_XGameUiShowTextEntryResult(block, size, buffer.as_mut_ptr(), &mut used) };
    buffer.truncate(used as usize);
    (hr, buffer)
}

#[test]
fn the_typed_text_comes_back_with_its_nul() {
    fn ask(entry: &Entry) -> Option<Vec<u8>> {
        assert_eq!((entry.max_length, entry.title.as_str()), (0x400, "Title"));
        assert_eq!((entry.description.as_str(), entry.initial.as_str()), ("Describe", "before"));
        Some(b"typed\0".to_vec())
    }
    let mut block = XAsyncBlock::new();
    assert_eq!(begin(&mut block, texts(), 0x400, ask), S_OK);
    assert_eq!(block.wait(), S_OK);
    let mut size = 0;
    // SAFETY: this test's block and local.
    unsafe {
        assert_eq!(online_pc_XGameUiShowTextEntryResultSize(&mut block, null_mut()), E_INVALIDARG);
        assert_eq!(online_pc_XGameUiShowTextEntryResultSize(&mut block, &mut size), S_OK);
    }
    assert_eq!(size, 6);
    assert_eq!(taken(&mut block, 5), (E_NOT_SUFFICIENT_BUFFER, vec![]));
    assert_eq!(taken(&mut block, 9), (S_OK, b"typed\0".to_vec()));
}

#[test]
fn dismissed_is_cancelled() {
    let mut block = XAsyncBlock::new();
    assert_eq!(begin(null_mut(), texts(), 0, |_| None), E_INVALIDARG);
    assert_eq!(begin(&mut block, texts(), 0, |_| None), S_OK);
    assert_eq!(block.wait(), E_ABORT);
    assert_eq!(taken(&mut block, 9).0, E_ABORT);
}

/// The title may free its block as soon as a cancelled call completes: the dialog's thread, still
/// running then, must leave it alone, and the entry must live until that thread is done.
#[test]
fn a_cancel_while_the_dialog_is_open_ends_the_call_once() {
    static STEP: (Mutex<u32>, Condvar) = (Mutex::new(0), Condvar::new());
    fn step(to: u32) {
        *locked(&STEP.0) = to;
        STEP.1.notify_all();
    }
    fn wait(at: u32) {
        drop(STEP.1.wait_while(locked(&STEP.0), |step| *step < at).unwrap());
    }
    fn ask(entry: &Entry) -> Option<Vec<u8>> {
        step(1);
        wait(2);
        // Cleaned up already; the thread's own reference keeps it.
        assert!(!entry.is_open() && entry.title == "Title");
        Some(b"late\0".to_vec())
    }
    let mut block = XAsyncBlock::new();
    let entry_block = &raw mut block;
    assert_eq!(begin(entry_block, texts(), 0, ask), S_OK);
    wait(1);
    block.cancel();
    assert_eq!(block.wait(), E_ABORT);
    step(2);
    assert_eq!(taken(&mut block, 9).0, E_ABORT);
}

#[test]
fn a_claim_is_won_once() {
    let entry = Entry {
        title: String::new(),
        description: String::new(),
        initial: String::new(),
        max_length: 0,
        ask: |_| Some(b"late\0".to_vec()),
        dialog: AtomicUsize::new(0),
        state: AtomicU32::new(OPEN),
        typed: OnceLock::new(),
    };
    assert!(entry.claim(CANCELLED) && !entry.claim(DONE) && !entry.is_open());
}

#[test]
fn a_profile_card_closes_at_once() {
    let mut block = XAsyncBlock::new();
    // SAFETY: this test's block.
    unsafe {
        assert_eq!(online_pc_XGameUiShowPlayerProfileCardAsync(&mut block, std::ptr::null(), 5), S_OK);
        assert_eq!(online_pc_XGameUiShowPlayerProfileCardResult(&mut block), S_OK);
    }
}
