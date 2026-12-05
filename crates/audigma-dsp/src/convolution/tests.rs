//! Tests of the convolution building blocks.
//!
//! Tolerances (all f64):
//! - convolution vs. direct time-domain sum: `1e-9` absolute. Inputs and taps are uniform in `[-1, 1]` with at
//!   most ~6000 taps, so outputs are `O(sqrt(taps)) <= ~80`; FFT round-off is ~`1e-15` relative to that.
//! - resampled DC gain: `1e-3` dB. Rows are normalised to unity DC; the residual is the stopband leakage of the
//!   polyphase partition of unity.
//! - resampled impulse position: the peak sample is within 1 sample of `n * out / in`.
//! - auto preamp: strict. The peak of the preamped taps on an independent 64x grid is `<= 0.0` dB with no
//!   tolerance; the compile's own 8x grid estimate lies within its proven guard (<= 0.169 dB) of that.

use std::sync::Arc;

use super::*;
use crate::eq::PreampMode;

/// xorshift64* in `[-1, 1)`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }

    fn vec(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.next()).collect()
    }

    fn below(&mut self, n: usize) -> usize {
        (((self.next() + 1.0) * 0.5) * n as f64) as usize % n
    }
}

/// `y[n] = sum_k h[k] x[n - k]`, then delayed by `delay` zeros, truncated to `x.len()`.
fn direct_delayed(x: &[f64], h: &[f64], delay: usize) -> Vec<f64> {
    let mut y = vec![0.0; x.len()];
    for (n, out) in y.iter_mut().enumerate() {
        if n < delay {
            continue;
        }
        let m = n - delay;
        let mut acc = 0.0;
        for k in 0..h.len().min(m + 1) {
            acc += h[k] * x[m - k];
        }
        *out = acc;
    }
    y
}

fn filter_for(rate_hz: u32, taps: &[f64]) -> Arc<ConvolutionFilter> {
    let c = CompiledConvolution::compile(rate_hz, &[taps], 0, PreampMode::Fixed(0.0)).unwrap();
    c.filters[0].clone()
}

/// Runs `x` through a convolver with the given call sizes (cycled), returning all output.
fn run_chunks(conv: &mut Convolver, x: &[f64], sizes: &[usize]) -> Vec<f64> {
    let mut y = vec![0.0; x.len()];
    let (mut pos, mut i) = (0, 0);
    while pos < x.len() {
        let n = sizes[i % sizes.len()].min(x.len() - pos);
        i += 1;
        conv.process(&x[pos..pos + n], &mut y[pos..pos + n]);
        pos += n;
    }
    y
}

fn assert_close(a: &[f64], b: &[f64], tol: f64) {
    assert_eq!(a.len(), b.len());
    let worst = a
        .iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max);
    assert!(worst <= tol, "max abs error {worst:e} > {tol:e}");
}

/// Peak magnitude in dB of the zero-padded DFT of `h` on a grid of at least `64 * len` points, i.e. a grid
/// independent of (8x finer than) the one `compile` searches.
fn dense_peak_db(h: &[f64]) -> f64 {
    use realfft::RealFftPlanner;
    let grid = (64 * h.len()).next_power_of_two();
    let plan = RealFftPlanner::<f64>::new().plan_fft_forward(grid);
    let mut time = vec![0.0; grid];
    time[..h.len()].copy_from_slice(h);
    let mut spec = plan.make_output_vec();
    plan.process(&mut time, &mut spec).unwrap();
    20.0 * spec.iter().map(|c| c.norm()).fold(0.0, f64::max).log10()
}

fn dc_gain_db(h: &[f64]) -> f64 {
    20.0 * h.iter().sum::<f64>().abs().log10()
}

// ---------------------------------------------------------------- block size

#[test]
fn block_size_by_rate() {
    for (rate, b) in [
        (44_100, 512),
        (48_000, 512),
        (88_200, 1024),
        (96_000, 1024),
        (176_400, 2048),
        (192_000, 2048),
        (352_800, 4096),
        (384_000, 4096),
    ] {
        assert_eq!(block_size_for_rate(rate), b, "{rate}");
        assert_eq!(latency_samples(rate), b);
    }
}

