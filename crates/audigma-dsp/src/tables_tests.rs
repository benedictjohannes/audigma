//! Drift test: the generated CRFB constants in `tables.rs` must equal the committed designs in
//! `tools/design/crfb_designs.json` bit for bit. Catches a hand edit of `tables.rs` or a forgotten
//! `export_tables.py` run. (The half-band and SRC tables are re-designed live and not covered.)

use crate::config::ModulatorNtf;
use crate::rates::DsdBitRateHz;
use crate::tables::{get_crfb5_coefficients, get_crfb7_coefficients};
use serde_json::Value;

const REGEN: &str = "regenerate with `uv run tools/design/export_tables.py` (then `cargo fmt`)";

/// JSON rate key -> bit rate. A rate added to the JSON without an entry here fails the test.
const RATES: [(&str, DsdBitRateHz); 8] = [
    ("DSD64", DsdBitRateHz::DSD64),
    ("DSD128", DsdBitRateHz::DSD128),
    ("DSD256", DsdBitRateHz::DSD256),
    ("DSD512", DsdBitRateHz::DSD512),
    ("DSD64_48", DsdBitRateHz::DSD64_48),
    ("DSD128_48", DsdBitRateHz::DSD128_48),
    ("DSD256_48", DsdBitRateHz::DSD256_48),
    ("DSD512_48", DsdBitRateHz::DSD512_48),
];

const ORDERS: [usize; 2] = [5, 7];

fn designs() -> Value {
    serde_json::from_str(include_str!("../../../tools/design/crfb_designs.json"))
        .expect("crfb_designs.json parses")
}

fn sorted_keys(v: &Value, what: &str) -> Vec<String> {
    let mut keys: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("{what} is not a JSON object"))
        .keys()
        .cloned()
        .collect();
    keys.sort_unstable();
    keys
}

fn num(v: &Value, ctx: &str) -> f64 {
    v.as_f64()
        .unwrap_or_else(|| panic!("{ctx}: JSON value is not a number"))
}

fn nums(v: &Value, ctx: &str) -> Vec<f64> {
    v.as_array()
        .unwrap_or_else(|| panic!("{ctx}: JSON value is not an array"))
        .iter()
        .map(|x| num(x, ctx))
        .collect()
}

/// Every field of a Rust coefficient set as `(name, values)`, in the exporter's order.
fn rust_fields(
    order: usize,
    rate: DsdBitRateHz,
    ntf: ModulatorNtf,
) -> Option<Vec<(&'static str, Vec<f64>)>> {
    match order {
        5 => get_crfb5_coefficients(rate, ntf).map(|c| {
            vec![
                ("g1", vec![c.g1]),
                ("g2", vec![c.g2]),
                ("a", c.a.to_vec()),
                ("gamma", c.gamma.to_vec()),
                ("b1", vec![c.b1]),
                ("ntf_h_inf", vec![c.ntf_h_inf]),
                ("max_stable_input_dbfs", vec![c.max_stable_input_dbfs]),
            ]
        }),
        7 => get_crfb7_coefficients(rate, ntf).map(|c| {
            vec![
                ("g1", vec![c.g1]),
                ("g2", vec![c.g2]),
                ("g3", vec![c.g3]),
                ("a", c.a.to_vec()),
                ("gamma", c.gamma.to_vec()),
                ("b1", vec![c.b1]),
                ("ntf_h_inf", vec![c.ntf_h_inf]),
                ("max_stable_input_dbfs", vec![c.max_stable_input_dbfs]),
            ]
        }),
        _ => panic!("unsupported order {order}"),
    }
}

#[test]
fn json_orders_rates_and_presets_are_mapped_to_rust() {
    let doc = designs();
    let designs = &doc["designs"];
    let orders = sorted_keys(designs, "designs");
    let want: Vec<String> = ORDERS.iter().map(usize::to_string).collect();
    assert_eq!(
        orders, want,
        "orders in JSON differ from the test's; {REGEN}"
    );

    let mut rate_names: Vec<String> = RATES.iter().map(|(n, _)| n.to_string()).collect();
    rate_names.sort_unstable();
    let mut preset_names: Vec<String> = ModulatorNtf::ALL
        .iter()
        .map(|p| p.name().to_string())
        .collect();
    preset_names.sort_unstable();
    for order in ORDERS {
        let cells = &designs[order.to_string()];
        assert_eq!(
            sorted_keys(cells, &format!("order {order}")),
            rate_names,
            "order {order}: JSON rates differ from the rate mapping; {REGEN}"
        );
        for (rate, _) in RATES {
            assert_eq!(
                sorted_keys(&cells[rate]["presets"], "presets"),
                preset_names,
                "order {order} {rate}: JSON presets differ from `ModulatorNtf::ALL`; {REGEN}"
            );
        }
    }
}

#[test]
fn generated_crfb_constants_equal_the_committed_json() {
    let doc = designs();
    for order in ORDERS {
        for (rate, bit_rate) in RATES {
            let presets = &doc["designs"][order.to_string()][rate]["presets"];
            // Forward: every JSON preset is reachable through the lookup and equal field by field.
            for preset in sorted_keys(presets, "presets") {
                let ntf = ModulatorNtf::from_name(&preset).unwrap_or_else(|| {
                    panic!(
                        "order {order} {rate}: JSON preset `{preset}` has no ModulatorNtf variant"
                    )
                });
                let fields = rust_fields(order, bit_rate, ntf).unwrap_or_else(|| {
                    panic!(
                        "order {order} {rate} {preset}: in JSON but lookup returns None; {REGEN}"
                    )
                });
                let d = &presets[&preset];
                let c = &d["coefficients"];
                for (field, got) in fields {
                    let ctx = format!("order {order} {rate} {preset} field `{field}`");
                    let want = match field {
                        "ntf_h_inf" => vec![num(&d["H_inf"], &ctx)],
                        "max_stable_input_dbfs" => vec![num(&d[field], &ctx)],
                        "g1" | "g2" | "g3" | "b1" => vec![num(&c[field], &ctx)],
                        _ => nums(&c[field], &ctx),
                    };
                    assert_eq!(
                        got.len(),
                        want.len(),
                        "{ctx}: length differs from JSON; {REGEN}"
                    );
                    for (i, (g, w)) in got.iter().zip(&want).enumerate() {
                        assert!(
                            g.to_bits() == w.to_bits(),
                            "{ctx}[{i}]: tables.rs has {g:e}, JSON has {w:e}; {REGEN}"
                        );
                    }
                }
            }
            // Reverse: every (rate, preset) the lookup serves exists in the JSON.
            for ntf in ModulatorNtf::ALL {
                if rust_fields(order, bit_rate, ntf).is_some() {
                    assert!(
                        presets.get(ntf.name()).is_some(),
                        "order {order} {rate} {}: lookup returns Some but JSON has no such preset; {REGEN}",
                        ntf.name()
                    );
                }
            }
        }
    }
}
