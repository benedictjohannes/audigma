//! Abstract audio stream input and output traits (`Design.md §3.4`).
//!
//! Pure Rust abstractions with zero OS or C-FFI dependencies, enabling instant
//! unit and integration testing with mock streams and in-memory buffers.

use audigma_format::dop::DopContainerFormat;
use audigma_format::{AudioDecoder, AudioStreamInfo, FormatError};
use std::io::{Cursor, Seek, SeekFrom, Write};
use thiserror::Error;

/// Errors arising from audio engine input, output, or pipeline execution.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("format container or packing error: {0}")]
    Format(#[from] FormatError),

    #[error("DSP filter error: {0}")]
    Fir(#[from] audigma_dsp::FirError),

    #[error("convolution error: {0}")]
    Convolution(#[from] audigma_dsp::convolution::ConvolutionError),

    #[error("modulator error: {0}")]
    Modulator(#[from] audigma_dsp::ModulatorError),

    #[error("settings resolution error: {0}")]
    Settings(#[from] audigma_settings::SettingsError),

    #[error("two-pass peak analysis requires a seekable input stream")]
    TwoPassRequiresSeekableInput,

    #[error("output container '{container}' requires a seekable output stream")]
    SeekableOutputRequired { container: &'static str },

    #[error("unsupported rate conversion from {in_rate} Hz to {out_rate} Hz")]
    UnsupportedRateConversion { in_rate: u32, out_rate: u32 },

    #[error("device '{device}' unavailable: {reason}")]
    DeviceUnavailable { device: String, reason: String },

    #[error("mixer control '{control}' error: {reason}")]
    Mixer { control: String, reason: String },

    #[error("{backend} audio backend error: {message}")]
    AudioBackend {
        backend: &'static str,
        message: String,
    },

    #[error("invalid pipeline topology: {message}")]
    InvalidTopology { message: String },

    #[error("worker thread {channel} error: {reason}")]
    WorkerThread { channel: usize, reason: String },

    #[error("pipeline error: {0}")]
    Pipeline(String),

    #[error(
        "no convolution is prepared for the running rate {rate_hz} Hz (prepared rates: {available:?})"
    )]
    ConvolutionRateMissing { rate_hz: u32, available: Vec<u32> },

    #[error("convolution compiled for {compiled_hz} Hz cannot serve {requested_hz} Hz")]
    ConvolutionRateMismatch { requested_hz: u32, compiled_hz: u32 },

    #[error("convolution has {found} channels, the stream has {expected}")]
    ConvolutionChannelMismatch { expected: usize, found: usize },

    #[error("output device disconnected: {0}")]
    DeviceDisconnected(String),
}

/// Marker a backend attaches to an output `io::Error` to report device loss.
///
/// `AudioOutput` errors travel as `std::io::Error`, so the backend decides what counts as
/// device loss (an errno, a removed graph node, ...) and wraps it with [`DeviceLost::into_io`].
/// The engine looks only for this marker, never at OS error codes, and turns it into
/// [`EngineError::DeviceDisconnected`]. An `io::ErrorKind` alone would be ambiguous: a closed
/// stdout pipe is `BrokenPipe` too, but it is not a lost device.
#[derive(Debug, Error)]
#[error("{0}")]
pub struct DeviceLost(pub String);

impl DeviceLost {
    /// Wraps the marker in an `io::Error` of kind `NotConnected`.
    pub fn into_io(self) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::NotConnected, self)
    }

    /// Returns the marker if `err` carries one.
    pub fn find(err: &std::io::Error) -> Option<&DeviceLost> {
        err.get_ref()
            .and_then(|inner| inner.downcast_ref::<DeviceLost>())
    }
}

/// Volume or mute update event received from an audio input driver (e.g. PipeWire props listener).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VolumeUpdate {
    pub volume_db: Option<f64>,
    pub volume_percent: Option<f64>,
    pub is_muted: Option<bool>,
}

/// DSP configuration for converting an input's raw, MSB-first DSD bytes to
/// the intermediate PCM rate advertised by `AudioInput::info()`.
#[derive(Debug, Clone, Copy)]
pub struct DsdDecodeConfig {
    pub decimation_stages: usize,
    pub gain_db: f64,
}

