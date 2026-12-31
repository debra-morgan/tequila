//! Every function here against the one the title has now, called in the same process: Wine's
//! ucrtbase.dll and Microsoft's vcruntime140.dll (put the title's beside the test's exe). Results
//! are compared bit for bit, and errno with them.
//!
//! These build for Windows only and run under Wine (notes/crt.md has the commands). The ignored
//! ones take minutes, or measure.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt::Debug;
use std::hint::black_box;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::*;

unsafe extern "system" {
    fn LoadLibraryA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
}
unsafe extern "C" {
    fn _errno() -> *mut c_int;
    fn _set_invalid_parameter_handler(handler: Option<Handler>) -> Option<Handler>;
}
type Handler = unsafe extern "C" fn(*const u16, *const u16, *const u16, u32, usize);

unsafe extern "C" fn ignore(_: *const u16, _: *const u16, _: *const u16, _: u32, _: usize) {}

/// port.dll's C has it; the crate's tests need one to link.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
static title_base: usize = 0;

/// The runtime's function of that name.
fn theirs<F: Copy>(module: &CStr, name: &str) -> F {
    assert_eq!(size_of::<F>(), size_of::<usize>());
    let name_z = CString::new(name).expect("a name");
    // SAFETY: names; and the callers give the C type.
    unsafe {
        _set_invalid_parameter_handler(Some(ignore));
        let f = GetProcAddress(LoadLibraryA(module.as_ptr()), name_z.as_ptr());
        assert!(!f.is_null(), "{name} is missing");
        std::mem::transmute_copy(&f)
    }
}

/// `$f`, theirs, with the type of ours.
macro_rules! wine {
    ($name:expr, $type:ty) => {
        theirs::<$type>(c"ucrtbase.dll", $name)
    };
}
macro_rules! microsoft {
    ($name:expr, $type:ty) => {
        theirs::<$type>(c"vcruntime140.dll", $name)
    };
}

/// What `f` returns and leaves in errno.
fn errno_of<R>(f: impl FnOnce() -> R) -> (R, c_int) {
    // SAFETY: this thread's errno.
    unsafe {
        *_errno() = -1;
        let result = f();
        (result, *_errno())
    }
}

#[track_caller]
fn same<R: PartialEq + Debug>(what: impl FnOnce() -> String, ours: impl FnOnce() -> R, theirs: impl FnOnce() -> R) {
    let (ours, theirs) = (errno_of(ours), errno_of(theirs));
    if ours != theirs {
        panic!("{}: ours {ours:x?}, theirs {theirs:x?}", what());
    }
}

/// splitmix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn f64(&mut self) -> f64 {
        match self.below(8) {
            0 => f64::from_bits(self.next()),
            1 => self.pick(SPECIAL),
            2 => (self.below(4000) as f64 - 2000.0) / 2.0,
            3 => self.unit() * 2.0 - 1.0,
            4 => self.unit() * 0.25 + 0.9,
            5 => f64::from_bits(1f64.to_bits() - 32 + self.next() % 64),
            6 => self.pick(SPECIAL) * (1.0 + self.unit() * 1e-9),
            _ => self.unit() * 1500.0 - 750.0,
        }
    }

    fn f32(&mut self) -> f32 {
        match self.below(4) {
            0 => f32::from_bits(self.next() as u32),
            1 => self.pick(SPECIAL) as f32,
            _ => self.f64() as f32,
        }
    }

    fn text(&mut self, letters: &[u8], most: usize) -> Vec<u8> {
        let mut text: Vec<u8> = (0..self.below(most + 1)).map(|_| self.pick(letters)).collect();
        text.push(0);
        text
    }
}

const SPECIAL: &[f64] = &[
    0.0, -0.0, 1.0, -1.0, 0.5, -0.5, 1.5, 2.5, -1.5, 2.0, -2.0, 3.0, f64::INFINITY, f64::NEG_INFINITY,
    f64::NAN, -f64::NAN, f64::MIN_POSITIVE, -f64::MIN_POSITIVE, 5e-324, -5e-324, f64::MAX, f64::MIN, 1e-310,
    -1e-310, 709.78, 710.0, -745.0, -746.0, 1024.0, -1074.0, -1075.0, 88.72, 89.42, -103.9, -104.0, -126.0,
    -149.0, -150.0, 128.0, 1e300, 1e-300, std::f64::consts::PI, std::f64::consts::FRAC_PI_2,
    std::f64::consts::FRAC_PI_4, -std::f64::consts::PI, 4503599627370496.0, 9007199254740993.0, 1e22, 1e15,
    3.4028234663852886e38, 1.17549435e-38, 1e-45, 0.3333333333333333, 0.1, 0.01, 1e-5, 9.5, 99.5, 999999.5,
];

/// Whether the text has an exponent about as low as an int goes: Wine's sum wraps there and tiny
/// becomes infinite; here it is 0, as Microsoft's.
fn sinks(text: &[u8]) -> bool {
    text.windows(11).any(|w| b"eEdD".contains(&w[0]) && w[1] == b'-' && w[2..].iter().all(u8::is_ascii_digit))
}

/// Runs `f` with denormals flushed or not, as a game's threads may.
fn with_flush(flush: bool, f: impl FnOnce()) {
    let old = 0x1f80u32;
    let new = if flush { old | 0x8040 } else { old };
    // SAFETY: the bits for denormals only, put back after.
    unsafe {
        std::arch::asm!("ldmxcsr [{}]", in(reg) &new);
        f();
        std::arch::asm!("ldmxcsr [{}]", in(reg) &old);
    }
}

/// `f(random)` on eight threads, `rounds` each, in both modes.
fn on_threads(rounds: u64, f: impl Fn(&mut Random) + Sync) {
    std::thread::scope(|scope| {
        for thread in 0..8u64 {
            let f = &f;
            scope.spawn(move || {
                with_flush(thread & 1 == 1, || {
                    let mut random = Random(thread << 40);
                    for _ in 0..rounds {
                        f(&mut random);
                    }
                });
            });
        }
    });
}

type F32 = extern "win64" fn(f32) -> f32;
type F64 = extern "win64" fn(f64) -> f64;
type F32x2 = extern "win64" fn(f32, f32) -> f32;
type F64x2 = extern "win64" fn(f64, f64) -> f64;

macro_rules! table {
    ($type:ty: $($name:literal $f:ident)*) => { &[$(($name, math::$f as $type)),*] };
}

const ONE32: &[(&str, F32)] = table!(F32: "acosf" crt_acosf "asinf" crt_asinf "atanf" crt_atanf "cbrtf" crt_cbrtf
    "ceilf" crt_ceilf "cosf" crt_cosf "erff" crt_erff "exp2f" crt_exp2f "expf" crt_expf "log10f" crt_log10f
    "log2f" crt_log2f "logf" crt_logf "sinf" crt_sinf "sinhf" crt_sinhf "tanf" crt_tanf);
const ONE64: &[(&str, F64)] = table!(F64: "acos" crt_acos "asin" crt_asin "atan" crt_atan "cos" crt_cos "exp" crt_exp
    "exp2" crt_exp2 "log" crt_log "log2" crt_log2 "sin" crt_sin "tan" crt_tan);
const TWO32: &[(&str, F32x2)] = table!(F32x2: "atan2f" crt_atan2f "fmodf" crt_fmodf "powf" crt_powf
    "remainderf" crt_remainderf "nextafterf" crt_nextafterf);
