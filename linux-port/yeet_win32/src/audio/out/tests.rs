use std::time::{Duration, Instant};

use super::pipewire::format_pod;
use super::sink::{BUFFER, PASS, PERIOD, Pacer, RESERVE, Ring};
use super::spatial::*;
use super::speakers::*;

const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[test]
fn each_object_plays_on_its_speaker_or_the_nearest_there_is() {
    // Channels: front left and right, center, low, back left and right, side left and right.
    for (channel, kind) in
        [FRONT_LEFT, FRONT_RIGHT, FRONT_CENTER, LOW_FREQUENCY, BACK_LEFT, BACK_RIGHT, SIDE_LEFT, SIDE_RIGHT]
            .into_iter()
            .enumerate()
    {
        let mut only = [0.0; 8];
        only[channel] = 1.0;
        assert_eq!(gains(kind, SURROUND_71), only, "{kind:#x}");
    }
    assert_eq!(gains(SIDE_LEFT, SURROUND_51), [0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    assert_eq!(gains(TOP_BACK_LEFT, SURROUND_51), [0.0, 0.0, 0.0, 0.0, HALF, 0.0]);
    assert_eq!(gains(BACK_CENTER, SURROUND_51), [0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
    assert_eq!(gains(FRONT_CENTER, STEREO), [HALF, HALF]);
    assert_eq!(gains(LOW_FREQUENCY, STEREO), [HALF, HALF]);
    assert_eq!(gains(SIDE_LEFT, STEREO), [HALF, 0.0]);
    assert_eq!(gains(BACK_RIGHT, STEREO), [0.0, HALF]);
}

#[test]
fn an_outputs_channels_give_a_layout() {
    // PulseAudio's maps for stereo, 5.1, 5.1 (side), 7.1, mono and unnamed channels.
    let [sides, seven] = [vec![1, 2, 3, 7, 10, 11], vec![1, 2, 5, 6, 3, 7, 10, 11]];
    assert_eq!(layout_for(mask_of(&[1, 2])), STEREO);
    assert_eq!(layout_for(mask_of(&[1, 2, 5, 6, 3, 7])), SURROUND_51);
    assert_eq!(layout_for(mask_of(&sides)).count_ones(), 6);
    assert_eq!(layout_for(mask_of(&seven)), SURROUND_71);
    assert_eq!(layout_for(mask_of(&[0])), STEREO);
    assert_eq!(layout_for(mask_of(&[12, 13, 14, 15])), STEREO);
    // SPA: FL FR FC LFE RL RR SL SR.
    assert_eq!(spa_positions(SURROUND_71), [3, 4, 5, 6, 12, 13, 7, 8]);
}

#[test]
fn the_format_is_a_whole_pod() {
    for speakers in [STEREO, SURROUND_51, SURROUND_71] {
        let pod = format_pod(speakers);
        let channels = speakers.count_ones();
        assert_eq!((pod[0] as usize, pod.len() % 2), (4 * pod.len() - 8, 0));
        // Six words a property from word 4; its value is the fifth.
        let value = |property: usize| (pod[4 + 6 * property], pod[4 + 6 * property + 4]);
        assert_eq!([value(2), value(3), value(4)], [(0x10001, 0x206), (0x10003, 48_000), (0x10004, channels)]);
        assert_eq!(pod[34..40], [0x10005, 0, 8 + 4 * channels, 13, 4, 3]);
        assert_eq!(pod[40..][..channels as usize], spa_positions(speakers));
    }
}

#[test]
fn voices_are_mixed_with_their_volume_until_they_end() {
    let mut mixer = Mixer::new(2);
    for (kind, level) in [(FRONT_LEFT, 0.5), (FRONT_CENTER, 0.25)] {
        let mut voice = Voice::new(kind, STEREO);
        voice.samples.fill(level);
        mixer.voices.push(voice);
    }
    mixer.voices[0].volume = 0.5;
    mixer.voices[0].end = Some(100);
    let center = 0.25 * HALF;
    mixer.mix();
    assert_eq!(mixer.mix[..2], [0.25 + center, center]);
    assert_eq!(mixer.mix[200..202], [center, center]);
    assert_eq!((mixer.voices[0].active, mixer.voices[1].active), (false, true));
    mixer.mix();
    assert_eq!(mixer.mix[..2], [center, center]);
}

/// Passes of the numbers from 1 on, in both channels.
struct Counter(f32);

impl Counter {
    fn pass(&mut self) -> Vec<f32> {
        let from = self.0;
        self.0 += PERIOD as f32;
        (0..PERIOD * 2).map(|i| from + (i / 2) as f32).collect()
    }
}

#[test]
fn the_queue_starts_when_the_reserve_is_there_and_keeps_the_order() {
    let mut ring = Ring::new(2);
    let mut title = Counter(1.0);
    let mut out = vec![0.0; 1024];
    assert_eq!(ring.room(), BUFFER);
    while ring.frames < RESERVE {
        ring.cycle(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        ring.write(&title.pass());
    }
    assert!(ring.room() > BUFFER - PERIOD);
    // Past the end of the memory several times.
    let mut expected = 1.0;
    for _ in 0..200 {
        ring.cycle(&mut out);
        for frame in out.chunks(2) {
            assert_eq!(frame, [expected, expected]);
            expected += 1.0;
        }
        ring.write(&title.pass());
        ring.write(&title.pass());
    }
    assert_eq!(ring.gaps, 0);
    ring.skip(usize::MAX);
    ring.cycle(&mut out);
    assert_eq!(ring.gaps, 1);
}

#[test]
fn a_silent_hole_between_two_passes_is_dropped() {
    let mut ring = Ring::new(1);
    while ring.frames < RESERVE + PERIOD {
        assert_eq!(ring.copies(false), 1);
        ring.write(&[0.5; PERIOD]);
    }
    ring.cycle(&mut [0.0; PERIOD]);
    assert_eq!([true, false].map(|silent| ring.copies(silent)), [0, 1]);
    // Silence that lasts is caught up on.
    assert_eq!([true, true, true].map(|silent| ring.copies(silent)), [0, 2, 1]);
}

/// Plays ten seconds in cycles of `cycle` frames, on a clock of its own, with a title that hands over
/// each pass `delay` after it is asked. Gives the gaps, the passes, and the longest time without a
/// question.
fn play(cycle: usize, delay: Duration) -> (u64, u64, Duration) {
    let start = Instant::now();
    let cycle_time = Duration::from_nanos(cycle as u64 * 1_000_000_000 / 48_000);
    let mut ring = Ring::new(2);
    let mut pacer = Pacer::new(start);
    let mut out = vec![0.0; cycle * 2];
    let (mut now, mut next_cycle, mut pass_at) = (start, start, None::<Instant>);
    let (mut asked, mut longest) = (start, Duration::ZERO);
    let mut first_gaps = 0;
    while now < start + Duration::from_secs(10) {
        if now >= next_cycle {
            ring.cycle(&mut out);
            next_cycle += cycle_time;
        }
        if pass_at.is_some_and(|at| now >= at) {
            pass_at = None;
            assert!(ring.room() >= PERIOD, "asked without room");
            assert_eq!(ring.copies(false), 1);
            ring.write(&[0.5; PERIOD * 2]);
        }
        if pacer.ask(&ring, now) {
            longest = longest.max(now - asked);
            asked = now;
            pass_at.get_or_insert(now + delay);
        }
        if now < start + Duration::from_secs(1) {
            first_gaps = ring.gaps;
        }
        now = [Some(next_cycle), pass_at, Some(pacer.next).filter(|&at| at > now)].into_iter().flatten().min().unwrap();
    }
    (ring.gaps - first_gaps, ring.written / PERIOD as u64, longest)
}

#[test]
fn the_title_is_asked_in_time_for_every_cycle() {
    for cycle in [128, 256, 480, 512, 1024, 2048, 4096] {
        for delay in [Duration::from_micros(300), Duration::from_millis(4)] {
            let (gaps, passes, longest) = play(cycle, delay);
            println!("cycle {cycle}, delay {delay:?}: {gaps} gaps, {passes} passes, longest {longest:?}");
            assert_eq!(gaps, 0, "cycle {cycle}, delay {delay:?}");
            let ahead = (RESERVE + BUFFER + cycle) as u64 / PERIOD as u64 + 2;
            assert!((1874..=1876 + ahead).contains(&passes), "cycle {cycle}: {passes} passes");
            assert!(longest < Duration::from_millis(100), "cycle {cycle}: {longest:?} without a question");
        }
    }
    assert_eq!(PASS.as_micros(), 5333);
}

#[test]
fn unit_tests_make_no_sound() {
    assert!(super::silent());
    assert_eq!(layout(), STEREO);
}
