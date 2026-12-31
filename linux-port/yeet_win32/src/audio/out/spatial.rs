//! `ISpatialAudioClient`: a stream of static objects, one for each speaker the title names, mixed into
//! the speakers there are. No dynamic objects: the title asks for none.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

use yeet_com::{E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_POINTER, Guid, HResult, S_OK};

use super::device::{FORMAT_FLOAT, WaveFormat};
use super::sink::{PERIOD, Sink};
use super::speakers::{self, *};
use super::{RATE, get, log, log_once, object, put};
use crate::com::PROPVARIANT;
use crate::sys::locked;

pub(super) const IID_SPATIAL_CLIENT: Guid =
    Guid::from_fields(0xBBF8_E066, 0xAAAA, 0x49BE, [0x9A, 0x4D, 0xFD, 0x2A, 0x85, 0x8E, 0xA2, 0x7F]);
const IID_FORMATS: Guid =
    Guid::from_fields(0xDCDA_A858, 0x895A, 0x4A22, [0xA5, 0xEB, 0x67, 0xBD, 0xA5, 0x06, 0x09, 0x6D]);
const IID_STREAM: Guid =
    Guid::from_fields(0xBAB5_F473, 0xB423, 0x477B, [0x85, 0xF5, 0xB5, 0xA3, 0x32, 0xA0, 0x41, 0x53]);
const IID_OBJECT: Guid =
    Guid::from_fields(0xDDE2_8967, 0x521B, 0x46E5, [0x8F, 0x00, 0xBD, 0x6F, 0x2B, 0xC8, 0xAB, 0x1D]);

const AUDCLNT_E_NOT_STOPPED: HResult = 0x8889_0005_u32 as i32;
const AUDCLNT_E_BUFFER_TOO_LARGE: HResult = 0x8889_0006_u32 as i32;
const AUDCLNT_E_UNSUPPORTED_FORMAT: HResult = 0x8889_0008_u32 as i32;
const E_OUT_OF_ORDER: HResult = 0x8889_0101_u32 as i32;
const E_RESOURCES_INVALIDATED: HResult = 0x8889_0102_u32 as i32;
const E_NO_MORE_OBJECTS: HResult = 0x8889_0103_u32 as i32;
const E_PROPERTY_NOT_SUPPORTED: HResult = 0x8889_0104_u32 as i32;
const E_STREAM_NOT_AVAILABLE: HResult = 0x8889_0107_u32 as i32;
const E_STREAM_NOT_STOPPED: HResult = 0x8889_010A_u32 as i32;
const E_STATIC_OBJECT_NOT_AVAILABLE: HResult = 0x8889_010B_u32 as i32;
const E_OBJECT_ALREADY_ACTIVE: HResult = 0x8889_010C_u32 as i32;

/// AudioObjectType: a bit for each kind.
const DYNAMIC: u32 = 0x1;
pub(super) const FRONT_LEFT: u32 = 0x2;
pub(super) const FRONT_RIGHT: u32 = 0x4;
pub(super) const FRONT_CENTER: u32 = 0x8;
pub(super) const LOW_FREQUENCY: u32 = 0x10;
pub(super) const SIDE_LEFT: u32 = 0x20;
pub(super) const SIDE_RIGHT: u32 = 0x40;
pub(super) const BACK_LEFT: u32 = 0x80;
pub(super) const BACK_RIGHT: u32 = 0x100;
const TOP_FRONT_LEFT: u32 = 0x200;
const TOP_FRONT_RIGHT: u32 = 0x400;
pub(super) const TOP_BACK_LEFT: u32 = 0x800;
const TOP_BACK_RIGHT: u32 = 0x1000;
const BOTTOM_FRONT_LEFT: u32 = 0x2000;
const BOTTOM_FRONT_RIGHT: u32 = 0x4000;
const BOTTOM_BACK_LEFT: u32 = 0x8000;
const BOTTOM_BACK_RIGHT: u32 = 0x1_0000;
pub(super) const BACK_CENTER: u32 = 0x2_0000;

const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// A kind of static object: its speaker (0: Windows has none), and where that stands.
struct Static(u32, u32, [f32; 3]);

