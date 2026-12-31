//! Requests through the title's vtables on small synthetic files; the scheduler alone where the
//! order of events matters. The first helpers and tests are PengVIn's (see dstorage.rs).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use bcpack_ffi::Tables;
use fast_bcpack::encode;
use fast_bcpack::format::Mode;
use yeet_com::E_FAIL;

use super::host::{Fault, Plan};
use super::lanes::{Job, Lanes, Next};
use super::*;
use crate::sys::locked;

fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
    // SAFETY: every object here starts with its method table; `F` is the slot's type.
    unsafe { (*object.cast::<*const F>()).add(slot / 8).read() }
}

fn factory() -> *mut c_void {
    let mut factory = null_mut();
    // SAFETY: valid arguments.
    assert_eq!(unsafe { PC_DStorageGetFactory(&FACTORY_IID, &mut factory) }, S_OK);
    factory
}

fn try_open(path: &std::path::Path) -> (HRESULT, *mut c_void) {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
    let open: extern "win64" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT = call(factory(), 0x20);
    let mut file = null_mut();
    (open(factory(), wide.as_ptr(), null(), &mut file), file)
}

fn status_array(capacity: u32) -> *mut c_void {
    let create: extern "win64" fn(*mut c_void, u32, *const c_char, *const Guid, Out) -> HRESULT =
        call(factory(), 0x28);
    let mut array = null_mut();
    assert_eq!(create(factory(), capacity, c"test".as_ptr(), null(), &mut array), S_OK);
    array
}

fn queue_with(capacity: u16, priority: i8) -> *mut c_void {
    let create: extern "win64" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
        call(factory(), 0x50);
    let desc = QueueDesc { source_type: 0, capacity, priority, name: c"test".as_ptr(), unknown: 1 };
    let mut queue = null_mut();
    assert_eq!(create(factory(), &desc, null(), &mut queue), S_OK);
    queue
}

fn new_queue() -> *mut c_void {
    queue_with(0x80, 0)
}

fn request(options: u64, into: &mut [u8], source: *const c_void, offset: usize, size: usize) -> Request {
    Request {
        options,
        destination: into.as_mut_ptr().cast(),
        page_offset: 0,
        destination_size: into.len() as u32,
        source,
        offset: offset as u64,
        source_size: size as u32,
        intermediate_size: 0,
        tag: 0,
        name: null(),
    }
}

fn enqueue(queue: *mut c_void, request: &Request) {
    let f: extern "win64" fn(*mut c_void, *const Request) = call(queue, 0x18);
    f(queue, request);
}

fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
    let f: extern "win64" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
    f(queue, array, index);
}

fn void(object: *mut c_void, slot: usize) {
    let f: extern "win64" fn(*mut c_void) = call(object, slot);
    f(object);
}
const SUBMIT: usize = 0x30;
const CLOSE: usize = 0x40;

fn drop_ref(object: *mut c_void) -> u32 {
    let f: extern "win64" fn(*mut c_void) -> u32 = call(object, 0x10);
    f(object)
}

fn result(array: *mut c_void, index: u32) -> HRESULT {
    let f: extern "win64" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
    f(array, index)
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::yield_now();
    }
}

fn wait(array: *mut c_void, index: u32) -> HRESULT {
    let done: extern "win64" fn(*mut c_void, u32) -> bool = call(array, 0x18);
    until("complete", || done(array, index));
    result(array, index)
}

/// Runs the requests as one batch.
fn run(requests: &[Request]) -> HRESULT {
    let (queue, array) = (new_queue(), status_array(1));
    requests.iter().for_each(|r| enqueue(queue, r));
    enqueue_status(queue, array, 0);
    void(queue, SUBMIT);
    let hr = wait(array, 0);
    void(queue, CLOSE);
    assert_eq!((drop_ref(queue), drop_ref(array)), (0, 0));
    hr
}

/// A file object on a temporary file, which goes with it.
struct TestFile {
    path: PathBuf,
    object: *mut c_void,
    plan: Arc<Plan>,
}

