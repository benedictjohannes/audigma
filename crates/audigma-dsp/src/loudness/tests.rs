use serde_json::Value;

use super::*;
use crate::rates::PcmRateHz;

const REGEN: &str =
    "regenerate with `uv run tools/design/design_loudness.py export` (then `cargo fmt`)";

fn design() -> Value {
    serde_json::from_str(include_str!(
        "../../../../tools/design/loudness_design.json"
    ))
    .expect("loudness_design.json parses")
}

fn f64s(v: &Value) -> Vec<f64> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect()
}

fn cap_of(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::INFINITY)
}

fn params(level_db: f64, strength: f64, cap_db: f64) -> LoudnessParams {
    LoudnessParams {
        level_db,
        strength,
        cap_db,
    }
}

/// Log grid 20 Hz..20 kHz, as the generator's report grid.
fn report_grid() -> Vec<f64> {
    let n = 1500;
    (0..n)
        .map(|i| 20.0 * 1000f64.powf(i as f64 / (n - 1) as f64))
        .collect()
}

/// Levels, strengths and caps of the sweeps below (the cap `INFINITY` is "none").
fn levels() -> Vec<f64> {
    let mut v: Vec<f64> = (0..=60).map(|i| -(i as f64)).collect();
    v.extend([-0.5, -2.5, -17.3, -59.5, -61.0, -80.0]);
    v
}
const STRENGTHS: [f64; 4] = [1.0, 0.75, 0.5, 0.25];
const CAPS: [f64; 6] = [f64::INFINITY, MAX_BOOST_DB, 18.0, 12.0, 6.0, 0.0];

#[test]
fn tables_equal_the_committed_json() {
    let doc = design();
    let iso = &doc["iso226_2023"];
    assert_eq!(f64s(&iso["frequencies_hz"]), tables::ISO_FREQ_HZ, "{REGEN}");
    assert_eq!(f64s(&iso["alpha_f"]), tables::ISO_ALPHA_F, "{REGEN}");
    assert_eq!(f64s(&iso["l_u_db"]), tables::ISO_L_U, "{REGEN}");
    assert_eq!(f64s(&iso["t_f_db"]), tables::ISO_T_F, "{REGEN}");
    assert_eq!(
        f64s(&doc["control_points_hz"]),
        tables::CONTROL_POINTS_HZ,
        "{REGEN}"
    );
    let sections = doc["bank"]["sections"].as_array().unwrap();
    let f: Vec<f64> = sections
        .iter()
        .map(|s| s["freq_hz"].as_f64().unwrap())
        .collect();
    let q: Vec<f64> = sections.iter().map(|s| s["q"].as_f64().unwrap()).collect();
    assert_eq!(f, tables::BANK_FREQ_HZ, "{REGEN}");
    assert_eq!(q, tables::BANK_Q, "{REGEN}");
    assert_eq!(
        doc["iterations"].as_u64().unwrap() as usize,
        tables::COMPENSATION_ITERATIONS,
        "{REGEN}"
    );
    assert_eq!(
        doc["max_boost_db"].as_f64().unwrap(),
        tables::MAX_BOOST_DB,
        "{REGEN}"
    );
}

#[test]
fn hand_written_constants_equal_the_json_parameters() {
    let doc = design();
    let p = &doc["parameters"];
    assert_eq!(p["reference_phon"].as_f64().unwrap(), REFERENCE_PHON);
    assert_eq!(p["min_phon"].as_f64().unwrap(), FLOOR_PHON);
    let c = &p["compensation"];
    assert_eq!(
        c["warm_iterations"].as_u64().unwrap() as usize,
        WARM_ITERATIONS
    );
    assert_eq!(
        c["unit_gain_below_db"].as_f64().unwrap(),
        UNIT_GAIN_BELOW_DB
    );
    assert_eq!(
        f64s(&c["section_gain_limits_db"]),
        [SECTION_GAIN_MIN_DB, SECTION_GAIN_MAX_DB]
    );
    let g = &p["peak_grid"];
    assert_eq!(g["lo_hz"].as_f64().unwrap(), PEAK_GRID_LO_HZ);
    assert_eq!(g["hi_hz"].as_f64().unwrap(), PEAK_GRID_HI_HZ);
    assert_eq!(g["points"].as_u64().unwrap() as usize, PEAK_GRID_POINTS);
    assert_eq!(tables::ISO_FREQ_HZ[I_1K], 1000.0);
    assert_eq!(&CONTROL_POINTS_HZ[..CONTOUR_POINTS], &tables::ISO_FREQ_HZ);
}