const TWO64: &[(&str, F64x2)] = table!(F64x2: "atan2" crt_atan2 "fmod" crt_fmod "pow" crt_pow);

fn floats_of_one(step: usize) {
    let mut wrong = Vec::new();
    for &(name, ours) in ONE32 {
        let wine = wine!(name, F32);
        for flush in [false, true] {
            let found = std::sync::Mutex::new(Vec::new());
            std::thread::scope(|scope| {
                for thread in 0..8u64 {
                    let found = &found;
                    scope.spawn(move || {
                        with_flush(flush, || {
                            for x in ((thread << 29)..((thread + 1) << 29)).step_by(step) {
                                let x = x as u32;
                                let bits = |f: F32| errno_of(|| f(f32::from_bits(x)).to_bits());
                                let (a, b) = (bits(ours), bits(wine));
                                if a != b {
                                    found.lock().expect("no panic").push((x, a, b));
                                    break;
                                }
                            }
                        });
                    });
                }
            });
            let found = found.into_inner().expect("no panic");
            if !found.is_empty() {
                wrong.push(format!("{name} flush {flush}: x, ours, theirs: {:x?}", &found[..found.len().min(3)]));
            }
        }
        println!("{name}: done");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn one_float() {
    floats_of_one(1009);
}

/// All of them.
#[test]
#[ignore]
fn one_float_every() {
    floats_of_one(1);
}

fn doubles(rounds: u64) {
    let wrong = std::sync::Mutex::new(Vec::new());
    let note = |text: String| wrong.lock().expect("no panic").push(text);
    macro_rules! each {
        ($table:expr, $type:ty, |$r:ident, $f:ident| $call:expr, $shown:expr) => {
            for &(name, ours) in $table {
                let wine = wine!(name, $type);
                let failed = std::sync::atomic::AtomicBool::new(false);
                on_threads(rounds, |$r| {
                    let seed = $r.0;
                    let run = |$f: $type| {
                        let $r = &mut Random(seed);
                        errno_of(|| $call.to_bits())
                    };
                    let (a, b) = (run(ours), run(wine));
                    if a != b && !failed.swap(true, Ordering::Relaxed) {
                        let $r = &mut Random(seed);
                        note(format!("{name} {:x?}: ours {a:x?}, theirs {b:x?}", $shown));
                    }
                    $r.next();
                });
            }
        };
    }
    each!(ONE64, F64, |r, f| f(r.f64()), r.f64().to_bits());
    each!(TWO32, F32x2, |r, f| f(r.f32(), r.f32()), (r.f32().to_bits(), r.f32().to_bits()));
    each!(TWO64, F64x2, |r, f| f(r.f64(), r.f64()), (r.f64().to_bits(), r.f64().to_bits()));
    let wrong = wrong.into_inner().expect("no panic");
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn doubles_and_pairs() {
    doubles(100_000);
}

#[test]
#[ignore]
fn doubles_and_pairs_many() {
    doubles(25_000_000);
}

#[test]
fn other_math() {
    let nexttowardf = wine!("nexttowardf", extern "win64" fn(f32, f64) -> f32);
    let lroundf = wine!("lroundf", extern "win64" fn(f32) -> i32);
    let modf = wine!("modf", unsafe extern "win64" fn(f64, *mut f64) -> f64);
    let modff = wine!("modff", unsafe extern "win64" fn(f32, *mut f32) -> f32);
    let dtest = wine!("_dtest", unsafe extern "win64" fn(*const f64) -> i16);
    let fdtest = wine!("_fdtest", unsafe extern "win64" fn(*const f32) -> i16);
    let fdsign = wine!("_fdsign", extern "win64" fn(f32) -> c_int);
    on_threads(300_000, |r| {
        // Not to be folded: that would leave out what the thread does to denormals.
        let (x, y, z) = black_box((r.f32(), r.f64(), r.f32()));
        let what = || format!("{:x} {:x}", x.to_bits(), y.to_bits());
        same(what, || math::crt_nexttowardf(x, y).to_bits(), || nexttowardf(x, y).to_bits());
        let near = black_box(f64::from(x));
        same(what, || math::crt_nexttowardf(x, near).to_bits(), || nexttowardf(x, near).to_bits());
        same(what, || math::crt_lroundf(z), || lroundf(z));
        same(what, || math::crt_fdsign(x), || fdsign(x));
        // SAFETY: all of them ours.
        unsafe {
            same(what, || math::crt_dtest(&y), || dtest(&y));
            same(what, || math::crt_fdtest(&x), || fdtest(&x));
            let split = |f: unsafe extern "win64" fn(f64, *mut f64) -> f64| {
                let mut whole = 0.0;
                (f(y, &mut whole).to_bits(), whole.to_bits())
            };
            same(what, || split(math::crt_modf), || split(modf));
            let split = |f: unsafe extern "win64" fn(f32, *mut f32) -> f32| {
                let mut whole = 0.0;
                (f(x, &mut whole).to_bits(), whole.to_bits())
            };
            same(what, || split(math::crt_modff), || split(modff));
        }
    });
}

/// Memory whose last byte is the last of a page, with nothing behind it.
struct Edge(*mut u8);

impl Edge {
    const SIZE: usize = 0x4000;

    fn new() -> Self {
        unsafe extern "system" {
            fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        }
        // SAFETY: new memory; the page behind is reserved only.
        unsafe {
            let base = VirtualAlloc(std::ptr::null_mut(), Self::SIZE + 0x1000, 0x2000, 0x04);
            assert!(!VirtualAlloc(base, Self::SIZE, 0x1000, 0x04).is_null());
            Self(base.cast())
        }
    }

    /// `bytes` at the very end.
    fn hold<T: Copy>(&self, units: &[T]) -> *mut T {
        let size = size_of_val(units);
        // SAFETY: it fits.
        unsafe {
            let at = self.0.add(Self::SIZE - size);
            at.copy_from(units.as_ptr().cast(), size);
            at.cast()
        }
    }
}

thread_local!(static CASE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) });

/// Prints this thread's case when it faults: Rust's tests only say that the process is gone.
fn tell_faults() {
    unsafe extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*const *const u32) -> i32) -> *mut c_void;
        fn TerminateProcess(process: isize, code: u32) -> i32;
    }
    unsafe extern "system" fn told(info: *const *const u32) -> i32 {
        // SAFETY: the system's record.
        if unsafe { **info } == 0xc000_0005 {
            // SAFETY: the record: where, and the address it touched.
            let (at, touched) = unsafe { (*(*info).cast::<usize>().add(2), *(*info).cast::<usize>().add(5)) };
            // SAFETY: only an address.
            let ucrt = unsafe { LoadLibraryA(c"ucrtbase.dll".as_ptr()) }.addr();
            CASE.with_borrow(|case| {
                eprintln!("fault at {at:x} (ucrtbase from {ucrt:x}, a function here {:x}) touching {touched:x} in {case}", tell_faults as usize);
            });
            // SAFETY: this process.
            unsafe { TerminateProcess(-1, 5) };
        }
        0
    }
    // SAFETY: a handler for the whole run.
    unsafe { AddVectoredExceptionHandler(1, told) };
}

fn sign(x: c_int) -> c_int {
    x.signum()
}

const LETTERS: &[u8] = b"abcABC xX_0\xe4\xff\x80";

