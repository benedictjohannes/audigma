//! Graphical EQ band layouts and their interaction compensation.
//!
//! A graphical EQ is a parametric preset whose filter types, frequencies and Qs are fixed by a named layout
//! and only the sliders move (`docs/processing/ParametricEq.md` §10). The layouts are data produced offline by
//! `tools/design/design_graphic.py` (committed as `tools/design/graphic_designs.json`, exported to
//! `graphic_tables.rs`). A slider is the value the curve should have at its band; [`GraphicLayout::section_gains`]
//! turns the sliders into the gains of the sections that run, so the realised chain, preamp and validation are
//! exactly those of a hand-written preset with those gains.

use std::f64::consts::SQRT_2;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{EQ_GAIN_MAX_DB, EQ_GAIN_MIN_DB, EqFilter, EqFilterType, graphic_tables};

/// A graphical slider is within `±GRAPHIC_SLIDER_LIMIT_DB` dB (`docs/processing/ParametricEq.md` §10).
pub const GRAPHIC_SLIDER_LIMIT_DB: f64 = 12.0;

/// Fixed-point iterations of the compensation. The count is part of the definition (the generator uses the same),
/// not a convergence test; the generator reports how far one more iteration would move the gains (about 1e-3 dB).
const COMPENSATION_ITERATIONS: usize = 6;
/// A band whose current gain is smaller than this (dB) is linearised at 1 dB.
const UNIT_GAIN_BELOW_DB: f64 = 1e-3;
/// Section gains are rounded to `1 / GAIN_STEPS_PER_DB` dB, so *Convert to parametric* writes the gains that run.
const GAIN_STEPS_PER_DB: f64 = 100.0;
/// Extra control points of layouts with shelf ends: the ends of the audio band, where the target is the shelves'
/// plateau.
const SHELF_EXTRA_POINTS_HZ: [f64; 2] = [20.0, 20_000.0];

/// One band of a layout: everything but the gain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphicBand {
    pub filter_type: EqFilterType,
    /// Centre or shelf midpoint in Hz.
    pub freq_hz: f64,
    pub q: f64,
}

impl GraphicBand {
    /// The band as a filter at `gain_db`, applying to every channel.
    pub fn filter(self, gain_db: f64) -> EqFilter {
        EqFilter {
            filter_type: self.filter_type,
            freq_hz: self.freq_hz,
            q: self.q,
            gain_db: Some(gain_db),
            channels: None,
        }
    }
}

/// A named band layout. Integer-named layouts (`Bands4`..`Iso31`) are written as a bare integer in TOML;
/// the two vendor layouts keep their string names, so a name never reads as a count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GraphicLayout {
    Bands4,
    Bands5,
    Bands6,
    Bands7,
    Bands8,
    Iso10,
    Iso15,
    Iso31,
    Winamp10,
    Spotify6,
}

impl GraphicLayout {
    /// Every layout in canonical order.
    pub const ALL: [Self; 10] = [
        Self::Bands4,
        Self::Bands5,
        Self::Bands6,
        Self::Bands7,
        Self::Bands8,
        Self::Iso10,
        Self::Iso15,
        Self::Iso31,
        Self::Winamp10,
        Self::Spotify6,
    ];