/// Abstract streaming audio input trait.
pub trait AudioInput: Send {
    /// Returns metadata describing the input audio stream.
    fn info(&self) -> &AudioStreamInfo;

    /// Reads up to `left.len()` stereo PCM frames (normalized in `[-1.0, 1.0]`).
    ///
    /// Slices `left` and `right` must have equal lengths.
    /// Returns `Ok(frames_read)`. Returns `Ok(0)` when end-of-stream (EOF) is reached.
    fn read_stereo(&mut self, left: &mut [f64], right: &mut [f64]) -> Result<usize, EngineError>;

    /// Reads up to `channels[0].len()` multi-channel PCM frames (normalized in `[-1.0, 1.0]`).
    fn read_channels(&mut self, channels: &mut [&mut [f64]]) -> Result<usize, EngineError> {
        if channels.len() == 2 {
            let (first, second) = channels.split_at_mut(1);
            self.read_stereo(first[0], second[0])
        } else {
            Err(EngineError::InvalidTopology {
                message: format!(
                    "audio input driver does not support {} channels",
                    channels.len()
                ),
            })
        }
    }

    /// Reads up to `channels[0].len()` DSD bytes for each channel when `info().is_dsd()`.
    ///
    /// Slices in `channels` must have equal lengths.
    /// Returns `Ok(bytes_read)`. Returns `Ok(0)` when end-of-stream (EOF) is reached.
    fn read_dsd_bytes(&mut self, channels: &mut [&mut [u8]]) -> Result<usize, EngineError> {
        let _ = channels;
        Err(EngineError::InvalidTopology {
            message: "audio input driver does not support raw DSD reading".into(),
        })
    }

    /// Returns container audio metadata (tags, cover art) if present.
    fn metadata(&self) -> Option<&audigma_format::AudioMetadata> {
        None
    }

    /// Opts into raw DSD dispatch to channel workers instead of decoding inside
    /// `read_channels`. The input remains responsible only for byte ordering,
    /// channel splitting, queue accounting, and preroll on this path.
    ///
    /// Returning `None` preserves the decoded-PCM input path for adapters that
    /// cannot expose raw DSD or have additional decoding requirements.
    fn dsd_decode_config(&self) -> Option<DsdDecodeConfig> {
        None
    }

    /// How far [`read_stereo`](Self::read_stereo) / [`read_channels`](Self::read_channels) delay
    /// the source, in frames at `info().sample_rate`: the group delay of a decoder inside the input,
    /// such as a DSF reader that decimates DSD to PCM. Offline conversion adds it to the pipeline's
    /// latency when it consumes this decoded PCM, so the output stays aligned with the source
    /// (`Design.md §3.4`). Raw DSD bytes ([`read_dsd_bytes`](Self::read_dsd_bytes)) are not
    /// delayed: the workers' decoder is counted by the pipeline itself. 0 by default.
    fn decode_delay_frames(&self) -> f64 {
        0.0
    }

    /// Returns the pipeline input rate once the negotiated input format differs from the one
    /// last acknowledged through [`Self::set_active_rate`]. The rate may be unchanged: a new
    /// DSD bit rate or a PCM/DSD change at the same rate also requires a rebuild.
    fn check_rate_change(&self) -> Option<audigma_dsp::PcmRateHz> {
        None
    }

    /// Checks if a dynamic volume or mute update has been received from the environment.
    fn check_volume_change(&self) -> Option<VolumeUpdate> {
        None
    }

    /// Pushes audigma's user volume and mute into the input's environment (e.g. the PipeWire
    /// stream's Props). `volume_percent` is on audigma's 0-100 % curve; both fields are set.
    ///
    /// Returns `true` when the input forwards the state and later reports the environment's
    /// resulting state (including echoes of this write) through [`Self::check_volume_change`].
    /// Inputs without such an environment return `false` and are not synchronised.
    fn push_volume(&mut self, _volume: VolumeUpdate) -> bool {
        false
    }