#[test]
fn strings() {
    type Compare = unsafe extern "win64" fn(*const u8, *const u8) -> c_int;
    type Bounded = unsafe extern "win64" fn(*const u8, *const u8, usize) -> c_int;
    type Wide = unsafe extern "win64" fn(*const u16, *const u16) -> c_int;
    type Span = unsafe extern "win64" fn(*const u8, *const u8) -> usize;
    type Find = unsafe extern "win64" fn(*const u8, *const u8) -> *const u8;
    type FindChar = unsafe extern "win64" fn(*const u8, c_int) -> *const u8;
    let compares: [(&str, Compare); 2] = [("strcmp", string::strcmp), ("_stricmp", string::stricmp)];
    let bounded: [(&str, Bounded); 2] = [("strncmp", string::strncmp), ("_strnicmp", string::strnicmp)];
    let wides: [(&str, Wide); 3] = [("wcscmp", string::wcscmp), ("wcscoll", string::wcscoll), ("_wcsicoll", string::wcsicoll)];
    let compares = compares.map(|(name, f)| (name, f, wine!(name, Compare)));
    let bounded = bounded.map(|(name, f)| (name, f, wine!(name, Bounded)));
    let wides = wides.map(|(name, f)| (name, f, wine!(name, Wide)));
    let strlen = wine!("strlen", unsafe extern "win64" fn(*const u8) -> usize);
    let wcslen = wine!("wcslen", unsafe extern "win64" fn(*const u16) -> usize);
    let wcsnicmp = wine!("_wcsnicmp", unsafe extern "win64" fn(*const u16, *const u16, usize) -> c_int);
    let strcspn = wine!("strcspn", Span);
    let strpbrk = wine!("strpbrk", Find);
    let strstr = microsoft!("strstr", Find);
    let strchr = microsoft!("strchr", FindChar);
    let strrchr = microsoft!("strrchr", FindChar);
    let wcsrchr = microsoft!("wcsrchr", unsafe extern "win64" fn(*const u16, u16) -> *const u16);
    let memchr = microsoft!("memchr", unsafe extern "win64" fn(*const u8, c_int, usize) -> *const u8);
    let memcmp = microsoft!("memcmp", Bounded);
    let (left, right) = (Edge::new(), Edge::new());
    let mut r = Random(1);
    for round in 0..400_000 {
        let most = [4, 20, 80][round % 3];
        let a = r.text(LETTERS, most);
        // Half of them alike up to somewhere.
        let mut b = if r.below(2) == 0 { a.clone() } else { r.text(LETTERS, most) };
        if b.len() > 1 && r.below(2) == 0 {
            let at = r.below(b.len() - 1);
            b[at] = if r.below(3) == 0 { b[at] ^ 0x20 } else { r.pick(LETTERS) };
            if b[at] == 0 {
                b[at] = b'a';
            }
        }
        let widen = |t: &[u8]| t.iter().map(|&c| if c > 0x80 { u16::from(c) * 7 } else { c.into() }).collect::<Vec<u16>>();
        let (wa, wb) = (widen(&a), widen(&b));
        let n = r.below(most + 4);
        let c = c_int::from(if r.below(6) == 0 { 0 } else { r.pick(LETTERS) });
        let c = if r.below(2) == 0 { c } else { c as u8 as i8 as c_int };
        let what = || format!("{a:?} {b:?} {n} {c}");
        // SAFETY: strings that end at the end of the readable memory.
        unsafe {
            let (p, q) = (left.hold(&a), right.hold(&b));
            for (name, ours, wine) in compares {
                same(|| format!("{name} {}", what()), || ours(p, q), || wine(p, q));
            }
            for (name, ours, wine) in bounded {
                same(|| format!("{name} {}", what()), || ours(p, q, n), || wine(p, q, n));
            }
            same(what, || string::strlen(p), || strlen(p));
            same(what, || string::strcspn(p, q), || strcspn(p, q));
            same(what, || string::strpbrk(p, q), || strpbrk(p, q));
            same(what, || string::strstr(p, q), || strstr(p, q));
            let part = right.hold(&b[b.len() - 1 - r.below(b.len().min(4))..]);
            same(what, || string::strstr(p, part), || strstr(p, part));
            same(what, || string::strchr(p, c), || strchr(p, c));
            // As a char: Microsoft's misses 0xe4 and finds -0x1c, depending on the alignment.
            let c = c_int::from(c as i8);
            same(what, || string::strrchr(p, c), || strrchr(p, c));
            same(what, || memory::memchr(p, c, a.len()), || memchr(p, c, a.len()));
            let q = right.hold(&b);
            let n = n.min(a.len()).min(b.len());
            same(what, || memory::memcmp(p, q, n), || memcmp(p, q, n));

            let (p, q) = (left.hold(&wa), right.hold(&wb));
            for (name, ours, wine) in wides {
                same(|| format!("{name} {}", what()), || sign(ours(p, q)), || sign(wine(p, q)));
                same(|| format!("{name} {}", what()), || ours(p, q), || wine(p, q));
            }
            same(what, || string::wcslen(p), || wcslen(p));
            same(what, || string::wcsnicmp(p, q, n), || wcsnicmp(p, q, n));
            let wc = if c > 0x80 { c as u16 * 7 } else { c as u16 };
            same(what, || string::wcsrchr(p, wc), || wcsrchr(p, wc));
        }
    }
}

#[test]
fn copies_of_strings() {
    type Copy2 = unsafe extern "win64" fn(*mut u8, *const u8) -> *mut u8;
    type Copy3 = unsafe extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8;
    type Safe = unsafe extern "win64" fn(*mut u8, usize, *const u8) -> c_int;
    let two = [("strcpy", string::strcpy as Copy2), ("strcat", string::strcat)].map(|(n, f)| (n, f, wine!(n, Copy2)));
    let three =
        [("strncpy", string::strncpy as Copy3), ("strncat", string::strncat)].map(|(n, f)| (n, f, wine!(n, Copy3)));
    let safe =
        [("strcpy_s", string::strcpy_s as Safe), ("strcat_s", string::strcat_s)].map(|(n, f)| (n, f, wine!(n, Safe)));
    let wcsncpy = wine!("wcsncpy", unsafe extern "win64" fn(*mut u16, *const u16, usize) -> *mut u16);
    let wcscat_s = wine!("wcscat_s", unsafe extern "win64" fn(*mut u16, usize, *const u16) -> c_int);
    let strncpy_s = wine!("strncpy_s", unsafe extern "win64" fn(*mut u8, usize, *const u8, usize) -> c_int);
    let source = Edge::new();
    let mut r = Random(2);
    for round in 0..300_000 {
        let most = [4, 20, 60][round % 3];
        let (old, text) = (r.text(LETTERS, most), r.text(LETTERS, most));
        let (size, n) = (r.below(most * 2 + 4), if r.below(8) == 0 { TRUNCATE } else { r.below(most + 4) });
        let what = || format!("{old:?} {text:?} {size} {n}");
        // SAFETY: 256 units are enough for all of them.
        unsafe {
            let from = source.hold(&text);
            let on = |f: &dyn Fn(*mut u8) -> usize| {
                let mut buffer = [0xaau8; 256];
                buffer[..old.len()].copy_from_slice(&old);
                let at = buffer.as_mut_ptr();
                let result = f(at);
                // An address, or an error.
                (result.wrapping_sub(if result > 0xffff { at.addr() } else { 0 }), buffer)
            };
            for (name, ours, wine) in two {
                let what = || format!("{name} {}", what());
                same(what, || on(&|at| ours(at, from).addr()), || on(&|at| wine(at, from).addr()));
            }
            for (name, ours, wine) in three {
                let n = n.min(100);
                let what = || format!("{name} {}", what());
                same(what, || on(&|at| ours(at, from, n).addr()), || on(&|at| wine(at, from, n).addr()));
            }
            for (name, ours, wine) in safe {
                let what = || format!("{name} {}", what());
                same(what, || on(&|at| ours(at, size, from) as usize), || on(&|at| wine(at, size, from) as usize));
                same(what, || ours(std::ptr::null_mut(), size, from), || wine(std::ptr::null_mut(), size, from));
                let null = std::ptr::null();
                same(what, || on(&|at| ours(at, size, null) as usize), || on(&|at| wine(at, size, null) as usize));
            }
            same(
                what,
                || on(&|at| string::strncpy_s(at, size, from, n) as usize),
                || on(&|at| strncpy_s(at, size, from, n) as usize),
            );
            let widen = |t: &[u8]| t.iter().map(|&c| u16::from(c) * 3).collect::<Vec<u16>>();
            let (wide_old, wide) = (widen(&old), widen(&text));
            let from = source.hold(&wide);
            let on = |f: &dyn Fn(*mut u16) -> usize| {
                let mut buffer = [0xaaaau16; 256];
                buffer[..wide_old.len()].copy_from_slice(&wide_old);
                (f(buffer.as_mut_ptr()), buffer)
            };
            let n = n.min(100);
            same(
                what,
                || on(&|at| (string::wcsncpy(at, from, n) == at).into()),
                || on(&|at| (wcsncpy(at, from, n) == at).into()),
            );
            same(
                what,
                || on(&|at| string::wcscat_s(at, size, from) as usize),
                || on(&|at| wcscat_s(at, size, from) as usize),
            );
        }
    }
}

