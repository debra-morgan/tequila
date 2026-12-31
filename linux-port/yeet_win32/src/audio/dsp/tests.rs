use super::*;

const BLOCK: usize = 0x400;

fn connect(max_streams: u32) -> *mut Dsp {
    let mut base = [0u8; 16];
    let mut dsp = std::ptr::null_mut();
    // SAFETY: the block is not used.
    let hr = unsafe {
        xdsp_pc_connect(base.as_mut_ptr().cast(), 0x1e0_0000, 30, max_streams, 1, &mut dsp)
    };
    assert_eq!(hr, S_OK);
    dsp
}

fn desc(ir: &[f32]) -> StreamDesc {
    StreamDesc {
        kind: CONVOLUTION,
        options: 0,
        frames: BLOCK as u32,
        channels: 1,
        ir_floats: ir.len() as u32,
        ir: ir.as_ptr(),
    }
}

fn activate(dsp: *mut Dsp, desc: &StreamDesc) -> (HRESULT, *const Status, *mut Stream) {
    let (mut status, mut stream) = (std::ptr::null(), std::ptr::null_mut());
    // SAFETY: a live connection.
    let hr = unsafe { xdsp_pc_activate(dsp, desc, &mut status, &mut stream) };
    (hr, status, stream)
}

fn submit(stream: *mut Stream, input: &[f32], output: &mut [f32], gains: [f32; 2]) -> u32 {
    let command =
        Command { gains, input: input.as_ptr(), output: output.as_mut_ptr(), reserved: 0 };
    let mut ticket = 0;
    // SAFETY: a live stream and one block each way.
    assert_eq!(unsafe { xdsp_pc_submit(stream, &command, &mut ticket) }, S_OK);
    ticket
}

/// A reverb tail over four blocks and a half.
fn tail() -> Vec<f32> {
    (0..BLOCK * 9 / 2).map(|i| (i as f32 * 0.25).sin() * (-(i as f32) / 600.0).exp()).collect()
}

#[test]
fn a_stream_is_the_convolution_at_the_ports_level() {
    let h = tail();
    let ir = convolve::stored(&h, BLOCK);
    let dsp = connect(1);
    let (hr, status, stream) = activate(dsp, &desc(&ir));
    assert_eq!(hr, S_OK);
    assert_eq!(activate(dsp, &desc(&ir)).0, E_OUTOFMEMORY);
    let x: Vec<f32> = (0..BLOCK * 7).map(|i| ((i * i) as f32 * 0.001).sin()).collect();
    let mut y = vec![0f32; x.len()];
    let blocks = x.chunks(BLOCK).zip(y.chunks_mut(BLOCK));
    for (n, (input, output)) in blocks.enumerate() {
        assert_eq!(submit(stream, input, output, [1.0, 1.0]), n as u32 + 1);
        // SAFETY: the stream's status, live until disconnect.
        let status = unsafe { &*status };
        let done = status.completed.load(Ordering::Acquire);
        assert_eq!((status.submitted.load(Ordering::Relaxed), done), (n as u32 + 1, n as u32 + 1));
    }
    let worst = (0..x.len())
        .map(|n| {
            let direct = (0..=n.min(h.len() - 1)).map(|k| f64::from(h[k]) * f64::from(x[n - k]));
            (direct.sum::<f64>() * f64::from(LEVEL) - f64::from(y[n])).abs()
        })
        .fold(0.0, f64::max);
    assert!(worst < 2e-3, "{worst}");
    // SAFETY: live, then stale, handles; both are read until disconnect.
    unsafe {
        assert_eq!(xdsp_pc_deactivate(stream), S_OK);
        assert_eq!(xdsp_pc_deactivate(stream), E_INVALIDARG);
        let none = Command {
            gains: [1.0; 2],
            input: std::ptr::null(),
            output: std::ptr::null_mut(),
            reserved: 0,
        };
        assert_eq!(xdsp_pc_submit(stream, &none, std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(activate(dsp, &desc(&ir)).0, S_OK);
        assert_eq!(xdsp_pc_disconnect(dsp), S_OK);
    }
}

#[test]
fn gains_ramp_over_the_block() {
    let mut h = vec![0f32; BLOCK];
    h[0] = 1.0;
    let ir = convolve::stored(&h, BLOCK);
    let dsp = connect(4);
    let stream = activate(dsp, &desc(&ir)).2;
    let mut output = vec![0f32; BLOCK];
    submit(stream, &[1.0; BLOCK], &mut output, [0.0, 1.0]);
    assert!((output[BLOCK / 2] - 0.5 * LEVEL).abs() < 1e-3, "{}", output[BLOCK / 2]);
    assert!(output.is_sorted());
    // In place, as a title may.
    let command = Command {
        gains: [1.0; 2],
        input: output.as_ptr(),
        output: output.as_mut_ptr(),
        reserved: 0,
    };
    let before = output.clone();
    // SAFETY: a live stream and one block.
    assert_eq!(unsafe { xdsp_pc_submit(stream, &command, std::ptr::null_mut()) }, S_OK);
    assert!(output.iter().zip(&before).all(|(a, b)| (a - b * LEVEL).abs() < 1e-3));
    // SAFETY: made above.
    assert_eq!(unsafe { xdsp_pc_disconnect(dsp) }, S_OK);
}

#[test]
fn bad_input_is_refused_or_silent() {
    let ir = convolve::stored(&tail(), BLOCK);
    let dsp = connect(16);
    let good = desc(&ir);
    for bad in [
        StreamDesc { frames: 0x300, ..good },
        StreamDesc { channels: 0, ..good },
        StreamDesc { channels: 3, ..good },
        StreamDesc { options: STEREO_OPTIONS, ..good },
        StreamDesc { options: NOT_FOR_CONVOLUTION, ..good },
    ] {
        assert_eq!(activate(dsp, &bad).0, E_INVALIDARG);
    }
    let broken = vec![f32::NAN; ir.len()];
    for silent in [
        StreamDesc { ir: std::ptr::null(), ..good },
        StreamDesc { ir_floats: 5, ..good },
        StreamDesc { kind: 2, ..good },
        desc(&broken),
    ] {
        let (hr, _, stream) = activate(dsp, &silent);
        assert_eq!(hr, S_OK);
        let mut output = vec![9f32; BLOCK];
        submit(stream, &[1.0; BLOCK], &mut output, [1.0; 2]);
        assert!(output.iter().all(|&s| s == 0.0));
    }
    // One sample that is no number does not stay in the reverb.
    let stream = activate(dsp, &good).2;
    let mut output = vec![0f32; BLOCK];
    submit(stream, &[f32::INFINITY; BLOCK], &mut output, [1.0; 2]);
    submit(stream, &[f32::NAN; BLOCK], &mut output, [1.0; 2]);
    assert!(output.iter().all(|s| s.is_finite()));
    // SAFETY: made above; null is what is tested.
    unsafe {
        assert_eq!(xdsp_pc_disconnect(dsp), S_OK);
        assert_eq!(xdsp_pc_disconnect(std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(xdsp_pc_deactivate(std::ptr::null_mut()), E_INVALIDARG);
    }
    assert_eq!(activate(std::ptr::null_mut(), &good).0, E_INVALIDARG);
}
