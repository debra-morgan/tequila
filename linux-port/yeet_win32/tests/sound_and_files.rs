//! The sound hardware and DirectStorage without Windows, called as the title calls them: through the
//! addresses the loader binds.
#![cfg(target_os = "linux")]

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use yeet_win32::linux::export;

/// `"dll": name(types) -> type;` as local variables.
macro_rules! bound {
    ($($dll:literal: $name:ident($($arg:ty),*) $(-> $result:ty)?;)+) => {$(
        let at = export($dll, stringify!($name)).expect(stringify!($name));
        // SAFETY: the function of this name has this type.
        #[allow(non_snake_case)]
        let $name: unsafe extern "win64" fn($($arg),*) $(-> $result)? = unsafe { std::mem::transmute(at) };
    )+};
}

/// A method of an object whose table comes first.
///
/// # Safety
/// `object` is one, and `F` the type of the method at byte `slot`.
unsafe fn method<F: Copy>(object: *mut c_void, slot: usize) -> F {
    // SAFETY: the caller's.
    unsafe { (*object.cast::<*const F>()).add(slot / 8).read() }
}

#[test]
fn sound_memory_is_the_devices_and_the_coprocessor_connects() {
    bound! {
        "AcpHal.dll": ApuCreateHeap(u32, u32) -> i32;
        "AcpHal.dll": ApuAlloc(*mut *mut u8, *mut u32, u32, u32, u32) -> i32;
        "AcpHal.dll": ApuFree(*mut u8);
        "AcpHal.dll": ApuMapVirtualAddress(*const u8) -> u32;
        "AcpHal.dll": ApuMapApuAddress(u32) -> *mut u8;
        "AcpHal.dll": AcpHalCreate(*mut *mut c_void) -> i32;
    }
    // SAFETY: valid arguments; the memory is used while it is allocated.
    unsafe {
        assert_eq!(ApuCreateHeap(64 << 20, 16 << 20), 0);
        let (mut at, mut device) = (null_mut(), 0);
        assert_eq!(ApuAlloc(&mut at, &mut device, 0x1000, 0x100, 0), 0);
        assert_eq!((at.addr() % 0x100, *at), (0, 0));
        at.write(7);
        assert_eq!((ApuMapVirtualAddress(at), ApuMapApuAddress(device)), (device, at));
        ApuFree(at);

        let mut acp = null_mut();
        assert_eq!(AcpHalCreate(&mut acp), 0);
        let connect: unsafe extern "win64" fn(*mut c_void, u32, u32) -> i32 = method(acp, 0);
        let messages: unsafe extern "win64" fn(*mut c_void) -> u32 = method(acp, 0x20);
        let release: unsafe extern "win64" fn(*mut c_void) = method(acp, 0x28);
        assert_eq!((connect(acp, 16, 16), messages(acp)), (0, 0));
        release(acp);
    }
}

#[test]
fn an_opus_command_signals_an_event_the_title_can_wait_on() {
    #[repr(C)]
    struct Input {
        process: u32,
        streams: u32,
        per_stream: u32,
        memory: u32,
        frames: u32,
        options: u32,
    }
    #[repr(C)]
    struct Output {
        memory: *mut c_void,
        event: *mut c_void,
    }
    bound! {
        "xapu.dll": XApuConnect(*const Input, *mut Output, *mut *mut c_void) -> i32;
        "xapu.dll": XApuEnqueueCommand(*mut c_void, *const [u32; 6], *mut u32) -> i32;
        "xapu.dll": XApuDisconnect(*mut c_void) -> i32;
    }
    let wait = yeet_kernel32::export("KERNEL32.dll", "WaitForSingleObject").unwrap();
    // SAFETY: its type.
    let wait: unsafe extern "win64" fn(*mut c_void, u32) -> u32 = unsafe { std::mem::transmute(wait) };
    let input = Input { process: 1, streams: 1, per_stream: 4, memory: 0x1000, frames: 0, options: 8 };
    let (mut output, mut handle) = (Output { memory: null_mut(), event: null_mut() }, null_mut());
    // SAFETY: valid arguments, and a command of no more than its head.
    unsafe {
        assert_eq!(XApuConnect(&input, &mut output, &mut handle), 0);
        assert!(!output.memory.is_null() && !output.event.is_null());
        assert_eq!(wait(output.event, 0), 0x102, "nothing is done yet");
        // A notification, with the option to signal.
        assert_eq!(XApuEnqueueCommand(handle, &[4, 0, 1, 1, 0, 0], null_mut()), 0);
        assert_eq!(wait(output.event, 0), 0);
        assert_eq!(XApuDisconnect(handle), 0);
    }
}

