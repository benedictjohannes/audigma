//! Table-valued keys through the real `set_key` / `remove_key` path.

use super::*;

const PATH: &str = "eq.presets.hd650";

fn preset(gain_db: f64) -> toml::Value {
    let text = format!(
        r#"description = "HD 650"
[[filters]]
type = "peaking"
freq_hz = 1000.0
gain_db = {gain_db:?}
q = 1.0
channels = ["FL"]
[[filters]]
type = "peaking"
freq_hz = 200.0
gain_db = 2.0
q = 0.7
channels = []
"#
    );
    toml::Value::Table(text.parse().unwrap())
}

const EXISTING: &str = "\
schema_version = 1

# user: before
[target]
format = \"pcm\"

[eq.presets]
# user: above the preset
hd650 = { description = \"old\", filters = [] }

# user: after
[runtime]
dsp_threads = 2
";

fn parse(text: &str) -> toml::Table {
    text.parse().unwrap()
}

fn saved(text: &str, v: &toml::Value) -> String {
    let mut doc: DocumentMut = text.parse().unwrap();
    set_key(&mut doc, PATH, v);
    doc.to_string()
}

#[test]
fn table_value_is_written_as_headers() {
    let v = preset(-3.0);
    let out = saved(EXISTING, &v);
    assert!(out.contains("[eq.presets.hd650]\n"), "{out}");
    assert_eq!(
        out.matches("[[eq.presets.hd650.filters]]").count(),
        2,
        "{out}"
    );
    assert!(!out.contains("hd650 ="), "{out}");
    assert!(out.contains("channels = [\"FL\"]") && out.contains("channels = []"));
    for c in [
        "# user: before",
        "# user: above the preset",
        "# user: after",
    ] {
        assert!(out.contains(c), "{c} lost:\n{out}");
    }
    let above = out.find("# user: above the preset").unwrap();
    assert!(above < out.find("[eq.presets.hd650]").unwrap());
    // The comment stays directly above the header.
    assert!(
        out.contains("# user: above the preset\n[eq.presets.hd650]\n"),
        "{out}"
    );
    // Scalars come before sub-tables.
    assert!(out.find("description").unwrap() < out.find("[[eq.presets.hd650.filters]]").unwrap());
    assert!(out.find("[[eq.presets.hd650.filters]]").unwrap() < out.find("# user: after").unwrap());
    let back = parse(&out);
    assert_eq!(lookup(&back, PATH), Some(&v));
    assert_eq!(back["runtime"]["dsp_threads"].as_integer(), Some(2));
}

#[test]
fn resaving_the_same_value_changes_nothing() {
    let v = preset(-3.0);
    let once = saved(EXISTING, &v);
    assert_eq!(saved(&once, &v), once);
}

#[test]
fn changing_one_gain_rewrites_only_that() {
    let once = saved(EXISTING, &preset(-3.0));
    let twice = saved(&once, &preset(-4.5));
    assert_eq!(twice, once.replace("gain_db = -3.0", "gain_db = -4.5"));
    assert!(twice.contains("# user: above the preset") && twice.contains("# user: after"));
}

#[test]
fn removing_the_key_removes_the_block() {
    let once = saved(EXISTING, &preset(-3.0));
    let mut doc: DocumentMut = once.parse().unwrap();
    assert!(remove_key(&mut doc, PATH));
    let out = doc.to_string();
    assert!(!out.contains("hd650") && !out.contains("filters"), "{out}");
    for c in [
        "# user: before",
        "# user: above the preset",
        "# user: after",
    ] {
        assert!(out.contains(c), "{c} lost:\n{out}");
    }
    assert!(
        parse(&out)
            .get("eq")
            .is_none_or(|e| e["presets"].get("hd650").is_none())
    );
}
