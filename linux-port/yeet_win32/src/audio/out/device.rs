//! The enumerator, its one device, and what the device's `IAudioClient` tells about its format.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::AtomicU32;

use yeet_com::{E_INVALIDARG, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, Guid, HResult, S_OK, com_release};

use super::spatial::{IID_SPATIAL_CLIENT, SpatialClient};
use super::{RATE, get, log_once, not_done, object, put, query, speakers};
use crate::com::CoTaskMemAlloc;

const E_NOTFOUND: HResult = 0x8007_0490_u32 as i32;

pub const CLSID_MMDEVICE_ENUMERATOR: Guid =
    Guid::from_fields(0xBCDE_0395, 0xE52F, 0x467C, [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E]);
const IID_ENUMERATOR: Guid =
    Guid::from_fields(0xA956_64D2, 0x9614, 0x4F35, [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6]);
const IID_COLLECTION: Guid =
    Guid::from_fields(0x0BD7_A1BE, 0x7A1A, 0x44DB, [0x83, 0x97, 0xCC, 0x53, 0x92, 0x38, 0x7B, 0x5E]);
const IID_DEVICE: Guid =
    Guid::from_fields(0xD666_063F, 0x1587, 0x4E43, [0x81, 0xF1, 0xB9, 0x48, 0xE8, 0x07, 0x36, 0x3F]);
const IID_AUDIO_CLIENT: Guid =
    Guid::from_fields(0x1CB9_AD4C, 0xDBFA, 0x4C32, [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2]);
const SUBTYPE_FLOAT: Guid = Guid::from_fields(3, 0, 0x10, [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71]);

const RENDER: u32 = 0;
const CAPTURE: u32 = 1;
const ALL: u32 = 2;
const STATE_ACTIVE: u32 = 1;

pub const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

const DEVICE_ID: &str = "{0.0.0.00000000}.{yeet-default-output}";

/// WAVEFORMATEX.
#[repr(C, packed)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveFormat {
    pub tag: u16,
    pub channels: u16,
    pub rate: u32,
    pub bytes_per_second: u32,
    pub block: u16,
    pub bits: u16,
    pub extra: u16,
}

/// WAVEFORMATEXTENSIBLE.
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct MixFormat {
    format: WaveFormat,
    valid_bits: u16,
    speakers: u32,
    subtype: Guid,
}

const _: () = assert!(size_of::<WaveFormat>() == 18 && size_of::<MixFormat>() == 40);

fn mix_format(speakers: u32) -> MixFormat {
    let channels = speakers.count_ones() as u16;
    let block = channels * 4;
    let format = WaveFormat {
        tag: FORMAT_EXTENSIBLE,
        channels,
        rate: RATE,
        bytes_per_second: RATE * u32::from(block),
        block,
        bits: 32,
        extra: 22,
    };
    MixFormat { format, valid_bits: 32, speakers, subtype: SUBTYPE_FLOAT }
}

/// A block of its own for `values`, which the title frees with `CoTaskMemFree`.
fn task_memory<T: Copy>(values: &[T]) -> *mut T {
    let block = CoTaskMemAlloc(size_of_val(values)).cast::<T>();
    if !block.is_null() {
        // SAFETY: a new block of this size, aligned to 16.
        unsafe { block.copy_from_nonoverlapping(values.as_ptr(), values.len()) };
    }
    block
}

/// # Safety
/// `out` is null or writable.
unsafe fn put_task_memory<T: Copy>(out: *mut *mut T, values: &[T]) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    let block = task_memory(values);
    // SAFETY: the caller's.
    unsafe { put(out, block) };
    if block.is_null() { E_OUTOFMEMORY } else { S_OK }
}

fn refs() -> AtomicU32 {
    AtomicU32::new(1)
}