#[test]
fn tokens() {
    type Token = unsafe extern "win64" fn(*mut u8, *const u8) -> *mut u8;
    type Safe = unsafe extern "win64" fn(*mut u8, *const u8, *mut *mut u8) -> *mut u8;
    let (strtok, strtok_s) = (wine!("strtok", Token), wine!("strtok_s", Safe));
    let mut r = Random(3);
    for _ in 0..100_000 {
        let text = r.text(b"ab, ;", 20);
        let marks = [r.text(b", ;", 2), r.text(b"a,", 2)];
        // SAFETY: ours.
        unsafe {
            let walk = |f: &dyn Fn(*mut u8, *const u8) -> *mut u8| {
                let mut copy = text.clone();
                let base = copy.as_mut_ptr();
                let mut found = Vec::new();
                for i in 0..24 {
                    let token = f(if i == 0 { base } else { std::ptr::null_mut() }, marks[i % 2].as_ptr());
                    found.push(if token.is_null() { usize::MAX } else { token.addr() - base.addr() });
                }
                (found, copy)
            };
            let what = || format!("{text:?} {marks:?}");
            same(what, || walk(&|s, d| string::strtok(s, d)), || walk(&|s, d| strtok(s, d)));
            let safe = |f: Safe| {
                let context = std::cell::Cell::new(std::ptr::null_mut());
                walk(&|s, d| f(s, d, context.as_ptr()))
            };
            same(what, || safe(string::strtok_s), || safe(strtok_s));
        }
    }
}

#[test]
fn characters() {
    type Kind = extern "win64" fn(c_int) -> c_int;
    let all: [(&str, Kind); 8] = [
        ("isalnum", string::isalnum),
        ("isalpha", string::isalpha),
        ("isdigit", string::isdigit),
        ("islower", string::islower),
        ("isspace", string::isspace),
        ("isxdigit", string::isxdigit),
        ("tolower", string::tolower),
        ("toupper", string::toupper),
    ];
    for (name, ours) in all {
        let wine = wine!(name, Kind);
        for c in -1..256 {
            same(|| format!("{name} {c}"), || ours(c), || wine(c));
        }
    }
}

#[test]
fn numbers_from_text() {
    type Signed = unsafe extern "win64" fn(*const u8, *mut *const u8, c_int) -> i64;
    type Unsigned = unsafe extern "win64" fn(*const u8, *mut *const u8, c_int) -> u64;
    type Long = unsafe extern "win64" fn(*const u8, *mut *const u8, c_int) -> i32;
    type UnsignedLong = unsafe extern "win64" fn(*const u8, *mut *const u8, c_int) -> u32;
    type Double = unsafe extern "win64" fn(*const u8, *mut *const u8) -> f64;
    type Float = unsafe extern "win64" fn(*const u8, *mut *const u8) -> f32;
    let signed = [wine!("_strtoi64", Signed), wine!("strtoll", Signed)];
    let unsigned = [wine!("_strtoui64", Unsigned), wine!("strtoull", Unsigned)];
    let strtol = wine!("strtol", Long);
    let strtoul = wine!("strtoul", UnsignedLong);
    let strtod = wine!("strtod", Double);
    let strtof = wine!("strtof", Float);
    let atof = wine!("atof", unsafe extern "win64" fn(*const u8) -> f64);
    let atoi = wine!("atoi", unsafe extern "win64" fn(*const u8) -> c_int);
    let atoll = wine!("atoll", unsafe extern "win64" fn(*const u8) -> i64);
    on_threads(400_000, |r| {
        let text = match r.below(6) {
            0 => r.text(b"0123456789", 30),
            1 => r.text(b" +-0123456789xXabfz\t\xe4", 24),
            2 => r.text(b"+-0123456789..eEdDpPxXinfatyINFATYa", 24),
            3 => {
                let mut text = r.text(b"0123456789", 30);
                text.pop();
                text.push(b'.');
                text.extend(r.text(b"0123456789", 40));
                text.pop();
                text.extend(format!("e{}\0", r.below(700) as i32 - 350).bytes());
                text
            }
            4 => {
                // Between two doubles: the halfway cases, and just beside them.
                let x = f64::from_bits(r.next() & !(1 << 63)).min(1e300);
                let mut text = format!("{:.1100}", halfway(x)).into_bytes();
                match r.below(3) {
                    0 => text.push(b'1'),
                    1 => {
                        text.truncate(text.iter().rposition(|&c| (b'1'..=b'9').contains(&c)).unwrap_or(0) + 1);
                        if let Some(last) = text.last_mut().filter(|c| **c > b'0') {
                            *last -= 1;
                        }
                    }
                    _ => {}
                }
                text.push(0);
                text
            }
            _ => format!("{:e} \0", r.f64()).into_bytes(),
        };
        if sinks(&text) {
            return;
        }
        let what = || format!("{:?}", String::from_utf8_lossy(&text));
        let s = text.as_ptr();
        let base = r.pick(&[0, 10, 16, 8, 2, 36, 7, 1, -1, 37]);
        // SAFETY: a string.
        unsafe {
            macro_rules! ended {
                ($ours:expr, $theirs:expr $(, $base:expr)?) => {{
                    let mut ends = [std::ptr::null::<u8>(); 2];
                    let [a, b] = &mut ends;
                    // The end is left alone on an error; and none is asked for as well.
                    same(what, || $ours(s, a $(, $base)?), || $theirs(s, b $(, $base)?));
                    assert_eq!(ends[0], ends[1], "{}", what());
                    let null = std::ptr::null_mut();
                    same(what, || $ours(s, null $(, $base)?), || $theirs(s, null $(, $base)?));
                }};
            }
            for wine in signed {
                ended!(convert::strtoi64, wine, base);
            }
            for wine in unsigned {
                ended!(convert::strtoui64, wine, base);
            }
            ended!(convert::strtol, strtol, base);
            ended!(convert::strtoul, strtoul, base);
            ended!(|s, end| convert::strtod(s, end).to_bits(), |s, end| strtod(s, end).to_bits());
            ended!(|s, end| convert::strtof(s, end).to_bits(), |s, end| strtof(s, end).to_bits());
            same(what, || convert::atof(s).to_bits(), || atof(s).to_bits());
            same(what, || convert::atoi(s), || atoi(s));
            same(what, || convert::atoll(s), || atoll(s));
        }
    });
}

