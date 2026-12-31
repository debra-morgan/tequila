//! The PC GPU layer of port.dll (src/graphics/*_pc.c), moved from C to Rust one small section at
//! a time. Each section keeps its C header: C callers do not change, and the Rust side exports the
//! same symbols with the C ABI. The order of the steps and their rules: notes/rust-port.md.
//!
//! Panics: no exported function here has a panic path (they are matches, bit operations and
//! checked arithmetic on integers, and stores through pointers the caller vouches for). Were one
//! added, a panic inside an `extern "C"` function aborts the process (Rust 1.81 and later); it
//! never unwinds into C or title code.

pub mod alloc;
pub mod ram;
pub mod track;
