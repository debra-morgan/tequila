//! The title's Bink movies (notes/bink.md). Bink2Scarlett.dll, the title's own, stays the decoder;
//! here are the RAM planes it decodes into (`planes`) and skipping movies: finish one-shot movies
//! and advance loops without decoding.
//!
//! - SCARLETT_SKIP_INTRO=1: the intro only, the first movie, if it has the intro's size and length.
//! - SCARLETT_SKIP_BINK=1: movies that do not loop; `all`: loops too. Wins over SCARLETT_SKIP_INTRO.
//!   Movies the game is played with (phone, cutscene screens, arcade games, effects) still play.
//!
//! With both unset nothing is wrapped. Wrappers take the movie first and at most three integer or
//! pointer arguments, so all four argument registers pass on unchanged. They are bound by rewriting
//! the exe's import slots, which the exe's own calls and port.dll's both go through.
//!
//! From PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/bink.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use crate::sys::{debug_line, locked, monotonic_ticks};

mod planes;
#[cfg(test)]
mod tests;

fn log(line: &str) {
    debug_line(&format!("bink: {line}"));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SkipBink {
    #[default]
    Off,
    Intro,
    NotLooping,
    All,
}

impl SkipBink {
    fn asked_by(self) -> &'static str {
        match self {
            SkipBink::Off => "off",
            SkipBink::Intro => "SCARLETT_SKIP_INTRO: the intro only",
            SkipBink::NotLooping => "SCARLETT_SKIP_BINK=1: movies that play once",
            SkipBink::All => "SCARLETT_SKIP_BINK=all: looping movies too",
        }
    }
}

/// `value` without surrounding blanks and one pair of double quotes.
fn word(value: &str) -> &str {
    let value = value.trim_matches([' ', '\t', '\r', '\n']);
    match value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        Some(inner) => inner.trim_matches([' ', '\t']),
        None => value,
    }
}

/// larp's switch::on: unset, empty or an off word is off; anything else is on.
fn switch_on(name: &str, value: Option<&str>) -> bool {
    let Some(value) = value else { return false };
    let is = |words: [&str; 4]| words.iter().any(|w| word(value).eq_ignore_ascii_case(w));
    if word(value).is_empty() || is(["0", "off", "false", "no"]) {
        return false;
    }
    if !is(["1", "on", "true", "yes"]) {
        log(&format!("{name}: \"{value}\" is not a switch word, read as on; use 1 or 0"));
    }
    true
}

fn asked_mode(skip_bink: Option<&str>, skip_intro: Option<&str>) -> SkipBink {
    if let Some(value) = skip_bink {
        match word(value) {
            "1" => return SkipBink::NotLooping,
            all if all.eq_ignore_ascii_case("all") => return SkipBink::All,
            "" | "0" => {}
            _ => log(&format!("SCARLETT_SKIP_BINK: \"{value}\" is none of 0, 1, all; ignored")),
        }
    }
    if switch_on("SCARLETT_SKIP_INTRO", skip_intro) { SkipBink::Intro } else { SkipBink::Off }
}

/// The start of the DLL's movie structure (HBINK).
#[repr(C)]
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    frame_num: u32,
    /// The title ends the movie when this reaches its frame count (player +0x208).
    last_frame_num: u32,
    frame_rate: u32,
    frame_rate_div: u32,
    read_error: u32,
    open_flags: u32,
}
const _: () = assert!(std::mem::offset_of!(Movie, last_frame_num) == 0x10);
const _: () = assert!(std::mem::offset_of!(Movie, open_flags) == 0x20);

const WILL_LOOP: u32 = 0x80;
const BINK_FROM_MEMORY: u32 = 0x0400_0000;

const INTRO: (u32, u32, u32) = (3840, 2160, 450);
/// The story's opening movie, always played.
const STORY_OPENING: (u32, u32, u32) = (2560, 1440, 2177);

/// Directories under `*/movies/<dir>/` that carry phone screens, cutscene screens, mission/CCTV
/// screens, arcade minigames, or HUD effects and must keep playing even when skipping videos.
const PROTECTED_DIRS: &[&[u8]] = &[
    b"snapmatic",
    b"text_messages",
    b"cutscene_exclusive",
    b"design_content_exclusive",
    b"cctv",
    b"misc",
    b"arcadegames",
    b"ffx",
];