impl TestFile {
    fn with(bytes: &[u8], plan: Plan) -> TestFile {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("yeet-dstorage-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, bytes).unwrap();
        let plan = Arc::new(plan);
        host::plan(path.clone(), plan.clone());
        let (hr, object) = try_open(&path);
        assert_eq!(hr, S_OK);
        TestFile { path, object, plan }
    }

    fn new(bytes: &[u8]) -> TestFile {
        TestFile::with(bytes, Plan::default())
    }

    fn failing(bytes: &[u8], faults: &[Fault]) -> TestFile {
        TestFile::with(bytes, Plan { faults: Mutex::new(faults.iter().copied().collect()), ..Plan::default() })
    }

    /// Reads of it finish only when let go.
    fn holding(bytes: &[u8]) -> TestFile {
        TestFile::with(bytes, Plan { held: Mutex::new(Some(Vec::new())), ..Plan::default() })
    }

    fn held(&self) -> usize {
        locked(&self.plan.held).as_ref().map_or(0, Vec::len)
    }

    /// Lets the `at`th waiting read finish.
    fn let_go(&self, at: usize) {
        let packet = locked(&self.plan.held).as_mut().unwrap().remove(at);
        host::post(packet);
    }
}

impl Drop for TestFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
}

fn compress_zlib(plain: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; zlib_rs::compress_bound(plain.len())];
    let (packed, rc) = zlib_rs::compress_slice(&mut buf, plain, zlib_rs::DeflateConfig::new(6));
    assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    packed.to_vec()
}

pub fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| Tables::parse(&encode::synthetic_tables(11)).unwrap())
}

#[test]
fn layouts_are_the_titles() {
    use std::mem::offset_of;
    assert_eq!(offset_of!(Request, destination_size), 0x18);
    assert_eq!(offset_of!(Request, source), 0x20);
    assert_eq!(offset_of!(Request, source_size), 0x30);
    assert_eq!(offset_of!(Request, name), 0x40);
    assert_eq!((offset_of!(QueueDesc, name), offset_of!(QueueDesc, unknown)), (0x10, 0x18));
    assert_eq!((offset_of!(FilesPcDest, cpu), size_of::<FilesPcDest>()), (8, 24));
}

// ---- Codecs -------------------------------------------------------------------------------------

/// Both decoders on the same streams. The C one told a stream cut in its last bytes from a bad one.
#[test]
fn zlib_gives_what_the_c_decoder_gave() {
    let mut cases = 0;
    for line in include_str!("tests/zlib_golden.txt").lines().filter(|l| !l.starts_with('#')) {
        let fields: Vec<&str> = line.split(' ').collect();
        let [name, hex, room, hr, written, hash] = fields[..] else { panic!("{line}") };
        let stream: Vec<u8> =
            (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..][..2], 16).unwrap()).collect();
        let mut out = vec![0xa5; room.parse().unwrap()];
        let mut r = request(ZLIB, &mut [], null(), 0, 0);
        r.destination_size = out.len() as u32;
        let hr = u32::from_str_radix(hr, 16).unwrap() as i32;
        let got = decode::unpack(&r, &stream, &mut out);
        if hr < 0 {
            assert_eq!(got, Err(INVALID_DATA), "{name}");
        } else {
            assert_eq!(got, Ok(()), "{name}");
            let written = &out[..written.parse().unwrap()];
            let fnv = written.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| {
                (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
            });
            assert_eq!(format!("{fnv:016x}"), hash, "{name}");
        }
        cases += 1;
    }
    assert_eq!(cases, 40);
}

