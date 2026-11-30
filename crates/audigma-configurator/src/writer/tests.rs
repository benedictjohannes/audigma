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

const WITH_PRESETS: &str = r#"schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 96000

[eq]
primary = "off"

# user: my headphones
[eq.presets.hd650]
description = "HD 650"

[[eq.presets.hd650.filters]]
type = "low-shelf"
freq_hz = 105.0
gain_db = 5.5
q = 0.7

# user: spare
[eq.presets.spare]
filters = []
"#;

fn no_comments() -> WriteOptions {
    WriteOptions {
        only_changed: true,
        comment_level: CommentLevel::None,
    }
}

#[test]
fn a_new_file_writes_presets_as_tables_in_the_key_order() {
    let mut draft = Draft::from_toml_str(WITH_PRESETS).unwrap();
    draft
        .set(
            "eq.presets.hd650",
            &serde_json::json!({
                "filters": [
                    { "channels": ["FL"], "q": 2.0, "gain_db": -3.0, "freq_hz": 1000.0, "type": "peaking" },
                    { "freq_hz": 50.0, "type": "notch" },
                ],
                "description": "HD 650",
            }),
        )
        .unwrap();
    let out = render(&draft, None, &no_comments()).unwrap();
    let preset = &out[out.find("[eq.presets.hd650]").expect(&out)..];
    let preset = &preset[..preset.find("[eq.presets.spare]").expect(&out)];
    assert_eq!(
        preset,
        "[eq.presets.hd650]\ndescription = \"HD 650\"\n\n\
         [[eq.presets.hd650.filters]]\ntype = \"peaking\"\nfreq_hz = 1000.0\ngain_db = -3.0\nq = 2.0\nchannels = [\"FL\"]\n\n\
         [[eq.presets.hd650.filters]]\ntype = \"notch\"\nfreq_hz = 50.0\n\n",
        "{out}"
    );
    assert!(out.contains("[eq]\nprimary = \"off\"\n"), "{out}");
    assert!(out.contains("[eq.presets.spare]\nfilters = []\n"), "{out}");
    assert_eq!(verify(&draft, &out).unwrap(), *draft.settings());
}

#[test]
fn editing_one_preset_in_place_leaves_the_others_alone() {
    let mut draft = Draft::from_toml_str(WITH_PRESETS).unwrap();
    let hd650 = serde_json::json!({
        "description": "HD 650",
        "filters": [{ "type": "low-shelf", "freq_hz": 105.0, "gain_db": 4.5, "q": 0.7 }],
    });
    draft.set("eq.presets.hd650", &hd650).unwrap();
    let out = render(&draft, Some(WITH_PRESETS), &no_comments()).unwrap();
    assert_eq!(out, WITH_PRESETS.replace("gain_db = 5.5", "gain_db = 4.5"));

    // Removing a preset removes its tables and keeps the user's lines.
    let mut draft = Draft::from_toml_str(WITH_PRESETS).unwrap();
    draft.unset("eq.presets.spare").unwrap();
    let out = render(&draft, Some(WITH_PRESETS), &no_comments()).unwrap();
    assert!(
        !out.contains("[eq.presets.spare]") && !out.contains("filters = []"),
        "{out}"
    );
    assert!(
        out.contains("# user: spare") && out.contains("# user: my headphones"),
        "{out}"
    );
    assert_eq!(verify(&draft, &out).unwrap(), *draft.settings());
}
