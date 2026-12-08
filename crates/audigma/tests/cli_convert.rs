//! Integration tests for the `audigma` commands (`Design.md §5.3`, `§7`).

use std::fs::File;
use std::io::Write;
use std::process::Command;

#[test]
fn test_cli_presets_subcommand_is_gone() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let output = Command::new(bin)
        .arg("presets")
        .arg("list")
        .output()
        .expect("failed to run audigma presets list");
    assert!(!output.status.success());
}

#[test]
fn test_cli_config_check_and_explain() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let temp_dir = std::env::temp_dir();
    let cfg_path = temp_dir.join("test_audigma_cli_cfg.toml");

    let toml = r#"
schema_version = 1

[target]
format = "dsd"
rate_family = "44100"
dsd_rate = "dsd256"

[resampler]
phase = "minimum"
apodization = "gentle"
"#;
    let mut f = File::create(&cfg_path).unwrap();
    f.write_all(toml.as_bytes()).unwrap();

    // Check
    let output_check = Command::new(bin)
        .arg("config")
        .arg("check")
        .arg("-c")
        .arg(&cfg_path)
        .output()
        .expect("failed to run audigma config check");
    assert!(output_check.status.success());

    // Explain JSON
    let output_explain = Command::new(bin)
        .arg("config")
        .arg("explain")
        .arg("-c")
        .arg(&cfg_path)
        .arg("--input-rate")
        .arg("44100")
        .arg("--json")
        .output()
        .expect("failed to run audigma config explain");
    assert!(output_explain.status.success());
    let explain_json = String::from_utf8_lossy(&output_explain.stdout);
    assert!(explain_json.contains("\"phase\": \"minimum\""));
    assert!(explain_json.contains("\"apodization\": 19000"));
    assert!(explain_json.contains("\"input_rate_hz\": 44100"));

    let _ = std::fs::remove_file(cfg_path);
}

/// `config explain` reports the EQ at the running rate: peak, auto-preamp and a warning for each
/// filter whose corner is clamped (19 845 Hz at 44.1 kHz); `eq` is null with no slot set.
#[test]
fn test_cli_config_explain_reports_the_eq() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("eq.toml");
    let base = r#"
schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 96000

[eq.presets.hd650]
description = "HD 650"

[[eq.presets.hd650.filters]]
type = "low-shelf"
freq_hz = 105
gain_db = 4.0

[[eq.presets.hd650.filters]]
type = "high-shelf"
freq_hz = 19900
gain_db = -2.0
"#;
    let explain = |toml: &str, rate: &str, json: bool| {
        std::fs::write(&cfg_path, toml).unwrap();
        let mut cmd = Command::new(bin);
        cmd.args(["config", "explain", "-c"])
            .arg(&cfg_path)
            .args(["--input-rate", rate]);
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().expect("failed to run audigma config explain");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let selected = base.replace(
        "[eq.presets.hd650]",
        "[eq]\nprimary = \"hd650\"\n\n[eq.presets.hd650]",
    );

    let v: serde_json::Value = serde_json::from_str(&explain(&selected, "44100", true)).unwrap();
    let eq = &v["eq"];
    // 44.1 kHz to 96 kHz: rational SRC after the EQ, which runs at the source rate.
    assert_eq!(eq["running_rate_hz"], 44100, "{v}");
    assert_eq!(eq["primary"], "hd650");
    assert_eq!(eq["overlay"], serde_json::Value::Null);
    let peak = eq["peak_gain_db"].as_f64().unwrap();
    assert!(peak > 3.0 && peak < 4.5, "{eq}");
    assert_eq!(eq["preamp_db"].as_f64().unwrap(), -peak);
    let warnings = eq["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{eq}");
    assert_eq!(warnings[0]["path"], "eq.presets.hd650.filters[1].freq_hz");

    let text = explain(&selected, "44100", false);
    assert!(
        text.contains("EQ:            primary hd650 at 44100 Hz"),
        "{text}"
    );
    assert!(text.contains("auto-preamp -"), "{text}");
    assert!(
        text.contains("warning: `eq.presets.hd650.filters[1].freq_hz`"),
        "{text}"
    );

    // At 48 kHz the corner is below 0.45 × the rate: no warning.
    let v: serde_json::Value = serde_json::from_str(&explain(&selected, "48000", true)).unwrap();
    assert_eq!(v["eq"]["running_rate_hz"], 48000);
    assert_eq!(v["eq"]["warnings"], serde_json::json!([]));

    // Presets without a selected slot: no chain.
    let v: serde_json::Value = serde_json::from_str(&explain(base, "44100", true)).unwrap();
    assert_eq!(v["eq"], serde_json::Value::Null, "{v}");
    assert!(explain(base, "44100", false).contains("EQ:            none"));
}

/// A config whose `hd650` preset has a clamped-corner shelf, a 5 Hz-wide peak and an all-pass.
const LINEAR_EQ_CONFIG: &str = r#"
schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 96000