    /// Sets the active generation tag for input buffer filtering.
    fn set_generation(&mut self, _gen: u64) {}

    /// Acknowledges the current input format; the pipeline has been prepared for `rate`.
    fn set_active_rate(&mut self, _rate: audigma_dsp::PcmRateHz) {}

    /// Returns `true` if the input stream supports rewinding for two-pass processing.
    fn can_rewind(&self) -> bool;

    /// Rewinds the stream back to timestamp 0.
    fn rewind(&mut self) -> Result<(), EngineError>;

    /// Returns current input queue buffer fill and capacity `(current_fill, capacity)`, if supported.
    fn buffer_occupancy(&self) -> Option<(usize, usize)> {
        None
    }

    /// Returns the currently buffered input duration in seconds, if supported.
    ///
    /// This is the fill signal for the clock drift estimator: unlike chunk-slot counts it is
    /// independent of the PipeWire quantum and input sample rate.
    ///
    /// A [`InputClock::FreeRunning`] input must report it *continuously*: queued frames plus
    /// the producer's progress since the last chunk arrival at the nominal rate, capped at one
    /// chunk. Queued frames alone step only when the producer has gained a whole read tile
    /// (chunk and tile are commensurate), which hides drift from any window shorter than tens
    /// of minutes (`Design.md §1.5`).
    fn buffer_fill_secs(&self) -> Option<f64> {
        None
    }

    /// Number of input chunks dropped because the producer queue was full.
    fn dropped_chunks(&self) -> u64 {
        0
    }

    /// Number of input buffers/chunks received from the producer.
    fn processed_chunks(&self) -> u64 {
        0
    }

    /// Which clock paces the producer (`Design.md §1.5`). Decides whether drift correction can
    /// act at all: a demand-driven producer shares the output clock, so there is no drift.
    fn input_clock(&self) -> InputClock {
        InputClock::FreeRunning
    }

    /// Takes any real-time log event consumer registered on this input.
    fn take_rt_consumer(&mut self) -> Option<audigma_log::RtLogConsumer> {
        None
    }

    /// Returns the dropped event counter associated with this input's RT logger, if any.
    fn dropped_rt_events(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU64>> {
        None
    }

    /// Returns the decimation error recorder for high-rate audio loop errors, if any.
    fn decimation_recorder(&self) -> Option<std::sync::Arc<audigma_log::DecimationErrorRecorder>> {
        None
    }

    /// The delays this input adds and knows of, when it reports latency to its sources (the
    /// PipeWire sink, `docs/backends/PipeWire.md §5`). `None` for inputs without such sources; the
    /// pipeline then publishes nothing.
    fn latency(&self) -> Option<crate::InputLatency> {
        None
    }

    /// Publishes the running stream's end-to-end delay to the input's sources (its
    /// [`LatencyReport::playback`](crate::LatencyReport::playback)). Called at run start and when
    /// the report changes; never per tile.
    fn publish_latency(&mut self, _report: &crate::LatencyReport) {}
}

/// Clock domain of an input's producer (`Design.md §1.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputClock {
    /// The producer is paced by audigma's consumption (e.g. a driver sink pulled against a
    /// cushion), so it follows the output clock and has no drift of its own.
    DemandDriven,
    /// The producer runs on its own clock; its rate differs from the output clock by a drift.
    /// Requires a continuous [`AudioInput::buffer_fill_secs`].
    FreeRunning,
}

/// Abstract hardware volume bridge for synchronized analog attenuation (`Design.md §1.8`).
pub trait HardwareVolumeBridge: Send {
    /// Sets the hardware playback volume in decibels.
    fn set_volume_db(&mut self, db: f64) -> Result<(), EngineError>;

    /// Sets the hardware mute state.
    fn set_mute(&mut self, muted: bool) -> Result<(), EngineError>;

    /// Returns the hardware volume dB range `(min_db, max_db)` if supported.
    fn get_db_range(&self) -> Option<(f64, f64)> {
        None
    }
}

/// Abstract audio output sink trait with optional seek support.
pub trait AudioOutput: Write + Send {
    /// Returns `true` if this sink supports seeking.
    fn can_seek(&self) -> bool {
        false
    }