/// `x` and half a unit of its last place, as text can say it but no double can: through the
/// digits of the two neighbours' mean at twice the size.
struct Halfway(f64);

fn halfway(x: f64) -> Halfway {
    Halfway(x)
}

impl std::fmt::Display for Halfway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // (x + next) / 2 by hand: the decimal digits of both, added and halved.
        let next = f64::from_bits(self.0.to_bits() + 1);
        let (a, b) = (format!("{:.1100}", self.0), format!("{next:.1100}"));
        let digits = |t: &str| t.bytes().filter(|&c| c != b'.').map(|c| c - b'0').collect::<Vec<u8>>();
        let (mut a_digits, b_digits) = (digits(&a), digits(&b));
        while a_digits.len() < b_digits.len() {
            a_digits.insert(0, 0);
        }
        let mut sum = vec![0u8; b_digits.len() + 1];
        let mut carry = 0;
        for i in (0..b_digits.len()).rev() {
            let s = a_digits[i] + b_digits[i] + carry;
            sum[i + 1] = s % 10;
            carry = s / 10;
        }
        sum[0] = carry;
        let mut rest = 0;
        for d in &mut sum {
            let v = rest * 10 + *d;
            *d = v / 2;
            rest = v % 2;
        }
        let mut text: String = sum.iter().map(|d| char::from(b'0' + d)).collect();
        text.insert(text.len() - 1100, '.');
        f.write_str(&text)
    }
}

#[test]
fn numbers_to_text() {
    type ToText = unsafe extern "win64" fn(c_int, *mut u8, c_int) -> *mut u8;
    let itoa = wine!("_itoa", ToText);
    let mut r = Random(4);
    for _ in 0..200_000 {
        let value = if r.below(2) == 0 { r.next() as i32 } else { r.below(2000) as i32 - 1000 };
        let radix = r.pick(&[10, 10, 16, 2, 8, 36, 3]);
        let run = |f: ToText| {
            let mut text = [0xaau8; 40];
            let at = text.as_mut_ptr();
            // SAFETY: room for 33 digits.
            (unsafe { f(value, at, radix) } == at, text)
        };
        same(|| format!("{value} {radix}"), || run(convert::itoa), || run(itoa));
    }
}

#[test]
fn sorting() {
    type Sort = unsafe extern "win64-unwind" fn(*mut c_void, usize, usize, Option<sort::Compare>);
    type Search =
        unsafe extern "win64-unwind" fn(*const c_void, *const c_void, usize, usize, Option<sort::Compare>) -> *const c_void;
    let (qsort, bsearch) = (wine!("qsort", Sort), wine!("bsearch", Search));
    /// By the first byte only, so equal elements can be told apart.
    unsafe extern "win64-unwind" fn by_first(a: *const c_void, b: *const c_void) -> c_int {
        // SAFETY: elements.
        unsafe { c_int::from(*a.cast::<u8>()) - c_int::from(*b.cast::<u8>()) }
    }
    let mut r = Random(5);
    for round in 0..60_000 {
        let size = r.pick(&[1, 2, 3, 4, 8, 12, 16, 24, 40]);
        let count = r.below([10, 40, 600][round % 3]);
        let kinds = r.pick(&[2, 10, 256]);
        let mut data: Vec<u8> = (0..count * size).map(|_| r.next() as u8).collect();
        for (i, element) in data.chunks_mut(size).enumerate() {
            element[0] = match round % 5 {
                0 => (i / 3) as u8,
                1 => (255 - i % 256) as u8,
                _ => r.below(kinds) as u8,
            };
        }
        let sorted = |f: Sort| {
            let mut data = data.clone();
            // SAFETY: the array.
            unsafe { f(data.as_mut_ptr().cast(), count, size, Some(by_first)) };
            data
        };
        same(|| format!("{count} of {size}"), || sorted(sort::qsort), || sorted(qsort));
        let data = sorted(qsort);
        let key = r.next() as u8;
        let search = |f: Search| {
            // SAFETY: the array.
            unsafe { f((&raw const key).cast(), data.as_ptr().cast(), count, size, Some(by_first)) }
        };
        same(|| format!("{key} in {count} of {size}"), || search(sort::bsearch), || search(bsearch));
    }
    let null = std::ptr::null_mut();
    for (base, count, size, compare) in
        [(null, 2, 4, Some(by_first as sort::Compare)), (null, 0, 4, Some(by_first)), (null, 0, 0, Some(by_first)), (null, 0, 4, None)]
    {
        let what = || format!("{base:?} {count} {size}");
        // SAFETY: refused before the array is read.
        unsafe {
            same(what, || sort::qsort(base, count, size, compare), || qsort(base, count, size, compare));
            if count == 0 {
                same(what, || sort::bsearch(null, base, count, size, compare), || bsearch(null, base, count, size, compare));
            }
        }
    }
}

#[test]
fn random_numbers() {
    let rand = wine!("rand", extern "win64" fn() -> c_int);
    let srand = wine!("srand", extern "win64" fn(u32));
    std::thread::spawn(move || {
        for seed in [None, Some(0), Some(1), Some(12345), Some(u32::MAX)] {
            if let Some(seed) = seed {
                sort::srand(seed);
                srand(seed);
            }
            for _ in 0..1000 {
                assert_eq!(sort::rand(), rand(), "{seed:?}");
            }
        }
    })
    .join()
    .expect("the same numbers");
}

#[test]
fn times() {
    use super::time::Tm;
    type Split = unsafe extern "win64" fn(*mut Tm, *const i64) -> c_int;
    type Join = unsafe extern "win64" fn(*mut Tm) -> i64;
    let gmtime64_s = wine!("_gmtime64_s", Split);
    let gmtime64 = wine!("_gmtime64", unsafe extern "win64" fn(*const i64) -> *const Tm);
    let mkgmtime64 = wine!("_mkgmtime64", Join);
    let difftime64 = wine!("_difftime64", extern "win64" fn(i64, i64) -> f64);
    let time64 = wine!("_time64", unsafe extern "win64" fn(*mut i64) -> i64);
    let empty = Tm { sec: 9, min: 9, hour: 9, mday: 9, mon: 9, year: 9, wday: 9, yday: 9, isdst: 9 };
    let edges = [0, -1, -43_200, -43_201, 0x7_9340_6fff, 0x7_9340_6fff + 1_605_600, 0x7_9340_6fff + 1_605_601, i64::MAX, i64::MIN];
    let mut r = Random(6);
    for round in 0..500_000 {
        let secs = match round {
            0..9 => edges[round],
            _ if r.below(8) == 0 => r.next() as i64 >> r.below(40),
            _ => (r.next() % 0x7_9358_f000) as i64 - 43_300,
        };
        // SAFETY: ours.
        unsafe {
            let split = |f: Split| {
                let mut tm = empty;
                (f(&mut tm, &secs), tm)
            };
            let what = || format!("{secs}");
            same(what, || split(super::time::gmtime64_s), || split(gmtime64_s));
            same(what, || super::time::gmtime64(&secs).as_ref().copied(), || gmtime64(&secs).as_ref().copied());
            let spread = [3, 100, 100_000, i32::MAX as usize][round % 4];
            let mut part = |around: i32| around.wrapping_add((r.next() as i32) % spread as i32);
            let tm = Tm {
                sec: part(30),
                min: part(30),
                hour: part(12),
                mday: part(15),
                mon: part(6),
                year: 70 + part(500) % 1100,
                wday: 9,
                yday: 9,
                isdst: 9,
            };
            let join = |f: Join| {
                let mut tm = tm;
                (f(&mut tm), tm)
            };
            same(|| format!("{tm:?}"), || join(super::time::mkgmtime64), || join(mkgmtime64));
            let other = r.next() as i64 >> r.below(60);
            let time = super::time::difftime64;
            same(what, || time(secs, other).to_bits(), || difftime64(secs, other).to_bits());
        }
    }
    // SAFETY: ours.
    unsafe {
        let mut stored = [0i64; 2];
        let before = time64(&mut stored[0]);
        let now = super::time::time64(&mut stored[1]);
        let after = time64(std::ptr::null_mut());
        assert!(before <= now && now <= after, "{before} {now} {after}");
        assert_eq!(stored, [before, now]);
    }
}