[eq]
phase = "linear"
primary = "hd650"

[eq.presets.hd650]
description = "HD 650"

[[eq.presets.hd650.filters]]
type = "low-shelf"
freq_hz = 105
gain_db = 4.0

[[eq.presets.hd650.filters]]
type = "high-shelf"
freq_hz = 19900
gain_db = -2.0

[[eq.presets.hd650.filters]]
type = "peaking"
freq_hz = 100
gain_db = 3.0
q = 20

[[eq.presets.hd650.filters]]
type = "all-pass"
freq_hz = 1000
"#;

fn run_config_cmd(sub: &str, cfg: &std::path::Path, extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_audigma"))
        .args(["config", sub, "-c"])
        .arg(cfg)
        .args(extra)
        .output()
        .expect("failed to run audigma config")
}

/// With `phase = "linear"`, `config explain` reports the phase and a warning per narrow-band and
/// all-pass filter, and none for the corner (no clamp in linear mode); `config check` warns too.
/// DEPENDS ON THE ENGINE LINEAR EQ STAGE: `config explain` prepares a pipeline, which builds the
/// linear stage.
#[test]
fn test_cli_config_explain_reports_linear_phase_warnings() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("linear.toml");
    std::fs::write(&cfg, LINEAR_EQ_CONFIG).unwrap();

    let out = run_config_cmd("explain", &cfg, &["--input-rate", "44100", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let eq = &v["eq"];
    assert_eq!(eq["phase"], "linear", "{v}");
    let paths: Vec<_> = eq["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["eq.presets.hd650.filters[2]", "eq.presets.hd650.filters[3]"],
        "{eq}"
    );
    assert!(v["latency"]["eq_ms"].is_f64(), "{v}");

    let out = run_config_cmd("explain", &cfg, &["--input-rate", "44100"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("EQ Phase:      linear"), "{text}");
    assert!(
        text.contains("warning: `eq.presets.hd650.filters[2]`"),
        "{text}"
    );
    assert!(text.contains("no effect"), "{text}");
    assert!(!text.contains("clamped"), "{text}");
    assert!(text.contains("eq "), "{text}");

    let out = run_config_cmd("check", &cfg, &[]);
    assert!(out.status.success(), "{out:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains("warning: `eq.presets.hd650.filters[2]`"),
        "{err}"
    );
    assert!(
        err.contains("warning: `eq.presets.hd650.filters[3]`"),
        "{err}"
    );

    // Minimum phase: the same presets give the corner-clamp warning and no phase caveats.
    std::fs::write(
        &cfg,
        LINEAR_EQ_CONFIG.replace("phase = \"linear\"", "phase = \"minimum\""),
    )
    .unwrap();
    let out = run_config_cmd("explain", &cfg, &["--input-rate", "44100", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["eq"]["phase"], "minimum");
    assert_eq!(v["eq"]["warnings"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["latency"]["eq_ms"], 0.0);
}

/// DEPENDS ON THE ENGINE LINEAR EQ STAGE: `config explain` under `phase = "linear"` reports a
/// non-zero EQ latency that is part of the total.
#[test]
fn test_cli_config_explain_reports_the_linear_eq_latency() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("linear.toml");
    std::fs::write(&cfg, LINEAR_EQ_CONFIG).unwrap();
    let out = run_config_cmd("explain", &cfg, &["--input-rate", "44100", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let l = &v["latency"];
    let eq_ms = l["eq_ms"].as_f64().unwrap();
    assert!(eq_ms > 0.0, "{l}");
    let sum = l["input_ms"].as_f64().unwrap()
        + eq_ms
        + l["convolution_ms"].as_f64().unwrap()
        + l["cascade_ms"].as_f64().unwrap();
    assert!((sum - l["total_ms"].as_f64().unwrap()).abs() < 1e-9, "{l}");
}

#[test]
fn test_cli_config_check_prints_warnings() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let cfg_path = std::env::temp_dir().join("test_audigma_cli_warn_cfg.toml");
    let toml = r#"
schema_version = 1

[output]
backend = "pipewire"

[target]
format = "pcm"
pcm_rate_hz = 192000

[resampler]
drift_correction = "on"
"#;
    File::create(&cfg_path)
        .unwrap()
        .write_all(toml.as_bytes())
        .unwrap();
    let output = Command::new(bin)
        .args(["config", "check", "-c"])
        .arg(&cfg_path)
        .output()
        .expect("failed to run audigma config check");
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("warning:") && stderr.contains("drift_correction"));
    let _ = std::fs::remove_file(cfg_path);
}

/// The output extension is the only container selector: an unknown one is an error, a DSD
/// target cannot go to `.wav`/`.flac`, and the removed `[output] container` key is rejected.
#[test]
fn test_cli_convert_container_comes_from_the_extension() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = std::env::temp_dir();
    let cfg_dsd = dir.join("audigma_test_ext_dsd.toml");
    let cfg_old = dir.join("audigma_test_ext_old_key.toml");
    std::fs::write(
        &cfg_dsd,
        "schema_version = 1\n[target]\nformat = \"dsd\"\nrate_family = \"44100\"\ndsd_rate = \"dsd256\"\n",
    )
    .unwrap();
    std::fs::write(
        &cfg_old,
        "schema_version = 1\n[output]\ncontainer = \"wav\"\n",
    )
    .unwrap();

    let run = |cfg: &std::path::Path, out: &str| {
        let o = Command::new(bin)
            .args(["convert", "-i", "-", "-o", out, "-c"])
            .arg(cfg)
            .output()
            .expect("failed to run audigma convert");
        assert!(!o.status.success(), "{out} must fail");
        String::from_utf8_lossy(&o.stderr).to_string()
    };
    let dir_s = |n: &str| dir.join(n).to_string_lossy().to_string();

    let err = run(&cfg_dsd, &dir_s("audigma_test_ext.bin"));
    assert!(err.contains("cannot tell the output container"), "{err}");
    let err = run(&cfg_dsd, &dir_s("audigma_test_ext.wav"));
    assert!(
        err.contains("target.format") && err.contains(".wav"),
        "{err}"
    );
    let err = run(&cfg_dsd, &dir_s("audigma_test_ext.flac"));
    assert!(
        err.contains("target.format") && err.contains(".flac"),
        "{err}"
    );
    let err = run(&cfg_old, &dir_s("audigma_test_ext.wav"));
    assert!(err.contains("container"), "{err}");
    // Writing a header container to stdout is not possible: `-o -` is a raw stream.
    let err = run(&cfg_dsd, "-");
    assert!(err.contains("error"), "{err}");

    let _ = std::fs::remove_file(cfg_dsd);
    let _ = std::fs::remove_file(cfg_old);
}

#[test]
fn test_cli_convert_synthetic_wav_to_dsf_and_ffprobe_verify() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let temp_dir = std::env::temp_dir();
    let in_wav_path = temp_dir.join("audigma_test_in.wav");
    let out_dsf_path = temp_dir.join("audigma_test_out.dsf");
    let out_flac_path = temp_dir.join("audigma_test_out.flac");

    // 1. Generate clean 44.1 kHz 16-bit stereo WAV with 1 second of audio
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&in_wav_path, spec).unwrap();
    for i in 0..44100 {
        let t = i as f64 / 44100.0;
        let s = (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 32767.0) as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    // 2. Convert to DSF
    let conv_dsf = Command::new(bin)
        .arg("convert")
        .arg("-i")
        .arg(&in_wav_path)
        .arg("-o")
        .arg(&out_dsf_path)
        .output()
        .expect("failed to run audigma convert to dsf");
    assert!(
        conv_dsf.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&conv_dsf.stderr)
    );

    // Verify DSF with ffprobe
    let probe_dsf = Command::new("ffprobe")
        .arg("-v")
        .arg("error")
        .arg("-show_entries")
        .arg("stream=codec_name,sample_rate,channels")
        .arg("-of")
        .arg("json")
        .arg(&out_dsf_path)
        .output()
        .expect("failed to run ffprobe on dsf");
    assert!(probe_dsf.status.success());
    let probe_dsf_str = String::from_utf8_lossy(&probe_dsf.stdout);
    assert!(probe_dsf_str.contains("dsd_lsbf") || probe_dsf_str.contains("dsd"));
    assert!(probe_dsf_str.contains("\"channels\": 2"));

    // 3. Convert to FLAC
    let conv_flac = Command::new(bin)
        .arg("convert")
        .arg("-i")
        .arg(&in_wav_path)
        .arg("-o")
        .arg(&out_flac_path)
        .output()
        .expect("failed to run audigma convert to flac");
    assert!(
        conv_flac.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&conv_flac.stderr)
    );

    // Verify FLAC with ffprobe
    let probe_flac = Command::new("ffprobe")
        .arg("-v")
        .arg("error")
        .arg("-show_entries")
        .arg("stream=codec_name,sample_rate,channels")
        .arg("-of")
        .arg("json")
        .arg(&out_flac_path)
        .output()
        .expect("failed to run ffprobe on flac");
    assert!(probe_flac.status.success());
    let probe_flac_str = String::from_utf8_lossy(&probe_flac.stdout);
    assert!(probe_flac_str.contains("\"codec_name\": \"flac\""));
    assert!(probe_flac_str.contains("\"channels\": 2"));

    let _ = std::fs::remove_file(in_wav_path);
    let _ = std::fs::remove_file(out_dsf_path);
    let _ = std::fs::remove_file(out_flac_path);
}

