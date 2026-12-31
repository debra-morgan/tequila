//! SHAPE contexts and the audio coprocessor (acphal.dll). The title uses 350 XMA contexts and nothing
//! else (1443aec40): its own mixer reads each voice's 16-bit PCM from the context's ring
//! (140078120). Commands it submits: register messages, enable, disable and advance an XMA context.
//! It never pops a message.
//!
//! An XMA context is 16 words naming up to two inputs of 2 KiB packets, a ring of 256-byte output
//! blocks and the read block. 0: input 0 packets (0-11), loop count (12-19, 255 forever), valid
//! inputs (20-21), output size in blocks (22-26), write block (27-31, hardware); 1: input 1 packets
//! (0-11), loop end subframe (12-13), loop start subframes to skip (17-19), subframes to skip at the
//! start (24-26), rate (27-28: 24, 32, 44.1, 48 kHz), stereo (29), output writable (31); 2: read bit
//! (0-25), error status (26-30), error (31); 3: loop start bit; 4: loop end bit (0-25), current input
//! (31); 5, 6: input addresses; 7: output; 8: overlap buffer; 9: read block (0-4).
//!
//! The overlap buffer is how a stream goes on from one context to the next: the title clears it for a
//! stream's first context, and copies it to the context it enables for what follows. It holds a mark
//! of ours naming the enabling whose decoder state it stands for, not the hardware's samples.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/audio.rs (GPL-3.0-or-later): contexts,
//! the mark, decoding, loops, commands. From the port's C: no decoder thread. A context decodes when
//! enabled, when advanced and when the title is about to read its ring (`acp_pc_xma_pump`); an input
//! refilled after the end goes on; messages are never posted. Left out: repeats.rs, the decoded-frame
//! cache.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError, RwLock};

use super::host::{apu_pc_alloc, apu_pc_free, apu_pc_span};
use super::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, S_OK, first, guard, log, xma};
use crate::sys::locked;
use crate::{BOOL, FALSE, HRESULT};

const KINDS: usize = 6;
const XMA_KIND: usize = 4;

/// ShapeContexts, AcpHalAllocateShapeContexts' argument. Kinds: rate converter, EQ, filter and
/// volume, DMA, XMA, PCM.
#[derive(Clone, Copy)]
#[repr(C, packed)]
pub struct ShapeContexts {
    counts: [u32; KINDS],
    arrays: [*mut c_void; KINDS],
    apu: [u32; KINDS],
}
const _: () = assert!(
    size_of::<ShapeContexts>() == 96
        && offset_of!(ShapeContexts, arrays) == 0x18
        && offset_of!(ShapeContexts, apu) == 0x48
);

/// Sizes from the C_ASSERTs in GXDK `shape{src,eqcomp,filtvol,dma,xma,pcm}context.h`.
const CONTEXT_BYTES: [u32; KINDS] = [32, 160, 32, 16, 64, 32];
const CONTEXT_ALIGN: u32 = 256;
const NON_CACHED: u32 = 2;

const BLOCK_BYTES: usize = 256;
const SAMPLES_PER_BLOCK: usize = BLOCK_BYTES / 2;
const INPUT_INVALID: u32 = 4;

/// The start of an overlap buffer one of our decoders stands behind: this word, the context, and
/// the enabling of it (8 bytes).
const OVERLAP_MARK: u32 = 0x5058_4f56;
const OVERLAP_MARK_BYTES: usize = 16;

/// `N` bytes at a device address, copied out.
fn heap_read<const N: usize>(apu: u32) -> Option<[u8; N]> {
    let at = apu_pc_span(apu, N).cast::<[u8; N]>();
    // SAFETY: the heap's bytes, readable until the title frees them.
    (!at.is_null()).then(|| unsafe { at.read_unaligned() })
}

fn heap_write<const N: usize>(apu: u32, bytes: [u8; N]) -> bool {
    let at = apu_pc_span(apu, N).cast::<[u8; N]>();
    if at.is_null() {
        return false;
    }
    // SAFETY: as above.
    unsafe { at.write_unaligned(bytes) };
    true
}

#[derive(Clone, Copy)]
struct Context(*mut u32);

impl Context {
    fn get(self, word: usize) -> u32 {
        // SAFETY: inside the context array; the title reads and writes it
        // concurrently, like the hardware's.
        unsafe { self.0.add(word).read_volatile() }
    }