// ---------------------------------------------------------------- convolution

#[test]
fn matches_direct_convolution_delayed_by_b() {
    let b = block_size_for_rate(48_000);
    assert_eq!(b, 512);
    let lengths = [
        1,
        2,
        100,
        b - 1,
        b,
        b + 1,
        2 * b,
        2 * b + 1,
        5 * b + 123,
        11 * b + 7,
    ];
    let mut rng = Rng(0x1234_5678_9ABC_DEF1);
    for len in lengths {
        let h = rng.vec(len);
        let x = rng.vec(len + 6 * b + 37);
        let filter = filter_for(48_000, &h);
        assert_eq!(filter.block_size(), b);
        assert_eq!(filter.partitions(), len.div_ceil(b));
        let mut conv = Convolver::new(filter);
        let y = run_chunks(&mut conv, &x, &[256]);
        assert_close(&y, &direct_delayed(&x, &h, b), 1e-9);
    }
}

#[test]
fn matches_direct_at_other_block_sizes() {
    let mut rng = Rng(77);
    for rate in [96_000u32, 192_000] {
        let b = block_size_for_rate(rate);
        let h = rng.vec(3 * b + 5);
        let x = rng.vec(8 * b + 11);
        let mut conv = Convolver::new(filter_for(rate, &h));
        let y = run_chunks(&mut conv, &x, &[200, 256, 1, 97]);
        assert_close(&y, &direct_delayed(&x, &h, b), 1e-9);
    }
}

#[test]
fn call_size_does_not_change_output() {
    let b = 512;
    let mut rng = Rng(99);
    let h = rng.vec(4 * b + 300);
    let x = rng.vec(9 * b + 41);
    let expected = direct_delayed(&x, &h, b);
    let filter = filter_for(44_100, &h);

    // Fixed odd sizes, sizes straddling the block, and random sizes including 0 and 1.
    for sizes in [
        vec![1],
        vec![3],
        vec![255],
        vec![511, 513],
        vec![b],
        vec![0, 1, 0, 255, 0, 256],
    ] {
        let mut conv = Convolver::new(filter.clone());
        assert_close(&run_chunks(&mut conv, &x, &sizes), &expected, 1e-9);
    }
    let mut r = Rng(5);
    let sizes: Vec<usize> = (0..400)
        .map(|_| match r.below(6) {
            0 => 0,
            1 => 1,
            2 => 2 * r.below(128) + 1,
            _ => r.below(257),
        })
        .collect();
    let mut conv = Convolver::new(filter);
    assert_close(&run_chunks(&mut conv, &x, &sizes), &expected, 1e-9);
}

#[test]
fn zero_length_call_is_a_no_op() {
    let h = [1.0, 0.5, 0.25];
    let mut conv = Convolver::new(filter_for(48_000, &h));
    let mut empty: [f64; 0] = [];
    conv.process(&[], &mut empty);
    let x: Vec<f64> = (0..1500).map(|i| (i as f64 * 0.01).sin()).collect();
    let y = run_chunks(&mut conv, &x, &[100]);
    assert_close(&y, &direct_delayed(&x, &h, 512), 1e-9);
}

#[test]
fn in_place_matches_out_of_place() {
    let mut rng = Rng(3);
    let h = rng.vec(1300);
    let x = rng.vec(4000);
    let filter = filter_for(48_000, &h);
    let mut a = Convolver::new(filter.clone());
    let expected = run_chunks(&mut a, &x, &[77]);
    let mut b = Convolver::new(filter);
    let mut buf = x.clone();
    for chunk in buf.chunks_mut(77) {
        b.process_in_place(chunk);
    }
    assert_close(&buf, &expected, 0.0);
}

