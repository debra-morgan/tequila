use super::super::tests::{Frame, Random, bit, frames, pack};
use super::super::host::live_blocks;
use super::*;

/// The contexts are the process's.
static ONE: Mutex<()> = Mutex::new(());

const RING_BLOCKS: u32 = 23;

/// The title's setup (1443aec40) for `count` contexts.
struct Title {
    acp: *mut Acp,
    shapes: Box<ShapeContexts>,
}

fn block(bytes: &[u8]) -> (*mut u8, u32) {
    let (mut at, mut apu) = (std::ptr::null_mut(), 0);
    // SAFETY: the stand-in's block is as long as asked.
    unsafe {
        assert_eq!(apu_pc_alloc(&mut at, &mut apu, bytes.len() as u32, 2048, 1), S_OK);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.cast(), bytes.len());
    }
    (at.cast(), apu)
}

impl Title {
    fn new(count: u32) -> Title {
        let counts = [0, 0, 0, 0, count, 0];
        let arrays = [std::ptr::null_mut(); KINDS];
        let mut shapes = Box::new(ShapeContexts { counts, arrays, apu: [0; KINDS] });
        let mut acp = std::ptr::null_mut();
        // SAFETY: as the title calls them.
        unsafe {
            assert_eq!(acp_pc_allocate_shape_contexts(&mut *shapes), S_OK);
            assert_eq!(acp_pc_allocate_shape_contexts(&mut *shapes), E_FAIL);
            assert_eq!(acp_pc_create(&mut acp), S_OK);
            let table = &*(*acp).vtbl;
            assert_eq!((table.submit)(acp, 2, 0, 0, [0xc0u32].as_ptr().cast(), 0), E_FAIL);
            assert_eq!((table.connect)(acp, 0x1000, 0x1000), S_OK);
        }
        let title = Title { acp, shapes };
        assert_eq!(title.submit(REGISTER_MESSAGES, &[0xc0]), S_OK);
        title
    }

    fn submit(&self, command: u32, data: &[u32]) -> HRESULT {
        // SAFETY: a live object, and as many words as the command has.
        unsafe { acp_pc_submit(self.acp, command, 0, u32::MAX, data.as_ptr().cast(), 0) }
    }

    fn context(&self, index: u32) -> Context {
        let array = self.shapes.arrays[XMA_KIND];
        Context(array.cast::<u32>().wrapping_add(index as usize * 16))
    }

    /// A stereo 48 kHz context over one input, with an empty ring and `overlap` for its buffer.
    fn build(&self, index: u32, data: &[u8], overlap: u32) -> Context {
        let context = self.context(index);
        (0..16).for_each(|word| context.set(word, 0));
        context.set(0, (data.len() / 2048) as u32 | 1 << 20 | RING_BLOCKS << 22);
        context.set(1, 3 << 27 | 1 << 29 | 1 << 31);
        context.set(5, block(data).1);
        context.set(7, block(&[0; RING_BLOCKS as usize * BLOCK_BYTES]).1);
        context.set(8, overlap);
        context
    }

    /// The blocks between the read and the write block, given back as 140078120 does.
    fn read(&self, index: u32) -> Vec<i16> {
        acp_pc_xma_pump(index);
        let context = self.context(index);
        let (read, write) = (context.field(9, 0, 5), context.field(0, 27, 5));
        let full = context.field(1, 31, 1) == 0;
        let blocks = match (write + RING_BLOCKS - read) % RING_BLOCKS {
            0 if full => RING_BLOCKS,
            blocks => blocks,
        };
        let mut pcm = Vec::new();
        for at in (0..blocks).map(|i| (read + i) % RING_BLOCKS) {
            let data = heap_read::<BLOCK_BYTES>(context.get(7) + at * BLOCK_BYTES as u32).unwrap();
            pcm.extend(data.as_chunks::<2>().0.iter().map(|&s| i16::from_le_bytes(s)));
        }
        assert_eq!(self.submit(ADVANCE_XMA_READ, &[index, blocks]), S_OK);
        pcm
    }

    fn read_all(&self, index: u32) -> Vec<i16> {
        let mut pcm = Vec::new();
        loop {
            let more = self.read(index);
            if more.is_empty() {
                return pcm;
            }
            pcm.extend(more);
        }
    }
}

impl Drop for Title {
    fn drop(&mut self) {
        // SAFETY: a live object, released once.
        unsafe {
            assert_eq!(acp_pc_disconnect(self.acp), S_OK);
            acp_pc_release(self.acp);
        }
        assert_eq!(acp_pc_release_shape_contexts(), S_OK);
        assert_eq!(acp_pc_release_shape_contexts(), E_FAIL);
        let arrays = self.shapes.arrays;
        assert!(arrays.iter().all(|array| array.is_null()));
    }
}