    fn set(self, word: usize, value: u32) {
        // SAFETY: as above.
        unsafe { self.0.add(word).write_volatile(value) }
    }

    fn field(self, word: usize, shift: u32, bits: u32) -> u32 {
        (self.get(word) >> shift) & ((1 << bits) - 1)
    }

    fn set_field(self, word: usize, shift: u32, bits: u32, value: u32) {
        let mask = ((1u32 << bits) - 1) << shift;
        self.set(word, (self.get(word) & !mask) | ((value << shift) & mask));
    }

    fn rate(self) -> u32 {
        [24_000, 32_000, 44_100, 48_000][self.field(1, 27, 2) as usize]
    }

    fn channels(self) -> usize {
        1 + self.field(1, 29, 1) as usize
    }
}

/// A stream's decoder state between two frames, and its channels.
type Carried = (usize, xma::Overlap);

struct Voice {
    decoder: Option<Box<xma::Decoder>>,
    /// This enabling, as the context's overlap buffer names it.
    enabling: u64,
    /// What the decoder starts from: the overlap of the context whose stream this one goes on.
    carried: Option<Carried>,
    /// The decoder's overlap when the input ran out, which flushing it cleared.
    last: Option<Carried>,
    pcm: Vec<i16>,
    consumed: usize,
    skip: usize,
    ended: bool,
}

impl Voice {
    fn ready(&self) -> usize {
        self.pcm.len() - self.consumed
    }

    /// Where the stream stands for a context that goes on with it.
    fn overlap(&self) -> Option<Carried> {
        self.last
            .clone()
            .or_else(|| self.decoder.as_ref().map(|d| (d.channels(), d.overlap())))
            .or_else(|| self.carried.clone())
    }
}

/// One context's.
#[derive(Default)]
struct Slot {
    /// `Some` while enabled.
    voice: Option<Voice>,
    /// The enabling last disabled here, and the overlap it left.
    left: Option<(u64, Carried)>,
    frame: Vec<u8>,
}

struct Xma {
    array: usize,
    slots: Vec<Mutex<Slot>>,
    /// The title's ShapeContexts and the arrays put in it; `None` while nothing is allocated.
    contexts: Option<(usize, [usize; KINDS])>,
}

impl Xma {
    const EMPTY: Xma = Xma { array: 0, slots: Vec::new(), contexts: None };
}

/// Written only when the context arrays are allocated or released.
static XMA: RwLock<Xma> = RwLock::new(Xma::EMPTY);

fn with_xma<T>(f: impl FnOnce(&Xma) -> T) -> T {
    f(&XMA.read().unwrap_or_else(PoisonError::into_inner))
}

impl Xma {
    fn context(&self, index: u32) -> Option<(Context, &Mutex<Slot>)> {
        let slot = self.slots.get(index as usize)?;
        Some((Context((self.array + index as usize * 64) as *mut u32), slot))
    }

    /// The decoder state the context's overlap buffer stands for; none when the title cleared
    /// the buffer (a stream's start) or the enabling it names is no longer kept.
    fn carried(&self, context: Context) -> Option<Carried> {
        let mark = heap_read::<OVERLAP_MARK_BYTES>(context.get(8))?;
        let (word, enabling) = mark.split_at(8);
        if word[..4] != OVERLAP_MARK.to_le_bytes() {
            return None;
        }
        let from = u32::from_le_bytes(word[4..].try_into().ok()?) as usize;
        let enabling = u64::from_le_bytes(enabling.try_into().ok()?);
        let slot = locked(self.slots.get(from)?);
        let carried = match &slot.voice {
            Some(voice) if voice.enabling == enabling => voice.overlap(),
            _ => slot.left.as_ref().filter(|(of, _)| *of == enabling).map(|(_, c)| c.clone()),
        };
        carried.filter(|(channels, _)| *channels == context.channels())
    }

