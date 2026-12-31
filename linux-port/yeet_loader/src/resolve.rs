//! Who answers an import.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-loader/src/resolve.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use crate::pe::ImportSymbol;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provenance {
    /// The program running the title.
    Host,
    /// A DLL of the title's own.
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Found {
        address: usize,
        provenance: Provenance,
    },
    Missing,
}

pub trait ImportResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution;

    fn accepts_late_image(&self, _image: &[u8]) -> bool {
        true
    }
}

/// The first of several that has an answer.
pub struct FirstOf<'a>(pub &'a [&'a dyn ImportResolver]);

impl ImportResolver for FirstOf<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let mut answers = self.0.iter().map(|resolver| resolver.resolve(dll, symbol));
        answers.find(|answer| *answer != Resolution::Missing).unwrap_or(Resolution::Missing)
    }

    fn accepts_late_image(&self, image: &[u8]) -> bool {
        self.0.iter().all(|resolver| resolver.accepts_late_image(image))
    }
}