#[test]
fn reset_returns_to_silence_and_replays_identically() {
    let mut rng = Rng(11);
    let h = rng.vec(3 * 512 + 9);
    let x = rng.vec(5000);
    let mut conv = Convolver::new(filter_for(44_100, &h));
    let first = run_chunks(&mut conv, &x, &[250]);
    // Reset mid-stream: pending output and every spectrum must be dropped.
    let mut junk = vec![0.0; 700];
    conv.process(&rng.vec(700), &mut junk);
    conv.reset();
    let again = run_chunks(&mut conv, &x, &[250]);
    assert_close(&first, &again, 0.0);
    // Silence in, silence out after a reset.
    conv.reset();
    let mut out = vec![1.0; 3000];
    conv.process(&vec![0.0; 3000], &mut out);
    assert!(out.iter().all(|&v| v == 0.0));
}

/// A reset at any point (mid-stream, mid-block, mid-tail-spreading) leaves exactly a fresh convolver:
/// the O(B) reset must not let a stale ring slot leak into the tail, bit for bit.
#[test]
fn reset_equals_a_fresh_convolver_bit_for_bit() {
    let mut rng = Rng(51);
    // Seven partitions at B = 512, so the ring holds six slots.
    let h = rng.vec(6 * 512 + 100);
    let filter = filter_for(44_100, &h);
    let x = rng.vec(9000);
    let mut fresh = Convolver::new(filter.clone());
    let expected = run_chunks(&mut fresh, &x, &[173, 512, 1, 300]);
    for warmup in [
        0,
        1,
        511,
        512,
        513,
        1500,
        3 * 512 + 7,
        7 * 512,
        7 * 512 + 250,
    ] {
        let mut conv = Convolver::new(filter.clone());
        let mut sink = vec![0.0; warmup];
        conv.process(&rng.vec(warmup), &mut sink);
        conv.reset();
        let got = run_chunks(&mut conv, &x, &[173, 512, 1, 300]);
        assert!(
            got.iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "warm-up of {warmup} samples leaked through the reset"
        );
    }
}

/// A reset in the middle of a block, then a long run, matches direct convolution of the post-reset input.
#[test]
fn reset_mid_block_then_long_run_matches_direct_convolution() {
    let mut rng = Rng(52);
    let h = rng.vec(4 * 512 + 3);
    let x = rng.vec(20_000);
    let mut conv = Convolver::new(filter_for(44_100, &h));
    let mut sink = vec![0.0; 2 * 512 + 200];
    conv.process(&rng.vec(2 * 512 + 200), &mut sink);
    conv.reset();
    let got = run_chunks(&mut conv, &x, &[333]);
    assert_close(&got, &direct_delayed(&x, &h, 512), 1e-10);
}

#[test]
fn filter_is_shared_between_convolvers() {
    let mut rng = Rng(21);
    let h = rng.vec(1000);
    let x1 = rng.vec(3000);
    let x2 = rng.vec(3000);
    let filter = filter_for(48_000, &h);
    let mut c1 = Convolver::new(filter.clone());
    let mut c2 = Convolver::new(filter.clone());
    assert_eq!(Arc::strong_count(&filter), 3);
    let y1 = run_chunks(&mut c1, &x1, &[256]);
    let y2 = run_chunks(&mut c2, &x2, &[100]);
    assert_close(&y1, &direct_delayed(&x1, &h, 512), 1e-9);
    assert_close(&y2, &direct_delayed(&x2, &h, 512), 1e-9);
}

#[test]
fn filter_and_convolver_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    fn assert_send<T: Send>() {}
    assert_send_sync::<ConvolutionFilter>();
    assert_send_sync::<CompiledConvolution>();
    assert_send::<Convolver>();
}

// ---------------------------------------------------------------- validation