#[test]
fn golden_vectors_match_the_generator() {
    let doc = design();
    let vectors = doc["golden_vectors"].as_array().unwrap();
    assert!(vectors.len() >= 5);
    let mut corrected_seen = 0;
    for v in vectors {
        let p = params(
            v["level_db"].as_f64().unwrap(),
            v["strength"].as_f64().unwrap(),
            cap_of(&v["cap_db"]),
        );
        let expect = f64s(&v["gains_db"]);
        let (gains, corrected, _) = solve_active(&p, Start::Cold);
        assert_eq!(corrected, v["cap_corrected"].as_bool().unwrap(), "{p:?}");
        corrected_seen += usize::from(corrected);
        for (i, (g, e)) in gains.iter().zip(&expect).enumerate() {
            assert!(
                (g - e).abs() < 1e-9,
                "{p:?} section {i}: {g} vs {e}; {REGEN}"
            );
        }
        assert_eq!(solve(&p), gains, "{p:?}");
    }
    assert!(
        corrected_seen >= 1,
        "no golden vector exercises the cap correction"
    );
}

#[test]
fn no_compensation_gives_exactly_zero_gains() {
    for ell in [0.0, 0.001, 5.0, 80.0] {
        for s in STRENGTHS {
            assert_eq!(solve(&params(ell, s, 30.0)), [0.0; BANDS], "ell {ell}");
        }
    }
    for ell in [-1.0, -30.0, -60.0, -90.0] {
        assert_eq!(solve(&params(ell, 0.0, 30.0)), [0.0; BANDS], "ell {ell}");
    }
    let mut solver = LoudnessSolver::new();
    solver.solve_cold(&params(-30.0, 1.0, 30.0));
    assert_eq!(*solver.update(&params(0.0, 1.0, 30.0)), [0.0; BANDS]);
    assert_eq!(*solver.update(&params(-10.0, 0.0, 30.0)), [0.0; BANDS]);
    assert_eq!(target_db(&params(0.0, 1.0, 30.0), 100.0), 0.0);
    assert_eq!(peak_boost_db(&[0.0; BANDS]), 0.0);
    for rate in [PcmRateHz::PCM_44100, PcmRateHz::PCM_384000] {
        for sec in sections(&[0.0; BANDS], rate) {
            for f in [10.0, 1000.0, 15_000.0] {
                assert!((sec.magnitude(f, rate) - 1.0).abs() < 1e-12);
            }
        }
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(solve(&params(bad, 1.0, 30.0)), [0.0; BANDS]);
        assert_eq!(solve(&params(-30.0, bad, 30.0)), [0.0; BANDS]);
    }
    assert_eq!(
        solve(&params(-30.0, 1.0, f64::NAN)),
        solve(&params(-30.0, 1.0, 0.0))
    );
}

#[test]
fn level_below_the_floor_gives_the_floors_gains() {
    for s in STRENGTHS {
        let floor = solve(&params(LEVEL_FLOOR_DB, s, MAX_BOOST_DB));
        for ell in [-60.5, -75.0, -200.0] {
            assert_eq!(
                solve(&params(ell, s, MAX_BOOST_DB)),
                floor,
                "s {s} ell {ell}"
            );
        }
    }
    assert_eq!(
        contour_boost_nodes_db(-100.0),
        contour_boost_nodes_db(LEVEL_FLOOR_DB)
    );
}

