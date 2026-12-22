//! `process_pair_bytes` and `process_tile_bytes` against a reference that only uses `step_sample`,
//! which draws its dither one sample at a time and has none of their byte loops.

use super::*;
use crate::ftz::ScopedFtzDaz;

/// Output filler: bytes a call must not touch keep it.
const SENTINEL: u8 = 0xA5;

fn reference(m: &mut Modulator, input: &[f64], out: &mut [u8]) -> Result<(), ModulatorError> {
    if !input.len().is_multiple_of(8) {
        return Err(ModulatorError::UnalignedInputLength {
            len: input.len(),
            alignment: 8,
        });
    }
    if out.len() < input.len() / 8 {
        return Err(ModulatorError::OutputBufferTooSmall {
            required: input.len() / 8,
            provided: out.len(),
        });
    }
    for (samples, byte) in input.as_chunks::<8>().0.iter().zip(out) {
        let overloads = m.overload_count();
        let mut bits = 0;
        for &u in samples {
            bits = bits << 1 | m.step_sample(u)?;
        }
        *byte = if m.overload_count() > overloads {
            DSD_IDLE_BYTE
        } else {
            bits
        };
    }
    Ok(())
}

fn dither_of(m: &mut Modulator) -> &mut Option<TpdfDither> {
    match m {
        Modulator::Order5(m) => &mut m.dither,
        Modulator::Order7(m) => &mut m.dither,
    }
}

/// Everything a call leaves in the modulator.
fn snapshot(m: &mut Modulator) -> (Vec<u64>, u64, Option<u64>) {
    (
        m.state_slice().iter().map(|x| x.to_bits()).collect(),
        m.overload_count(),
        dither_of(m).as_ref().map(|d| d.state),
    )
}

#[derive(Clone, Copy)]
struct Spec {
    order: u8,
    rate: DsdBitRateHz,
    ntf: ModulatorNtf,
    dither: DitherType,
    policy: OverloadPolicy,
}

const SPEC: Spec = Spec {
    order: 5,
    rate: DsdBitRateHz::DSD256,
    ntf: ModulatorNtf::Reference,
    dither: DitherType::Tpdf,
    policy: OverloadPolicy::MuteRecover,
};

fn modulator(spec: Spec, seed: u64) -> Modulator {
    let mut m = Modulator::new(spec.order, spec.ntf, spec.rate, spec.dither, spec.policy).unwrap();
    m.set_dither_seed(seed);
    m
}

/// The same two channels three times: stepped, one-channel tiles, paired tiles.
struct Rig {
    reference: [Modulator; 2],
    single: [Modulator; 2],
    pair: [Modulator; 2],
}

impl Rig {
    fn new(channels: [Modulator; 2]) -> Self {
        Self {
            reference: channels.clone(),
            single: channels.clone(),
            pair: channels,
        }
    }

    fn of(left: Spec, right: Spec) -> Self {
        Self::new([modulator(left, 12345), modulator(right, 98766)])
    }

    /// Runs one tile all three ways and requires identical results, bytes and modulators.
    fn call(&mut self, input: [&[f64]; 2], out_len: [usize; 2]) -> [Result<(), ModulatorError>; 2] {
        let fresh = || out_len.map(|n| vec![SENTINEL; n]);
        let (mut want, mut single, mut pair) = (fresh(), fresh(), fresh());
        let want_results: [_; 2] =
            std::array::from_fn(|ch| reference(&mut self.reference[ch], input[ch], &mut want[ch]));
        let single_results: [_; 2] = std::array::from_fn(|ch| {
            self.single[ch].process_tile_bytes(input[ch], &mut single[ch])
        });
        let [a, b] = &mut self.pair;
        let [out_a, out_b] = &mut pair;
        let pair_results = Modulator::process_pair_bytes([a, b], input, [out_a, out_b]);

        // As text: an overload error may carry NaN.
        let text = format!("{want_results:?}");
        assert_eq!(format!("{single_results:?}"), text, "one-channel results");
        assert_eq!(format!("{pair_results:?}"), text, "pair results");
        for ch in 0..2 {
            assert!(single[ch] == want[ch], "one-channel bytes, ch {ch}");
            assert!(pair[ch] == want[ch], "pair bytes, ch {ch}");
            let state = snapshot(&mut self.reference[ch]);
            assert_eq!(
                snapshot(&mut self.single[ch]),
                state,
                "one-channel, ch {ch}"
            );
            assert_eq!(snapshot(&mut self.pair[ch]), state, "pair, ch {ch}");
        }
        want_results
    }

