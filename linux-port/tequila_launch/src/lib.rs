//! Starts the title's exe in a Linux process, without Wine: maps build/yeet.exe (the title's exe as
//! tools/patch.py treats it) and the DLLs it needs with `yeet_loader`, answers their imports with the
//! port's Linux crates, and runs its start-up code in stages, up to its main function, or on
//! from there when asked to (`Stage::Run`). notes/native-loader.md, "The launcher".
//!
//! An import nobody answers doesn't keep the exe from being mapped. Calling it ends the process with a
//! line that names it and its caller; nothing pretends that such a call worked.

#![cfg(target_os = "linux")]
#![allow(non_snake_case)]

mod answers;
mod d3d12;
mod host;
mod data;
mod find_main;
mod hook;
mod log;
mod processes;
mod stages;
mod stop;
mod windows;

pub use data::DataFolder;
pub use answers::{Answers, Kind, kind_of};
pub use find_main::find_main;
pub use processes::show_progress;
pub use stages::{Launch, PortDll, Stage, run};
pub use stop::on_signals;