/// Room for the arguments of a call; what lies there is 8 bytes each.
fn arguments(r: &mut Random, format: &[u8], text: &CStr, wide: &[u16], api_wide: bool) -> Vec<u64> {
    let mut args = Vec::new();
    let mut chars = format.iter().copied().peekable();
    while let Some(c) = chars.next() {
        if c != b'%' {
            continue;
        }
        let (mut long, mut short) = (false, false);
        for c in chars.by_ref() {
            match c {
                b'*' => args.push(r.below(20) as u64 & 0xffff_ffff),
                b'l' | b'w' => (long, short) = (true, false),
                b'h' => (long, short) = (long, true),
                b's' | b'S' => {
                    let is_wide = if long { true } else if short { false } else { api_wide ^ (c == b'S') };
                    args.push(if is_wide { wide.as_ptr().addr() } else { text.as_ptr().addr() } as u64);
                    break;
                }
                b'c' | b'C' => {
                    args.push(r.pick(b"aZ\0\xe4").into());
                    break;
                }
                b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'p' => {
                    args.push(match r.below(4) {
                        0 => 0,
                        1 => r.below(1000) as u64,
                        2 => (r.below(1000) as i64).wrapping_neg() as u64,
                        _ => r.next(),
                    });
                    break;
                }
                b'e'..=b'g' | b'E'..=b'G' | b'a' | b'A' => {
                    args.push(match r.below(4) {
                        0 => r.f64(),
                        // Halves, which the rounding modes part on.
                        1 => (r.below(20_000) as f64 - 10_000.0) / r.pick(&[2.0, 4.0, 8.0, 16.0, 1000.0]),
                        2 => r.f64() * 1e-3,
                        _ => f64::from(r.f32()),
                    }
                    .to_bits());
                    break;
                }
                b'%' => break,
                _ => {}
            }
        }
    }
    // For whatever this reads otherwise than the function.
    args.resize(args.len() + 8, 0);
    args
}

fn random_format(r: &mut Random) -> Vec<u8> {
    let mut format = Vec::new();
    for _ in 0..1 + r.below(3) {
        format.extend(r.text(b"ab %", 1).iter().filter(|&&c| c != 0 && c != b'%'));
        if r.below(12) == 0 {
            format.extend(b"%%");
            continue;
        }
        format.push(b'%');
        let conversion = r.pick(b"ddiuxXoeEfFgGgfaAsScCp");
        for _ in 0..r.below(3) {
            format.push(r.pick(b"-+ 0#"));
        }
        // Wine pads a left-aligned %a in front of its exponent.
        if matches!(conversion, b'a' | b'A') {
            format.retain(|&c| c != b'-');
        }
        // Above 22, Wine's wide printf allocates half of what an integer takes, and overruns it.
        let integer = matches!(conversion, b'd' | b'i' | b'u' | b'x' | b'X' | b'o');
        let most = if integer { 23 } else { 30 };
        match r.below(4) {
            0 => format.push(b'*'),
            1 => format.extend(r.below(most).to_string().bytes()),
            _ => {}
        }
        match r.below(4) {
            0 => format.extend(b".*"),
            1 => format.extend(format!(".{}", r.below(most)).bytes()),
            2 if !integer && r.below(20) == 0 => format.extend(format!(".{}", r.below(400)).bytes()),
            _ => {}
        }
        match conversion {
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
                format.extend(r.pick(&[&b""[..], b"", b"l", b"ll", b"h", b"I64", b"I32", b"z", b"j", b"I", b"t", b"hh"]));
            }
            b's' | b'S' => format.extend(r.pick(&[&b""[..], b"", b"l", b"h", b"w"])),
            b'e' | b'f' | b'g' => format.extend(r.pick(&[&b""[..], b"l", b"L"])),
            _ => {}
        }
        format.push(conversion);
    }
    format
}

#[test]
fn printing() {
    type Plain<U> = unsafe extern "win64" fn(u64, *mut U, usize, *const U, usize, *const u64) -> c_int;
    type Bounded = unsafe extern "win64" fn(u64, *mut u16, usize, usize, *const u16, usize, *const u64) -> c_int;
    let vsprintf = wine!("__stdio_common_vsprintf", Plain<u8>);
    let vswprintf = wine!("__stdio_common_vswprintf", Plain<u16>);
    let vsprintf_s = wine!("__stdio_common_vsprintf_s", Plain<u8>);
    let vswprintf_s = wine!("__stdio_common_vswprintf_s", Plain<u16>);
    let vsnwprintf_s = wine!("__stdio_common_vsnwprintf_s", Bounded);
    const ROOM: usize = 2048;
    tell_faults();
    on_threads(400_000, |r| {
        let mut format = random_format(r);
        if r.below(50) == 0 {
            format.extend(b"%y after");
        }
        let text = CString::new(r.pick(&["", "text", "a longer text than most", "\u{e4}"])).expect("no NUL");
        let wide: Vec<u16> = r.pick(&["", "wide", "a longer wide text", "\u{e4}\u{4e2d}"]).encode_utf16().chain([0]).collect();
        let mut options = r.next() & 0x3f;
        if format.contains(&b'F') {
            // Else it is a prefix, and the arguments below are not what is asked for.
            options &= !8;
        }
        let len = if r.below(2) == 0 { ROOM - 1 } else { r.below(40) };
        let max = r.pick(&[TRUNCATE, len, len / 2, len.saturating_sub(1), len + 3]);
        let narrow_args = arguments(r, &format, &text, &wide, false);
        // With the legacy option a wide format takes %s for wide.
        let wide_args = arguments(r, &format, &text, &wide, options & 4 != 0);
        format.push(0);
        let wide_format: Vec<u16> = format.iter().map(|&c| c.into()).collect();
        let what = || format!("{:?} options {options:x} len {len} max {max} {narrow_args:x?} {wide_args:x?}", String::from_utf8_lossy(&format));
        fn run<U: Copy + PartialEq + Debug>(fill: U, f: impl Fn(*mut U) -> c_int) -> (c_int, Vec<U>) {
            thread_local!(static EDGE: Edge = Edge::new());
            EDGE.with(|edge| {
                let at = edge.hold(&[fill; ROOM]);
                let result = f(at);
                // SAFETY: just filled.
                let units = unsafe { std::slice::from_raw_parts(at, ROOM) };
                (result, units[..units.iter().rposition(|&c| c != fill).map_or(0, |i| i + 1)].to_vec())
            })
        }
        CASE.set(what());
        // SAFETY: arguments for the format, and room.
        unsafe {
            let (f, a) = (format.as_ptr(), narrow_args.as_ptr());
            let (wf, wa) = (wide_format.as_ptr(), wide_args.as_ptr());
            same(what, || run(0xaa, |at| printf::vsprintf(options, at, len, f, 0, a)), || run(0xaa, |at| vsprintf(options, at, len, f, 0, a)));
            same(what, || run(0xaa, |at| printf::vswprintf(options, at, len, wf, 0, wa)), || run(0xaa, |at| vswprintf(options, at, len, wf, 0, wa)));
            let (null, wide_null) = (std::ptr::null_mut(), std::ptr::null_mut());
            same(what, || printf::vsprintf(options, null, 0, f, 0, a), || vsprintf(options, null, 0, f, 0, a));
            same(what, || printf::vswprintf(options, wide_null, 0, wf, 0, wa), || vswprintf(options, wide_null, 0, wf, 0, wa));
            if len > 0 {
                same(what, || run(0xaa, |at| printf::vsnwprintf_s(options, at, len, max, wf, 0, wa)), || run(0xaa, |at| vsnwprintf_s(options, at, len, max, wf, 0, wa)));
                // Wine's take the size for one less than it is; given that, they agree.
                same(what, || run(0xaa, |at| printf::vsprintf_s(options, at, len, f, 0, a)), || run(0xaa, |at| vsprintf_s(options, at, len - 1, f, 0, a)));
                same(what, || run(0xaa, |at| printf::vswprintf_s(options, at, len, wf, 0, wa)), || run(0xaa, |at| vswprintf_s(options, at, len - 1, wf, 0, wa)));
            }
        }
    });
}