#[test]
fn contour_curve_has_the_expected_shape() {
    let b = contour_boost_nodes_db(-40.0);
    assert_eq!(b[I_1K], 0.0);
    assert!(
        b[0] > b[5] && b[5] > b[10],
        "bass boost falls with frequency"
    );
    assert!(b[23] < 0.0, "4 kHz is cut: {} dB", b[23]);
    assert!(b[28] > 0.0, "12.5 kHz is boosted");
    // The interpolant passes through the nodes and is held outside the data range.
    for (i, f) in tables::ISO_FREQ_HZ.iter().enumerate() {
        assert!((contour_boost_db(*f, -40.0) - b[i]).abs() < 1e-12);
    }
    assert_eq!(contour_boost_db(10.0, -40.0), b[0]);
    assert_eq!(contour_boost_db(20_000.0, -40.0), b[28]);
    // The maximum of the target at the floor is the contour's: 30.7 dB at 20 Hz (ISO 226:2023).
    let top = contour_boost_db(20.0, LEVEL_FLOOR_DB);
    assert!((30.0..31.5).contains(&top), "{top}");
    // Strength and cap shape the target.
    let t = |s, cap| target_db(&params(-60.0, s, cap), 20.0);
    assert!((t(0.5, f64::INFINITY) - 0.5 * top).abs() < 1e-12);
    assert_eq!(t(1.0, 12.0), 12.0);
    assert!(t(1.0, -5.0).abs() < 1e-12, "a negative cap counts as 0");
}

#[test]
fn section_magnitude_is_the_peaking_prototype() {
    let gains = [3.0, -7.5, 12.0, 0.0, 29.0];
    let bank: Vec<EqFilter> = (0..BANDS)
        .map(|i| EqFilter {
            filter_type: EqFilterType::Peaking,
            freq_hz: BANK_FREQ_HZ[i],
            q: BANK_Q[i],
            gain_db: Some(gains[i]),
            channels: None,
        })
        .collect();
    for f in [1.0, 20.0, 55.0, 203.0, 1000.0, 7527.0, 20_000.0, 96_000.0] {
        let reference = 20.0 * crate::eq::prototype_magnitude(&bank, "L", f).log10();
        assert!((response_db(&gains, f) - reference).abs() < 1e-9, "{f} Hz");
    }
    for (i, e) in bank.iter().enumerate() {
        assert_eq!(e.gain_db, Some(gains[i]));
    }
}

