//! The allocation ledger: one record of every GPU allocation made through the wrapper, from
//! its creation until its memory is reclaimed.
//!
//! Each allocation has up to three GPU pieces, as the C's GPU VA index has
//! (gpu_alloc_pc.c pc_va_add_alloc): its GPU side, its READBACK side and its UPLOAD twin. The
//! ledger indexes every piece by GPU VA, live or freed-and-waiting, and keeps the index free of
//! overlaps. What the C index cannot say, the ledger can:
//!
//! - a VA in memory that was freed but whose retire has not passed (a list may still read it)
//!   is a [`Miss::Freed`] hit, not a miss;
//! - a new piece over a live piece, or over a freed piece not yet reclaimed, is a [`Conflict`]
//!   returned to the caller (reused before the GPU finished, or handed out twice);
//! - a free of an unknown allocation, or a second free, is a [`FreeError`] instead of a corrupt
//!   list.
//!
//! The free side is typed: [`Ledger::take`] (live to freed) gives the one [`Allocation`] token of
//! an allocation; a GPU allocation's token can only be retired
//! ([`Allocation::retire`] -> [`Retired`]) and the ledger forgets it, giving its key back for
//! reuse, only as a [`Reclaimed`] that the retire queue let through.
//!
//! ```compile_fail
//! # use yeet_gpu::alloc::*;
//! fn free_twice(l: &mut Ledger, k: AllocKey, s: RetireStamp) {
//!     let a = l.take(k).unwrap();
//!     let _first = a.retire(s);
//!     let _second = a.retire(s); // the token moved: a second free does not compile
//! }
//! ```
//!
//! ```compile_fail
//! # use yeet_gpu::alloc::*;
//! fn reuse_now(l: &mut Ledger, k: AllocKey) {
//!     let a = l.take(k).unwrap();
//!     l.forget(a); // forget wants a Reclaimed<Allocation>: the retire queue's proof
//! }
//! ```

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Bound;

use super::addr::{GpuRange, GpuVa, TitleVa};
use super::retire::{Reclaimed, RetireStamp, Retired};
pub use crate::track::Owner;
use crate::track::{Explain, Finding, Life, Standing, distance};

/// gpu_alloc_pc.h pc_mem_class (PC_MEM_UNDECIDED, 0, is refused and never recorded), then the
/// classes of GPU memory the port makes outside pc_gpu_alloc_buffer, or of an allocation named
/// by its use (gpu_va_track_pc.h PC_VA_CLASS_*; never a pc_mem_class).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(i32)]
pub enum MemClass {
    CpuOnly = 1,
    GpuOnly = 2,
    CpuWriteOnce = 3,
    CpuWriteOften = 4,
    GpuWriteCpuRead = 5,
    CpuWriteGpuWrite = 6,
    /// pc_gpu_va_region_add: a resource the allocator did not make.
    Region = 100,
    /// The pager's window A: the title's CPU-only reservation (a title window, never GPU).
    PagerWindowA = 101,
    /// The pager's window B: the reserved buffer the pool's tiles map into.
    PagerWindowB = 102,
    /// A texture tile heap's buffer (tex/tiles.rs, SCARLETT_TEX_TILES_MB).
    TexTiles = 103,
    /// A buffer of the alias heap (alias_mem_pc.c, SCARLETT_ALIAS_HEAP_MB).
    AliasHeap = 104,
    /// The graphics heap's transient pool (141e86440).
    Transient = 105,
    /// A list upload page (list_pages_ffi.rs).
    UploadPool = 106,
    /// The streaming upload ring (rust/yeet_device uring.rs).
    UploadRing = 107,
    /// pc_addr_region_add: title addresses that resolve to a resource.
    TitleRegion = 108,
}

impl MemClass {
    pub const fn from_c(v: i32) -> Option<MemClass> {
        Some(match v {
            1 => MemClass::CpuOnly,
            2 => MemClass::GpuOnly,
            3 => MemClass::CpuWriteOnce,
            4 => MemClass::CpuWriteOften,
            5 => MemClass::GpuWriteCpuRead,
            6 => MemClass::CpuWriteGpuWrite,
            _ => return None,
        })
    }
    /// A pc_mem_class or a gpu_va_track_pc.h PC_VA_CLASS_*.
    pub const fn from_track(v: i32) -> Option<MemClass> {
        Some(match v {
            100 => MemClass::Region,
            101 => MemClass::PagerWindowA,
            102 => MemClass::PagerWindowB,
            103 => MemClass::TexTiles,
            104 => MemClass::AliasHeap,
            105 => MemClass::Transient,
            106 => MemClass::UploadPool,
            107 => MemClass::UploadRing,
            108 => MemClass::TitleRegion,
            _ => return MemClass::from_c(v),
        })
    }
    /// The C's log name (gpu_alloc_pc.c pc_vamap_alloc_event).
    pub const fn name(self) -> &'static str {
        match self {
            MemClass::CpuOnly => "cpu-only",
            MemClass::GpuOnly => "gpu-only",
            MemClass::CpuWriteOnce => "cpu-write-once",
            MemClass::CpuWriteOften => "cpu-write-often",
            MemClass::GpuWriteCpuRead => "gpu-write-cpu-read",
            MemClass::CpuWriteGpuWrite => "cpu-write-gpu-write",
            MemClass::Region => "gpu-region",
            MemClass::PagerWindowA => "pager-window-A",
            MemClass::PagerWindowB => "pager-window-B",
            MemClass::TexTiles => "tex-tiles",
            MemClass::AliasHeap => "alias-heap",
            MemClass::Transient => "transient-pool",
            MemClass::UploadPool => "upload-pool",
            MemClass::UploadRing => "upload-ring",
            MemClass::TitleRegion => "title-region",
        }
    }
}

/// gpu_alloc_pc.h pc_gpu_va_role, for the pieces of an allocation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Role {
    Gpu = 0,
    Readback = 1,
    Upload = 2,
}

impl Role {
    pub const fn name(self) -> &'static str {
        match self {
            Role::Gpu => "gpu",
            Role::Readback => "readback-side",
            Role::Upload => "upload-twin",
        }
    }
}

/// What names an allocation: for the C wrapper, its `pc_gpu_alloc *`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct AllocKey(usize);

impl AllocKey {
    pub const fn new(k: usize) -> AllocKey {
        AllocKey(k)
    }
    pub const fn get(self) -> usize {
        self.0
    }
}