#[test]
fn validation_errors() {
    assert_eq!(validate_ir(0, &[1.0]), Err(ConvolutionError::ZeroRate));
    assert_eq!(validate_ir(48_000, &[]), Err(ConvolutionError::EmptyIr));
    assert_eq!(
        validate_ir(48_000, &[0.0, f64::NAN]),
        Err(ConvolutionError::NonFiniteSample { index: 1 })
    );
    assert_eq!(
        validate_ir(48_000, &[f64::INFINITY]),
        Err(ConvolutionError::NonFiniteSample { index: 0 })
    );
    assert_eq!(
        validate_ir(48_000, &[f64::NEG_INFINITY]),
        Err(ConvolutionError::NonFiniteSample { index: 0 })
    );
    let max = max_ir_len(48_000);
    assert_eq!(max, 96_000);
    assert_eq!(MAX_IR_SECONDS, 2.0);
    assert_eq!(validate_ir(48_000, &vec![0.0; max]), Ok(()));
    assert_eq!(
        validate_ir(48_000, &vec![0.0; max + 1]),
        Err(ConvolutionError::IrTooLong {
            len: max + 1,
            rate_hz: 48_000,
            max_len: max
        })
    );
    // The cap is per the IR's own rate.
    assert_eq!(validate_ir(384_000, &vec![0.0; max + 1]), Ok(()));
}

#[test]
fn compile_rejects_bad_input() {
    let ok = [1.0];
    assert_eq!(
        CompiledConvolution::compile::<&[f64]>(48_000, &[], 0, PreampMode::Auto).err(),
        Some(ConvolutionError::NoChannels)
    );
    assert_eq!(
        CompiledConvolution::compile(0, &[&ok[..]], 0, PreampMode::Auto).err(),
        Some(ConvolutionError::ZeroRate)
    );
    assert_eq!(
        CompiledConvolution::compile(48_000, &[&ok[..], &[][..]], 0, PreampMode::Auto).err(),
        Some(ConvolutionError::EmptyIr)
    );
    assert_eq!(
        CompiledConvolution::compile(48_000, &[&[f64::NAN][..]], 0, PreampMode::Auto).err(),
        Some(ConvolutionError::NonFiniteSample { index: 0 })
    );
    assert!(matches!(
        CompiledConvolution::compile(48_000, &[&ok[..]], 0, PreampMode::Fixed(f64::NAN)).err(),
        Some(ConvolutionError::InvalidPreamp(_))
    ));
}

// ---------------------------------------------------------------- resampling

fn impulse(len: usize, at: usize) -> Vec<f64> {
    let mut v = vec![0.0; len];
    v[at] = 1.0;
    v
}

fn argmax(v: &[f64]) -> usize {
    v.iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .unwrap()
        .0
}

#[test]
fn tap_zero_impulse_keeps_unity_dc_gain_and_sits_at_the_lead_for_all_pairs() {
    let rates = [
        44_100u32, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
    ];
    let h = impulse(300, 0);
    for fin in rates {
        for fout in rates {
            let r =
                resample_ir(&[&h[..]], fin, fout).unwrap_or_else(|e| panic!("{fin}->{fout}: {e}"));
            let ch = &r.channels[0];
            let db = dc_gain_db(ch);
            assert!(db.abs() < 1e-3, "{fin}->{fout}: {db} dB");
            let peak = argmax(ch);
            assert!(
                peak.abs_diff(r.lead_samples) <= 1,
                "{fin}->{fout}: peak {peak}, lead {}",
                r.lead_samples
            );
            assert_eq!(r.lead_samples == 0, fin == fout, "{fin}->{fout}");
            assert_eq!(r.lead_samples, resample_lead_samples(fin, fout));
        }
    }
}

#[test]
fn lead_values_of_representative_pairs() {
    // ceil(55 * out / in) when upsampling; downsampling: ceil(half * out / in), half = taps / 2.
    assert_eq!(resample_lead_samples(44_100, 384_000), 479);
    assert_eq!(resample_lead_samples(96_000, 352_800), 203);
    assert_eq!(resample_lead_samples(48_000, 44_100), 56);
    assert_eq!(resample_lead_samples(48_000, 48_000), 0);
}

#[test]
fn resampling_scales_a_non_unit_filter_by_its_gain() {
    // A smooth bump of DC gain 0.5.
    let mut h: Vec<f64> = (0..200)
        .map(|i| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / 199.0).cos())
        .collect();
    let sum: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v *= 0.5 / sum);
    // The smooth bump starts at tap 0: the lead keeps its pre-ringing, so the gain is exact.
    let r = resample_ir(&[&h[..]], 48_000, 192_000).unwrap();
    assert!((dc_gain_db(&r.channels[0]) - dc_gain_db(&h)).abs() < 1e-3);
}