fn plain(frames: &[Frame], flush: bool) -> Vec<i16> {
    let (mut decoder, mut pcm) = (xma::Decoder::new(2, 48_000), Vec::new());
    for (data, bits) in frames {
        decoder.decode(data, *bits, &mut pcm).unwrap();
    }
    if flush {
        decoder.flush(&mut pcm);
    }
    pcm
}

#[test]
fn a_stream_comes_out_of_the_ring_whole() {
    let _one = locked(&ONE);
    let title = Title::new(350);
    let frames = frames(80, 1);
    let (data, starts) = pack(&frames);
    assert!(data.len() > 2 * xma::PACKET_BYTES);
    // The packer and the reader agree on where frames begin.
    let mut at = starts[0];
    for (i, &start) in starts.iter().enumerate() {
        let frame = xma::read_frame(&data, at).unwrap();
        assert_eq!((frame.start, frame.bits), (start, frames[i].1));
        assert!((0..frame.bits).all(|b| bit(&frame.data, b) == bit(&frames[i].0, b)));
        at = frame.next.unwrap_or(0);
    }
    let context = title.build(349, &data, 0);
    assert_eq!(title.submit(ENABLE_XMA, &[349]), S_OK);
    // Decoded at once, and no more than the ring holds.
    assert_eq!((context.field(1, 31, 1), context.field(0, 27, 5)), (0, 0));
    assert_eq!(title.read_all(349), plain(&frames, true));
    assert_eq!((context.field(2, 26, 5), context.field(2, 31, 1)), (INPUT_INVALID, 1));
    assert_eq!(context.field(0, 20, 2), 0);
    // Refilled in the other input, it goes on from a cold state.
    context.set(6, context.get(5));
    context.set_field(1, 0, 12, context.field(0, 0, 12));
    context.set_field(0, 20, 2, 2);
    assert_eq!(title.read_all(349), plain(&frames, true));
    assert_eq!(context.field(4, 31, 1), 1);
}

#[test]
fn both_inputs_are_one_stream_and_the_start_is_skipped() {
    let _one = locked(&ONE);
    let title = Title::new(2);
    let frames = frames(6, 2);
    let context = title.build(0, &pack(&frames[..3]).0, 0);
    let second = pack(&frames[3..]).0;
    context.set(6, block(&second).1);
    context.set_field(1, 0, 12, (second.len() / 2048) as u32);
    context.set_field(0, 20, 2, 3);
    context.set_field(1, 24, 3, 5);
    title.submit(ENABLE_XMAS, &[1]);
    assert_eq!(title.read_all(0), plain(&frames, true)[5 * 128 * 2..]);
}

#[test]
fn a_loop_ends_and_starts_at_its_subframes() {
    let _one = locked(&ONE);
    let title = Title::new(1);
    let frames = frames(6, 3);
    let (data, starts) = pack(&frames);
    let context = title.build(0, &data, 0);
    context.set_field(0, 12, 8, 2);
    context.set_field(1, 12, 2, 1); // its last frame gives two subframes
    context.set_field(1, 17, 3, 3); // its first gives one
    context.set(3, starts[1] as u32);
    context.set_field(4, 0, 26, starts[3] as u32);
    title.submit(ENABLE_XMA, &[0]);
    let mut decoder = xma::Decoder::new(2, 48_000);
    let mut frame = |i: usize, from: usize, to: usize| {
        let mut pcm = Vec::new();
        decoder.decode(&frames[i].0, frames[i].1, &mut pcm).unwrap();
        pcm[from * 256..to * 256].to_vec()
    };
    let mut want = frame(0, 0, 4);
    for (first, last) in [(0, 2), (3, 2), (3, 4)] {
        want.extend(frame(1, first, 4));
        want.extend(frame(2, 0, 4));
        want.extend(frame(3, 0, last));
    }
    want.extend(frame(4, 0, 4));
    want.extend(frame(5, 0, 4));
    decoder.flush(&mut want);
    assert_eq!(title.read_all(0), want);
    assert_eq!(context.field(0, 12, 8), 0);
}