#[test]
fn test_cli_convert_respects_config_write_report() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let temp_dir = std::env::temp_dir();
    let in_wav_path = temp_dir.join("audigma_test_in_report.wav");
    let out_wav_path = temp_dir.join("audigma_test_out_report.wav");
    let cfg_path = temp_dir.join("audigma_test_report.toml");

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&in_wav_path, spec).unwrap();
    for i in 0..4410 {
        let t = i as f64 / 44100.0;
        let s = (0.2 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 32767.0) as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    let toml = r#"
schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 44100
sample_format = "s16le"


[offline]
write_report = true
"#;
    std::fs::write(&cfg_path, toml).unwrap();

    let output = Command::new(bin)
        .arg("convert")
        .arg("-i")
        .arg(&in_wav_path)
        .arg("-o")
        .arg(&out_wav_path)
        .arg("-c")
        .arg(&cfg_path)
        .output()
        .expect("failed to run audigma convert");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Should be valid JSON with total_input_frames
    assert!(stderr.contains("\"total_input_frames\": 4410"));
    assert!(stderr.contains("\"applied_gain_db\":"));

    let _ = std::fs::remove_file(in_wav_path);
    let _ = std::fs::remove_file(out_wav_path);
    let _ = std::fs::remove_file(cfg_path);
}