#[test]
fn resampled_impulse_keeps_timing_after_the_lead() {
    for (fin, fout, at) in [
        (44_100u32, 384_000u32, 100usize),
        (48_000, 44_100, 1000),
        (96_000, 352_800, 333),
        (384_000, 44_100, 1000),
        (44_100, 48_000, 0),
        (44_100, 48_000, 17),
    ] {
        let r = resample_ir(&[impulse(at + 400, at)], fin, fout).unwrap();
        let expect = r.lead_samples as f64 + at as f64 * fout as f64 / fin as f64;
        let got = argmax(&r.channels[0]) as f64;
        assert!(
            (got - expect).abs() <= 1.0,
            "{fin}->{fout}: peak {got}, expected {expect}"
        );
    }
}

#[test]
fn channels_resampled_as_a_set_share_the_lead_and_stay_aligned() {
    // Two channels with different lengths and onsets: same lead, each peak lead-shifted by its own onset.
    let a = impulse(500, 0);
    let b = impulse(900, 200);
    let r = resample_ir(&[&a[..], &b[..]], 44_100, 96_000).unwrap();
    assert_eq!(r.channels.len(), 2);
    let lead = r.lead_samples;
    assert!(lead > 0);
    assert!(argmax(&r.channels[0]).abs_diff(lead) <= 1);
    let expect_b = lead as f64 + 200.0 * 96_000.0 / 44_100.0;
    assert!((argmax(&r.channels[1]) as f64 - expect_b).abs() <= 1.0);
    // A channel resampled alone gives the identical lead and samples.
    let alone = resample_ir(&[&b[..]], 44_100, 96_000).unwrap();
    assert_eq!(alone.lead_samples, lead);
    assert_eq!(alone.channels[0], r.channels[1]);
}

#[test]
fn resample_flushes_the_tail() {
    // An impulse on the very last tap must still produce its full kernel, not a truncated one.
    let h = impulse(1000, 999);
    let r = resample_ir(&[&h[..]], 44_100, 384_000).unwrap();
    let ch = &r.channels[0];
    assert!(ch.len() > 1000 * 384_000 / 44_100, "no tail: {}", ch.len());
    assert!(ch.last().unwrap().abs() < 1e-3);
    assert!(dc_gain_db(ch).abs() < 1e-3);
}

#[test]
fn resample_equal_rates_is_identity_without_lead() {
    let h = vec![0.1, -0.2, 0.3];
    let r = resample_ir(&[&h[..]], 48_000, 48_000).unwrap();
    assert_eq!(r.lead_samples, 0);
    assert_eq!(r.channels, vec![h]);
}

#[test]
fn resample_rejects_bad_input() {
    let one = [1.0];
    assert_eq!(
        resample_ir(&[&one[..]], 0, 48_000),
        Err(ConvolutionError::ZeroRate)
    );
    assert_eq!(
        resample_ir(&[&one[..]], 48_000, 0),
        Err(ConvolutionError::ZeroRate)
    );
    assert_eq!(
        resample_ir::<&[f64]>(&[], 44_100, 48_000),
        Err(ConvolutionError::NoChannels)
    );
    assert_eq!(
        resample_ir(&[&one[..], &[][..]], 44_100, 48_000),
        Err(ConvolutionError::EmptyIr)
    );
    assert!(matches!(
        resample_ir(&[&[f64::NAN][..]], 44_100, 48_000),
        Err(ConvolutionError::NonFiniteSample { .. })
    ));
    let err = resample_ir(&[&one[..]], 44_100, 47_999).unwrap_err();
    assert_eq!(
        err,
        ConvolutionError::UnsupportedRatio {
            in_rate_hz: 44_100,
            out_rate_hz: 47_999
        }
    );
    let msg = err.to_string();
    assert!(msg.contains("44100") && msg.contains("47999"), "{msg}");
}

