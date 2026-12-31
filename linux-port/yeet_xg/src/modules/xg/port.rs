//! PORT (added, rust/larp/PORT-CHANGES.md): port.dll's entry points into larp's xg module (the
//! parent, unchanged) and larp_formats::texture.
//!
//! - `yeet_xg_create_texture_computer`, `yeet_xg_suggest_swizzle_mode`: the PC targets of the
//!   console imports xg_xs.dll!XGCreateTextureComputer and XGSuggestSwizzleMode
//!   (src/port/imports.tsv). They are larp's functions under the port's export names.
//! - `yeet_xg_texture_init`, `yeet_xg_bytes_from`, `yeet_xg_detile`: the C ABI of
//!   src/textures/yeet_xg.h. The port's texture code asks them for the console layout of the
//!   bytes it untiles at load, through the same description rules as the computer (the parent's
//!   `texture`: layout word, mip limit) and the same larp_formats::texture layouts.
//!
//! A child module so it reaches the parent's private `texture`, `MIPS` and `This` without a
//! change to larp's code.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::addr_of;

use larp_formats::texture::{Desc, Dimension, Error, Layout, Swizzle};

use super::super::xgameruntime::HRESULT;
use super::{MIPS, ResourceDesc, This, XGCreateTextureComputer, XGSuggestSwizzleMode, texture};

/// The PC target of xg_xs.dll!XGCreateTextureComputer: larp's (xg.rs), with its 1D probe case
/// and vtable (Release 0x08, layout 0x10, element offset 0x30, copies 0x40 / 0x48, tiling
/// 0x50). The title calls it through its import thunk with the Windows x64 convention.
///
/// A panic inside larp's `extern "win64"` functions aborts (Rust 1.81+); they return
/// E_INVALIDARG for every description they cannot lay out instead.
#[unsafe(no_mangle)]
pub extern "win64" fn yeet_xg_create_texture_computer(desc: *const ResourceDesc, out: *mut This) -> HRESULT {
    XGCreateTextureComputer(desc, out)
}

/// The PC target of xg_xs.dll!XGSuggestSwizzleMode: larp's (xg.rs), `0x100 | mode`.
#[unsafe(no_mangle)]
pub extern "win64" fn yeet_xg_suggest_swizzle_mode(desc: *const ResourceDesc, flags: u32, out: *mut u32) -> HRESULT {
    XGSuggestSwizzleMode(desc, flags, out)
}

/// Results of the C ABI (yeet_xg.h). The numbers are those of the C copy it replaced
/// (xg_layout_pc.h `xg_result`), which the port's logs print.
pub const YEET_XG_OK: i32 = 0;
/// The description makes no texture, or a coordinate is outside it.
pub const YEET_XG_INVALID: i32 = 1;
/// A valid layout whose addressing is not implemented (pipe/bank XOR modes, MSAA).
pub const YEET_XG_UNSUPPORTED: i32 = 2;
/// A buffer is smaller than the layout or the rows need.
pub const YEET_XG_TOO_SMALL: i32 = 3;
/// larp's code panicked (a bug); caught here.
pub const YEET_XG_PANIC: i32 = 4;

/// D3D12_RESOURCE_DIMENSION numbers, as console descriptions carry them.
const TEX1D: u32 = 2;
const TEX2D: u32 = 3;
const TEX3D: u32 = 4;

/// One plane's description: larp_formats::texture::Desc with numbers for its enums.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PortXgPlaneDesc {
    /// 2 1D, 3 2D, 4 3D.
    pub dimension: u32,
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth: u32,
    pub mips: u32,
    pub element_bytes: u32,
    /// Texels per element side: 1, or 4 for block compression.
    pub block: u32,
    pub samples: u32,
    /// The hardware swizzle mode (addrlib ADDR_SW_*).
    pub swizzle: u32,
}

/// One mip: larp_formats::texture::Mip. Units: elements.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PortXgMip {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    /// Byte offset of its first block in the slice (the tail block's for a tail mip).
    pub offset: u64,
    /// 1 if the mip lies in the mip tail; then `tail_*` place it there.
    pub in_tail: u32,
    pub tail_offset: u32,
    pub tail_x: u32,
    pub tail_y: u32,
    pub tail_z: u32,
    pub pad: u32,
}

