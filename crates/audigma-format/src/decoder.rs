//! Generic PCM audio decoder using `symphonia` supporting WAV, FLAC, and raw formats
//! with channel topology conditioning into normalized `f64` stereo streams.

use crate::FormatError;
use crate::metadata::AudioMetadata;
use crate::topology::downmix_interleaved_to_stereo;
use audigma_dsp::{DsdBitRateHz, PcmRateHz};
use std::io::SeekFrom;
use symphonia::core::codecs::audio::{
    AudioDecoder as SymphoniaAudioDecoder, AudioDecoderOptions, CODEC_ID_NULL_AUDIO,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

/// Decoded stream metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioStreamInfo {
    pub sample_rate: PcmRateHz,
    pub original_channels: u8,
    pub total_frames: Option<u64>,
    pub bits_per_sample: Option<u32>,
    pub dsd_bit_rate: Option<DsdBitRateHz>,
}

impl AudioStreamInfo {
    /// Constructs PCM audio stream info.
    pub const fn new_pcm(
        sample_rate: PcmRateHz,
        channels: u8,
        total_frames: Option<u64>,
        bits_per_sample: Option<u32>,
    ) -> Self {
        Self {
            sample_rate,
            original_channels: channels,
            total_frames,
            bits_per_sample,
            dsd_bit_rate: None,
        }
    }

    /// Constructs native DSD audio stream info.
    pub const fn new_dsd(
        dsd_bit_rate: DsdBitRateHz,
        channels: u8,
        total_samples: Option<u64>,
    ) -> Self {
        let intermediate_pcm = match dsd_bit_rate.rate_family() {
            audigma_dsp::RateFamily::Hz44100 => match dsd_bit_rate.dsd_multiplier() {
                Some(audigma_dsp::DsdMultiplier::Dsd64) => PcmRateHz::PCM_176400,
                _ => PcmRateHz::PCM_352800,
            },
            audigma_dsp::RateFamily::Hz48000 => match dsd_bit_rate.dsd_multiplier() {
                Some(audigma_dsp::DsdMultiplier::Dsd64) => PcmRateHz::PCM_192000,
                _ => PcmRateHz::PCM_384000,
            },
            audigma_dsp::RateFamily::Other => PcmRateHz::PCM_44100,
        };
        let stages = match dsd_bit_rate.dsd_multiplier() {
            Some(audigma_dsp::DsdMultiplier::Dsd64) => 4,
            Some(audigma_dsp::DsdMultiplier::Dsd128) => 4,
            Some(audigma_dsp::DsdMultiplier::Dsd256) => 5,
            Some(audigma_dsp::DsdMultiplier::Dsd512) => 6,
            None => 5,
        };
        let divider = 1u64 << stages;
        let total_frames = match total_samples {
            Some(s) => Some(s / divider),
            None => None,
        };
        Self {
            sample_rate: intermediate_pcm,
            original_channels: channels,
            total_frames,
            bits_per_sample: Some(1),
            dsd_bit_rate: Some(dsd_bit_rate),
        }
    }

    /// Constructs native DSD audio stream info with a custom intermediate PCM rate.
    pub fn new_dsd_with_intermediate(
        dsd_bit_rate: DsdBitRateHz,
        channels: u8,
        total_samples: Option<u64>,
        intermediate_pcm: PcmRateHz,
    ) -> Self {
        let stages = dsd_bit_rate
            .power_of_two_decimation_stages_to(intermediate_pcm)
            .unwrap_or(4);
        let divider = 1u64 << stages;
        let total_frames = total_samples.map(|s| s / divider);
        Self {
            sample_rate: intermediate_pcm,
            original_channels: channels,
            total_frames,
            bits_per_sample: Some(1),
            dsd_bit_rate: Some(dsd_bit_rate),
        }
    }

    /// Returns `true` if this audio stream carries 1-bit DSD audio.
    #[inline]
    pub const fn is_dsd(&self) -> bool {
        self.dsd_bit_rate.is_some()
    }
}

/// A streaming audio decoder that reads and decodes audio files into stereo `f64` PCM.
pub struct AudioDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn SymphoniaAudioDecoder>,
    track_id: u32,
    info: AudioStreamInfo,
    channels: usize,
    interleaved_scratch: Vec<f64>,
    metadata: Option<AudioMetadata>,
}