// ---------------------------------------------------------------- peak and preamp

/// Compiles `taps` with `Auto` and checks the strict contract on an independent grid.
fn check_auto_is_strict(taps: &[f64]) {
    let true_peak = dense_peak_db(taps);
    let c = CompiledConvolution::compile(48_000, &[taps], 0, PreampMode::Auto).unwrap();
    // The reported peak is the grid estimate: never above the truth, and within the proven guard of it.
    assert!(
        c.peak_gain_db <= true_peak + 1e-9,
        "{} > {true_peak}",
        c.peak_gain_db
    );
    assert!(
        true_peak <= c.peak_gain_db + 0.169,
        "{true_peak} vs {}",
        c.peak_gain_db
    );
    let grid = (8 * taps.len()).next_power_of_two().max(16);
    let guard = 20.0 * filter::guard_factor(taps.len(), grid).log10();
    assert!(guard <= 0.169, "{guard}");
    let guarded = c.peak_gain_db + guard + filter::ROUNDING_GUARD_DB;
    assert_eq!(c.preamp_db, 0.0 - guarded.max(0.0));
    let gain = 10f64.powf(c.preamp_db / 20.0);
    let scaled: Vec<f64> = taps.iter().map(|v| v * gain).collect();
    let after = dense_peak_db(&scaled);
    assert!(
        after <= 0.0,
        "peak after preamp {after} dB (len {})",
        taps.len()
    );
}

#[test]
fn auto_preamp_keeps_peak_at_or_below_zero_db_for_random_irs() {
    let mut rng = Rng(8);
    for len in [1, 2, 7, 64, 200, 511, 1000, 1500] {
        let h: Vec<f64> = (0..len)
            .map(|i| rng.next() * 0.2 * (-(i as f64) / 40.0).exp() + if i == 0 { 1.0 } else { 0.0 })
            .collect();
        check_auto_is_strict(&h);
        // And a boosting white IR.
        check_auto_is_strict(&rng.vec(len));
    }
}

#[test]
fn auto_preamp_keeps_peak_at_or_below_zero_db_for_narrow_resonances() {
    // Poles near the unit circle, resonance placed midway between two points of the compile's 8x grid
    // (the worst place for the grid estimate), for several lengths.
    for len in [1000usize, 1024, 1500, 4000] {
        let grid = (8 * len).next_power_of_two();
        for offset in [0.5, 0.25] {
            let w0 = std::f64::consts::TAU * (grid / 10) as f64 / grid as f64
                + std::f64::consts::TAU * offset / grid as f64;
            let r = (-3.0f64 / len as f64).exp();
            let h: Vec<f64> = (0..len)
                .map(|k| r.powi(k as i32) * (w0 * k as f64).cos())
                .collect();
            check_auto_is_strict(&h);
        }
    }
    // A pure tone filling the whole IR is the sharpest feature an `len`-tap IR can have.
    let len = 1000usize;
    let grid = (8 * len).next_power_of_two();
    let w0 = std::f64::consts::TAU * (grid / 7) as f64 / grid as f64
        + std::f64::consts::PI / grid as f64;
    let h: Vec<f64> = (0..len).map(|k| (w0 * k as f64).cos()).collect();
    check_auto_is_strict(&h);
}

#[test]
fn guard_factor_is_below_half_a_db_at_8x() {
    for len in [1usize, 2, 3, 100, 4097, 768_000] {
        let grid = (8 * len).next_power_of_two().max(16);
        let db = 20.0 * filter::guard_factor(len, grid).log10();
        assert!((0.0..=0.169).contains(&db), "{len}: {db}");
    }
    assert_eq!(filter::guard_factor(1, 16), 1.0);
}

