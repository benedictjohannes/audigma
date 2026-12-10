//! File I/O driver (`Design.md §5.3`).
//!
//! Provides seekable file-backed implementations of `AudioInput` and `AudioOutput`.

use audigma_dsp::PcmRateHz;
use audigma_dsp::fir::HalfBandDecimationCascade;
use audigma_engine::traits::{AudioInput, AudioOutput, DecoderInput, DsdDecodeConfig, EngineError};
use audigma_format::AudioStreamInfo;
use audigma_format::decoder::AudioDecoder;
use audigma_format::{AudioMetadata, DffReader, DsfReader, FormatError};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// A raw DSD container reader: Sony DSF or DSDIFF, both delivering MSB-first per-channel bytes.
enum DsdFileReader {
    Dsf(DsfReader<File>),
    Dff(DffReader<File>),
}

impl DsdFileReader {
    fn read_dsd_bytes(&mut self, channels: &mut [&mut [u8]]) -> Result<usize, FormatError> {
        match self {
            Self::Dsf(r) => r.read_dsd_bytes(channels),
            Self::Dff(r) => r.read_dsd_bytes(channels),
        }
    }

    fn rewind(&mut self) -> Result<(), FormatError> {
        match self {
            Self::Dsf(r) => r.rewind(),
            Self::Dff(r) => r.rewind(),
        }
    }

    fn metadata(&self) -> Option<&AudioMetadata> {
        match self {
            Self::Dsf(r) => r.metadata(),
            Self::Dff(r) => r.metadata(),
        }
    }
}

#[allow(clippy::large_enum_variant)]
enum FileInputSource {
    Pcm(DecoderInput),
    Dsd {
        reader: DsdFileReader,
        info: AudioStreamInfo,
        decimator_l: HalfBandDecimationCascade,
        decimator_r: HalfBandDecimationCascade,
        dsd_scratch_l: Vec<u8>,
        dsd_scratch_r: Vec<u8>,
        divider: usize,
        /// Worker-side decode parameters offered through `dsd_decode_config`.
        decode: DsdDecodeConfig,
    },
}

/// File-backed streaming audio input that decodes WAV, FLAC, Sony DSF or DSDIFF files.
pub struct FileAudioInput {
    source: FileInputSource,
}

impl FileAudioInput {
    /// Opens an audio file for decoding with default DSD decimation normalization gain (0.0 dB, unity).
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, EngineError> {
        Self::open_with_dsd_gain(path, 0.0)
    }

    /// Opens an audio file for decoding with specified DSD decimation gain in dB.
    pub fn open_with_dsd_gain<P: AsRef<Path>>(
        path: P,
        dsd_gain_db: f64,
    ) -> Result<Self, EngineError> {
        Self::open_with_dsd_full_config(path, dsd_gain_db, None)
    }

    /// Opens an audio file for decoding with specified DSD decimation gain and max intermediate rate limit.
    pub fn open_with_dsd_full_config<P: AsRef<Path>>(
        path: P,
        dsd_gain_db: f64,
        max_intermediate_rate_hz: Option<PcmRateHz>,
    ) -> Result<Self, EngineError> {
        let path_ref = path.as_ref();
        let file = File::open(path_ref).map_err(|e| {
            EngineError::Io(std::io::Error::new(
                e.kind(),
                format!("failed to open input file '{}': {e}", path_ref.display()),
            ))
        })?;

        let ext = path_ref
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase());

        let reader = match ext.as_deref() {
            Some("dsf") => DsdFileReader::Dsf(DsfReader::try_new(file)?),
            Some("dff") => DsdFileReader::Dff(DffReader::try_new(file)?),
            _ => {
                let decoder = AudioDecoder::try_new(file, ext.as_deref())?;
                return Ok(Self {
                    source: FileInputSource::Pcm(DecoderInput::new(decoder)),
                });
            }
        };
        let (bit_rate, channels, sample_count) = match &reader {
            DsdFileReader::Dsf(r) => (
                r.header().bit_rate,
                r.header().channels as usize,
                r.total_samples_per_channel(),
            ),
            DsdFileReader::Dff(r) => (
                r.header().bit_rate,
                r.header().channels(),
                r.total_samples_per_channel(),
            ),
        };
        // The raw DSD path (worker-side decoding and the decimators below) is stereo only.
        if channels != 2 {
            return Err(EngineError::InvalidTopology {
                message: format!(
                    "DSD file input must be stereo; '{}' has {channels} channels",
                    path_ref.display()
                ),
            });
        }

        let intermediate_rate = audigma_dsp::rates::select_dsd_intermediate_rate(
            bit_rate,
            None,
            max_intermediate_rate_hz,
        );
        let stages = bit_rate
            .power_of_two_decimation_stages_to(intermediate_rate)
            .unwrap_or(4) as usize;
        let info = AudioStreamInfo::new_dsd_with_intermediate(
            bit_rate,
            2,
            Some(sample_count),
            intermediate_rate,
        );
        let divider = 1 << stages;
        let max_frames = 65536;

        Ok(Self {
            source: FileInputSource::Dsd {
                reader,
                info,
                decimator_l: HalfBandDecimationCascade::new(stages, max_frames)
                    .with_gain_db(dsd_gain_db),
                decimator_r: HalfBandDecimationCascade::new(stages, max_frames)
                    .with_gain_db(dsd_gain_db),
                dsd_scratch_l: vec![0; max_frames / 8],
                dsd_scratch_r: vec![0; max_frames / 8],
                divider,
                decode: DsdDecodeConfig {
                    decimation_stages: stages,
                    gain_db: dsd_gain_db,
                },
            },
        })
    }
}

