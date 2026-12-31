//! What the tests that run the title's DLLs share: the port's answers to their imports.

use std::path::PathBuf;

use yeet_kernel32::Kernel32;
use yeet_loader::FirstOf;
use yeet_ucrt::Ucrt;
use yeet_win32::linux::Win32;

pub fn title_folder() -> PathBuf {
    std::env::var_os("YEET_TITLE_DIR").expect("YEET_TITLE_DIR: the title's folder").into()
}

/// kernel32 from yeet_kernel32, the C runtime from yeet_ucrt, and the rest from yeet_win32: the C runtime's
/// functions without state, winhttp, advapi32 and crypt32.
pub const TITLE_IMPORTS: FirstOf<'static> = FirstOf(&[&Kernel32, &Ucrt, &Win32]);