const STATIC: [Static; 17] = [
    Static(FRONT_LEFT, SPEAKER_FRONT_LEFT, [-0.5, 0.0, -0.866_025_4]),
    Static(FRONT_RIGHT, SPEAKER_FRONT_RIGHT, [0.5, 0.0, -0.866_025_4]),
    Static(FRONT_CENTER, SPEAKER_FRONT_CENTER, [0.0, 0.0, -1.0]),
    Static(LOW_FREQUENCY, SPEAKER_LOW_FREQUENCY, [0.0, 0.0, -1.0]),
    Static(SIDE_LEFT, SPEAKER_SIDE_LEFT, [-1.0, 0.0, 0.0]),
    Static(SIDE_RIGHT, SPEAKER_SIDE_RIGHT, [1.0, 0.0, 0.0]),
    Static(BACK_LEFT, SPEAKER_BACK_LEFT, [-HALF, 0.0, HALF]),
    Static(BACK_RIGHT, SPEAKER_BACK_RIGHT, [HALF, 0.0, HALF]),
    Static(TOP_FRONT_LEFT, SPEAKER_TOP_FRONT_LEFT, [-0.5, HALF, -0.5]),
    Static(TOP_FRONT_RIGHT, SPEAKER_TOP_FRONT_RIGHT, [0.5, HALF, -0.5]),
    Static(TOP_BACK_LEFT, SPEAKER_TOP_BACK_LEFT, [-0.5, HALF, 0.5]),
    Static(TOP_BACK_RIGHT, SPEAKER_TOP_BACK_RIGHT, [0.5, HALF, 0.5]),
    Static(BOTTOM_FRONT_LEFT, 0, [-0.5, -HALF, -0.5]),
    Static(BOTTOM_FRONT_RIGHT, 0, [0.5, -HALF, -0.5]),
    Static(BOTTOM_BACK_LEFT, 0, [-0.5, -HALF, 0.5]),
    Static(BOTTOM_BACK_RIGHT, 0, [0.5, -HALF, 0.5]),
    Static(BACK_CENTER, SPEAKER_BACK_CENTER, [0.0, 0.0, 1.0]),
];

fn static_object(kind: u32) -> Option<&'static Static> {
    STATIC.iter().find(|s| s.0 == kind)
}

/// How loud an object of this kind is on each of the `speakers` there are.
pub(super) fn gains(kind: u32, speakers: u32) -> Vec<f32> {
    let layout: Vec<u32> = speakers::each(speakers).collect();
    let mut gains = vec![0.0; layout.len()];
    let Some(&Static(_, speaker, [side, ..])) = static_object(kind) else { return gains };
    let at = |speaker: u32| layout.iter().position(|&s| s == speaker);
    // A pair of surround speakers that is not there plays on the one that is.
    let other = match speaker {
        SPEAKER_SIDE_LEFT => SPEAKER_BACK_LEFT,
        SPEAKER_SIDE_RIGHT => SPEAKER_BACK_RIGHT,
        SPEAKER_BACK_LEFT => SPEAKER_SIDE_LEFT,
        SPEAKER_BACK_RIGHT => SPEAKER_SIDE_RIGHT,
        _ => 0,
    };
    if let Some(channel) = at(speaker).or_else(|| at(other)) {
        gains[channel] = 1.0;
        return gains;
    }
    // A height speaker at the back plays on the surround speaker under it.
    let below = match kind {
        TOP_BACK_LEFT | BOTTOM_BACK_LEFT => [SPEAKER_BACK_LEFT, SPEAKER_SIDE_LEFT],
        TOP_BACK_RIGHT | BOTTOM_BACK_RIGHT => [SPEAKER_BACK_RIGHT, SPEAKER_SIDE_RIGHT],
        _ => [0, 0],
    };
    if let Some(channel) = below.into_iter().find_map(at) {
        gains[channel] = HALF;
        return gains;
    }
    // The rest goes to the front. Every layout has the front pair.
    if side == 0.0
        && let Some(center) = at(SPEAKER_FRONT_CENTER)
    {
        gains[center] = 1.0;
        return gains;
    }
    for (speaker, heard) in [(SPEAKER_FRONT_LEFT, side <= 0.0), (SPEAKER_FRONT_RIGHT, side >= 0.0)] {
        if heard && let Some(channel) = at(speaker) {
            gains[channel] = HALF;
        }
    }
    gains
}

