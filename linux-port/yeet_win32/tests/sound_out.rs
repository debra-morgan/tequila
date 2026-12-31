//! The sound output as the title uses it (1443aea20, 141e7f580, 1443adf30, 145bb6410): the same calls,
//! by the same places in the tables. No sound is made, but in the two tests that are ignored.
#![cfg(target_os = "linux")]

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use yeet_com::Guid;
use yeet_win32::linux::{export, play_nothing};

type This = *mut c_void;
type Id = *const Guid;

const ENUMERATOR: Guid =
    Guid::from_fields(0xbcde0395, 0xe52f, 0x467c, [0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e]);
const IID_ENUMERATOR: Guid =
    Guid::from_fields(0xa95664d2, 0x9614, 0x4f35, [0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6]);
const IID_CLIENT: Guid =
    Guid::from_fields(0x1cb9ad4c, 0xdbfa, 0x4c32, [0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2]);
const IID_SPATIAL: Guid =
    Guid::from_fields(0xbbf8e066, 0xaaaa, 0x49be, [0x9a, 0x4d, 0xfd, 0x2a, 0x85, 0x8e, 0xa2, 0x7f]);
const IID_STREAM: Guid =
    Guid::from_fields(0xbab5f473, 0xb423, 0x477b, [0x85, 0xf5, 0xb5, 0xa3, 0x32, 0xa0, 0x41, 0x53]);

const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const E_NOTFOUND: i32 = 0x8007_0490_u32 as i32;
const OUT_OF_ORDER: i32 = 0x8889_0101_u32 as i32;
const RESOURCES_INVALIDATED: i32 = 0x8889_0102_u32 as i32;
const NO_MORE_OBJECTS: i32 = 0x8889_0103_u32 as i32;
const NOT_STOPPED: i32 = 0x8889_010a_u32 as i32;
const OBJECT_NOT_AVAILABLE: i32 = 0x8889_010b_u32 as i32;
const ALREADY_ACTIVE: i32 = 0x8889_010c_u32 as i32;

const WAIT_OBJECT_0: u32 = 0;
const PASS: Duration = Duration::from_nanos(5_333_333);

/// Calls the method at a byte of an object's table.
macro_rules! call {
    ($object:expr, $slot:literal $(, $arg:expr => $type:ty)*) => {{
        let object: This = $object;
        let table = *object.cast::<*const usize>();
        let method: unsafe extern "win64" fn(This $(, $type)*) -> i32 =
            std::mem::transmute(table.byte_add($slot).read());
        method(object $(, $arg)*)
    }};
}

macro_rules! imported {
    ($dll:literal $name:literal fn($($arg:ty),*) $(-> $result:ty)?) => {{
        let at = yeet_kernel32::export($dll, $name).or_else(|| export($dll, $name)).expect($name);
        std::mem::transmute::<usize, unsafe extern "win64" fn($($arg),*) $(-> $result)?>(at)
    }};
}

unsafe fn release(object: This) -> i32 {
    unsafe { call!(object, 0x10) }
}

#[repr(C)]
struct Params {
    format: *const u16,
    objects: u32,
    dynamic: [u32; 2],
    category: u32,
    event: This,
    notify: This,
}

/// PROPVARIANT with a blob.
#[repr(C)]
struct Blob {
    kind: u16,
    reserved: [u16; 3],
    size: u32,
    data: *const Params,
}

struct Output {
    enumerator: This,
    collection: This,
    device: This,
    spatial: This,
    stream: This,
    event: This,
    channels: u16,
}