/// Descriptor passed as the `name` argument to `BinkOpenWithOptions` once the title installs its
/// own OS file callbacks (`+0x442ea70`, `+0x199ef20`, `+0x1946480`).
#[repr(C)]
struct TitleOpenInfo {
    folder: *const c_char,
    index: u32,
    _pad: u32,
    full_path: *const c_char,
    movie: usize,
}
const _: () = assert!(std::mem::offset_of!(TitleOpenInfo, full_path) == 0x10);

const NAMES: [&CStr; 12] = [
    c"BinkClose",
    c"BinkWait",
    c"BinkShouldSkip",
    c"BinkDoFrame",
    c"BinkDoFrameAsync",
    c"BinkDoFrameAsyncMulti",
    c"BinkDoFrameAsyncWait",
    c"BinkNextFrame",
    c"BinkGoto",
    c"BinkOpen",
    c"BinkOpenWithOptions",
    c"BinkSetOSFileCallbacks",
];
const CLOSE: usize = 0;
const WAIT: usize = 1;
const NEXT_FRAME: usize = 7;
const GOTO: usize = 8;
const OPEN: usize = 9;
const OPEN_WITH_OPTIONS: usize = 10;
const SET_OS_FILE_CALLBACKS: usize = 11;

type Export = extern "win64" fn(*mut Movie, usize, usize, usize) -> usize;

const WRAPPERS: [Export; 12] = [
    close,
    wait,
    should_skip,
    do_frame,
    do_frame_async,
    do_frame_async_multi,
    do_frame_async_wait,
    next_frame,
    goto,
    open,
    open_with_options,
    set_os_file_callbacks,
];

static ORIGINALS: [AtomicUsize; 12] = [const { AtomicUsize::new(0) }; 12];
static HAS_OS_FILE_CALLBACKS: AtomicBool = AtomicBool::new(false);
static MOVIES: LazyLock<Mutex<Movies>> = LazyLock::new(Mutex::default);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenSource {
    /// Opened from disk under one of `PROTECTED_DIRS`.
    Protected,
    /// Opened from an in-memory buffer (`BINK_FROM_MEMORY`): used by the startup intro, HUD/UI
    /// effects, and preloaded interactive/phone clips.
    Memory,
    /// Opened from disk outside `PROTECTED_DIRS` (TV broadcasts, set dressing, credits, stinger).
    Disk,
}

#[derive(Debug, Default)]
struct MovieState {
    open: Option<OpenSource>,
    skip: Option<bool>,
    /// When a skipped loop's `BinkWait` next lets a frame through.
    due: i64,
}

#[derive(Default)]
struct Movies {
    mode: SkipBink,
    open: HashMap<usize, MovieState>,
    /// A movie was decided on: a later one is not the intro.
    first_seen: bool,
}

/// At process start, before title code: binds the wrappers the variables ask for.
///
/// # Safety
/// `exe_base` is 0 or the loaded exe, its imports bound and no thread of its own running yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bink_pc_skip_startup(exe_base: usize) {
    let var = |name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned());
    let mode = asked_mode(
        var("SCARLETT_SKIP_BINK").as_deref(),
        var("SCARLETT_SKIP_INTRO").as_deref(),
    );
    if mode == SkipBink::Off {
        return;
    }
    let Some(exports) = system::exports().filter(|_| exe_base != 0) else {
        log(&format!("{}: Bink2Scarlett.dll is not loaded; nothing is skipped", mode.asked_by()));
        return;
    };
    locked(&MOVIES).mode = mode;
    // SAFETY: the caller's exe.
    let bound = unsafe { bind(exe_base, &exports, system::write_slot) };
    log(&format!("{}: {bound} Bink imports wrapped", mode.asked_by()));
}