    /// Total output underrun/recovery events observed by the backend.
    fn xrun_count(&self) -> u64 {
        0
    }

    /// The clock rate of the graph this output plays into, when the backend runs inside one
    /// (PipeWire) and a cycle has been seen. A rate other than the output's own means the
    /// graph resamples the stream.
    fn graph_rate_hz(&self) -> Option<u32> {
        None
    }

    /// Audio currently queued in the device (not yet played), in microseconds.
    ///
    /// `None` when the backend cannot report it. Feeds the feed-loop headroom diagnostics and
    /// ends the empty-input grace window early, so idle fill starts before the device runs dry.
    fn buffered_us(&self) -> Option<u64> {
        None
    }

    /// Audio the device takes from its buffer at once, in microseconds (PipeWire pulls a
    /// whole quantum per graph cycle). The buffer must hold more than this, on top of the
    /// idle-fill margin, or the next pull underruns. 0 for devices that drain continuously.
    fn pull_us(&self) -> u64 {
        0
    }

    /// The DoP word this sink was opened with, when it negotiated one with a device
    /// (`output.dop_sample_format = "auto"`, `docs/backends/ALSA.md §5`).
    ///
    /// DoP packers must write this word when it is `Some`: it is what the device was opened
    /// for. `None` (files, pipes, non-DoP sinks) leaves the configured word in charge.
    fn dop_format(&self) -> Option<DopContainerFormat> {
        None
    }

    /// The delays this output adds past the pipeline, from nominal (configured or negotiated)
    /// sizes. `None` when the backend cannot tell.
    fn latency(&self) -> Option<crate::OutputLatency> {
        None
    }

    /// Publishes the running stream's capture latency
    /// ([`LatencyReport::capture`](crate::LatencyReport::capture)) to the output's graph, when it
    /// runs in one. Called with [`AudioInput::publish_latency`].
    fn publish_latency(&mut self, _report: &crate::LatencyReport) {}

    /// Seeks to an offset in this sink. Fails with `ErrorKind::Unsupported` if not seekable.
    fn seek_sink(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "seeking is not supported on this output sink",
        ))
    }
}

// A borrowed sink is a sink: lets a caller hand `&mut device` to a pipeline (which boxes its
// output) without hiding what the device reports, such as its negotiated DoP word.
impl<T: AudioOutput + ?Sized> AudioOutput for &mut T {
    fn can_seek(&self) -> bool {
        (**self).can_seek()
    }

    fn xrun_count(&self) -> u64 {
        (**self).xrun_count()
    }

    fn graph_rate_hz(&self) -> Option<u32> {
        (**self).graph_rate_hz()
    }

    fn buffered_us(&self) -> Option<u64> {
        (**self).buffered_us()
    }

    fn pull_us(&self) -> u64 {
        (**self).pull_us()
    }

    fn dop_format(&self) -> Option<DopContainerFormat> {
        (**self).dop_format()
    }

    fn latency(&self) -> Option<crate::OutputLatency> {
        (**self).latency()
    }

    fn publish_latency(&mut self, report: &crate::LatencyReport) {
        (**self).publish_latency(report)
    }

    fn seek_sink(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        (**self).seek_sink(pos)
    }
}

// Implement `std::io::Seek` for `Box<dyn AudioOutput>` so container writers (DSF, WAV)
// that require `W: Write + Seek` can wrap a boxed `AudioOutput`.
impl Seek for dyn AudioOutput + '_ {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.seek_sink(pos)
    }
}

// Blanket implementations for common standard library types
impl AudioOutput for std::fs::File {
    fn can_seek(&self) -> bool {
        true
    }

    fn seek_sink(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.seek(pos)
    }
}

impl AudioOutput for Cursor<Vec<u8>> {
    fn can_seek(&self) -> bool {
        true
    }

    fn seek_sink(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.seek(pos)
    }
}

/// Wrapper for any `W: Write + Seek + Send` that implements `AudioOutput`.
pub struct SeekableSink<W: Write + Seek + Send>(pub W);