impl Output {
    unsafe fn open(objects: u32) -> Self {
        unsafe {
            type Create = unsafe extern "win64" fn(*const Guid, This, u32, *const Guid, *mut This) -> i32;
            let create = export("api-ms-win-core-com-l1-1-0.dll", "CoCreateInstance").unwrap();
            let create: Create = std::mem::transmute(create);
            let free = imported!("api-ms-win-core-com-l1-1-0.dll" "CoTaskMemFree" fn(This));
            let create_event = imported!("KERNEL32.dll" "CreateEventW" fn(This, i32, i32, *const u16) -> This);
            let [mut enumerator, mut collection, mut device, mut client, mut spatial, mut stream] = [null_mut(); 6];

            assert_eq!(create(&ENUMERATOR, null_mut(), 0x17, &IID_ENUMERATOR, &mut enumerator), 0);
            let mut notified = 0usize;
            assert_eq!(call!(enumerator, 0x30, (&raw mut notified).cast() => This), 0);
            assert_eq!(call!(enumerator, 0x18, 0 => u32, 1 => u32, &mut collection => *mut This), 0);
            let mut count = 0u32;
            assert_eq!((call!(collection, 0x18, &mut count => *mut u32), count), (0, 1));
            assert_eq!(call!(enumerator, 0x20, 0 => u32, 0 => u32, &mut device => *mut This), 0);
            let mut id = null_mut::<u16>();
            assert_eq!(call!(device, 0x28, &mut id => *mut *mut u16), 0);
            assert_ne!(*id, 0);
            free(id.cast());

            assert_eq!(
                call!(device, 0x18, &IID_CLIENT => Id, 1 => u32, null_mut() => This, &mut client => *mut This),
                0
            );
            let mut mix = null_mut::<u16>();
            assert_eq!(call!(client, 0x40, &mut mix => *mut *mut u16), 0);
            let channels = mix.add(1).read();
            free(mix.cast());
            assert_eq!(release(client), 0);

            assert_eq!(
                call!(device, 0x18, &IID_SPATIAL => Id, 1 => u32, null_mut() => This, &mut spatial => *mut This),
                0
            );
            let (mut formats, mut format) = (null_mut(), null::<u16>());
            assert_eq!(call!(spatial, 0x30, &mut formats => *mut This), 0);
            assert_eq!((call!(formats, 0x18, &mut count => *mut u32), count), (0, 1));
            assert_eq!(call!(formats, 0x20, 0 => u32, &mut format => *mut *const u16), 0);
            // Float, one channel, 48 kHz, 4 bytes.
            assert_eq!(
                format.cast::<[u16; 9]>().read_unaligned(), // WAVEFORMATEX is packed
                [3, 1, 48_000, 0, 60_928, 2, 4, 32, 0].map(|v: u32| v as u16)
            );
            assert_eq!(call!(spatial, 0x40, format => *const u16), 0);

            let event = create_event(null_mut(), 0, 0, null());
            let params = Params { format, objects, dynamic: [0; 2], category: 6, event, notify: null_mut() };
            let blob = Blob { kind: 0x41, reserved: [0; 3], size: 0x28, data: &params };
            assert_eq!(call!(spatial, 0x50, &blob => *const Blob, &IID_STREAM => Id, &mut stream => *mut This), 0);
            Self { enumerator, collection, device, spatial, stream, event, channels }
        }
    }

    unsafe fn wait(&self) -> u32 {
        unsafe { imported!("KERNEL32.dll" "WaitForSingleObject" fn(This, u32) -> u32)(self.event, 100) }
    }

    /// One pass of the title's: waits, and fills the objects with `sample`.
    unsafe fn pass(&self, kinds: &[u32], objects: &mut Vec<This>, mut sample: impl FnMut(usize) -> f32) {
        unsafe {
            assert_eq!(self.wait(), WAIT_OBJECT_0, "the title would start its device over");
            let (mut dynamic, mut frames) = (1u32, 0u32);
            assert_eq!(call!(self.stream, 0x40, &mut dynamic => *mut u32, &mut frames => *mut u32), 0);
            assert_eq!((dynamic, frames), (0, 256));
            for &kind in &kinds[objects.len()..] {
                let mut object = null_mut();
                assert_eq!(call!(self.stream, 0x50, kind => u32, &mut object => *mut This), 0);
                objects.push(object);
            }
            for &object in objects.iter() {
                let (mut buffer, mut bytes) = (null_mut::<f32>(), 0u32);
                assert_eq!(call!(object, 0x18, &mut buffer => *mut *mut f32, &mut bytes => *mut u32), 0);
                assert_eq!(bytes, 1024);
                for i in 0..256 {
                    buffer.add(i).write(sample(i));
                }
            }
            assert_eq!(call!(self.stream, 0x48), 0);
        }
    }

    /// As the title does it: the objects are not released, and the event is closed last.
    unsafe fn close(self) {
        unsafe {
            let mut notified = 0usize;
            assert_eq!(call!(self.enumerator, 0x38, (&raw mut notified).cast() => This), 0);
            for object in [self.enumerator, self.collection, self.device, self.spatial, self.stream] {
                assert_eq!(release(object), 0);
            }
            assert_eq!(imported!("KERNEL32.dll" "CloseHandle" fn(This) -> i32)(self.event), 1);
        }
    }
}

const KINDS: [u32; 2] = [2, 4];

#[test]
fn a_device_that_plays_nothing_asks_for_passes_in_real_time() {
    play_nothing();
    // SAFETY: the title's calls, on live objects.
    unsafe {
        let output = Output::open(6);
        assert_eq!(output.channels, 2);
        assert_ne!(output.wait(), WAIT_OBJECT_0, "asked before the start");
        assert_eq!(call!(output.stream, 0x28), 0);
        assert_eq!(output.wait(), WAIT_OBJECT_0);
        let start = Instant::now();
        let mut objects = Vec::new();
        const PASSES: u32 = 100;
        for _ in 0..PASSES {
            output.pass(&KINDS, &mut objects, |_| 0.25);
        }
        // Late passes are caught up on, for at most 80 ms.
        let took = start.elapsed();
        assert!(took > PASS * (PASSES - 2) - Duration::from_millis(80), "too fast: {took:?}");
        assert!(took < PASS * PASSES * 3, "too slow: {took:?}");
        output.close();
        for object in objects {
            release(object);
        }
    }
}