/// FLAC output writes the documented default `s32le` as 32 bit (no silent narrowing), and an
/// explicit `s16le` as 16 bit.
#[test]
fn test_cli_convert_flac_bit_depth_follows_sample_format() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = std::env::temp_dir();
    let in_wav = dir.join("audigma_test_in_flac_depth.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&in_wav, spec).unwrap();
    for i in 0..4410 {
        let t = i as f64 / 44100.0;
        let s = (0.3 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin() * 32767.0) as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    for (name, sample_format, expected_bits) in [
        ("default", None, "32"),
        ("s24le", Some("s24le"), "24"),
        ("s16le", Some("s16le"), "16"),
    ] {
        let out_flac = dir.join(format!("audigma_test_out_flac_depth_{name}.flac"));
        let cfg = dir.join(format!("audigma_test_flac_depth_{name}.toml"));
        let format_line = sample_format
            .map(|f| format!("sample_format = \"{f}\"\n"))
            .unwrap_or_default();
        std::fs::write(
            &cfg,
            format!(
                "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 44100\n{format_line}"
            ),
        )
        .unwrap();

        let conv = Command::new(bin)
            .arg("convert")
            .arg("-i")
            .arg(&in_wav)
            .arg("-o")
            .arg(&out_flac)
            .arg("-c")
            .arg(&cfg)
            .output()
            .expect("failed to run audigma convert");
        assert!(
            conv.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&conv.stderr)
        );

        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=bits_per_raw_sample",
                "-of",
                "csv=p=0",
            ])
            .arg(&out_flac)
            .output()
            .expect("failed to run ffprobe");
        assert!(probe.status.success(), "{name}: ffprobe failed");
        assert_eq!(
            String::from_utf8_lossy(&probe.stdout).trim(),
            expected_bits,
            "{name}"
        );
        let _ = std::fs::remove_file(out_flac);
        let _ = std::fs::remove_file(cfg);
    }
    let _ = std::fs::remove_file(in_wav);
}

/// The EQ preset of the convert tests: a low-shelf boost and a peaking cut on both channels, and a
/// high-shelf boost on `FR` only. Single-pass gain, so the EQ is the only difference between a
/// conversion with the preset and one with `--eq off`; 44.1 kHz in, 88.2 kHz `f64` out (an
/// integer interpolation after the EQ, which runs at the source rate).
const EQ_CONFIG: &str = r#"
schema_version = 1

[target]
format = "pcm"
pcm_rate_hz = 88200
sample_format = "f64"

[gain]
peak_analysis = "single-pass"

[eq]
primary = "proof"

[eq.presets.proof]
description = "boost, cut and an FR-only shelf"

[[eq.presets.proof.filters]]
type = "low-shelf"
freq_hz = 120
gain_db = 5.0

[[eq.presets.proof.filters]]
type = "peaking"
freq_hz = 3000
q = 2.0
gain_db = -6.0

[[eq.presets.proof.filters]]
type = "high-shelf"
freq_hz = 8000
gain_db = 3.0
channels = ["FR"]
"#;

