//! Key caps and mouse icons in place of the title's Xbox button pictures: larp's prompts.rs
//! (crates/larp-game), drawn with the host's fonts by PengVIn's font reader. What was changed is
//! in rust/larp/PORT-CHANGES.md. yeet_win32's input says which keys and which device
//! (src/input/prompts.rs), and holds the C interface.

use std::sync::OnceLock;

pub mod pad;
pub mod prompts;

static LOG: OnceLock<fn(&str)> = OnceLock::new();

/// Where this crate's lines go; the first call counts. Nowhere before it.
pub fn log_to(sink: fn(&str)) {
    let _ = LOG.set(sink);
}

fn log(line: &str) {
    if let Some(sink) = LOG.get() {
        sink(line);
    }
}
