use super::*;

const R441: PcmRateHz = PcmRateHz::PCM_44100;
const R96: PcmRateHz = PcmRateHz::PCM_96000;
const R3528: PcmRateHz = PcmRateHz::PCM_352800;

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

fn close(actual: f64, expected: f64, tol: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{what}: {actual} vs {expected} (tol {tol})"
    );
}

/// Log grid 1 Hz to 192 kHz, fine enough that the first-order paths' peaks are within 1e-4 dB of the true ones.
fn grid() -> impl Iterator<Item = f64> {
    (0..=4000).map(|i| 192_000f64.powf(f64::from(i) / 4000.0))
}

/// `max_f` of `gain(prototype response)` in dB.
fn prototype_peak_db(p: &CrossfeedParams, gain: fn(&CrossfeedResponse) -> f64) -> f64 {
    db(grid()
        .map(|f| gain(&p.prototype_response(f)))
        .fold(0.0, f64::max))
}

const PRESETS: [CrossfeedParams; 4] = [
    CrossfeedParams::BAUER_DEFAULT,
    CrossfeedParams::CHU_MOY,
    CrossfeedParams::JAN_MEIER_BS2B,
    CrossfeedParams::MEIER,
];

#[test]
fn ranges_are_validated() {
    for p in PRESETS {
        assert_eq!(p.validate(), Ok(()));
    }
    let ok = CrossfeedParams::BAUER_DEFAULT;
    for (hz, good) in [
        (299.9, false),
        (300.0, true),
        (2000.0, true),
        (2000.1, false),
        (f64::NAN, false),
        (f64::INFINITY, false),
    ] {
        let p = CrossfeedParams {
            cutoff_hz: hz,
            ..ok
        };
        assert_eq!(p.validate().is_ok(), good, "cutoff {hz}");
    }
    for (feed, good) in [
        (0.9, false),
        (1.0, true),
        (15.0, true),
        (15.1, false),
        (f64::NAN, false),
        (f64::NEG_INFINITY, false),
    ] {
        let p = CrossfeedParams {
            feed_db: feed,
            ..ok
        };
        assert_eq!(p.validate().is_ok(), good, "feed {feed}");
    }
    assert_eq!(
        CrossfeedParams {
            cutoff_hz: 100.0,
            ..ok
        }
        .validate(),
        Err(CrossfeedProblem::CutoffOutOfRange(100.0))
    );
}

/// The Bauer mapping reproduces libbs2b's `init()`: the three constants it derives for 700 Hz / 4.5 dB.
#[test]
fn bauer_mapping_matches_libbs2b() {
    let [direct, cross] = CrossfeedParams::BAUER_DEFAULT.paths();
    close(cross.dc, 0.459_727, 1e-6, "G_lo");
    close(1.0 - direct.dc, 0.228_208, 1e-6, "G_hi");
    close(direct.pole_hz, 994.728, 1e-3, "Fc_hi");
    close(cross.pole_hz, 700.0, 0.0, "Fc_lo");
    let [direct, cross] = CrossfeedParams::JAN_MEIER_BS2B.paths();
    close(cross.dc, 0.284_555, 1e-6, "G_lo (Jan Meier preset)");
    close(direct.pole_hz, 894.772, 1e-3, "Fc_hi (Jan Meier preset)");
}

/// The feed level is the low-frequency direct-to-cross ratio, for both variants.
#[test]
fn feed_is_the_dc_ratio() {
    for variant in [CrossfeedVariant::Bauer, CrossfeedVariant::Meier] {
        for feed_db in [1.0, 4.5, 10.0, 15.0] {
            let p = CrossfeedParams {
                variant,
                cutoff_hz: 700.0,
                feed_db,
            };
            let r = p.prototype_response(0.0);
            close(db(r.direct.abs() / r.cross.abs()), feed_db, 1e-9, "feed");
            assert_eq!(r.direct.im, 0.0);
        }
    }
}

/// Pinned analog magnitudes `[|H_d|, |H_c|]` at 100, 700, 2000 and 8000 Hz, computed independently of the
/// code from the formulas in the module documentation.
#[test]
fn preset_prototype_magnitudes() {
    #[rustfmt::skip]
    let pins: [(CrossfeedParams, [[f64; 2]; 4]); 4] = [
        (CrossfeedParams::BAUER_DEFAULT, [[0.774408, 0.455106], [0.854153, 0.325076], [0.959069, 0.151871], [0.996917, 0.040073]]),
        (CrossfeedParams::CHU_MOY,       [[0.796743, 0.394106], [0.869759, 0.281504], [0.963917, 0.131515], [0.997296, 0.034702]]),
        (CrossfeedParams::JAN_MEIER_BS2B,[[0.851525, 0.281246], [0.909580, 0.193626], [0.976514, 0.087952], [0.998279, 0.023044]]),
        (CrossfeedParams::MEIER,         [[0.766153, 0.237459], [0.896797, 0.163480], [0.979597, 0.074259], [0.998613, 0.019456]]),
    ];
    for (p, rows) in pins {
        for (f, [d, c]) in [100.0, 700.0, 2000.0, 8000.0].into_iter().zip(rows) {
            let r = p.prototype_response(f);
            close(r.direct.abs(), d, 2e-6, &format!("{p:?} |Hd| at {f}"));
            close(r.cross.abs(), c, 2e-6, &format!("{p:?} |Hc| at {f}"));
        }
    }
}