/// The one format objects come in, which the title is handed a pointer to.
static OBJECT_FORMAT: WaveFormat =
    WaveFormat { tag: FORMAT_FLOAT, channels: 1, rate: RATE, bytes_per_second: RATE * 4, block: 4, bits: 32, extra: 0 };

/// # Safety
/// `format` is null or readable.
unsafe fn supported(format: *const WaveFormat) -> bool {
    // SAFETY: the caller's.
    let format = unsafe { get(format) };
    format == Some(OBJECT_FORMAT)
}

#[repr(C)]
pub(super) struct SpatialClient {
    vtbl: *const SpatialClientVtbl,
    refs: AtomicU32,
}

object! {
    SpatialClient: SpatialClientVtbl = SPATIAL_CLIENT [IID_SPATIAL_CLIENT] {
        GetStaticObjectPosition(u32, *mut f32, *mut f32, *mut f32) -> HResult = object_position;
        GetNativeStaticObjectTypeMask(*mut u32) -> HResult = native_objects;
        GetMaxDynamicObjectCount(*mut u32) -> HResult = max_dynamic;
        GetSupportedAudioObjectFormatEnumerator(*mut *mut Formats) -> HResult = object_formats;
        GetMaxFrameCount(*const WaveFormat, *mut u32) -> HResult = max_frames;
        IsAudioObjectFormatSupported(*const WaveFormat) -> HResult = format_supported;
        IsSpatialAudioStreamAvailable(*const Guid, *const c_void) -> HResult = stream_available;
        ActivateSpatialAudioStream(*const PROPVARIANT, *const Guid, *mut *mut c_void) -> HResult = activate_stream;
    }
}

impl SpatialClient {
    pub(super) fn create() -> *mut Self {
        Box::into_raw(Box::new(Self { vtbl: &SPATIAL_CLIENT, refs: AtomicU32::new(1) }))
    }
}

unsafe extern "win64" fn object_position(
    _this: *mut SpatialClient,
    kind: u32,
    x: *mut f32,
    y: *mut f32,
    z: *mut f32,
) -> HResult {
    if x.is_null() || y.is_null() || z.is_null() {
        return E_POINTER;
    }
    let Some(&Static(_, _, at)) = static_object(kind) else { return E_INVALIDARG };
    // SAFETY: the caller's out pointers.
    unsafe {
        put(x, at[0]);
        put(y, at[1]);
        put(z, at[2])
    }
}

unsafe extern "win64" fn native_objects(_this: *mut SpatialClient, out: *mut u32) -> HResult {
    let speakers = speakers::layout();
    let mask = STATIC.iter().filter(|s| s.1 & speakers != 0).fold(0, |mask, s| mask | s.0);
    // SAFETY: the caller's out pointer.
    unsafe { put(out, mask) }
}

unsafe extern "win64" fn max_dynamic(_this: *mut SpatialClient, out: *mut u32) -> HResult {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, 0) }
}

unsafe extern "win64" fn object_formats(_this: *mut SpatialClient, out: *mut *mut Formats) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    let made = Formats { vtbl: &FORMATS, refs: AtomicU32::new(1) };
    // SAFETY: the caller's out pointer.
    unsafe { put(out, Box::into_raw(Box::new(made))) }
}

unsafe extern "win64" fn max_frames(_this: *mut SpatialClient, format: *const WaveFormat, out: *mut u32) -> HResult {
    // SAFETY: the caller's pointers.
    unsafe {
        match supported(format) {
            _ if format.is_null() => E_POINTER,
            true => put(out, PERIOD as u32),
            false => AUDCLNT_E_UNSUPPORTED_FORMAT,
        }
    }
}

unsafe extern "win64" fn format_supported(_this: *mut SpatialClient, format: *const WaveFormat) -> HResult {
    // SAFETY: the caller's pointer.
    match unsafe { supported(format) } {
        _ if format.is_null() => E_POINTER,
        true => S_OK,
        false => E_INVALIDARG,
    }
}

