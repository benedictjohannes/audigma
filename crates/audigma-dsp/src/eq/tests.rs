use std::f64::consts::PI;

use super::*;

const R441: PcmRateHz = PcmRateHz::PCM_44100;
const R48: PcmRateHz = PcmRateHz::PCM_48000;
const R384: PcmRateHz = PcmRateHz::PCM_384000;

fn filt(ty: EqFilterType, freq_hz: f64, q: f64, gain_db: Option<f64>) -> EqFilter {
    EqFilter {
        filter_type: ty,
        freq_hz,
        q,
        gain_db,
        channels: None,
    }
}

fn peaking(freq_hz: f64, gain_db: f64) -> EqFilter {
    filt(EqFilterType::Peaking, freq_hz, 1.0, Some(gain_db))
}

fn on(mut f: EqFilter, channels: &[&str]) -> EqFilter {
    f.channels = Some(channels.iter().map(|c| c.to_string()).collect());
    f
}

fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

fn compile(primary: &[EqFilter], overlay: Option<&[EqFilter]>) -> Option<CompiledEq> {
    CompiledEq::compile(
        primary,
        overlay,
        &["FL", "FR"],
        R48,
        PreampMode::Auto,
        crate::config::FilterPhase::Minimum,
    )
    .unwrap()
}

#[test]
fn notch_is_infinitely_deep_at_fc() {
    let f = filt(EqFilterType::Notch, 1000.0, 4.0, None);
    let s = f.section(R48).unwrap();
    // A coherent 1 kHz tone (48 samples per period) through the running SVF, after it settled.
    let mut x: Vec<f64> = (0..48_000)
        .map(|n| (2.0 * PI * n as f64 / 48.0).sin())
        .collect();
    s.process(&mut SvfState::default(), &mut x);
    let tail = x[24_000..].iter().fold(0.0f64, |m, v| m.max(v.abs()));
    assert!(db(tail) < -150.0, "notch residue {} dB", db(tail));
    assert!(db(s.magnitude(1000.0, R48)) < -200.0);
    // Normalised at DC, and the prototype has the same null.
    assert!(db(s.magnitude(10.0, R48)).abs() < 1e-3);
    assert_eq!(f.prototype_magnitude(1000.0), 0.0);
}

#[test]
fn all_pass_has_unity_magnitude() {
    for rate in [R441, R384] {
        for (freq_hz, q) in [(20.0, 0.1), (1000.0, 0.707), (15_000.0, 20.0)] {
            let s = filt(EqFilterType::AllPass, freq_hz, q, None)
                .section(rate)
                .unwrap();
            for i in 0..200 {
                let f = 10.0 * (0.5 * f64::from(rate.get()) / 10.0).powf(i as f64 / 199.0);
                let m = db(s.magnitude(f, rate));
                assert!(m.abs() < 1e-9, "{freq_hz} Hz Q {q}: {m} dB at {f} Hz");
            }
        }
    }
}

#[test]
fn flat_sections_are_dropped_and_a_flat_preset_is_no_chain() {
    let lp = filt(EqFilterType::LowPass, 15_000.0, EQ_DEFAULT_Q, None);
    let eq = compile(&[peaking(1000.0, 0.0), lp.clone()], None).unwrap();
    assert_eq!(eq.chain(0).unwrap().sections().len(), 1);
    assert_eq!(
        eq.chain(0).unwrap().sections()[0],
        lp.section(R48).unwrap(),
        "the remaining section is the low-pass"
    );

    let flat = [
        peaking(1000.0, 0.0),
        filt(EqFilterType::LowShelf, 100.0, 0.7, Some(0.0)),
    ];
    assert!(compile(&flat, None).is_none());
    assert!(compile(&[], None).is_none());
    assert!(compile(&[], Some(&flat)).is_none());
    // No chain even with a fixed preamp: flat is bit-identical to no EQ.
    let fixed = CompiledEq::compile(
        &flat,
        None,
        &["FL"],
        R48,
        PreampMode::Fixed(-6.0),
        crate::config::FilterPhase::Minimum,
    )
    .unwrap();
    assert!(fixed.is_none());
}

#[test]
fn overlay_equal_to_primary_is_ignored() {
    let p = [peaking(1000.0, 3.0), peaking(5000.0, -2.0)];
    let eq = compile(&p, Some(&p)).unwrap();
    assert!(!eq.overlay_active());
    assert_eq!(eq.chain(0).unwrap().sections().len(), 2);

    let o = [peaking(200.0, 1.0)];
    let eq = compile(&p, Some(&o)).unwrap();
    assert!(eq.overlay_active());
    assert_eq!(eq.chain(1).unwrap().sections().len(), 3);
    assert_eq!(
        eq.chain(1).unwrap().sections()[2],
        o[0].section(R48).unwrap()
    );
}

