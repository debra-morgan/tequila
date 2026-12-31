//! The title's own msvcp140 at work on Linux, for what its C++ code uses it for: streams on files and
//! in memory, facets, exceptions, mutexes, condition variables and threads. Its objects are the ones
//! the title would make: Microsoft's layout, and functions by their mangled names.
#![cfg(target_os = "linux")]

#[path = "../../yeet_kernel32/tests/common/mod.rs"]
mod common;
#[path = "../../yeet_kernel32/tests/common/cxx_try.rs"]
mod cxx_try;

use std::ffi::{CStr, c_int, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use yeet_kernel32::spawn_title_thread;
use yeet_loader::{
    DLL_PROCESS_ATTACH, NativeTitleDlls, map_native_title, module_attached, proc_address, run_module_tls_callbacks,
};

/// An object of the title's code, larger than any used here.
#[repr(C, align(16))]
struct Object([u64; 64]);

type This = *mut Object;

fn object() -> Box<Object> {
    Box::new(Object([0; 64]))
}

static MSVCP140: OnceLock<usize> = OnceLock::new();

fn named(symbol: &str) -> usize {
    proc_address(MSVCP140.get().copied().expect("started"), symbol, &|_, _| None).unwrap_or_else(|| panic!("no {symbol}"))
}

/// msvcp140's function `$symbol`, as one that takes and returns these.
macro_rules! function {
    ($symbol:expr, fn($($argument:ty),*) $(-> $result:ty)?) => {{
        let address = named($symbol);
        // SAFETY: the type its mangled name spells, `this` and hidden arguments included.
        unsafe { std::mem::transmute::<usize, unsafe extern "win64" fn($($argument),*) $(-> $result)?>(address) }
    }};
}

/// Maps and starts the title's C++ runtime, once for all tests here.
fn start() {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let mut started = STARTED.lock().unwrap();
    if std::mem::replace(&mut *started, true) {
        return;
    }
    // The first image stands for the exe, which hears of no thread. It must be another than msvcp140;
    // none of its own code runs.
    let path = common::title_folder().join("libHttpClient.GDK.dll");
    let bytes = std::fs::read(&path).unwrap();
    let wanted = |dll: &str| {
        let dll = dll.to_ascii_lowercase();
        dll.starts_with("vcruntime140") || dll == "msvcp140.dll"
    };
    // SAFETY: nothing else is mapped in this process, and nothing again.
    let title = unsafe { map_native_title(&path, &bytes, &wanted) }.unwrap();
    // Mapped until the process ends.
    let title = Box::leak(Box::new(title));
    title.bind(&NativeTitleDlls { inner: &common::TITLE_IMPORTS, dlls: &title.dlls }).unwrap();
    // SAFETY: bound above, no title code has run.
    unsafe { title.finish() }.unwrap();
    let base = |name: &str| title.dlls.iter().find(|d| d.name.eq_ignore_ascii_case(name)).unwrap().image_base as usize;
    MSVCP140.set(base("msvcp140.dll")).unwrap();
    cxx_try::set_up(proc_address(base("vcruntime140.dll"), "__CxxFrameHandler3", &|_, _| None).unwrap());
    let images: Vec<_> = title.dlls.iter().map(|d| (d.image_base as usize, d.info.entry_rva)).collect();
    spawn_title_thread("title", 8 << 20, move || {
        for (base, entry) in images {
            run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
            // SAFETY: the DLL's entry point, its imports bound.
            let dll_main: extern "win64" fn(usize, u32, usize) -> i32 = unsafe { std::mem::transmute(base + entry as usize) };
            assert_ne!(dll_main(base, DLL_PROCESS_ATTACH, 0), 0);
            module_attached(base);
        }
    })
    .unwrap()
    .join()
    .unwrap()
    .unwrap();
}

/// Runs `body` as the title's code would run. cout and cin are the process's: one test at a time.
fn on_a_title_thread(body: fn()) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    start();
    spawn_title_thread("title", 8 << 20, body).unwrap().join().unwrap().unwrap();
}

const STREAMBUF: &str = "?$basic_streambuf@DU?$char_traits@D@std@@@std@@";
const OSTREAM: &str = "?$basic_ostream@DU?$char_traits@D@std@@@std@@";
const ISTREAM: &str = "?$basic_istream@DU?$char_traits@D@std@@@std@@";