/// Points the exe's import slots that hold an address of `exports` (in `NAMES`' order, 0: not
/// exported) at the wrappers; how many.
///
/// # Safety
/// `exe` is a mapped PE32+ image with bound imports; `write` writes one of its slots.
unsafe fn bind(exe: usize, exports: &[usize; 12], write: impl Fn(*mut usize, usize) -> bool) -> usize {
    // SAFETY: the headers and the import table of a mapped image are readable.
    let word = |at: usize| unsafe { (at as *const u32).read_unaligned() } as usize;
    let nt = exe + word(exe + 0x3C);
    let imports = word(nt + 0x90);
    let mut bound = 0;
    let mut descriptor = exe + imports;
    while imports != 0 && word(descriptor + 0xC) != 0 {
        // SAFETY: an import descriptor's name is a string in the image.
        let dll = unsafe { CStr::from_ptr((exe + word(descriptor + 0xC)) as *const c_char) };
        let mut slot = (exe + word(descriptor + 0x10)) as *mut usize;
        descriptor += 0x14;
        if !dll.to_bytes().eq_ignore_ascii_case(b"Bink2Scarlett.dll") {
            continue;
        }
        loop {
            // SAFETY: a DLL's slots end with a zero one.
            let address = unsafe { slot.read() };
            if address == 0 {
                break;
            }
            if let Some(i) = exports.iter().position(|&export| export == address) {
                // Before the slot: a wrapper needs its original.
                ORIGINALS[i].store(address, Ordering::Release);
                if write(slot, WRAPPERS[i] as usize) {
                    bound += 1;
                } else {
                    log(&format!("the slot of {} could not be written", NAMES[i].to_string_lossy()));
                }
            }
            // SAFETY: not past the zero slot.
            slot = unsafe { slot.add(1) };
        }
    }
    bound
}

#[cfg(windows)]
mod system {
    use std::ffi::{c_char, c_void};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn VirtualProtect(at: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    }

    /// The DLL's addresses of `NAMES`, if it is loaded.
    pub fn exports() -> Option<[usize; 12]> {
        // SAFETY: NUL-terminated names; the exe's imports keep the DLL loaded.
        unsafe {
            let dll = GetModuleHandleA(c"Bink2Scarlett.dll".as_ptr());
            (!dll.is_null()).then(|| super::NAMES.map(|n| GetProcAddress(dll, n.as_ptr()) as usize))
        }
    }

    pub fn write_slot(slot: *mut usize, value: usize) -> bool {
        const PAGE_READWRITE: u32 = 4;
        let mut old = 0;
        // SAFETY: an import slot of the exe, made writable for the one write.
        unsafe {
            if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
                return false;
            }
            slot.write(value);
            VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut old);
        }
        true
    }
}

#[cfg(not(windows))]
mod system {
    pub fn exports() -> Option<[usize; 12]> {
        None
    }

    pub fn write_slot(_: *mut usize, _: usize) -> bool {
        false
    }
}

fn forward(i: usize, movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let address = ORIGINALS[i].load(Ordering::Acquire);
    // SAFETY: only a wrapper calls this, and a wrapper is only bound once
    // its original is stored; every wrapped export has this shape (see the
    // module comment).
    let original: Export = unsafe { std::mem::transmute::<usize, Export>(address) };
    original(movie, a, b, c)
}

fn classify_path_bytes(path: &[u8]) -> OpenSource {
    let mut parts = path
        .split(|&b| b == b'/' || b == b'\\')
        .filter(|segment| !segment.is_empty());
    while let Some(segment) = parts.next() {
        if segment.eq_ignore_ascii_case(b"movies") {
            if let Some(category) = parts.next()
                && PROTECTED_DIRS
                    .iter()
                    .any(|dir| category.eq_ignore_ascii_case(dir))
            {
                return OpenSource::Protected;
            }
            return OpenSource::Disk;
        }
    }
    OpenSource::Disk
}