impl core::fmt::Debug for AllocKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "AllocKey({:#x})", self.0)
    }
}


/// One GPU piece: `range` is what it takes (rounded; overlaps are checked on it), `size` the
/// bytes asked for from its base (a lookup past them is a miss, as pc_va_lookup's is).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Piece {
    pub role: Role,
    pub range: GpuRange,
    pub size: u64,
}

/// An allocation to record.
#[derive(Clone, Copy, Debug)]
pub struct NewAlloc {
    pub key: AllocKey,
    pub class: MemClass,
    pub owner: Owner,
    pub pieces: [Option<Piece>; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Live,
    /// Freed: its token is out (being freed, or parked while the C holds it some frames).
    Freed,
    /// Freed and on the retire queue.
    Queued,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    class: MemClass,
    owner: Owner,
    /// Who freed it (None: live, or freed without a record of who).
    freed: Option<Owner>,
    pieces: [Option<Piece>; 3],
    state: State,
}

/// A piece in the VA index.
#[derive(Clone, Copy, Debug)]
struct Slot {
    key: AllocKey,
    role: Role,
    end: u64,
    size: u64,
}

/// Something the ledger saw that must not happen: the newer allocation `key` was recorded; the
/// older `old_key`'s piece left the VA index (the later one is found, as in the C index).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Conflict {
    /// The allocator handed out the key of an allocation that is still recorded.
    KeyReused {
        key: AllocKey,
        old_owner: Owner,
        old_state: State,
    },
    /// A new piece over a piece of an allocation still live: two owners of the same bytes.
    OverLive {
        key: AllocKey,
        role: Role,
        range: GpuRange,
        old_key: AllocKey,
        old_role: Role,
        old_owner: Owner,
    },
    /// A new piece over freed memory whose retire has not passed: a list may still read it.
    OverFreed {
        key: AllocKey,
        role: Role,
        range: GpuRange,
        old_key: AllocKey,
        old_role: Role,
        old_owner: Owner,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FreeError {
    /// No allocation with this key was made through the wrapper (or it was reclaimed).
    Unknown(AllocKey),
    /// Freed before: a double free.
    AlreadyFreed {
        key: AllocKey,
        owner: Owner,
        state: State,
    },
}

/// The one token of a freed allocation. Not Clone: one free, one retire.
#[derive(Debug)]
pub struct Allocation {
    key: AllocKey,
    gpu: bool,
}

impl Allocation {
    pub fn key(&self) -> AllocKey {
        self.key
    }
    /// Whether the allocation has GPU pieces (every class but CPU_ONLY).
    pub fn has_gpu(&self) -> bool {
        self.gpu
    }
    /// Onto the retire path with `stamp`; back only through a RetireQueue.
    pub fn retire(self, stamp: RetireStamp) -> Retired<Allocation> {
        Retired::new(self, stamp)
    }
}

/// A VA that lies in a recorded piece.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hit {
    pub key: AllocKey,
    pub class: MemClass,
    pub owner: Owner,
    /// Who freed it, once freed.
    pub freed: Option<Owner>,
    pub state: State,
    pub role: Role,
    /// The piece's bytes asked for.
    pub piece: GpuRange,
    /// Of the VA from the piece's base.
    pub offset: u64,
    /// From the VA to the end of the bytes asked for, > 0.
    pub bytes_left: u64,
}

/// Why a number is not a GPU VA the GPU may use now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Miss {
    /// In no recorded piece or window.
    Unknown,
    /// In an allocation that was freed and whose memory may be reused once its retire passes.
    Freed(Hit),
    /// Starts in a live piece but runs past the bytes asked for (or is empty).
    PastEnd(Hit),
    /// In a CPU-only window of the title (pager window A): CPU memory, never a GPU address.
    CpuWindow { name: &'static str, offset: u64 },
}

/// A range of title addresses: CPU-only (`gpu` None: pager window A), or backed by GPU memory
/// at `gpu` (pager window B, the transient pool: pc_addr_region_add's regions).
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub name: &'static str,
    pub title_base: u64,
    pub len: u64,
    pub gpu: Option<GpuVa>,
    /// Who registered it.
    pub made: Owner,
}

/// A piece or window the ledger forgot (reclaimed, or a region or window removed), kept so a
/// later fault at its address still names who made and who freed it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tomb {
    pub key: AllocKey,
    /// Its class's or window's name.
    pub name: &'static str,
    /// Its piece's role name, or "title window".
    pub part: &'static str,
    pub base: u64,
    pub len: u64,
    pub life: Life,
}

/// How many forgotten pieces the ledger remembers (the oldest go first).
pub const TOMBS: usize = 1 << 15;

/// Region keys: a bit no pc_gpu_alloc pointer has (user addresses are below 2^47).
pub const REGION_KEY: usize = 1 << 62;

#[derive(Default)]
pub struct Ledger {
    entries: HashMap<AllocKey, Entry>,
    index: BTreeMap<u64, Slot>,
    windows: Vec<Window>,
    tombs: VecDeque<Tomb>,
}

impl Ledger {
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// Records a new allocation. Every conflict found is returned (and resolved: the new one is
    /// recorded and indexed, the old pieces it covers leave the index).
    pub fn insert(&mut self, a: NewAlloc) -> Vec<Conflict> {
        let mut out = Vec::new();
        if let Some(old) = self.entries.remove(&a.key) {
            out.push(Conflict::KeyReused {
                key: a.key,
                old_owner: old.owner,
                old_state: old.state,
            });
            self.unindex(a.key, &old.pieces);
        }
        for p in a.pieces.iter().flatten() {
            self.index_piece(a.key, *p, &mut out);
        }
        self.entries.insert(
            a.key,
            Entry {
                class: a.class,
                owner: a.owner,
                freed: None,
                pieces: a.pieces,
                state: State::Live,
            },
        );
        out
    }

    /// Who freed `key` (after [`Ledger::take`] or [`Ledger::adopt_freed`]); kept with the record
    /// and with its tombs.
    pub fn freed_by(&mut self, key: AllocKey, by: Owner) {
        if let Some(e) = self.entries.get_mut(&key)
            && e.state != State::Live
        {
            e.freed = Some(by);
        }
    }

