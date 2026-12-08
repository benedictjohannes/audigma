//! Integration tests for `audigma play` CLI command (`Design.md §7`).

use std::process::Command;

#[test]
fn test_cli_play_help() {
    let bin = env!("CARGO_BIN_EXE_audigma");

    let output = Command::new(bin)
        .arg("play")
        .arg("--help")
        .output()
        .expect("failed to run audigma play --help");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--input"));
    assert!(stdout.contains("--device"));
    assert!(!stdout.contains("--preset"));
    assert!(stdout.contains("--volume"));
    assert!(stdout.contains("--override"));
    assert!(stdout.contains("--config"));
}

#[test]
fn test_cli_play_missing_file_errors() {
    let bin = env!("CARGO_BIN_EXE_audigma");

    let output = Command::new(bin)
        .arg("play")
        .arg("-i")
        .arg("non_existent_file.wav")
        .output()
        .expect("failed to run audigma play");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("audigma error:"));
}

#[test]
fn test_cli_play_invalid_override_syntax() {
    let bin = env!("CARGO_BIN_EXE_audigma");

    let output = Command::new(bin)
        .arg("play")
        .arg("-i")
        .arg("test.wav")
        .arg("-O")
        .arg("invalid_override_format")
        .output()
        .expect("failed to run audigma play");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid override syntax"));
}

#[test]
fn test_cli_play_valid_override_parsed() {
    let bin = env!("CARGO_BIN_EXE_audigma");

    // With non-existent file, it parses overrides first and fails at input open
    let output = Command::new(bin)
        .arg("play")
        .arg("-i")
        .arg("non_existent_file.wav")
        .arg("-O")
        .arg("output.transport=dop")
        .arg("-O")
        .arg("output.buffer_ms=25")
        .output()
        .expect("failed to run audigma play");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Overrides succeeded, failure occurred at input file
    assert!(stderr.contains("audigma error:"));
    assert!(!stderr.contains("invalid override syntax"));
}

#[test]
fn test_cli_play_volume_accepts_db_and_percent_syntax() {
    let bin = env!("CARGO_BIN_EXE_audigma");

    // Same syntax as `audigma set volume`: dB, dB suffix, and percentage.
    for vol in ["-6", "-6dB", "80%"] {
        let output = Command::new(bin)
            .arg("play")
            .arg("-i")
            .arg("non_existent_file.wav")
            .arg("-d")
            .arg("hw:CARD=Test,DEV=0")
            .arg("-v")
            .arg(vol)
            .output()
            .expect("failed to run audigma play");

        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("failed to open input file"),
            "-v {vol} should parse and reach input open, got: {stderr}"
        );
    }
}

#[test]
fn test_cli_play_volume_rejects_out_of_range_db() {
    let bin = env!("CARGO_BIN_EXE_audigma");

    for vol in ["80", "12.1"] {
        let output = Command::new(bin)
            .arg("play")
            .arg("-i")
            .arg("non_existent_file.wav")
            .arg("-v")
            .arg(vol)
            .output()
            .expect("failed to run audigma play");

        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("outside the supported range"),
            "-v {vol} should be rejected, got: {stderr}"
        );
    }
}

/// `--eq` is checked before the input or a device is opened: an unknown preset fails with its key
/// path although the input does not exist; `--eq off` passes the check and fails at the input.
#[test]
fn test_cli_play_eq_flag_is_checked_before_the_input() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("eq.toml");
    std::fs::write(
        &cfg,
        "schema_version = 1\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n[eq.presets.warm]\n[[eq.presets.warm.filters]]\ntype = \"low-shelf\"\nfreq_hz = 100\ngain_db = 3.0\n",
    )
    .unwrap();
    let play = |eq: &str| {
        let out = Command::new(bin)
            .args(["play", "-i", "non_existent_file.wav", "-d", "hw:0", "-c"])
            .arg(&cfg)
            .args(["--eq", eq])
            .output()
            .expect("failed to run audigma play");
        assert!(!out.status.success());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = play("nosuch");
    assert!(
        err.contains("`eq.primary`") && err.contains("unknown preset `nosuch`"),
        "{err}"
    );
    let err = play("off");
    assert!(!err.contains("eq."), "{err}");

    let help = Command::new(bin).args(["play", "--help"]).output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("--eq <PRESET|off>"), "{help}");
}

/// `play` accepts a `[loudness]` section (and `-O` overrides of it) and reaches input open.
#[test]
fn test_cli_play_accepts_loudness_config() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("loudness.toml");
    std::fs::write(
        &cfg,
        "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n\n[loudness]\nenabled = true\nreference_volume = \"70%\"\n",
    )
    .unwrap();

    for extra in [
        &[][..],
        &["-v", "30%"][..],
        &["-O", "loudness.strength=\"50%\""][..],
    ] {
        let output = Command::new(bin)
            .args([
                "play",
                "-i",
                "non_existent_file.wav",
                "-d",
                "hw:CARD=Test,DEV=0",
                "-c",
            ])
            .arg(&cfg)
            .args(extra)
            .output()
            .expect("failed to run audigma play");
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("failed to open input file"),
            "{extra:?}: {stderr}"
        );
    }
}

/// `play --crossfeed` takes `off|on|bauer|meier`, validates the whole configuration before the
/// input is opened, and refuses anything else.
#[test]
fn test_cli_play_crossfeed_flag() {
    let bin = env!("CARGO_BIN_EXE_audigma");
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("crossfeed.toml");
    std::fs::write(
        &cfg,
        "schema_version = 1\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n\n[crossfeed]\nvariant = \"meier\"\n",
    )
    .unwrap();
    let play = |cfg: &std::path::Path, flag: &[&str]| {
        Command::new(bin)
            .args([
                "play",
                "-i",
                "non_existent_file.wav",
                "-d",
                "hw:CARD=Test,DEV=0",
                "-c",
            ])
            .arg(cfg)
            .args(flag)
            .output()
            .expect("failed to run audigma play")
    };

    for value in ["off", "on", "bauer", "meier"] {
        let output = play(&cfg, &["--crossfeed", value]);
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("failed to open input file"),
            "{value}: {stderr}"
        );
    }

    let output = play(&cfg, &["--crossfeed", "nope"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--crossfeed"), "{stderr}");
    assert!(stderr.contains("bauer"), "{stderr}");

    // A non-stereo input is refused before the input file is opened.
    let six = dir.path().join("six.toml");
    std::fs::write(
        &six,
        "schema_version = 1\n\n[input]\nchannels = 6\n\n[target]\nformat = \"pcm\"\npcm_rate_hz = 96000\n",
    )
    .unwrap();
    let output = play(&six, &["--crossfeed", "on"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("crossfeed.enabled"), "{stderr}");
    assert!(!stderr.contains("failed to open input file"), "{stderr}");
    // Off is fine on any channel count.
    let output = play(&six, &["--crossfeed", "off"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to open input file"));
}
