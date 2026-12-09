//! Worker execution and dispatch histograms: one sample per compute tile, persisted
//! across `reconfigure`, none for reset/reconfigure commands.

use audigma_dsp::config::{AppliedApodization, FilterPhase};
use audigma_dsp::rates::PcmRateHz;
use audigma_dsp::{Apodization, SampleFormat, TargetRateSpec};
use audigma_engine::GainRamp;
use audigma_engine::TileProcessorExtras;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::timing::{MaxSlot, TimingTracker};
use audigma_engine::traits::DsdDecodeConfig;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
};

const CHANNELS: usize = 3;
const FRAMES: usize = 256;

#[test]
fn pool_records_one_sample_per_worker_and_dispatch_per_tile() {
    let mut pool = ChannelWorkerPool::new(
        CHANNELS,
        FilterPhase::Linear,
        AppliedApodization::Off,
        2,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        None,
    )
    .unwrap();
    let timings = pool.timings();
    assert_eq!(timings.worker_count(), CHANNELS);
    let mut tracker = TimingTracker::new(timings.clone(), MaxSlot::Health);

    let block = vec![0.1f64; FRAMES];
    let inputs: Vec<&[f64]> = (0..CHANNELS).map(|_| block.as_slice()).collect();
    for _ in 0..10 {
        pool.process_tile_pcm(&inputs).unwrap();
    }
    pool.reset().unwrap(); // not a compute tile

    let r = tracker.window();
    assert_eq!(r.dispatch.count, 10);
    assert_eq!(r.worker.count, 10 * CHANNELS as u64);
    assert!(r.per_worker.iter().all(|s| s.count == 10));
    assert!(r.worker.max_us >= r.worker.p50_us);
    assert!(r.dispatch.max_us >= r.worker.p50_us.min(1));

    pool.reconfigure(
        FilterPhase::Linear,
        AppliedApodization::Off,
        3,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    pool.process_tile_pcm(&inputs).unwrap();
    let r = tracker.window();
    assert_eq!(r.dispatch.count, 1, "reconfigure is not a timed tile");
    assert_eq!(r.worker_cumulative.count, 11 * CHANNELS as u64);
}

/// Pass 1 of a two-pass run feeds raw DSD through the interpolated-only command; its execution
/// time must reach the worker histograms like any other compute tile.
#[test]
fn interpolated_dsd_input_tiles_are_timed() {
    let target = TargetRateSpec::Pcm {
        rate: PcmRateHz::PCM_44100,
        sample_format: SampleFormat::F64,
    };
    let topology = PipelineTopology::resolve(PcmRateHz::PCM_44100, target).unwrap();
    let config = InputDspConfig {
        pcm_decimation_stages: topology.decimation_stages,
        dsd: Some(DsdDecodeConfig {
            decimation_stages: 6,
            gain_db: 0.0,
        }),
        resampling: InputResampling::None,
    };
    let mut processor = TileProcessor::new_with_input(
        1,
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        None,
        false,
        config,
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let mut tracker = TimingTracker::new(processor.timings(), MaxSlot::Health);

    let bytes = processor.input_dsd_byte_capacity();
    let block: Vec<u8> = (0..bytes).map(|i| (i * 37) as u8).collect();
    let frames = processor.dsd_baseband_frames(bytes).unwrap();
    let gains = vec![FrameGain::Preserve; frames];
    for _ in 0..4 {
        processor
            .process_input_dsd_interpolated(
                &[block.as_slice()],
                InputTileControls {
                    frame_gains: &gains,
                    gain: GainRamp::constant(1.0),
                    drift_ppm: 0.0,
                    eq: EqControls::none(),
                    loudness: None,
                    crossfeed: None,
                    hook: audigma_engine::HookControls::none(),
                    dsd_safety_margin_db: 0.0,
                },
            )
            .unwrap();
    }
    let r = tracker.window();
    assert_eq!(r.worker.count, 4);
    assert_eq!(r.dispatch.count, 4);
    assert!(r.worker.max_us > 0, "worker execution time not recorded");
}