    /// A region removed (pc_gpu_va_region_remove): forgotten at once, as the C index forgets it,
    /// and remembered as tombs freed by `by`. False if `key` is not a live record.
    pub fn remove_region(&mut self, key: AllocKey, by: Owner) -> bool {
        match self.entries.get(&key) {
            Some(e) if e.state == State::Live => {}
            _ => return false,
        }
        if let Some(e) = self.entries.get_mut(&key) {
            e.state = State::Freed;
            e.freed = Some(by);
        }
        self.bury(key);
        true
    }

    /// Names the record whose piece starts at `gpu_va`, and every GPU-backed window that starts
    /// there, by `class` (an allocation's or region's use: the transient pool, an alias buffer).
    /// Returns how many it named.
    pub fn label(&mut self, gpu_va: u64, class: MemClass) -> usize {
        let mut n = 0;
        if let Some(s) = self.index.get(&gpu_va)
            && let Some(e) = self.entries.get_mut(&s.key)
        {
            e.class = class;
            n += 1;
        }
        for w in &mut self.windows {
            if w.gpu.is_some_and(|g| g.get() == gpu_va) {
                w.name = class.name();
                n += 1;
            }
        }
        n
    }

    /// Removes `key`'s record and pieces, keeping a tomb of each piece.
    fn bury(&mut self, key: AllocKey) {
        if let Some(e) = self.entries.remove(&key) {
            self.unindex(key, &e.pieces);
            let life = Life {
                made: e.owner,
                freed: e.freed,
            };
            for p in e.pieces.iter().flatten() {
                self.push_tomb(Tomb {
                    key,
                    name: e.class.name(),
                    part: p.role.name(),
                    base: p.range.base().get(),
                    len: p.size.min(p.range.len()),
                    life,
                });
            }
        }
    }

    fn push_tomb(&mut self, t: Tomb) {
        if self.tombs.len() >= TOMBS {
            self.tombs.pop_front();
        }
        self.tombs.push_back(t);
    }

    fn index_piece(&mut self, key: AllocKey, p: Piece, out: &mut Vec<Conflict>) {
        let (b, e) = (p.range.base().get(), p.range.end());
        // The index never overlaps, so a piece overlapping [b, e) exists iff the one with the
        // greatest base below e does.
        while let Some((&ob, &old)) = self.index.range(..e).next_back() {
            if old.end <= b {
                break;
            }
            self.index.remove(&ob);
            let (old_owner, old_state) = self
                .entries
                .get(&old.key)
                .map_or((Owner::default(), State::Live), |x| (x.owner, x.state));
            let c = if old_state == State::Live {
                Conflict::OverLive {
                    key,
                    role: p.role,
                    range: p.range,
                    old_key: old.key,
                    old_role: old.role,
                    old_owner,
                }
            } else {
                Conflict::OverFreed {
                    key,
                    role: p.role,
                    range: p.range,
                    old_key: old.key,
                    old_role: old.role,
                    old_owner,
                }
            };
            out.push(c);
        }
        self.index.insert(
            b,
            Slot {
                key,
                role: p.role,
                end: e,
                size: p.size.min(p.range.len()),
            },
        );
    }

    fn unindex(&mut self, key: AllocKey, pieces: &[Option<Piece>; 3]) {
        for p in pieces.iter().flatten() {
            let b = p.range.base().get();
            if self
                .index
                .get(&b)
                .is_some_and(|s| s.key == key && s.role == p.role)
            {
                self.index.remove(&b);
            }
        }
    }

    /// Live to freed: the allocation's one token. Its pieces stay indexed (as freed) until it is
    /// forgotten, so the memory cannot be handed out again unnoticed.
    pub fn take(&mut self, key: AllocKey) -> Result<Allocation, FreeError> {
        let e = self.entries.get_mut(&key).ok_or(FreeError::Unknown(key))?;
        if e.state != State::Live {
            return Err(FreeError::AlreadyFreed {
                key,
                owner: e.owner,
                state: e.state,
            });
        }
        e.state = State::Freed;
        Ok(Allocation {
            key,
            gpu: e.class != MemClass::CpuOnly,
        })
    }

    /// The token of a freed allocation that the caller set aside (the C holds CPU_WRITE_ONCE
    /// frees some frames before their retire): marks it queued and gives the token back once.
    pub fn unpark(&mut self, key: AllocKey) -> Option<Allocation> {
        let e = self.entries.get_mut(&key)?;
        if e.state != State::Freed {
            return None;
        }
        e.state = State::Queued;
        Some(Allocation {
            key,
            gpu: e.class != MemClass::CpuOnly,
        })
    }

    /// The token of an allocation that reached the retire path without [`Ledger::take`] (a C
    /// free that bypassed the wrapper, or one whose record was lost): marked queued (recorded
    /// with no pieces if unknown) so it still retires through the same queue. The caller says so
    /// in the log.
    pub fn adopt_freed(&mut self, key: AllocKey, class: MemClass, owner: Owner) -> Allocation {
        let e = self.entries.entry(key).or_insert(Entry {
            class,
            owner,
            freed: None,
            pieces: [None; 3],
            state: State::Queued,
        });
        e.state = State::Queued;
        let gpu = e.class != MemClass::CpuOnly;
        Allocation { key, gpu }
    }

    /// Marks a token's allocation queued (it is going onto a retire queue now).
    pub fn queued(&mut self, a: &Allocation) {
        if let Some(e) = self.entries.get_mut(&a.key) {
            e.state = State::Queued;
        }
    }

    /// Forgets a reclaimed allocation: its pieces leave the index and its key may be reused.
    pub fn forget(&mut self, r: Reclaimed<Allocation>) -> AllocKey {
        let a = r.into_inner();
        self.bury(a.key);
        a.key
    }

    /// Forgets a freed allocation with no GPU pieces (CPU_ONLY: RAM, freed at once). A GPU
    /// allocation's token is handed back as Err: it must be retired.
    pub fn forget_ram(&mut self, a: Allocation) -> Result<AllocKey, Allocation> {
        if a.gpu {
            return Err(a);
        }
        self.bury(a.key);
        Ok(a.key)
    }

    /// The recorded piece holding `va` (live or freed), within the bytes asked for.
    pub fn lookup(&self, va: u64) -> Option<Hit> {
        let (&b, s) = self
            .index
            .range((Bound::Unbounded, Bound::Included(va)))
            .next_back()?;
        let offset = va - b;
        if offset >= s.size {
            return None;
        }
        let e = self.entries.get(&s.key)?;
        let base = GpuVa::known(b)?;
        Some(Hit {
            key: s.key,
            class: e.class,
            owner: e.owner,
            freed: e.freed,
            state: e.state,
            role: s.role,
            piece: GpuRange::new(base, s.size)?,
            offset,
            bytes_left: s.size - offset,
        })
    }

