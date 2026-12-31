//! The title's file loading: the console's DirectStorage (XCRDAPI.dll `DStorageGetFactory`), whose
//! interfaces, slots and requests differ from the PC's dstorage.dll. Contracts for the port's C in
//! src/files/dstorage_pc.h; design in notes/files.md and notes/dstorage-workers.md.
//!
//! Here: the objects the title calls and where a request's bytes go. `lanes` decides what runs
//! next and completes statuses in order, `work` reads and decodes, `host` is Windows.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/dstorage.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md. Destinations are the port's: CPU and GPU memory are apart, and
//! what the GPU needs goes through the pager's hooks.

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};

use yeet_com::{E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY, Guid, S_OK};

use crate::HRESULT;
use lanes::{Command, FileRef, Read, Status};
use work::Pool;

mod decode;
#[cfg(all(windows, not(test)))]
mod host;
#[cfg(all(target_os = "linux", not(test)))]
#[path = "dstorage/linux.rs"]
mod host;
#[cfg(test)]
#[path = "dstorage/tests/stand_in.rs"]
mod host;
mod lanes;
#[cfg(test)]
mod tests;
mod work;

const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

const FACTORY_IID: Guid =
    Guid::from_fields(0x62959d11, 0xd45f, 0x4884, [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae]);

fn from_win32(code: u32) -> HRESULT {
    const ERROR_HANDLE_EOF: u32 = 38;
    match code {
        0 => yeet_com::E_FAIL,
        ERROR_HANDLE_EOF => END_OF_FILE,
        code => (0x8007_0000 | (code & 0xffff)) as i32,
    }
}

/// One line to the debugger, without file or asset names. A broken package must not flood the log.
fn say(line: std::fmt::Arguments<'_>) {
    const MOST: u32 = 200;
    static LINES: AtomicU32 = AtomicU32::new(0);
    if LINES.load(Ordering::Relaxed) < MOST && LINES.fetch_add(1, Ordering::Relaxed) < MOST {
        crate::sys::debug_line(&format!("files: DirectStorage: {line}"));
    }
}

/// A read request as the title builds it (1428c9960, 144ffd520).
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page numbers.
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page the bytes start.
    page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// The size between zlib and BCPack.
    intermediate_size: u32,
    tag: u64,
    name: *const c_char,
}
const _: () = assert!(size_of::<Request>() == 0x48);

const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;

impl Request {
    fn packed(&self) -> bool {
        self.options & (ZLIB | BCPACK) != 0
    }

    /// Whether the source is our file object: other options name a source that is not one, and such
    /// a request is refused.
    fn reads_file(&self) -> bool {
        self.options & !(ZLIB | BCPACK | PAGE_DESTINATION) == 0 && !self.source.is_null()
    }
}

// ---- Destinations -------------------------------------------------------------------------------

/// `FilesPcDest`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FilesPcDest {
    kind: u32,
    cpu: *mut c_void,
    token: *mut c_void,
}

/// `FilesPcDestKind`.
const RAM: u32 = 0;
const PAGES: u32 = 3;

type Resolve = unsafe extern "C" fn(*mut c_void, *mut u8, usize, *mut FilesPcDest) -> bool;
type ResolvePages = unsafe extern "C" fn(*mut c_void, *const u64, u32, usize, *mut FilesPcDest) -> bool;
type Landed = unsafe extern "C" fn(*mut c_void, *mut c_void, bool);
type Dropped = unsafe extern "C" fn(*mut c_void, *mut c_void);
type Acquire = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FilesPcPageHooks {
    resolve_pages: Option<ResolvePages>,
    resolve_address: Option<Resolve>,
    landed: Option<Landed>,
    dropped: Option<Dropped>,
    acquire: Option<Acquire>,
}

/// The pager's hooks, with their context.
struct Hooks {
    ctx: *mut c_void,
    pages: Option<ResolvePages>,
    address: Option<Resolve>,
    landed: Option<Landed>,
    dropped: Option<Dropped>,
    acquire: Option<Acquire>,
}

