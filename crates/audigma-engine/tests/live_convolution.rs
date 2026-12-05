//! The convolution hook of `LivePipeline`: a bank is checked when handed over, the stream runs with the
//! stage, and a planned stop drains it.

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audigma_dsp::convolution::CompiledConvolution;
use audigma_dsp::{PcmRateHz, PreampMode};
use audigma_engine::live_pipeline::{
    DaemonControlHandle, DaemonOutputFormat, DaemonState, LivePipeline,
};
use audigma_engine::traits::{AudioOutput, EngineError, MockAudioInput};
use audigma_engine::{ConvolutionBank, StreamExitReason};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, Settings};

#[derive(Default)]
struct Sink {
    bytes: usize,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl AudioOutput for Sink {}

fn bank(rate: PcmRateHz, channels: usize) -> Arc<ConvolutionBank> {
    let ir: Vec<f64> = (0..3000)
        .map(|i| 0.2 * (-(i as f64) / 500.0).exp() * (i as f64 * 0.3).cos())
        .collect();
    let compiled =
        CompiledConvolution::compile(rate.get(), &vec![ir; channels], 0, PreampMode::Auto).unwrap();
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), Arc::new(compiled)).unwrap();
    Arc::new(bank)
}

#[test]
fn with_convolution_checks_the_bank_against_the_pipeline() {
    let rate = PcmRateHz::PCM_44100;
    let pipeline =
        LivePipeline::prepare(Settings::default_offline(OutputContainer::Raw), rate).unwrap();
    let running = pipeline.intermediate_rate();
    let channels = usize::from(pipeline.plan().stream_spec.channels);

    assert!(matches!(
        pipeline
            .clone()
            .with_convolution(Some(bank(PcmRateHz::PCM_96000, channels))),
        Err(EngineError::ConvolutionRateMissing { .. })
    ));
    assert!(matches!(
        pipeline
            .clone()
            .with_convolution(Some(bank(running, channels + 1))),
        Err(EngineError::ConvolutionChannelMismatch { .. })
    ));
    assert!(
        pipeline
            .clone()
            .with_convolution(Some(bank(running, channels)))
            .is_ok()
    );
    assert!(pipeline.with_convolution(None).is_ok());
}

/// The stream runs with the stage and a stop ends it (the drain length itself is covered by
/// `convolution_stage::drain_covers_the_convolution_latency`).
#[test]
fn streaming_with_convolution_runs_and_drains() {
    let rate = PcmRateHz::PCM_44100;
    let pipeline =
        LivePipeline::prepare(Settings::default_offline(OutputContainer::Raw), rate).unwrap();
    let pipeline = pipeline
        .clone()
        .with_convolution(Some(bank(
            pipeline.intermediate_rate(),
            usize::from(pipeline.plan().stream_spec.channels),
        )))
        .unwrap();

    let frames = 44_100;
    let info = AudioStreamInfo::new_pcm(rate, 2, Some(frames as u64), Some(32));
    let mut input = MockAudioInput::new(info, vec![0.1; frames], vec![0.1; frames], false);
    let mut output = Sink::default();
    let control = DaemonControlHandle::new(
        44100,
        DaemonOutputFormat::Dsd,
        11_289_600,
        "linear, apodization off",
        0.0,
    );
    let thread_control = control.clone();
    let handle =
        std::thread::spawn(move || pipeline.run_streaming(&mut input, &mut output, thread_control));

    let started = Instant::now();
    while control.get_telemetry().state != DaemonState::Running
        && started.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(50));
    control.stop();
    let result = handle.join().expect("stream thread");
    assert_eq!(result.unwrap(), StreamExitReason::Stopped);
    assert_eq!(control.get_telemetry().state, DaemonState::Stopped);
}