#[test]
fn a_stream_starts_over_and_its_objects_do_not_keep_it() {
    play_nothing();
    // SAFETY: as above.
    unsafe {
        for _ in 0..3 {
            let output = Output::open(6);
            assert_eq!(call!(output.stream, 0x30), 0);
            assert_eq!(call!(output.stream, 0x38), 0);
            assert_eq!(call!(output.stream, 0x28), 0);
            let mut objects = Vec::new();
            output.pass(&KINDS, &mut objects, |_| 0.0);
            // The title takes a refused Reset for a lost device.
            assert_eq!(call!(output.stream, 0x38), NOT_STOPPED);
            output.close();
            let (mut buffer, mut bytes) = (null_mut::<f32>(), 0u32);
            for object in objects {
                let got = call!(object, 0x18, &mut buffer => *mut *mut f32, &mut bytes => *mut u32);
                assert!(matches!(got, OUT_OF_ORDER | RESOURCES_INVALIDATED), "{got:#x}");
                assert_eq!(release(object), 0);
            }
        }
    }
}

#[test]
fn wrong_calls_are_refused() {
    play_nothing();
    // SAFETY: as above.
    unsafe {
        let output = Output::open(6);
        let mut out = 8 as This;
        assert_eq!(call!(output.enumerator, 0x20, 1 => u32, 0 => u32, &mut out => *mut This), E_NOTFOUND);
        assert!(out.is_null());
        assert_eq!(call!(output.device, 0x20, 0 => u32, &mut out => *mut This), E_NOTIMPL);
        assert_eq!(
            call!(output.device, 0x18, &IID_STREAM => Id, 1 => u32, null_mut() => This, &mut out => *mut This),
            E_NOINTERFACE
        );
        assert_eq!(call!(output.stream, 0x48), OUT_OF_ORDER);
        assert_eq!(call!(output.stream, 0x50, 1 => u32, &mut out => *mut This), NO_MORE_OBJECTS);
        assert_eq!(call!(output.stream, 0x50, 6 => u32, &mut out => *mut This), E_INVALIDARG);
        assert_eq!(call!(output.stream, 0x50, 8 => u32, &mut out => *mut This), OBJECT_NOT_AVAILABLE);
        let mut object = null_mut();
        assert_eq!(call!(output.stream, 0x50, 2 => u32, &mut object => *mut This), 0);
        assert_eq!(call!(output.stream, 0x50, 2 => u32, &mut out => *mut This), ALREADY_ACTIVE);
        assert_eq!(release(object), 0);
        assert_eq!(call!(output.stream, 0x50, 2 => u32, &mut object => *mut This), 0);
        let [mut x, mut y, mut z] = [9.0f32; 3];
        assert_eq!(
            call!(output.spatial, 0x18, 0x2_0000 => u32, &mut x => *mut f32, &mut y => *mut f32, &mut z => *mut f32),
            0
        );
        assert_eq!([x, y, z], [0.0, 0.0, 1.0]);
        release(object);
        output.close();
    }
}

/// Four seconds of a quiet 440 Hz tone.
unsafe fn tone() {
    unsafe {
        let output = Output::open(6);
        assert_eq!(call!(output.stream, 0x28), 0);
        let (mut objects, mut at) = (Vec::new(), 0usize);
        for _ in 0..750 {
            output.pass(&KINDS, &mut objects, |i| {
                ((at + i) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.05
            });
            at = (at + 256) % 48_000;
        }
        output.close();
        for object in objects {
            release(object);
        }
    }
}

#[test]
#[ignore = "plays a tone on the default output"]
fn a_tone_on_the_real_device() {
    // SAFETY: the title's calls, on live objects.
    unsafe { tone() }
}

/// For a PipeWire of its own, whose folder has to be named twice, so that it can't be the desktop's.
#[test]
#[ignore = "needs a PipeWire server of its own"]
fn a_tone_on_a_private_server() {
    let named = std::env::var("YEET_TEST_PIPEWIRE").expect("YEET_TEST_PIPEWIRE: the server's folder");
    assert_eq!(std::env::var("PIPEWIRE_RUNTIME_DIR").as_deref(), Ok(&*named));
    assert!(std::env::var_os("PIPEWIRE_REMOTE").is_none() && !named.starts_with("/run"));
    // SAFETY: as above.
    unsafe { tone() }
}