#[test]
fn bcpack_alone_and_inside_zlib() {
    for mode in Mode::ALL.into_iter().filter(|&m| m != Mode::Bc2) {
        let blocks = 256;
        let bc = u64::from(mode.codec() / 4);
        let (stream, _) = encode::synthetic(mode, 9, blocks, 300, tables());
        let mut want = vec![0; blocks * mode.block_bytes()];
        fast_bcpack::decode(bc as u8, &stream, &mut want, tables()).unwrap();
        let packed = compress_zlib(&stream);
        let file = TestFile::new(&[&stream[..], &packed].concat());
        let (mut alone, mut inside) = (vec![0; want.len()], vec![0; want.len()]);
        let first = request(bc << 1, &mut alone, file.object, 0, stream.len());
        let mut second = request(bc << 1 | ZLIB, &mut inside, file.object, stream.len(), packed.len());
        second.intermediate_size = stream.len() as u32;
        assert_eq!(run(&[first, second]), S_OK, "BC{bc}");
        assert!(alone == want && inside == want, "BC{bc}");
        // Too little room between the stages.
        second.intermediate_size -= 1;
        assert_eq!(run(&[second]), INVALID_DATA);
    }
}

// ---- Requests -----------------------------------------------------------------------------------

#[test]
fn raw_and_zlib_reads_from_a_file() {
    let plain = pattern(300_000);
    let packed = compress_zlib(&plain);
    let file = TestFile::new(&[&plain[..], &packed].concat());
    let (queue, array) = (new_queue(), status_array(1));
    let (mut raw, mut inflated) = (vec![0u8; 1000], vec![0u8; plain.len()]);
    enqueue(queue, &request(0, &mut raw, file.object, 5000, 1000));
    enqueue(queue, &request(ZLIB, &mut inflated, file.object, plain.len(), packed.len()));
    enqueue_status(queue, array, 0);
    assert_eq!(result(array, 0), E_PENDING, "pending until done");
    void(queue, SUBMIT);
    assert_eq!(wait(array, 0), S_OK);
    assert_eq!(raw, plain[5000..6000]);
    assert_eq!(inflated, plain);
    void(queue, CLOSE);
}

#[test]
fn a_memory_source_is_copied_or_unpacked() {
    let plain = pattern(70_000);
    let packed = compress_zlib(&plain);
    let (mut a, mut b) = (vec![0; plain.len()], vec![0; plain.len()]);
    let hr = run(&[
        request(MEMORY_SOURCE, &mut a, plain.as_ptr().cast(), 0, plain.len()),
        request(MEMORY_SOURCE | ZLIB, &mut b, packed.as_ptr().cast(), 0, packed.len()),
    ]);
    assert_eq!(hr, S_OK);
    assert!(a == plain && b == plain);
}

#[test]
fn what_cannot_run_fails_its_own_status_only() {
    let plain = pattern(5000);
    let mut bad = compress_zlib(&plain);
    let last = bad.len() - 1;
    bad[last] ^= 1;
    let file = TestFile::new(&bad);
    let mut out = vec![0; plain.len()];
    let size = bad.len();
    let raw = |out: &mut [u8], offset, size| request(0, out, file.object, offset, size);
    let nowhere = Request { destination: null_mut(), ..raw(&mut out, 0, 8) };
    let nothing = Request { source: null(), ..raw(&mut out, 0, 8) };
    let cases = [
        (raw(&mut out, size - 4, 8), END_OF_FILE),
        (raw(&mut out, usize::MAX, 8), END_OF_FILE),
        (raw(&mut out[..4], 0, 8), E_INVALIDARG),
        (nowhere, E_INVALIDARG),
        (nothing, E_INVALIDARG),
        (request(ZLIB, &mut out, file.object, 0, size), INVALID_DATA),
        (request(ZLIB, &mut out, file.object, 0, 0), INVALID_DATA),
        (request(1 << 8, &mut out, file.object, 0, 8), E_NOTIMPL),
        (request(PAGE_DESTINATION, &mut out, file.object, 0, 8), E_NOTIMPL),
        // The decoder panics.
        (request(15 << 1, &mut out, file.object, 0, 8), E_FAIL),
    ];
    let (queue, array) = (new_queue(), status_array(2 * cases.len() as u32));
    let mut good = vec![vec![0u8; 100]; cases.len()];
    for (i, (request, _)) in cases.iter().enumerate() {
        enqueue(queue, request);
        enqueue_status(queue, array, 2 * i as u32);
        enqueue(queue, &raw(&mut good[i], i, 100));
        enqueue_status(queue, array, 2 * i as u32 + 1);
    }
    void(queue, SUBMIT);
    for (i, (_, hr)) in cases.iter().enumerate() {
        assert_eq!(wait(array, 2 * i as u32), *hr, "case {i}");
        assert_eq!(wait(array, 2 * i as u32 + 1), S_OK, "after case {i}");
        assert_eq!(good[i], bad[i..i + 100]);
    }
    assert_eq!(result(array, 1000), E_INVALIDARG);
    void(queue, CLOSE);
}