/// `basic_streambuf<char>` itself: over a fixed buffer it needs no more.
fn streambuf() -> Box<Object> {
    let mut buffer = object();
    let construct = function!(&format!("??0{STREAMBUF}IEAA@XZ"), fn(This) -> This);
    // SAFETY: room for the object, zeroed.
    unsafe { construct(&mut *buffer) };
    buffer
}

fn ostream(buffer: &mut Object) -> Box<Object> {
    let mut stream = object();
    let construct =
        function!(&format!("??0{OSTREAM}QEAA@PEAV?$basic_streambuf@DU?$char_traits@D@std@@@1@_N@Z"), fn(This, This, c_int, c_int) -> This);
    // SAFETY: room for the object; the last argument says to construct its virtual base too.
    unsafe { construct(&mut *stream, buffer, 0, 1) };
    stream
}

fn istream(text: &'static CStr) -> (Box<Object>, Box<Object>) {
    let (mut buffer, mut stream) = (streambuf(), object());
    let text = text.to_bytes().as_ptr_range();
    let setg = function!(&format!("?setg@{STREAMBUF}IEAAXPEAD00@Z"), fn(This, *const u8, *const u8, *const u8));
    let construct =
        function!(&format!("??0{ISTREAM}QEAA@PEAV?$basic_streambuf@DU?$char_traits@D@std@@@1@_N@Z"), fn(This, This, c_int, c_int) -> This);
    // SAFETY: the text outlives the stream and is only read; the stream as in `ostream`.
    unsafe {
        setg(&mut *buffer, text.start, text.start, text.end);
        construct(&mut *stream, &mut *buffer, 0, 1);
    }
    (buffer, stream)
}

/// The `ios_base` of a stream, its virtual base.
fn ios(stream: This) -> This {
    // SAFETY: a constructed stream begins with the pointer to its table of offsets, and the second is
    // that of its only virtual base.
    unsafe { stream.byte_offset(*stream.cast::<*const i32>().read().add(1) as isize) }
}

fn state(stream: This) -> c_int {
    let rdstate = function!("?rdstate@ios_base@std@@QEBAHXZ", fn(This) -> c_int);
    // SAFETY: a constructed stream.
    unsafe { rdstate(ios(stream)) }
}

fn put_int(stream: This, value: c_int) {
    let put = function!(&format!("??6{OSTREAM}QEAAAEAV01@H@Z"), fn(This, c_int) -> This);
    // SAFETY: a constructed stream.
    unsafe { put(stream, value) };
}

fn put_double(stream: This, value: f64) {
    let put = function!(&format!("??6{OSTREAM}QEAAAEAV01@N@Z"), fn(This, f64) -> This);
    // SAFETY: a constructed stream.
    unsafe { put(stream, value) };
}

fn put_text(stream: This, text: &str) {
    let write = function!(&format!("?write@{OSTREAM}QEAAAEAV12@PEBD_J@Z"), fn(This, *const u8, i64) -> This);
    // SAFETY: a constructed stream and our text.
    unsafe { write(stream, text.as_ptr(), text.len() as i64) };
}

fn get_int(stream: This) -> c_int {
    let get = function!(&format!("??5{ISTREAM}QEAAAEAV01@AEAH@Z"), fn(This, *mut c_int) -> This);
    let mut value = -1;
    // SAFETY: a constructed stream.
    unsafe { get(stream, &mut value) };
    value
}

fn get_double(stream: This) -> f64 {
    let get = function!(&format!("??5{ISTREAM}QEAAAEAV01@AEAN@Z"), fn(This, *mut f64) -> This);
    let mut value = -1.0;
    // SAFETY: a constructed stream.
    unsafe { get(stream, &mut value) };
    value
}

fn get_line(stream: This) -> String {
    let get = function!(&format!("?getline@{ISTREAM}QEAAAEAV12@PEAD_J@Z"), fn(This, *mut u8, i64) -> This);
    let mut line = [0u8; 80];
    // SAFETY: a constructed stream and a buffer of that size.
    unsafe { get(stream, line.as_mut_ptr(), 80) };
    CStr::from_bytes_until_nul(&line).unwrap().to_str().unwrap().to_owned()
}