    fn enable(&self, index: u32) {
        static ENABLINGS: AtomicU64 = AtomicU64::new(1);
        let Some((context, slot)) = self.context(index) else {
            return;
        };
        let carried = self.carried(context);
        let mut slot = locked(slot);
        context.set_field(2, 26, 6, 0);
        let enabling = ENABLINGS.fetch_add(1, Ordering::Relaxed);
        let mut mark = [0; OVERLAP_MARK_BYTES];
        mark[..4].copy_from_slice(&OVERLAP_MARK.to_le_bytes());
        mark[4..8].copy_from_slice(&index.to_le_bytes());
        mark[8..].copy_from_slice(&enabling.to_le_bytes());
        heap_write(context.get(8), mark);
        slot.voice = Some(Voice {
            decoder: None,
            enabling,
            carried,
            last: None,
            pcm: Vec::new(),
            consumed: 0,
            skip: context.field(1, 24, 3) as usize * xma::SUBFRAME_SAMPLES,
            ended: false,
        });
        // The hardware starts decoding at once.
        slot.pump(context);
    }

    fn disable(&self, index: u32) {
        let Some((_, slot)) = self.context(index) else {
            return;
        };
        let mut slot = locked(slot);
        if let Some(voice) = slot.voice.take() {
            slot.left = voice.overlap().map(|overlap| (voice.enabling, overlap));
        }
    }

    fn advance_read(&self, index: u32, blocks: u32) {
        let Some((context, slot)) = self.context(index) else {
            return;
        };
        let mut slot = locked(slot);
        let size = context.field(0, 22, 5).max(1);
        // The count is the title's: reduced first, so the sum stays small.
        let read = (context.field(9, 0, 5) + blocks % size) % size;
        context.set_field(9, 0, 5, read);
        if blocks > 0 {
            context.set_field(1, 31, 1, 1);
        }
        slot.pump(context);
    }

    fn command(&self, command: u32, word: impl Fn(usize) -> Option<u32>) {
        let each = |f: &dyn Fn(u32)| {
            for i in 0..self.slots.len() as u32 {
                if word(i as usize / 32).is_some_and(|bits| bits & 1 << (i % 32) != 0) {
                    f(i);
                }
            }
        };
        match command {
            ENABLE_XMA => self.enable(word(0).unwrap_or(u32::MAX)),
            DISABLE_XMA => self.disable(word(0).unwrap_or(u32::MAX)),
            ENABLE_XMAS => each(&|i| self.enable(i)),
            DISABLE_XMAS => each(&|i| self.disable(i)),
            _ => {
                if let Some((index, blocks)) = word(0).zip(word(1)) {
                    self.advance_read(index, blocks);
                }
            }
        }
    }
}

impl Slot {
    /// Decodes and publishes while the ring has room. Bounded, whatever the context says: a ring
    /// has at most 31 blocks, and 8 inputs or frames that give nothing end it.
    fn pump(&mut self, context: Context) {
        let Some(voice) = &mut self.voice else { return };
        for _ in 0..32 {
            for _ in 0..8 {
                if context.field(0, 22, 5) == 0
                    || context.field(1, 31, 1) == 0
                    || voice.ready() >= SAMPLES_PER_BLOCK
                    || !decode(context, voice, &mut self.frame)
                {
                    break;
                }
            }
            if !publish(context, voice) {
                break;
            }
        }
    }
}

/// One block into the ring, if there is one and room for it.
fn publish(context: Context, voice: &mut Voice) -> bool {
    let size = context.field(0, 22, 5);
    if size == 0 || context.field(1, 31, 1) == 0 {
        return false;
    }
    let pending = &voice.pcm[voice.consumed..];
    let Some(samples) = pending.first_chunk::<SAMPLES_PER_BLOCK>() else {
        return false;
    };
    // The write block is the title's: taken modulo the ring.
    let write = context.field(0, 27, 5) % size;
    let mut block = [0; BLOCK_BYTES];
    for (pair, sample) in block.as_chunks_mut::<2>().0.iter_mut().zip(samples) {
        *pair = sample.to_le_bytes();
    }
    let address = context.get(7).checked_add(write * BLOCK_BYTES as u32);
    if !address.is_some_and(|address| heap_write(address, block)) {
        return false;
    }
    voice.consumed += SAMPLES_PER_BLOCK;
    if voice.consumed == voice.pcm.len() {
        voice.pcm.clear();
        voice.consumed = 0;
    }
    let write = (write + 1) % size;
    context.set_field(0, 27, 5, write);
    // So is the read block, else one past the end is never met.
    if write == context.field(9, 0, 5) % size {
        context.set_field(1, 31, 1, 0);
    }
    true
}