/// Set once in a run, so a replaced set is never freed: requests under way still use it.
static PAGE_HOOKS: AtomicPtr<Hooks> = AtomicPtr::new(std::ptr::null_mut());

fn hooks() -> Option<&'static Hooks> {
    // SAFETY: null, or from `files_pc_set_page_destination_hooks`, which never frees.
    unsafe { PAGE_HOOKS.load(Ordering::Acquire).as_ref() }
}

/// # Safety
/// `hooks` is null or valid for the call; its functions may be called with `ctx` from any thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn files_pc_set_page_destination_hooks(hooks: *const FilesPcPageHooks, ctx: *mut c_void) {
    // SAFETY: the caller's.
    let hooks = unsafe { hooks.as_ref() }.map(|h| Hooks {
        ctx,
        pages: h.resolve_pages,
        address: h.resolve_address,
        landed: h.landed,
        dropped: h.dropped,
        acquire: h.acquire,
    });
    let hooks = hooks.map_or(std::ptr::null_mut(), |h| Box::into_raw(Box::new(h)));
    PAGE_HOOKS.store(hooks, Ordering::Release);
}

/// Where one request's bytes go. The hooks hear once of each destination they gave: `landed`, or
/// `dropped` if the request never ran.
struct Destination {
    kind: u32,
    cpu: *mut u8,
    claim: Option<(&'static Hooks, *mut c_void)>,
}

impl Destination {
    /// Decided when the title enqueues, on its thread: the pager's (page destinations, and
    /// addresses in its windows), else the title's address, written in place.
    fn of(request: &Request) -> Destination {
        let (address, len) = (request.destination.cast::<u8>(), request.destination_size as usize);
        let dest = FilesPcDest { kind: RAM, cpu: request.destination, token: std::ptr::null_mut() };
        let by_pages = request.options & PAGE_DESTINATION != 0;
        let ask = |hooks: &'static Hooks, dest: &mut FilesPcDest| {
            // SAFETY: the hooks' contract (dstorage_pc.h); `dest` is ours.
            unsafe {
                match (by_pages, hooks.pages, hooks.address) {
                    (true, Some(resolve), _) => {
                        resolve(hooks.ctx, address.cast(), (request.page_offset & 0xffff) as u32, len, dest)
                    }
                    (false, _, Some(resolve)) => resolve(hooks.ctx, address, len, dest),
                    _ => false,
                }
            }
        };
        let mut answer = dest;
        if let Some(hooks) = hooks()
            && ask(hooks, &mut answer)
        {
            let claim = (answer.kind == PAGES).then_some((hooks, answer.token));
            return Destination { kind: answer.kind, cpu: answer.cpu.cast(), claim };
        }
        Destination { kind: RAM, cpu: dest.cpu.cast(), claim: None }
    }

    /// The memory to write, on the worker, just before the request writes it: upload memory is held
    /// only while a request runs (notes/streaming.md "Landing").
    fn acquire(&mut self) -> Result<(), HRESULT> {
        if self.kind != PAGES || !self.cpu.is_null() {
            return Ok(());
        }
        if let Some((hooks, token)) = self.claim
            && let Some(acquire) = hooks.acquire
        {
            // SAFETY: the hooks' contract; the token has not landed.
            self.cpu = unsafe { acquire(hooks.ctx, token) }.cast();
        }
        if self.cpu.is_null() { Err(E_OUTOFMEMORY) } else { Ok(()) }
    }

    /// The request is over. The pager's copy into its GPU window is queued in here, so this comes
    /// before the status can complete (notes/pager.md item 4).
    fn landed(mut self, ok: bool) {
        if let Some((hooks, token)) = self.claim.take()
            && let Some(landed) = hooks.landed
        {
            // SAFETY: the hooks' contract; the claim is gone, so the token is given back once.
            unsafe { landed(hooks.ctx, token, ok) };
        }
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        if let Some((hooks, token)) = self.claim.take()
            && let Some(dropped) = hooks.dropped
        {
            // SAFETY: as in `landed`.
            unsafe { dropped(hooks.ctx, token) };
        }
    }
}

// ---- Objects ------------------------------------------------------------------------------------

type Out = *mut *mut c_void;