    /// `va` as a GPU VA the GPU may use: in a live allocation's piece.
    pub fn gpu_va(&self, va: u64) -> Result<GpuVa, Miss> {
        match self.lookup(va) {
            Some(h) if h.state == State::Live => h.piece.at(h.offset).ok_or(Miss::Unknown),
            Some(h) => Err(Miss::Freed(h)),
            None => Err(Miss::Unknown),
        }
    }

    /// Like [`Ledger::gpu_va`], and `bytes` from `va` must lie in the same piece.
    pub fn gpu_range(&self, va: u64, bytes: u64) -> Result<GpuRange, Miss> {
        match self.lookup(va) {
            Some(h) if h.state == State::Live => {
                h.piece.sub(h.offset, bytes).ok_or(Miss::PastEnd(h))
            }
            Some(h) => Err(Miss::Freed(h)),
            None => Err(Miss::Unknown),
        }
    }

    /// The live piece holding `va` whose bytes asked for cover `bytes` (0: one) from `va`, as a
    /// [`Hit`] (its key and role name the resource; `bytes_left` bounds a view): the PC shaders'
    /// typed views (A169, [`super::typed`]). Only GPU pieces: title windows are title addresses,
    /// and a GPU VA the port translated lies in the piece that backs it.
    pub fn live_read(&self, va: u64, bytes: u64) -> Result<Hit, Miss> {
        match self.lookup(va) {
            Some(h) if h.state == State::Live => {
                if h.bytes_left >= bytes.max(1) {
                    Ok(h)
                } else {
                    Err(Miss::PastEnd(h))
                }
            }
            Some(h) => Err(Miss::Freed(h)),
            None => Err(Miss::Unknown),
        }
    }

    pub fn add_window(&mut self, w: Window) -> bool {
        if w.len == 0 || w.title_base.checked_add(w.len).is_none() {
            return false;
        }
        if let Some(g) = w.gpu
            && g.get().checked_add(w.len).is_none()
        {
            return false;
        }
        // One window per title base: a second registration (the pager's window A set again, a
        // region re-added) replaces the first.
        self.windows.retain(|o| o.title_base != w.title_base);
        self.windows.push(w);
        true
    }

    pub fn remove_window(&mut self, title_base: u64) {
        self.remove_window_by(title_base, Owner::default());
    }

    /// Removes the windows at `title_base`, keeping a tomb of each freed by `by`. Returns how
    /// many it removed.
    pub fn remove_window_by(&mut self, title_base: u64, by: Owner) -> usize {
        let (gone, kept): (Vec<Window>, Vec<Window>) = self
            .windows
            .iter()
            .partition(|w| w.title_base == title_base);
        self.windows = kept;
        for w in &gone {
            self.push_tomb(Tomb {
                key: AllocKey::new(0),
                name: w.name,
                part: WINDOW_PART,
                base: w.title_base,
                len: w.len,
                life: Life {
                    made: w.made,
                    freed: Some(by),
                },
            });
        }
        gone.len()
    }

    /// The bind-time check (gpu_va_track_pc.h pc_rs_gpu_va_check): may the GPU use `bytes` (0:
    /// one) from `va`, a GPU VA or a title address the port translates (pc_title_view's order:
    /// a live allocation first, then a title window)? A live piece's bytes past what was asked
    /// for, a CPU-only window, freed memory and an address nothing holds are misses.
    pub fn check(&self, va: u64, bytes: u64) -> Result<(), Miss> {
        let bytes = bytes.max(1);
        let hit = self.lookup(va);
        if let Some(h) = hit
            && h.state == State::Live
        {
            return if h.bytes_left >= bytes {
                Ok(())
            } else {
                Err(Miss::PastEnd(h))
            };
        }
        for w in &self.windows {
            if va >= w.title_base && va - w.title_base < w.len {
                return match w.gpu {
                    Some(_) => Ok(()),
                    None => Err(Miss::CpuWindow {
                        name: w.name,
                        offset: va - w.title_base,
                    }),
                };
            }
        }
        match hit {
            Some(h) => Err(Miss::Freed(h)),
            None => Err(Miss::Unknown),
        }
    }

    /// The tombs that hold `va`, newest first, at most `max`.
    pub fn tombs_at(&self, va: u64, max: usize) -> Vec<Tomb> {
        self.tombs
            .iter()
            .rev()
            .filter(|t| va >= t.base && va - t.base < t.len)
            .take(max)
            .copied()
            .collect()
    }

    fn hit_finding(h: &Hit) -> Finding {
        Finding {
            ledger: "gpu",
            what: format!("{} {}", h.class.name(), h.role.name()),
            key: h.key.get() as u64,
            base: h.piece.base().get(),
            len: h.piece.len(),
            standing: if h.state == State::Live {
                Standing::Live
            } else {
                Standing::Freed
            },
            life: Life {
                made: h.owner,
                freed: h.freed,
            },
        }
    }

    fn window_finding(w: &Window) -> Finding {
        Finding {
            ledger: "gpu",
            what: w.name.to_string(),
            key: 0,
            base: w.title_base,
            len: w.len,
            standing: match w.gpu {
                Some(g) => Standing::TitleWindow { gpu: g.get() },
                None => Standing::CpuOnly,
            },
            life: Life {
                made: w.made,
                freed: None,
            },
        }
    }

    fn tomb_finding(t: &Tomb) -> Finding {
        Finding {
            ledger: "gpu",
            what: format!("{} {}", t.name, t.part),
            key: t.key.get() as u64,
            base: t.base,
            len: t.len,
            standing: Standing::Reclaimed,
            life: t.life,
        }
    }