/// One plane: larp_formats::texture::Layout.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PortXgPlane {
    pub desc: PortXgPlaneDesc,
    pub block: [u32; 3],
    pub thick: u32,
    pub slices: u32,
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    pub first_tail_mip: u32,
    /// Layout::addressable: yeet_xg_detile can untile it.
    pub addressable: u32,
    pub mip: [PortXgMip; MIPS],
}

/// A texture: larp_formats::texture::Texture (at most two planes: data or depth, then stencil).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PortXgTexture {
    pub planes: u32,
    pub plane_stencil: [u32; 2],
    pub pad: u32,
    pub plane_offset: [u64; 2],
    pub plane: [PortXgPlane; 2],
    pub size: u64,
    pub alignment: u64,
}

// src/textures/yeet_xg.h has the same sizes (_Static_assert there).
const _: () = assert!(size_of::<PortXgPlaneDesc>() == 36);
const _: () = assert!(size_of::<PortXgMip>() == 56);
const _: () = assert!(size_of::<PortXgPlane>() == 928);
const _: () = assert!(size_of::<PortXgTexture>() == 1904);
const _: () = assert!(std::mem::offset_of!(PortXgPlane, mip) == 88);
const _: () = assert!(std::mem::offset_of!(PortXgTexture, plane) == 32);
const _: () = assert!(std::mem::offset_of!(PortXgTexture, size) == 1888);

fn code(e: Error) -> i32 {
    match e {
        Error::Invalid => YEET_XG_INVALID,
        Error::Unsupported => YEET_XG_UNSUPPORTED,
        Error::TooSmall => YEET_XG_TOO_SMALL,
    }
}

/// Runs `f`, catching a panic (port.dll is C: an unwind must not leave Rust).
fn guarded<T>(f: impl FnOnce() -> Result<T, i32>) -> Result<T, i32> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(YEET_XG_PANIC))
}

fn result(r: Result<(), i32>) -> i32 {
    r.err().unwrap_or(YEET_XG_OK)
}

fn dimension_number(d: Dimension) -> u32 {
    match d {
        Dimension::Tex1d => TEX1D,
        Dimension::Tex2d => TEX2D,
        Dimension::Tex3d => TEX3D,
    }
}

fn plane_out(l: &Layout) -> PortXgPlane {
    let d = &l.desc;
    let mut out = PortXgPlane {
        desc: PortXgPlaneDesc {
            dimension: dimension_number(d.dimension),
            width: d.width,
            height: d.height,
            depth: d.depth,
            mips: d.mips,
            element_bytes: d.element_bytes,
            block: d.block,
            samples: d.samples,
            swizzle: d.swizzle.0,
        },
        block: l.block,
        thick: u32::from(l.thick),
        slices: l.slices,
        slice_size: l.slice_size,
        size: l.size,
        alignment: l.alignment,
        first_tail_mip: l.first_tail_mip,
        addressable: u32::from(l.addressable()),
        ..PortXgPlane::default()
    };
    for (o, m) in out.mip.iter_mut().zip(&l.mips) {
        let t = m.tail.map_or([0; 4], |t| [t.offset, t.x, t.y, t.z]);
        *o = PortXgMip {
            width: m.width,
            height: m.height,
            depth: m.depth,
            pitch: m.pitch,
            rows: m.rows,
            depth_pitch: m.depth_pitch,
            offset: m.offset,
            in_tail: u32::from(m.tail.is_some()),
            tail_offset: t[0],
            tail_x: t[1],
            tail_y: t[2],
            tail_z: t[3],
            pad: 0,
        };
    }
    out
}

/// The layout `yeet_xg_texture_init` described in `d` (Layout::new of the same plane
/// description gives the same layout: the swizzle tables are static).
fn layout_of(d: &PortXgPlaneDesc) -> Result<Layout, i32> {
    let dimension = match d.dimension {
        TEX1D => Dimension::Tex1d,
        TEX2D => Dimension::Tex2d,
        TEX3D => Dimension::Tex3d,
        _ => return Err(YEET_XG_INVALID),
    };
    Layout::new(&Desc {
        dimension,
        width: d.width,
        height: d.height,
        depth: d.depth,
        mips: d.mips,
        element_bytes: d.element_bytes,
        block: d.block,
        samples: d.samples,
        swizzle: Swizzle(d.swizzle),
    })
    .map_err(code)
}