    /// Canonical name: `"4"` .. `"31"`, `"10_winamp"`, `"6_spotify"`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bands4 => "4",
            Self::Bands5 => "5",
            Self::Bands6 => "6",
            Self::Bands7 => "7",
            Self::Bands8 => "8",
            Self::Iso10 => "10",
            Self::Iso15 => "15",
            Self::Iso31 => "31",
            Self::Winamp10 => "10_winamp",
            Self::Spotify6 => "6_spotify",
        }
    }

    /// Resolves a canonical name exactly (`"5"`, not `"05"` or `" 5"`).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.name() == name)
    }

    /// The integer a layout is named by, `None` for the vendor layouts. Drives serialisation.
    pub const fn number(self) -> Option<u64> {
        match self {
            Self::Bands4 => Some(4),
            Self::Bands5 => Some(5),
            Self::Bands6 => Some(6),
            Self::Bands7 => Some(7),
            Self::Bands8 => Some(8),
            Self::Iso10 => Some(10),
            Self::Iso15 => Some(15),
            Self::Iso31 => Some(31),
            Self::Winamp10 | Self::Spotify6 => None,
        }
    }

    /// The layout's bands in ascending frequency.
    pub fn bands(self) -> &'static [GraphicBand] {
        match self {
            Self::Bands4 => graphic_tables::LAYOUT_4,
            Self::Bands5 => graphic_tables::LAYOUT_5,
            Self::Bands6 => graphic_tables::LAYOUT_6,
            Self::Bands7 => graphic_tables::LAYOUT_7,
            Self::Bands8 => graphic_tables::LAYOUT_8,
            Self::Iso10 => graphic_tables::LAYOUT_10,
            Self::Iso15 => graphic_tables::LAYOUT_15,
            Self::Iso31 => graphic_tables::LAYOUT_31,
            Self::Winamp10 => graphic_tables::LAYOUT_10_WINAMP,
            Self::Spotify6 => graphic_tables::LAYOUT_6_SPOTIFY,
        }
    }

    /// The band whose frequency is exactly `freq_hz` (no tolerance), with its index.
    pub fn band_at(self, freq_hz: f64) -> Option<(usize, GraphicBand)> {
        self.bands()
            .iter()
            .copied()
            .enumerate()
            .find(|(_, b)| b.freq_hz == freq_hz)
    }

    /// `false` for `6_spotify`, whose sliders are its section gains (AutoEQ's Spotify presets assume plain
    /// filters); every other layout is interaction-compensated.
    pub const fn is_compensated(self) -> bool {
        !matches!(self, Self::Spotify6)
    }

    /// The section gains in dB for `sliders` (one per band, in band order), rounded to 0.01 dB.
    ///
    /// For a compensated layout this is the least-squares fit of the cascade's analog prototype magnitude to the
    /// slider curve at the control points (`docs/processing/ParametricEq.md` §10.2): the band frequencies (for
    /// shelves, half an octave outward, on the plateau), the log midpoints between them, and 20 Hz / 20 kHz for
    /// layouts with shelves. The slider curve is the PCHIP of the sliders over log frequency, flat beyond the end
    /// knots. Each band's dB response is linearised at its current gain; the fit is iterated from the sliders. A
    /// gain outside the filter limits is pinned at the limit and the rest re-solved. All sliders at 0 give 0.
    ///
    /// # Panics
    /// If `sliders` does not have one value per band.
    pub fn section_gains(self, sliders: &[f64]) -> Vec<f64> {
        let mut gains = self.unrounded_section_gains(sliders);
        for g in &mut gains {
            *g = (*g * GAIN_STEPS_PER_DB).round() / GAIN_STEPS_PER_DB;
        }
        gains
    }

    /// The layout's bands as filters at [`Self::section_gains`] of `sliders`, in band order.
    ///
    /// # Panics
    /// If `sliders` does not have one value per band.
    pub fn filters(self, sliders: &[f64]) -> Vec<EqFilter> {
        self.bands()
            .iter()
            .zip(self.section_gains(sliders))
            .map(|(b, g)| b.filter(g))
            .collect()
    }

    fn unrounded_section_gains(self, sliders: &[f64]) -> Vec<f64> {
        let bands = self.bands();
        assert_eq!(
            sliders.len(),
            bands.len(),
            "layout {self}: one slider per band"
        );
        if !self.is_compensated() {
            return sliders.to_vec();
        }
        let shelf = bands[0].filter_type == EqFilterType::LowShelf;
        let mut knots: Vec<f64> = bands.iter().map(|b| b.freq_hz).collect();
        if shelf {
            knots[0] /= SQRT_2;
            let last = knots.len() - 1;
            knots[last] *= SQRT_2;
        }
        let mut points: Vec<f64> = knots.clone();
        points.extend(knots.windows(2).map(|w| (w[1] * w[0]).sqrt()));
        if shelf {
            points.extend(SHELF_EXTRA_POINTS_HZ);
        }
        points.sort_by(f64::total_cmp);

        let log_knots: Vec<f64> = knots.iter().map(|k| k.ln()).collect();
        let curve = Pchip::new(&log_knots, sliders);
        let target: Vec<f64> = points.iter().map(|p| curve.eval(p.ln())).collect();

        let n = bands.len();
        let all_free = vec![true; n];
        let mut gains = sliders.to_vec();
        let mut basis = vec![0.0; points.len() * n];
        for _ in 0..COMPENSATION_ITERATIONS {
            fill_basis(bands, &points, &gains, &mut basis);
            gains = solve_free(&basis, n, &target, &all_free, &gains);
        }
        clamp(&basis, n, &target, gains)
    }
}