/// Runs `audigma convert` with `args` and returns (success, stderr).
fn convert(args: &[&std::ffi::OsStr]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_audigma"))
        .arg("convert")
        .args(args)
        .output()
        .expect("failed to run audigma convert");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `|DTFT|` of `x` at `f_hz` (sample rate `fs`), with a phasor renormalised every 4096 samples.
fn dtft_magnitude(x: &[f64], f_hz: f64, fs: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * f_hz / fs;
    let (step_im, step_re) = (-w).sin_cos();
    let (mut acc_re, mut acc_im) = (0.0, 0.0);
    for (block, chunk) in x.chunks(4096).enumerate() {
        let (mut im, mut re) = (-w * (block * 4096) as f64).sin_cos();
        for &v in chunk {
            acc_re += v * re;
            acc_im += v * im;
            (re, im) = (re * step_re - im * step_im, re * step_im + im * step_re);
        }
    }
    acc_re.hypot(acc_im)
}

/// `convert` of an impulse with a preset matches the library's realised EQ (Stage A reference).
///
/// Method: the same stereo impulse (0.5 at frame 1000 of 65 536, 44.1 kHz s16 WAV) is converted
/// twice to raw `f64` at 88.2 kHz, once with the preset and once with `--eq off`. Everything else
/// in the chain (DC blocker, the 2x interpolation cascade, gain) is linear and identical in both
/// runs, and an integer interpolation keeps `Y(f) = H_chain(f) X(f)` exactly in band, so the ratio
/// of the two output spectra is the EQ alone. It is evaluated per channel (DTFT of the whole
/// record) at 120 log-spaced frequencies from 20 Hz to 20 kHz and compared with
/// `CompiledEq::magnitude` (preamp included) of the same preset compiled from the same config at
/// the running rate the JSON report names (44.1 kHz) with the auto-preamp, i.e. the chain
/// `OfflinePipeline` runs.
///
/// Tolerance: 1e-9 dB. The output is `f64` with no dither, so only rounding and the truncated
/// tails of both records (the DC blocker's 159 ms time constant leaves ~1e-8 of the impulse after
/// 1.5 s, in both records alike) separate the two; the worst deviation measured was 1.6e-13 dB.
#[test]
fn test_cli_convert_impulse_with_eq_matches_compiled_eq() {
    use audigma_dsp::PreampMode;
    use audigma_dsp::rates::PcmRateHz;

    const FRAMES: u32 = 65_536;
    const TOL_DB: f64 = 1e-9;
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("eq.toml");
    let input = dir.path().join("impulse.wav");
    std::fs::write(&cfg, EQ_CONFIG).unwrap();
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&input, spec).unwrap();
    for i in 0..FRAMES {
        let s: i16 = if i == 1000 { 16384 } else { 0 };
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    let run = |name: &str, extra: &[&str]| {
        let out = dir.path().join(name);
        let mut args: Vec<&std::ffi::OsStr> = vec![
            "-i".as_ref(),
            input.as_os_str(),
            "-o".as_ref(),
            out.as_os_str(),
            "-c".as_ref(),
            cfg.as_os_str(),
            "--json".as_ref(),
        ];
        args.extend(extra.iter().map(std::ffi::OsStr::new));
        let (ok, stderr) = convert(&args);
        assert!(ok, "{stderr}");
        let report: serde_json::Value = serde_json::from_str(&stderr).unwrap();
        let raw = std::fs::read(&out).unwrap();
        let samples: Vec<f64> = raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| f64::from_le_bytes(*b))
            .collect();
        let channels: [Vec<f64>; 2] =
            std::array::from_fn(|ch| samples.iter().skip(ch).step_by(2).copied().collect());
        (report, channels)
    };
    let (with_eq, eq_out) = run("eq.raw", &[]);
    let (without, ref_out) = run("ref.raw", &["--eq", "off"]);
    assert_eq!(without["eq"], serde_json::Value::Null, "{without}");
    let eq = &with_eq["eq"];
    assert_eq!(eq["primary"], "proof", "{with_eq}");
    assert_eq!(eq["running_rate_hz"], 44100, "{with_eq}");
    assert_eq!(with_eq["overload_count"], 0);

    let settings = audigma_settings::Settings::from_toml_str(EQ_CONFIG).unwrap();
    let chain = settings
        .compile_eq(
            &audigma_engine::OFFLINE_CHANNEL_POSITIONS,
            PcmRateHz::new(44100).unwrap(),
            PreampMode::Auto,
        )
        .unwrap()
        .expect("the preset compiles to a chain");
    assert_eq!(eq["preamp_db"].as_f64().unwrap(), chain.preamp_db());

    let fs = 88_200.0;
    let mut worst = 0.0f64;
    for ch in 0..2 {
        for i in 0..120 {
            let f = 20.0 * 1000.0f64.powf(i as f64 / 119.0);
            let measured = dtft_magnitude(&eq_out[ch], f, fs) / dtft_magnitude(&ref_out[ch], f, fs);
            let dev = (20.0 * measured.log10() - 20.0 * chain.magnitude(ch, f).log10()).abs();
            assert!(dev <= TOL_DB, "channel {ch} at {f:.1} Hz: {dev:e} dB");
            worst = worst.max(dev);
        }
    }
    println!("worst |measured - CompiledEq::magnitude|: {worst:e} dB");
    // The FR-only shelf runs on FR only: the channels agree at 100 Hz, and at 16 kHz FR is close
    // to the shelf's +3 dB plateau (2.8 dB at twice the 8 kHz corner) above FL.
    let fr_minus_fl = |f: f64| {
        let db = |x: &[f64], y: &[f64]| {
            20.0 * (dtft_magnitude(x, f, fs) / dtft_magnitude(y, f, fs)).log10()
        };
        db(&eq_out[1], &ref_out[1]) - db(&eq_out[0], &ref_out[0])
    };
    assert!(fr_minus_fl(100.0).abs() < 0.01, "{}", fr_minus_fl(100.0));
    let shelf = fr_minus_fl(16_000.0);
    assert!(shelf > 2.5 && shelf < 3.0, "FR shelf at 16 kHz: {shelf} dB");
}