/// The next frame of the current input into the voice's PCM; false when nothing is left.
fn decode(context: Context, voice: &mut Voice, frame_buf: &mut Vec<u8>) -> bool {
    let valid = context.field(0, 20, 2);
    if voice.ended {
        // The title can refill either input while the context stays enabled.
        if valid == 0 {
            return false;
        }
        voice.ended = false;
        voice.last = None;
        if context.field(2, 26, 5) == INPUT_INVALID {
            context.set_field(2, 26, 6, 0);
        }
    }
    let channels = context.channels();
    let mut current = context.field(4, 31, 1);
    if valid & (1 << current) == 0 {
        if valid & (1 << (1 - current)) == 0 {
            voice.last = voice.overlap();
            if let Some(decoder) = &mut voice.decoder {
                decoder.flush(&mut voice.pcm);
            }
            voice.ended = true;
            context.set_field(2, 26, 5, INPUT_INVALID);
            context.set_field(2, 31, 1, 1);
            return voice.ready() != 0;
        }
        current = 1 - current;
        context.set_field(4, 31, 1, current);
        context.set_field(2, 0, 26, 0);
    }
    let (address, packets) = match current {
        0 => (context.get(5), context.field(0, 0, 12)),
        _ => (context.get(6), context.field(1, 0, 12)),
    };
    let len = packets as usize * xma::PACKET_BYTES;
    let data = apu_pc_span(address & !0x7ff, len).cast::<u8>();
    if data.is_null() || len == 0 {
        context.set_field(0, 20 + current, 1, 0);
        return true;
    }
    // SAFETY: the title's input, all of it in the heap; it leaves it alone while the input is valid.
    let data = unsafe { std::slice::from_raw_parts(data, len) };
    let mut at = context.field(2, 0, 26) as usize;
    if at < 32 {
        at = 32 + xma::packet(data, 0).map_or(0, |p| p.first_frame_bit as usize);
    }
    let Some(frame) = xma::read_frame_into(data, at, frame_buf) else {
        context.set_field(0, 20 + current, 1, 0);
        return true;
    };
    // A stereo bit changed under way starts a new decoder: one decoder has one shape.
    if voice.decoder.as_ref().is_none_or(|d| d.channels() != channels) {
        let mut new = Box::new(xma::Decoder::new(channels, context.rate()));
        if let Some((_, overlap)) = voice.carried.take().filter(|(of, _)| *of == channels) {
            new.continue_from(&overlap);
        }
        voice.decoder = Some(new);
    }
    let Some(decoder) = &mut voice.decoder else { return false };
    let pcm = &mut voice.pcm;
    let start = pcm.len();
    // A frame that does not decode is silence of its length, so the voice keeps its time.
    let result = decoder.decode(frame_buf, frame.bits, pcm);
    note(&result, &pcm[start..], channels, context.rate(), at, frame.bits);
    let mut next = frame.next.unwrap_or(0);
    let loops = context.field(0, 12, 8);
    let loop_end = context.field(4, 0, 26) as usize;
    let ends_loop = loop_end != 0
        && (frame.start == loop_end
            || (frame.start < loop_end && frame.next.is_none_or(|n| loop_end < n)));
    let looping = loops > 0 && ends_loop;
    if looping {
        let keep = (context.field(1, 12, 2) as usize + 1) * xma::SUBFRAME_SAMPLES * channels;
        pcm.truncate(start + keep);
        next = context.field(3, 0, 26) as usize;
        if loops != 255 {
            context.set_field(0, 12, 8, loops - 1);
        }
    }
    // What is still to skip is this frame's (the stream's first, or a
    // loop's first when it is its last too).
    let skip = (voice.skip * channels).min(pcm.len() - start);
    voice.skip -= skip / channels;
    pcm.drain(start..start + skip);
    if looping {
        // The loop's own skip is of its first frame, decoded next: not of
        // this one, its last.
        voice.skip = context.field(1, 17, 3) as usize * xma::SUBFRAME_SAMPLES;
    }
    if next == 0 {
        context.set_field(0, 20 + current, 1, 0);
    }
    context.set_field(2, 0, 26, next as u32);
    true
}