impl fmt::Display for GraphicLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Row-major basis (`basis[p * n + i]`): band `i`'s dB response at control point `p`, at its current gain clamped
/// to the filter limits (unit gain below [`UNIT_GAIN_BELOW_DB`]), per dB of that gain.
fn fill_basis(bands: &[GraphicBand], points: &[f64], gains: &[f64], basis: &mut [f64]) {
    let n = bands.len();
    for (i, band) in bands.iter().enumerate() {
        let u = gains[i].clamp(EQ_GAIN_MIN_DB, EQ_GAIN_MAX_DB);
        let u = if u.abs() < UNIT_GAIN_BELOW_DB { 1.0 } else { u };
        let filter = band.filter(u);
        for (p, &f) in points.iter().enumerate() {
            basis[p * n + i] = 20.0 * filter.prototype_magnitude(f).log10() / u;
        }
    }
}

/// Least squares over the free gains with the others held at `gains`, through the normal equations: the free
/// entries of the result solve `Bf^T Bf x = Bf^T (t - Bp gp)`; the held entries are copied from `gains`.
fn solve_free(basis: &[f64], n: usize, target: &[f64], free: &[bool], gains: &[f64]) -> Vec<f64> {
    let idx: Vec<usize> = (0..n).filter(|&i| free[i]).collect();
    let m = idx.len();
    let mut out = gains.to_vec();
    if m == 0 {
        return out;
    }
    let mut a = vec![0.0; m * m];
    let mut rhs = vec![0.0; m];
    for (p, &t) in target.iter().enumerate() {
        let row = &basis[p * n..(p + 1) * n];
        let held: f64 = (0..n)
            .filter(|&i| !free[i])
            .map(|i| row[i] * gains[i])
            .sum();
        let r = t - held;
        for (j, &cj) in idx.iter().enumerate() {
            rhs[j] += row[cj] * r;
            for (k, &ck) in idx.iter().enumerate() {
                a[j * m + k] += row[cj] * row[ck];
            }
        }
    }
    let x = solve_linear(&mut a, &mut rhs, m);
    for (j, &i) in idx.iter().enumerate() {
        out[i] = x[j];
    }
    out
}

/// Gaussian elimination with partial pivoting of the `m`×`m` row-major system `a x = b` (consumes both).
fn solve_linear(a: &mut [f64], b: &mut [f64], m: usize) -> Vec<f64> {
    for col in 0..m {
        let pivot = (col..m)
            .max_by(|&r, &s| a[r * m + col].abs().total_cmp(&a[s * m + col].abs()))
            .unwrap_or(col);
        if pivot != col {
            for k in 0..m {
                a.swap(col * m + k, pivot * m + k);
            }
            b.swap(col, pivot);
        }
        let d = a[col * m + col];
        for r in col + 1..m {
            let l = a[r * m + col] / d;
            if l != 0.0 {
                for k in col..m {
                    a[r * m + k] -= l * a[col * m + k];
                }
                b[r] -= l * b[col];
            }
        }
    }
    let mut x = vec![0.0; m];
    for r in (0..m).rev() {
        let s: f64 = (r + 1..m).map(|k| a[r * m + k] * x[k]).sum();
        x[r] = (b[r] - s) / a[r * m + r];
    }
    x
}

/// Pins gains outside the filter limits at the limit and re-solves the others, until none is outside.
fn clamp(basis: &[f64], n: usize, target: &[f64], mut gains: Vec<f64>) -> Vec<f64> {
    let mut free = vec![true; n];
    loop {
        let mut pinned_any = false;
        for i in 0..n {
            if free[i] && !(EQ_GAIN_MIN_DB..=EQ_GAIN_MAX_DB).contains(&gains[i]) {
                gains[i] = gains[i].clamp(EQ_GAIN_MIN_DB, EQ_GAIN_MAX_DB);
                free[i] = false;
                pinned_any = true;
            }
        }
        if !pinned_any {
            return gains;
        }
        gains = solve_free(basis, n, target, &free, &gains);
    }
}

