//! XMA streams for the tests: frames packed as an encoder packs them.

use super::xma::{PACKET_BYTES, tests::put_bits};

/// One frame: its bits, from the length field on, and their count.
pub type Frame = (Vec<u8>, usize);

pub fn bit(data: &[u8], at: usize) -> u32 {
    u32::from(data[at / 8] >> (7 - at % 8) & 1)
}

/// Frames one after the other into 2 KiB packets, and the bit each begins at.
pub fn pack(frames: &[Frame]) -> (Vec<u8>, Vec<usize>) {
    const BITS: usize = PACKET_BYTES * 8;
    let payload: Vec<u32> =
        frames.iter().flat_map(|(data, bits)| (0..*bits).map(|at| bit(data, at))).collect();
    let place = |at: usize| at / (BITS - 32) * BITS + 32 + at % (BITS - 32);
    let packets = payload.len().div_ceil(BITS - 32).max(1);
    let mut data = vec![0; packets * PACKET_BYTES];
    // Ones after the last frame, as padding is.
    for at in 0..packets * (BITS - 32) {
        put_bits(&mut data, place(at), 1, payload.get(at).copied().unwrap_or(1));
    }
    let mut starts = Vec::new();
    let mut at = 0;
    for (_, bits) in frames {
        starts.push(place(at));
        at += bits;
    }
    for packet in 0..packets {
        let begin = starts.iter().filter(|&&s| s / BITS == packet);
        let first = begin.clone().min().map_or(0x7fff, |s| s % BITS - 32);
        let header = (begin.count() as u32) << 26 | (first as u32) << 11;
        put_bits(&mut data, packet * BITS, 32, header);
    }
    (data, starts)
}

/// xorshift64*: the same bits in every run.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32
    }
}

/// `count` stereo frames that decode, no two alike: `stereo_frame` with other coefficient bits.
pub fn frames(count: usize, seed: u64) -> Vec<Frame> {
    let (mut decoder, plain, bits) = super::xma::tests::stereo_frame();
    let mut random = Random(seed);
    let mut made = Vec::new();
    let mut tries = 0;
    while made.len() < count {
        tries += 1;
        assert!(tries < count * 1000, "no frame decodes");
        let mut data = plain.clone();
        for _ in 0..6 {
            let at = 160 + random.next() as usize % (bits - 200);
            data[at / 8] ^= 1 << (7 - at % 8);
        }
        decoder.reset();
        if decoder.decode(&data, bits, &mut Vec::new()).is_ok() {
            made.push((data, bits));
        }
    }
    made
}
