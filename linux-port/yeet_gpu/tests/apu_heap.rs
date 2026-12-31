//! The APU heap (notes/rust-port.md "RAM allocators"): the Rust against the C it replaced.
//! tests/data/apu_heap_c.txt was written by tests/c/apu_heap_dump.c built with
//! src/audio/apu_heap_pc.c of commit d6e7db9 and run under Wine (tests/c/README). Every line is
//! one call with its inputs and the C's results; this replays each on the Rust exports, in
//! order, and compares. tests/data/apu_heap_wrap_c.txt is the one input where the C's rounding
//! wrapped; the Rust refuses it.

use core::ffi::c_void;
use yeet_gpu::ram::apu_heap::{
    ApuHeap, CreateError, apu_pc_alloc, apu_pc_create_heap, apu_pc_free, apu_pc_is_valid,
    apu_pc_map_apu, apu_pc_map_virtual, apu_pc_span,
};

const TABLE: &str = include_str!("data/apu_heap_c.txt");
const WRAP: &str = include_str!("data/apu_heap_wrap_c.txt");
const FILL_MAX: u32 = 0x100_0000;

static FOREIGN: [u8; 64] = [0; 64];

struct Replay {
    base: *mut u8,
}

impl Replay {
    fn foreign() -> *mut u8 {
        FOREIGN.as_ptr().cast_mut()
    }

    fn ptr(&self, t: &str) -> *mut u8 {
        match t {
            "null" => core::ptr::null_mut(),
            "foreign" => Self::foreign(),
            _ => {
                let off = usize::from_str_radix(&t[1..], 16).expect("a hex offset");
                assert!(!self.base.is_null(), "an offset before the heap: {t}");
                if t.starts_with('+') {
                    self.base.wrapping_add(off)
                } else {
                    self.base.wrapping_sub(off)
                }
            }
        }
    }

    fn text(&self, p: *const u8) -> String {
        if p.is_null() {
            "null".into()
        } else if p == Self::foreign() {
            "foreign".into()
        } else if self.base.is_null() {
            "?".into()
        } else if p >= self.base.cast_const() {
            format!("+{:x}", p as usize - self.base as usize)
        } else {
            format!("-{:x}", self.base as usize - p as usize)
        }
    }
}

fn hex(t: &str) -> u64 {
    u64::from_str_radix(t, 16).expect("hex")
}

#[test]
fn every_line_of_the_c_table_matches() {
    let mut r = Replay {
        base: core::ptr::null_mut(),
    };
    let mut counts = [0u32; 7];
    for (i, line) in TABLE.lines().enumerate() {
        let f: Vec<&str> = line.split(' ').collect();
        let got = match f[0] {
            "create" => {
                counts[0] += 1;
                let hr = apu_pc_create_heap(hex(f[1]) as u32, hex(f[2]) as u32);
                if hr == 0 {
                    r.base = apu_pc_map_apu(0x10000).cast();
                }
                format!("create {} {} {:08x}", f[1], f[2], hr as u32)
            }
            "alloc" => {
                counts[1] += 1;
                let (size, align, flags) = (hex(f[1]) as u32, hex(f[2]) as u32, hex(f[3]) as u32);
                let (out_null, apu_null) = (f[4] == "1", f[5] == "1");
                let mut p: *mut c_void = Replay::foreign().cast();
                let mut apu: u32 = 0xdead_beef;
                let hr = unsafe {
                    apu_pc_alloc(
                        if out_null {
                            core::ptr::null_mut()
                        } else {
                            &mut p
                        },
                        if apu_null {
                            core::ptr::null_mut()
                        } else {
                            &mut apu
                        },
                        size,
                        align,
                        flags,
                    )
                };
                let (pt, at, z);
                if hr == 0 {
                    pt = r.text(p.cast());
                    at = if apu_null {
                        "-".into()
                    } else {
                        format!("{apu:x}")
                    };
                    if size <= FILL_MAX {
                        let b = unsafe {
                            core::slice::from_raw_parts_mut(p.cast::<u8>(), size as usize)
                        };
                        z = u8::from(b.iter().all(|&x| x == 0)).to_string();
                        b.fill(0xa5);
                    } else {
                        z = "-".into();
                    }
                } else {
                    let kept = |w: bool| if w { "WRITTEN" } else { "kept" };
                    pt = if out_null {
                        "-".into()
                    } else {
                        kept(p != Replay::foreign().cast()).into()
                    };
                    at = if apu_null {
                        "-".into()
                    } else {
                        kept(apu != 0xdead_beef).into()
                    };
                    z = "-".into();
                }
                format!(
                    "alloc {} {} {} {} {} {:08x} {pt} {at} {z}",
                    f[1], f[2], f[3], f[4], f[5], hr as u32
                )
            }
            "free" => {
                counts[2] += 1;
                apu_pc_free(r.ptr(f[1]).cast());
                format!("free {}", f[1])
            }
            "mapv" => {
                counts[3] += 1;
                format!("mapv {} {:x}", f[1], apu_pc_map_virtual(r.ptr(f[1]).cast()))
            }
            "mapa" => {
                counts[4] += 1;
                let p = apu_pc_map_apu(hex(f[1]) as u32);
                format!("mapa {} {}", f[1], r.text(p.cast()))
            }
            "span" => {
                counts[5] += 1;
                let p = apu_pc_span(hex(f[1]) as u32, hex(f[2]) as usize);
                format!("span {} {} {}", f[1], f[2], r.text(p.cast()))
            }
            "valid" => {
                counts[6] += 1;
                let v = apu_pc_is_valid(r.ptr(f[1]).cast(), hex(f[2]) as u32);
                format!("valid {} {} {v}", f[1], f[2])
            }
            other => panic!("line {}: unknown call {other}", i + 1),
        };
        assert_eq!(got, line, "line {}", i + 1);
    }
    // The table is the one the dumper writes: every kind of call, thousands of allocs and frees.
    assert_eq!(counts[0], 7);
    assert!(counts[1] > 2000 && counts[2] > 3000, "{counts:?}");
    assert!(counts[3..].iter().all(|&n| n > 300), "{counts:?}");
}

/// The C made a heap with an empty cached zone from a cached size over 0xffff0000 (its u32
/// rounding wrapped to 0). The Rust refuses the size, and no heap exists after it.
#[test]
fn the_wrapping_create_is_refused() {
    let first = WRAP.lines().next().unwrap();
    assert_eq!(first, "create ffff0001 10000 00000000", "what the C did");
    let h = ApuHeap::new();
    assert_eq!(
        h.create(0xffff_0001, 0x1_0000),
        Err(CreateError::InvalidArg)
    );
    assert!(h.region().is_none());
    // Any cached size whose rounding would wrap.
    for c in [0xffff_0001u32, 0xffff_8000, 0xffff_ffff] {
        assert_eq!(h.create(c, 0), Err(CreateError::InvalidArg));
    }
}
