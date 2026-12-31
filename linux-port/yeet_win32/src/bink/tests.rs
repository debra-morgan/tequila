//! Which movies are skipped and how, against a stub DLL; the planes against a player made here.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::MutexGuard;

use super::planes::{Copied, FrameBuffers, Plane, Planes, TexLock};
use super::*;

/// The wrappers' state is the process's: one test at a time.
static ONE: Mutex<()> = Mutex::new(());

thread_local!(static CALLS: RefCell<[u32; 12]> = const { RefCell::new([0; 12]) });

/// The DLL's export `I`: counts the call, answers 7.
extern "win64" fn dll<const I: usize>(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
    CALLS.with_borrow_mut(|calls| calls[I] += 1);
    7
}

const DLL: [Export; 12] = [
    dll::<0>, dll::<1>, dll::<2>, dll::<3>, dll::<4>, dll::<5>,
    dll::<6>, dll::<7>, dll::<8>, dll::<9>, dll::<10>, dll::<11>,
];

fn calls(export: usize) -> u32 {
    CALLS.with_borrow(|calls| calls[export])
}

fn all_calls() -> u32 {
    CALLS.with_borrow(|calls| calls.iter().sum())
}

fn start(mode: SkipBink) -> MutexGuard<'static, ()> {
    let one = locked(&ONE);
    for (original, export) in ORIGINALS.iter().zip(DLL) {
        original.store(export as usize, Ordering::Release);
    }
    *locked(&MOVIES) = Movies { mode, ..Default::default() };
    HAS_OS_FILE_CALLBACKS.store(false, Ordering::Release);
    CALLS.set([0; 12]);
    one
}

fn movie(width: u32, height: u32, frames: u32, looping: bool) -> Movie {
    Movie {
        width,
        height,
        frames,
        frame_num: 1,
        last_frame_num: 1,
        frame_rate: 30,
        frame_rate_div: 1,
        read_error: 0,
        open_flags: 0x440 | if looping { WILL_LOOP } else { 0 },
    }
}

/// One update of the title's player (1402ef0e0's order).
fn update(m: &mut Movie) {
    do_frame_async_multi(m, 0, 0, 0);
    do_frame_async_wait(m, 0xffff_ffff, 0, 0);
    next_frame(m, 0, 0, 0);
    do_frame(m, 0, 0, 0);
}

fn frames(m: &Movie) -> (u32, u32) {
    (m.frame_num, m.last_frame_num)
}

#[test]
fn the_variables_say_what_is_skipped() {
    use SkipBink::*;
    for (skip_bink, skip_intro, mode) in [
        (None, None, Off),
        (Some(""), Some(""), Off),
        (Some("0"), Some("0"), Off),
        (None, Some("off"), Off),
        (None, Some(" No "), Off),
        (None, Some("false"), Off),
        (None, Some("1"), Intro),
        (None, Some("on"), Intro),
        (None, Some(" TRUE "), Intro),
        (None, Some("\"yes\""), Intro),
        (None, Some("\" off \""), Off),
        // Not a switch word: read as on.
        (None, Some("maybe"), Intro),
        (Some("1"), None, NotLooping),
        (Some(" ALL "), None, All),
        // SKIP_BINK wins.
        (Some("1"), Some("1"), NotLooping),
        (Some("0"), Some("1"), Intro),
        // Only 0, 1, all.
        (Some("yes"), None, Off),
        (Some("yes"), Some("1"), Intro),
    ] {
        assert_eq!(asked_mode(skip_bink, skip_intro), mode, "{skip_bink:?} {skip_intro:?}");
    }
}