/// 140078120: the buffer copied to the voice's other context, this one disabled, that one enabled.
#[test]
fn the_overlap_buffer_carries_a_stream_to_the_next_context() {
    let _one = locked(&ONE);
    let title = Title::new(2);
    let frames = frames(8, 4);
    let whole = plain(&frames, true);
    let buffers = [block(&[0; 0x200]), block(&[0; 0x200])];
    let mut pcm = Vec::new();
    for (part, frames) in frames.chunks(2).enumerate() {
        let index = part as u32 % 2;
        title.build(index, &pack(frames).0, buffers[index as usize].1);
        title.submit(ENABLE_XMA, &[index]);
        // What the title takes: the context's own samples, not the tail after them, which the
        // next context has again.
        let part = title.read_all(index);
        assert_eq!(part.len(), (2 * 512 + 256) * 2);
        pcm.truncate(pcm.len().saturating_sub(256 * 2));
        pcm.extend(part);
        let (from, to) = (buffers[index as usize].0, buffers[1 - index as usize].0);
        // SAFETY: both are 0x200 bytes.
        unsafe { std::ptr::copy_nonoverlapping(from, to, 0x200) };
        title.submit(DISABLE_XMA, &[index]);
    }
    assert_eq!(pcm, whole);
    // A cleared buffer starts a stream.
    // SAFETY: as above.
    unsafe { buffers[0].0.write_bytes(0, 0x200) };
    title.build(0, &pack(&frames[..2]).0, buffers[0].1);
    title.submit(ENABLE_XMA, &[0]);
    assert_eq!(title.read_all(0), plain(&frames[..2], true));
}

#[test]
fn a_frame_that_does_not_decode_is_silence_of_its_length() {
    let _one = locked(&ONE);
    let title = Title::new(1);
    let mut frames = frames(3, 5);
    frames[1].0[2..].fill(0xff);
    let mut decoder = xma::Decoder::new(2, 48_000);
    assert!(decoder.decode(&frames[1].0, frames[1].1, &mut Vec::new()).is_err());
    title.build(0, &pack(&frames).0, 0);
    title.submit(ENABLE_XMA, &[0]);
    let pcm = title.read_all(0);
    assert_eq!(pcm.len(), (3 * 512 + 256) * 2);
    assert_eq!(pcm[..1024], plain(&frames[..1], false));
}

#[test]
fn bad_commands_and_contexts_do_no_harm() {
    let _one = locked(&ONE);
    let before = live_blocks();
    {
        let title = Title::new(4);
        for command in [ENABLE_XMA, DISABLE_XMA, ADVANCE_XMA_READ] {
            assert_eq!(title.submit(command, &[4, 1]), S_OK);
            assert_eq!(title.submit(command, &[u32::MAX, u32::MAX]), S_OK);
            // SAFETY: no data is what is tested.
            let hr = unsafe { acp_pc_submit(title.acp, command, 0, 0, std::ptr::null(), 0) };
            assert_eq!(hr, S_OK);
        }
        assert_eq!(title.submit(LOAD_FLOWGRAPH, &[]), S_OK);
        assert_eq!(title.submit(99, &[0]), E_INVALIDARG);
        assert_eq!(acp_pc_message_count(title.acp), 0);
        assert_eq!(acp_pc_pop_message(title.acp, std::ptr::null_mut()), FALSE);
        acp_pc_xma_pump(u32::MAX);
        let (done, apu) = block(&[0; 16]);
        // SAFETY: a live object, the command's word, a block of 16 bytes.
        unsafe {
            let word = [0xc0u32];
            let data = word.as_ptr().cast();
            assert_eq!(acp_pc_submit(title.acp, 3, 0, 0, data, u64::from(apu)), S_OK);
            assert_eq!(acp_pc_submit(title.acp, 3, 0, 0, data, 5), S_OK);
            assert_eq!(done.cast::<u32>().read(), 1);
        }
        apu_pc_free(done.cast());
        // Any words at all, over real input and over none.
        let mut random = Random(9);
        let bytes: Vec<u8> = (0..4096).map(|_| random.next() as u8).collect();
        let (input, input_apu) = block(&bytes);
        let (ring, ring_apu) = block(&[0; 31 * BLOCK_BYTES]);
        for round in 0..3000u32 {
            let context = title.context(round % 4);
            (0..16).for_each(|word| context.set(word, random.next()));
            if round % 2 == 0 {
                context.set(5, input_apu);
                context.set(6, input_apu);
                context.set(7, ring_apu);
                context.set(0, context.get(0) & !0xfff | 2);
                context.set(2, context.get(2) & 0x7fff);
            }
            context.set(8, 0);
            title.submit(ENABLE_XMA, &[round % 4]);
            title.submit(ADVANCE_XMA_READ, &[round % 4, random.next()]);
            acp_pc_xma_pump(round % 4);
        }
        apu_pc_free(input.cast());
        apu_pc_free(ring.cast());
    }
    assert_eq!(live_blocks(), before);
    // SAFETY: no object is what is tested.
    unsafe {
        let null = std::ptr::null_mut();
        assert_eq!(acp_pc_allocate_shape_contexts(std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(acp_pc_create(std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(acp_pc_connect(null, 0, 0), E_INVALIDARG);
        assert_eq!(acp_pc_disconnect(null), E_INVALIDARG);
        assert_eq!(acp_pc_submit(null, 5, 0, 0, std::ptr::null(), 0), E_FAIL);
        acp_pc_release(null);
    }
}