    /// [`Self::call`] with outputs longer than needed.
    fn tile(&mut self, input: [&[f64]; 2]) -> [Result<(), ModulatorError>; 2] {
        self.call(input, input.map(|i| i.len() / 8 + 3))
    }

    fn overloads(&self, ch: usize) -> u64 {
        self.reference[ch].overload_count()
    }
}

fn tone(bits: usize, hz: f64, amplitude: f64) -> Vec<f64> {
    (0..bits)
        .map(|i| amplitude * (2.0 * std::f64::consts::PI * hz * i as f64 / 11_289_600.0).sin())
        .collect()
}

fn with(signal: &[f64], start: usize, len: usize, value: f64) -> Vec<f64> {
    let mut x = signal.to_vec();
    x[start..start + len].fill(value);
    x
}

/// Name, inputs, channels that must overload.
type Signal = (&'static str, [Vec<f64>; 2], [bool; 2]);

#[test]
fn matches_one_channel_under_mute_recover() {
    const BITS: usize = 1 << 13;
    // Irregular, crossing the 512-step dither chunks.
    const TILES: [usize; 10] = [8, 0, 24, 64, 1032, 4104, 40, 512, 504, 520];
    let (l, r) = (tone(BITS, 40_000.0, 0.45), tone(BITS, 290_000.0, 0.3));
    let burst_l = with(&l, 1003, 3000, 5.0);
    let burst_r = with(&r, 2001, 3000, -5.0);
    let negative_zero = vec![-0.0; BITS];
    let signals: [Signal; 10] = [
        ("tones", [l.clone(), r.clone()], [false, false]),
        ("-0.0", [negative_zero, r.clone()], [false, false]),
        ("burst L", [burst_l.clone(), r.clone()], [true, false]),
        ("burst R", [l.clone(), burst_r.clone()], [false, true]),
        ("burst both", [burst_l.clone(), burst_r], [true, true]),
        ("same burst", [burst_l.clone(), burst_l], [true, true]),
        (
            "NaN L",
            [with(&l, 517, 1, f64::NAN), r.clone()],
            [true, false],
        ),
        (
            "NaN R, last bit of a byte",
            [l.clone(), with(&r, 1023, 1, f64::NAN)],
            [false, true],
        ),
        (
            "inf L, NaN R, same bit",
            [with(&l, 800, 1, f64::INFINITY), with(&r, 800, 1, f64::NAN)],
            [true, true],
        ),
        (
            "non-finite runs",
            [
                with(&l, 700, 20, f64::NAN),
                with(&r, 705, 20, f64::NEG_INFINITY),
            ],
            [true, true],
        ),
    ];
    let designs = [
        (DsdBitRateHz::DSD64, ModulatorNtf::Reference),
        (DsdBitRateHz::DSD128, ModulatorNtf::Comfortable),
        (DsdBitRateHz::DSD256, ModulatorNtf::FixedHInf14),
        (DsdBitRateHz::DSD512_48, ModulatorNtf::FixedHInf15),
    ];
    for ftz in [false, true] {
        let _guard = ftz.then(ScopedFtzDaz::new);
        for order in [5, 7] {
            for (rate, ntf) in designs {
                for dither in [DitherType::None, DitherType::Tpdf] {
                    let spec = Spec {
                        order,
                        rate,
                        ntf,
                        dither,
                        ..SPEC
                    };
                    for (name, input, must_overload) in &signals {
                        let mut rig = Rig::of(spec, spec);
                        let mut at = 0;
                        for len in TILES.iter().cycle() {
                            let n = (*len).min(BITS - at);
                            let results = rig.tile([&input[0][at..at + n], &input[1][at..at + n]]);
                            assert_eq!(results, [Ok(()), Ok(())]);
                            at += n;
                            if at == BITS {
                                break;
                            }
                        }
                        for (ch, must) in must_overload.iter().enumerate() {
                            assert_eq!(
                                rig.overloads(ch) > 0,
                                *must,
                                "order {order}, {rate}, {ntf:?}, {dither:?}, {name}, ch {ch}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn each_lane_uses_its_own_dither_amplitude() {
    let input = tone(4096, 40_000.0, 0.45);
    for order in [5, 7] {
        let spec = Spec { order, ..SPEC };
        let mut channels = [modulator(spec, 7), modulator(spec, 7)];
        dither_of(&mut channels[1]).as_mut().unwrap().amplitude = 0.05;
        let mut rig = Rig::new(channels);
        for _ in 0..2 {
            assert_eq!(rig.tile([&input, &input]), [Ok(()), Ok(())]);
        }
    }
}

/// Error policy: a NaN makes the overload happen at exactly the chosen step.
#[test]
fn error_policy_stops_at_the_failing_step_and_spares_the_other_channel() {
    use OverloadPolicy::{Error, MuteRecover};
    const BITS: usize = 2048;
    let (l, r) = (tone(BITS, 40_000.0, 0.45), tone(BITS, 290_000.0, 0.3));
    // First / last byte of the first chunk, first of the second, inside later ones.
    let positions = [0, 1, 63, 64, 65, 200]
        .into_iter()
        .flat_map(|byte| [0, 4, 7].map(|bit| 8 * byte + bit));
    for p in positions {
        // The same byte where possible, and another chunk.
        let near = p ^ 1;
        let far = p + 8 * 50 + 3;
        let failures = [
            [Some(p), None],
            [None, Some(p)],
            [Some(p), Some(p)],
            [Some(p), Some(near)],
            [Some(near), Some(p)],
            [Some(p), Some(far)],
            [Some(far), Some(p)],
        ];
        for fail in failures {
            for policies in [[Error, Error], [Error, MuteRecover], [MuteRecover, Error]] {
                for (order, dither) in [
                    (5, DitherType::Tpdf),
                    (7, DitherType::Tpdf),
                    (5, DitherType::None),
                ] {
                    let spec = |policy| Spec {
                        order,
                        dither,
                        policy,
                        ..SPEC
                    };
                    let mut rig = Rig::of(spec(policies[0]), spec(policies[1]));
                    assert_eq!(rig.tile([&l[..1032], &r[..1032]]), [Ok(()), Ok(())]);

                    let input = [(&l, fail[0]), (&r, fail[1])].map(|(x, at)| match at {
                        Some(at) => with(x, at, 1, f64::NAN),
                        None => x.clone(),
                    });
                    let results = rig.tile([&input[0], &input[1]]);
                    for ch in 0..2 {
                        let fails = fail[ch].is_some() && policies[ch] == Error;
                        assert_eq!(results[ch].is_err(), fails, "{fail:?} {policies:?}");
                        assert_eq!(rig.overloads(ch), u64::from(fail[ch].is_some()));
                    }
                    // Both go on, then fail the same way once more from the state left behind.
                    assert_eq!(rig.tile([&l[..1032], &r[..1032]]), [Ok(()), Ok(())]);
                    let again = rig.tile([&input[0], &input[1]]);
                    for ch in 0..2 {
                        assert_eq!(again[ch].is_err(), results[ch].is_err());
                    }
                    assert_eq!(rig.tile([&l[..512], &r[..512]]), [Ok(()), Ok(())]);
                }
            }
        }
    }
}

#[test]
fn error_policy_with_natural_overloads() {
    use OverloadPolicy::{Error, MuteRecover};
    const BITS: usize = 8192;
    let (l, r) = (tone(BITS, 40_000.0, 0.45), tone(BITS, 290_000.0, 0.3));
    let (burst_l, burst_r) = (with(&l, 1003, 3000, 5.0), with(&r, 2001, 3000, -5.0));
    let always = vec![5.0; BITS];
    for order in [5, 7] {
        for policies in [[Error, Error], [Error, MuteRecover], [MuteRecover, Error]] {
            let spec = |policy| Spec {
                order,
                policy,
                ..SPEC
            };
            // Both burst; then one channel that overloads all the way beside a failing one.
            let inputs: [[&[f64]; 2]; 3] = [
                [&burst_l, &burst_r],
                [
                    if policies[0] == Error {
                        &burst_l
                    } else {
                        &always
                    },
                    if policies[1] == Error {
                        &burst_r
                    } else {
                        &always
                    },
                ],
                [&l, &r],
            ];
            let mut rig = Rig::of(spec(policies[0]), spec(policies[1]));
            for (i, input) in inputs.into_iter().enumerate() {
                let results = rig.tile(input);
                // The clean last tile starts where a failed channel stopped, at the edge of
                // stability: only the agreement checked by `tile` matters there.
                if i < 2 {
                    for ch in 0..2 {
                        assert_eq!(results[ch].is_err(), policies[ch] == Error);
                    }
                }
            }
            for ch in 0..2 {
                assert!(rig.overloads(ch) > 0);
            }
        }
    }
}

#[test]
fn unpairable_calls_run_one_after_the_other() {
    let (l, r) = (tone(4096, 40_000.0, 0.45), tone(4096, 290_000.0, 0.3));
    let order7 = Spec { order: 7, ..SPEC };
    let mismatched = [
        (SPEC, order7),
        (order7, SPEC),
        (
            SPEC,
            Spec {
                ntf: ModulatorNtf::Comfortable,
                ..SPEC
            },
        ),
        (
            order7,
            Spec {
                rate: DsdBitRateHz::DSD64,
                ..order7
            },
        ),
        (
            SPEC,
            Spec {
                dither: DitherType::None,
                ..SPEC
            },
        ),
    ];
    for (left, right) in mismatched {
        let mut rig = Rig::of(left, right);
        for _ in 0..2 {
            assert_eq!(rig.tile([&l, &r]), [Ok(()), Ok(())]);
        }
    }

    for spec in [SPEC, order7] {
        let mut rig = Rig::of(spec, spec);
        // Different lengths.
        assert_eq!(rig.tile([&l[..512], &r[..1024]]), [Ok(()), Ok(())]);
        assert_eq!(rig.tile([&l[..0], &r[..64]]), [Ok(()), Ok(())]);
        // Unaligned input.
        for lengths in [[12, 64], [64, 12], [12, 12]] {
            let results = rig.tile([&l[..lengths[0]], &r[..lengths[1]]]);
            for ch in 0..2 {
                assert_eq!(results[ch].is_err(), lengths[ch] == 12);
            }
        }
        // Too short output.
        for out in [[7, 8], [8, 7], [7, 0]] {
            let results = rig.call([&l[..64], &r[..64]], out);
            for ch in 0..2 {
                assert_eq!(results[ch].is_err(), out[ch] < 8);
            }
        }
        // And pairable again.
        assert_eq!(rig.call([&l, &r], [512, 512]), [Ok(()), Ok(())]);
    }
}

/// The state can leave the stable range and be back within one byte, so the flags of every step
/// count, not only those of the last.
#[test]
fn an_overload_that_recovers_within_its_byte_is_seen() {
    let quiet = vec![0.0; 128];
    let mut pulse = quiet.clone();
    for (i, x) in [1.0, -5.0, 10.0, -10.0, 5.0, -1.0].into_iter().enumerate() {
        pulse[64 + i] = 1e6 * x;
    }
    for policy in [OverloadPolicy::MuteRecover, OverloadPolicy::Error] {
        let spec = Spec { policy, ..SPEC };
        for (ch, input) in [[&pulse, &quiet], [&quiet, &pulse]].iter().enumerate() {
            let mut rig = Rig::of(spec, spec);
            let results = rig.tile([input[0], input[1]]);
            assert_eq!(results[ch].is_err(), policy == OverloadPolicy::Error);
            assert!(rig.overloads(ch) > 0);
            assert_eq!(rig.overloads(1 - ch), 0);
        }
    }
}

/// Without dither the comparator input is the last integrator `+ 0.0`, which turns `-0.0` positive.
#[test]
fn a_negative_zero_integrator_decides_plus_one_without_dither() {
    let input = [-0.0; 64];
    for order in [5, 7] {
        let mut m = modulator(
            Spec {
                order,
                dither: DitherType::None,
                ..SPEC
            },
            1,
        );
        match &mut m {
            Modulator::Order5(m) => m.state = [-0.0; 5],
            Modulator::Order7(m) => m.state = [-0.0; 7],
        }
        let results = Rig::new([m.clone(), m]).tile([&input, &input]);
        assert_eq!(results, [Ok(()), Ok(())]);
    }
}

/// `gamma` is applied through `copysign`, so its own sign has no effect.
#[test]
fn the_sign_of_gamma_is_ignored() {
    let (l, r) = (tone(1024, 40_000.0, 0.45), tone(1024, 290_000.0, 0.3));
    for order in [5, 7] {
        let mut m = modulator(Spec { order, ..SPEC }, 1);
        match &mut m {
            Modulator::Order5(m) => m.coeffs.gamma[1] *= -1.0,
            Modulator::Order7(m) => m.coeffs.gamma[1] *= -1.0,
        }
        let results = Rig::new([m.clone(), m]).tile([&l, &r]);
        assert_eq!(results, [Ok(()), Ok(())]);
    }
}
