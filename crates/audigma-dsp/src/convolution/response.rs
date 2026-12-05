//! Magnitude response of an impulse response, for plots.

use realfft::RealFftPlanner;

/// Floor of [`magnitude_db`]: a bin at or below -120 dB (and an exact zero) reads -120 dB.
pub const MAGNITUDE_FLOOR_DB: f64 = -120.0;

/// Largest zero-padded transform [`magnitude_db`] uses, in points (2^22). About 64 MB transient at that
/// size (the padded time signal plus half as many complex bins).
const MAX_FFT_POINTS: usize = 1 << 22;

/// Magnitude response of `taps` (an FIR at `rate_hz`) in dB at each frequency of `freqs_hz`, floored at
/// [`MAGNITUDE_FLOOR_DB`].
///
/// The taps are zero-padded to `N`, the smallest power of two at least `max(8 * len, rate_hz)`, capped at
/// 2^22 points (never below `len`'s own power of two, so nothing is truncated), and transformed with one real
/// FFT. The bin spacing is `rate_hz / N`: at most 1 Hz when the cap does not bind, and 0.09 Hz at worst for
/// the longest accepted IR (2 s at 384 kHz, where the cap leaves about 5x oversampling). Between bins the
/// magnitude (not the dB value) is interpolated linearly, so the curve is exact at the bin frequencies and
/// within the usual linear-interpolation error of a smooth response between them. A frequency above Nyquist
/// reads the Nyquist bin; negative frequencies read DC.
///
/// Allocates; call it off any real-time thread. An empty `taps` or a zero `rate_hz` gives a floor-only
/// response.
pub fn magnitude_db(taps: &[f64], rate_hz: u32, freqs_hz: &[f64]) -> Vec<f64> {
    if taps.is_empty() || rate_hz == 0 {
        return vec![MAGNITUDE_FLOOR_DB; freqs_hz.len()];
    }
    let wanted = (8 * taps.len()).max(rate_hz as usize);
    let n = wanted
        .next_power_of_two()
        .min(MAX_FFT_POINTS)
        .max(taps.len().next_power_of_two())
        .max(2);
    let mut planner = RealFftPlanner::<f64>::new();
    let plan = planner.plan_fft_forward(n);
    let mut time = vec![0.0; n];
    time[..taps.len()].copy_from_slice(taps);
    let mut spec = plan.make_output_vec();
    let mut scratch = plan.make_scratch_vec();
    plan.process_with_scratch(&mut time, &mut spec, &mut scratch)
        .expect("sizes match the plan");
    drop(time);
    let mag: Vec<f64> = spec.iter().map(|c| c.norm()).collect();
    let last = mag.len() - 1;
    let per_hz = n as f64 / f64::from(rate_hz);
    freqs_hz
        .iter()
        .map(|&f| {
            let pos = (f * per_hz).clamp(0.0, last as f64);
            let i = (pos.floor() as usize).min(last);
            let frac = pos - i as f64;
            let m = if i == last {
                mag[last]
            } else {
                mag[i] * (1.0 - frac) + mag[i + 1] * frac
            };
            (20.0 * m.log10()).max(MAGNITUDE_FLOOR_DB)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn grid() -> Vec<f64> {
        (0..64)
            .map(|i| 10.0 * 2000f64.powf(i as f64 / 63.0))
            .collect()
    }

    #[test]
    fn unit_impulse_and_delay_are_flat_zero_db() {
        let f = grid();
        for taps in [vec![1.0], vec![0.0, 0.0, 0.0, 1.0]] {
            for db in magnitude_db(&taps, RATE, &f) {
                assert!(db.abs() < 1e-9, "{db}");
            }
        }
    }

    #[test]
    fn gain_shifts_by_20_log10() {
        let db = magnitude_db(&[0.5], RATE, &grid());
        let want = 20.0 * 0.5f64.log10();
        assert!(db.iter().all(|d| (d - want).abs() < 1e-9));
    }

    #[test]
    fn two_tap_average_matches_the_cosine_law() {
        // |H(f)| = |cos(pi f / rate)| for taps [0.5, 0.5]; compare away from the null.
        let f: Vec<f64> = (1..=20).map(|k| f64::from(k) * 1000.0).collect();
        let db = magnitude_db(&[0.5, 0.5], RATE, &f);
        for (freq, got) in f.iter().zip(&db) {
            let want = 20.0
                * (std::f64::consts::PI * freq / f64::from(RATE))
                    .cos()
                    .abs()
                    .log10();
            assert!((got - want).abs() < 1e-3, "{freq}: {got} vs {want}");
        }
    }

    #[test]
    fn null_is_floored_and_nyquist_clamps() {
        let db = magnitude_db(&[0.0; 4], RATE, &[100.0, 1.0e9, -5.0]);
        assert_eq!(db, vec![MAGNITUDE_FLOOR_DB; 3]);
        // [1, -1] has a null at DC and gain 2 (6.02 dB) at Nyquist; above Nyquist reads Nyquist.
        let db = magnitude_db(&[1.0, -1.0], RATE, &[0.0, 24_000.0, 1.0e9]);
        assert_eq!(db[0], MAGNITUDE_FLOOR_DB);
        assert!((db[1] - 20.0 * 2f64.log10()).abs() < 1e-9);
        assert_eq!(db[1], db[2]);
    }

    #[test]
    fn empty_input_is_all_floor() {
        assert_eq!(magnitude_db(&[], RATE, &[1000.0]), vec![MAGNITUDE_FLOOR_DB]);
        assert_eq!(magnitude_db(&[1.0], 0, &[1000.0]), vec![MAGNITUDE_FLOOR_DB]);
    }

    #[test]
    fn longest_ir_is_not_truncated_by_the_cap() {
        // 2 s at 384 kHz: 768000 taps, padded to the 2^22 cap; a delayed impulse stays at 0 dB.
        let mut taps = vec![0.0; 768_000];
        taps[767_999] = 1.0;
        let db = magnitude_db(&taps, 384_000, &[10.0, 1000.0, 20_000.0]);
        assert!(db.iter().all(|d| d.abs() < 1e-6), "{db:?}");
    }
}