/// Gives `buffer` 64 bytes to write to.
fn written_to(buffer: &mut Object, text: &mut [u8; 64]) {
    let setp = function!(&format!("?setp@{STREAMBUF}IEAAXPEAD0@Z"), fn(This, *mut u8, *mut u8));
    let range = text.as_mut_ptr_range();
    // SAFETY: a constructed buffer; the last byte stays the text's NUL.
    unsafe { setp(buffer, range.start, range.end.sub(1)) };
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its msvcp140 and vcruntime140"]
fn a_stream_in_memory() {
    on_a_title_thread(|| {
        let mut text = [0u8; 64];
        let mut buffer = streambuf();
        written_to(&mut buffer, &mut text);
        let mut out = ostream(&mut buffer);
        put_int(&mut *out, -42);
        put_text(&mut *out, " ");
        put_double(&mut *out, 1.5e10);
        put_text(&mut *out, " ");
        put_double(&mut *out, 0.1);
        assert_eq!(state(&mut *out), 0);
        assert_eq!(CStr::from_bytes_until_nul(&text).unwrap(), c"-42 1.5e+10 0.1");

        let (_buffer, mut input) = istream(c"  17 -2.25e2 end of line\nx");
        assert_eq!(get_int(&mut *input), 17);
        assert_eq!(get_double(&mut *input), -225.0);
        assert_eq!(get_line(&mut *input), " end of line");
        assert_eq!(get_int(&mut *input), 0, "x is no number");
        assert_eq!(state(&mut *input), 2, "failbit");
    });
}

/// cin or cout on another file than the terminal, until dropped: the `filebuf` they stand on is
/// msvcp140's own, and the title's code makes the same for its files.
struct Redirected {
    slot: *mut *const c_void,
    standard: *const c_void,
    file: *const c_void,
}

impl Redirected {
    fn new(stream: This, index: u32, path: &str, mode: c_int) -> Self {
        let iob = yeet_ucrt::export("ucrtbase.dll", "__acrt_iob_func").unwrap();
        // SAFETY: the C runtime's own function.
        let iob: extern "win64" fn(u32) -> *const c_void = unsafe { std::mem::transmute(iob) };
        let standard = iob(index);
        let rdbuf = function!(
            "?rdbuf@?$basic_ios@DU?$char_traits@D@std@@@std@@QEBAPEAV?$basic_streambuf@DU?$char_traits@D@std@@@2@XZ",
            fn(This) -> *mut *const c_void
        );
        let open = function!("?_Fiopen@std@@YAPEAU_iobuf@@PEB_WHH@Z", fn(*const u16, c_int, c_int) -> *const c_void);
        let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: a constructed stream, whose filebuf is larger than what is searched for its FILE.
        unsafe {
            let file = open(path.as_ptr(), mode, 0x40);
            assert!(!file.is_null(), "errno {}", yeet_ucrt::errno());
            let filebuf = rdbuf(ios(stream));
            let slot = (0..19).map(|i| filebuf.add(i)).find(|&at| at.read() == standard).expect("its FILE");
            slot.write(file);
            Self { slot, standard, file }
        }
    }
}

impl Drop for Redirected {
    fn drop(&mut self) {
        let close = yeet_ucrt::export("ucrtbase.dll", "fclose").unwrap();
        // SAFETY: the C runtime's own function, and what `new` found.
        unsafe {
            self.slot.write(self.standard);
            let close: unsafe extern "win64" fn(*const c_void) -> c_int = std::mem::transmute(close);
            assert_eq!(close(self.file), 0);
        }
    }
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its msvcp140 and vcruntime140"]
fn a_stream_on_a_file() {
    on_a_title_thread(|| {
        const IN: c_int = 1;
        const OUT_TRUNC: c_int = 2 | 0x10;
        let host = std::env::temp_dir().join(format!("yeet-msvcp140-{}.txt", std::process::id()));
        let path = format!("Z:{}", host.to_str().unwrap().replace('/', "\\"));
        {
            let cout = named("?cout@std@@3V?$basic_ostream@DU?$char_traits@D@std@@@1@A") as This;
            let _file = Redirected::new(cout, 1, &path, OUT_TRUNC);
            put_int(cout, 7);
            put_text(cout, "\nsecond line\n");
            put_double(cout, 2.5);
            assert_eq!(state(cout), 0);
        }
        assert_eq!(std::fs::read(&host).unwrap(), b"7\r\nsecond line\r\n2.5");
        {
            let cin = named("?cin@std@@3V?$basic_istream@DU?$char_traits@D@std@@@1@A") as This;
            let _file = Redirected::new(cin, 0, &path, IN);
            assert_eq!(get_int(cin), 7);
            assert_eq!(get_line(cin), "");
            assert_eq!(get_line(cin), "second line");
            assert_eq!(get_double(cin), 2.5);
            assert_eq!(state(cin), 1, "eofbit");
        }
        std::fs::remove_file(host).unwrap();
    });
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its msvcp140 and vcruntime140"]
fn facets_of_the_c_locale() {
    on_a_title_thread(|| {
        const CTYPE: &str = "?$ctype@D@std@@";
        const DIGIT: i16 = 4;
        let mut ctype = object();
        let construct = function!(&format!("??0{CTYPE}QEAA@PEBF_N_K@Z"), fn(This, *const i16, c_int, usize) -> This);
        let is = function!(&format!("?is@{CTYPE}QEBA_NFD@Z"), fn(This, i16, u8) -> bool);
        let upper = function!(&format!("?toupper@{CTYPE}QEBADD@Z"), fn(This, u8) -> u8);
        // SAFETY: room for the facet, one reference held here.
        unsafe {
            construct(&mut *ctype, std::ptr::null(), 0, 1);
            assert!(is(&mut *ctype, DIGIT, b'7') && !is(&mut *ctype, DIGIT, b'x'));
            assert_eq!((upper(&mut *ctype, b'x'), upper(&mut *ctype, b'7')), (b'X', b'7'));
        }

        // `put(ostreambuf_iterator, ios_base&, fill, const tm*, format, modifier)`, which answers an
        // iterator through a hidden pointer.
        #[repr(C)]
        struct Iterator {
            failed: bool,
            buffer: This,
        }
        const TIME_PUT: &str = "?$time_put@DV?$ostreambuf_iterator@DU?$char_traits@D@std@@@std@@@std@@";
        let mut text = [0u8; 64];
        let mut buffer = streambuf();
        written_to(&mut buffer, &mut text);
        let mut out = ostream(&mut buffer);
        let mut facet = object();
        let construct = function!(&format!("??0{TIME_PUT}QEAA@_K@Z"), fn(This, usize) -> This);
        let put = function!(
            &format!("?put@{TIME_PUT}QEBA?AV?$ostreambuf_iterator@DU?$char_traits@D@std@@@2@V32@AEAVios_base@2@DPEBUtm@@DD@Z"),
            fn(This, *mut Iterator, *mut Iterator, This, u8, *const [c_int; 9], u8, u8) -> *mut Iterator
        );
        let tm: [c_int; 9] = [5, 4, 3, 1, 0, 125, 3, 0, 0];
        // SAFETY: as above; the iterators are ours.
        unsafe {
            construct(&mut *facet, 1);
            for format in *b"AB" {
                let mut to = Iterator { failed: false, buffer: &mut *buffer };
                let mut next = Iterator { failed: true, buffer: std::ptr::null_mut() };
                put(&mut *facet, &mut next, &mut to, ios(&mut *out), b' ', &tm, format, 0);
                assert!(!next.failed);
            }
        }
        assert_eq!(CStr::from_bytes_until_nul(&text).unwrap(), c"WednesdayJanuary");
    });
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its msvcp140 and vcruntime140"]
fn a_stream_throws_what_the_title_catches() {
    on_a_title_thread(|| {
        const EOFBIT: c_int = 1;
        const FAILBIT: c_int = 2;
        let (_buffer, mut input) = istream(c"5");
        let exceptions = function!("?exceptions@ios_base@std@@QEAAXH@Z", fn(This, c_int));
        let stream: This = &mut *input;
        // SAFETY: a constructed stream, and a function that takes it.
        unsafe {
            exceptions(ios(stream), FAILBIT);
            // Called with nothing of Rust in between, which no exception can pass.
            let get = named(&format!("?get@{ISTREAM}QEAAHXZ"));
            assert!(!cxx_try::throws(get, stream.cast()), "a character is there");
            assert!(cxx_try::throws(get, stream.cast()), "ios_base::failure at the end");
            assert!(cxx_try::throws(named("?_Xout_of_range@std@@YAXPEBD@Z"), c"what".as_ptr().cast()));
        }
        assert_eq!(state(stream), EOFBIT | FAILBIT);
    });
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its msvcp140 and vcruntime140"]
fn threads_a_mutex_and_a_condition_variable() {
    const PLAIN: c_int = 1;
    const TIMED_OUT: c_int = 2;
    const ROUNDS: u32 = 2000;

    struct Shared {
        mutex: This,
        condition: This,
        turn: AtomicU32,
    }

    /// `_Thrd_t`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Thread {
        handle: *mut c_void,
        id: u32,
    }

    /// Waits for its turn, the odd ones, and gives the even ones back.
    unsafe extern "win64" fn odd(shared: *const Shared) -> c_int {
        // SAFETY: the test's, which joins this thread before it goes.
        take_turns(unsafe { &*shared }, 1);
        33
    }

    fn take_turns(shared: &Shared, mine: u32) {
        let lock = function!("_Mtx_lock", fn(This) -> c_int);
        let unlock = function!("_Mtx_unlock", fn(This) -> c_int);
        let wait = function!("_Cnd_wait", fn(This, This) -> c_int);
        let signal = function!("_Cnd_signal", fn(This) -> c_int);
        let (mutex, condition) = (shared.mutex, shared.condition);
        for _ in 0..ROUNDS {
            // SAFETY: both were initialized, and outlive both threads.
            unsafe {
                assert_eq!(lock(mutex), 0);
                while shared.turn.load(Ordering::Relaxed) % 2 != mine {
                    assert_eq!(wait(condition, mutex), 0);
                }
                shared.turn.store(shared.turn.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
                assert_eq!(signal(condition), 0);
                assert_eq!(unlock(mutex), 0);
            }
        }
    }

    /// `xtime`.
    #[repr(C)]
    struct Time {
        seconds: i64,
        nanoseconds: i32,
    }

    on_a_title_thread(|| {
        let (mut mutex, mut condition) = (object(), object());
        let (mutex, condition): (This, This) = (&mut *mutex, &mut *condition);
        let shared = Shared { mutex, condition, turn: AtomicU32::new(0) };
        let mut thread = Thread { handle: std::ptr::null_mut(), id: 0 };
        let mut code = 0;
        let new_mutex = function!("_Mtx_init_in_situ", fn(This, c_int));
        let new_condition = function!("_Cnd_init_in_situ", fn(This));
        let create = function!("_Thrd_create", fn(*mut Thread, unsafe extern "win64" fn(*const Shared) -> c_int, *const Shared) -> c_int);
        let join = function!("_Thrd_join", fn(*const Thread, *mut c_int) -> c_int);
        // SAFETY: initialized before use; `shared` outlives the thread, which is joined.
        unsafe {
            new_mutex(mutex, PLAIN);
            new_condition(condition);
            assert_eq!(create(&mut thread, odd, &shared), 0);
            take_turns(&shared, 0);
            assert_eq!(join(&thread, &mut code), 0);
        }
        assert_eq!(code, 33);
        assert_eq!(shared.turn.load(Ordering::Relaxed), 2 * ROUNDS);

        // Nobody signals: the wait ends at its time, which is past.
        let lock = function!("_Mtx_lock", fn(This) -> c_int);
        let unlock = function!("_Mtx_unlock", fn(This) -> c_int);
        let wait = function!("_Cnd_timedwait", fn(This, This, *const Time) -> c_int);
        // SAFETY: as above.
        unsafe {
            assert_eq!(lock(mutex), 0);
            assert_eq!(wait(condition, mutex, &Time { seconds: 1, nanoseconds: 0 }), TIMED_OUT);
            assert_eq!(unlock(mutex), 0);
        }
    });
}
