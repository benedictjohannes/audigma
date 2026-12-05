//! The one loader of convolution presets: paths and bytes in, validated per-channel taps out.
//!
//! Import, `config check`, startup and `config apply` all call [`load_convolution`]; the
//! configurator calls [`load_convolution_bytes`] to validate an upload before writing it. The
//! path loader only resolves, reads and pins files, then hands the bytes to the bytes loader, so
//! there is one set of rules.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use audigma_dsp::convolution::{ConvolutionError, max_ir_len, validate_ir};
use audigma_format::{AudioDecoder, FormatError};
use sha2::{Digest, Sha256};

use super::{ConvolutionPreset, format_sha256, parse_sha256};

/// Largest file the path loader reads. An impulse response is at most 2 s ([`max_ir_len`]); even
/// 32 channels of 64-bit float at 384 kHz are about 200 MB, so this only stops a file that cannot
/// be one (a disk image named `ir.wav`) from being read into memory. The frame limit then bounds
/// the decode.
pub const fn max_ir_file_bytes() -> u64 {
    256 * 1024 * 1024
}

/// The result of loading a preset.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedIr {
    /// Sample rate shared by every file of the preset.
    pub source_rate_hz: u32,
    /// One impulse response per input channel, in `positions` order. A mono file is cloned to
    /// every channel; a position a `channels` map leaves out is a unit impulse `[1.0]` at the
    /// source rate (resampled with the set, so it keeps the same lead).
    pub channels: Vec<Vec<f64>>,
    /// SHA-256 over the files read, in position order (a `file` preset: that one file). Each file
    /// contributes `len(position) as u64 LE`, the position text (empty for a `file` preset),
    /// `len(bytes) as u64 LE`, then the bytes, so no two different inputs share a stream. It
    /// changes whenever any file's bytes (or the position it serves) change.
    pub content_hash: [u8; 32],
    /// The files read, in the order they were hashed.
    pub files: Vec<PathBuf>,
}

/// One file's bytes with its name for messages and an optional pin.
#[derive(Debug, Clone, Copy)]
pub struct IrFile<'a> {
    /// Shown in errors; the path loader gives the resolved path.
    pub path: &'a Path,
    pub bytes: &'a [u8],
    /// Verified against the SHA-256 of `bytes` when set.
    pub sha256: Option<[u8; 32]>,
}

/// What a preset names, with the bytes read.
#[derive(Debug, Clone)]
pub enum IrSource<'a> {
    /// A mono file for every channel, or a file with exactly one channel per position.
    File(IrFile<'a>),
    /// Position -> file. Positions that are not in the input are refused; positions of the input
    /// that are missing here are identity.
    Channels(Vec<(&'a str, IrFile<'a>)>),
}

/// A refusal, with the preset and (when it is about one) the file.
#[derive(Debug, thiserror::Error)]
#[error("convolution preset `{preset}`{}: {kind}", file_part(.file))]
pub struct ConvolutionLoadError {
    pub preset: String,
    pub file: Option<PathBuf>,
    pub kind: ConvolutionLoadErrorKind,
}

fn file_part(file: &Option<PathBuf>) -> String {
    file.as_ref()
        .map(|f| format!(", file `{}`", f.display()))
        .unwrap_or_default()
}

/// Why a preset did not load.
#[derive(Debug, thiserror::Error)]
pub enum ConvolutionLoadErrorKind {
    /// Not exactly one of `file` and `channels`, or `channels` is empty.
    #[error("{0}")]
    InvalidPreset(&'static str),
    #[error("the input has no channels")]
    NoInputChannels,
    #[error("`{position}` is not an input channel position (input.channel_positions: {known})")]
    UnknownPosition { position: String, known: String },
    #[error("a relative path needs the config file's directory, and there is none")]
    RelativePathWithoutBase,
    #[error("cannot read: {0}")]
    Read(#[source] std::io::Error),
    #[error("is {len} bytes, more than the {max} byte limit")]
    FileTooLarge { len: u64, max: u64 },
    #[error("`sha256` is not 64 hexadecimal digits: `{0}`")]
    BadPin(String),
    #[error("SHA-256 is {actual}, the pin says {expected}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("cannot decode: {0}")]
    Decode(String),
    #[error("is longer than {max_frames} frames (2 s at {rate_hz} Hz)")]
    TooLong { max_frames: usize, rate_hz: u32 },
    #[error("{0}")]
    Invalid(ConvolutionError),
    #[error(
        "has {found} channels; a multichannel file needs exactly {expected} (the input channels), a mono file is used for every channel"
    )]
    ChannelCount { expected: usize, found: usize },
    #[error(
        "is {found_hz} Hz but `{first}` is {expected_hz} Hz; every file of a preset needs the same sample rate"
    )]
    MixedRates {
        first: PathBuf,
        expected_hz: u32,
        found_hz: u32,
    },
}