unsafe extern "win64" fn stream_available(
    _this: *mut SpatialClient,
    iid: *const Guid,
    _info: *const c_void,
) -> HResult {
    // SAFETY: the caller's pointer.
    match unsafe { get(iid) } {
        None => E_POINTER,
        Some(IID_STREAM) => S_OK,
        Some(_) => E_STREAM_NOT_AVAILABLE,
    }
}

/// SpatialAudioObjectRenderStreamActivationParams.
#[repr(C)]
#[derive(Clone, Copy)]
struct StreamParams {
    format: *const WaveFormat,
    objects: u32,
    min_dynamic: u32,
    max_dynamic: u32,
    category: u32,
    event: *mut c_void,
    notify: *mut c_void,
}

const _: () = assert!(size_of::<StreamParams>() == 0x28);
const VT_BLOB: u16 = 65;

unsafe extern "win64" fn activate_stream(
    _this: *mut SpatialClient,
    params: *const PROPVARIANT,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    // SAFETY: the caller's pointers; a blob says its size.
    unsafe {
        let (S_OK, Some(iid), Some(blob)) = (put(out, null_mut()), get(iid), get(params)) else { return E_POINTER };
        if iid != IID_STREAM {
            log_once("ISpatialAudioClient::ActivateSpatialAudioStream: another kind of stream; refused");
            return E_NOINTERFACE;
        }
        if blob.vt != VT_BLOB || (blob.value[0] as u32 as usize) < size_of::<StreamParams>() {
            return E_INVALIDARG;
        }
        let Some(params) = get(blob.value[1] as *const StreamParams) else { return E_INVALIDARG };
        if params.objects & DYNAMIC != 0 || params.event.is_null() || params.event as isize == -1 {
            return E_INVALIDARG;
        }
        if !supported(params.format) {
            return AUDCLNT_E_UNSUPPORTED_FORMAT;
        }
        let speakers = speakers::layout();
        let Some(sink) = Sink::open(speakers, params.event) else { return E_FAIL };
        let channels = speakers.count_ones();
        log(&format!("output: a stream of the objects {:#x} on {channels} speakers", params.objects));
        let made = Stream {
            vtbl: &STREAM,
            refs: AtomicU32::new(1),
            objects: params.objects,
            speakers,
            sink,
            mixer: Arc::new(Mutex::new(Mixer::new(channels as usize))),
        };
        put(out, Box::into_raw(Box::new(made)).cast())
    }
}

#[repr(C)]
struct Formats {
    vtbl: *const FormatsVtbl,
    refs: AtomicU32,
}

object! {
    Formats: FormatsVtbl = FORMATS [IID_FORMATS] {
        GetCount(*mut u32) -> HResult = formats_count;
        GetFormat(u32, *mut *const WaveFormat) -> HResult = formats_get;
    }
}

unsafe extern "win64" fn formats_count(_this: *mut Formats, out: *mut u32) -> HResult {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, 1) }
}

unsafe extern "win64" fn formats_get(_this: *mut Formats, index: u32, out: *mut *const WaveFormat) -> HResult {
    if index > 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's out pointer.
    unsafe { put(out, &raw const OBJECT_FORMAT) }
}

/// What an object plays. There is one of each kind.
pub(super) struct Voice {
    kind: u32,
    pub(super) samples: Vec<f32>,
    gains: Vec<f32>,
    pub(super) volume: f32,
    pub(super) end: Option<usize>,
    pub(super) active: bool,
}

impl Voice {
    pub(super) fn new(kind: u32, speakers: u32) -> Self {
        let samples = vec![0.0; PERIOD];
        Self { kind, samples, gains: gains(kind, speakers), volume: 1.0, end: None, active: true }
    }
}

/// The objects of a stream. They hold this and not the stream: the title frees its list of objects
/// without releasing them (145bb64a0), and the stream has to end all the same.
pub(super) struct Mixer {
    updating: bool,
    closed: bool,
    pub(super) voices: Vec<Voice>,
    pub(super) mix: Vec<f32>,
}

impl Mixer {
    pub(super) fn new(channels: usize) -> Self {
        Self { updating: false, closed: false, voices: Vec::new(), mix: vec![0.0; PERIOD * channels] }
    }

    fn voice(&mut self, kind: u32) -> Option<&mut Voice> {
        self.voices.iter_mut().find(|v| v.kind == kind).filter(|_| !self.closed)
    }