#[test]
fn which_movies_are_skipped() {
    use OpenSource::*;
    use SkipBink::*;
    const MENU: (u32, u32, u32) = (1920, 1080, 300);
    let skips = |shape, looping, source, mode, first| should_skip_movie(shape, looping, source, mode, first);
    assert!(skips(INTRO, false, Some(Memory), Intro, true));
    assert!(skips(INTRO, true, None, Intro, true));
    assert!(!skips(INTRO, false, None, Intro, false));
    assert!(!skips((1920, 1080, 450), false, None, Intro, true));
    assert!(!skips((3840, 2160, 451), false, None, Intro, true));
    assert!(!skips(INTRO, false, None, Off, true));
    assert!(skips(MENU, false, None, NotLooping, false));
    assert!(!skips(MENU, true, None, NotLooping, false));
    assert!(skips(MENU, true, None, All, false));
    assert!(!skips((1920, 1080, 0), true, None, All, false));
    // What the game is played with stays, the intro does not.
    assert!(skips(INTRO, false, Some(Memory), NotLooping, false));
    assert!(skips(MENU, false, Some(Disk), NotLooping, false));
    for mode in [NotLooping, All] {
        assert!(!skips(MENU, false, Some(Memory), mode, false));
        assert!(!skips(MENU, false, Some(Protected), mode, false));
        assert!(!skips(STORY_OPENING, false, Some(Disk), mode, false));
        assert!(!skips((1080, 1920, 300), false, Some(Disk), mode, false));
    }
}

#[test]
fn an_opened_movie_is_known_by_its_folder() {
    assert_eq!(classify_path_bytes(b"platform:/movies/FFX/a"), OpenSource::Protected);
    assert_eq!(classify_path_bytes(b"x:\\movies\\cctv\\a"), OpenSource::Protected);
    assert_eq!(classify_path_bytes(b"platform:/movies/tv/misc"), OpenSource::Disk);
    assert_eq!(classify_path_bytes(b"misc/a"), OpenSource::Disk);
    let info = TitleOpenInfo {
        folder: std::ptr::null(),
        index: 0,
        _pad: 0,
        full_path: c"platform:/movies/misc/a".as_ptr(),
        movie: 0,
    };
    let info = &raw const info as usize;
    // SAFETY: the title's record, a C path, or a value the flag says not to read.
    unsafe {
        assert_eq!(classify_open(info, 0x440, true), OpenSource::Protected);
        assert_eq!(classify_open(c"movies/arcadegames/a".as_ptr() as usize, 0, false), OpenSource::Protected);
        assert_eq!(classify_open(1, BINK_FROM_MEMORY, true), OpenSource::Memory);
        assert_eq!(classify_open(0, 0, true), OpenSource::Disk);
    }
}

#[test]
fn the_open_wrapper_remembers_the_source() {
    let _one = start(SkipBink::All);
    let info = TitleOpenInfo {
        folder: std::ptr::null(),
        index: 0,
        _pad: 0,
        full_path: c"platform:/movies/ffx/a".as_ptr(),
        movie: 0,
    };
    set_os_file_callbacks(std::ptr::dangling_mut(), 1, 1, 1);
    // The stub's handle is 7.
    assert_eq!(open_with_options((&raw const info).cast_mut().cast(), 0, 0x440, 0), 7);
    assert_eq!(locked(&MOVIES).open[&7].open, Some(OpenSource::Protected));
    close(7 as *mut Movie, 0, 0, 0);
    assert!(locked(&MOVIES).open.is_empty());
    assert_eq!((calls(SET_OS_FILE_CALLBACKS), calls(OPEN_WITH_OPTIONS), calls(CLOSE)), (1, 1, 1));
}

#[test]
fn the_intro_is_skipped_if_it_comes_first() {
    let _one = start(SkipBink::Intro);
    let mut intro = movie(3840, 2160, 450, false);
    let mut menu = movie(3840, 2160, 450, false);
    update(&mut intro);
    assert_eq!(frames(&intro), (450, 450));
    assert_eq!(wait(&mut intro, 0, 0, 0), 0);
    assert_eq!(wait(&mut intro, 0, 0, 0), 0);
    assert_eq!(should_skip(&mut intro, 0, 0, 0), 0);
    assert_eq!(do_frame_async(&mut intro, 0, 0, 0), 1);
    assert_eq!(goto(&mut intro, 5, 0, 0), 0);
    assert_eq!(frames(&intro), (450, 450));
    assert_eq!(all_calls(), 0);
    close(&mut intro, 0, 0, 0);
    assert_eq!(calls(CLOSE), 1);
    // The same shape, but not the first.
    update(&mut menu);
    assert_eq!(frames(&menu), (1, 1));
    assert_eq!((calls(3), calls(NEXT_FRAME)), (1, 1));
}

