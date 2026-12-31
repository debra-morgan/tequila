//! What an image says of itself: imports, exports, sections, TLS.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-pe/src; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

mod image;
pub mod layout;

pub use image::{
    CodeViewInfo, ExportInfo, ImageInfo, ImportEntry, ImportModule, ImportSymbol, SectionInfo,
    TlsInfo,
};

#[derive(Debug, thiserror::Error)]
pub enum PeError {
    #[error("unsupported image: {0}")]
    Unsupported(String),
    #[error("malformed image: {0}")]
    Malformed(String),
}

impl From<object::read::Error> for PeError {
    fn from(e: object::read::Error) -> Self {
        PeError::Malformed(e.to_string())
    }
}

pub(crate) const MACHINE_AMD64: u16 = 0x8664;