/// Classifies a Bink open call from its `name` argument and `flags`.
///
/// # Safety
/// When `flags & BINK_FROM_MEMORY == 0` and `name_or_info` is non-null:
/// - if `os_callbacks` is true, `name_or_info` must point to a valid `TitleOpenInfo` whose
///   `full_path` (when non-null) is a NUL-terminated C string;
/// - otherwise, `name_or_info` must point to a NUL-terminated C string.
unsafe fn classify_open(name_or_info: usize, flags: u32, os_callbacks: bool) -> OpenSource {
    if flags & BINK_FROM_MEMORY != 0 {
        return OpenSource::Memory;
    }
    if name_or_info == 0 {
        return OpenSource::Disk;
    }
    let path_ptr = if os_callbacks {
        // SAFETY: caller contract above; the title's OS file open callback reads `full_path` at +0x10.
        unsafe { (*(name_or_info as *const TitleOpenInfo)).full_path }
    } else {
        name_or_info as *const c_char
    };
    if path_ptr.is_null() {
        return OpenSource::Disk;
    }
    // SAFETY: valid NUL-terminated C string per caller contract.
    classify_path_bytes(unsafe { CStr::from_ptr(path_ptr).to_bytes() })
}

fn should_skip_movie(
    shape: (u32, u32, u32),
    looping: bool,
    source: Option<OpenSource>,
    mode: SkipBink,
    first: bool,
) -> bool {
    let (width, height, frames) = shape;
    let asked_for = match mode {
        SkipBink::Off => false,
        SkipBink::Intro => return first && shape == INTRO,
        SkipBink::NotLooping => !looping,
        SkipBink::All => true,
    };
    if !asked_for || frames == 0 {
        return false;
    }
    if !looping && shape == INTRO {
        return true;
    }
    if shape == STORY_OPENING || width < height {
        return false;
    }
    !matches!(source, Some(OpenSource::Protected | OpenSource::Memory))
}

impl Movie {
    fn looping(&self) -> bool {
        self.open_flags & WILL_LOOP != 0
    }

    // The title holds its movie lock while catching up to a requested frame
    // (+0x2ef1dc, +0x442fa20). A loop pinned to its end can never reach frame 1.
    // BinkSetWillLoop updates open_flags at runtime, even after the skip decision.
    fn skip_frame(&mut self, export: usize, arg: usize) {
        let frame = if !self.looping() {
            self.frames
        } else {
            match export {
                NEXT_FRAME if self.frame_num >= self.frames => 1,
                NEXT_FRAME => self.frame_num + 1,
                GOTO => (arg as u32).clamp(1, self.frames),
                _ => self.frame_num.clamp(1, self.frames),
            }
        };
        self.frame_num = frame;
        self.last_frame_num = frame;
    }

    /// One frame's time in 100 ns ticks, between 1 tick and 1 s; 1/30 s without a rate.
    fn frame_ticks(&self) -> i64 {
        const SECOND: u64 = 10_000_000;
        if self.frame_rate == 0 || self.frame_rate_div == 0 {
            return (SECOND / 30) as i64;
        }
        let ticks = SECOND * u64::from(self.frame_rate_div) / u64::from(self.frame_rate);
        ticks.clamp(1, SECOND) as i64
    }
}

impl Movies {
    fn record_open(&mut self, movie: usize, source: OpenSource) {
        self.open.insert(movie, MovieState { open: Some(source), ..Default::default() });
    }

    /// Whether `movie` is skipped, decided once, on the first call that asks: by then its looping
    /// flag is set (`BinkSetWillLoop` comes first in the title's update, 1402ef0e0).
    fn decide(&mut self, movie: *mut Movie) -> bool {
        let state = self.open.entry(movie as usize).or_default();
        if let Some(skip) = state.skip {
            return skip;
        }
        // SAFETY: the title passes the handle the DLL opened; it points at
        // the movie structure, which starts with `Movie`.
        let m = unsafe { &*movie };
        let first = !std::mem::replace(&mut self.first_seen, true);
        let shape = (m.width, m.height, m.frames);
        let skip = should_skip_movie(shape, m.looping(), state.open, self.mode, first);
        state.skip = Some(skip);
        let what = if skip { "skipped" } else { "plays" };
        let looping = if m.looping() { ", looping" } else { "" };
        let source = state.open;
        log(&format!(
            "{what} a movie: {}x{}, {} frames{looping} ({source:?})",
            m.width, m.height, m.frames
        ));
        if self.mode == SkipBink::Intro && first && !skip {
            log(&format!("SCARLETT_SKIP_INTRO: the first movie is not the intro {INTRO:?}: nothing is skipped"));
        }
        skip
    }

