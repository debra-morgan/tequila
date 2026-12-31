//! The RAM the DLL decodes a movie's planes into, and their copy into the title's plane textures.
//! On the console the DLL decoded straight into the textures' memory through pointers the title
//! kept from one write lock (14442f760), and the title wrote the cache lines back (14532f140). Here
//! the planes are RAM, as the DLL reads earlier sets back as reference frames, and each newly
//! decoded set is copied through the title's texture lock.
//!
//! A skipped movie decodes nothing, yet the title draws it once before it sees the movie ended: its
//! planes are made black first (from PengVIn, GPL-3.0-or-later, rust/pengvin/LICENSE, commit
//! 868b0c8, crates/pengvin-hle/src/modules/bink/planes.rs, with the frame-buffer layout).

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

use super::Movie;
use crate::sys::locked;

/// BINKPLANE.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Plane {
    pub buffer: *mut u8,
    /// The movie has this plane.
    pub present: i32,
    pub pitch: u32,
}

/// Y, cR, cB, A, H.
pub(super) const PLANES: usize = 5;
pub(super) const MOST_SETS: usize = 3;

/// BINKFRAMEBUFFERS, as `+0x442f760` and `+0x1bc2de0` read it.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FrameBuffers {
    pub sets: i32,
    pub ya: [u32; 2],
    pub crcb: [u32; 2],
    /// The set the last decode wrote, which the title draws.
    pub current: u32,
    pub frames: [[Plane; PLANES]; MOST_SETS],
}
const _: () = assert!(size_of::<Plane>() == 0x10);
const _: () = assert!(std::mem::offset_of!(FrameBuffers, frames) == 0x18);
const _: () = assert!(size_of::<FrameBuffers>() == 0x108);

impl FrameBuffers {
    /// Width and height; `+0x1bc2de0` makes the plane textures from the same fields.
    pub fn size(&self, plane: usize) -> [u32; 2] {
        if plane == 1 || plane == 2 { self.crcb } else { self.ya }
    }
}

// The title's movie player.
const MOVIE: usize = 0x50;
const FRAME_BUFFERS: usize = 0x58;
/// The texture objects, `PLANES` per set.
const TEXTURES: usize = 0x160;
const NO_TEXTURES: usize = 0x198;
const REGISTER_AGAIN: usize = 0x1b8;
const STATE: usize = 0x1c4;
const PLAYING: u8 = 9;

/// The title's texture lock record.
#[repr(C)]
pub(super) struct TexLock {
    pub ptr: *mut u8,
    pub row_pitch: u32,
    depth_pitch: u32,
    unmap: u64,
    pub size: u32,
    _pad: [u32; 5],
    pub texture: usize,
    subresource: u32,
    mode: u32,
}
const _: () = assert!(std::mem::offset_of!(TexLock, texture) == 0x30);
const _: () = assert!(size_of::<TexLock>() == 0x40);
const WRITE: u32 = 2;

type Register = extern "win64" fn(*mut c_void, *mut c_void) -> u64;
type Lock = extern "win64" fn(*mut TexLock) -> u8;
type Unlock = extern "win64" fn(*mut TexLock) -> u64;

/// Zeroed, page-aligned RAM: the DLL's vector code wants alignment.
struct Ram {
    ptr: *mut u8,
    layout: Layout,
}
// SAFETY: plain memory of ours; who writes it when is the title's and the DLL's affair.
unsafe impl Send for Ram {}

impl Ram {
    fn new(bytes: usize) -> Option<Ram> {
        let layout = Layout::from_size_align(bytes, 4096).ok().filter(|_| bytes != 0)?;
        // SAFETY: not of size 0.
        let ptr = unsafe { alloc_zeroed(layout) };
        (!ptr.is_null()).then_some(Ram { ptr, layout })
    }
}

impl Drop for Ram {
    fn drop(&mut self) {
        // SAFETY: from `new`, freed once.
        unsafe { dealloc(self.ptr, self.layout) }
    }
}

/// The planes' RAM by texture object. The title keeps its plane textures for later movies of the
/// same size, and so does this.
#[derive(Default)]
pub(super) struct Planes(HashMap<usize, ([u32; 2], Ram)>);

impl Planes {
    /// `texture`'s RAM and its row pitch, the width rounded up to 256 as the console's and a copy's
    /// row; made on first use, and again for another size (a new texture at an old one's address).
    pub fn ram(&mut self, texture: usize, size: [u32; 2]) -> Option<(*mut u8, u32)> {
        let pitch = size[0].checked_next_multiple_of(256)?;
        if texture == 0 {
            return None;
        }
        let new = || Ram::new((pitch as usize).checked_mul(size[1] as usize)?);
        let ram = match self.0.entry(texture) {
            Entry::Occupied(e) if e.get().0 == size => &e.into_mut().1,
            Entry::Occupied(e) => {
                e.remove();
                &self.0.entry(texture).or_insert((size, new()?)).1
            }
            Entry::Vacant(e) => &e.insert((size, new()?)).1,
        };
        Some((ram.ptr, pitch))
    }
}

static RAM: LazyLock<Mutex<Planes>> = LazyLock::new(Mutex::default);

/// The last set copied for each player: the movie, the set and the movie's frame.
#[derive(Default)]
pub(super) struct Copied(HashMap<usize, (usize, u32, u32)>);

impl Copied {
    /// Whether the set is not the player's last one, which it is from here on. The title asks on
    /// every update of a playing movie, decoded or not (1402ef0e0).
    pub fn is_new(&mut self, player: usize, key: (usize, u32, u32)) -> bool {
        self.0.insert(player, key) != Some(key)
    }