#[test]
fn cut_only_ir_gets_no_preamp() {
    // |H| <= 0.5 everywhere: peak is -6.02 dB, preamp is exactly 0.
    let c = CompiledConvolution::compile(44_100, &[&[0.5][..]], 0, PreampMode::Auto).unwrap();
    assert_eq!(c.preamp_db, 0.0);
    assert!((c.peak_gain_db + 6.0206).abs() < 1e-3, "{}", c.peak_gain_db);
    // And the stage really applies no gain.
    let mut conv = Convolver::new(c.filters[0].clone());
    let x = [1.0; 1024];
    let mut y = [0.0; 1024];
    conv.process(&x, &mut y);
    assert!((y[1023] - 0.5).abs() < 1e-12);
}

#[test]
fn fixed_preamp_is_applied_verbatim() {
    let h = [1.0, 0.5, -0.25];
    let c = CompiledConvolution::compile(48_000, &[&h[..]], 0, PreampMode::Fixed(-3.5)).unwrap();
    assert_eq!(c.preamp_db, -3.5);
    let c0 = CompiledConvolution::compile(48_000, &[&h[..]], 0, PreampMode::Fixed(0.0)).unwrap();
    assert_eq!(c0.preamp_db, 0.0);
    // Positive fixed preamp is not clamped either.
    let up = CompiledConvolution::compile(48_000, &[&h[..]], 0, PreampMode::Fixed(4.0)).unwrap();
    assert_eq!(up.preamp_db, 4.0);
    assert_eq!(c.peak_gain_db, c0.peak_gain_db);

    let mut conv = Convolver::new(c.filters[0].clone());
    let mut x = vec![0.0; 1024];
    x[0] = 1.0;
    let mut y = vec![0.0; 1024];
    conv.process(&x, &mut y);
    let g = 10f64.powf(-3.5 / 20.0);
    for (k, &t) in h.iter().enumerate() {
        assert!((y[512 + k] - t * g).abs() < 1e-12);
    }
}

#[test]
fn preamp_is_shared_across_channels_from_the_loudest() {
    let quiet = [0.5];
    let loud = [2.0];
    let c = CompiledConvolution::compile(48_000, &[&quiet[..], &loud[..]], 0, PreampMode::Auto)
        .unwrap();
    assert_eq!(c.filters.len(), 2);
    assert!((c.peak_gain_db - 6.0206).abs() < 1e-3);
    assert!((c.preamp_db + 6.0206).abs() < 1e-3);
    let g = 10f64.powf(c.preamp_db / 20.0);
    for (filter, tap) in c.filters.iter().zip([0.5, 2.0]) {
        let mut conv = Convolver::new(filter.clone());
        let mut y = vec![0.0; 1024];
        let mut x = vec![0.0; 1024];
        x[0] = 1.0;
        conv.process(&x.clone(), &mut y);
        assert!((y[512] - tap * g).abs() < 1e-12);
    }
}

#[test]
fn peak_of_zero_ir_is_neg_infinity_and_auto_preamp_is_zero() {
    let c = CompiledConvolution::compile(48_000, &[&[0.0, 0.0][..]], 0, PreampMode::Auto).unwrap();
    assert_eq!(c.peak_gain_db, f64::NEG_INFINITY);
    assert_eq!(c.preamp_db, 0.0);
}

#[test]
fn memory_is_about_sixteen_bytes_per_tap() {
    let b = 512;
    let len = 20 * b;
    let filter = filter_for(48_000, &vec![0.01; len]);
    assert_eq!(filter.heap_bytes(), 16 * 20 * (b + 1));
}

// ---------------------------------------------------------------- length cap and compiled cap

#[test]
fn compile_accepts_up_to_max_compiled_len_and_rejects_beyond() {
    let cap = max_compiled_len(48_000);
    assert!(cap > max_ir_len(48_000));
    let ok = vec![0.001; cap];
    assert!(CompiledConvolution::compile(48_000, &[&ok[..]], 0, PreampMode::Fixed(0.0)).is_ok());
    let long = vec![0.001; cap + 1];
    assert_eq!(
        CompiledConvolution::compile(48_000, &[&long[..]], 0, PreampMode::Fixed(0.0)).err(),
        Some(ConvolutionError::IrTooLong {
            len: cap + 1,
            rate_hz: 48_000,
            max_len: cap
        })
    );
}