#[test]
fn a_missing_file_and_other_interfaces() {
    let (hr, file) = try_open(std::path::Path::new("/nonexistent/yeet"));
    assert_eq!((hr, file.is_null()), (0x8007_0002_u32 as i32, true));
    let mut out = null_mut();
    // SAFETY: valid arguments.
    assert_eq!(unsafe { PC_DStorageGetFactory(&yeet_com::IID_IUNKNOWN, &mut out) }, E_NOINTERFACE);
    let array = status_array(1);
    let query: extern "win64" fn(*mut c_void, *const Guid, Out) -> HRESULT = call(array, 0);
    assert_eq!(query(array, &FACTORY_IID, &mut out), E_NOINTERFACE);
    assert_eq!(query(array, &<StatusArray as Interface>::IID, null_mut()), E_INVALIDARG);
    assert_eq!(query(array, &<StatusArray as Interface>::IID, &mut out), S_OK);
    assert_eq!((out, drop_ref(array), drop_ref(array)), (array, 1, 0));
    let unknown: extern "win64" fn(*mut c_void) -> HRESULT = call(factory(), 0x78);
    assert_eq!(unknown(factory()), E_NOTIMPL);
}

#[test]
fn a_read_goes_on_after_short_and_refused_chunks() {
    const NO_RESOURCES: u32 = 1450;
    let plain = pattern(200_000);
    let ok = [Fault::Refused(NO_RESOURCES), Fault::Short(77), Fault::Failed(NO_RESOURCES), Fault::Short(100_000)];
    let mut out = vec![0; plain.len()];
    let file = TestFile::failing(&plain, &ok);
    assert_eq!(run(&[request(0, &mut out, file.object, 0, plain.len())]), S_OK);
    assert_eq!(out, plain);
    for (faults, hr) in [
        (vec![Fault::Short(5), Fault::Short(0)], END_OF_FILE),
        (vec![Fault::Failed(38)], END_OF_FILE),
        (vec![Fault::Short(5), Fault::Refused(5)], from_win32(5)),
        (vec![Fault::Refused(NO_RESOURCES); 9], from_win32(NO_RESOURCES)),
    ] {
        let file = TestFile::failing(&plain, &faults);
        assert_eq!(run(&[request(0, &mut out, file.object, 0, plain.len())]), hr);
    }
}

#[test]
fn a_garbled_read_is_read_again() {
    let plain = pattern(50_000);
    let packed = compress_zlib(&plain);
    let file = TestFile::failing(&packed, &[Fault::Garbled]);
    let mut out = vec![0; plain.len()];
    assert_eq!(run(&[request(ZLIB, &mut out, file.object, 0, packed.len())]), S_OK);
    assert_eq!(out, plain);
}

// ---- Order, closing -----------------------------------------------------------------------------

#[test]
fn statuses_complete_in_order_whatever_order_reads_end_in() {
    let plain = pattern(4000);
    let file = TestFile::holding(&plain);
    let (queue, array) = (new_queue(), status_array(4));
    let mut out = vec![vec![0u8; 1000]; 4];
    for (i, out) in out.iter_mut().enumerate() {
        enqueue(queue, &request(0, out, file.object, i * 1000, 1000));
        enqueue_status(queue, array, i as u32);
    }
    assert_eq!(file.held(), 0, "nothing starts before Submit");
    void(queue, SUBMIT);
    until("four reads at once", || file.held() == 4);
    // The last three end first; the statuses still wait for the first.
    for _ in 0..3 {
        file.let_go(1);
    }
    let pool = Pool::get().unwrap();
    // SAFETY: a queue of ours.
    let id = unsafe { (*queue.cast::<Instance<Queue>>()).state.id };
    until("three done", || pool.lock().running(id) == 1);
    assert_eq!([0, 1, 2, 3].map(|i| result(array, i)), [E_PENDING; 4]);
    file.let_go(0);
    assert_eq!([0, 1, 2, 3].map(|i| wait(array, i)), [S_OK; 4]);
    assert_eq!(out.concat(), plain);
    void(queue, CLOSE);
}

