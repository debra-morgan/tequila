//! Who made and who freed a piece of memory, and the verdict for one address across every ledger
//! that knows memory.
//!
//! Shared by the ledgers, owned by none: the VRAM ledger ([`crate::alloc::Ledger`]) records an
//! [`Owner`] at make and at free in a [`Life`], and answers [`Explain`]; the RAM ledger (src/ram,
//! A148) can reuse both and register itself as one more [`Source`], so [`explain`] names the
//! offender whichever allocator made the memory (pager window A pages are to become RAM blocks).
//!
//! The NVIDIA Xids behind this (r206/r210 at 0x5_8d249000 in pager window A, r215 at
//! 0x1_2d19a000) gave an address and nothing else; [`explain`] turns one into "made by X, freed by
//! Y" or the nearest records when nothing holds it.

use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};

/// One event in a piece of memory's life: its make or its free.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Owner {
    /// At make: the allocator's serial (from 1; 0: none). At free: the ledger's free sequence
    /// number (from 1).
    pub serial: u64,
    /// The calling code's address (0: unknown).
    pub caller: u64,
    /// Title frames ended before the event (pc_gpu_alloc_frame_end's count).
    pub frame: u64,
}

impl Owner {
    /// "0x1404f4250 (serial 12, frame 300)".
    pub fn text(&self) -> String {
        format!(
            "{:#x} (serial {}, frame {})",
            self.caller, self.serial, self.frame
        )
    }
}

/// Who made it, and who freed it (None: not freed).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Life {
    pub made: Owner,
    pub freed: Option<Owner>,
}

impl Life {
    pub fn text(&self) -> String {
        match self.freed {
            Some(f) => format!("made by {}; freed by {}", self.made.text(), f.text()),
            None => format!("made by {}; not freed", self.made.text()),
        }
    }
}

/// How a record that holds an address stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Standing {
    /// Live GPU memory: the GPU may use it.
    Live,
    /// Freed; its retire has not passed (a list may still read it).
    Freed,
    /// Freed and given back: the memory may be someone else's now, or unmapped.
    Reclaimed,
    /// A title window backed by GPU memory (pager window B, the transient pool): the address is a
    /// title address that translates to `gpu`.
    TitleWindow { gpu: u64 },
    /// A CPU-only title window (pager window A): CPU memory, never a GPU address.
    CpuOnly,
}

impl Standing {
    pub fn name(self) -> &'static str {
        match self {
            Standing::Live => "LIVE",
            Standing::Freed => "FREED (retire pending)",
            Standing::Reclaimed => "RECLAIMED",
            Standing::TitleWindow { .. } => "title window",
            Standing::CpuOnly => "CPU-ONLY window",
        }
    }
}

/// One record a ledger holds near or at an address.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Finding {
    /// Which ledger: "gpu", later "ram".
    pub ledger: &'static str,
    /// What the memory is: its class and piece ("alias-heap gpu", "pager-window-A").
    pub what: String,
    /// The ledger's key for it (a pc_gpu_alloc pointer, a region number).
    pub key: u64,
    pub base: u64,
    /// Bytes from `base` that are the record's.
    pub len: u64,
    pub standing: Standing,
    pub life: Life,
}

impl Finding {
    pub fn holds(&self, va: u64) -> bool {
        va >= self.base && va - self.base < self.len
    }

    /// From the record to `va`: "+0x40" inside or after it, "-0x40" before it.
    pub fn place(&self, va: u64) -> String {
        if va >= self.base {
            format!("+{:#x}", va - self.base)
        } else {
            format!("-{:#x}", self.base - va)
        }
    }

    /// One line: "LIVE gpu gpu-only gpu 0x100000..0x100200 (key 0x..., +0x10): made by ...".
    pub fn line(&self, va: u64) -> String {
        let mut s = format!(
            "{} {} {} {:#x}..{:#x} (key {:#x}, va {})",
            self.standing.name(),
            self.ledger,
            self.what,
            self.base,
            self.base.saturating_add(self.len),
            self.key,
            self.place(va)
        );
        if let Standing::TitleWindow { gpu } = self.standing
            && va >= self.base
        {
            let _ = write!(s, " -> GPU {:#x}", gpu.wrapping_add(va - self.base));
        }
        let _ = write!(s, ": {}", self.life.text());
        s
    }
}

/// A ledger that can say what it knows of an address.
pub trait Explain {
    /// Every record that holds `va` (live, freed, reclaimed, title windows), newest first.
    fn lookup(&self, va: u64) -> Vec<Finding>;
    /// Records within `radius` bytes of `va` that do not hold it, nearest first, at most `max`.
    fn nearby(&self, va: u64, radius: u64, max: usize) -> Vec<Finding>;
}

