//! The live pipeline reports the crossfeed stage in telemetry (`DaemonTelemetry::crossfeed`): the
//! preamp is that of the design the stage settles on, whatever the loop has dispatched so far.

use audigma_dsp::crossfeed::CrossfeedParams;
use audigma_dsp::rates::PcmRateHz;
use audigma_engine::live_pipeline::{DaemonControlHandle, DaemonOutputFormat, LivePipeline};
use audigma_engine::traits::{
    AudioInput, AudioOutput, DsdDecodeConfig, EngineError, MockAudioInput,
};
use audigma_engine::{CrossfeedSlew, CrossfeedTelemetry};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, Settings};
use std::io::Write;
use std::time::{Duration, Instant};

/// Discards the output.
#[derive(Default)]
struct NullSink;

impl Write for NullSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl AudioOutput for NullSink {}

/// Switches the crossfeed on at the first write, so the stage glides in from the bypass while the
/// stream is already running.
struct Sink {
    control: DaemonControlHandle,
    target: CrossfeedParams,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.control.crossfeed().is_none() {
            self.control.set_crossfeed(Some(self.target)).unwrap();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl AudioOutput for Sink {}

/// Streams `frames` frames of a non-looping mock input (then the input runs dry and the loop idles),
/// switching the crossfeed to `params` after the first tile, and returns the crossfeed telemetry once
/// the stream has finished and the loop has idled for a while.
fn run_then_idle(params: CrossfeedParams, frames: usize) -> Option<CrossfeedTelemetry> {
    let rate = PcmRateHz::new(44100).unwrap();
    let pipeline =
        LivePipeline::prepare(Settings::default_offline(OutputContainer::Raw), rate).unwrap();
    let info = AudioStreamInfo::new_pcm(rate, 2, Some(frames as u64), Some(32));
    let mut input = MockAudioInput::new(info, vec![0.1; frames], vec![0.1; frames], false);
    let control = DaemonControlHandle::new(
        44100,
        DaemonOutputFormat::Dsd,
        11289600,
        "linear, apodization off",
        0.0,
    );
    let ctrl = control.clone();
    let mut sink = Sink {
        control: control.clone(),
        target: params,
    };
    let handle = std::thread::spawn(move || pipeline.run_streaming(&mut input, &mut sink, ctrl));
    let deadline = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = control.get_telemetry().crossfeed;
    control.stop();
    let _ = handle.join().unwrap();
    status
}

#[test]
fn a_stream_ending_mid_glide_still_reports_the_settled_preamp() {
    let target = CrossfeedParams::bauer(700.0, 4.5);
    // 3 tiles of 256 frames: shorter than the 20 ms glide (882 frames at 44.1 kHz).
    let status = run_then_idle(target, 768).expect("the stage is on");
    assert!(status.enabled);
    assert!(
        (status.preamp_db + 1.81).abs() < 0.05,
        "preamp {} dB",
        status.preamp_db
    );
}

/// An endless input that delivers in fragments, raw DSD64 bytes or PCM frames, and every `gap`-th
/// read returns nothing after a short sleep (a quantum that has not arrived yet).
struct Fragmented {
    info: AudioStreamInfo,
    dsd: bool,
    fragment: usize,
    gap: usize,
    reads: usize,
}

impl AudioInput for Fragmented {
    fn info(&self) -> &AudioStreamInfo {
        &self.info
    }

    fn read_stereo(&mut self, _l: &mut [f64], _r: &mut [f64]) -> Result<usize, EngineError> {
        unreachable!("the loop reads channels")
    }

    fn dsd_decode_config(&self) -> Option<DsdDecodeConfig> {
        self.dsd.then_some(DsdDecodeConfig {
            decimation_stages: 4,
            gain_db: 0.0,
        })
    }

    fn read_channels(&mut self, channels: &mut [&mut [f64]]) -> Result<usize, EngineError> {
        self.reads += 1;
        if self.reads.is_multiple_of(self.gap) {
            std::thread::sleep(Duration::from_millis(2));
            return Ok(0);
        }
        let n = channels
            .iter()
            .map(|c| c.len())
            .min()
            .unwrap_or(0)
            .min(self.fragment);
        for (i, c) in channels.iter_mut().enumerate() {
            for (k, x) in c[..n].iter_mut().enumerate() {
                *x = 0.1 * (((k + 7 * i) % 50) as f64 - 25.0) / 25.0;
            }
        }
        Ok(n)
    }

    fn read_dsd_bytes(&mut self, channels: &mut [&mut [u8]]) -> Result<usize, EngineError> {
        self.reads += 1;
        if self.reads.is_multiple_of(self.gap) {
            std::thread::sleep(Duration::from_millis(2));
            return Ok(0);
        }
        let n = channels
            .iter()
            .map(|c| c.len())
            .min()
            .unwrap_or(0)
            .min(self.fragment);
        for c in channels.iter_mut() {
            c[..n].fill(0x69);
        }
        Ok(n)
    }

    fn buffer_fill_secs(&self) -> Option<f64> {
        Some(0.060)
    }

    fn can_rewind(&self) -> bool {
        false
    }

    fn rewind(&mut self) -> Result<(), EngineError> {
        Err(EngineError::TwoPassRequiresSeekableInput)
    }
}

fn dsd256_settings() -> Settings {
    Settings::from_toml_str(
        r#"
schema_version = 1
[input]
backend = "pipewire"
channels = 2
allow_dsd = true
[output]
backend = "alsa"
device = "null"
transport = "native"
[target]
format = "dsd"
rate_family = "source"
dsd_rate = "dsd256"
[gain]
overload_policy = "mute-recover"
[resampler]
drift_correction = "on"
max_clock_drift_ppm = 500
"#,
    )
    .unwrap()
}

/// The preamp the stage settles on for `target` at `rate`.
fn settled_preamp(rate: PcmRateHz, target: CrossfeedParams) -> f64 {
    let mut slew = CrossfeedSlew::new(rate);
    let _ = slew.next(Some(&target), 256);
    slew.preamp_db()
}

/// Streams `input` endlessly, retargets through `targets` while tiles flow and asserts that after
/// each change the status settles on that target's realised preamp and stays there.
fn retarget_while_streaming(input: Fragmented, rate: PcmRateHz, pipeline: LivePipeline) {
    let control = DaemonControlHandle::new(
        rate.get(),
        DaemonOutputFormat::Dsd,
        22579200,
        "linear, apodization off",
        0.0,
    );
    let ctrl = control.clone();
    let mut input = input;
    let handle =
        std::thread::spawn(move || pipeline.run_streaming(&mut input, &mut NullSink, ctrl));
    let bauer = CrossfeedParams::bauer(700.0, 4.5);
    let meier = CrossfeedParams::MEIER;
    let wait_for = |expected: f64| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let c = control.get_telemetry().crossfeed;
            if c.as_ref()
                .is_some_and(|c| c.active && (c.preamp_db - expected).abs() < 1e-9)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "preamp never settled on {expected}: {c:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // It stays: no restart of the glide while the target is unchanged.
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(10));
            let c = control.get_telemetry().crossfeed.unwrap();
            assert!(
                (c.preamp_db - expected).abs() < 1e-9,
                "preamp left {expected}: {c:?}"
            );
        }
    };
    // Let the stream run with the stage off first, so the first change is a glide.
    std::thread::sleep(Duration::from_millis(200));
    for target in [bauer, meier, bauer, meier] {
        control.set_crossfeed(Some(target)).unwrap();
        wait_for(settled_preamp(rate, target));
    }
    control.stop();
    let _ = handle.join().unwrap();
}

#[test]
fn retargeting_a_raw_dsd64_stream_settles_on_the_target_preamp() {
    let rate = PcmRateHz::PCM_176400;
    let pipeline = LivePipeline::prepare(dsd256_settings(), rate).unwrap();
    let info = AudioStreamInfo::new_dsd(audigma_dsp::DsdBitRateHz::DSD64, 2, None);
    for fragment in [300, 4096] {
        let input = Fragmented {
            info,
            dsd: true,
            fragment,
            gap: usize::MAX,
            reads: 0,
        };
        retarget_while_streaming(input, rate, pipeline.clone());
    }
}

#[test]
fn retargeting_a_pcm_stream_with_small_chunks_and_gaps_settles_on_the_target_preamp() {
    let rate = PcmRateHz::new(44100).unwrap();
    let pipeline =
        LivePipeline::prepare(Settings::default_offline(OutputContainer::Raw), rate).unwrap();
    let info = AudioStreamInfo::new_pcm(rate, 2, None, Some(32));
    let input = Fragmented {
        info,
        dsd: false,
        fragment: 100,
        gap: 5,
        reads: 0,
    };
    retarget_while_streaming(input, rate, pipeline);
}
