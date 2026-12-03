//! Graphical EQ band layouts.
//!
//! A graphical EQ is a parametric preset whose filter types, frequencies and Qs are fixed by a named layout
//! and only the gains move (`docs/processing/ParametricEq.md` §10). The layouts are data produced offline by
//! `tools/design/design_graphic.py` (committed as `tools/design/graphic_designs.json`, exported to
//! `graphic_tables.rs`): the sliders drive an ordinary [`EqFilter`] list, so the realised chain, preamp and
//! validation are exactly those of a hand-written preset.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{EqFilter, EqFilterType, graphic_tables};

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
}

impl fmt::Display for GraphicLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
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
    fn all_bands_at_one_gain_are_flat_through_the_compiled_chain_within_the_reported_error() {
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
                let filters: Vec<EqFilter> = layout.bands().iter().map(|b| b.filter(g)).collect();
                let eq = CompiledEq::compile(
                    &filters,
                    None,
                    &["FL", "FR"],
                    PcmRateHz::PCM_384000,
                    PreampMode::Fixed(0.0),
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