#[test]
fn close_drops_what_has_not_started_and_waits_for_what_runs() {
    let plain = pattern(3000);
    let mut plan = Plan { held: Mutex::new(Some(Vec::new())), ..Plan::default() };
    plan.limit = 1;
    let file = TestFile::with(&plain, plan);
    let (queue, array) = (new_queue(), status_array(3));
    let mut out = vec![vec![0u8; 1000]; 3];
    for (i, out) in out.iter_mut().enumerate() {
        enqueue(queue, &request(0, out, file.object, i * 1000, 1000));
        enqueue_status(queue, array, i as u32);
    }
    void(queue, SUBMIT);
    // The device takes one read at a time.
    until("the first runs", || file.held() == 1);
    // SAFETY: a queue of ours.
    let id = unsafe { (*queue.cast::<Instance<Queue>>()).state.id };
    let pool = Pool::get().unwrap();
    let closed = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let at = queue.addr();
        let closed = &closed;
        s.spawn(move || {
            void(at as *mut c_void, CLOSE);
            closed.store(true, Ordering::SeqCst);
        });
        until("close waits", || pool.lock().waited_for(id));
        assert!(!closed.load(Ordering::SeqCst));
        file.let_go(0);
    });
    // Its status was dropped with the rest.
    assert_eq!([0, 1, 2].map(|i| result(array, i)), [E_PENDING; 3]);
    assert_eq!(file.held(), 0);
    assert_eq!((&out[0][..], &out[1][..], &out[2][..]), (&plain[..1000], &[0; 1000][..], &[0; 1000][..]));
    // The queue holds neither the array nor the file any more, and takes nothing.
    enqueue(queue, &request(0, &mut out[1], file.object, 0, 1000));
    enqueue_status(queue, array, 0);
    void(queue, SUBMIT);
    void(queue, CLOSE);
    assert_eq!((drop_ref(queue), drop_ref(array), drop_ref(file.object)), (0, 0, 0));
}

#[test]
fn a_file_released_with_reads_queued_stays_open_for_them() {
    let plain = pattern(1000);
    let file = TestFile::new(&plain);
    let (queue, array) = (new_queue(), status_array(1));
    let mut out = vec![0; 1000];
    enqueue(queue, &request(0, &mut out, file.object, 0, 1000));
    enqueue_status(queue, array, 0);
    assert_eq!(drop_ref(file.object), 1);
    void(queue, SUBMIT);
    assert_eq!(wait(array, 0), S_OK);
    assert_eq!(out, plain);
    void(queue, CLOSE);
}

#[test]
fn a_full_queue_submits_itself() {
    let plain = pattern(64 * 100);
    let file = TestFile::new(&plain);
    let (queue, array) = (queue_with(4, 0), status_array(1));
    let mut out = vec![vec![0u8; 100]; 64];
    for (i, out) in out.iter_mut().enumerate() {
        enqueue(queue, &request(0, out, file.object, i * 100, 100));
    }
    enqueue_status(queue, array, 0);
    void(queue, SUBMIT);
    assert_eq!(wait(array, 0), S_OK);
    assert_eq!(out.concat(), plain);
    void(queue, CLOSE);
}