impl<W: Write + Seek + Send> Write for SeekableSink<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write + Seek + Send> AudioOutput for SeekableSink<W> {
    fn can_seek(&self) -> bool {
        true
    }

    fn seek_sink(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

/// Wrapper for non-seekable `W: Write + Send` (e.g. `stdout`, pipes) that implements `AudioOutput`.
pub struct StreamSink<W: Write + Send>(pub W);

impl<W: Write + Send> Write for StreamSink<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write + Send> AudioOutput for StreamSink<W> {
    fn can_seek(&self) -> bool {
        false
    }
}

/// Adapter converting an `AudioDecoder` (from `audigma-format`) into an `AudioInput`.
pub struct DecoderInput {
    decoder: AudioDecoder,
    scratch_left: Vec<f64>,
    scratch_right: Vec<f64>,
    scratch_pos: usize,
}

impl DecoderInput {
    /// Creates a new `DecoderInput` wrapping an `AudioDecoder`.
    pub fn new(decoder: AudioDecoder) -> Self {
        Self {
            decoder,
            scratch_left: Vec::with_capacity(4096),
            scratch_right: Vec::with_capacity(4096),
            scratch_pos: 0,
        }
    }
}

impl AudioInput for DecoderInput {
    fn info(&self) -> &AudioStreamInfo {
        self.decoder.info()
    }

    fn metadata(&self) -> Option<&audigma_format::AudioMetadata> {
        self.decoder.metadata()
    }

    fn read_stereo(&mut self, left: &mut [f64], right: &mut [f64]) -> Result<usize, EngineError> {
        assert_eq!(
            left.len(),
            right.len(),
            "left and right buffer lengths must match"
        );
        let max_to_read = left.len();
        let mut total_filled = 0;

        while total_filled < max_to_read {
            // Drain existing scratch buffer first
            let available = self.scratch_left.len() - self.scratch_pos;
            if available > 0 {
                let to_copy = available.min(max_to_read - total_filled);
                let start = self.scratch_pos;
                let end = start + to_copy;

                left[total_filled..total_filled + to_copy]
                    .copy_from_slice(&self.scratch_left[start..end]);
                right[total_filled..total_filled + to_copy]
                    .copy_from_slice(&self.scratch_right[start..end]);

                self.scratch_pos += to_copy;
                total_filled += to_copy;
                continue;
            }

            // Refill scratch buffer from decoder
            self.scratch_left.clear();
            self.scratch_right.clear();
            self.scratch_pos = 0;

            let frames_read = self
                .decoder
                .read_stereo_chunk(&mut self.scratch_left, &mut self.scratch_right)?;

            if frames_read == 0 {
                // Clean EOF reached
                break;
            }
        }

        Ok(total_filled)
    }

    fn can_rewind(&self) -> bool {
        true
    }

    fn rewind(&mut self) -> Result<(), EngineError> {
        self.scratch_left.clear();
        self.scratch_right.clear();
        self.scratch_pos = 0;
        self.decoder.rewind()?;
        Ok(())
    }
}

/// In-memory mock audio input stream for unit testing.
pub struct MockAudioInput {
    info: AudioStreamInfo,
    channels: Vec<Vec<f64>>,
    dsd_channels: Vec<Vec<u8>>,
    pos: usize,
    dsd_pos: usize,
    allow_rewind: bool,
    pending_rate: Option<audigma_dsp::PcmRateHz>,
    pending_volume: std::sync::Arc<std::sync::Mutex<Option<VolumeUpdate>>>,
    generation: u64,
    /// `Some` once [`Self::with_volume_push`] is called: records pushes and echoes them back.
    volume_push: Option<std::sync::Arc<std::sync::Mutex<Vec<VolumeUpdate>>>>,
}

impl MockAudioInput {
    /// Creates a new in-memory `MockAudioInput` with given stereo sample channels.
    pub fn new(info: AudioStreamInfo, left: Vec<f64>, right: Vec<f64>, allow_rewind: bool) -> Self {
        assert_eq!(
            left.len(),
            right.len(),
            "left and right channel lengths must match"
        );
        Self {
            info,
            channels: vec![left, right],
            dsd_channels: Vec::new(),
            pos: 0,
            dsd_pos: 0,
            allow_rewind,
            pending_rate: None,
            pending_volume: std::sync::Arc::new(std::sync::Mutex::new(None)),
            generation: 1,
            volume_push: None,
        }
    }

    /// Creates a new in-memory `MockAudioInput` carrying raw DSD byte streams.
    pub fn new_dsd(
        info: AudioStreamInfo,
        left_bytes: Vec<u8>,
        right_bytes: Vec<u8>,
        allow_rewind: bool,
    ) -> Self {
        assert_eq!(
            left_bytes.len(),
            right_bytes.len(),
            "left and right DSD channel byte lengths must match"
        );
        Self {
            info,
            channels: Vec::new(),
            dsd_channels: vec![left_bytes, right_bytes],
            pos: 0,
            dsd_pos: 0,
            allow_rewind,
            pending_rate: None,
            pending_volume: std::sync::Arc::new(std::sync::Mutex::new(None)),
            generation: 1,
            volume_push: None,
        }
    }

    /// Creates a new in-memory `MockAudioInput` with arbitrary channel count.
    pub fn new_multichannel(
        info: AudioStreamInfo,
        channels: Vec<Vec<f64>>,
        allow_rewind: bool,
    ) -> Self {
        if !channels.is_empty() {
            let len = channels[0].len();
            for ch in &channels {
                assert_eq!(ch.len(), len, "all channel lengths must match");
            }
        }
        Self {
            info,
            channels,
            dsd_channels: Vec::new(),
            pos: 0,
            dsd_pos: 0,
            allow_rewind,
            pending_rate: None,
            pending_volume: std::sync::Arc::new(std::sync::Mutex::new(None)),
            generation: 1,
            volume_push: None,
        }
    }

    /// Simulates a dynamic sample rate change from upstream.
    pub fn simulate_rate_change(&mut self, new_rate: audigma_dsp::PcmRateHz) {
        self.pending_rate = Some(new_rate);
    }

    /// Simulates a dynamic volume or mute change from upstream.
    pub fn simulate_volume_change(&self, update: VolumeUpdate) {
        *self.pending_volume.lock().unwrap() = Some(update);
    }

    /// Makes the mock behave like a PipeWire stream: [`AudioInput::push_volume`] is accepted,
    /// recorded, and echoed back as a volume report. Returns the record of pushed updates.
    pub fn with_volume_push(
        mut self,
    ) -> (Self, std::sync::Arc<std::sync::Mutex<Vec<VolumeUpdate>>>) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        self.volume_push = Some(log.clone());
        (self, log)
    }
}

impl AudioInput for MockAudioInput {
    fn info(&self) -> &AudioStreamInfo {
        &self.info
    }