    /// Every record (live, freed, window, tomb), one line each, for SCARLETT_VA_LEDGER_DUMP.
    pub fn dump(&self, w: &mut dyn std::io::Write) -> std::io::Result<()> {
        let (n, p) = self.counts();
        writeln!(
            w,
            "# gpu ledger: {n} records, {p} pieces, {} windows, {} tombs (newest {} kept)",
            self.windows.len(),
            self.tombs.len(),
            TOMBS
        )?;
        writeln!(w, "# standing ledger what base..end (key, va +0): made by ...; freed by ...")?;
        for s in self.index.iter() {
            if let Some(h) = self.lookup(*s.0) {
                writeln!(w, "{}", Self::hit_finding(&h).line(*s.0))?;
            }
        }
        for win in &self.windows {
            writeln!(w, "{}", Self::window_finding(win).line(win.title_base))?;
        }
        for t in &self.tombs {
            writeln!(w, "{}", Self::tomb_finding(t).line(t.base))?;
        }
        Ok(())
    }

    /// The GPU VA a title address names: in a window backed by GPU memory, that memory; in a
    /// CPU-only window, refused; else it must be a live allocation's GPU VA.
    pub fn translate(&self, t: TitleVa) -> Result<GpuVa, Miss> {
        let a = t.get();
        for w in &self.windows {
            if a >= w.title_base && a - w.title_base < w.len {
                let offset = a - w.title_base;
                return match w.gpu {
                    // In range: checked at add_window.
                    Some(g) => GpuVa::known(g.get() + offset).ok_or(Miss::Unknown),
                    None => Err(Miss::CpuWindow {
                        name: w.name,
                        offset,
                    }),
                };
            }
        }
        self.gpu_va(a)
    }

    pub fn state(&self, key: AllocKey) -> Option<State> {
        self.entries.get(&key).map(|e| e.state)
    }

    /// Allocations recorded (live and freed) and pieces indexed.
    pub fn counts(&self) -> (usize, usize) {
        (self.entries.len(), self.index.len())
    }
}

/// [`Tomb::part`] of a removed title window.
const WINDOW_PART: &str = "title window";

/// What the ledger knows of an address, for [`crate::track::explain`]: the piece that holds it
/// (live or freed), the title windows that hold it, and the forgotten pieces (tombs) that held it.
impl Explain for Ledger {
    fn lookup(&self, va: u64) -> Vec<Finding> {
        let mut out = Vec::new();
        if let Some(h) = Ledger::lookup(self, va) {
            out.push(Self::hit_finding(&h));
        }
        for w in &self.windows {
            if va >= w.title_base && va - w.title_base < w.len {
                out.push(Self::window_finding(w));
            }
        }
        for t in self.tombs_at(va, 4) {
            out.push(Self::tomb_finding(&t));
        }
        out
    }

    fn nearby(&self, va: u64, radius: u64, max: usize) -> Vec<Finding> {
        let lo = va.saturating_sub(radius);
        let hi = va.saturating_add(radius);
        let mut out: Vec<Finding> = Vec::new();
        // The piece starting below `lo` may reach into the radius.
        let first = self.index.range(..lo).next_back().map(|(b, _)| *b);
        let bases = first
            .into_iter()
            .chain(self.index.range(lo..=hi).map(|(b, _)| *b));
        for b in bases {
            if let Some(h) = Ledger::lookup(self, b) {
                let f = Self::hit_finding(&h);
                if !f.holds(va) && distance(&f, va) <= radius {
                    out.push(f);
                }
            }
        }
        for t in &self.tombs {
            let f = Self::tomb_finding(t);
            if !f.holds(va) && distance(&f, va) <= radius {
                out.push(f);
            }
        }
        out.sort_by_key(|f| distance(f, va));
        out.truncate(max);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc::retire::{Completed, FenceGate, RetireQueue};

    fn range(b: u64, len: u64) -> GpuRange {
        GpuRange::new(GpuVa::known(b).unwrap(), len).unwrap()
    }

    fn gpu(key: usize, b: u64, len: u64, size: u64) -> NewAlloc {
        NewAlloc {
            key: AllocKey::new(key),
            class: MemClass::GpuOnly,
            owner: Owner {
                serial: key as u64,
                caller: 0x1000 + key as u64,
                frame: 0,
            },
            pieces: [
                Some(Piece {
                    role: Role::Gpu,
                    range: range(b, len),
                    size,
                }),
                None,
                None,
            ],
        }
    }

    fn free(l: &mut Ledger, q: &mut RetireQueue<Allocation>, key: usize, stamp: u64) {
        let a = l.take(AllocKey::new(key)).unwrap();
        l.queued(&a);
        q.retire(a.retire(RetireStamp::from_raw(stamp)));
    }

    fn collect(l: &mut Ledger, q: &mut RetireQueue<Allocation>, completed: u64) -> Vec<usize> {
        q.reclaim(&mut FenceGate, Completed::reading(completed))
            .into_iter()
            .map(|r| l.forget(r).get())
            .collect()
    }

    #[test]
    fn lookup_live_within_the_bytes_asked_for() {
        let mut l = Ledger::new();
        assert!(l.insert(gpu(1, 0x10_0000, 0x200, 0x1c0)).is_empty());
        assert!(l.insert(gpu(2, 0x10_0200, 0x100, 0x100)).is_empty());
        let h = l.lookup(0x10_0010).unwrap();
        assert_eq!(
            (h.key, h.offset, h.bytes_left, h.state),
            (AllocKey::new(1), 0x10, 0x1b0, State::Live)
        );
        assert_eq!(l.gpu_va(0x10_01bf).map(GpuVa::get), Ok(0x10_01bf));
        // The rounding after the bytes asked for is no one's (pc_va_lookup).
        assert_eq!(l.gpu_va(0x10_01c0), Err(Miss::Unknown));
        assert_eq!(l.lookup(0x10_0200).unwrap().key, AllocKey::new(2));
        assert_eq!(l.gpu_va(0x10_0300), Err(Miss::Unknown));
        assert_eq!(l.gpu_va(0xf_ffff), Err(Miss::Unknown));
        assert_eq!(l.gpu_va(0), Err(Miss::Unknown));
        assert_eq!(l.gpu_range(0x10_0200, 0x100).map(|r| r.len()), Ok(0x100));
        assert!(matches!(
            l.gpu_range(0x10_0200, 0x101),
            Err(Miss::PastEnd(_))
        ));
        assert!(matches!(
            l.gpu_range(0x10_0100, u64::MAX),
            Err(Miss::PastEnd(_))
        ));
        assert_eq!(l.gpu_range(0x10_0300, 1), Err(Miss::Unknown));
    }

    #[test]
    fn freed_memory_is_a_freed_hit_until_reclaimed() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        free(&mut l, &mut q, 1, 5);
        match l.gpu_va(0x10_0080) {
            Err(Miss::Freed(h)) => assert_eq!((h.key, h.state), (AllocKey::new(1), State::Queued)),
            r => panic!("{r:?}"),
        }
        assert!(collect(&mut l, &mut q, 4).is_empty());
        assert!(matches!(l.gpu_va(0x10_0080), Err(Miss::Freed(_))));
        assert_eq!(collect(&mut l, &mut q, 5), vec![1]);
        assert_eq!(l.gpu_va(0x10_0080), Err(Miss::Unknown));
        assert_eq!(l.counts(), (0, 0));
    }