#[test]
fn resampled_cap_length_ir_fits_max_compiled_len_for_all_pairs() {
    let rates = [
        44_100u32, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
    ];
    for fin in rates {
        for fout in rates {
            let len = resample::resampled_len(max_ir_len(fin), fin, fout);
            assert!(
                len <= max_compiled_len(fout),
                "{fin}->{fout}: {len} > {}",
                max_compiled_len(fout)
            );
        }
    }
}

#[test]
fn cap_length_ir_at_44k_resampled_to_384k_compiles() {
    let src = max_ir_len(44_100);
    let mut h = vec![0.0; src];
    h[0] = 1.0;
    h[src - 1] = 0.5;
    assert_eq!(validate_ir(44_100, &h), Ok(()));
    let r = resample_ir(&[&h[..]], 44_100, 384_000).unwrap();
    let ch = &r.channels[0];
    assert_eq!(ch.len(), resample::resampled_len(src, 44_100, 384_000));
    assert!(
        ch.len() > max_ir_len(384_000),
        "lead and tail are kept, not truncated"
    );
    let c = CompiledConvolution::compile(384_000, &[&ch[..]], r.lead_samples, PreampMode::Auto)
        .unwrap();
    assert_eq!(c.filters[0].partitions(), ch.len().div_ceil(4096));
    assert_eq!(c.latency_samples(), 4096 + r.lead_samples);
}

// ---------------------------------------------------------------- work spreading

#[test]
fn tail_work_follows_the_samples_received_and_is_complete_at_the_boundary() {
    let mut rng = Rng(1234);
    for (rate, len) in [(48_000u32, 7 * 512 + 3), (96_000, 1024), (44_100, 100)] {
        let b = block_size_for_rate(rate);
        let h = rng.vec(len);
        let filter = filter_for(rate, &h);
        let tail = filter.partitions() - 1;
        let mut conv = Convolver::new(filter);
        let mut y = vec![0.0; 300];
        let mut previous_done = 0;
        for _ in 0..600 {
            let n = match rng.below(5) {
                0 => 0,
                1 => 1,
                _ => rng.below(257),
            };
            let x = rng.vec(n);
            conv.process(&x, &mut y[..n]);
            let (filled, done) = conv.spread_state();
            assert!(filled < b, "a full block must have run its boundary");
            assert_eq!(done, tail * filled / b, "done follows floor((P-1) s / B)");
            assert!(done <= tail);
            // Within a block the count never decreases; it resets only when a boundary passed.
            if done < previous_done {
                assert!(filled < b);
            }
            previous_done = done;
        }
    }
}

#[test]
fn latency_counts_the_lead_but_the_convolver_stays_at_the_block_size() {
    let c =
        CompiledConvolution::compile(96_000, &[&[1.0][..]], 202, PreampMode::Fixed(0.0)).unwrap();
    assert_eq!(c.lead_samples, 202);
    assert_eq!(c.latency_samples(), 1024 + 202);
    assert_eq!(Convolver::new(c.filters[0].clone()).latency_samples(), 1024);
    let c0 =
        CompiledConvolution::compile(96_000, &[&[1.0][..]], 0, PreampMode::Fixed(0.0)).unwrap();
    assert_eq!(c0.latency_samples(), 1024);
}

#[test]
fn identical_channels_share_prepared_filter_and_resample_once() {
    let a = vec![0.6, -0.3, 0.15, 0.05];
    let b = vec![0.4, 0.2, -0.1, 0.05];
    let r = resample_ir(&[a.as_slice(), a.as_slice(), b.as_slice()], 44_100, 48_000).unwrap();
    assert_eq!(r.channels[0], r.channels[1]);
    assert_ne!(r.channels[0], r.channels[2]);

    let c = CompiledConvolution::compile(48_000, &r.channels, r.lead_samples, PreampMode::Auto)
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(&c.filters[0], &c.filters[1]));
    assert!(!std::sync::Arc::ptr_eq(&c.filters[0], &c.filters[2]));
}