    fn dsd_decode_config(&self) -> Option<DsdDecodeConfig> {
        if self.dsd_channels.is_empty() {
            return None;
        }
        let stages = self
            .info
            .dsd_bit_rate?
            .power_of_two_decimation_stages_to(self.info.sample_rate)?;
        Some(DsdDecodeConfig {
            decimation_stages: stages as usize,
            gain_db: 0.0,
        })
    }

    fn read_stereo(&mut self, left: &mut [f64], right: &mut [f64]) -> Result<usize, EngineError> {
        self.read_channels(&mut [left, right])
    }

    fn read_channels(&mut self, channels: &mut [&mut [f64]]) -> Result<usize, EngineError> {
        if channels.is_empty() || self.channels.is_empty() {
            return Ok(0);
        }
        let total_available = self.channels[0].len();
        if self.pos >= total_available {
            return Ok(0);
        }

        let max_to_read = channels.iter().map(|s| s.len()).min().unwrap_or(0);
        let to_read = (total_available - self.pos).min(max_to_read);

        for (c, ch_slice) in channels.iter_mut().enumerate() {
            if c < self.channels.len() {
                ch_slice[..to_read]
                    .copy_from_slice(&self.channels[c][self.pos..self.pos + to_read]);
            } else {
                ch_slice[..to_read].fill(0.0);
            }
        }

        self.pos += to_read;
        Ok(to_read)
    }