/// Resolves the preset's paths, reads and verifies the files, and loads them with
/// [`load_convolution_bytes`].
///
/// A relative path resolves against `base_dir` (the config file's directory) and is an error when
/// there is none; an absolute path is used as given. Nothing is expanded (no `~`). The files are
/// read in position order.
///
/// # Errors
/// [`ConvolutionLoadError`] naming `preset_name` and the file.
pub fn load_convolution<S: AsRef<str>>(
    preset_name: &str,
    preset: &ConvolutionPreset,
    positions: &[S],
    base_dir: Option<&Path>,
) -> Result<LoadedIr, ConvolutionLoadError> {
    let fail = |file: Option<&Path>, kind| ConvolutionLoadError {
        preset: preset_name.to_string(),
        file: file.map(Path::to_path_buf),
        kind,
    };
    // (position, as written, pin text), in position order.
    let mut wanted: Vec<(&str, &str, Option<&str>)> = Vec::new();
    let single = match (&preset.file, &preset.channels) {
        (Some(file), None) => {
            wanted.push(("", file, preset.sha256.as_deref()));
            true
        }
        (None, Some(channels)) if !channels.is_empty() => {
            if preset.sha256.is_some() {
                return Err(fail(
                    None,
                    ConvolutionLoadErrorKind::InvalidPreset(
                        "`sha256` is only allowed with `file`; pin the `channels` entries",
                    ),
                ));
            }
            let known = || {
                positions
                    .iter()
                    .map(AsRef::as_ref)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if let Some(position) = channels
                .keys()
                .find(|k| !positions.iter().any(|p| p.as_ref() == k.as_str()))
            {
                return Err(fail(
                    None,
                    ConvolutionLoadErrorKind::UnknownPosition {
                        position: position.clone(),
                        known: known(),
                    },
                ));
            }
            for position in positions {
                if let Some(entry) = channels.get(position.as_ref()) {
                    wanted.push((position.as_ref(), entry.file(), entry.sha256()));
                }
            }
            false
        }
        _ => {
            return Err(fail(
                None,
                ConvolutionLoadErrorKind::InvalidPreset(
                    "needs exactly one of `file` and a non-empty `channels`",
                ),
            ));
        }
    };

    let mut resolved: Vec<(PathBuf, Vec<u8>, Option<[u8; 32]>)> = Vec::new();
    for (_, written, pin) in &wanted {
        let written = Path::new(written);
        let path = if written.is_absolute() {
            written.to_path_buf()
        } else if let Some(base) = base_dir {
            base.join(written)
        } else {
            return Err(fail(
                Some(written),
                ConvolutionLoadErrorKind::RelativePathWithoutBase,
            ));
        };
        let pin = match pin {
            Some(text) => Some(parse_sha256(text).ok_or_else(|| {
                fail(
                    Some(&path),
                    ConvolutionLoadErrorKind::BadPin((*text).to_string()),
                )
            })?),
            None => None,
        };
        let bytes = read_limited(&path).map_err(|kind| fail(Some(&path), kind))?;
        resolved.push((path, bytes, pin));
    }

    fn file(read: &(PathBuf, Vec<u8>, Option<[u8; 32]>)) -> IrFile<'_> {
        IrFile {
            path: &read.0,
            bytes: &read.1,
            sha256: read.2,
        }
    }
    let source = if single {
        IrSource::File(file(&resolved[0]))
    } else {
        IrSource::Channels(
            wanted
                .iter()
                .zip(&resolved)
                .map(|((position, _, _), r)| (*position, file(r)))
                .collect(),
        )
    };
    load_convolution_bytes(preset_name, positions, &source)
}