/// Meier's network is a bridge: `H_d + H_c = 1` in magnitude and phase, so the mid gain is exactly 1 and the
/// side gain `|1 - 2 H_c|` never exceeds 1.
#[test]
fn meier_mono_is_unchanged() {
    for (hz, feed) in [(650.0, 10.1), (300.0, 15.0), (2000.0, 1.0)] {
        let p = CrossfeedParams::meier(hz, feed);
        for f in grid() {
            let r = p.prototype_response(f);
            let m = r.direct + r.cross;
            close(m.re, 1.0, 1e-12, "mid re");
            close(m.im, 0.0, 1e-12, "mid im");
            assert!(r.side_gain() <= 1.0 + 1e-12);
        }
    }
}

/// Headroom of the analog prototypes under both candidate norms, dB. For Bauer both are the DC gain
/// `1 - G_hi + G_lo` (libbs2b's `gain`, inverted); for Meier the 2-norm is 0 and the per-channel norm is not.
#[test]
fn prototype_headroom_norms() {
    let eigen: fn(&CrossfeedResponse) -> f64 = CrossfeedResponse::eigen_gain;
    let channel: fn(&CrossfeedResponse) -> f64 = CrossfeedResponse::channel_gain;
    #[rustfmt::skip]
    let pins = [
        (CrossfeedParams::BAUER_DEFAULT,  1.8088, 1.8088),
        (CrossfeedParams::CHU_MOY,        1.5287, 1.5287),
        (CrossfeedParams::JAN_MEIER_BS2B, 1.0927, 1.0927),
        (CrossfeedParams::MEIER,          0.0,    0.5558),
    ];
    for (p, e, c) in pins {
        close(
            prototype_peak_db(&p, eigen),
            e,
            2e-3,
            &format!("{p:?} 2-norm"),
        );
        close(
            prototype_peak_db(&p, channel),
            c,
            2e-3,
            &format!("{p:?} per-channel"),
        );
    }
}

// --- Realisation -----------------------------------------------------------------------------------------------

/// Each realised path follows its prototype times the preamp: `H_d` within 0.12 dB everywhere and `H_c` within
/// 0.05 dB up to 2 kHz, at every rate (the cross path's stopband above 5 kHz, more than 25 dB down, may differ
/// by up to 1 dB near Nyquist).
#[test]
fn realised_paths_follow_the_prototype_at_every_rate() {
    for p in PRESETS {
        for rate in [R441, R96, R3528] {
            let x = Crossfeed::realise(&p, rate);
            let pre = x.preamp_db();
            for f in [20.0, 100.0, 700.0, 2000.0, 8000.0, 16_000.0] {
                let (real, proto) = (x.response(f, rate), p.prototype_response(f));
                close(
                    db(real.direct.abs()),
                    db(proto.direct.abs()) + pre,
                    0.12,
                    &format!("{p:?} @{rate:?} Hd {f}"),
                );
                if f <= 2000.0 {
                    close(
                        db(real.cross.abs()),
                        db(proto.cross.abs()) + pre,
                        0.05,
                        &format!("{p:?} @{rate:?} Hc {f}"),
                    );
                }
            }
        }
    }
}

/// The preamp is the (negated) realised per-channel peak: 0 dB after it, and the pinned values for the presets.
#[test]
fn preamp_is_never_a_boost_and_lands_on_the_peak() {
    for (p, preamp) in [
        (CrossfeedParams::BAUER_DEFAULT, -1.8088),
        (CrossfeedParams::CHU_MOY, -1.5287),
        (CrossfeedParams::JAN_MEIER_BS2B, -1.0927),
        (CrossfeedParams::MEIER, -0.5558),
    ] {
        for rate in [R441, R96, R3528] {
            let x = Crossfeed::realise(&p, rate);
            // The realised peak sits up to 0.05 dB under the prototype's (Meier's direct path at 44.1 kHz).
            close(x.preamp_db(), preamp, 0.05, &format!("{p:?} @{rate:?}"));
            let peak = x.peak_gain_db(rate);
            assert!(peak <= 1e-6, "{p:?} @{rate:?}: peak {peak} dB");
            assert!(peak >= -2e-3, "{p:?} @{rate:?}: peak {peak} dB");
            for f in grid().filter(|&f| f < 0.5 * f64::from(rate.get())) {
                assert!(x.response(f, rate).channel_gain() <= 1.0 + 1e-6, "{f}");
            }
        }
    }
}