impl AudioInput for FileAudioInput {
    #[inline]
    fn info(&self) -> &AudioStreamInfo {
        match &self.source {
            FileInputSource::Pcm(dec) => dec.info(),
            FileInputSource::Dsd { info, .. } => info,
        }
    }

    fn read_stereo(&mut self, left: &mut [f64], right: &mut [f64]) -> Result<usize, EngineError> {
        match &mut self.source {
            FileInputSource::Pcm(dec) => dec.read_stereo(left, right),
            FileInputSource::Dsd {
                reader,
                decimator_l,
                decimator_r,
                dsd_scratch_l,
                dsd_scratch_r,
                divider,
                ..
            } => {
                let max_pcm = left.len().min(right.len());
                if max_pcm == 0 {
                    return Ok(0);
                }
                // Each PCM frame requires `divider` DSD bits = `divider / 8` DSD bytes
                let dsd_bytes_per_pcm = (*divider).div_ceil(8);
                let needed_dsd_bytes = (max_pcm * dsd_bytes_per_pcm).min(dsd_scratch_l.len());
                let pcm_frames_to_produce = needed_dsd_bytes / dsd_bytes_per_pcm;
                let actual_dsd_bytes = pcm_frames_to_produce * dsd_bytes_per_pcm;

                if actual_dsd_bytes == 0 {
                    return Ok(0);
                }

                let bytes_read = reader.read_dsd_bytes(&mut [
                    &mut dsd_scratch_l[..actual_dsd_bytes],
                    &mut dsd_scratch_r[..actual_dsd_bytes],
                ])?;
                if bytes_read == 0 {
                    return Ok(0);
                }

                let frames_l = decimator_l.process_dsd_bytes(
                    &dsd_scratch_l[..bytes_read],
                    &mut left[..pcm_frames_to_produce],
                )?;
                let frames_r = decimator_r.process_dsd_bytes(
                    &dsd_scratch_r[..bytes_read],
                    &mut right[..pcm_frames_to_produce],
                )?;

                Ok(frames_l.min(frames_r))
            }
        }
    }

    fn dsd_decode_config(&self) -> Option<DsdDecodeConfig> {
        match &self.source {
            FileInputSource::Pcm(_) => None,
            FileInputSource::Dsd { decode, .. } => Some(*decode),
        }
    }

    fn decode_delay_frames(&self) -> f64 {
        match &self.source {
            FileInputSource::Pcm(_) => 0.0,
            // The DSD decoder's half-band cascade, in DSD bits, over its divider: decoded frames.
            FileInputSource::Dsd {
                decimator_l,
                divider,
                ..
            } => decimator_l.total_group_delay_input_samples() as f64 / *divider as f64,
        }
    }

    fn read_dsd_bytes(&mut self, channels: &mut [&mut [u8]]) -> Result<usize, EngineError> {
        match &mut self.source {
            FileInputSource::Pcm(_) => Err(EngineError::InvalidTopology {
                message: "PCM file input does not provide raw DSD bytes".into(),
            }),
            FileInputSource::Dsd { reader, .. } => Ok(reader.read_dsd_bytes(channels)?),
        }
    }

    fn metadata(&self) -> Option<&AudioMetadata> {
        match &self.source {
            FileInputSource::Pcm(dec) => dec.metadata(),
            FileInputSource::Dsd { reader, .. } => reader.metadata(),
        }
    }

    #[inline]
    fn can_rewind(&self) -> bool {
        match &self.source {
            FileInputSource::Pcm(dec) => dec.can_rewind(),
            FileInputSource::Dsd { .. } => true,
        }
    }

    #[inline]
    fn rewind(&mut self) -> Result<(), EngineError> {
        match &mut self.source {
            FileInputSource::Pcm(dec) => dec.rewind(),
            FileInputSource::Dsd {
                reader,
                decimator_l,
                decimator_r,
                ..
            } => {
                reader.rewind()?;
                decimator_l.reset();
                decimator_r.reset();
                Ok(())
            }
        }
    }
}

/// Write buffer of the file output sink (1 MiB: a few hundred syscalls per second of 768 kHz audio at most).
const OUTPUT_BUFFER_BYTES: usize = 1 << 20;

/// File-backed seekable audio output sink.
pub struct FileAudioOutput {
    /// Buffered: container writers (`hound` in particular) write one sample at a time.
    file: BufWriter<File>,
}

impl FileAudioOutput {
    /// Creates or truncates a file for output writing.
    pub fn create<P: AsRef<Path>>(path: P) -> Result<Self, EngineError> {
        let path_ref = path.as_ref();
        let file = File::create(path_ref).map_err(|e| {
            EngineError::Io(std::io::Error::new(
                e.kind(),
                format!("failed to create output file '{}': {e}", path_ref.display()),
            ))
        })?;
        Ok(Self {
            file: BufWriter::with_capacity(OUTPUT_BUFFER_BYTES, file),
        })
    }
}

impl Write for FileAudioOutput {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.file.write(buf)
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl AudioOutput for FileAudioOutput {
    #[inline]
    fn can_seek(&self) -> bool {
        true
    }

    #[inline]
    fn seek_sink(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(pos)
    }
}