/// `--eq` / `--eq-overlay` are validated before any file is opened or created: an unknown preset
/// and a `channels` token offline cannot run (only `FL`/`FR`) fail with their key path while the
/// input does not even exist, and no output is created.
#[test]
fn test_cli_convert_eq_flags_are_checked_before_any_file() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("eq.toml");
    let missing = dir.path().join("missing.wav");
    let out = dir.path().join("out.wav");
    let fails = |toml: &str, extra: &[&str]| {
        std::fs::write(&cfg, toml).unwrap();
        let mut args: Vec<&std::ffi::OsStr> = vec![
            "-i".as_ref(),
            missing.as_os_str(),
            "-o".as_ref(),
            out.as_os_str(),
            "-c".as_ref(),
            cfg.as_os_str(),
        ];
        args.extend(extra.iter().map(std::ffi::OsStr::new));
        let (ok, stderr) = convert(&args);
        assert!(!ok, "{extra:?} must fail");
        assert!(!out.exists(), "{extra:?} created the output");
        stderr
    };

    let err = fails(EQ_CONFIG, &["--eq", "nosuch"]);
    assert!(
        err.contains("`eq.primary`") && err.contains("unknown preset `nosuch`"),
        "{err}"
    );
    let err = fails(EQ_CONFIG, &["--eq-overlay", "nosuch"]);
    assert!(err.contains("`eq.overlay`"), "{err}");

    // `FC` is a valid input position, so the config is valid; offline runs `FL`/`FR` only.
    let center = EQ_CONFIG.replace("channels = [\"FR\"]", "channels = [\"FC\"]")
        + "\n[input]\nchannel_positions = [\"FL\", \"FR\", \"FC\"]\n";
    let err = fails(&center, &["--eq", "proof"]);
    assert!(
        err.contains("`eq.presets.proof.filters[2].channels`") && err.contains("`FC`"),
        "{err}"
    );
    // Off in the primary slot: the bad preset is no longer selected, so only the missing input fails.
    let err = fails(&center, &["--eq", "off"]);
    assert!(!err.contains("eq."), "{err}");

    let help = Command::new(env!("CARGO_BIN_EXE_audigma"))
        .args(["convert", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(
        help.contains("--eq <PRESET|off>") && help.contains("--eq-overlay <PRESET|off>"),
        "{help}"
    );
}

/// Runs `config explain` on `toml` and returns stdout.
fn explain_config(toml: &str, json: bool) -> String {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("loudness.toml");
    std::fs::write(&cfg, toml).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_audigma"));
    cmd.args(["config", "explain", "-c"])
        .arg(&cfg)
        .args(["--input-rate", "44100"]);
    if json {
        cmd.arg("--json");
    }
    let out = cmd.output().expect("failed to run audigma config explain");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn loudness_config(volume_control: &str, extra: &str) -> String {
    format!(
        "schema_version = 1\n\n[output]\nvolume_control = \"{volume_control}\"\n\n\
         [target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n\n[loudness]\nenabled = true\n{extra}"
    )
}

/// `config explain` reports `Loudness: off` and `{"enabled": false}` with the section off.
#[test]
fn test_cli_config_explain_reports_loudness_off() {
    let base = "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n";
    assert!(explain_config(base, false).contains("Loudness:      off"));
    let v: serde_json::Value = serde_json::from_str(&explain_config(base, true)).unwrap();
    assert_eq!(v["loudness"], serde_json::json!({"enabled": false}));
}

/// Software and `none` modes resolve a percent reference on the software curve (-60 dB floor);
/// the peak boost grows as the level falls and stays within the curve's maximum.
#[test]
fn test_cli_config_explain_reports_loudness_software_and_none() {
    for mode in ["software", "none"] {
        let toml = loudness_config(mode, "strength = \"50%\"\n");
        let v: serde_json::Value = serde_json::from_str(&explain_config(&toml, true)).unwrap();
        let l = &v["loudness"];
        assert_eq!(l["enabled"], true, "{mode}: {l}");
        assert_eq!(l["reference_volume"], "70%");
        assert_eq!(l["reference_db_basis"], "software volume curve");
        let ref_db = l["reference_db"].as_f64().unwrap();
        assert!((ref_db - audigma_dsp::alsamixer_percentage_to_db(70.0, -60.0)).abs() < 1e-9);
        assert_eq!(l["strength_percent"], 50.0);
        assert_eq!(l["max_boost_db"], audigma_dsp::loudness::MAX_BOOST_DB);
        let peaks = l["peak_boost_db"].as_array().unwrap();
        assert_eq!(peaks.len(), 4);
        let boosts: Vec<f64> = peaks
            .iter()
            .map(|p| p["peak_boost_db"].as_f64().unwrap())
            .collect();
        assert!(boosts.windows(2).all(|w| w[1] >= w[0]), "{boosts:?}");
        assert!(boosts[0] > 0.0 && boosts[3] <= audigma_dsp::loudness::MAX_BOOST_DB + 0.2);

        let text = explain_config(&toml, false);
        assert!(text.contains("Loudness:      on, strength 50%"), "{text}");
        assert!(text.contains("Loudness Ref:  70% = "), "{text}");
        assert!(text.contains("(software volume curve)"), "{text}");
        assert!(text.contains("dB at 10 dB below"), "{text}");
        assert!(text.contains("dB at 40 dB below"), "{text}");
    }
}

/// Hardware mode: a percent reference depends on the DAC's mixer range at runtime, so the dB is an
/// example for a -50 dB mixer; a dB reference is shown as given.
#[test]
fn test_cli_config_explain_reports_loudness_hardware() {
    let toml = loudness_config("hardware", "max_boost_db = 12\n");
    let v: serde_json::Value = serde_json::from_str(&explain_config(&toml, true)).unwrap();
    let l = &v["loudness"];
    let ref_db = l["reference_db"].as_f64().unwrap();
    assert!((ref_db - audigma_dsp::alsamixer_percentage_to_db(70.0, -50.0)).abs() < 1e-9);
    assert!(
        l["reference_db_basis"]
            .as_str()
            .unwrap()
            .contains("-50 dB mixer")
    );
    assert_eq!(l["max_boost_db"], 12.0);
    assert_eq!(l["curve_max_boost_db"], audigma_dsp::loudness::MAX_BOOST_DB);
    for p in l["peak_boost_db"].as_array().unwrap() {
        assert!(p["peak_boost_db"].as_f64().unwrap() <= 12.2, "{l}");
    }
    let text = explain_config(&toml, false);
    assert!(text.contains("example for a -50 dB mixer range"), "{text}");

    let toml = loudness_config("hardware", "reference_volume = -18\n");
    let v: serde_json::Value = serde_json::from_str(&explain_config(&toml, true)).unwrap();
    assert_eq!(v["loudness"]["reference_db"], -18.0);
    assert_eq!(v["loudness"]["reference_db_basis"], "as given");
    assert!(explain_config(&toml, false).contains("Loudness Ref:  -18 dB = -18.00 dB (as given)"));
}

/// `convert` has no listening volume: it never applies loudness and says so.
#[test]
fn test_cli_convert_reports_loudness_not_applied() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let in_wav = dir.path().join("in.wav");
    let out_wav = dir.path().join("out.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&in_wav, spec).unwrap();
    for i in 0..4410 {
        let s = (0.2 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44100.0).sin() * 32767.0)
            as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(s).unwrap();
    }
    writer.finalize().unwrap();

    let run = |toml: &str| {
        let cfg = dir.path().join("c.toml");
        std::fs::write(&cfg, toml).unwrap();
        let out = Command::new(bin)
            .args(["convert", "-i"])
            .arg(&in_wav)
            .arg("-o")
            .arg(&out_wav)
            .arg("-c")
            .arg(&cfg)
            .output()
            .expect("failed to run audigma convert");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let base = "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 44100\nsample_format = \"s16le\"\n";
    let on = format!("{base}\n[loudness]\nenabled = true\n");

    let text = run(&on);
    assert!(
        text.contains("Loudness:      not applied (no listening volume offline)"),
        "{text}"
    );
    assert!(!run(base).contains("Loudness:"));

    let json = run(&format!("{on}\n[offline]\nwrite_report = true\n"));
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        v["loudness"],
        serde_json::json!({"enabled": true, "applied": false})
    );
}

/// `config explain` reports `Crossfeed: off` and `{"enabled": false}` with the section off, and
/// the resolved variant, parameters (marking defaults) and preamp with it on.
#[test]
fn test_cli_config_explain_reports_crossfeed() {
    let base = "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n";
    assert!(explain_config(base, false).contains("Crossfeed:     off"));
    let v: serde_json::Value = serde_json::from_str(&explain_config(base, true)).unwrap();
    assert_eq!(v["crossfeed"], serde_json::json!({"enabled": false}));

    let on = format!("{base}\n[crossfeed]\nenabled = true\nvariant = \"meier\"\nfeed_db = 8\n");
    let v: serde_json::Value = serde_json::from_str(&explain_config(&on, true)).unwrap();
    let c = &v["crossfeed"];
    assert_eq!(c["enabled"], true);
    assert_eq!(c["variant"], "meier");
    assert_eq!(c["cutoff_hz"], 650.0);
    assert_eq!(c["cutoff_is_default"], true);
    assert_eq!(c["feed_db"], 8.0);
    assert_eq!(c["feed_is_default"], false);
    assert_eq!(c["running_rate_hz"], 44100);
    let expected = audigma_dsp::Crossfeed::realise(
        &audigma_dsp::CrossfeedParams::meier(650.0, 8.0),
        audigma_dsp::PcmRateHz::PCM_44100,
    )
    .preamp_db();
    assert!(
        (c["preamp_db"].as_f64().unwrap() - expected).abs() < 1e-12,
        "{c}"
    );
    assert!(expected < 0.0);

    let text = explain_config(&on, false);
    assert!(
        text.contains("Crossfeed:     Meier, cutoff 650 Hz (default), feed 8 dB, preamp -"),
        "{text}"
    );
    assert!(text.contains(" dB at 44100 Hz"), "{text}");
}

/// `config check` refuses out-of-range crossfeed values and a non-stereo input with the stage on.
#[test]
fn test_cli_config_check_validates_crossfeed() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let base = "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n";
    for (body, needle) in [
        ("[crossfeed]\ncutoff_hz = 100\n", "cutoff_hz"),
        ("[crossfeed]\nfeed_db = 20\n", "feed_db"),
        (
            "[input]\nchannels = 6\n[crossfeed]\nenabled = true\n",
            "stereo",
        ),
    ] {
        let cfg = dir.path().join("c.toml");
        // `[input]` must precede `[target]` only by convention; TOML tables are unordered.
        std::fs::write(&cfg, format!("{base}\n{body}")).unwrap();
        let out = Command::new(bin)
            .args(["config", "check", "-c"])
            .arg(&cfg)
            .output()
            .expect("failed to run audigma config check");
        assert!(!out.status.success(), "{body}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains(needle), "{body}: {text}");
    }
}

/// `convert --crossfeed`: the left-only input reaches the right channel, `off` leaves it silent,
/// and the summary and JSON report the stage.
#[test]
fn test_cli_convert_crossfeed_changes_the_output() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let in_wav = dir.path().join("in.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 44100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&in_wav, spec).unwrap();
    for i in 0..8820 {
        let s = (0.2 * (2.0 * std::f64::consts::PI * 300.0 * i as f64 / 44100.0).sin() * 32767.0)
            as i16;
        writer.write_sample(s).unwrap();
        writer.write_sample(0i16).unwrap();
    }
    writer.finalize().unwrap();

    let cfg = dir.path().join("c.toml");
    std::fs::write(
        &cfg,
        "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 44100\nsample_format = \"s16le\"\n\n[offline]\nwrite_report = true\n",
    )
    .unwrap();
    // `(right channel peak, stderr)` of a conversion with `flag`.
    let run = |flag: &[&str]| {
        let out_wav = dir.path().join("out.wav");
        let out = Command::new(bin)
            .args(["convert", "-i"])
            .arg(&in_wav)
            .arg("-o")
            .arg(&out_wav)
            .arg("-c")
            .arg(&cfg)
            .args(flag)
            .output()
            .expect("failed to run audigma convert");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let samples: Vec<i16> = hound::WavReader::open(&out_wav)
            .unwrap()
            .into_samples::<i16>()
            .map(Result::unwrap)
            .collect();
        let right_peak = samples
            .chunks(2)
            .map(|f| i32::from(f[1]).abs())
            .max()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out.stderr).expect("the JSON report");
        (right_peak, json)
    };

    let (off_peak, off) = run(&[]);
    assert_eq!(off_peak, 0, "no crossfeed: the right channel stays silent");
    assert_eq!(off["crossfeed"], serde_json::json!({"enabled": false}));
    let (explicit_off, _) = run(&["--crossfeed", "off"]);
    assert_eq!(explicit_off, 0);

    let mut peaks = Vec::new();
    for (flag, variant) in [("on", "bauer"), ("bauer", "bauer"), ("meier", "meier")] {
        let (peak, report) = run(&["--crossfeed", flag]);
        assert!(
            peak > 100,
            "{flag}: crossfeed reaches the right channel ({peak})"
        );
        let c = &report["crossfeed"];
        assert_eq!(c["enabled"], true, "{flag}");
        assert_eq!(c["variant"], variant, "{flag}");
        assert!(c["preamp_db"].as_f64().unwrap() < 0.0, "{flag}: {c}");
        assert_eq!(c["running_rate_hz"], 44100);
        peaks.push(peak);
    }
    assert_eq!(peaks[0], peaks[1], "`on` is the configured variant: Bauer");
    assert_ne!(peaks[1], peaks[2], "the variants differ");

    // The configured variant is what `on` uses.
    std::fs::write(
        &cfg,
        "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 44100\nsample_format = \"s16le\"\n\n[crossfeed]\nvariant = \"meier\"\n",
    )
    .unwrap();
    let out_wav = dir.path().join("out.wav");
    let out = Command::new(bin)
        .args(["convert", "-i"])
        .arg(&in_wav)
        .arg("-o")
        .arg(&out_wav)
        .arg("-c")
        .arg(&cfg)
        .args(["--crossfeed", "on"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        text.contains(
            "  Crossfeed:     Meier, cutoff 650 Hz (default), feed 10 dB (default), preamp -"
        ),
        "{text}"
    );
}