#[test]
fn many_queues_at_once() {
    let plain = pattern(1 << 20);
    let blocks: Vec<Vec<u8>> = plain.chunks(1 << 16).map(compress_zlib).collect();
    let mut offsets = vec![plain.len()];
    blocks.iter().for_each(|b| offsets.push(offsets[offsets.len() - 1] + b.len()));
    let file = TestFile::new(&[&plain[..], &blocks.concat()].concat());
    let object = file.object.addr();
    std::thread::scope(|s| {
        for t in 0..6usize {
            let (plain, blocks, offsets) = (&plain, &blocks, &offsets);
            s.spawn(move || {
                let object = object as *mut c_void;
                let (queue, array) = (queue_with(8, (t % 4) as i8 - 1), status_array(1));
                let mut raw = vec![0u8; plain.len()];
                let mut zlib = vec![0u8; plain.len()];
                for round in 0..10 {
                    raw.fill(0);
                    zlib.fill(0);
                    for (i, (a, b)) in raw.chunks_mut(1 << 16).zip(zlib.chunks_mut(1 << 16)).enumerate() {
                        enqueue(queue, &request(0, a, object, i << 16, 1 << 16));
                        enqueue(queue, &request(ZLIB, b, object, offsets[i], blocks[i].len()));
                    }
                    enqueue_status(queue, array, 0);
                    void(queue, SUBMIT);
                    assert_eq!(wait(array, 0), S_OK);
                    assert!(raw == *plain && zlib == *plain, "thread {t}, round {round}");
                }
                void(queue, CLOSE);
                assert_eq!((drop_ref(queue), drop_ref(array)), (0, 0));
            });
        }
    });
    let kept = Pool::get().unwrap().buffers_kept();
    assert!(kept > 0 && kept <= files_pc_staging_size());
}

// ---- Destinations -------------------------------------------------------------------------------

/// A pager for the addresses the tests give it.
#[derive(Default)]
struct Pager {
    /// By title address: the memory `acquire` gives, 0 for none.
    memory: HashMap<usize, usize>,
    /// What it was told: address, and what of.
    told: Vec<(usize, &'static str)>,
    /// A status that must still be pending when a request lands: array and index.
    pending: Vec<(usize, usize)>,
}
static PAGER: Mutex<Option<Pager>> = Mutex::new(None);

fn tell(at: usize, what: &'static str) {
    locked(&PAGER).as_mut().unwrap().told.push((at, what));
}

fn told(at: usize) -> Vec<&'static str> {
    locked(&PAGER).as_ref().unwrap().told.iter().filter(|t| t.0 == at).map(|t| t.1).collect()
}

fn pager_with(at: usize, memory: usize) {
    let mut pager = locked(&PAGER);
    pager.get_or_insert_default().memory.insert(at, memory);
    unsafe extern "C" fn pages(_: *mut c_void, frames: *const u64, offset: u32, _: usize, out: *mut FilesPcDest) -> bool {
        let known = locked(&PAGER).as_ref().is_some_and(|p| p.memory.contains_key(&frames.addr()));
        if known {
            assert_eq!(offset, 0x234);
            // SAFETY: ours.
            unsafe { *out = FilesPcDest { kind: PAGES, cpu: null_mut(), token: frames.cast_mut().cast() } };
        }
        known
    }
    unsafe extern "C" fn address(_: *mut c_void, at: *mut u8, _: usize, out: *mut FilesPcDest) -> bool {
        // SAFETY: as `pages`' caller.
        locked(&PAGER).as_ref().is_some_and(|p| p.memory.contains_key(&at.addr())) && {
            unsafe { *out = FilesPcDest { kind: PAGES, cpu: null_mut(), token: at.cast() } };
            true
        }
    }
    unsafe extern "C" fn landed(_: *mut c_void, token: *mut c_void, ok: bool) {
        let pending = locked(&PAGER).as_ref().unwrap().pending.iter().find(|p| p.0 == token.addr()).map(|p| p.1);
        if let Some(array) = pending {
            assert_eq!(result(array as *mut c_void, 0), E_PENDING, "landed before the status");
        }
        tell(token.addr(), if ok { "landed" } else { "failed" });
    }
    unsafe extern "C" fn dropped(_: *mut c_void, token: *mut c_void) {
        tell(token.addr(), "dropped");
    }
    unsafe extern "C" fn acquire(_: *mut c_void, token: *mut c_void) -> *mut c_void {
        tell(token.addr(), "acquired");
        locked(&PAGER).as_ref().unwrap().memory[&token.addr()] as *mut c_void
    }
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        let hooks = FilesPcPageHooks {
            resolve_pages: Some(pages),
            resolve_address: Some(address),
            landed: Some(landed),
            dropped: Some(dropped),
            acquire: Some(acquire),
        };
        // SAFETY: functions for the process.
        unsafe { files_pc_set_page_destination_hooks(&hooks, null_mut()) };
    });
}