/// Monotone piecewise-cubic Hermite interpolation with scipy's `PchipInterpolator` derivatives (weighted harmonic
/// mean inside, the one-sided three-point estimate at the ends), constant beyond the end knots. At least three
/// knots (every layout has four or more).
struct Pchip<'a> {
    x: &'a [f64],
    y: &'a [f64],
    d: Vec<f64>,
}

impl<'a> Pchip<'a> {
    fn new(x: &'a [f64], y: &'a [f64]) -> Self {
        let n = x.len();
        let h: Vec<f64> = x.windows(2).map(|w| w[1] - w[0]).collect();
        let m: Vec<f64> = (0..n - 1).map(|k| (y[k + 1] - y[k]) / h[k]).collect();
        let mut d = vec![0.0; n];
        for k in 1..n - 1 {
            let (ml, mr) = (m[k - 1], m[k]);
            if ml.signum() != mr.signum() || ml == 0.0 || mr == 0.0 {
                continue;
            }
            let w1 = 2.0 * h[k] + h[k - 1];
            let w2 = h[k] + 2.0 * h[k - 1];
            d[k] = (w1 + w2) / (w1 / ml + w2 / mr);
        }
        d[0] = Self::edge(h[0], h[1], m[0], m[1]);
        d[n - 1] = Self::edge(h[n - 2], h[n - 3], m[n - 2], m[n - 3]);
        Self { x, y, d }
    }

    fn edge(h0: f64, h1: f64, m0: f64, m1: f64) -> f64 {
        let d = ((2.0 * h0 + h1) * m0 - h0 * m1) / (h0 + h1);
        if sign(d) != sign(m0) {
            0.0
        } else if sign(m0) != sign(m1) && d.abs() > 3.0 * m0.abs() {
            3.0 * m0
        } else {
            d
        }
    }

    fn eval(&self, at: f64) -> f64 {
        let n = self.x.len();
        let at = at.clamp(self.x[0], self.x[n - 1]);
        let k = self.x[1..n - 1].partition_point(|&k| k <= at);
        let h = self.x[k + 1] - self.x[k];
        let m = (self.y[k + 1] - self.y[k]) / h;
        let (d0, d1) = (self.d[k], self.d[k + 1]);
        let c2 = (3.0 * m - 2.0 * d0 - d1) / h;
        let c3 = (d0 + d1 - 2.0 * m) / (h * h);
        let t = at - self.x[k];
        ((c3 * t + c2) * t + d0) * t + self.y[k]
    }
}

/// numpy's `sign`: -1, 0 or 1 (`f64::signum` gives ±1 for ±0).
fn sign(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x.signum() }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for GraphicLayout {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "GraphicLayout".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "anyOf": [
                { "enum": [4, 5, 6, 7, 8, 10, 15, 31] },
                { "enum": ["4", "5", "6", "7", "8", "10", "15", "31", "10_winamp", "6_spotify"] },
            ]
        })
    }
}

impl Serialize for GraphicLayout {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.number() {
            Some(n) => serializer.serialize_u64(n),
            None => serializer.serialize_str(self.name()),
        }
    }
}

impl<'de> Deserialize<'de> for GraphicLayout {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LayoutVisitor;

        const EXPECTED: &str = r#"one of 4, 5, 6, 7, 8, 10, 15, 31, "10_winamp", "6_spotify""#;