#[repr(transparent)]
struct Methods<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Methods<N> {}

/// What the title holds: the console's method table first.
#[repr(C)]
struct Instance<T: 'static> {
    methods: *const (),
    refs: AtomicU32,
    state: T,
}

trait Interface: Sized {
    const IID: Guid;
    fn methods() -> *const ();
}

impl<T: Interface> Instance<T> {
    fn create(state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance { methods: T::methods(), refs: AtomicU32::new(1), state })).cast()
    }
}

/// # Safety
/// `this` is an instance of ours that the caller holds; `iid` is null or a GUID, `out` null or
/// writable.
unsafe extern "win64" fn query<T: Interface>(this: *mut Instance<T>, iid: *const Guid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's.
    unsafe {
        if iid.as_ref() != Some(&T::IID) {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        }
        add_ref(this);
        *out = this.cast();
    }
    S_OK
}

/// # Safety
/// `this` is an instance of ours that the caller holds.
unsafe extern "win64" fn add_ref<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: the caller's.
    unsafe { &(*this).refs }.fetch_add(1, Ordering::Relaxed) + 1
}

/// # Safety
/// `this` is an instance of ours; the caller gives up its reference.
unsafe extern "win64" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: the caller's.
    let left = unsafe { &(*this).refs }.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; made by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

const OBJECTS: [&str; 4] = ["factory", "file", "status", "queue"];
const FACTORY: usize = 0;
const FILE: usize = 1;
const STATUS: usize = 2;
const QUEUE: usize = 3;

/// A slot the title is not known to call.
extern "win64" fn missing<const OBJECT: usize, const SLOT: usize>() -> HRESULT {
    say(format_args!("{} slot {SLOT:#x} called (not implemented)", OBJECTS[OBJECT]));
    E_NOTIMPL
}

// ---- Factory ------------------------------------------------------------------------------------

/// Lives for the process.
#[repr(transparent)]
struct Factory(&'static Methods<16>);
static THE_FACTORY: Factory = Factory(&FACTORY_METHODS);

/// # Safety
/// `iid` is null or a GUID, `out` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn PC_DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    let this = (&raw const THE_FACTORY).cast_mut().cast();
    // SAFETY: the caller's.
    let hr = unsafe { factory_query(this, iid, out) };
    if hr == E_NOINTERFACE {
        say(format_args!("DStorageGetFactory with an unknown interface"));
    }
    hr
}

unsafe extern "win64" fn factory_query(this: *mut c_void, iid: *const Guid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes a GUID (null tolerated) and an out pointer.
    unsafe {
        let ours = iid.as_ref() == Some(&FACTORY_IID);
        *out = if ours { this } else { std::ptr::null_mut() };
        if ours { S_OK } else { E_NOINTERFACE }
    }
}

extern "win64" fn factory_refs(_: *mut c_void) -> u32 {
    1
}

unsafe extern "win64" fn open_file(_: *mut c_void, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title's out pointer and GUID (null tolerated).
    let other = unsafe {
        *out = std::ptr::null_mut();
        iid.as_ref().is_some_and(|iid| *iid != <host::File as Interface>::IID)
    };
    if path.is_null() {
        return E_INVALIDARG;
    }
    if other {
        say(format_args!("OpenFile with another iid"));
    }
    // SAFETY: the title's NUL-terminated path.
    let file = match unsafe { host::File::open(path) } {
        Ok(file) => file,
        Err(code) => {
            say(format_args!("opening a file failed: {code}"));
            return from_win32(code);
        }
    };
    let Some(pool) = Pool::get() else { return E_OUTOFMEMORY };
    if let Err(code) = pool.port.attach(&file) {
        return from_win32(code);
    }
    static LIMIT: AtomicU32 = AtomicU32::new(u32::MAX);
    if LIMIT.swap(file.limit, Ordering::Relaxed) != file.limit {
        say(format_args!("the device takes {} reads at once (0: not told)", file.limit));
    }
    // SAFETY: writable, as above.
    unsafe { *out = Instance::create(file) };
    S_OK
}

