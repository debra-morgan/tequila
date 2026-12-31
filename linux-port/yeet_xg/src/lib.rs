//! xg_xs.dll on PC: the console's texture layout library, as larp serves it.
//!
//! `modules/xg.rs` is larp's own module (crates/larp-hle/src/modules/xg.rs at
//! rust/larp/LARP_COMMIT, GPL-3.0-or-later), copied unchanged but for one added `mod` line
//! and the name of its calling convention (rust/larp/PORT-CHANGES.md). It is built on larp_formats::texture (rust/larp/larp-formats),
//! the port's one copy of the console texture layout math. This file is the glue larp's
//! larp-hle crate gives the module: `HleModule`, `hle_export!` and the HRESULT constants of its
//! xasync and xgameruntime modules.
//!
//! port.dll's entry points are in `modules/xg/port.rs`: the targets of the console imports
//! `xg_xs.dll!XGCreateTextureComputer` and `XGSuggestSwizzleMode` (src/port/imports.tsv), and
//! the C ABI the port's texture code calls (src/textures/yeet_xg.h).

/// larp-hle's registry entry (crates/larp-hle/src/registry.rs). Only xg.rs's `module()` builds
/// one; port.dll exports the functions by name instead (imports.tsv).
#[derive(Debug, Clone, Copy)]
pub struct HleExport {
    pub name: &'static str,
    pub address: usize,
}

/// larp-hle's registry entry (crates/larp-hle/src/registry.rs), without its lookup.
#[derive(Debug)]
pub struct HleModule {
    pub name: &'static str,
    pub dlls: &'static [&'static str],
    pub exports: Vec<HleExport>,
}

// larp's module tree: xg.rs names its siblings `super::xasync` and `super::xgameruntime`.
// Its `module()` (the registry entry) is unused in port.dll.
#[allow(dead_code)]
mod modules {
    pub mod xg;

    /// The constants xg.rs takes from larp-hle's xasync.rs.
    pub mod xasync {
        use super::xgameruntime::HRESULT;

        pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
        pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
    }

    /// The constants xg.rs takes from larp-hle's xgameruntime.rs.
    pub mod xgameruntime {
        // larp's (and Windows') name.
        #[allow(clippy::upper_case_acronyms)]
        pub type HRESULT = i32;
        pub const S_OK: HRESULT = 0;
    }
}

pub use modules::xg::port::*;

mod alloc_info;
pub use alloc_info::*;

#[cfg(test)]
mod tests;

// After `mod modules`, as in larp-hle (registry.rs): xg.rs imports it by path
// (`use crate::hle_export`), which a definition above the module would make redundant.
/// larp-hle's `hle_export!` (crates/larp-hle/src/registry.rs).
#[macro_export]
macro_rules! hle_export {
    ($f:ident) => {
        $crate::HleExport {
            name: stringify!($f),
            address: $f as *const () as usize,
        }
    };
}