#[test]
fn a_first_movie_that_is_not_the_intro_plays_and_so_do_the_rest() {
    let _one = start(SkipBink::Intro);
    let mut logo = movie(1920, 1080, 120, false);
    let mut intro = movie(3840, 2160, 450, false);
    update(&mut logo);
    update(&mut intro);
    assert_eq!((frames(&logo), frames(&intro)), ((1, 1), (1, 1)));
    assert_eq!(calls(3), 2);
}

#[test]
fn a_closed_movie_is_forgotten() {
    let _one = start(SkipBink::NotLooping);
    let mut once = movie(1920, 1080, 300, false);
    let mut turning = movie(1920, 1080, 240, true);
    update(&mut once);
    update(&mut turning);
    assert_eq!((frames(&once), frames(&turning)), ((300, 300), (1, 1)));
    assert_eq!(calls(3), 1);
    assert_eq!(wait(&mut turning, 0, 0, 0), 7);
    close(&mut once, 0, 0, 0);
    // Another movie at its address.
    once = movie(1920, 1080, 300, true);
    update(&mut once);
    assert_eq!(frames(&once), (1, 1));
}

#[test]
fn a_skipped_loop_goes_round_at_its_own_rate() {
    let _one = start(SkipBink::All);
    let mut m = movie(1920, 1080, 3, true);
    m.frame_rate = 1;
    let mut shown = Vec::new();
    for _ in 0..4 {
        update(&mut m);
        shown.push(m.last_frame_num);
    }
    assert_eq!(shown, [2, 3, 1, 2]);
    goto(&mut m, 3, 0, 0);
    assert_eq!(frames(&m), (3, 3));
    goto(&mut m, 0, 0, 0);
    assert_eq!(frames(&m), (1, 1));
    let mut movies = locked(&MOVIES);
    let second = 10_000_000;
    assert_eq!(movies.pace(&mut m, second), 0);
    assert_eq!(movies.pace(&mut m, second + 1), 1);
    assert_eq!(movies.pace(&mut m, 2 * second), 0);
    drop(movies);
    assert_eq!(all_calls(), 0);
}

#[test]
fn a_frames_time() {
    let time = |frame_rate, frame_rate_div| Movie { frame_rate, frame_rate_div, ..movie(1, 1, 1, true) }.frame_ticks();
    assert_eq!(time(25, 1), 400_000);
    assert_eq!(time(0, 1), 333_333);
    assert_eq!(time(30000, 1001), 333_666);
    assert_eq!(time(1, 5), 10_000_000);
    assert_eq!(time(u32::MAX, 1), 1);
}

#[test]
fn nothing_is_skipped_when_off() {
    let _one = start(SkipBink::Off);
    let mut intro = movie(3840, 2160, 450, false);
    update(&mut intro);
    assert_eq!(frames(&intro), (1, 1));
    assert_eq!(all_calls(), 4);
    // A null handle is the DLL's to answer.
    assert_eq!(wait(std::ptr::null_mut(), 0, 0, 0), 7);
    assert!(!will_skip(&mut intro));
}

#[test]
fn the_exes_slots_are_bound_by_address() {
    let _one = start(SkipBink::All);
    let mut image = vec![0u64; 0x60];
    let base = image.as_mut_ptr() as usize;
    let put = |at: usize, bytes: &[u8]| {
        // SAFETY: inside `image`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (base + at) as *mut u8, bytes.len()) }
    };
    let export = |i: usize| DLL[i] as usize;
    put(0x3C, &0x40u32.to_le_bytes());
    put(0x40 + 0x90, &0x100u32.to_le_bytes());
    put(0x100 + 0xC, &0x180u32.to_le_bytes());
    put(0x100 + 0x10, &0x200u32.to_le_bytes());
    put(0x114 + 0xC, &0x190u32.to_le_bytes());
    put(0x114 + 0x10, &0x240u32.to_le_bytes());
    put(0x180, b"other.dll\0");
    put(0x190, b"BINK2Scarlett.dll\0");
    put(0x200, &export(CLOSE).to_le_bytes());
    for (i, value) in [export(WAIT), 0x1234, export(GOTO)].into_iter().enumerate() {
        put(0x240 + 8 * i, &value.to_le_bytes());
    }
    let write = |slot: *mut usize, value| {
        // SAFETY: a slot of `image`.
        unsafe { slot.write(value) };
        true
    };
    // SAFETY: the image above.
    let bound = unsafe { bind(base, &DLL.map(|f| f as usize), write) };
    // SAFETY: inside `image`.
    let slot = |at: usize| unsafe { ((base + at) as *const usize).read() };
    assert_eq!(bound, 2);
    assert_eq!(slot(0x200), export(CLOSE), "another DLL's");
    assert_eq!(slot(0x240), WRAPPERS[WAIT] as usize);
    assert_eq!(slot(0x248), 0x1234);
    assert_eq!(slot(0x250), WRAPPERS[GOTO] as usize);
}

