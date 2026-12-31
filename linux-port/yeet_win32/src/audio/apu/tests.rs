//! The first test is PengVIn's (`decodes_opus_as_the_title_drives_it`).

use kodecs_opus::{Application, Encoder};

use super::*;

fn id(kind: u32, stream: u32) -> CommandId {
    CommandId { kind, stream, sequence: 7, options: 0, context: 0x1234 }
}

fn connect(options: u32) -> (*mut Connection, ConnectOutput) {
    let input = ConnectInput {
        process: DECODE_OPUS,
        streams: 256,
        commands_per_stream: 2,
        memory: 0x10_4000,
        frames_per_output: 0,
        options,
    };
    let null = std::ptr::null_mut();
    let mut output = ConnectOutput { memory: null, result_event: null };
    let mut handle = std::ptr::null_mut();
    // SAFETY: as the title calls it.
    assert_eq!(unsafe { xapu_pc_connect(&input, &mut output, &mut handle) }, S_OK);
    (handle, output)
}

fn activation(stream: u32, channels: u32) -> Activate {
    Activate {
        id: id(ACTIVATE, stream),
        channels,
        init_length: 0,
        init: std::ptr::null(),
        start_pitch: 1.0,
        processing_length: 0,
        processing: std::ptr::null_mut(),
    }
}

/// A packet at the start of the memory, its output 0x14000 further.
fn decoding(stream: u32, base: *mut u8, input_length: usize) -> Process {
    Process {
        id: id(PROCESS, stream),
        pitch_ramp: 0.0,
        target_pitch: 1.0,
        first_frame: 0,
        frame_count: 960,
        input_length: input_length as u32,
        input: base,
        output_length: 0x1e00,
        output: base.wrapping_add(0x14000),
    }
}

fn enqueue<T>(handle: *mut Connection, command: &T, total: *mut u32) -> HRESULT {
    // SAFETY: a live connection and a whole command.
    unsafe { xapu_pc_enqueue(handle, std::ptr::from_ref(command).cast(), total) }
}

fn dequeue(handle: *mut Connection) -> Result<ApuResult, HRESULT> {
    let mut result = std::mem::MaybeUninit::uninit();
    // SAFETY: a live connection; the result is written when it says so.
    unsafe {
        match xapu_pc_dequeue(handle, result.as_mut_ptr()) {
            S_OK => Ok(result.assume_init()),
            hr => Err(hr),
        }
    }
}

fn run<T>(handle: *mut Connection, command: &T) -> ApuResult {
    assert_eq!(enqueue(handle, command, std::ptr::null_mut()), S_OK);
    dequeue(handle).unwrap()
}

/// 440 Hz left, 880 Hz right.
fn packet() -> Vec<u8> {
    let step = std::f32::consts::TAU * 440.0 / 48_000.0;
    let tone = |i: usize| ((i / 2 * (1 + i % 2)) as f32 * step).sin() * 0.5;
    let pcm: Vec<f32> = (0..960 * 2).map(tone).collect();
    let mut encoder = Encoder::new(48_000, 2, Application::Audio).unwrap();
    let mut packet = [0u8; 1500];
    let n = encoder.encode_float(&pcm, &mut packet).unwrap();
    packet[..n].to_vec()
}

fn place(base: *mut u8, packet: &[u8]) {
    // SAFETY: inside the connection memory.
    unsafe { std::ptr::copy_nonoverlapping(packet.as_ptr(), base, packet.len()) };
}

fn output(command: &Process, samples: usize) -> Vec<f32> {
    // SAFETY: the output's room, inside the connection memory.
    unsafe { std::slice::from_raw_parts(command.output.cast::<f32>(), samples) }.to_vec()
}