/// Makes the enumerator, for `CoCreateInstance`.
///
/// # Safety
/// `iid` is null or readable, `out` null or writable.
pub unsafe fn create_enumerator(iid: *const Guid, out: *mut *mut c_void) -> HResult {
    let made = Box::into_raw(Box::new(Enumerator { vtbl: &ENUMERATOR, refs: refs() }));
    // SAFETY: a live object, whose first reference is given up; the rest is the caller's.
    unsafe {
        let hr = query(made, iid, out);
        com_release(made);
        hr
    }
}

#[repr(C)]
pub(super) struct Enumerator {
    vtbl: *const EnumeratorVtbl,
    refs: AtomicU32,
}

object! {
    Enumerator: EnumeratorVtbl = ENUMERATOR [IID_ENUMERATOR] {
        EnumAudioEndpoints(u32, u32, *mut *mut Collection) -> HResult = enum_endpoints;
        GetDefaultAudioEndpoint(u32, u32, *mut *mut Device) -> HResult = default_endpoint;
        GetDevice() -> HResult = get_device;
        RegisterEndpointNotificationCallback(*mut c_void) -> HResult = notification;
        UnregisterEndpointNotificationCallback(*mut c_void) -> HResult = notification;
    }
}
not_done! { Enumerator, "IMMDeviceEnumerator": get_device = "GetDevice" }

unsafe extern "win64" fn enum_endpoints(
    _this: *mut Enumerator,
    flow: u32,
    states: u32,
    out: *mut *mut Collection,
) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    if flow > ALL {
        return E_INVALIDARG;
    }
    let count = u32::from(flow != CAPTURE && states & STATE_ACTIVE != 0);
    let made = Collection { vtbl: &COLLECTION, refs: refs(), count };
    // SAFETY: the caller's out pointer.
    unsafe { put(out, Box::into_raw(Box::new(made))) }
}

unsafe extern "win64" fn default_endpoint(
    _this: *mut Enumerator,
    flow: u32,
    role: u32,
    out: *mut *mut Device,
) -> HResult {
    // SAFETY: the caller's out pointer.
    if unsafe { put(out, null_mut()) } != S_OK {
        return E_POINTER;
    }
    match (flow, role) {
        // SAFETY: as above.
        (RENDER, 0..=2) => unsafe { put(out, Device::create()) },
        (CAPTURE, 0..=2) => E_NOTFOUND,
        _ => E_INVALIDARG,
    }
}

/// There is nothing to tell anyone: the device stays the same one when PipeWire's default changes.
unsafe extern "win64" fn notification(_this: *mut Enumerator, client: *mut c_void) -> HResult {
    if client.is_null() { E_POINTER } else { S_OK }
}

#[repr(C)]
pub(super) struct Collection {
    vtbl: *const CollectionVtbl,
    refs: AtomicU32,
    count: u32,
}

object! {
    Collection: CollectionVtbl = COLLECTION [IID_COLLECTION] {
        GetCount(*mut u32) -> HResult = collection_count;
        Item(u32, *mut *mut Device) -> HResult = collection_item;
    }
}

unsafe extern "win64" fn collection_count(this: *mut Collection, out: *mut u32) -> HResult {
    // SAFETY: a live object, the caller's out pointer.
    unsafe { put(out, (*this).count) }
}

unsafe extern "win64" fn collection_item(this: *mut Collection, index: u32, out: *mut *mut Device) -> HResult {
    // SAFETY: a live object, the caller's out pointer.
    unsafe {
        if put(out, null_mut()) != S_OK {
            return E_POINTER;
        }
        if index >= (*this).count { E_INVALIDARG } else { put(out, Device::create()) }
    }
}

#[repr(C)]
pub(super) struct Device {
    vtbl: *const DeviceVtbl,
    refs: AtomicU32,
}