unsafe extern "win64" fn create_status_array(
    _: *mut c_void,
    capacity: u32,
    _name: *const c_char,
    _iid: *const Guid,
    out: Out,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut entries = Vec::new();
    let made = entries.try_reserve_exact(capacity as usize).is_ok();
    if made {
        entries.resize_with(capacity as usize, || AtomicI32::new(S_OK));
    }
    // SAFETY: the title's out pointer.
    unsafe { *out = if made { Instance::create(StatusArray { entries }) } else { std::ptr::null_mut() } };
    if made { S_OK } else { E_OUTOFMEMORY }
}

/// The title asks 32 MiB and breaks if this fails (141d8e4d0).
extern "win64" fn set_staging_buffer_size(_: *mut c_void, size: u32) -> HRESULT {
    lanes::STAGING.store(if size == 0 { lanes::DEFAULT_STAGING } else { size.into() }, Ordering::Relaxed);
    if let Some(pool) = Pool::started() {
        // Under the lock, so that a worker that has just read the old size is asleep by now.
        drop(pool.lock());
        pool.port.wake();
    }
    S_OK
}

/// The most source bytes in flight; the upload ring is sized from it (src/memory/upload_ring_pc.h).
#[unsafe(no_mangle)]
pub extern "C" fn files_pc_staging_size() -> u64 {
    lanes::STAGING.load(Ordering::Relaxed)
}

/// Built in 1428c9460.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

unsafe extern "win64" fn create_queue(
    _: *mut c_void,
    desc: *const QueueDesc,
    _iid: *const Guid,
    out: Out,
) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title's out pointer and description (null tolerated).
    let desc = unsafe {
        *out = std::ptr::null_mut();
        desc.as_ref()
    };
    let Some(desc) = desc else { return E_INVALIDARG };
    let Some(pool) = Pool::get() else { return E_OUTOFMEMORY };
    let id = pool.lock().open(desc.priority, desc.capacity);
    // SAFETY: as above.
    unsafe { *out = Instance::create(Queue { id }) };
    S_OK
}

static FACTORY_METHODS: Methods<16> = Methods([
    factory_query as *const (),
    factory_refs as *const (),
    factory_refs as *const (),
    missing::<FACTORY, 0x18> as *const (),
    open_file as *const (),           // 0x20
    create_status_array as *const (), // 0x28
    missing::<FACTORY, 0x30> as *const (),
    missing::<FACTORY, 0x38> as *const (),
    set_staging_buffer_size as *const (), // 0x40
    missing::<FACTORY, 0x48> as *const (),
    create_queue as *const (), // 0x50
    missing::<FACTORY, 0x58> as *const (),
    missing::<FACTORY, 0x60> as *const (),
    missing::<FACTORY, 0x68> as *const (),
    missing::<FACTORY, 0x70> as *const (),
    missing::<FACTORY, 0x78> as *const (),
]);

// ---- File ---------------------------------------------------------------------------------------

/// Requests hold a reference, so the title may release a file with reads of it queued.
impl Interface for host::File {
    const IID: Guid =
        Guid::from_fields(0x43704f9f, 0x27c6, 0x4a9f, [0x88, 0x15, 0xd1, 0x65, 0x27, 0x89, 0x4d, 0xf4]);

    fn methods() -> *const () {
        (&raw const FILE_METHODS).cast()
    }
}

static FILE_METHODS: Methods<8> = Methods([
    query::<host::File> as *const (),
    add_ref::<host::File> as *const (),
    release::<host::File> as *const (),
    missing::<FILE, 0x18> as *const (),
    missing::<FILE, 0x20> as *const (),
    missing::<FILE, 0x28> as *const (),
    missing::<FILE, 0x30> as *const (),
    missing::<FILE, 0x38> as *const (),
]);

// ---- Status array -------------------------------------------------------------------------------

/// HRESULTs; `E_PENDING` from enqueue until complete.
struct StatusArray {
    entries: Vec<AtomicI32>,
}

impl Interface for StatusArray {
    const IID: Guid =
        Guid::from_fields(0xcd66d752, 0x2786, 0x44f7, [0x90, 0x70, 0xe2, 0xa6, 0xfd, 0xad, 0x3f, 0x1b]);