#[test]
fn fixed_preamp_is_verbatim_and_peak_still_reports_the_boost() {
    let p = [peaking(1000.0, 6.0)];
    let auto = compile(&p, None).unwrap();
    assert!((auto.peak_gain_db() - 6.0).abs() < 1e-3);
    assert_eq!(auto.preamp_db(), -auto.peak_gain_db());

    let fixed = CompiledEq::compile(
        &p,
        None,
        &["FL"],
        R48,
        PreampMode::Fixed(-1.5),
        crate::config::FilterPhase::Minimum,
    )
    .unwrap()
    .unwrap();
    assert_eq!(fixed.preamp_db(), -1.5);
    assert_eq!(fixed.peak_gain_db(), auto.peak_gain_db());
    assert!((db(fixed.magnitude(0, 1000.0)) - 4.5).abs() < 1e-3);

    // A cut-only chain needs no preamp.
    let cut = compile(&[peaking(1000.0, -6.0)], None).unwrap();
    assert_eq!(cut.preamp_db(), 0.0);
    assert!(
        (-0.01..=0.0).contains(&cut.peak_gain_db()),
        "{}",
        cut.peak_gain_db()
    );
}

#[test]
fn auto_preamp_bounds_the_realised_peak_on_every_channel() {
    // Different boosts per channel, one resonant and one with an ultrasonic plateau.
    let p = [
        on(
            filt(EqFilterType::Peaking, 3_150.0, 12.0, Some(4.0)),
            &["FL"],
        ),
        on(
            filt(EqFilterType::HighShelf, 12_000.0, 0.7, Some(7.0)),
            &["FR"],
        ),
        filt(EqFilterType::LowPass, 18_000.0, 2.0, None),
    ];
    for rate in [R441, R48, R384] {
        let eq = CompiledEq::compile(
            &p,
            None,
            &["FL", "FR"],
            rate,
            PreampMode::Auto,
            crate::config::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap();
        let nyq = 0.5 * f64::from(rate.get());
        let mut brute = f64::NEG_INFINITY;
        for ch in 0..2 {
            for i in 0..=400_000 {
                let f = 10.0 * (nyq / 10.0).powf(i as f64 / 400_000.0);
                brute = brute.max(db(eq.magnitude(ch, f)));
            }
        }
        assert!(brute <= 1e-9, "{rate:?}: compensated peak {brute} dB");
        assert!(brute > -1e-4, "{rate:?}: preamp too large, peak {brute} dB");
        assert_eq!(eq.preamp_db(), -eq.peak_gain_db());
    }
}

#[test]
fn channel_tokens_follow_labels() {
    let a = on(peaking(100.0, 2.0), &["FL"]);
    let b = on(peaking(200.0, 2.0), &["UNKNOWN"]);
    let c = peaking(300.0, 2.0);
    let positions = ["FL", "FR", "UNKNOWN", "UNKNOWN"];
    let eq = CompiledEq::compile(
        &[a.clone(), b.clone(), c.clone()],
        None,
        &positions,
        R48,
        PreampMode::Auto,
        crate::config::FilterPhase::Minimum,
    )
    .unwrap()
    .unwrap();
    let sa = a.section(R48).unwrap();
    let sb = b.section(R48).unwrap();
    let sc = c.section(R48).unwrap();
    assert_eq!(eq.chain(0).unwrap().sections(), [sa, sc]);
    assert_eq!(eq.chain(1).unwrap().sections(), [sc]);
    assert_eq!(eq.chain(2).unwrap().sections(), [sb, sc]);
    assert_eq!(eq.chain(3).unwrap().sections(), [sb, sc]);

    // Repeated MONO slots both take a MONO filter.
    let mono = CompiledEq::compile(
        &[on(peaking(100.0, 2.0), &["MONO"])],
        None,
        &["MONO", "MONO"],
        R48,
        PreampMode::Auto,
        crate::config::FilterPhase::Minimum,
    )
    .unwrap()
    .unwrap();
    assert_eq!(mono.chain(1).unwrap().sections().len(), 1);

    let err = CompiledEq::compile(
        std::slice::from_ref(&c),
        Some(&[c.clone(), on(peaking(100.0, 1.0), &["FR", "FC"])]),
        &["FL", "FR"],
        R48,
        PreampMode::Auto,
        crate::config::FilterPhase::Minimum,
    )
    .unwrap_err();
    assert_eq!(
        err,
        EqError::UnknownChannel {
            slot: EqSlot::Overlay,
            index: 1,
            token: "FC".into()
        }
    );
    // The prototype helper resolves the same way.
    assert_eq!(
        prototype_magnitude(&[a.clone(), c.clone()], "FR", 300.0),
        c.prototype_magnitude(300.0)
    );
}

#[test]
fn more_than_32_filters_is_an_error() {
    let many = vec![peaking(1000.0, 1.0); EQ_MAX_FILTERS_PER_PRESET + 1];
    let ok = &many[..EQ_MAX_FILTERS_PER_PRESET];
    assert!(compile(ok, Some(ok)).is_some());
    assert_eq!(
        CompiledEq::compile(
            ok,
            Some(&many),
            &["FL"],
            R48,
            PreampMode::Auto,
            crate::config::FilterPhase::Minimum
        )
        .unwrap_err(),
        EqError::TooManyFilters {
            slot: EqSlot::Overlay,
            count: EQ_MAX_FILTERS_PER_PRESET + 1
        }
    );
    // A full primary + a different full overlay fills the 64-section chain.
    let other = vec![peaking(2000.0, 1.0); EQ_MAX_FILTERS_PER_PRESET];
    let eq = compile(ok, Some(&other)).unwrap();
    assert_eq!(
        eq.chain(0).unwrap().sections().len(),
        EQ_MAX_SECTIONS_PER_CHANNEL
    );
}

#[test]
fn fc_is_clamped_at_44k1() {
    let f = filt(EqFilterType::LowPass, 20_000.0, EQ_DEFAULT_Q, None);
    assert!(f.is_clamped_at(R441));
    assert_eq!(f.design_freq_hz(R441), 19_845.0);
    assert!(!f.is_clamped_at(R48));
    assert_eq!(f.design_freq_hz(R48), 20_000.0);
    let at_clamp = EqFilter {
        freq_hz: 19_845.0,
        ..f.clone()
    };
    assert_eq!(f.section(R441).unwrap(), at_clamp.section(R441).unwrap());
    assert_ne!(f.section(R48).unwrap(), at_clamp.section(R48).unwrap());
}

#[test]
fn boost_and_equal_cut_cancel() {
    for ty in [
        EqFilterType::Peaking,
        EqFilterType::LowShelf,
        EqFilterType::HighShelf,
    ] {
        let up = filt(ty, 9_000.0, 2.0, Some(9.0)).section(R441).unwrap();
        let down = filt(ty, 9_000.0, 2.0, Some(-9.0)).section(R441).unwrap();
        for f in [20.0, 1000.0, 9000.0, 21_000.0] {
            let m = db(up.magnitude(f, R441) * down.magnitude(f, R441));
            assert!(m.abs() < 1e-9, "{ty} at {f} Hz: {m} dB");
        }
    }
}

/// Direct-form denominator of the analog pole pair `s^2 + s wp/qp + wp^2` mapped by `z = e^{sT}`.
fn matched_denominator(freq_hz: f64, qp: f64, rate: PcmRateHz) -> (f64, f64) {
    let wp = 2.0 * PI * freq_hz / f64::from(rate.get());
    let zeta = 0.5 / qp;
    if zeta < 1.0 {
        let r = (-zeta * wp).exp();
        (-2.0 * r * (wp * (1.0 - zeta * zeta).sqrt()).cos(), r * r)
    } else {
        let root = (zeta * zeta - 1.0).sqrt();
        let (p1, p2) = ((-(zeta - root) * wp).exp(), (-(zeta + root) * wp).exp());
        (-(p1 + p2), p1 * p2)
    }
}

#[test]
fn svf_realises_the_matched_biquad() {
    // (filter, pole Q of the designed orientation: A*Q for a peaking boost, Q otherwise).
    let cases = [
        (filt(EqFilterType::LowPass, 50.0, 0.707, None), 0.707, R48),
        (filt(EqFilterType::HighPass, 30.0, 0.3, None), 0.3, R384),
        (filt(EqFilterType::Notch, 2_000.0, 4.0, None), 4.0, R48),
        (filt(EqFilterType::AllPass, 300.0, 1.5, None), 1.5, R441),
        (
            filt(EqFilterType::Peaking, 1_000.0, 2.0, Some(6.0)),
            2.0 * 10f64.powf(6.0 / 40.0),
            R48,
        ),
        (
            filt(EqFilterType::LowPass, 18_000.0, 20.0, None),
            20.0,
            R441,
        ),
    ];
    for (f, qp, rate) in cases {
        let s = f.section(rate).unwrap();
        let bq = s.to_biquad();
        let (a1, a2) = matched_denominator(f.freq_hz, qp, rate);
        assert!(
            (bq.a1 - a1).abs() < 1e-12 && (bq.a2 - a2).abs() < 1e-12,
            "{f:?}: poles {:?} vs matched ({a1}, {a2})",
            (bq.a1, bq.a2)
        );

        // Impulse through the SVF (in uneven blocks, as the engine calls it) and through a direct form I.
        let n = 8192;
        let mut svf = vec![0.0; n];
        svf[0] = 1.0;
        let mut state = SvfState::ZERO;
        for block in svf.chunks_mut(37) {
            s.process(&mut state, block);
        }
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        let mut max_err = 0.0f64;
        let mut peak = 0.0f64;
        for (i, &y_svf) in svf.iter().enumerate() {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let y = bq.b0 * x + bq.b1 * x1 + bq.b2 * x2 - bq.a1 * y1 - bq.a2 * y2;
            (x2, x1, y2, y1) = (x1, x, y1, y);
            max_err = max_err.max((y - y_svf).abs());
            peak = peak.max(y.abs());
        }
        assert!(max_err < 1e-12 * peak.max(1.0), "{f:?}: {max_err:e}");
    }
}

#[test]
fn auto_preamp_covers_the_range_below_10_hz() {
    // The shelf's gain keeps rising below its 10 Hz corner up to +12 dB at DC (and peaks below DC's level
    // further down at high Q); the preamp must cover it.
    for q in [EQ_DEFAULT_Q, 4.0] {
        let shelf = filt(EqFilterType::LowShelf, 10.0, q, Some(12.0));
        let eq = CompiledEq::compile(
            &[shelf],
            None,
            &["FL"],
            R48,
            PreampMode::Auto,
            crate::config::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap();
        let dc_gain_db = db(eq.chain(0).unwrap().sections()[0].magnitude(0.0, R48));
        assert!((dc_gain_db - 12.0).abs() < 1e-9, "DC gain {dc_gain_db} dB");
        assert!(
            eq.preamp_db() <= -dc_gain_db,
            "Q {q}: preamp {}",
            eq.preamp_db()
        );
        assert!(db(eq.magnitude(0, 0.0)) <= 1e-12);
        let below = (0..=20_000)
            .map(|i| db(eq.magnitude(0, 20.0 * i as f64 / 20_000.0)))
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(below <= 1e-9, "Q {q}: {below} dB between DC and 20 Hz");
    }
}

#[test]
fn real_pole_above_nyquist_is_fitted_not_matched() {
    // Q 0.1 at 20 kHz puts the upper real pole near 200 kHz, above the 44.1 kHz Nyquist at 88.2 kHz.
    let rate = PcmRateHz::PCM_88200;
    for ty in [EqFilterType::HighPass, EqFilterType::Notch] {
        let f = filt(ty, 20_000.0, 0.1, None);
        let s = f.section(rate).unwrap();
        let worst = (0..2000)
            .map(|i| 20.0 * 1000f64.powf(i as f64 / 1999.0))
            .filter(|&hz| f.prototype_magnitude(hz) > 1e-3)
            .map(|hz| (db(s.magnitude(hz, rate)) - db(f.prototype_magnitude(hz))).abs())
            .fold(0.0, f64::max);
        assert!(worst < 0.2, "{ty}: {worst} dB in band");
    }
    // The notch keeps exact unity at DC.
    let notch = filt(EqFilterType::Notch, 20_000.0, 0.1, None)
        .section(rate)
        .unwrap();
    assert!(db(notch.magnitude(0.0, rate)).abs() < 1e-12);
}

#[test]
fn lerp_hits_its_endpoints_exactly_and_blends_between() {
    let a = peaking(100.0, 12.0).section(R441).unwrap();
    let b = peaking(100.0, -6.0).section(R441).unwrap();
    assert_eq!(SvfSection::lerp(&a, &b, 0.0), a);
    assert_eq!(SvfSection::lerp(&a, &b, 1.0), b);
    assert_eq!(SvfSection::lerp(&a, &a, 0.37), a);

    // Between the endpoints the response at the centre lies between theirs, and the section stays a
    // valid SVF (a stable one: its update coefficients follow the blended `g`, `k`).
    let (lo, hi) = (db(b.magnitude(100.0, R441)), db(a.magnitude(100.0, R441)));
    for i in 1..20 {
        let m = SvfSection::lerp(&a, &b, i as f64 / 20.0);
        let mag = db(m.magnitude(100.0, R441));
        assert!(mag > lo && mag < hi, "{mag} dB outside ({lo}, {hi})");
        let bq = m.to_biquad();
        assert!(
            bq.a2.abs() < 1.0 && bq.a1.abs() < 1.0 + bq.a2,
            "unstable at {i}"
        );
    }

    // The blend of two identical sections is that section, so processing a
    // signal with it equals processing with the original, bit for bit.
    let mut x: Vec<f64> = (0..64).map(|n| (n as f64 * 0.3).sin()).collect();
    let mut y = x.clone();
    a.process(&mut SvfState::default(), &mut x);
    SvfSection::lerp(&a, &a, 0.5).process(&mut SvfState::default(), &mut y);
    assert_eq!(x, y);
}