        impl serde::de::Visitor<'_> for LayoutVisitor {
            type Value = GraphicLayout;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(EXPECTED)
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<GraphicLayout, E> {
                GraphicLayout::from_name(v).ok_or_else(|| {
                    E::custom(format_args!(
                        "unknown graphical layout `{v}`, expected {EXPECTED}"
                    ))
                })
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<GraphicLayout, E> {
                GraphicLayout::ALL
                    .into_iter()
                    .find(|l| l.number() == Some(v))
                    .ok_or_else(|| {
                        E::custom(format_args!(
                            "unknown graphical layout `{v}`, expected {EXPECTED}"
                        ))
                    })
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<GraphicLayout, E> {
                match u64::try_from(v) {
                    Ok(v) => self.visit_u64(v),
                    Err(_) => Err(E::custom(format_args!(
                        "unknown graphical layout `{v}`, expected {EXPECTED}"
                    ))),
                }
            }
        }

        deserializer.deserialize_any(LayoutVisitor)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::eq::{CompiledEq, PreampMode};
    use crate::rates::PcmRateHz;

    const REGEN: &str =
        "regenerate with `uv run tools/design/design_graphic.py export` (then `cargo fmt`)";

    fn designs() -> Value {
        serde_json::from_str(include_str!(
            "../../../../tools/design/graphic_designs.json"
        ))
        .expect("graphic_designs.json parses")
    }

    fn freqs(layout: GraphicLayout) -> Vec<f64> {
        layout.bands().iter().map(|b| b.freq_hz).collect()
    }

    fn is_shelf_layout(layout: GraphicLayout) -> bool {
        use GraphicLayout::*;
        matches!(layout, Bands4 | Bands5 | Bands6 | Bands7 | Bands8)
    }

    #[test]
    fn json_has_exactly_the_canonical_layouts() {
        let doc = designs();
        let mut keys: Vec<&str> = doc["layouts"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut names: Vec<&str> = GraphicLayout::ALL.iter().map(|l| l.name()).collect();
        keys.sort_unstable();
        names.sort_unstable();
        assert_eq!(keys, names, "{REGEN}");
    }

    #[test]
    fn generated_tables_equal_the_committed_json() {
        let doc = designs();
        for layout in GraphicLayout::ALL {
            let name = layout.name();
            let json = doc["layouts"][name]["bands"]
                .as_array()
                .unwrap_or_else(|| panic!("layout {name} missing in JSON; {REGEN}"));
            let bands = layout.bands();
            assert_eq!(
                json.len(),
                bands.len(),
                "layout {name}: band count; {REGEN}"
            );
            for (i, (j, b)) in json.iter().zip(bands).enumerate() {
                let ty = EqFilterType::from_name(j["type"].as_str().unwrap()).unwrap();
                assert_eq!(ty, b.filter_type, "layout {name} band {i}: type; {REGEN}");
                assert_eq!(
                    j["freq_hz"].as_f64().unwrap(),
                    b.freq_hz,
                    "layout {name} band {i}: freq_hz; {REGEN}"
                );
                assert_eq!(
                    j["q"].as_f64().unwrap(),
                    b.q,
                    "layout {name} band {i}: q; {REGEN}"
                );
            }
        }
    }

    #[test]
    fn layouts_have_the_expected_band_counts_with_ascending_frequencies() {
        let counts = [4, 5, 6, 7, 8, 10, 15, 31, 10, 6];
        for (layout, count) in GraphicLayout::ALL.into_iter().zip(counts) {
            assert_eq!(layout.bands().len(), count, "layout {layout}");
            assert!(
                freqs(layout).windows(2).all(|w| w[0] < w[1]),
                "layout {layout}: frequencies not strictly ascending"
            );
        }
    }

    #[test]
    fn fixed_layouts_use_their_published_frequencies_and_qs() {
        assert_eq!(
            freqs(GraphicLayout::Iso10),
            [
                31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0
            ]
        );
        assert_eq!(
            freqs(GraphicLayout::Iso15),
            [
                25.0, 40.0, 63.0, 100.0, 160.0, 250.0, 400.0, 630.0, 1000.0, 1600.0, 2500.0,
                4000.0, 6300.0, 10000.0, 16000.0
            ]
        );
        assert_eq!(
            freqs(GraphicLayout::Iso31),
            [
                20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0,
                400.0, 500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0,
                5000.0, 6300.0, 8000.0, 10000.0, 12500.0, 16000.0, 20000.0
            ]
        );
        assert_eq!(
            freqs(GraphicLayout::Winamp10),
            [
                70.0, 180.0, 320.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0
            ]
        );
        assert_eq!(
            freqs(GraphicLayout::Spotify6),
            [60.0, 150.0, 400.0, 1000.0, 2400.0, 15000.0]
        );
        let q: Vec<f64> = GraphicLayout::Spotify6
            .bands()
            .iter()
            .map(|b| b.q)
            .collect();
        assert_eq!(q, [1.06, 1.01, 1.01, 1.08, 1.07, 0.48]);
    }

    #[test]
    fn only_layouts_4_to_8_have_shelves_at_80_and_10000_hz() {
        for layout in GraphicLayout::ALL {
            let bands = layout.bands();
            if is_shelf_layout(layout) {
                let (first, rest) = bands.split_first().unwrap();
                let (last, mid) = rest.split_last().unwrap();
                assert_eq!(first.filter_type, EqFilterType::LowShelf, "layout {layout}");
                assert_eq!(first.freq_hz, 80.0, "layout {layout}");
                assert_eq!(last.filter_type, EqFilterType::HighShelf, "layout {layout}");
                assert_eq!(last.freq_hz, 10000.0, "layout {layout}");
                assert!(
                    mid.iter().all(|b| b.filter_type == EqFilterType::Peaking),
                    "layout {layout}: interior bands must be peaking"
                );
            } else {
                assert!(
                    bands.iter().all(|b| b.filter_type == EqFilterType::Peaking),
                    "layout {layout} must be all peaking"
                );
            }
        }
    }

    #[test]
    fn iso_layouts_share_one_q() {
        for layout in [
            GraphicLayout::Iso10,
            GraphicLayout::Iso15,
            GraphicLayout::Iso31,
        ] {
            let bands = layout.bands();
            assert!(
                bands.iter().all(|b| b.q == bands[0].q),
                "layout {layout}: Qs differ"
            );
        }
    }

    #[test]
    fn shelf_layout_frequencies_are_rounded_to_0_1_hz_below_100_and_whole_hz_above() {
        for layout in GraphicLayout::ALL
            .into_iter()
            .filter(|l| is_shelf_layout(*l))
        {
            for f in freqs(layout) {
                if f < 100.0 {
                    assert_eq!((f * 10.0).round() / 10.0, f, "layout {layout}: {f} Hz");
                } else {
                    assert_eq!(f.round(), f, "layout {layout}: {f} Hz");
                }
            }
        }
    }

    #[test]
    fn band_filters_validate_at_representative_gains() {
        for layout in GraphicLayout::ALL {
            for band in layout.bands() {
                for g in [-12.0, 0.0, 12.0] {
                    let f = band.filter(g);
                    f.validate().unwrap_or_else(|e| {
                        panic!("layout {layout} band {} Hz at {g} dB: {e}", band.freq_hz)
                    });
                }
            }
        }
    }

    #[test]
    fn all_sliders_at_one_gain_are_flat_through_the_compiled_chain_within_the_reported_error() {
        let doc = designs();
        for layout in GraphicLayout::ALL {
            let worst = doc["layouts"][layout.name()]["report"]["all"]["worst_db"]
                .as_f64()
                .unwrap();
            let (lo, hi) = if is_shelf_layout(layout) {
                (20.0, 20_000.0)
            } else {
                let f = freqs(layout);
                (f[0], f[f.len() - 1])
            };
            for g in [-12.0, 12.0] {
                let filters = layout.filters(&vec![g; layout.bands().len()]);
                let eq = CompiledEq::compile(
                    &filters,
                    None,
                    &["FL", "FR"],
                    PcmRateHz::PCM_384000,
                    PreampMode::Fixed(0.0),
                    crate::config::FilterPhase::Minimum,
                )
                .unwrap()
                .unwrap();
                const POINTS: usize = 400;
                for i in 0..POINTS {
                    let f = lo * (hi / lo).powf(i as f64 / (POINTS - 1) as f64);
                    let err = 20.0 * eq.magnitude(0, f).log10() - g;
                    assert!(
                        err.abs() <= worst + 0.05,
                        "layout {layout} at {g} dB, {f:.1} Hz: error {err:.3} dB exceeds reported worst {worst:.3} dB + 0.05"
                    );
                }
            }
        }
    }

    #[test]
    fn compensation_reproduces_the_generator_golden_vectors() {
        let doc = designs();
        for layout in GraphicLayout::ALL {
            let entry = &doc["layouts"][layout.name()];
            assert_eq!(
                entry["compensated"].as_bool(),
                Some(layout.is_compensated()),
                "layout {layout}: compensated flag; {REGEN}"
            );
            let Some(golden) = entry["golden"].as_array() else {
                assert!(
                    !layout.is_compensated(),
                    "layout {layout}: no golden vectors"
                );
                continue;
            };
            assert!(!golden.is_empty(), "layout {layout}: no golden vectors");
            for case in golden {
                let floats = |key: &str| -> Vec<f64> {
                    case[key]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_f64().unwrap())
                        .collect()
                };
                let sliders = floats("sliders");
                let got = layout.unrounded_section_gains(&sliders);
                for (i, (g, want)) in got.iter().zip(floats("gains_db")).enumerate() {
                    assert!(
                        (g - want).abs() < 1e-6,
                        "layout {layout} sliders {sliders:?} band {i}: {g} dB, generator {want} dB"
                    );
                }
            }
        }
    }

    #[test]
    fn flat_sliders_give_no_sections() {
        for layout in GraphicLayout::ALL {
            let filters = layout.filters(&vec![0.0; layout.bands().len()]);
            assert!(filters.iter().all(EqFilter::is_flat), "layout {layout}");
        }
    }

    #[test]
    fn spotify_sliders_are_its_section_gains() {
        let sliders = [3.0, -2.5, 0.0, 1.25, -12.0, 6.0];
        assert_eq!(GraphicLayout::Spotify6.section_gains(&sliders), sliders);
    }

    #[test]
    fn section_gains_are_rounded_to_a_hundredth_of_a_db_and_stay_within_the_filter_limits() {
        for layout in GraphicLayout::ALL {
            let n = layout.bands().len();
            // Far beyond what a slider allows, so the clamp has to pin bands.
            let wild: Vec<f64> = (0..n)
                .map(|i| if i % 2 == 0 { 20.0 } else { -30.0 })
                .collect();
            let smooth: Vec<f64> = (0..n).map(|i| 12.0 * (i as f64 * 0.7).sin()).collect();
            for sliders in [wild, smooth] {
                for f in layout.filters(&sliders) {
                    f.validate()
                        .unwrap_or_else(|e| panic!("layout {layout} {sliders:?}: {e}"));
                    let g = f.gain_db.unwrap();
                    assert_eq!((g * 100.0).round() / 100.0, g, "layout {layout}: {g} dB");
                }
            }
        }
    }

    #[test]
    fn name_round_trips_and_non_canonical_names_are_rejected() {
        for layout in GraphicLayout::ALL {
            assert_eq!(GraphicLayout::from_name(layout.name()), Some(layout));
            assert_eq!(layout.to_string(), layout.name());
        }
        for bad in ["05", "9", "winamp", ""] {
            assert_eq!(GraphicLayout::from_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn band_at_matches_the_exact_frequency_only() {
        let (i, b) = GraphicLayout::Iso10.band_at(1000.0).unwrap();
        assert_eq!((i, b.freq_hz), (5, 1000.0));
        assert_eq!(GraphicLayout::Iso10.band_at(1000.0 + 1e-9), None);
        assert_eq!(GraphicLayout::Iso10.band_at(1001.0), None);
        let (i, b) = GraphicLayout::Bands4.band_at(10000.0).unwrap();
        assert_eq!((i, b.filter_type), (3, EqFilterType::HighShelf));
    }

    #[derive(Deserialize, Serialize)]
    struct W {
        graphical: GraphicLayout,
    }

    fn parse(text: &str) -> Result<GraphicLayout, toml::de::Error> {
        toml::from_str::<W>(text).map(|w| w.graphical)
    }

    #[test]
    fn integer_and_string_spellings_name_the_same_layout() {
        assert_eq!(parse("graphical = 5").unwrap(), GraphicLayout::Bands5);
        assert_eq!(parse("graphical = \"5\"").unwrap(), GraphicLayout::Bands5);
        assert_eq!(
            parse("graphical = \"10_winamp\"").unwrap(),
            GraphicLayout::Winamp10
        );
        for layout in GraphicLayout::ALL {
            assert_eq!(
                parse(&format!("graphical = \"{}\"", layout.name())).unwrap(),
                layout
            );
        }
    }

    #[test]
    fn integer_layouts_serialise_as_integers_and_vendor_layouts_as_strings() {
        let text = |graphical| toml::to_string(&W { graphical }).unwrap();
        assert_eq!(text(GraphicLayout::Bands5), "graphical = 5\n");
        assert_eq!(text(GraphicLayout::Winamp10), "graphical = \"10_winamp\"\n");
        for layout in GraphicLayout::ALL {
            assert_eq!(parse(&text(layout)).unwrap(), layout);
        }
    }

    #[test]
    fn unknown_layouts_and_wrong_types_error_listing_the_valid_values() {
        for bad in [
            "graphical = 9",
            "graphical = \"9\"",
            "graphical = 5.0",
            "graphical = true",
        ] {
            let err = parse(bad).unwrap_err().to_string();
            assert!(err.contains("\"10_winamp\""), "{bad}: {err}");
        }
    }
}
