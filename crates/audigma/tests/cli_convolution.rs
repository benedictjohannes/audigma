//! `audigma convert --convolution`: the override, paths relative to the `-c` file, the report and
//! the refusals. WAVs are written with `hound` into temp dirs.

use std::path::Path;
use std::process::{Command, Output};

const CONFIG: &str = r#"schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 44100
sample_format = "s16le"

[offline]
write_report = true

[convolution]
preset = "off"

[convolution.presets.half]
description = "Half level"
file = "ir/half.wav"
"#;

fn write_wav(path: &Path, channels: u16, samples: impl Iterator<Item = f64>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let spec = hound::WavSpec {
        channels,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for s in samples {
        writer.write_sample((s * 32767.0) as i16).unwrap();
    }
    writer.finalize().unwrap();
}

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // A 1 kHz tone, stereo, a little over 0.2 s.
        let tone = (0..8820).flat_map(|i| {
            let s = 0.2 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44100.0).sin();
            [s, s]
        });
        write_wav(&dir.path().join("in.wav"), 2, tone);
        // A mono impulse response of one tap at half amplitude: -6 dB, no preamp needed.
        write_wav(&dir.path().join("ir/half.wav"), 1, std::iter::once(0.5));
        std::fs::write(dir.path().join("config.toml"), CONFIG).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    /// Runs `convert` from a different working directory, so relative IR paths can only
    /// resolve against the config file.
    fn convert(&self, out: &str, extra: &[&str]) -> Output {
        let elsewhere = tempfile::tempdir().unwrap();
        Command::new(env!("CARGO_BIN_EXE_audigma"))
            .current_dir(elsewhere.path())
            .args(["convert", "-i"])
            .arg(self.path("in.wav"))
            .arg("-o")
            .arg(self.path(out))
            .arg("-c")
            .arg(self.path("config.toml"))
            .args(extra)
            .output()
            .unwrap()
    }
}

fn report(out: &Output) -> serde_json::Value {
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    let start = stderr.find('{').expect("a JSON report");
    serde_json::from_str(&stderr[start..]).unwrap()
}

fn rms(path: &Path) -> f64 {
    let samples: Vec<f64> = hound::WavReader::open(path)
        .unwrap()
        .samples::<i16>()
        .map(|s| f64::from(s.unwrap()))
        .collect();
    assert!(!samples.is_empty());
    (samples.iter().map(|s| s * s).sum::<f64>() / samples.len() as f64).sqrt()
}

#[test]
fn the_override_switches_a_preset_on_and_reports_it() {
    let rig = Rig::new();
    let plain = report(&rig.convert("plain.wav", &[]));
    assert!(plain["convolution"].is_null());
    // 44.1 kHz in and out has no cascade: the latency is whatever the input stage costs.
    assert!(plain["latency"]["total_ms"].as_f64().unwrap() >= 0.0);
    assert_eq!(plain["latency"]["convolution_ms"], 0.0);

    let filtered = report(&rig.convert("half.wav", &["--convolution", "half"]));
    let c = &filtered["convolution"];
    assert_eq!(c["preset"], "half");
    assert_eq!(c["description"], "Half level");
    assert_eq!(c["source_rate_hz"], 44_100);
    assert_eq!(c["files"].as_array().unwrap().len(), 1);
    assert!(c["preamp_db"].as_f64().unwrap() <= 0.0);
    assert!(filtered["latency"]["convolution_ms"].as_f64().unwrap() > 0.0);
    assert!(
        filtered["latency"]["total_ms"].as_f64().unwrap()
            > plain["latency"]["total_ms"].as_f64().unwrap()
    );

    // The output is the input at half level (about -6 dB), same length.
    let ratio = rms(&rig.path("half.wav")) / rms(&rig.path("plain.wav"));
    assert!((0.45..0.55).contains(&ratio), "level ratio {ratio}");
    assert_eq!(
        hound::WavReader::open(rig.path("half.wav")).unwrap().len(),
        hound::WavReader::open(rig.path("plain.wav")).unwrap().len()
    );
}

#[test]
fn off_overrides_a_configured_preset() {
    let rig = Rig::new();
    let on = CONFIG.replace("preset = \"off\"", "preset = \"half\"");
    std::fs::write(rig.path("config.toml"), on).unwrap();

    let out = rig.convert("on.wav", &[]);
    assert!(out.status.success());
    // `write_report = true` prints JSON; the filter is active without any flag.
    assert_eq!(report(&out)["convolution"]["preset"], "half");

    let off = report(&rig.convert("off.wav", &["--convolution", "off"]));
    assert!(off["convolution"].is_null());
    let ratio = rms(&rig.path("on.wav")) / rms(&rig.path("off.wav"));
    assert!((0.45..0.55).contains(&ratio), "level ratio {ratio}");
}

#[test]
fn a_bad_ir_or_an_unknown_preset_refuses_before_any_output_is_written() {
    let rig = Rig::new();

    let out = rig.convert("unknown.wav", &["--convolution", "nope"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope"));
    assert!(!rig.path("unknown.wav").exists());

    std::fs::write(rig.path("ir/half.wav"), b"not a wav").unwrap();
    let out = rig.convert("bad.wav", &["--convolution", "half"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("half.wav"));
    assert!(!rig.path("bad.wav").exists());
}

#[test]
fn without_a_config_file_there_is_no_preset_to_select() {
    // Presets live in a config file, so a run without `-c` refuses the override as unknown.
    let rig = Rig::new();
    let out = Command::new(env!("CARGO_BIN_EXE_audigma"))
        .args(["convert", "-i"])
        .arg(rig.path("in.wav"))
        .arg("-o")
        .arg(rig.path("nocfg.wav"))
        .args(["--convolution", "half"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}