    pub fn forget(&mut self, player: usize) {
        self.0.remove(&player);
    }
}

static COPIED: LazyLock<Mutex<Copied>> = LazyLock::new(Mutex::default);

/// The texture object of a plane.
///
/// # Safety
/// `player` is the title's, with textures.
unsafe fn texture(player: *mut u8, set: usize, plane: usize) -> usize {
    // SAFETY: the player holds `PLANES` textures per set.
    unsafe { player.add(TEXTURES).cast::<*const usize>().read().add(set * PLANES + plane).read() }
}

/// Each plane's byte for a black picture: Y, cR, cB, A, H. A = 0: a skipped movie with an alpha
/// plane covers nothing.
const BLACK: [u8; PLANES] = [0, 128, 128, 0, 0];

/// The title's 14442f760: gives the DLL a RAM plane for each plane of the movie.
///
/// # Safety
/// `player` is the title's movie player with an open movie; `register` is BinkRegisterFrameBuffers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bink_pc_register_planes(player: *mut u8, register: Register) {
    // SAFETY: fields of the title's player, which only this thread uses now.
    unsafe {
        if player.add(NO_TEXTURES).read() != 0 {
            return;
        }
        // Another movie: its first set is copied even if the last one left the same key.
        locked(&COPIED).forget(player as usize);
        let movie = player.add(MOVIE).cast::<*mut Movie>().read();
        let buffers = player.add(FRAME_BUFFERS).cast::<FrameBuffers>();
        let info = buffers.read();
        for set in 0..info.sets.clamp(0, MOST_SETS as i32) as usize {
            for plane in (0..PLANES).filter(|&p| info.frames[set][p].present != 0) {
                let texture = texture(player, set, plane);
                // As the console when its lock failed: the plane keeps what it held.
                if let Some((ram, pitch)) = locked(&RAM).ram(texture, info.size(plane)) {
                    (*buffers).frames[set][plane].buffer = ram;
                    (*buffers).frames[set][plane].pitch = pitch;
                }
            }
        }
        register(movie.cast(), buffers.cast());
        if super::will_skip(movie) {
            black(player);
        }
        player.add(REGISTER_AGAIN).write(0);
    }
}

/// Writes the set the title draws as a black picture: a skipped movie never decodes, so the title
/// never moves on from it.
///
/// # Safety
/// As `bink_pc_register_planes`.
unsafe fn black(player: *mut u8) {
    // SAFETY: the player's fields; the RAM is ours, `pitch` by the height long.
    unsafe {
        let info = player.add(FRAME_BUFFERS).cast::<FrameBuffers>().read();
        let set = info.current as usize;
        if set >= info.sets.clamp(0, MOST_SETS as i32) as usize {
            return;
        }
        for plane in (0..PLANES).filter(|&p| info.frames[set][p].present != 0) {
            let size = info.size(plane);
            if let Some((ram, pitch)) = locked(&RAM).ram(texture(player, set, plane), size) {
                ram.write_bytes(BLACK[plane], pitch as usize * size[1] as usize);
            }
        }
    }
}

/// The title's 14532f140: copies the set decoded last into its textures, once.
///
/// # Safety
/// `player` is the title's movie player; `lock` and `unlock` are its texture lock's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bink_pc_write_back(player: *mut u8, lock: Lock, unlock: Unlock) {
    // SAFETY: fields of the title's player; the planes hold what `bink_pc_register_planes` gave.
    unsafe {
        if player.add(NO_TEXTURES).read() != 0 || player.add(STATE).read() != PLAYING {
            return;
        }
        let info = player.add(FRAME_BUFFERS).cast::<FrameBuffers>().read();
        let set = info.current as usize;
        if set >= MOST_SETS {
            return;
        }
        let movie = player.add(MOVIE).cast::<*const Movie>().read();
        let frame = if movie.is_null() { 0 } else { (&raw const (*movie).last_frame_num).read() };
        if !locked(&COPIED).is_new(player as usize, (movie as usize, info.current, frame)) {
            return;
        }
        for (plane, from) in info.frames[set].iter().enumerate() {
            if from.present == 0 || from.buffer.is_null() {
                continue;
            }
            let mut to = TexLock {
                ptr: std::ptr::null_mut(),
                row_pitch: 0,
                depth_pitch: 0,
                unmap: 0,
                size: 0,
                _pad: [0; 5],
                texture: texture(player, set, plane),
                subresource: 0,
                mode: WRITE,
            };
            // A failed lock drops this plane for this frame.
            if lock(&mut to) != 0 {
                copy(&to, from, info.size(plane));
                unlock(&mut to);
            }
        }
    }
}

/// Copies the rows that fit into the lock's `size` bytes; the last one needs only its own bytes.
///
/// # Safety
/// `to` is `to.size` writable bytes, `from` holds `size`'s rows at its pitch.
unsafe fn copy(to: &TexLock, from: &Plane, size: [u32; 2]) {
    let [width, rows] = size.map(|n| n as usize);
    let (to_pitch, from_pitch) = (to.row_pitch as usize, from.pitch as usize);
    let room = to.size as usize;
    if to.ptr.is_null() || width == 0 || rows == 0 || width > to_pitch.min(from_pitch) || room < width {
        return;
    }
    let rows = rows.min((room - width) / to_pitch + 1);
    // SAFETY: `rows` rows fit both sides.
    unsafe {
        if to_pitch == from_pitch {
            to.ptr.copy_from_nonoverlapping(from.buffer, to_pitch * (rows - 1) + width);
            return;
        }
        for row in 0..rows {
            let from = from.buffer.add(row * from_pitch);
            to.ptr.add(row * to_pitch).copy_from_nonoverlapping(from, width);
        }
    }
}