#[test]
fn realised_response_is_within_the_reported_worst() {
    let doc = design();
    let classes = doc["report"]["classes"].as_array().unwrap();
    let grid = report_grid();
    let ells: Vec<f64> = (0..=60).step_by(3).map(|i| -f64::from(i)).collect();
    let mut checked = 0;
    for class in classes {
        let s = class["strength"].as_f64().unwrap();
        let cap = cap_of(&class["cap_db"]);
        let worst = class["worst_db"].as_f64().unwrap();
        for &ell in &ells {
            let p = params(ell, s, cap);
            let gains = solve(&p);
            let err = grid
                .iter()
                .map(|&f| (response_db(&gains, f) - target_db(&p, f)).abs())
                .fold(0.0, f64::max);
            assert!(
                err <= worst + 0.05,
                "s {s} cap {cap} ell {ell}: error {err:.3} dB, reported worst {worst:.3}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, classes.len() * ells.len());
}

#[test]
fn out_of_band_response_stays_below_the_inband_peak() {
    for ell in [-60.0, -40.0, -20.0] {
        let p = params(ell, 1.0, f64::INFINITY);
        let gains = solve(&p);
        let in_band = report_grid()
            .iter()
            .map(|&f| target_db(&p, f))
            .fold(f64::NEG_INFINITY, f64::max);
        let mut f = 1.0;
        while f < 96_000.0 {
            if !(20.0..=20_000.0).contains(&f) {
                assert!(
                    response_db(&gains, f) <= in_band + 0.05,
                    "{f} Hz at ell {ell}"
                );
            }
            f *= 1.05;
        }
    }
}

#[test]
fn cap_is_respected_including_when_the_correction_runs() {
    let mut corrected_total = 0;
    for s in STRENGTHS {
        for cap in [18.0, 12.0, 6.0, 3.0] {
            for ell in levels() {
                let p = params(ell, s, cap);
                let (gains, corrected, _) = solve_active(&p, Start::Cold);
                corrected_total += usize::from(corrected && p.is_active());
                let peak = peak_boost_db(&gains);
                assert!(
                    peak <= cap + 0.15,
                    "s {s} cap {cap} ell {ell}: realised peak {peak:.3}"
                );
            }
        }
    }
    assert!(
        corrected_total > 20,
        "the correction ran only {corrected_total} times"
    );
    // One case in detail: the correction lowers the realised peak toward the cap.
    let p = params(-60.0, 1.0, 12.0);
    let target = control_targets(&p);
    let first = fit(
        &target,
        initial_gains(&target),
        tables::COMPENSATION_ITERATIONS,
    );
    let (gains, corrected, _) = solve_active(&p, Start::Cold);
    assert!(corrected);
    assert!(peak_boost_db(&first) > 12.0 + 0.05);
    assert!((peak_boost_db(&gains) - 12.0).abs() < 0.1);
}

#[test]
fn default_cap_is_the_integral_peak_at_the_floor() {
    assert_eq!(MAX_BOOST_DB.fract(), 0.0);
    let doc = design();
    let realised = doc["report"]["realised_max_boost_db"].as_f64().unwrap();
    assert!(realised <= MAX_BOOST_DB && realised > MAX_BOOST_DB - 1.0);
    // No cap, full strength, at the floor: the generator's figure, within the peak grid's resolution.
    let none = peak_boost_db(&solve(&params(LEVEL_FLOOR_DB, 1.0, f64::INFINITY)));
    assert!((none - realised).abs() < 0.01, "{none} vs {realised}");
    assert!(none <= MAX_BOOST_DB);
    // With the default cap the realised peak stays within it at every level.
    for ell in levels() {
        let peak = peak_boost_db(&solve(&LoudnessParams::at_level(ell)));
        assert!(peak <= MAX_BOOST_DB, "ell {ell}: {peak}");
    }
    assert_eq!(LoudnessParams::default().cap_db, MAX_BOOST_DB);
}

#[test]
fn peak_grid_is_the_true_peak_within_a_few_thousandths() {
    for (ell, s, cap) in [
        (-60.0, 1.0, f64::INFINITY),
        (-30.0, 0.7, 18.0),
        (-60.0, 1.0, 12.0),
    ] {
        let gains = solve(&params(ell, s, cap));
        let fine = (0..40_000)
            .map(|i| response_db(&gains, 0.5 * 192_000f64.powf(f64::from(i) / 39_999.0)))
            .fold(f64::NEG_INFINITY, f64::max);
        let grid = peak_boost_db(&gains);
        assert!(
            grid <= fine + 1e-9 && fine - grid < 0.005,
            "{grid} vs {fine}"
        );
    }
}

#[test]
fn warm_sweep_follows_cold_solves() {
    for (s, cap) in [
        (1.0, MAX_BOOST_DB),
        (0.6, 12.0),
        (1.0, 6.0),
        (0.3, f64::INFINITY),
    ] {
        let mut solver = LoudnessSolver::new();
        let mut worst: f64 = 0.0;
        let mut ell = 0.0;
        while ell >= LEVEL_FLOOR_DB - 5.0 {
            let p = params(ell, s, cap);
            let warm = *solver.update(&p);
            let cold = solve(&p);
            for f in report_grid().iter().step_by(7) {
                worst = worst.max((response_db(&warm, *f) - response_db(&cold, *f)).abs());
            }
            ell -= 0.5;
        }
        assert!(
            worst < 0.01,
            "s {s} cap {cap}: warm differs by {worst:.4} dB"
        );
        // And back up.
        while ell < 0.0 {
            ell += 0.5;
            let p = params(ell, s, cap);
            let warm = *solver.update(&p);
            let cold = solve(&p);
            for f in report_grid().iter().step_by(7) {
                worst = worst.max((response_db(&warm, *f) - response_db(&cold, *f)).abs());
            }
        }
        assert!(
            worst < 0.01,
            "s {s} cap {cap}: warm differs by {worst:.4} dB (rising)"
        );
    }
}

#[test]
fn warm_update_survives_a_jump_and_cold_resets() {
    let mut solver = LoudnessSolver::new();
    solver.solve_cold(&params(-5.0, 1.0, 30.0));
    let jumped = *solver.update(&params(-55.0, 1.0, 30.0));
    let cold = solve(&params(-55.0, 1.0, 30.0));
    for f in report_grid().iter().step_by(11) {
        assert!((response_db(&jumped, *f) - response_db(&cold, *f)).abs() < 0.01);
    }
    solver.reset();
    assert_eq!(*solver.gains(), [0.0; BANDS]);
    assert_eq!(
        *solver.update(&params(-55.0, 1.0, 30.0)),
        cold,
        "no history: cold"
    );
}

#[test]
fn section_gains_stay_within_the_stage_limits() {
    let mut max: f64 = f64::NEG_INFINITY;
    let mut min: f64 = f64::INFINITY;
    for s in STRENGTHS {
        for cap in CAPS {
            for ell in levels() {
                let gains = solve(&params(ell, s, cap));
                for g in gains {
                    assert!((SECTION_GAIN_MIN_DB..=SECTION_GAIN_MAX_DB).contains(&g));
                    max = max.max(g);
                    min = min.min(g);
                }
            }
        }
    }
    assert!(
        max > 20.0 && min < 0.0,
        "grid exercises the range: {min}..{max}"
    );
}

#[test]
fn preamp_follows_the_formula() {
    assert_eq!(
        preamp_db(20.0, -30.0),
        0.0,
        "software volume absorbs the boost"
    );
    assert_eq!(preamp_db(20.0, 0.0), -20.0, "hardware / none tracks it");
    assert_eq!(preamp_db(20.0, -8.0), -12.0);
    assert_eq!(preamp_db(0.0, 0.0), 0.0);
    assert!(preamp_db(0.0, 0.0).is_sign_negative() || preamp_db(0.0, 0.0) == 0.0);
}

#[test]
fn digital_peak_stays_within_the_analog_peak() {
    let mut worst: (f64, String) = (f64::NEG_INFINITY, String::new());
    for rate in [
        PcmRateHz::PCM_44100,
        PcmRateHz::PCM_48000,
        PcmRateHz::PCM_96000,
        PcmRateHz::PCM_384000,
    ] {
        let nyquist = f64::from(rate.get()) / 2.0;
        for (ell, s, cap) in [
            (-60.0, 1.0, f64::INFINITY),
            (-60.0, 1.0, MAX_BOOST_DB),
            (-60.0, 1.0, 12.0),
            (-60.0, 1.0, 6.0),
            (-45.0, 0.75, 18.0),
            (-30.0, 1.0, 12.0),
            (-20.0, 0.5, 12.0),
            (-12.0, 1.0, 6.0),
            (-5.0, 1.0, MAX_BOOST_DB),
        ] {
            let gains = solve(&params(ell, s, cap));
            let analog = peak_boost_db(&gains);
            let bank = sections(&gains, rate);
            let digital = (1..=20_000)
                .map(|i| {
                    let f = nyquist * f64::from(i) / 20_000.0;
                    bank.iter()
                        .map(|b| 20.0 * b.magnitude(f, rate).log10())
                        .sum::<f64>()
                })
                .fold(f64::NEG_INFINITY, f64::max);
            let margin = digital - analog;
            if margin > worst.0 {
                worst = (
                    margin,
                    format!("{} Hz, ell {ell}, s {s}, cap {cap}", rate.get()),
                );
            }
        }
    }
    assert!(
        worst.0 <= 0.05,
        "digital peak exceeds the analog by {:.4} dB at {}",
        worst.0,
        worst.1
    );
}