#[test]
fn decodes_opus_as_the_title_drives_it() {
    let (handle, connected) = connect(1 | RESULT_EVENT);
    let base = connected.memory.cast::<u8>();
    assert_eq!(enqueue(handle, &activation(3, 2), std::ptr::null_mut()), S_OK);
    let packet = packet();
    place(base, &packet);
    let mut process = decoding(3, base, packet.len());
    process.id.options = SIGNAL;
    // SAFETY: the stand-in's event is a flag, live until disconnect.
    let signalled = || unsafe { &*connected.result_event.cast::<AtomicBool>() };
    assert!(!signalled().load(std::sync::atomic::Ordering::Acquire));
    let mut total = 0;
    assert_eq!(enqueue(handle, &process, &mut total), S_OK);
    assert_eq!(total, 2);
    assert_eq!(enqueue(handle, &process, &mut total), QUEUE_FULL);
    assert!(signalled().load(std::sync::atomic::Ordering::Acquire));
    let mut dequeued = 9;
    // SAFETY: a live connection.
    assert_eq!(unsafe { xapu_pc_result_count(handle, &mut dequeued) }, 2);
    assert_eq!(dequeued, 0);

    let first = dequeue(handle).unwrap();
    let (kind, error, context) = (first.id.kind, first.error, first.id.context);
    assert_eq!((kind, error, context), (ACTIVATE, S_OK, 0x1234));
    let decoded = dequeue(handle).unwrap();
    let (kind, error) = (decoded.id.kind, decoded.error);
    let (frames, length) = (decoded.frames, decoded.output_length);
    assert_eq!((kind, error, frames, length), (PROCESS, S_OK, 960, 960 * 8));
    let energy: f32 = output(&process, 1920).iter().map(|s| s * s).sum::<f32>() / 1920.0;
    assert!(energy > 0.01, "decoded a tone, energy {energy}");
    assert_eq!(dequeue(handle).err(), Some(PENDING_RESULTS));
    // SAFETY: a live connection, then its end.
    unsafe {
        assert_eq!(xapu_pc_result_count(handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);
        assert_eq!(xapu_pc_disconnect(handle), S_OK);
    }
}

#[test]
fn a_part_of_a_packet_and_apart_channels() {
    let packet = packet();
    let (handle, connected) = connect(1);
    let base = connected.memory.cast::<u8>();
    place(base, &packet);
    run(handle, &activation(0, 2));
    let whole = decoding(0, base, packet.len());
    run(handle, &whole);
    let pcm = output(&whole, 1920);
    run(handle, &CommandId { kind: RESET, ..id(RESET, 0) });
    let part = Process { first_frame: 100, frame_count: 50, ..whole };
    let result = run(handle, &part);
    let (frames, length) = (result.frames, result.output_length);
    assert_eq!((frames, length), (50, 400));
    assert_eq!(output(&part, 100), pcm[200..300]);

    let (apart, connected) = connect(1 | DEINTERLEAVED_OUTPUT);
    let base = connected.memory.cast::<u8>();
    place(base, &packet);
    run(apart, &activation(0, 2));
    let command = decoding(0, base, packet.len());
    run(apart, &command);
    let planes = output(&command, 1920);
    assert!((0..960).all(|i| planes[i] == pcm[2 * i] && planes[960 + i] == pcm[2 * i + 1]));
    // SAFETY: made above.
    unsafe {
        assert_eq!(xapu_pc_disconnect(handle), S_OK);
        assert_eq!(xapu_pc_disconnect(apart), S_OK);
    }
}

#[test]
fn bad_commands_come_back_as_errors() {
    let (handle, connected) = connect(1);
    let base = connected.memory.cast::<u8>();
    let error = |result: ApuResult| result.error;
    let good = decoding(5, base, 8);
    assert_eq!(error(run(handle, &good)), INVALID_STREAM);
    assert_eq!(error(run(handle, &activation(5, 3))), E_INVALIDARG);
    assert_eq!(error(run(handle, &activation(5, 1))), S_OK);
    assert_eq!(error(run(handle, &activation(5, 1))), ALREADY_ACTIVE);
    // Code 3 with no frame count is no packet.
    place(base, &[0xff]);
    assert_eq!(error(run(handle, &Process { input_length: 1, ..good })), BAD_PACKET);
    for outside in [
        Process { input_length: 0, ..good },
        Process { input_length: u32::MAX, ..good },
        Process { input: std::ptr::null(), ..good },
        Process { output: base.wrapping_add(0x10_4000 - 4), ..good },
        Process { output: std::ptr::null_mut(), ..good },
    ] {
        assert_eq!(error(run(handle, &outside)), E_INVALIDARG);
    }
    let null = std::ptr::null_mut();
    assert_eq!(enqueue(handle, &id(NOTIFY, 256), null), INVALID_STREAM);
    assert_eq!(enqueue(handle, &id(9, 0), null), INVALID_COMMAND);
    assert_eq!(error(run(handle, &id(DEACTIVATE, 5))), S_OK);
    assert_eq!(error(run(handle, &good)), INVALID_STREAM);
    // SAFETY: made above; null is what is tested.
    unsafe {
        assert_eq!(xapu_pc_disconnect(handle), S_OK);
        assert_eq!(xapu_pc_disconnect(std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(xapu_pc_result_count(std::ptr::null_mut(), null), 0);
    }
}