    fn methods() -> *const () {
        (&raw const STATUS_METHODS).cast()
    }
}

/// The first failure of the requests before the entry, success, or `E_PENDING`. Acquire: with it
/// the title sees all the requests wrote.
unsafe extern "win64" fn status_result(this: *mut Instance<StatusArray>, index: u32) -> HRESULT {
    // SAFETY: an array the title holds.
    let entries = unsafe { &(*this).state.entries };
    entries.get(index as usize).map_or(E_INVALIDARG, |entry| entry.load(Ordering::Acquire))
}

/// Polled by 1400e8960.
unsafe extern "win64" fn is_complete(this: *mut Instance<StatusArray>, index: u32) -> bool {
    // SAFETY: the caller's.
    unsafe { status_result(this, index) != E_PENDING }
}

static STATUS_METHODS: Methods<8> = Methods([
    query::<StatusArray> as *const (),
    add_ref::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
    missing::<STATUS, 0x28> as *const (),
    missing::<STATUS, 0x30> as *const (),
    missing::<STATUS, 0x38> as *const (),
]);

// ---- Queue --------------------------------------------------------------------------------------

/// A lane of the scheduler, by number.
struct Queue {
    id: u64,
}

impl Interface for Queue {
    const IID: Guid =
        Guid::from_fields(0x3c02cb0c, 0xc050, 0x4195, [0x99, 0xa1, 0xa1, 0xce, 0x94, 0xba, 0x33, 0xc5]);

    fn methods() -> *const () {
        (&raw const QUEUE_METHODS).cast()
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        if let Some(pool) = Pool::get() {
            pool.close(self.id);
        }
    }
}

/// Copies the request (the title reuses its own); it starts at Submit.
unsafe extern "win64" fn enqueue_request(this: *mut Instance<Queue>, request: *const Request) {
    // SAFETY: the title's request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else { return };
    let Some(pool) = Pool::get() else { return };
    let read = Read::new(request, Destination::of(&request), FileRef::of(&request));
    // SAFETY: a queue the title holds.
    pool.enqueue(unsafe { (*this).state.id }, Command::Read(read));
}

/// The entry completes after every request enqueued before it.
unsafe extern "win64" fn enqueue_status(this: *mut Instance<Queue>, array: *mut Instance<StatusArray>, index: u32) {
    if array.is_null() {
        return;
    }
    // SAFETY: an array the title holds.
    let Some(status) = (unsafe { Status::of(array, index) }) else {
        say(format_args!("status entry {index} out of range"));
        return;
    };
    let Some(pool) = Pool::get() else { return };
    // SAFETY: a queue the title holds.
    pool.enqueue(unsafe { (*this).state.id }, Command::Status(status));
}

unsafe extern "win64" fn submit(this: *mut Instance<Queue>) {
    if let Some(pool) = Pool::get() {
        // SAFETY: a queue the title holds.
        pool.submit(unsafe { (*this).state.id });
    }
}

/// Ends the queue whatever its reference count: work that has not started never completes. The title
/// calls this, not Release (1428c9610).
unsafe extern "win64" fn close(this: *mut Instance<Queue>) {
    if let Some(pool) = Pool::get() {
        // SAFETY: a queue the title holds.
        pool.close(unsafe { (*this).state.id });
    }
}

static QUEUE_METHODS: Methods<16> = Methods([
    query::<Queue> as *const (),
    add_ref::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (),        // 0x18
    enqueue_status as *const (),         // 0x20
    missing::<QUEUE, 0x28> as *const (), // the PC's fence signal
    submit as *const (),                 // 0x30
    missing::<QUEUE, 0x38> as *const (), // the PC's cancel by tag
    close as *const (),                  // 0x40
    missing::<QUEUE, 0x48> as *const (),
    missing::<QUEUE, 0x50> as *const (),
    missing::<QUEUE, 0x58> as *const (),
    missing::<QUEUE, 0x60> as *const (),
    missing::<QUEUE, 0x68> as *const (),
    missing::<QUEUE, 0x70> as *const (),
    missing::<QUEUE, 0x78> as *const (),
]);