    #[test]
    fn reuse_before_the_retire_is_a_conflict() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        free(&mut l, &mut q, 1, 5);
        let c = l.insert(gpu(2, 0x10_0000, 0x100, 0x100));
        assert!(
            matches!(c[..], [Conflict::OverFreed { old_key, .. }] if old_key == AllocKey::new(1))
        );
        // The newer one is found; the old one still reclaims cleanly and leaves the new indexed.
        assert_eq!(l.lookup(0x10_0000).unwrap().key, AllocKey::new(2));
        assert_eq!(collect(&mut l, &mut q, 5), vec![1]);
        assert_eq!(l.gpu_va(0x10_0000).map(GpuVa::get), Ok(0x10_0000));
    }

    #[test]
    fn reuse_after_the_retire_is_clean() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        free(&mut l, &mut q, 1, 5);
        assert_eq!(collect(&mut l, &mut q, 5), vec![1]);
        assert!(l.insert(gpu(1, 0x10_0000, 0x100, 0x100)).is_empty()); // same key, same VA
        assert_eq!(l.state(AllocKey::new(1)), Some(State::Live));
    }

    #[test]
    fn overlapping_live_pieces_are_a_conflict() {
        let mut l = Ledger::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        l.insert(gpu(2, 0x10_0200, 0x100, 0x100));
        // Covers the end of 1, the gap and the start of 2.
        let c = l.insert(gpu(3, 0x10_00c0, 0x180, 0x180));
        assert_eq!(c.len(), 2);
        assert!(
            c.iter()
                .all(|c| matches!(c, Conflict::OverLive { key, .. } if *key == AllocKey::new(3)))
        );
        assert_eq!(l.lookup(0x10_0000), None); // 1 left the index (the later one is found)
        assert_eq!(l.lookup(0x10_0100).unwrap().key, AllocKey::new(3));
        // Adjacent is not overlapping.
        assert!(l.insert(gpu(4, 0x10_0240, 0x40, 0x40)).is_empty());
    }

    #[test]
    fn double_and_unknown_frees_are_refused() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        assert_eq!(
            l.take(AllocKey::new(9)).unwrap_err(),
            FreeError::Unknown(AllocKey::new(9))
        );
        free(&mut l, &mut q, 1, 5);
        assert!(matches!(
            l.take(AllocKey::new(1)),
            Err(FreeError::AlreadyFreed {
                state: State::Queued,
                ..
            })
        ));
        collect(&mut l, &mut q, 5);
        assert_eq!(
            l.take(AllocKey::new(1)).unwrap_err(),
            FreeError::Unknown(AllocKey::new(1))
        );
    }

    #[test]
    fn key_handed_out_twice() {
        let mut l = Ledger::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        let c = l.insert(gpu(1, 0x20_0000, 0x100, 0x100));
        assert!(matches!(
            c[..],
            [Conflict::KeyReused {
                old_state: State::Live,
                ..
            }]
        ));
        assert_eq!(l.lookup(0x10_0000), None);
        assert_eq!(l.lookup(0x20_0000).unwrap().key, AllocKey::new(1));
    }

    #[test]
    fn parked_frees() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        let a = l.take(AllocKey::new(1)).unwrap();
        let _set_aside = a; // the C holds it N frames; the ledger keeps it as freed
        assert_eq!(l.state(AllocKey::new(1)), Some(State::Freed));
        let a = l.unpark(AllocKey::new(1)).unwrap();
        assert!(l.unpark(AllocKey::new(1)).is_none()); // once
        q.retire(a.retire(RetireStamp::from_raw(3)));
        assert_eq!(collect(&mut l, &mut q, 3), vec![1]);
    }

    #[test]
    fn adopted_frees_still_retire() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        let a = l.adopt_freed(AllocKey::new(7), MemClass::GpuOnly, Owner::default());
        assert_eq!(l.state(AllocKey::new(7)), Some(State::Queued));
        q.retire(a.retire(RetireStamp::from_raw(2)));
        assert_eq!(collect(&mut l, &mut q, 2), vec![7]);
        assert_eq!(l.counts(), (0, 0));
    }

    #[test]
    fn ram_is_forgotten_at_once_gpu_is_not() {
        let mut l = Ledger::new();
        l.insert(NewAlloc {
            key: AllocKey::new(1),
            class: MemClass::CpuOnly,
            owner: Owner::default(),
            pieces: [None; 3],
        });
        l.insert(gpu(2, 0x10_0000, 0x100, 0x100));
        let ram = l.take(AllocKey::new(1)).unwrap();
        assert_eq!(l.forget_ram(ram).unwrap(), AllocKey::new(1));
        let g = l.take(AllocKey::new(2)).unwrap();
        let g = l.forget_ram(g).unwrap_err(); // a GPU allocation must be retired
        assert_eq!(g.key(), AllocKey::new(2));
        assert_eq!(l.counts(), (1, 1));
    }

    #[test]
    fn three_pieces() {
        let mut l = Ledger::new();
        let a = NewAlloc {
            key: AllocKey::new(1),
            class: MemClass::GpuWriteCpuRead,
            owner: Owner::default(),
            pieces: [
                Some(Piece {
                    role: Role::Gpu,
                    range: range(0x10_0000, 0x100),
                    size: 0x80,
                }),
                Some(Piece {
                    role: Role::Readback,
                    range: range(0x50_0000, 0x100),
                    size: 0x80,
                }),
                Some(Piece {
                    role: Role::Upload,
                    range: range(0x90_0000, 0x100),
                    size: 0x80,
                }),
            ],
        };
        assert!(l.insert(a).is_empty());
        assert_eq!(l.lookup(0x50_007f).unwrap().role, Role::Readback);
        assert_eq!(l.lookup(0x90_0000).unwrap().role, Role::Upload);
        let mut q = RetireQueue::new();
        free(&mut l, &mut q, 1, 1);
        collect(&mut l, &mut q, 1);
        assert_eq!(l.counts(), (0, 0));
    }

    #[test]
    fn translate_windows() {
        // r206/r210: 0x5_8d249000 lies in pager window A, a CPU reservation.
        let mut l = Ledger::new();
        assert!(l.add_window(Window {
            name: "pager window A",
            title_base: 0x5_0000_0000,
            len: 0x1_0000_0000,
            gpu: None,
            made: Owner::default(),
        }));
        assert!(l.add_window(Window {
            name: "pager window B",
            title_base: 0x7_0000_0000,
            len: 0x1000_0000,
            gpu: GpuVa::known(0x20_0000_0000),
            made: Owner::default(),
        }));
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        assert_eq!(
            l.translate(TitleVa::new(0x5_8d24_9000)),
            Err(Miss::CpuWindow {
                name: "pager window A",
                offset: 0x8d24_9000
            })
        );
        assert_eq!(
            l.translate(TitleVa::new(0x7_0000_0040)).map(GpuVa::get),
            Ok(0x20_0000_0040)
        );
        assert_eq!(
            l.translate(TitleVa::new(0x10_0010)).map(GpuVa::get),
            Ok(0x10_0010)
        );
        assert_eq!(l.translate(TitleVa::new(0x6_0000_0000)), Err(Miss::Unknown));
        assert!(!l.add_window(Window {
            name: "wraps",
            title_base: u64::MAX,
            len: 2,
            gpu: None,
            made: Owner::default(),
        }));
        assert!(!l.add_window(Window {
            name: "empty",
            title_base: 1,
            len: 0,
            gpu: None,
            made: Owner::default(),
        }));
        l.remove_window(0x5_0000_0000);
        assert_eq!(l.translate(TitleVa::new(0x5_8d24_9000)), Err(Miss::Unknown));
    }

    fn who(serial: u64, caller: u64, frame: u64) -> Owner {
        Owner {
            serial,
            caller,
            frame,
        }
    }

    /// The pager's windows of r206/r210: A is the title's CPU-only reservation
    /// 0x14bb10000..0x74bb10000, B follows it (393216 pages of 64 KiB) on GPU memory.
    fn pager_windows(l: &mut Ledger) {
        assert!(l.add_window(Window {
            name: MemClass::PagerWindowA.name(),
            title_base: 0x1_4bb1_0000,
            len: 393_216 * 0x1_0000,
            gpu: None,
            made: who(0, 0x1418_0000, 0),
        }));
        assert!(l.add_window(Window {
            name: MemClass::TitleRegion.name(),
            title_base: 0x7_4bb1_0000,
            len: 393_216 * 0x1_0000,
            gpu: GpuVa::known(0x30_0000_0000),
            made: who(0, 0x1418_0004, 0),
        }));
        assert_eq!(l.label(0x30_0000_0000, MemClass::PagerWindowB), 1);
    }

    #[test]
    fn the_freer_is_recorded_and_outlives_the_reclaim() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        let a = l.take(AllocKey::new(1)).unwrap();
        l.freed_by(AllocKey::new(1), who(1, 0x1455_0000, 40));
        l.queued(&a);
        q.retire(a.retire(RetireStamp::from_raw(5)));
        // Freed, retire pending: the hit names both.
        let h = l.lookup(0x10_0010).unwrap();
        assert_eq!(h.owner, who(1, 0x1001, 0));
        assert_eq!(h.freed, Some(who(1, 0x1455_0000, 40)));
        assert!(matches!(l.check(0x10_0010, 4), Err(Miss::Freed(_))));
        // Reclaimed: the index forgets it, the tomb keeps both.
        collect(&mut l, &mut q, 5);
        assert_eq!(l.lookup(0x10_0010), None);
        let t = l.tombs_at(0x10_0010, 4);
        assert_eq!(t.len(), 1);
        assert_eq!(
            (t[0].key, t[0].part, t[0].base, t[0].len),
            (AllocKey::new(1), "gpu", 0x10_0000, 0x100)
        );
        assert_eq!(t[0].life.made, who(1, 0x1001, 0));
        assert_eq!(t[0].life.freed, Some(who(1, 0x1455_0000, 40)));
        let v = crate::track::verdict(0x10_0010, &[&l]);
        assert_eq!(
            v[0],
            "va 0x100010: MISS: freed and reclaimed memory (use after free)"
        );
        assert_eq!(
            v[1],
            "  holds it: RECLAIMED gpu gpu-only gpu 0x100000..0x100100 (key 0x1, va +0x10): made by \
             0x1001 (serial 1, frame 0); freed by 0x14550000 (serial 1, frame 40)"
        );
        // A free that is not live records nothing; a live one is not marked freed.
        l.insert(gpu(2, 0x20_0000, 0x100, 0x100));
        l.freed_by(AllocKey::new(2), who(9, 9, 9));
        assert_eq!(l.lookup(0x20_0000).unwrap().freed, None);
    }

    #[test]
    fn the_tombs_are_bounded() {
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        for k in 1..=TOMBS + 10 {
            l.insert(gpu(k, 0x10_0000, 0x100, 0x100));
            free(&mut l, &mut q, k, k as u64);
            collect(&mut l, &mut q, k as u64);
        }
        let t = l.tombs_at(0x10_0000, 2);
        assert_eq!(t[0].key, AllocKey::new(TOMBS + 10)); // newest first
        assert_eq!(t[1].key, AllocKey::new(TOMBS + 9));
        assert_eq!(l.tombs_at(0x10_0000, usize::MAX).len(), TOMBS);
    }

    #[test]
    fn window_a_is_refused_window_b_translates() {
        let mut l = Ledger::new();
        pager_windows(&mut l);
        // r206/r210's fault address.
        assert_eq!(
            l.check(0x5_8d24_9000, 16),
            Err(Miss::CpuWindow {
                name: "pager-window-A",
                offset: 0x5_8d24_9000 - 0x1_4bb1_0000
            })
        );
        assert!(matches!(
            l.translate(TitleVa::new(0x5_8d24_9000)),
            Err(Miss::CpuWindow { .. })
        ));
        assert_eq!(l.check(0x7_4bb1_0040, 16), Ok(()));
        // A live allocation at a number inside window A is what the GPU reads: allowed, as
        // pc_title_view looks it up first.
        l.insert(gpu(1, 0x2_0000_0000, 0x100, 0x100));
        assert_eq!(l.check(0x2_0000_0010, 16), Ok(()));
        let v = crate::track::verdict(0x5_8d24_9000, &[&l]);
        assert!(v[0].contains("MISS: a CPU-only window's address"), "{v:?}");
        assert!(v[1].contains("CPU-ONLY window gpu pager-window-A 0x14bb10000..0x74bb10000"));
        assert!(v[1].contains("made by 0x14180000"));
        let v = crate::track::verdict(0x7_4bb1_0040, &[&l]);
        assert!(v[0].contains("OK: a title address"), "{v:?}");
        assert!(v[1].contains("pager-window-B") && v[1].contains("-> GPU 0x3000000040"));
    }

    #[test]
    fn regions_are_recorded_labelled_and_buried() {
        let mut l = Ledger::new();
        let key = AllocKey::new(REGION_KEY | 1);
        let region = NewAlloc {
            key,
            class: MemClass::Region,
            owner: who(0, 0x1460_0000, 7),
            pieces: [
                Some(Piece {
                    role: Role::Gpu,
                    range: range(0x1_2d19_0000, 0x1_0000),
                    size: 0x1_0000,
                }),
                None,
                None,
            ],
        };
        assert!(l.insert(region).is_empty());
        assert_eq!(l.label(0x1_2d19_0000, MemClass::AliasHeap), 1);
        assert_eq!(l.label(0x1_2d19_0010, MemClass::TexTiles), 0); // not a piece's start
        assert_eq!(l.check(0x1_2d19_a000, 0x10), Ok(()));
        assert!(matches!(
            l.check(0x1_2d19_fff0, 0x20),
            Err(Miss::PastEnd(_))
        ));
        assert!(l.remove_region(key, who(3, 0x1460_0100, 8)));
        assert!(!l.remove_region(key, who(3, 0x1460_0100, 8)));
        // r215's address, after its region went.
        assert_eq!(l.check(0x1_2d19_a000, 0x10), Err(Miss::Unknown));
        let v = crate::track::verdict(0x1_2d19_a000, &[&l]);
        assert!(v[1].contains("RECLAIMED gpu alias-heap gpu 0x12d190000..0x12d1a0000"));
        assert!(v[1].contains("freed by 0x14600100 (serial 3, frame 8)"), "{v:?}");
    }

    #[test]
    fn a_miss_names_its_neighbours() {
        let mut l = Ledger::new();
        l.insert(gpu(1, 0x10_0000, 0x100, 0x100));
        l.insert(gpu(2, 0x18_0000, 0x100, 0x100));
        l.insert(gpu(3, 0x40_0000, 0x100, 0x100)); // past 1 MiB
        let v = crate::track::verdict(0x17_0000, &[&l]);
        assert_eq!(v[0], "va 0x170000: MISS: in no record (not ours)");
        assert_eq!(v.len(), 3, "{v:?}");
        assert!(v[1].starts_with("  near: LIVE gpu gpu-only gpu 0x180000..0x180100"));
        assert!(v[2].contains("0x100000..0x100100"));
        let mut out = Vec::new();
        l.dump(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text.lines().count(), 5);
        assert!(text.contains("LIVE gpu gpu-only gpu 0x400000..0x400100 (key 0x3, va +0x0)"));
    }

    #[test]
    fn removed_windows_are_remembered() {
        let mut l = Ledger::new();
        pager_windows(&mut l);
        assert_eq!(l.remove_window_by(0x7_4bb1_0000, who(4, 0x1424_0000, 99)), 1);
        assert_eq!(l.check(0x7_4bb1_0040, 1), Err(Miss::Unknown));
        let t = l.tombs_at(0x7_4bb1_0040, 4);
        assert_eq!((t[0].name, t[0].part), ("pager-window-B", "title window"));
        assert_eq!(t[0].life.freed, Some(who(4, 0x1424_0000, 99)));
    }

    #[test]
    fn many_pieces_stay_consistent() {
        // Random allocations in a small VA space, freed and reclaimed at random: the index
        // always agrees with a brute-force scan of the live and freed pieces.
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        let mut rnd = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut l = Ledger::new();
        let mut q = RetireQueue::new();
        let mut model: Vec<(usize, u64, u64, bool)> = Vec::new(); // key, base, size, live
        let (mut next_key, mut stamp, mut completed) = (1usize, 1u64, 0u64);
        let mut queued: Vec<(usize, u64)> = Vec::new();
        for _ in 0..5_000 {
            match rnd() % 4 {
                0 | 1 => {
                    let base = 0x1_0000 + (rnd() % 64) * 0x100;
                    let size = 0x100 * (1 + rnd() % 3);
                    let overlaps = model
                        .iter()
                        .any(|&(_, b, s, _)| b < base + size && base < b + s);
                    if overlaps {
                        continue; // the allocator never overlaps; conflicts are tested above
                    }
                    assert!(l.insert(gpu(next_key, base, size, size)).is_empty());
                    model.push((next_key, base, size, true));
                    next_key += 1;
                }
                2 => {
                    if let Some(m) = model.iter_mut().filter(|m| m.3).nth((rnd() % 8) as usize) {
                        m.3 = false;
                        stamp += 1;
                        free(&mut l, &mut q, m.0, stamp);
                        queued.push((m.0, stamp));
                    }
                }
                _ => {
                    completed = (completed + rnd() % 3).min(stamp);
                    let back = collect(&mut l, &mut q, completed);
                    let want: Vec<usize> = queued
                        .iter()
                        .take_while(|&&(_, s)| s <= completed)
                        .map(|&(k, _)| k)
                        .collect();
                    assert_eq!(back, want);
                    queued.drain(..want.len());
                    model.retain(|m| !want.contains(&m.0));
                }
            }
            for va in (0x1_0000u64..0x1_0000 + 66 * 0x100).step_by(0x80) {
                let m = model.iter().find(|&&(_, b, s, _)| va >= b && va - b < s);
                let got = l.lookup(va);
                assert_eq!(got.map(|h| h.key.get()), m.map(|m| m.0), "va {va:#x}");
                if let (Some(h), Some(m)) = (got, m) {
                    assert_eq!(h.state == State::Live, m.3);
                }
            }
        }
    }
}
