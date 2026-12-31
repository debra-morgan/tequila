//! Windows DLLs the title imports, in Rust from PengVIn's pengvin-win32 (GPL-3.0-or-later,
//! rust/pengvin/LICENSE): the way to a build that needs no Wine. src/port/imports.tsv points each
//! import at `pw32_<name>` here.

#![allow(non_snake_case, non_camel_case_types, clippy::missing_safety_doc)]

use std::ffi::c_void;

mod audio;
mod bink;
pub mod com;
#[cfg(not(target_os = "linux"))]
mod crt;
#[cfg(target_os = "linux")]
pub mod crt;
pub mod crypto;
mod dstorage;
#[cfg(target_os = "linux")]
mod exe_window;
mod files;
#[cfg(target_os = "linux")]
mod for_port;
pub mod gamesave;
pub mod http;
mod input;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod media;
mod online;
pub mod psm;
mod sys;
pub mod sysinfo;
pub mod time;
pub mod winsock;
mod xasync;
mod xgameruntime;
#[cfg(target_os = "linux")]
mod xnetworking;
mod xtask;

pub type HANDLE = *mut c_void;
pub type BOOL = i32;
const FALSE: BOOL = 0;
const TRUE: BOOL = 1;
pub type HRESULT = i32;
pub type NTSTATUS = i32;