/// How far [`explain`] looks for neighbours of an address nothing holds.
pub const NEAR_BYTES: u64 = 1 << 20;
/// How many neighbours it names.
pub const NEAR_MAX: usize = 8;

/// The one-word verdict for `va` from what holds it: the GPU may use it, or why not.
pub fn summary(found: &[Finding]) -> &'static str {
    let has = |f: fn(&Standing) -> bool| found.iter().any(|x| f(&x.standing));
    if has(|s| *s == Standing::Live) {
        "OK: live GPU memory"
    } else if has(|s| matches!(s, Standing::TitleWindow { .. })) {
        "OK: a title address in a GPU-backed window"
    } else if has(|s| *s == Standing::CpuOnly) {
        "MISS: a CPU-only window's address (title CPU memory, never a GPU address)"
    } else if has(|s| *s == Standing::Freed) {
        "MISS: freed memory whose retire has not passed"
    } else if has(|s| *s == Standing::Reclaimed) {
        "MISS: freed and reclaimed memory (use after free)"
    } else {
        "MISS: in no record (not ours)"
    }
}

/// The verdict lines for `va` from every ledger in `ledgers`: a summary, then each record that
/// holds it, then, when no live or windowed record holds it, the records within [`NEAR_BYTES`].
pub fn verdict(va: u64, ledgers: &[&dyn Explain]) -> Vec<String> {
    let mut found = Vec::new();
    for l in ledgers {
        found.extend(l.lookup(va));
    }
    let mut out = vec![format!("va {va:#x}: {}", summary(&found))];
    for f in &found {
        out.push(format!("  holds it: {}", f.line(va)));
    }
    if !summary(&found).starts_with("OK") {
        let mut near: Vec<Finding> = Vec::new();
        for l in ledgers {
            near.extend(l.nearby(va, NEAR_BYTES, NEAR_MAX));
        }
        near.sort_by_key(|f| distance(f, va));
        near.truncate(NEAR_MAX);
        if near.is_empty() {
            out.push(format!(
                "  nothing recorded within {:#x} bytes",
                NEAR_BYTES
            ));
        }
        for f in &near {
            out.push(format!("  near: {}", f.line(va)));
        }
    }
    out
}

/// Bytes between `va` and the record (0 when it holds it).
pub fn distance(f: &Finding, va: u64) -> u64 {
    if va < f.base {
        f.base - va
    } else {
        (va - f.base).saturating_sub(f.len.saturating_sub(1))
    }
}

/// A ledger's door: it locks its own state and lends it to `visit` as an [`Explain`].
pub type Source = fn(visit: &mut dyn FnMut(&dyn Explain));

static SOURCES: Mutex<Vec<(&'static str, Source)>> = Mutex::new(Vec::new());

/// Adds a ledger to [`explain`] under `name`; a second call with the same name replaces it.
pub fn register(name: &'static str, source: Source) {
    let mut s = SOURCES.lock().unwrap_or_else(PoisonError::into_inner);
    s.retain(|(n, _)| *n != name);
    s.push((name, source));
}

/// [`verdict`] across every registered ledger.
pub fn explain(va: u64) -> Vec<String> {
    let sources: Vec<Source> = SOURCES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|(_, s)| *s)
        .collect();
    let mut found = Vec::new();
    let mut near = Vec::new();
    for s in sources {
        s(&mut |l: &dyn Explain| {
            found.extend(l.lookup(va));
            near.extend(l.nearby(va, NEAR_BYTES, NEAR_MAX));
        });
    }
    verdict(va, &[&Collected { found, near }])
}

/// Findings gathered from sources already released.
struct Collected {
    found: Vec<Finding>,
    near: Vec<Finding>,
}

impl Explain for Collected {
    fn lookup(&self, _va: u64) -> Vec<Finding> {
        self.found.clone()
    }
    fn nearby(&self, _va: u64, _radius: u64, _max: usize) -> Vec<Finding> {
        self.near.clone()
    }
}