    fn read_dsd_bytes(&mut self, channels: &mut [&mut [u8]]) -> Result<usize, EngineError> {
        if self.dsd_channels.is_empty() {
            return Err(EngineError::InvalidTopology {
                message: "mock audio input has no DSD channels".into(),
            });
        }
        let total = self.dsd_channels[0].len();
        let remaining = total.saturating_sub(self.dsd_pos);
        if remaining == 0 {
            return Ok(0);
        }
        let max_bytes = channels.iter().map(|s| s.len()).min().unwrap_or(0);
        let to_copy = max_bytes.min(remaining);
        for (c, ch_slice) in channels.iter_mut().enumerate() {
            if c < self.dsd_channels.len() {
                ch_slice[..to_copy]
                    .copy_from_slice(&self.dsd_channels[c][self.dsd_pos..self.dsd_pos + to_copy]);
            } else {
                ch_slice[..to_copy].fill(0);
            }
        }
        self.dsd_pos += to_copy;
        Ok(to_copy)
    }

    fn check_rate_change(&self) -> Option<audigma_dsp::PcmRateHz> {
        self.pending_rate
    }

    fn check_volume_change(&self) -> Option<VolumeUpdate> {
        self.pending_volume.lock().unwrap().take()
    }

    fn push_volume(&mut self, volume: VolumeUpdate) -> bool {
        let Some(log) = &self.volume_push else {
            return false;
        };
        log.lock().unwrap().push(volume);
        *self.pending_volume.lock().unwrap() = Some(volume);
        true
    }

    fn set_generation(&mut self, generation_tag: u64) {
        self.generation = generation_tag;
    }

    fn set_active_rate(&mut self, rate: audigma_dsp::PcmRateHz) {
        self.info.sample_rate = rate;
        self.pending_rate = None;
    }

    fn can_rewind(&self) -> bool {
        self.allow_rewind
    }