/// The first frame decoded, the first with sound and the first refused go to the log.
fn note(
    result: &Result<(), xma::Error>,
    pcm: &[i16],
    channels: usize,
    rate: u32,
    at: usize,
    bits: usize,
) {
    static DECODED: AtomicBool = AtomicBool::new(false);
    static HEARD: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicBool = AtomicBool::new(false);
    if let Err(e) = result {
        if first(&REFUSED) {
            log(&format!("first XMA frame refused: {e}, bit {at}, {bits} bits, {channels} channels"));
        }
        return;
    }
    if first(&DECODED) {
        log(&format!("first XMA frame decoded: {channels} channels, {rate} Hz, {bits} bits"));
    }
    if !HEARD.load(Ordering::Relaxed)
        && let Some(peak) = pcm.iter().map(|s| s.unsigned_abs()).max().filter(|&peak| peak > 64)
        && first(&HEARD)
    {
        log(&format!("first XMA frame with sound: peak {peak} of 32768"));
    }
}

/// Decodes what the context can publish now; 140078120 calls it before it reads the ring.
#[unsafe(no_mangle)]
pub extern "C" fn acp_pc_xma_pump(index: u32) {
    guard((), || {
        with_xma(|xma| {
            if let Some((context, slot)) = xma.context(index) {
                locked(slot).pump(context);
            }
        });
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn acp_pc_allocate_shape_contexts(contexts: *mut ShapeContexts) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    guard(E_FAIL, || {
        let mut xma = XMA.write().unwrap_or_else(PoisonError::into_inner);
        if xma.contexts.is_some() {
            return E_FAIL;
        }
        // SAFETY: the title's request, packed.
        let mut request = unsafe { contexts.read() };
        let counts = request.counts;
        let mut arrays = [std::ptr::null_mut(); KINDS];
        let mut apu = [0; KINDS];
        for kind in (0..KINDS).filter(|&kind| counts[kind] != 0) {
            let hr = match counts[kind].checked_mul(CONTEXT_BYTES[kind]) {
                // SAFETY: both are ours.
                Some(size) => unsafe {
                    let (out, apu) = (&mut arrays[kind], &mut apu[kind]);
                    apu_pc_alloc(out, apu, size, CONTEXT_ALIGN, NON_CACHED)
                },
                None => E_OUTOFMEMORY,
            };
            if hr < 0 {
                arrays.iter().filter(|p| !p.is_null()).for_each(|&p| apu_pc_free(p));
                return hr;
            }
        }
        request.arrays = arrays;
        request.apu = apu;
        // SAFETY: as above.
        unsafe { contexts.write(request) };
        log(&format!("{} XMA contexts, decoded in Rust", counts[XMA_KIND]));
        *xma = Xma {
            array: arrays[XMA_KIND] as usize,
            slots: (0..counts[XMA_KIND]).map(|_| Mutex::default()).collect(),
            contexts: Some((contexts as usize, arrays.map(|p| p as usize))),
        };
        S_OK
    })
}

#[unsafe(no_mangle)]
pub extern "win64" fn acp_pc_release_shape_contexts() -> HRESULT {
    guard(E_FAIL, || {
        let mut xma = XMA.write().unwrap_or_else(PoisonError::into_inner);
        let Some((contexts, arrays)) = xma.contexts else {
            return E_FAIL;
        };
        *xma = Xma::EMPTY;
        drop(xma);
        for array in arrays.into_iter().filter(|&array| array != 0) {
            apu_pc_free(array as *mut c_void);
        }
        let contexts = contexts as *mut ShapeContexts;
        // SAFETY: the title's, a global of its (DAT_149ae98d0); packed.
        unsafe {
            (*contexts).arrays = [std::ptr::null_mut(); KINDS];
            (*contexts).apu = [0; KINDS];
        }
        S_OK
    })
}

// ---- the coprocessor object

const LOAD_FLOWGRAPH: u32 = 1;
const REGISTER_MESSAGES: u32 = 2;
const UNREGISTER_MESSAGES: u32 = 3;
const ENABLE_XMA: u32 = 5;
const ENABLE_XMAS: u32 = 6;
const DISABLE_XMA: u32 = 7;
const DISABLE_XMAS: u32 = 8;
const ADVANCE_XMA_READ: u32 = 18;

#[repr(C)]
struct AcpVtbl {
    connect: unsafe extern "win64" fn(*mut Acp, u32, u32) -> HRESULT,
    disconnect: unsafe extern "win64" fn(*mut Acp) -> HRESULT,
    submit: unsafe extern "win64" fn(*mut Acp, u32, u64, u32, *const c_void, u64) -> HRESULT,
    pop_message: extern "win64" fn(*mut Acp, *mut c_void) -> BOOL,
    message_count: extern "win64" fn(*mut Acp) -> u32,
    release: unsafe extern "win64" fn(*mut Acp),
}

static ACP_VTBL: AcpVtbl = AcpVtbl {
    connect: acp_pc_connect,
    disconnect: acp_pc_disconnect,
    submit: acp_pc_submit,
    pop_message: acp_pc_pop_message,
    message_count: acp_pc_message_count,
    release: acp_pc_release,
};

/// AcpPc. The table is first, so a call through it works as on the console.
#[repr(C)]
pub struct Acp {
    vtbl: *const AcpVtbl,
    connected: AtomicBool,
    message_mask: AtomicU32,
}
const _: () = assert!(offset_of!(Acp, vtbl) == 0 && size_of::<AcpVtbl>() == 6 * 8);

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn acp_pc_create(out: *mut *mut Acp) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    guard(E_OUTOFMEMORY, || {
        let acp = Box::new(Acp {
            vtbl: &ACP_VTBL,
            connected: AtomicBool::new(false),
            message_mask: AtomicU32::new(0),
        });
        // SAFETY: checked non-null.
        unsafe { out.write(Box::into_raw(acp)) };
        S_OK
    })
}

/// Commands run when submitted, so the queue sizes do not matter.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn acp_pc_connect(acp: *mut Acp, _commands: u32, _messages: u32) -> HRESULT {
    if acp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: from create.
    unsafe { &*acp }.connected.store(true, Ordering::Relaxed);
    S_OK
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn acp_pc_disconnect(acp: *mut Acp) -> HRESULT {
    if acp.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: from create.
    unsafe { &*acp }.connected.store(false, Ordering::Relaxed);
    S_OK
}

/// `id` and `frame` only tag completion messages, which the title never reads.
#[unsafe(no_mangle)]
pub unsafe extern "win64" fn acp_pc_submit(
    acp: *mut Acp,
    command: u32,
    _id: u64,
    _frame: u32,
    data: *const c_void,
    notification: u64,
) -> HRESULT {
    if acp.is_null() {
        return E_FAIL;
    }
    guard(E_FAIL, || {
        // SAFETY: from create.
        let acp = unsafe { &*acp };
        if !acp.connected.load(Ordering::Relaxed) {
            return E_FAIL;
        }
        // SAFETY: the title's command data, as many words as the command has.
        let word = |i: usize| {
            (!data.is_null()).then(|| unsafe { data.cast::<u32>().add(i).read_unaligned() })
        };
        match command {
            REGISTER_MESSAGES => {
                acp.message_mask.fetch_or(word(0).unwrap_or(0), Ordering::Relaxed);
            }
            UNREGISTER_MESSAGES => {
                acp.message_mask.fetch_and(!word(0).unwrap_or(0), Ordering::Relaxed);
            }
            ENABLE_XMA | ENABLE_XMAS | DISABLE_XMA | DISABLE_XMAS | ADVANCE_XMA_READ => {
                with_xma(|xma| xma.command(command, word));
            }
            // The title loads none; one would need the SHAPE mixer (notes/audio.md).
            LOAD_FLOWGRAPH => {}
            _ => return E_INVALIDARG,
        }
        if notification != 0 {
            // The console writes 1 at the device address once the command completed.
            heap_write(notification as u32, 1u32.to_le_bytes());
        }
        S_OK
    })
}

/// None is ever posted.
#[unsafe(no_mangle)]
pub extern "win64" fn acp_pc_pop_message(_acp: *mut Acp, _message: *mut c_void) -> BOOL {
    FALSE
}

#[unsafe(no_mangle)]
pub extern "win64" fn acp_pc_message_count(_acp: *mut Acp) -> u32 {
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "win64" fn acp_pc_release(acp: *mut Acp) {
    if !acp.is_null() {
        // SAFETY: from create, released once.
        drop(unsafe { Box::from_raw(acp) });
    }
}

#[cfg(test)]
mod tests;