#[test]
fn storage_reads_a_file_by_the_titles_path() {
    #[repr(C)]
    struct Request {
        options: u64,
        destination: *mut c_void,
        page_offset: u64,
        destination_size: u32,
        source: *const c_void,
        offset: u64,
        source_size: u32,
        intermediate_size: u32,
        tag: u64,
        name: *const u8,
    }
    #[repr(C)]
    struct QueueDesc {
        source_type: u64,
        capacity: u16,
        priority: i8,
        name: *const u8,
        unknown: u64,
    }
    /// The factory's, from 1428c9460.
    #[repr(C)]
    struct Id(u32, u16, u16, [u8; 8]);
    const FACTORY: Id = Id(0x62959d11, 0xd45f, 0x4884, [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae]);
    type This = *mut c_void;

    bound! { "XCRDAPI.dll": DStorageGetFactory(*const Id, *mut This) -> i32; }
    // More than one block of reads, so that several workers take part.
    let bytes: Vec<u8> = (0..5_000_000u32).map(|i| (i ^ (i >> 9)) as u8).collect();
    let folder = std::env::temp_dir().join(format!("yeet-storage-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Data.pak"), &bytes).unwrap();
    yeet_kernel32::mount_at('Q', &folder);
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();

    // SAFETY: the interfaces' methods with their types, and valid arguments; `into` outlives the read.
    unsafe {
        let mut factory = null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), 0);
        let open: unsafe extern "win64" fn(This, *const u16, *const Id, *mut This) -> i32 = method(factory, 0x20);
        let statuses: unsafe extern "win64" fn(This, u32, *const u8, *const Id, *mut This) -> i32 =
            method(factory, 0x28);
        let queues: unsafe extern "win64" fn(This, *const QueueDesc, *const Id, *mut This) -> i32 =
            method(factory, 0x50);

        let (mut file, mut status, mut queue) = (null_mut(), null_mut(), null_mut());
        assert_eq!(open(factory, wide("Q:\\none.pak").as_ptr(), null(), &mut file), 0x8007_0002_u32 as i32);
        assert_eq!(open(factory, wide("q:\\data.PAK").as_ptr(), null(), &mut file), 0);
        assert_eq!(statuses(factory, 1, null(), null(), &mut status), 0);
        let desc = QueueDesc { source_type: 0, capacity: 0x80, priority: 0, name: null(), unknown: 1 };
        assert_eq!(queues(factory, &desc, null(), &mut queue), 0);

        let mut into = vec![0u8; bytes.len() - 100];
        let request = Request {
            options: 0,
            destination: into.as_mut_ptr().cast(),
            page_offset: 0,
            destination_size: into.len() as u32,
            source: file,
            offset: 100,
            source_size: into.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: null(),
        };
        let enqueue: unsafe extern "win64" fn(This, *const Request) = method(queue, 0x18);
        let enqueue_status: unsafe extern "win64" fn(This, This, u32) = method(queue, 0x20);
        let submit: unsafe extern "win64" fn(This) = method(queue, 0x30);
        let done: unsafe extern "win64" fn(This, u32) -> bool = method(status, 0x18);
        let result: unsafe extern "win64" fn(This, u32) -> i32 = method(status, 0x20);
        enqueue(queue, &request);
        enqueue_status(queue, status, 0);
        submit(queue);
        while !done(status, 0) {
            std::thread::yield_now();
        }
        assert_eq!(result(status, 0), 0);
        assert!(into == bytes[100..]);
        let release: unsafe extern "win64" fn(This) -> u32 = method(file, 0x10);
        assert_eq!(release(file), 0);
    }
    std::fs::remove_dir_all(folder).unwrap();
}