#[test]
fn scanning() {
    type Scan<U> = unsafe extern "win64" fn(u64, *const U, usize, *const U, usize, *const u64) -> c_int;
    let vsscanf = wine!("__stdio_common_vsscanf", Scan<u8>);
    let vswscanf = wine!("__stdio_common_vswscanf", Scan<u16>);
    on_threads(400_000, |r| {
        let mut format = Vec::new();
        let mut text = Vec::new();
        let secure = r.next() & 1;
        // Eight places of 64 bytes, and the sizes between them.
        let mut kinds = Vec::new();
        for _ in 0..1 + r.below(4) {
            let sample = |r: &mut Random| r.text(b"0123456789 -+.exXabfin,\xe4\t", 12);
            match r.below(6) {
                0 => {
                    let common = r.pick(&[&b" "[..], b",", b"%%", b"x"]);
                    format.extend(common);
                    text.extend(&common[..1]);
                    continue;
                }
                _ => format.push(b'%'),
            }
            let suppress = r.below(6) == 0;
            if suppress {
                format.push(b'*');
            }
            if r.below(3) == 0 {
                format.extend(r.below(12).to_string().bytes());
            }
            let conversion = r.pick(b"dddiuxXoeEfgGffsSsscC[npP");
            let modifiers: &[&[u8]] = match conversion {
                b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => &[b"", b"", b"l", b"ll", b"h", b"hh", b"I64", b"I32", b"z", b"j", b"I"],
                b'e' | b'f' | b'g' | b'E' | b'G' => &[b"", b"l", b"L"],
                b's' | b'S' | b'c' | b'C' => &[b"", b"", b"l", b"h", b"w"],
                _ => &[b""],
            };
            format.extend(r.pick(modifiers));
            format.push(conversion);
            if conversion == b'[' {
                format.extend(r.pick(&[&b"0-9]"[..], b"^,]", b"a-fx]", b"]a]", b"^]x]", b"9-0.]", b"^ \t]"]));
            }
            if !suppress {
                kinds.push((matches!(conversion, b's' | b'S' | b'c' | b'C' | b'['), r.below(16) as u64));
            }
            match conversion {
                b'd' | b'i' | b'u' => text.extend((r.next() as i64 >> r.below(63)).to_string().bytes()),
                b'x' | b'X' | b'p' | b'P' => text.extend(format!("{:x}", r.next() >> r.below(63)).bytes()),
                b'e' | b'f' | b'g' | b'E' | b'G' if r.below(3) > 0 => text.extend(format!("{}", r.f32()).bytes()),
                _ => {}
            }
            let mut more = sample(r);
            more.pop();
            if r.below(2) == 0 {
                text.extend(more);
            }
        }
        if sinks(&text) {
            return;
        }
        text.push(0);
        format.push(0);
        let length = if r.below(3) == 0 { r.below(text.len() + 1) } else { usize::MAX };
        let wide = |t: &[u8]| t.iter().map(|&c| c.into()).collect::<Vec<u16>>();
        let (wide_text, wide_format) = (wide(&text), wide(&format));
        let what = || format!("{:?} from {:?} {length} secure {secure}", String::from_utf8_lossy(&format), String::from_utf8_lossy(&text));
        let run = |f: &dyn Fn(*const u64) -> c_int| {
            let mut places = vec![[0xaau8; 256]; 8];
            let mut args = Vec::new();
            for (place, &(is_text, size)) in places.iter_mut().zip(&kinds) {
                args.push(place.as_mut_ptr().addr() as u64);
                if is_text && secure == 1 {
                    args.push(size);
                }
            }
            let result = f(args.as_ptr());
            let places: Vec<_> = places
                .iter()
                .take(kinds.len())
                .map(|p| p[..p.iter().rposition(|&c| c != 0xaa).map_or(0, |i| i + 1)].to_vec())
                .collect();
            (result, places)
        };
        // SAFETY: a place for every conversion.
        unsafe {
            let (t, f) = (text.as_ptr(), format.as_ptr());
            same(what, || run(&|a| scanf::vsscanf(secure, t, length, f, 0, a)), || run(&|a| vsscanf(secure, t, length, f, 0, a)));
            let (t, f) = (wide_text.as_ptr(), wide_format.as_ptr());
            same(what, || run(&|a| scanf::vswscanf(secure, t, length, f, 0, a)), || run(&|a| vswscanf(secure, t, length, f, 0, a)));
        }
    });
}

#[test]
fn copies() {
    let mut r = Random(7);
    for round in 0..200_000 {
        let size = [40, 300, 5000][round % 3];
        let n = r.below(size);
        let (from, to) = (r.below(200), r.below(200));
        let data: Vec<u8> = (0..size + 200).map(|_| r.next() as u8).collect();
        let mut ours = data.clone();
        let mut right = data.clone();
        right.copy_within(from..from + n, to);
        // SAFETY: inside the buffer.
        unsafe { memory::copy(ours.as_mut_ptr().add(to), ours.as_ptr().add(from), n) };
        assert!(ours == right, "copy {n} from {from} to {to}");
        let mut ours = data.clone();
        right.copy_from_slice(&data);
        right[to..to + n].fill(from as u8);
        // SAFETY: inside the buffer.
        unsafe { memory::memset(ours.as_mut_ptr().add(to), from as c_int, n) };
        assert!(ours == right, "fill {n} at {to}");
    }
}