impl AudioDecoder {
    /// Opens an audio stream from any seekable media source (e.g., `std::fs::File` or `std::io::Cursor`).
    pub fn try_new<S: MediaSource + 'static>(
        mut source: S,
        extension_hint: Option<&str>,
    ) -> Result<Self, FormatError> {
        let is_wav = extension_hint
            .map(|e| e.trim_start_matches('.').eq_ignore_ascii_case("wav"))
            .unwrap_or(false);
        let wav_meta = if is_wav {
            let m = crate::metadata::parse_wav_riff_metadata(&mut source);
            let _ = source.seek(SeekFrom::Start(0));
            m
        } else {
            None
        };

        let mut hint = Hint::new();
        if let Some(ext) = extension_hint {
            hint.with_extension(ext.trim_start_matches('.'));
        }

        let mss = MediaSourceStream::new(Box::new(source), Default::default());
        let format_opts = FormatOptions::default();
        let metadata_opts = MetadataOptions::default();

        let mut format = symphonia::default::get_probe()
            .probe(&hint, mss, format_opts, metadata_opts)
            .map_err(|e| FormatError::DecoderError(format!("probe error: {e}")))?;

        let metadata = format
            .metadata()
            .current()
            .map(AudioMetadata::from_symphonia_revision)
            .filter(|m| !m.is_empty())
            .or(wav_meta);

        // Find first supported audio track
        let track = format
            .tracks()
            .iter()
            .find(|t| {
                t.codec_params
                    .as_ref()
                    .and_then(|p| p.audio())
                    .map(|a| a.codec != CODEC_ID_NULL_AUDIO)
                    .unwrap_or(false)
            })
            .ok_or_else(|| FormatError::DecoderError("no valid audio track found".into()))?;

        let track_id = track.id;
        let audio_params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .cloned()
            .ok_or_else(|| FormatError::DecoderError("audio codec parameters missing".into()))?;

        let sample_rate_val = audio_params
            .sample_rate
            .ok_or_else(|| FormatError::DecoderError("audio track has no sample rate".into()))?;

        let sample_rate = PcmRateHz::new(sample_rate_val).ok_or_else(|| {
            FormatError::DecoderError(format!("unsupported sample rate {sample_rate_val} Hz"))
        })?;

        let channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count())
            .unwrap_or(2);

        let total_frames = track.num_frames;
        let bits_per_sample = audio_params.bits_per_sample;

        let decoder_opts = AudioDecoderOptions::default();
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&audio_params, &decoder_opts)
            .map_err(|e| FormatError::DecoderError(format!("failed to initialize decoder: {e}")))?;

        let info =
            AudioStreamInfo::new_pcm(sample_rate, channels as u8, total_frames, bits_per_sample);

        Ok(Self {
            format,
            decoder,
            track_id,
            info,
            channels,
            interleaved_scratch: Vec::new(),
            metadata,
        })
    }

    /// Returns stream metadata (sample rate, channel count, duration hint).
    #[inline]
    pub fn info(&self) -> &AudioStreamInfo {
        &self.info
    }

    /// Returns container audio metadata (tags and visual pictures) if present.
    #[inline]
    pub fn metadata(&self) -> Option<&AudioMetadata> {
        self.metadata.as_ref()
    }

    /// Decodes the next chunk of frames into separate left and right stereo buffers.
    ///
    /// Returns `Ok(frames_read)`. When EOF is reached, returns `Ok(0)`.
    pub fn read_stereo_chunk(
        &mut self,
        out_left: &mut Vec<f64>,
        out_right: &mut Vec<f64>,
    ) -> Result<usize, FormatError> {
        let initial_left_len = out_left.len();

        loop {
            let packet_opt = match self.format.next_packet() {
                Ok(opt) => opt,
                Err(SymphoniaError::IoError(ref err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    // Clean EOF
                    break;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => {
                    return Err(FormatError::DecoderError(format!("read error: {e}")));
                }
            };

            let packet = match packet_opt {
                Some(p) => p,
                None => break, // EOF reached
            };

            if packet.track_id != self.track_id {
                continue;
            }

            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let n_frames = decoded.frames();
                    if n_frames == 0 {
                        continue;
                    }

                    // Copy all channels interleaved into scratch Vec<f64>
                    self.interleaved_scratch.clear();
                    decoded.copy_to_vec_interleaved(&mut self.interleaved_scratch);

                    downmix_interleaved_to_stereo(
                        self.channels,
                        &self.interleaved_scratch,
                        out_left,
                        out_right,
                    );

                    let frames_added = out_left.len() - initial_left_len;
                    if frames_added > 0 {
                        return Ok(frames_added);
                    }
                }
                Err(SymphoniaError::IoError(ref err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(SymphoniaError::DecodeError(msg)) => {
                    // Recoverable packet decode error: log and skip
                    tracing::warn!(
                        target: "audigma::format::decoder",
                        event = "corrupted_packet_skipped",
                        error = %msg,
                        "skipped corrupted packet"
                    );
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => {
                    return Err(FormatError::DecoderError(format!("decode error: {e}")));
                }
            }
        }

        Ok(out_left.len() - initial_left_len)
    }

    /// Reads the whole remaining stream as planar per-channel `f64`, without downmixing.
    ///
    /// Returns one `Vec` per original channel in file channel order, with samples exactly as
    /// symphonia decodes them: signed integers are scaled by `2^(bits-1)` (so `i16` is divided
    /// by 32768, `i24` by 8388608, `i32` by 2^31), unsigned 8-bit is `(x - 128) / 128`, and
    /// floats pass through unchanged.
    ///
    /// The frame count is checked against `max_frames` before each decoded packet is appended,
    /// so an oversized or hostile stream fails with [`FormatError::StreamTooLong`] after at most
    /// one packet beyond the limit has been decoded, never after an unbounded allocation.
    /// Container-declared lengths are deliberately not trusted for pre-allocation.
    ///
    /// A corrupted packet is an error, unlike in playback: skipping it would silently shorten or
    /// shift the data (e.g. an impulse response).
    ///
    /// Reads from the current position; call [`Self::rewind`] first if the stream was partly
    /// consumed. Reuses `interleaved_scratch` as the per-packet de-interleave buffer.
    pub fn read_all_planar(&mut self, max_frames: usize) -> Result<Vec<Vec<f64>>, FormatError> {
        let channels = self.channels;
        let mut planar: Vec<Vec<f64>> = vec![Vec::new(); channels];
        let mut total = 0usize;

        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(FormatError::DecoderError(format!("read error: {e}"))),
            };

            if packet.track_id != self.track_id {
                continue;
            }

            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let n_frames = decoded.frames();
                    if n_frames == 0 {
                        continue;
                    }
                    if n_frames > max_frames - total {
                        return Err(FormatError::StreamTooLong { max_frames });
                    }

                    self.interleaved_scratch.clear();
                    decoded.copy_to_vec_interleaved(&mut self.interleaved_scratch);

                    for frame in self.interleaved_scratch.chunks_exact(channels) {
                        for (plane, &s) in planar.iter_mut().zip(frame) {
                            plane.push(s);
                        }
                    }
                    total += n_frames;
                }
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    break;
                }
                Err(SymphoniaError::DecodeError(msg)) => {
                    return Err(FormatError::DecoderError(format!(
                        "corrupted packet: {msg}"
                    )));
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(FormatError::DecoderError(format!("decode error: {e}"))),
            }
        }

        Ok(planar)
    }

    /// Rewinds the decoder to the beginning of the audio track for two-pass processing.
    pub fn rewind(&mut self) -> Result<(), FormatError> {
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts: symphonia::core::units::Timestamp::from(0),
                    track_id: self.track_id,
                },
            )
            .map_err(|e| FormatError::DecoderError(format!("seek error: {e}")))?;

        self.decoder.reset();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const FRAMES: usize = 5000;

    fn spec(channels: u16, bits: u16, float: bool) -> hound::WavSpec {
        hound::WavSpec {
            channels,
            sample_rate: 48_000,
            bits_per_sample: bits,
            sample_format: if float {
                hound::SampleFormat::Float
            } else {
                hound::SampleFormat::Int
            },
        }
    }

    /// Deterministic per-(channel, frame) integer value within `bits` signed range.
    fn int_sample(ch: usize, i: usize, bits: u32) -> i32 {
        let max = (1i64 << (bits - 1)) - 1;
        let v = ((i as i64 * 7919 + ch as i64 * 104_729) % (2 * max + 1)) - max;
        v as i32
    }

    fn float_sample(ch: usize, i: usize) -> f32 {
        ((i * 31 + ch * 17) % 2001) as f32 / 1000.0 - 1.0
    }

    fn write_int(channels: u16, bits: u16, frames: usize) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        let mut w = hound::WavWriter::new(&mut buf, spec(channels, bits, false)).unwrap();
        for i in 0..frames {
            for ch in 0..channels as usize {
                w.write_sample(int_sample(ch, i, bits as u32)).unwrap();
            }
        }
        w.finalize().unwrap();
        buf.into_inner()
    }

    fn write_float(channels: u16, frames: usize) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        let mut w = hound::WavWriter::new(&mut buf, spec(channels, 32, true)).unwrap();
        for i in 0..frames {
            for ch in 0..channels as usize {
                w.write_sample(float_sample(ch, i)).unwrap();
            }
        }
        w.finalize().unwrap();
        buf.into_inner()
    }

    fn open(bytes: Vec<u8>) -> AudioDecoder {
        AudioDecoder::try_new(Cursor::new(bytes), Some("wav")).unwrap()
    }

    fn check_int(channels: u16, bits: u16) {
        let mut dec = open(write_int(channels, bits, FRAMES));
        assert_eq!(dec.info().original_channels as u16, channels);
        let planar = dec.read_all_planar(FRAMES).unwrap();
        assert_eq!(planar.len(), channels as usize);
        // symphonia scales signed ints by 2^(bits-1)
        let scale = (1u64 << (bits - 1)) as f64;
        for (ch, plane) in planar.iter().enumerate() {
            assert_eq!(plane.len(), FRAMES);
            for (i, &s) in plane.iter().enumerate() {
                assert_eq!(
                    s,
                    int_sample(ch, i, bits as u32) as f64 / scale,
                    "ch{ch} i{i}"
                );
            }
        }
    }

    fn check_float(channels: u16) {
        let mut dec = open(write_float(channels, FRAMES));
        let planar = dec.read_all_planar(FRAMES).unwrap();
        assert_eq!(planar.len(), channels as usize);
        for (ch, plane) in planar.iter().enumerate() {
            assert_eq!(plane.len(), FRAMES);
            for (i, &s) in plane.iter().enumerate() {
                assert_eq!(s, float_sample(ch, i) as f64, "ch{ch} i{i}");
            }
        }
    }

    #[test]
    fn planar_int16() {
        check_int(1, 16);
        check_int(3, 16);
    }

    #[test]
    fn planar_int24() {
        check_int(1, 24);
        check_int(3, 24);
    }

    #[test]
    fn planar_float32() {
        check_float(1);
        check_float(3);
    }

    #[test]
    fn one_frame_over_limit_errors() {
        let mut dec = open(write_int(3, 16, FRAMES + 1));
        let err = dec.read_all_planar(FRAMES).unwrap_err();
        assert!(matches!(err, FormatError::StreamTooLong { max_frames } if max_frames == FRAMES));
    }

    #[test]
    fn exactly_max_frames_succeeds() {
        let mut dec = open(write_int(2, 16, FRAMES));
        let planar = dec.read_all_planar(FRAMES).unwrap();
        assert!(planar.iter().all(|p| p.len() == FRAMES));
    }

    #[test]
    fn zero_max_frames_rejects_nonempty() {
        let mut dec = open(write_int(1, 16, 1));
        assert!(dec.read_all_planar(0).is_err());
    }

    #[test]
    fn extensible_wav() {
        // hound writes WAVE_FORMAT_EXTENSIBLE for 3-channel 24-bit PCM.
        let bytes = write_int(3, 24, 100);
        let tag = u16::from_le_bytes([bytes[20], bytes[21]]);
        assert_eq!(tag, 0xFFFE, "hound should emit WAVE_FORMAT_EXTENSIBLE here");
        let mut dec = open(bytes);
        let planar = dec.read_all_planar(100).unwrap();
        assert_eq!(planar.len(), 3);
        assert_eq!(planar[2].len(), 100);
    }
}