/// The plane description of `*l`, read alone (the C may leave the rest of the struct unset).
///
/// # Safety
/// `l` is null or points to a `PortXgPlane`.
unsafe fn plane_desc(l: *const PortXgPlane) -> Result<PortXgPlaneDesc, i32> {
    if l.is_null() {
        return Err(YEET_XG_INVALID);
    }
    // SAFETY: non-null, and the caller's plane; the description is nine u32s, no padding.
    Ok(unsafe { addr_of!((*l).desc).read() })
}

/// The console layout of a console description, as the texture computer lays it out: `layout`
/// is the description's Layout word (0 the suggested mode, 1 row major, `0x100 | mode`), `mips`
/// 0 the full chain, `samples` 0 one. Writes `*out` whole (zeros on failure).
///
/// # Safety
/// `out` is null or points to room for a `PortXgTexture`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yeet_xg_texture_init(
    out: *mut PortXgTexture,
    dimension: u32,
    width: u64,
    height: u32,
    depth_or_array: u16,
    mips: u16,
    format: u32,
    samples: u32,
    layout: u32,
    flags: u32,
) -> i32 {
    if out.is_null() {
        return YEET_XG_INVALID;
    }
    let desc = ResourceDesc {
        dimension,
        alignment: 0,
        width,
        height,
        depth_or_array,
        mips,
        format,
        samples,
        quality: 0,
        layout,
        flags,
    };
    let made = guarded(|| {
        let t = texture(&desc).ok_or(YEET_XG_INVALID)?;
        let mut o = PortXgTexture {
            planes: t.planes.len() as u32,
            size: t.size,
            alignment: t.alignment,
            ..PortXgTexture::default()
        };
        // Texture::new makes one plane, or two for a separate stencil.
        for (i, p) in t.planes.iter().enumerate().take(2) {
            o.plane_offset[i] = p.offset;
            o.plane_stencil[i] = u32::from(p.stencil);
            o.plane[i] = plane_out(&p.layout);
        }
        Ok(o)
    });
    let (texture, r) = match made {
        Ok(t) => (t, YEET_XG_OK),
        Err(e) => (PortXgTexture::default(), e),
    };
    // SAFETY: non-null, room for a PortXgTexture (the caller's contract).
    unsafe { out.write(texture) };
    r
}

/// Layout::bytes_from: the bytes from the plane's start that mip `first` and the smaller mips
/// take (the whole size where slices follow each other). 0 for a plane that is not one
/// `yeet_xg_texture_init` made.
///
/// # Safety
/// `l` is null or points to a `PortXgPlane`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yeet_xg_bytes_from(l: *const PortXgPlane, first: u32) -> u64 {
    // SAFETY: the caller's contract.
    let desc = unsafe { plane_desc(l) };
    guarded(|| Ok(layout_of(&desc?)?.bytes_from(first))).unwrap_or(0)
}

/// Layout::detile: untiles mip `mip` of array slice `slice` (3D: every depth slice of the mip,
/// `slice` 0) from `tiled` (the plane's bytes, at least yeet_xg_bytes_from of the mip) into
/// linear rows `row_pitch` bytes apart, depth slices `depth_pitch` apart.
///
/// # Safety
/// `l` is null or points to a `PortXgPlane`; `tiled` is null or readable for `tiled_len` bytes,
/// `linear` null or writable for `linear_len` bytes, the two apart.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yeet_xg_detile(
    l: *const PortXgPlane,
    tiled: *const u8,
    tiled_len: u64,
    mip: u32,
    slice: u32,
    linear: *mut u8,
    linear_len: u64,
    row_pitch: u64,
    depth_pitch: u64,
) -> i32 {
    // SAFETY: the caller's contract.
    let desc = unsafe { plane_desc(l) };
    result(guarded(|| {
        let layout = layout_of(&desc?)?;
        if tiled.is_null() || linear.is_null() {
            return Err(YEET_XG_INVALID);
        }
        let size = |n: u64| usize::try_from(n).map_err(|_| YEET_XG_INVALID);
        // SAFETY: the caller's contract: readable and writable for those lengths, apart.
        let (tiled, linear) = unsafe {
            (
                std::slice::from_raw_parts(tiled, size(tiled_len)?),
                std::slice::from_raw_parts_mut(linear, size(linear_len)?),
            )
        };
        layout
            .detile(tiled, mip, slice, linear, size(row_pitch)?, size(depth_pitch)?)
            .map_err(code)
    }))
}