    fn skipped(&mut self, movie: *mut Movie, export: usize, arg: usize) -> bool {
        if movie.is_null() {
            return false;
        }
        let skip = self.decide(movie);
        if skip {
            // SAFETY: the open movie is valid as above. The wrappers serialize
            // frame updates under the movies lock and bypass the decoder.
            unsafe { (*movie).skip_frame(export, arg) };
        }
        skip
    }

    /// `BinkWait` of a skipped movie: 0, show the next frame; a loop waits (1) between frames at
    /// its own rate, so its player does not spin.
    fn pace(&mut self, movie: *mut Movie, now: i64) -> usize {
        // SAFETY: as in `decide`.
        let m = unsafe { &*movie };
        let state = self.open.entry(movie as usize).or_default();
        if m.looping() {
            if now < state.due {
                return 1;
            }
            state.due = now + m.frame_ticks();
        }
        0
    }
}

/// Whether an open movie will be skipped, decided now if no call has asked yet.
fn will_skip(movie: *mut Movie) -> bool {
    let mut movies = locked(&MOVIES);
    movies.mode != SkipBink::Off && !movie.is_null() && movies.decide(movie)
}

extern "win64" fn set_os_file_callbacks(
    open_cb: *mut Movie,
    close_cb: usize,
    read_cb: usize,
    seek_cb: usize,
) -> usize {
    // Bink2Scarlett.dll (+0x4a60) takes four register arguments and falls back to its built-in
    // OS file callbacks if any of the four is null.
    HAS_OS_FILE_CALLBACKS.store(
        !open_cb.is_null() && close_cb != 0 && read_cb != 0 && seek_cb != 0,
        Ordering::Release,
    );
    forward(SET_OS_FILE_CALLBACKS, open_cb, close_cb, read_cb, seek_cb)
}

extern "win64" fn open(name: *mut Movie, flags: usize, b: usize, c: usize) -> usize {
    // The title only imports BinkOpenWithOptions; treat plain BinkOpen as taking a C path string.
    // SAFETY: `name` and `flags` come directly from the caller's `BinkOpen` call.
    let source = unsafe { classify_open(name as usize, flags as u32, false) };
    let result = forward(OPEN, name, flags, b, c);
    if result != 0 {
        locked(&MOVIES).record_open(result, source);
    }
    result
}

extern "win64" fn open_with_options(
    name_or_info: *mut Movie,
    options: usize,
    flags: usize,
    c: usize,
) -> usize {
    let os_callbacks = HAS_OS_FILE_CALLBACKS.load(Ordering::Acquire);
    // SAFETY: `name_or_info` and `flags` come directly from the caller's `BinkOpenWithOptions` call.
    let source = unsafe { classify_open(name_or_info as usize, flags as u32, os_callbacks) };
    let result = forward(OPEN_WITH_OPTIONS, name_or_info, options, flags, c);
    if result != 0 {
        locked(&MOVIES).record_open(result, source);
    }
    result
}

extern "win64" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    locked(&MOVIES).open.remove(&(movie as usize));
    forward(CLOSE, movie, a, b, c)
}

extern "win64" fn wait(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let mut movies = locked(&MOVIES);
    if movies.skipped(movie, WAIT, a) {
        return movies.pace(movie, monotonic_ticks());
    }
    drop(movies);
    forward(WAIT, movie, a, b, c)
}

macro_rules! wrapper {
    ($name:ident, $i:expr, $skipped:expr) => {
        extern "win64" fn $name(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
            if locked(&MOVIES).skipped(movie, $i, a) {
                return $skipped;
            }
            forward($i, movie, a, b, c)
        }
    };
}

// A skipped movie: nothing to skip, decoding done at once.
wrapper!(should_skip, 2, 0);
wrapper!(do_frame, 3, 0);
wrapper!(do_frame_async, 4, 1);
wrapper!(do_frame_async_multi, 5, 1);
wrapper!(do_frame_async_wait, 6, 1);
wrapper!(next_frame, NEXT_FRAME, 0);
wrapper!(goto, GOTO, 0);