// The planes.

#[test]
fn plane_sizes() {
    let mut planes = Planes::default();
    let pitch = |planes: &mut Planes, size| planes.ram(1, size).map(|(_, pitch)| pitch);
    assert_eq!(pitch(&mut planes, [1920, 1080]), Some(2048));
    assert_eq!(pitch(&mut planes, [2560, 1440]), Some(2560));
    assert_eq!(pitch(&mut planes, [1, 1]), Some(256));
    assert_eq!(pitch(&mut planes, [0, 1080]), None);
    assert_eq!(pitch(&mut planes, [1920, 0]), None);
    assert_eq!(pitch(&mut planes, [u32::MAX, 1]), None);
    assert!(planes.ram(0, [1920, 1080]).is_none());
    let info = FrameBuffers { ya: [1920, 1080], crcb: [960, 540], ..buffers(3) };
    let sizes: Vec<_> = (0..5).map(|p| info.size(p)).collect();
    assert_eq!(sizes, [[1920, 1080], [960, 540], [960, 540], [1920, 1080], [1920, 1080]]);
}

#[test]
fn a_planes_ram_lives_as_long_as_its_size() {
    let mut planes = Planes::default();
    let (ram, pitch) = planes.ram(1, [300, 4]).unwrap();
    assert_eq!((ram as usize % 4096, pitch), (0, 512));
    // SAFETY: 512 * 4 bytes, live until the size changes.
    unsafe {
        assert!((0..2048).all(|i| *ram.add(i) == 0));
        ram.write_bytes(5, 2048);
        let (other, _) = planes.ram(2, [300, 4]).unwrap();
        assert_ne!(other, ram);
        assert_eq!(planes.ram(1, [300, 4]), Some((ram, 512)));
        assert_eq!(ram.add(2047).read(), 5, "kept, a reference frame");
        // Another size: a new texture at the address, with zeroed RAM of its own.
        let (ram, pitch) = planes.ram(1, [600, 8]).unwrap();
        assert_eq!(pitch, 768);
        assert!((0..768 * 8).all(|i| *ram.add(i) == 0));
    }
}

#[test]
fn a_set_is_copied_once() {
    let mut copied = Copied::default();
    assert!(copied.is_new(1, (9, 0, 1)));
    assert!(!copied.is_new(1, (9, 0, 1)));
    assert!(copied.is_new(1, (9, 1, 2)));
    assert!(copied.is_new(2, (9, 1, 2)));
    assert!(copied.is_new(1, (9, 1, 3)));
    copied.forget(1);
    assert!(copied.is_new(1, (9, 1, 3)));
    assert!(!copied.is_new(2, (9, 1, 2)));
}

fn buffers(sets: i32) -> FrameBuffers {
    let absent = Plane { buffer: std::ptr::null_mut(), present: 0, pitch: 0 };
    let present = Plane { present: 1, ..absent };
    FrameBuffers {
        sets,
        ya: [300, 4],
        crcb: [150, 2],
        current: 0,
        // Y, cR, cB.
        frames: [[present, present, present, absent, absent]; 3],
    }
}

/// The title's player, each texture object the address of an element of `_textures`.
struct Player {
    bytes: Box<[u64; 0x50]>,
    _textures: Box<[usize; 15]>,
}

impl Player {
    fn new(movie: *mut Movie, sets: i32) -> Player {
        let mut textures = Box::new([0usize; 15]);
        let at = textures.as_ptr() as usize;
        for (i, texture) in textures.iter_mut().enumerate() {
            *texture = at + 8 * i;
        }
        let mut player = Player { bytes: Box::new([0; 0x50]), _textures: textures };
        player.put(0x50, movie);
        player.put(0x58, buffers(sets));
        player.put(0x160, at);
        player.put(0x1b8, 1u8);
        player.put(0x1c4, 9u8);
        player
    }