/// The addresses in an explain file: one hexadecimal address per line ("0x" optional, blank lines
/// and lines starting with '#' skipped; anything after the address on a line ignored).
pub fn parse_addresses(text: &str) -> Vec<u64> {
    text.lines()
        .filter_map(|l| {
            let w = l.split_whitespace().next()?;
            if w.starts_with('#') {
                return None;
            }
            let h = w
                .strip_prefix("0x")
                .or_else(|| w.strip_prefix("0X"))
                .unwrap_or(w)
                .replace('_', "");
            u64::from_str_radix(&h, 16).ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Vec<Finding>);
    impl Explain for Fixed {
        fn lookup(&self, va: u64) -> Vec<Finding> {
            self.0.iter().filter(|f| f.holds(va)).cloned().collect()
        }
        fn nearby(&self, va: u64, radius: u64, max: usize) -> Vec<Finding> {
            let mut v: Vec<Finding> = self
                .0
                .iter()
                .filter(|f| !f.holds(va) && distance(f, va) <= radius)
                .cloned()
                .collect();
            v.sort_by_key(|f| distance(f, va));
            v.truncate(max);
            v
        }
    }

    fn f(base: u64, len: u64, standing: Standing, freed: Option<u64>) -> Finding {
        Finding {
            ledger: "gpu",
            what: "gpu-only gpu".into(),
            key: 0x55,
            base,
            len,
            standing,
            life: Life {
                made: Owner {
                    serial: 7,
                    caller: 0x1404_f425,
                    frame: 3,
                },
                freed: freed.map(|c| Owner {
                    serial: 2,
                    caller: c,
                    frame: 9,
                }),
            },
        }
    }

    #[test]
    fn verdict_names_maker_and_freer() {
        let l = Fixed(vec![f(0x1000, 0x100, Standing::Reclaimed, Some(0x1455_0000))]);
        let v = verdict(0x1010, &[&l]);
        assert_eq!(v[0], "va 0x1010: MISS: freed and reclaimed memory (use after free)");
        assert_eq!(
            v[1],
            "  holds it: RECLAIMED gpu gpu-only gpu 0x1000..0x1100 (key 0x55, va +0x10): made by \
             0x1404f425 (serial 7, frame 3); freed by 0x14550000 (serial 2, frame 9)"
        );
        // A miss lists what lies near.
        assert!(v.len() == 3 && v[2].starts_with("  nothing recorded within 0x100000"));
    }

    #[test]
    fn live_wins_and_names_no_neighbours() {
        let l = Fixed(vec![
            f(0x1000, 0x100, Standing::Live, None),
            f(0x1000, 0x100, Standing::Reclaimed, Some(1)),
            f(0x2000, 0x100, Standing::Live, None),
        ]);
        let v = verdict(0x1000, &[&l]);
        assert_eq!(v[0], "va 0x1000: OK: live GPU memory");
        assert_eq!(v.len(), 3);
        assert!(v[1].ends_with("not freed"));
    }

    #[test]
    fn miss_lists_neighbours_nearest_first() {
        let l = Fixed(vec![
            f(0x10_0000, 0x100, Standing::Live, None),
            f(0x10_8000, 0x100, Standing::Live, None),
            f(0x40_0000, 0x100, Standing::Live, None), // past 1 MiB
        ]);
        let v = verdict(0x10_7000, &[&l]);
        assert_eq!(v[0], "va 0x107000: MISS: in no record (not ours)");
        assert_eq!(v.len(), 3);
        assert!(v[1].contains("0x108000..0x108100") && v[1].contains("va -0x1000"));
        assert!(v[2].contains("0x100000..0x100100") && v[2].contains("va +0x7000"));
    }

    #[test]
    fn cpu_window_beats_freed() {
        let l = Fixed(vec![
            f(0x1_0000, 0x1_0000, Standing::CpuOnly, None),
            f(0x1_0000, 0x100, Standing::Freed, Some(5)),
        ]);
        assert!(verdict(0x1_0010, &[&l])[0].contains("CPU-only window"));
        let w = f(0x7_0000, 0x1000, Standing::TitleWindow { gpu: 0x20_0000 }, None);
        assert!(w.line(0x7_0040).contains("-> GPU 0x200040"));
    }

    #[test]
    fn distances() {
        let x = f(0x1000, 0x100, Standing::Live, None);
        assert_eq!(distance(&x, 0x1000), 0);
        assert_eq!(distance(&x, 0x10ff), 0);
        assert_eq!(distance(&x, 0x1100), 1);
        assert_eq!(distance(&x, 0xf00), 0x100);
    }

    #[test]
    fn addresses_from_a_file() {
        let t = "0x58d249000\n# r215\n12d19a000 FAULT_PRIV_VIOLATION\n\n0X5_8D24_9000\nnot hex\n";
        assert_eq!(
            parse_addresses(t),
            vec![0x5_8d24_9000, 0x1_2d19_a000, 0x5_8d24_9000]
        );
    }

    #[test]
    fn registered_sources_are_asked() {
        fn src(visit: &mut dyn FnMut(&dyn Explain)) {
            let l = Fixed(vec![f(0x9000, 0x10, Standing::Live, None)]);
            visit(&l);
        }
        register("test", src);
        register("test", src); // replaced, not doubled
        let v = explain(0x9004);
        assert_eq!(v.len(), 2);
        assert!(v[0].ends_with("OK: live GPU memory"));
    }
}
