//! The port's glue around larp's xg module: the C ABI gives what larp_formats::texture gives,
//! and the import targets are larp's computer. larp's own tests are in modules/xg.rs.

use std::ptr::{null, null_mut};

use larp_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};

use crate::modules::xg::{Computer, ResourceDesc};
use crate::*;

const LINEAR: u32 = 1;
const SW: u32 = 0x100;

#[allow(clippy::too_many_arguments)]
fn init(dimension: u32, width: u64, height: u32, depth: u16, mips: u16, format: u32, layout: u32, flags: u32) -> (i32, PortXgTexture) {
    let mut t = PortXgTexture::default();
    // SAFETY: room for one texture.
    let r = unsafe { yeet_xg_texture_init(&mut t, dimension, width, height, depth, mips, format, 1, layout, flags) };
    (r, t)
}

fn bytes(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

#[test]
fn texture_init_gives_larp_texture_layouts() {
    let mut checked = 0;
    for (dimension, dim) in [(2, Dimension::Tex1d), (3, Dimension::Tex2d), (4, Dimension::Tex3d)] {
        for format in [2, 10, 28, 40, 45, 56, 61, 71, 77, 98, 118] {
            for sw in [0, 1, 2, 5, 6, 9, 10, 17, 18, 21, 22, 23, 24, 25, 26, 27] {
                for (w, h, d, mips) in [(1, 1, 1, 1), (37, 19, 3, 0), (256, 128, 6, 4), (1000, 600, 2, 0)] {
                    let h = if dimension == 2 { 1 } else { h };
                    let want = Texture::new(&TextureDesc {
                        dimension: dim,
                        width: w,
                        height: h,
                        depth_or_array: d,
                        mips,
                        format,
                        samples: 1,
                        swizzle: Swizzle(sw),
                    });
                    let (r, got) = init(dimension, w.into(), h, d as u16, mips as u16, format, SW | sw, 0);
                    let Ok(want) = want else {
                        assert_eq!((r, got), (YEET_XG_INVALID, PortXgTexture::default()));
                        continue;
                    };
                    assert_eq!(r, YEET_XG_OK);
                    assert_eq!((got.planes as usize, got.size, got.alignment), (want.planes.len(), want.size, want.alignment));
                    for (p, w) in got.plane.iter().zip(&want.planes) {
                        let l = &w.layout;
                        assert_eq!((p.size, p.slice_size, p.alignment, p.slices), (l.size, l.slice_size, l.alignment, l.slices));
                        assert_eq!((p.first_tail_mip, p.addressable != 0, p.thick != 0), (l.first_tail_mip, l.addressable(), l.thick));
                        assert_eq!(p.desc.mips as usize, l.mips.len());
                        for (m, lm) in p.mip.iter().zip(&l.mips) {
                            assert_eq!((m.width, m.height, m.depth, m.pitch, m.rows, m.offset), (lm.width, lm.height, lm.depth, lm.pitch, lm.rows, lm.offset));
                            assert_eq!(m.in_tail != 0, lm.tail.is_some());
                            if let Some(t) = lm.tail {
                                assert_eq!((m.tail_offset, m.tail_x, m.tail_y, m.tail_z), (t.offset, t.x, t.y, t.z));
                            }
                        }
                        // SAFETY: a plane yeet_xg_texture_init made.
                        assert_eq!(unsafe { yeet_xg_bytes_from(p, 1) }, l.bytes_from(1));
                    }
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 500, "{checked}");
}

#[test]
fn layout_words_as_the_computer_reads_them() {
    // 0: the suggested mode (4KB_S for a plain 2D texture), 1 row major, 0x100 | mode.
    assert_eq!(init(3, 64, 64, 1, 1, 28, 0, 0).1.plane[0].desc.swizzle, 5);
    assert_eq!(init(3, 64, 64, 1, 1, 28, 0, 1).1.plane[0].desc.swizzle, 27);
    assert_eq!(init(3, 64, 64, 1, 1, 45, 0, 2).1.plane[0].desc.swizzle, 24);
    assert_eq!(init(2, 64, 1, 1, 1, 28, 0, 0).1.plane[0].desc.swizzle, 0);
    assert_eq!(init(3, 64, 64, 1, 1, 28, LINEAR, 0).1.plane[0].desc.swizzle, 0);
    assert_eq!(init(3, 64, 64, 1, 1, 28, SW | 9, 0).1.plane[0].desc.swizzle, 9);
    // Separate stencil: two planes.
    let (_, ds) = init(3, 64, 64, 1, 1, 45, 0, 2);
    assert_eq!((ds.planes, ds.plane_stencil, ds.plane[1].desc.element_bytes), (2, [0, 1], 1));
    for (dimension, width, layout) in [(3, 64, 0x200), (3, 64, 2), (3, 1 << 32, 0), (1, 64, 0), (5, 64, 0)] {
        assert_eq!(init(dimension, width, 64, 1, 1, 28, layout, 0), (YEET_XG_INVALID, PortXgTexture::default()));
    }
    // SAFETY: a null `out` is refused.
    assert_eq!(unsafe { yeet_xg_texture_init(null_mut(), 3, 64, 64, 1, 1, 28, 1, 0, 0) }, YEET_XG_INVALID);
}

#[test]
fn detile_is_larps() {
    for (dimension, w, h, d, format, sw) in [(3, 300, 200, 3, 28, 5), (3, 1024, 512, 1, 71, 9), (3, 17, 9, 2, 56, 10), (4, 40, 24, 9, 28, 5), (2, 500, 1, 4, 10, 0)] {
        let (r, t) = init(dimension, w, h, d, 0, format, SW | sw, 0);
        assert_eq!(r, YEET_XG_OK);
        let p = &t.plane[0];
        let tiled = bytes(p.size as usize, w as u32);
        let layout = Texture::new(&TextureDesc {
            dimension: [Dimension::Tex1d, Dimension::Tex2d, Dimension::Tex3d][dimension as usize - 2],
            width: w as u32,
            height: h,
            depth_or_array: d.into(),
            mips: 0,
            format,
            samples: 1,
            swizzle: Swizzle(sw),
        })
        .unwrap()
        .planes
        .remove(0)
        .layout;
        for mip in 0..p.desc.mips {
            let m = &p.mip[mip as usize];
            let row = (m.width * p.desc.element_bytes) as usize + 8;
            let depth = row * m.height as usize;
            let n = depth * m.depth as usize;
            let slices = if dimension == 4 { 1 } else { d as u32 };
            for slice in 0..slices {
                let (mut got, mut want) = (vec![0xaa; n], vec![0xaa; n]);
                layout.detile(&tiled, mip, slice, &mut want, row, depth).unwrap();
                // SAFETY: the buffers have the lengths passed.
                let r = unsafe { yeet_xg_detile(p, tiled.as_ptr(), tiled.len() as u64, mip, slice, got.as_mut_ptr(), n as u64, row as u64, depth as u64) };
                assert_eq!(r, YEET_XG_OK);
                assert!(got == want, "{w}x{h}x{d} format {format} mode {sw} mip {mip} slice {slice}");
            }
        }
    }
}

#[test]
fn detile_refusals() {
    let mut out = [0u8; 64];
    let (_, xor) = init(3, 64, 64, 1, 1, 28, SW | 27, 0);
    assert_eq!(xor.plane[0].addressable, 0);
    let tiled = vec![0u8; xor.plane[0].size as usize];
    // SAFETY: the buffers have the lengths passed (or null).
    unsafe {
        assert_eq!(yeet_xg_detile(&xor.plane[0], tiled.as_ptr(), tiled.len() as u64, 0, 0, out.as_mut_ptr(), 64, 256, 0), YEET_XG_UNSUPPORTED);
        let (_, plain) = init(3, 64, 64, 1, 1, 28, SW | 5, 0);
        assert_eq!(yeet_xg_detile(&plain.plane[0], tiled.as_ptr(), tiled.len() as u64, 0, 0, out.as_mut_ptr(), 64, 256, 0), YEET_XG_TOO_SMALL);
        assert_eq!(yeet_xg_detile(&plain.plane[0], tiled.as_ptr(), 16, 0, 0, out.as_mut_ptr(), 64, 256, 0), YEET_XG_TOO_SMALL);
        assert_eq!(yeet_xg_detile(null(), tiled.as_ptr(), 16, 0, 0, out.as_mut_ptr(), 64, 256, 0), YEET_XG_INVALID);
        assert_eq!(yeet_xg_detile(&plain.plane[0], null(), 16, 0, 0, out.as_mut_ptr(), 64, 256, 0), YEET_XG_INVALID);
        assert_eq!(yeet_xg_detile(&PortXgPlane::default(), tiled.as_ptr(), 16, 0, 0, out.as_mut_ptr(), 64, 256, 0), YEET_XG_INVALID);
        assert_eq!(yeet_xg_bytes_from(null(), 0), 0);
    }
}

type Tiling = extern "win64" fn(*mut Computer, *mut u32, *mut [u8; 12], *mut [u32; 3], *mut u32, u32, *mut [u8; 12]) -> i32;
type Release = extern "win64" fn(*mut Computer) -> u32;

/// What the title's 1403441f0 does with the import (0x140344235..0x14034426a): the computer,
/// slot 0x50 with room for 16 subresource tilings from 0, slot 0x08.
fn title_tiling(desc: &ResourceDesc) -> (u32, [u8; 12], u32, Vec<[u8; 12]>) {
    let mut c = null_mut();
    assert_eq!(yeet_xg_create_texture_computer(desc, &mut c), 0);
    // SAFETY: a computer: its first field is its vtable, 13 function addresses.
    let vtable = unsafe { *(c as *const *const [usize; 13]) };
    // SAFETY: slots 0x50 and 0x08 have these types (modules/xg.rs).
    let (tiling, release): (Tiling, Release) = unsafe { (std::mem::transmute::<usize, Tiling>((*vtable)[10]), std::mem::transmute::<usize, Release>((*vtable)[1])) };
    let (mut tiles, mut packed, mut shape, mut count, mut subs) = (0, [0; 12], [0; 3], 16, vec![[0u8; 12]; 16]);
    assert_eq!(tiling(c, &mut tiles, &mut packed, &mut shape, &mut count, 0, subs.as_mut_ptr()), 0);
    assert_eq!(release(c), 0);
    subs.truncate(count as usize);
    (tiles, packed, count, subs)
}

#[test]
fn the_title_tiling_call_gets_tile_counts() {
    // R95 (src/textures/1403441f0's old rewrite): the slot's first output is the texture's tile
    // count (title +0x1a), divided by the array size for +0x1c.
    let desc = ResourceDesc {
        dimension: 3,
        alignment: 0,
        width: 2048,
        height: 2048,
        depth_or_array: 1,
        mips: 12,
        format: 71,
        samples: 1,
        quality: 0,
        layout: SW | 10,
        flags: 0,
    };
    let (tiles, packed, count, subs) = title_tiling(&desc);
    let (_, t) = init(3, 2048, 2048, 1, 12, 71, SW | 10, 0);
    assert_eq!(u64::from(tiles), t.plane[0].size >> 16);
    assert_eq!(u32::from(packed[0]), t.plane[0].first_tail_mip);
    assert_eq!(u32::from(packed[1]), 12 - t.plane[0].first_tail_mip);
    assert_eq!(count, t.plane[0].first_tail_mip);
    // Mip 0: 2048 / 4 = 512 blocks of 8 bytes a side, 64 KiB tiles of 128x64 blocks.
    assert_eq!(subs[0][..4], 4u32.to_le_bytes());
    assert_eq!(subs[0][4..6], 8u16.to_le_bytes());
    // The title's 1D probe gets one tile (larp #6242).
    let probe = ResourceDesc { dimension: 2, width: 1, height: 1, mips: 0, format: 0, layout: SW | 10, flags: 0x300000, ..desc };
    assert_eq!(title_tiling(&probe).0, 1);
}

#[test]
fn suggested_modes() {
    let desc = |dimension, flags| ResourceDesc {
        dimension,
        alignment: 0,
        width: 64,
        height: 64,
        depth_or_array: 1,
        mips: 1,
        format: 28,
        samples: 1,
        quality: 0,
        layout: 0,
        flags,
    };
    for (dimension, flags, mode) in [(2, 0, 0), (3, 0, 5), (4, 0, 5), (3, 1, 27), (3, 2, 24), (3, 3, 24)] {
        let mut out = 0;
        assert_eq!(yeet_xg_suggest_swizzle_mode(&desc(dimension, flags), 0, &mut out), 0);
        assert_eq!(out, SW | mode);
    }
    assert_ne!(yeet_xg_suggest_swizzle_mode(null(), 0, null_mut()), 0);
}

#[test]
fn larps_registry_entry_names_the_two_imports() {
    let m = crate::modules::xg::module();
    assert_eq!(m.dlls, ["xg_xs.dll"]);
    let names: Vec<_> = m.exports.iter().map(|e| e.name).collect();
    assert_eq!(names, ["XGCreateTextureComputer", "XGSuggestSwizzleMode"]);
}

#[test]
fn alloc_info_is_the_layouts_rounded_to_the_alignment() {
    let ask = |dimension, alignment| {
        let d = crate::alloc_info::ResourceDesc { dimension, alignment, width: 256, height: 128, depth_or_array: 1, mips: 0, format: 71, samples: 1, quality: 0, layout: 0, flags: 0 };
        let mut a = AllocInfo::default();
        // SAFETY: locals.
        (unsafe { pc_console_alloc_info(&d, &mut a) }, a)
    };
    let t = init(3, 256, 128, 1, 0, 71, 0, 0).1;
    assert_eq!(ask(3, 0), (1, AllocInfo { size: t.size.next_multiple_of(t.alignment), alignment: t.alignment }));
    assert_eq!(ask(3, 1 << 22), (1, AllocInfo { size: t.size.next_multiple_of(1 << 22), alignment: 1 << 22 }));
    assert_eq!(ask(3, (1 << 22) + 1).0, 0); // no power of two
    assert_eq!(ask(1, 0).0, 0); // a buffer
}