/// Nanoseconds a call, the best of several rounds.
/// The best time of a call, over several places of the stack: for one place the same straight code
/// can take five times as long as for another.
fn measure(mut f: impl FnMut()) -> f64 {
    (0..12).map(|depth| measure_at(depth, &mut f)).fold(f64::MAX, f64::min)
}

#[inline(never)]
fn measure_at(depth: usize, f: &mut impl FnMut()) -> f64 {
    let pad = black_box([0u8; 168]);
    let time = if depth == 0 { measure_here(f) } else { measure_at(depth - 1, f) };
    black_box(pad);
    time
}

#[inline(never)]
fn measure_here(f: &mut impl FnMut()) -> f64 {
    let mut calls = 1u32;
    loop {
        let start = Instant::now();
        (0..calls).for_each(|_| f());
        if start.elapsed().as_micros() > 500 {
            break;
        }
        calls *= 2;
    }
    (0..15)
        .map(|_| {
            let start = Instant::now();
            (0..calls).for_each(|_| f());
            start.elapsed().as_nanos() as f64 / f64::from(calls)
        })
        .fold(f64::MAX, f64::min)
}

#[test]
#[ignore]
fn speed() {
    type Copy = unsafe extern "win64" fn(*mut u8, *const u8, usize) -> *mut u8;
    type Fill = unsafe extern "win64" fn(*mut u8, c_int, usize) -> *mut u8;
    type Compare = unsafe extern "win64" fn(*const u8, *const u8, usize) -> c_int;
    let show = |name: &str, ours: f64, theirs: f64| {
        println!("{name:28} ours {ours:10.2} ns, theirs {theirs:10.2} ns, {:5.2}", ours / theirs);
    };
    let memcpy = [black_box(memory::memcpy as Copy), microsoft!("memcpy", Copy)];
    let memset = [black_box(memory::memset as Fill), microsoft!("memset", Fill)];
    let memcmp = [black_box(memory::memcmp as Compare), microsoft!("memcmp", Compare)];
    let mut a = vec![1u8; (1 << 20) + 128];
    let mut b = vec![1u8; (1 << 20) + 128];
    for n in [16, 256, 4096, 1 << 20] {
        for shift in [0, 5] {
            let (p, q) = (a.as_mut_ptr().wrapping_add(shift), b.as_mut_ptr().wrapping_add(shift * 3));
            // SAFETY: inside the buffers.
            unsafe {
                let [x, y] = memcpy.map(|f| measure(|| _ = black_box(f(p, q, black_box(n)))));
                show(&format!("memcpy {n} +{shift}"), x, y);
                let [x, y] = memset.map(|f| measure(|| _ = black_box(f(p, 1, black_box(n)))));
                show(&format!("memset {n} +{shift}"), x, y);
                let [x, y] = memcmp.map(|f| measure(|| _ = black_box(f(p, q, black_box(n)))));
                show(&format!("memcmp {n} +{shift}"), x, y);
            }
        }
    }
    // Sizes no predictor learns.
    let mut r = Random(8);
    let sizes: Vec<usize> = (0..4096).map(|_| r.below(200)).collect();
    let mut i = 0;
    let mut next = || {
        i = (i + 1) % sizes.len();
        sizes[i]
    };
    let (p, q) = (a.as_mut_ptr(), b.as_mut_ptr());
    // SAFETY: inside the buffers.
    unsafe {
        let [x, y] = memcpy.map(|f| measure(|| _ = black_box(f(p, q, next()))));
        show("memcpy 0..200", x, y);
        let [x, y] = memset.map(|f| measure(|| _ = black_box(f(p, 1, next()))));
        show("memset 0..200", x, y);
    }
    // More than a branch predictor learns: with 1024 of them the same code took 3 or 9 ns.
    let floats: Vec<f32> = (0..32768).map(|_| (r.unit() * 6.0 - 3.0) as f32).collect();
    let mut i = 0;
    let mut next = || {
        i = (i + 1) % floats.len();
        floats[i]
    };
    for &(name, ours) in ONE32 {
        // A logarithm of a negative number is only an error.
        let mut next = || if name.starts_with("log") { next().abs() } else { next() };
        let [x, y] = [black_box(ours), wine!(name, F32)].map(|f| measure(|| _ = black_box(f(next()))));
        show(name, x, y);
    }
    for &(name, ours) in ONE64 {
        let mut next = || if name.starts_with("log") { next().abs() } else { next() };
        let [x, y] = [black_box(ours), wine!(name, F64)].map(|f| measure(|| _ = black_box(f(next().into()))));
        show(name, x, y);
    }
    for &(name, ours) in TWO32 {
        let [x, y] = [black_box(ours), wine!(name, F32x2)].map(|f| measure(|| _ = black_box(f(next(), next()))));
        show(name, x, y);
    }
    for &(name, ours) in TWO64 {
        let [x, y] =
            [black_box(ours), wine!(name, F64x2)].map(|f| measure(|| _ = black_box(f(next().into(), next().into()))));
        show(name, x, y);
    }
    type Pair = unsafe extern "win64" fn(*const u8, *const u8) -> c_int;
    for n in [7, 40, 300] {
        let text: Vec<u8> = vec![b'a'; n].into_iter().chain([0]).collect();
        let other = text.clone();
        let (p, q) = (text.as_ptr(), other.as_ptr());
        // SAFETY: strings.
        unsafe {
            type Length = unsafe extern "win64" fn(*const u8) -> usize;
            type Find = unsafe extern "win64" fn(*const u8, c_int) -> *const u8;
            let [x, y] = [black_box(string::strlen as Length), wine!("strlen", Length)].map(|f| measure(|| _ = black_box(f(p))));
            show(&format!("strlen {n}"), x, y);
            for (name, ours) in [("strcmp", string::strcmp as Pair), ("_stricmp", string::stricmp)] {
                let [x, y] = [black_box(ours), wine!(name, Pair)].map(|f| measure(|| _ = black_box(f(p, q))));
                show(&format!("{name} {n}"), x, y);
            }
            for (name, ours) in [("strchr", string::strchr as Find), ("strrchr", string::strrchr)] {
                let [x, y] = [black_box(ours), microsoft!(name, Find)].map(|f| measure(|| _ = black_box(f(p, b'b'.into()))));
                show(&format!("{name} {n}"), x, y);
            }
            type Chars = unsafe extern "win64" fn(*const u8, c_int, usize) -> *const u8;
            let [x, y] = [black_box(memory::memchr as Chars), microsoft!("memchr", Chars)].map(|f| measure(|| _ = black_box(f(p, b'b'.into(), n))));
            show(&format!("memchr {n}"), x, y);
        }
    }
    type Print = unsafe extern "win64" fn(u64, *mut u8, usize, *const u8, usize, *const u64) -> c_int;
    let args = [1.2345f64.to_bits(), 42, 0];
    // SAFETY: arguments for the format.
    unsafe {
        let [x, y] = [black_box(printf::vsprintf as Print), wine!("__stdio_common_vsprintf", Print)]
            .map(|f| measure(|| _ = black_box(f(0x24, p, 100, c"%.3f and %d".as_ptr().cast(), 0, args.as_ptr()))));
        show("vsprintf %.3f and %d", x, y);
        type Read = unsafe extern "win64" fn(*const u8, *mut *const u8) -> f64;
        let [x, y] = [black_box(convert::strtod as Read), wine!("strtod", Read)]
            .map(|f| measure(|| _ = black_box(f(c"123.456789".as_ptr().cast(), std::ptr::null_mut()))));
        show("strtod", x, y);
    }
}