    fn rewind(&mut self) -> Result<(), EngineError> {
        if !self.allow_rewind {
            return Err(EngineError::Pipeline(
                "mock stream does not support rewinding".into(),
            ));
        }
        self.pos = 0;
        self.dsd_pos = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audigma_dsp::PcmRateHz;

    #[test]
    fn test_mock_audio_input_chunked_reads_and_rewind() {
        let info = AudioStreamInfo::new_pcm(PcmRateHz::PCM_44100, 2, Some(10), Some(16));
        let left = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
        let right = vec![-1.0, -2.0, -3.0, -4.0, -5.0, -6.0, -7.0, -8.0, -9.0, -10.0];

        let mut input = MockAudioInput::new(info, left, right, true);
        assert!(input.can_rewind());

        let mut b_l = [0.0; 4];
        let mut b_r = [0.0; 4];

        let n1 = input.read_stereo(&mut b_l, &mut b_r).unwrap();
        assert_eq!(n1, 4);
        assert_eq!(b_l, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(b_r, [-1.0, -2.0, -3.0, -4.0]);

        let n2 = input.read_stereo(&mut b_l, &mut b_r).unwrap();
        assert_eq!(n2, 4);
        assert_eq!(b_l, [5.0, 6.0, 7.0, 8.0]);

        let n3 = input.read_stereo(&mut b_l, &mut b_r).unwrap();
        assert_eq!(n3, 2);
        assert_eq!(&b_l[..2], &[9.0, 10.0]);

        let n4 = input.read_stereo(&mut b_l, &mut b_r).unwrap();
        assert_eq!(n4, 0);

        // Rewind and re-read
        input.rewind().unwrap();
        let n5 = input.read_stereo(&mut b_l, &mut b_r).unwrap();
        assert_eq!(n5, 4);
        assert_eq!(b_l, [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn test_mock_audio_input_dsd_reads_and_rewind() {
        let dsd_rate = audigma_dsp::DsdBitRateHz::DSD64;
        let info = AudioStreamInfo::new_dsd(dsd_rate, 2, Some(32));
        let left_bytes = vec![0x05, 0xFA, 0x69, 0x69];
        let right_bytes = vec![0x05, 0xFA, 0x69, 0x69];

        let mut input =
            MockAudioInput::new_dsd(info, left_bytes.clone(), right_bytes.clone(), true);
        assert!(input.info().is_dsd());

        let mut b_l = [0u8; 2];
        let mut b_r = [0u8; 2];

        let n1 = input.read_dsd_bytes(&mut [&mut b_l, &mut b_r]).unwrap();
        assert_eq!(n1, 2);
        assert_eq!(&b_l[..2], &[0x05, 0xFA]);
        assert_eq!(&b_r[..2], &[0x05, 0xFA]);

        input.rewind().unwrap();
        let mut b_all_l = [0u8; 4];
        let mut b_all_r = [0u8; 4];
        let n2 = input
            .read_dsd_bytes(&mut [&mut b_all_l, &mut b_all_r])
            .unwrap();
        assert_eq!(n2, 4);
        assert_eq!(&b_all_l[..], &left_bytes[..]);
        assert_eq!(&b_all_r[..], &right_bytes[..]);
    }

    #[test]
    fn test_sinks_seek_support() {
        let mut buf = Cursor::new(Vec::new());
        let mut seekable = SeekableSink(&mut buf);
        assert!(seekable.can_seek());
        assert!(seekable.seek_sink(SeekFrom::Start(10)).is_ok());

        let mut out = Vec::new();
        let mut stream = StreamSink(&mut out);
        assert!(!stream.can_seek());
        assert!(stream.seek_sink(SeekFrom::Start(10)).is_err());
    }

    #[test]
    fn test_typed_engine_errors_formatting_and_matching() {
        let err1 = EngineError::DeviceUnavailable {
            device: "hw:CARD=DAC,DEV=0".into(),
            reason: "device or resource busy".into(),
        };
        assert_eq!(
            err1.to_string(),
            "device 'hw:CARD=DAC,DEV=0' unavailable: device or resource busy"
        );
        match err1 {
            EngineError::DeviceUnavailable { device, reason } => {
                assert_eq!(device, "hw:CARD=DAC,DEV=0");
                assert_eq!(reason, "device or resource busy");
            }
            _ => panic!("unexpected variant"),
        }

        let err2 = EngineError::Mixer {
            control: "Master".into(),
            reason: "element not found".into(),
        };
        assert_eq!(
            err2.to_string(),
            "mixer control 'Master' error: element not found"
        );
        match err2 {
            EngineError::Mixer { control, reason } => {
                assert_eq!(control, "Master");
                assert_eq!(reason, "element not found");
            }
            _ => panic!("unexpected variant"),
        }

        let err3 = EngineError::AudioBackend {
            backend: "pipewire",
            message: "context connection lost".into(),
        };
        assert_eq!(
            err3.to_string(),
            "pipewire audio backend error: context connection lost"
        );
        match err3 {
            EngineError::AudioBackend { backend, message } => {
                assert_eq!(backend, "pipewire");
                assert_eq!(message, "context connection lost");
            }
            _ => panic!("unexpected variant"),
        }

        let err4 = EngineError::InvalidTopology {
            message: "incompatible rate family cascade".into(),
        };
        assert_eq!(
            err4.to_string(),
            "invalid pipeline topology: incompatible rate family cascade"
        );
        match err4 {
            EngineError::InvalidTopology { message } => {
                assert_eq!(message, "incompatible rate family cascade");
            }
            _ => panic!("unexpected variant"),
        }

        let err5 = EngineError::WorkerThread {
            channel: 1,
            reason: "worker thread 1 terminated unexpectedly".into(),
        };
        assert_eq!(
            err5.to_string(),
            "worker thread 1 error: worker thread 1 terminated unexpectedly"
        );
        match err5 {
            EngineError::WorkerThread { channel, reason } => {
                assert_eq!(channel, 1);
                assert_eq!(reason, "worker thread 1 terminated unexpectedly");
            }
            _ => panic!("unexpected variant"),
        }
    }
}