#[test]
fn the_pager_hears_of_each_destination_once_and_before_the_status() {
    let plain = pattern(10_000);
    let packed = compress_zlib(&plain);
    let file = TestFile::new(&packed);
    let mut upload = vec![0u8; plain.len()];
    // By address, and by page list.
    for options in [ZLIB, ZLIB | PAGE_DESTINATION] {
        let mut title = vec![7u8; plain.len()];
        let at = title.as_ptr().addr();
        pager_with(at, upload.as_mut_ptr().addr());
        let (queue, array) = (new_queue(), status_array(1));
        locked(&PAGER).as_mut().unwrap().pending.push((at, array.addr()));
        let mut r = request(options, &mut title, file.object, 0, packed.len());
        r.page_offset = 0xabc_0234;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        assert!(told(at).is_empty(), "no upload memory held before it runs");
        void(queue, SUBMIT);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(told(at), ["acquired", "landed"]);
        assert!(upload == plain && title.iter().all(|&b| b == 7));
        upload.fill(0);
        locked(&PAGER).as_mut().unwrap().pending.clear();
        // Bad data.
        r.offset = 1;
        r.source_size -= 1;
        enqueue(queue, &r);
        void(queue, SUBMIT);
        until("the failure", || told(at).len() == 4);
        assert_eq!(told(at)[2..], ["acquired", "failed"]);
        // Never started.
        enqueue(queue, &r);
        void(queue, CLOSE);
        assert_eq!(told(at)[4..], ["dropped"]);
        // On a closed queue.
        enqueue(queue, &r);
        assert_eq!(told(at)[5..], ["dropped"]);
        let mut pager = locked(&PAGER);
        let pager = pager.as_mut().unwrap();
        pager.memory.remove(&at);
        // The next title memory may get the same address.
        pager.told.retain(|t| t.0 != at);
    }
}

#[test]
fn no_upload_memory_fails_the_request() {
    let file = TestFile::new(&pattern(100));
    let mut title = vec![0u8; 100];
    let at = title.as_ptr().addr();
    pager_with(at, 0);
    assert_eq!(run(&[request(0, &mut title, file.object, 0, 100)]), E_OUTOFMEMORY);
    assert_eq!(told(at), ["acquired", "failed"]);
    locked(&PAGER).as_mut().unwrap().memory.remove(&at);
}

#[test]
fn a_decode_is_known_while_it_writes() {
    let memory = [0u8; 100];
    let at = memory.as_ptr().addr();
    let mut offset = 0;
    // SAFETY: `offset` is ours.
    let mut writes = |from: usize, len| unsafe { decode::files_pc_decode_writes(from as *const c_void, len, &mut offset) };
    let one = decode::Writing::new(at + 10..at + 20, 5);
    let two = decode::Writing::new(at + 30..at + 40, 6);
    assert!(writes(at, 11) && writes(at + 19, 1) && writes(at, 100));
    assert!(!writes(at, 10) && !writes(at + 20, 10) && !writes(at + 15, 0));
    drop(one);
    assert!(!writes(at, 30) && writes(at + 39, 50));
    drop(two);
    assert!(!writes(at, 100));
    assert_eq!(offset, 6);
}

// ---- The scheduler alone ------------------------------------------------------------------------

fn read_of(size: u32, at: usize) -> Command {
    let mut r = request(0, &mut [], null(), 0, 0);
    (r.destination, r.destination_size, r.source_size) = (at as *mut c_void, size, size);
    Command::Read(Read::new(r, Destination { kind: RAM, cpu: at as *mut u8, claim: None }, None))
}

fn start(lanes: &mut Lanes) -> Option<Job> {
    match lanes.start(true) {
        Next::Run(job) => Some(job),
        _ => None,
    }
}