    pub(super) fn mix(&mut self) {
        self.mix.fill(0.0);
        for voice in self.voices.iter_mut().filter(|v| v.active) {
            let frames = voice.end.unwrap_or(PERIOD).min(PERIOD);
            let samples = &voice.samples[..frames];
            for (frame, &sample) in self.mix.chunks_exact_mut(voice.gains.len()).zip(samples) {
                for (out, &gain) in frame.iter_mut().zip(&voice.gains) {
                    *out += sample * gain * voice.volume;
                }
            }
            voice.active = voice.end.is_none();
        }
    }
}

#[repr(C)]
struct Stream {
    vtbl: *const StreamVtbl,
    refs: AtomicU32,
    objects: u32,
    speakers: u32,
    sink: Sink,
    mixer: Arc<Mutex<Mixer>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        locked(&self.mixer).closed = true;
    }
}

object! {
    Stream: StreamVtbl = STREAM [IID_STREAM] {
        GetAvailableDynamicObjectCount(*mut u32) -> HResult = stream_dynamic;
        GetService(*const Guid, *mut *mut c_void) -> HResult = stream_service;
        Start() -> HResult = stream_start;
        Stop() -> HResult = stream_stop;
        Reset() -> HResult = stream_reset;
        BeginUpdatingAudioObjects(*mut u32, *mut u32) -> HResult = stream_begin;
        EndUpdatingAudioObjects() -> HResult = stream_end;
        ActivateSpatialAudioObject(u32, *mut *mut Object) -> HResult = stream_object;
    }
}

unsafe extern "win64" fn stream_dynamic(_this: *mut Stream, out: *mut u32) -> HResult {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, 0) }
}

/// The clock and the volume, which the title does not ask for.
unsafe extern "win64" fn stream_service(_this: *mut Stream, _iid: *const Guid, out: *mut *mut c_void) -> HResult {
    log_once("ISpatialAudioObjectRenderStream::GetService: no services; refused");
    // SAFETY: the caller's out pointer.
    match unsafe { put(out, null_mut()) } {
        S_OK => E_NOINTERFACE,
        failed => failed,
    }
}

unsafe extern "win64" fn stream_start(this: *mut Stream) -> HResult {
    // SAFETY: a live object.
    if unsafe { &(*this).sink }.start() { S_OK } else { AUDCLNT_E_NOT_STOPPED }
}

unsafe extern "win64" fn stream_stop(this: *mut Stream) -> HResult {
    // SAFETY: a live object.
    unsafe { &(*this).sink }.stop();
    S_OK
}

unsafe extern "win64" fn stream_reset(this: *mut Stream) -> HResult {
    // SAFETY: a live object.
    if unsafe { &(*this).sink }.reset() { S_OK } else { E_STREAM_NOT_STOPPED }
}

unsafe extern "win64" fn stream_begin(this: *mut Stream, dynamic: *mut u32, frames: *mut u32) -> HResult {
    if dynamic.is_null() || frames.is_null() {
        return E_POINTER;
    }
    // SAFETY: a live object.
    let stream = unsafe { &*this };
    let mut mixer = locked(&stream.mixer);
    if mixer.updating {
        return E_OUT_OF_ORDER;
    }
    if !stream.sink.has_room() {
        return AUDCLNT_E_BUFFER_TOO_LARGE;
    }
    stream.sink.hurry_this_thread();
    mixer.updating = true;
    for voice in &mut mixer.voices {
        voice.samples.fill(0.0);
    }
    // SAFETY: the caller's out pointers.
    unsafe {
        put(dynamic, 0);
        put(frames, PERIOD as u32)
    }
}

unsafe extern "win64" fn stream_end(this: *mut Stream) -> HResult {
    // SAFETY: a live object.
    let stream = unsafe { &*this };
    let mut mixer = locked(&stream.mixer);
    if !std::mem::take(&mut mixer.updating) {
        return E_OUT_OF_ORDER;
    }
    mixer.mix();
    stream.sink.write(&mixer.mix);
    S_OK
}