fn read_limited(path: &Path) -> Result<Vec<u8>, ConvolutionLoadErrorKind> {
    let max = max_ir_file_bytes();
    let file = std::fs::File::open(path).map_err(ConvolutionLoadErrorKind::Read)?;
    let len = file
        .metadata()
        .map_err(ConvolutionLoadErrorKind::Read)?
        .len();
    if len > max {
        return Err(ConvolutionLoadErrorKind::FileTooLarge { len, max });
    }
    let mut bytes = Vec::with_capacity(len as usize);
    // `take` guards a file that grows between the metadata call and the read.
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(ConvolutionLoadErrorKind::Read)?;
    if bytes.len() as u64 > max {
        return Err(ConvolutionLoadErrorKind::FileTooLarge {
            len: bytes.len() as u64,
            max,
        });
    }
    Ok(bytes)
}

/// Validates and maps already-read files: the shared half of [`load_convolution`].
///
/// 1. each file's pin is verified;
/// 2. it is decoded with the frame limit [`max_ir_len`] at the rate in its own header, so an
///    oversized file fails before an unbounded allocation;
/// 3. every channel passes `validate_ir`;
/// 4. channels are mapped to `positions`: a `File` with one channel serves every position, one
///    with `positions.len()` channels serves them in order, anything else is refused; for
///    `Channels`, positions the map leaves out get `[1.0]`;
/// 5. all files must share one sample rate.
///
/// # Errors
/// [`ConvolutionLoadError`] naming `preset_name` and the file.
pub fn load_convolution_bytes<S: AsRef<str>>(
    preset_name: &str,
    positions: &[S],
    source: &IrSource<'_>,
) -> Result<LoadedIr, ConvolutionLoadError> {
    use ConvolutionLoadErrorKind as Kind;
    let fail = |file: Option<&Path>, kind| ConvolutionLoadError {
        preset: preset_name.to_string(),
        file: file.map(Path::to_path_buf),
        kind,
    };
    if positions.is_empty() {
        return Err(fail(None, Kind::NoInputChannels));
    }
    let known = || {
        positions
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<_>>()
            .join(", ")
    };

    // The files in hashing order, each with the position it serves ("" for a `File`).
    let ordered: Vec<(&str, &IrFile<'_>)> = match source {
        IrSource::File(file) => vec![("", file)],
        IrSource::Channels(entries) => {
            if entries.is_empty() {
                return Err(fail(
                    None,
                    Kind::InvalidPreset("needs at least one channel file"),
                ));
            }
            for (position, file) in entries {
                if !positions.iter().any(|p| p.as_ref() == *position) {
                    return Err(fail(
                        Some(file.path),
                        Kind::UnknownPosition {
                            position: (*position).to_string(),
                            known: known(),
                        },
                    ));
                }
            }
            let mut ordered = Vec::with_capacity(entries.len());
            for position in positions {
                let mut matching = entries.iter().filter(|(p, _)| *p == position.as_ref());
                if let Some((p, file)) = matching.next() {
                    if let Some((_, dup)) = matching.next() {
                        return Err(fail(
                            Some(dup.path),
                            Kind::InvalidPreset("a channel position is given twice"),
                        ));
                    }
                    ordered.push((*p, file));
                }
            }
            ordered
        }
    };

    let mut hasher = Sha256::new();
    let mut first: Option<(PathBuf, u32)> = None;
    let mut decoded: Vec<(&str, Vec<Vec<f64>>)> = Vec::with_capacity(ordered.len());
    for (position, file) in &ordered {
        let actual: [u8; 32] = Sha256::digest(file.bytes).into();
        if let Some(expected) = file.sha256
            && expected != actual
        {
            return Err(fail(
                Some(file.path),
                Kind::Sha256Mismatch {
                    expected: format_sha256(&expected),
                    actual: format_sha256(&actual),
                },
            ));
        }
        hasher.update((position.len() as u64).to_le_bytes());
        hasher.update(position.as_bytes());
        hasher.update((file.bytes.len() as u64).to_le_bytes());
        hasher.update(file.bytes);

        let hint = file.path.extension().and_then(|e| e.to_str());
        let mut decoder = AudioDecoder::try_new(Cursor::new(file.bytes.to_vec()), hint)
            .map_err(|e| fail(Some(file.path), Kind::Decode(e.to_string())))?;
        let rate_hz = decoder.info().sample_rate.get();
        let max_frames = max_ir_len(rate_hz);
        let planar = decoder.read_all_planar(max_frames).map_err(|e| match e {
            FormatError::StreamTooLong { .. } => fail(
                Some(file.path),
                Kind::TooLong {
                    max_frames,
                    rate_hz,
                },
            ),
            other => fail(Some(file.path), Kind::Decode(other.to_string())),
        })?;
        for taps in &planar {
            validate_ir(rate_hz, taps).map_err(|e| fail(Some(file.path), Kind::Invalid(e)))?;
        }
        match &first {
            None => first = Some((file.path.to_path_buf(), rate_hz)),
            Some((first_path, expected_hz)) if *expected_hz != rate_hz => {
                return Err(fail(
                    Some(file.path),
                    Kind::MixedRates {
                        first: first_path.clone(),
                        expected_hz: *expected_hz,
                        found_hz: rate_hz,
                    },
                ));
            }
            Some(_) => {}
        }
        decoded.push((position, planar));
    }
    let (_, source_rate_hz) = first.expect("at least one file was loaded");

    let channels = match source {
        IrSource::File(file) => {
            let planar = decoded.remove(0).1;
            match planar.len() {
                1 => vec![planar[0].clone(); positions.len()],
                n if n == positions.len() => planar,
                found => {
                    return Err(fail(
                        Some(file.path),
                        Kind::ChannelCount {
                            expected: positions.len(),
                            found,
                        },
                    ));
                }
            }
        }
        IrSource::Channels(_) => {
            let mut by_position: Vec<(&str, &IrFile<'_>, Vec<Vec<f64>>)> = ordered
                .iter()
                .zip(decoded)
                .map(|((p, f), (_, planar))| (*p, *f, planar))
                .collect();
            let mut out = Vec::with_capacity(positions.len());
            for position in positions {
                match by_position
                    .iter()
                    .position(|(p, _, _)| *p == position.as_ref())
                {
                    Some(i) => {
                        let (_, file, mut planar) = by_position.swap_remove(i);
                        if planar.len() != 1 {
                            return Err(fail(
                                Some(file.path),
                                Kind::ChannelCount {
                                    expected: 1,
                                    found: planar.len(),
                                },
                            ));
                        }
                        out.push(planar.remove(0));
                    }
                    None => out.push(vec![1.0]),
                }
            }
            out
        }
    };

    Ok(LoadedIr {
        source_rate_hz,
        channels,
        content_hash: hasher.finalize().into(),
        files: ordered.iter().map(|(_, f)| f.path.to_path_buf()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::{ConvolutionChannel, PinnedFile};
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    const MAX_44K: usize = 88_200;

    /// Writes `channels` planar f32 sample vectors as a 32-bit float WAV.
    fn write_wav(dir: &TempDir, name: &str, rate: u32, channels: &[Vec<f32>]) -> PathBuf {
        let path = dir.path().join(name);
        let spec = hound::WavSpec {
            channels: channels.len() as u16,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..channels[0].len() {
            for ch in channels {
                w.write_sample(ch[i]).unwrap();
            }
        }
        w.finalize().unwrap();
        path
    }

    fn mono(dir: &TempDir, name: &str, rate: u32, taps: &[f32]) -> PathBuf {
        write_wav(dir, name, rate, &[taps.to_vec()])
    }

    fn file_preset(file: &Path, sha256: Option<String>) -> ConvolutionPreset {
        ConvolutionPreset {
            file: Some(file.to_str().unwrap().to_string()),
            sha256,
            ..Default::default()
        }
    }

    fn map_preset(entries: &[(&str, &Path)]) -> ConvolutionPreset {
        ConvolutionPreset {
            channels: Some(
                entries
                    .iter()
                    .map(|(p, f)| {
                        (
                            (*p).to_string(),
                            ConvolutionChannel::Path(f.to_str().unwrap().to_string()),
                        )
                    })
                    .collect::<BTreeMap<_, _>>(),
            ),
            ..Default::default()
        }
    }

    const LR: [&str; 2] = ["FL", "FR"];

    fn load(preset: &ConvolutionPreset) -> Result<LoadedIr, ConvolutionLoadError> {
        load_convolution("room", preset, &LR, None)
    }

    #[test]
    fn mono_file_is_broadcast() {
        let dir = TempDir::new().unwrap();
        let f = mono(&dir, "m.wav", 48_000, &[0.5, 0.25, 0.125]);
        let ir = load(&file_preset(&f, None)).unwrap();
        assert_eq!(ir.source_rate_hz, 48_000);
        assert_eq!(ir.channels, vec![vec![0.5, 0.25, 0.125]; 2]);
        assert_eq!(ir.files, vec![f]);
    }

    #[test]
    fn multichannel_file_keeps_channel_order() {
        let dir = TempDir::new().unwrap();
        let f = write_wav(&dir, "s.wav", 44_100, &[vec![1.0, 0.5], vec![0.25, 0.125]]);
        let ir = load(&file_preset(&f, None)).unwrap();
        assert_eq!(ir.channels, vec![vec![1.0, 0.5], vec![0.25, 0.125]]);
    }

    #[test]
    fn channel_map_fills_identity() {
        let dir = TempDir::new().unwrap();
        let fr = mono(&dir, "r.wav", 96_000, &[0.5, 0.5]);
        let ir = load(&map_preset(&[("FR", &fr)])).unwrap();
        assert_eq!(ir.source_rate_hz, 96_000);
        assert_eq!(ir.channels, vec![vec![1.0], vec![0.5, 0.5]]);
        // Mapped files serve the position, whatever their key order.
        let fl = mono(&dir, "l.wav", 96_000, &[0.25]);
        let both = load(&map_preset(&[("FR", &fr), ("FL", &fl)])).unwrap();
        assert_eq!(both.channels, vec![vec![0.25], vec![0.5, 0.5]]);
        assert_eq!(both.files, vec![fl, fr]);
    }

    #[test]
    fn map_refuses_unknown_position_and_multichannel_entries() {
        let dir = TempDir::new().unwrap();
        let f = mono(&dir, "m.wav", 48_000, &[1.0]);
        let e = load(&map_preset(&[("LFE", &f)])).unwrap_err();
        assert!(
            matches!(e.kind, ConvolutionLoadErrorKind::UnknownPosition { .. }),
            "{e}"
        );
        let stereo = write_wav(&dir, "s.wav", 48_000, &[vec![1.0], vec![1.0]]);
        let e = load(&map_preset(&[("FL", &stereo)])).unwrap_err();
        assert!(matches!(
            e.kind,
            ConvolutionLoadErrorKind::ChannelCount {
                expected: 1,
                found: 2
            }
        ));
    }

    #[test]
    fn mixed_rates_are_rejected() {
        let dir = TempDir::new().unwrap();
        let l = mono(&dir, "l.wav", 44_100, &[1.0]);
        let r = mono(&dir, "r.wav", 48_000, &[1.0]);
        let e = load(&map_preset(&[("FL", &l), ("FR", &r)])).unwrap_err();
        assert!(
            matches!(
                e.kind,
                ConvolutionLoadErrorKind::MixedRates {
                    expected_hz: 44_100,
                    found_hz: 48_000,
                    ..
                }
            ),
            "{e}"
        );
        assert_eq!(e.file.as_deref(), Some(r.as_path()));
    }

    #[test]
    fn wrong_channel_count_is_rejected() {
        let dir = TempDir::new().unwrap();
        let f = write_wav(&dir, "3.wav", 44_100, &[vec![1.0], vec![1.0], vec![1.0]]);
        let e = load(&file_preset(&f, None)).unwrap_err();
        assert!(
            matches!(
                e.kind,
                ConvolutionLoadErrorKind::ChannelCount {
                    expected: 2,
                    found: 3
                }
            ),
            "{e}"
        );
        assert!(
            e.to_string().contains("room") && e.to_string().contains("3.wav"),
            "{e}"
        );
    }

    #[test]
    fn one_frame_over_the_limit_is_rejected() {
        let dir = TempDir::new().unwrap();
        let ok = mono(&dir, "ok.wav", 44_100, &vec![0.0; MAX_44K]);
        assert_eq!(
            load(&file_preset(&ok, None)).unwrap().channels[0].len(),
            MAX_44K
        );
        let long = mono(&dir, "long.wav", 44_100, &vec![0.0; MAX_44K + 1]);
        let e = load(&file_preset(&long, None)).unwrap_err();
        assert!(
            matches!(
                e.kind,
                ConvolutionLoadErrorKind::TooLong {
                    max_frames: MAX_44K,
                    ..
                }
            ),
            "{e}"
        );
    }

    #[test]
    fn sha256_pin_is_verified() {
        let dir = TempDir::new().unwrap();
        let f = mono(&dir, "m.wav", 44_100, &[1.0, 0.5]);
        let digest = format_sha256(&Sha256::digest(std::fs::read(&f).unwrap()).into());
        assert!(load(&file_preset(&f, Some(digest.clone()))).is_ok());
        assert!(load(&file_preset(&f, Some(digest.to_uppercase()))).is_ok());
        let e = load(&file_preset(&f, Some("0".repeat(64)))).unwrap_err();
        assert!(
            matches!(e.kind, ConvolutionLoadErrorKind::Sha256Mismatch { .. }),
            "{e}"
        );
        let e = load(&file_preset(&f, Some("xyz".into()))).unwrap_err();
        assert!(matches!(e.kind, ConvolutionLoadErrorKind::BadPin(_)), "{e}");
        // A pin inside a channels entry.
        let mut p = map_preset(&[("FL", &f)]);
        p.channels.as_mut().unwrap().insert(
            "FL".into(),
            ConvolutionChannel::Pinned(PinnedFile {
                file: f.to_str().unwrap().into(),
                sha256: Some("0".repeat(64)),
            }),
        );
        let e = load(&p).unwrap_err();
        assert!(
            matches!(e.kind, ConvolutionLoadErrorKind::Sha256Mismatch { .. }),
            "{e}"
        );
    }

    #[test]
    fn relative_paths_need_a_base() {
        let dir = TempDir::new().unwrap();
        mono(&dir, "m.wav", 44_100, &[1.0]);
        let preset = ConvolutionPreset {
            file: Some("m.wav".into()),
            ..Default::default()
        };
        let e = load(&preset).unwrap_err();
        assert!(
            matches!(e.kind, ConvolutionLoadErrorKind::RelativePathWithoutBase),
            "{e}"
        );
        let ir = load_convolution("room", &preset, &LR, Some(dir.path())).unwrap();
        assert_eq!(ir.files, vec![dir.path().join("m.wav")]);
    }

    #[test]
    fn missing_file_names_preset_and_file() {
        let dir = TempDir::new().unwrap();
        let gone = dir.path().join("gone.wav");
        let e = load(&file_preset(&gone, None)).unwrap_err();
        assert!(matches!(e.kind, ConvolutionLoadErrorKind::Read(_)), "{e}");
        assert!(
            e.to_string().contains("room") && e.to_string().contains("gone.wav"),
            "{e}"
        );
    }

    #[test]
    fn non_finite_sample_is_rejected() {
        let dir = TempDir::new().unwrap();
        let f = mono(&dir, "nan.wav", 44_100, &[1.0, f32::NAN]);
        let e = load(&file_preset(&f, None)).unwrap_err();
        assert!(
            matches!(
                e.kind,
                ConvolutionLoadErrorKind::Invalid(ConvolutionError::NonFiniteSample { index: 1 })
            ),
            "{e}"
        );
    }

    #[test]
    fn content_hash_follows_the_bytes() {
        let dir = TempDir::new().unwrap();
        let f = mono(&dir, "m.wav", 44_100, &[1.0, 0.5]);
        let a = load(&file_preset(&f, None)).unwrap().content_hash;
        assert_eq!(a, load(&file_preset(&f, None)).unwrap().content_hash);
        mono(&dir, "m.wav", 44_100, &[1.0, 0.25]);
        let b = load(&file_preset(&f, None)).unwrap().content_hash;
        assert_ne!(a, b);
        // The same bytes serving another position hash differently.
        let at_fl = load(&map_preset(&[("FL", &f)])).unwrap().content_hash;
        let at_fr = load(&map_preset(&[("FR", &f)])).unwrap().content_hash;
        assert_ne!(at_fl, at_fr);
    }

    #[test]
    fn bytes_entry_point_is_the_same_path() {
        let dir = TempDir::new().unwrap();
        let f = mono(&dir, "m.wav", 44_100, &[1.0, 0.5]);
        let bytes = std::fs::read(&f).unwrap();
        let from_bytes = load_convolution_bytes(
            "room",
            &LR,
            &IrSource::File(IrFile {
                path: &f,
                bytes: &bytes,
                sha256: None,
            }),
        )
        .unwrap();
        assert_eq!(from_bytes, load(&file_preset(&f, None)).unwrap());
    }

    #[test]
    fn bad_shape_is_refused() {
        let e = load(&ConvolutionPreset::default()).unwrap_err();
        assert!(
            matches!(e.kind, ConvolutionLoadErrorKind::InvalidPreset(_)),
            "{e}"
        );
    }
}
