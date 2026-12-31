//! A texture's size and alignment as the console's GetResourceAllocationInfo gives them
//! (src/textures/console_alloc_pc.h).

use crate::{YEET_XG_OK, PortXgTexture, yeet_xg_texture_init};

/// D3D12_RESOURCE_DESC.
#[repr(C)]
pub struct ResourceDesc {
    pub dimension: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array: u16,
    pub mips: u16,
    pub format: u32,
    pub samples: u32,
    pub quality: u32,
    pub layout: u32,
    pub flags: u32,
}
const _: () = assert!(size_of::<ResourceDesc>() == 56);
const _: () = assert!(core::mem::offset_of!(ResourceDesc, format) == 32);

/// D3D12_RESOURCE_ALLOCATION_INFO.
#[repr(C)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct AllocInfo {
    pub size: u64,
    pub alignment: u64,
}

/// 1 and `*out` set for a texture (1D, 2D or 3D) the console layout code sizes; 0 otherwise. The
/// layout's own alignment unless more is asked, the size rounded up to it (larp-gpu resource.rs
/// `footprint`). The title keeps these sizes in its tables: tex_mip_class_register 1451fb680
/// sizes a mip class's set by it, and the mip commit reads that many bytes of the console-tiled
/// file, whose stream layer traps (int3 at 0x144ffd879) when a block is read short. A PC
/// driver's size differs (128x4 format 11: 0x2000 against the file's 0x4000, runs 79-81).
///
/// # Safety
/// `desc` points to a description, `out` to room for the answer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pc_console_alloc_info(desc: *const ResourceDesc, out: *mut AllocInfo) -> i32 {
    // SAFETY: the caller's.
    let d = unsafe { &*desc };
    if !(2..=4).contains(&d.dimension) {
        return 0;
    }
    let mut t = PortXgTexture::default();
    // SAFETY: room for one texture.
    let r = unsafe {
        yeet_xg_texture_init(&mut t, d.dimension, d.width, d.height, d.depth_or_array, d.mips, d.format, d.samples, d.layout, d.flags)
    };
    let alignment = d.alignment.max(t.alignment);
    if r != YEET_XG_OK || t.size == 0 || !alignment.is_power_of_two() {
        return 0;
    }
    // SAFETY: the caller's.
    unsafe { out.write(AllocInfo { size: t.size.next_multiple_of(alignment), alignment }) };
    1
}