object! {
    Device: DeviceVtbl = DEVICE [IID_DEVICE] {
        Activate(*const Guid, u32, *const c_void, *mut *mut c_void) -> HResult = device_activate;
        // The title asks it for the kind of each device (headphones or not), if there are several.
        OpenPropertyStore() -> HResult = device_properties;
        GetId(*mut *mut u16) -> HResult = device_id;
        GetState(*mut u32) -> HResult = device_state;
    }
}
not_done! { Device, "IMMDevice": device_properties = "OpenPropertyStore" }

impl Device {
    fn create() -> *mut Self {
        Box::into_raw(Box::new(Self { vtbl: &DEVICE, refs: refs() }))
    }
}

unsafe extern "win64" fn device_activate(
    _this: *mut Device,
    iid: *const Guid,
    _context: u32,
    _params: *const c_void,
    out: *mut *mut c_void,
) -> HResult {
    // SAFETY: the caller's pointers.
    unsafe {
        let (S_OK, Some(iid)) = (put(out, null_mut()), get(iid)) else { return E_POINTER };
        match iid {
            IID_AUDIO_CLIENT => {
                let made = AudioClient { vtbl: &AUDIO_CLIENT, refs: refs() };
                put(out, Box::into_raw(Box::new(made)).cast())
            }
            IID_SPATIAL_CLIENT => put(out, SpatialClient::create().cast()),
            _ => {
                log_once(&format!("IMMDevice::Activate: no interface {}", crate::com::guid_text(&iid)));
                E_NOINTERFACE
            }
        }
    }
}

unsafe extern "win64" fn device_id(_this: *mut Device, out: *mut *mut u16) -> HResult {
    // SAFETY: the caller's out pointer.
    unsafe { put_task_memory(out, &crate::sys::wide_nul(DEVICE_ID)) }
}

unsafe extern "win64" fn device_state(_this: *mut Device, out: *mut u32) -> HResult {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, STATE_ACTIVE) }
}

/// Only asked for its format; the title plays through the spatial client.
#[repr(C)]
pub(super) struct AudioClient {
    vtbl: *const AudioClientVtbl,
    refs: AtomicU32,
}

object! {
    AudioClient: AudioClientVtbl = AUDIO_CLIENT [IID_AUDIO_CLIENT] {
        Initialize() -> HResult = initialize;
        GetBufferSize() -> HResult = buffer_size;
        GetStreamLatency() -> HResult = stream_latency;
        GetCurrentPadding() -> HResult = current_padding;
        IsFormatSupported() -> HResult = format_supported;
        GetMixFormat(*mut *mut WaveFormat) -> HResult = get_mix_format;
        GetDevicePeriod() -> HResult = device_period;
        Start() -> HResult = start;
        Stop() -> HResult = stop;
        Reset() -> HResult = reset;
        SetEventHandle() -> HResult = set_event_handle;
        GetService() -> HResult = get_service;
    }
}
not_done! {
    AudioClient, "IAudioClient":
    initialize = "Initialize", buffer_size = "GetBufferSize", stream_latency = "GetStreamLatency",
    current_padding = "GetCurrentPadding", format_supported = "IsFormatSupported",
    device_period = "GetDevicePeriod", start = "Start", stop = "Stop", reset = "Reset",
    set_event_handle = "SetEventHandle", get_service = "GetService",
}

unsafe extern "win64" fn get_mix_format(_this: *mut AudioClient, out: *mut *mut WaveFormat) -> HResult {
    // SAFETY: the caller's out pointer.
    unsafe { put_task_memory(out.cast(), &[mix_format(speakers::layout())]) }
}

#[cfg(test)]
#[test]
fn the_mix_format_names_the_speakers() {
    for (mask, channels) in [(speakers::STEREO, 2), (speakers::SURROUND_51, 6), (speakers::SURROUND_71, 8)] {
        let MixFormat { format, speakers, .. } = mix_format(mask);
        assert_eq!({ speakers }, mask);
        let WaveFormat { channels: n, block, bytes_per_second, .. } = format;
        assert_eq!((n, block, bytes_per_second), (channels, channels * 4, 192_000 * u32::from(channels)));
    }
}