unsafe extern "win64" fn stream_object(this: *mut Stream, kind: u32, out: *mut *mut Object) -> HResult {
    // SAFETY: the caller's out pointer.
    if unsafe { put(out, null_mut()) } != S_OK {
        return E_POINTER;
    }
    // SAFETY: a live object.
    let stream = unsafe { &*this };
    if kind == DYNAMIC {
        return E_NO_MORE_OBJECTS;
    }
    if static_object(kind).is_none() {
        return E_INVALIDARG;
    }
    if kind & stream.objects == 0 {
        return E_STATIC_OBJECT_NOT_AVAILABLE;
    }
    let mut mixer = locked(&stream.mixer);
    if mixer.voice(kind).is_some() {
        return E_OBJECT_ALREADY_ACTIVE;
    }
    mixer.voices.push(Voice::new(kind, stream.speakers));
    let made = Object { vtbl: &OBJECT, refs: AtomicU32::new(1), kind, mixer: Arc::clone(&stream.mixer) };
    // SAFETY: as above.
    unsafe { put(out, Box::into_raw(Box::new(made))) }
}

#[repr(C)]
struct Object {
    vtbl: *const ObjectVtbl,
    refs: AtomicU32,
    kind: u32,
    mixer: Arc<Mutex<Mixer>>,
}

impl Drop for Object {
    fn drop(&mut self) {
        locked(&self.mixer).voices.retain(|v| v.kind != self.kind);
    }
}

object! {
    Object: ObjectVtbl = OBJECT [IID_OBJECT] {
        GetBuffer(*mut *mut f32, *mut u32) -> HResult = object_buffer;
        SetEndOfStream(u32) -> HResult = object_end;
        IsActive(*mut i32) -> HResult = object_active;
        GetAudioObjectType(*mut u32) -> HResult = object_kind;
        SetPosition(f32, f32, f32) -> HResult = object_set_position;
        SetVolume(f32) -> HResult = object_volume;
    }
}

unsafe extern "win64" fn object_buffer(this: *mut Object, buffer: *mut *mut f32, bytes: *mut u32) -> HResult {
    if buffer.is_null() || bytes.is_null() {
        return E_POINTER;
    }
    // SAFETY: a live object.
    let object = unsafe { &*this };
    let mut mixer = locked(&object.mixer);
    if !mixer.updating {
        return E_OUT_OF_ORDER;
    }
    let Some(voice) = mixer.voice(object.kind).filter(|v| v.active) else { return E_RESOURCES_INVALIDATED };
    // SAFETY: the caller's out pointers. The samples stay where they are until the object goes.
    unsafe {
        put(buffer, voice.samples.as_mut_ptr());
        put(bytes, size_of_val(&voice.samples[..]) as u32)
    }
}

/// `change` on an object that still plays.
///
/// # Safety
/// `this` is a live object.
unsafe fn with_voice(this: *mut Object, change: impl FnOnce(&mut Voice)) -> HResult {
    // SAFETY: the caller's.
    let object = unsafe { &*this };
    match locked(&object.mixer).voice(object.kind).filter(|v| v.active) {
        Some(voice) => {
            change(voice);
            S_OK
        }
        None => E_RESOURCES_INVALIDATED,
    }
}

unsafe extern "win64" fn object_end(this: *mut Object, frames: u32) -> HResult {
    // SAFETY: a live object.
    unsafe { with_voice(this, |voice| voice.end = Some(frames as usize)) }
}

unsafe extern "win64" fn object_active(this: *mut Object, out: *mut i32) -> HResult {
    // SAFETY: a live object, the caller's out pointer.
    unsafe {
        let active = with_voice(this, |_| ()) == S_OK;
        put(out, active.into())
    }
}

unsafe extern "win64" fn object_kind(this: *mut Object, out: *mut u32) -> HResult {
    // SAFETY: a live object, the caller's out pointer.
    unsafe { put(out, (*this).kind) }
}

/// A static object stands where its speaker does.
unsafe extern "win64" fn object_set_position(_this: *mut Object, _x: f32, _y: f32, _z: f32) -> HResult {
    E_PROPERTY_NOT_SUPPORTED
}

unsafe extern "win64" fn object_volume(this: *mut Object, volume: f32) -> HResult {
    if !(0.0..=1.0).contains(&volume) {
        return E_INVALIDARG;
    }
    // SAFETY: a live object.
    unsafe { with_voice(this, |voice| voice.volume = volume) }
}