/// Meier's realised mono path is exactly the preamp: `H_d + H_c` is flat, at every rate.
#[test]
fn realised_meier_mid_is_flat() {
    for rate in [R441, R96, R3528] {
        let x = Crossfeed::realise(&CrossfeedParams::MEIER, rate);
        let gain = 10f64.powf(x.preamp_db() / 20.0);
        for f in grid().filter(|&f| f < 0.5 * f64::from(rate.get())) {
            let r = x.response(f, rate);
            let m = r.direct + r.cross;
            close(m.re, gain, 1e-12, "mid re");
            close(m.im, 0.0, 1e-12, "mid im");
        }
    }
}

/// `process` is the realised matrix: a unit impulse on the left channel returns `H_d` on the left and `H_c` on
/// the right (their DFT at a probe frequency equals `response`).
#[test]
fn process_matches_the_response() {
    let rate = R441;
    let x = Crossfeed::realise(&CrossfeedParams::CHU_MOY, rate);
    let n = 1 << 14;
    let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
    l[0] = 1.0;
    x.process(&mut CrossfeedState::default(), &mut l, &mut r);
    for f in [100.0, 700.0, 3000.0] {
        let w = 2.0 * PI * f / f64::from(rate.get());
        let dft = |h: &[f64]| {
            h.iter()
                .enumerate()
                .fold(Complex::default(), |acc, (i, v)| {
                    acc + Complex {
                        re: v * (w * i as f64).cos(),
                        im: -v * (w * i as f64).sin(),
                    }
                })
        };
        let resp = x.response(f, rate);
        let (d, c) = (dft(&l), dft(&r));
        close(d.re, resp.direct.re, 1e-9, "Hd re");
        close(d.im, resp.direct.im, 1e-9, "Hd im");
        close(c.re, resp.cross.re, 1e-9, "Hc re");
        close(c.im, resp.cross.im, 1e-9, "Hc im");
    }
}

/// A glide: the endpoints bit for bit, and every blend of the extreme shapes (variant change included) gets a
/// preamp that lands its exact peak on 0 dB, never a boost.
#[test]
fn lerp_glides_between_designs() {
    let corners = [
        CrossfeedParams::bauer(300.0, 1.0),
        CrossfeedParams::bauer(2000.0, 15.0),
        CrossfeedParams::meier(300.0, 15.0),
        CrossfeedParams::MEIER,
    ];
    for rate in [R441, R3528] {
        for a in corners {
            for b in corners {
                let (sa, sb) = (Crossfeed::shape(&a, rate), Crossfeed::shape(&b, rate));
                assert_eq!(Crossfeed::lerp(&sa, &sb, 0.0), sa);
                assert_eq!(Crossfeed::lerp(&sa, &sb, 1.0), sb);
                for i in 1..20 {
                    let blend = Crossfeed::lerp(&sa, &sb, f64::from(i) / 20.0);
                    let x = blend.auto_preamp(rate);
                    assert!(x.preamp_db() <= 0.0);
                    let peak = x.peak_gain_db(rate);
                    assert!(peak <= 1e-6, "{a:?} -> {b:?} at {i}/20: {peak} dB");
                }
            }
        }
    }
}

#[test]
fn unset_values_take_the_variant_default() {
    assert_eq!(
        CrossfeedParams::new(CrossfeedVariant::Bauer, None, None),
        CrossfeedParams::BAUER_DEFAULT
    );
    assert_eq!(
        CrossfeedParams::new(CrossfeedVariant::Meier, None, None),
        CrossfeedParams::MEIER
    );
    assert_eq!(
        CrossfeedParams::new(CrossfeedVariant::Meier, Some(800.0), None),
        CrossfeedParams::meier(800.0, 10.0)
    );
    assert_eq!(
        CrossfeedParams::new(CrossfeedVariant::Bauer, None, Some(6.0)),
        CrossfeedParams::bauer(700.0, 6.0)
    );
}

#[test]
fn bypass_is_transparent() {
    let mut st = CrossfeedState::default();
    let (mut l, mut r) = ([0.5, -0.25, 1.0], [0.1, 0.2, -0.3]);
    let (l0, r0) = (l, r);
    Crossfeed::BYPASS.process(&mut st, &mut l, &mut r);
    assert_eq!((l, r), (l0, r0));
    close(
        Crossfeed::BYPASS.peak_gain_db(R441),
        0.0,
        1e-12,
        "bypass peak",
    );
}