#[test]
fn a_status_waits_for_every_earlier_read() {
    let mut l = Lanes::default();
    let id = l.open(0, 64);
    let array = status_array(2).cast::<Instance<StatusArray>>();
    // SAFETY: an array we hold.
    let status = |index| Command::Status(unsafe { Status::of(array, index) }.unwrap());
    for command in [read_of(16, 0), read_of(16, 0), status(0), read_of(16, 0), status(1)] {
        l.push(id, command);
    }
    l.submit(id);
    let jobs: Vec<Job> = (0..3).map(|_| start(&mut l).unwrap()).collect();
    l.finish(jobs[2].ticket, Ok(()));
    l.finish(jobs[0].ticket, Ok(()));
    let results = || (result(array.cast(), 0), result(array.cast(), 1));
    assert_eq!(results(), (E_PENDING, E_PENDING));
    l.finish(jobs[1].ticket, Err(INVALID_DATA));
    assert_eq!(results(), (INVALID_DATA, S_OK));
    assert_eq!(l.held(), 0);
}

#[test]
fn the_first_failure_is_reported_and_failures_do_not_pile_up() {
    let mut l = Lanes::default();
    let id = l.open(0, 64);
    let array = status_array(1).cast::<Instance<StatusArray>>();
    let mut jobs = VecDeque::new();
    for _ in 0..50 {
        l.push(id, read_of(16, 0));
        l.submit(id);
        jobs.push_back(start(&mut l).unwrap());
    }
    // The last first.
    while let Some(job) = jobs.pop_back() {
        l.finish(job.ticket, Err(-(jobs.len() as i32) - 1));
        assert_eq!(l.held(), 1 + jobs.len() * 16);
    }
    // SAFETY: an array we hold.
    l.push(id, Command::Status(unsafe { Status::of(array, 0) }.unwrap()));
    l.submit(id);
    assert_eq!(result(array.cast(), 0), -1, "the earliest request's");
    assert_eq!(l.held(), 0);
}

#[test]
fn a_higher_class_gets_ten_times_the_bytes() {
    let mut l = Lanes::default();
    let ids = [-1, 0, 1, 2].map(|p| l.open(p, 4096));
    for &id in &ids {
        for _ in 0..2000 {
            l.push(id, read_of(1000, 0));
        }
        l.submit(id);
    }
    let mut started = [0; 4];
    for _ in 0..1111 {
        let job = start(&mut l).unwrap();
        started[ids.iter().position(|&id| id == job.ticket.lane()).unwrap()] += 1;
        l.finish(job.ticket, Ok(()));
    }
    for (got, want) in started.iter().zip([1, 10, 100, 1000]) {
        assert!((want - 2..=want + 2).contains(got), "{started:?}");
    }
}

#[test]
fn staging_bounds_what_runs_but_never_stops_it() {
    let mut l = Lanes::default();
    let id = l.open(0, 64);
    let staging = lanes::DEFAULT_STAGING as u32;
    for size in [2 * staging, staging / 2, staging / 2, 1] {
        l.push(id, read_of(size, 0));
    }
    l.submit(id);
    let big = start(&mut l).expect("one always may start");
    assert!(start(&mut l).is_none());
    l.finish(big.ticket, Ok(()));
    let (a, _b) = (start(&mut l).unwrap(), start(&mut l).unwrap());
    assert!(start(&mut l).is_none());
    l.finish(a.ticket, Ok(()));
    assert!(start(&mut l).is_some());
}

#[test]
fn two_requests_never_write_the_same_memory_at_once() {
    let mut l = Lanes::default();
    let (one, two) = (l.open(0, 64), l.open(0, 64));
    l.push(one, read_of(100, 0x1000));
    l.push(two, read_of(100, 0x1063));
    l.push(two, read_of(100, 0x2000));
    l.submit(one);
    l.submit(two);
    let first = start(&mut l).unwrap();
    assert!(start(&mut l).is_none(), "one byte in common; and requests of a queue start in order");
    l.finish(first.ticket, Ok(()));
    assert!(start(&mut l).is_some() && start(&mut l).is_some());
}