    fn at(&mut self) -> *mut u8 {
        self.bytes.as_mut_ptr().cast()
    }

    fn put<T>(&mut self, offset: usize, value: T) {
        // SAFETY: a field inside `bytes`.
        unsafe { self.at().add(offset).cast::<T>().write(value) }
    }

    fn get<T: Copy>(&mut self, offset: usize) -> T {
        // SAFETY: as above.
        unsafe { self.at().add(offset).cast::<T>().read() }
    }
}

extern "win64" fn register(_: *mut c_void, _: *mut c_void) -> u64 {
    0
}

thread_local! {
    /// What the title's lock hands out, and the locked textures' bytes at each unlock.
    static STAGING: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static WRITTEN: RefCell<Vec<(usize, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}

extern "win64" fn tex_lock(lock: *mut TexLock) -> u8 {
    STAGING.with_borrow_mut(|staging| {
        *staging = vec![0xEE; 1024 * 4];
        // SAFETY: the caller's record; the staging outlives the lock.
        unsafe {
            (*lock).ptr = staging.as_mut_ptr();
            (*lock).row_pitch = 1024;
            (*lock).size = 1024 * 3 + 300;
        }
    });
    1
}

extern "win64" fn tex_unlock(lock: *mut TexLock) -> u64 {
    let bytes = STAGING.with_borrow(|staging| staging.clone());
    // SAFETY: the caller's record.
    let texture = unsafe { (*lock).texture };
    WRITTEN.with_borrow_mut(|written| written.push((texture, bytes)));
    0
}

#[test]
fn a_decoded_set_reaches_its_textures_once() {
    let _one = start(SkipBink::Off);
    let mut m = movie(300, 4, 100, false);
    let handle = &raw mut m;
    let mut player = Player::new(handle, 2);
    // SAFETY: a player as the title's.
    unsafe { planes::bink_pc_register_planes(player.at(), register) };
    let info: FrameBuffers = player.get(0x58);
    assert_eq!(player.get::<u8>(0x1b8), 0);
    assert_eq!((info.frames[0][0].pitch, info.frames[0][1].pitch), (512, 256));
    assert!(info.frames[0][3].buffer.is_null() && info.frames[2][0].buffer.is_null());
    // The DLL decodes a frame into set 1.
    let y = info.frames[1][0].buffer;
    for row in 0..4 {
        // SAFETY: 4 rows of 512.
        unsafe { y.add(row * 512).write_bytes(row as u8 + 1, 512) };
    }
    player.put(0x6c, 1u32);
    let first: usize = player.get(0x160);
    // SAFETY: as above.
    let mut copies = || unsafe {
        WRITTEN.take();
        planes::bink_pc_write_back(player.at(), tex_lock, tex_unlock);
        WRITTEN.take()
    };
    let written = copies();
    let textures: Vec<usize> = written.iter().map(|w| w.0).collect();
    assert_eq!(textures, [5, 6, 7].map(|i| first + 8 * i));
    for (row, bytes) in written[0].1.chunks(1024).enumerate() {
        assert!(bytes[..300].iter().all(|&b| b == row as u8 + 1));
        assert!(bytes[300..].iter().all(|&b| b == 0xEE));
    }
    assert!(copies().is_empty(), "nothing decoded since");
    // SAFETY: the movie's own, still open.
    unsafe { (*handle).last_frame_num = 2 };
    assert_eq!(copies().len(), 3);
}

#[test]
fn a_skipped_movie_is_black() {
    let _one = start(SkipBink::Intro);
    let mut intro = movie(3840, 2160, 450, false);
    let mut player = Player::new(&mut intro, 2);
    // SAFETY: a player as the title's; the planes are 4 rows of 512 and 2 of 256.
    unsafe {
        planes::bink_pc_register_planes(player.at(), register);
        let [y, cr, cb, ..] = player.get::<FrameBuffers>(0x58).frames[0].map(|p| p.buffer);
        assert!((0..2048).all(|i| *y.add(i) == 0));
        assert!((0..512).all(|i| *cr.add(i) == 128 && *cb.add(i) == 128));
    }
    assert_eq!(all_calls(), 0);
}
