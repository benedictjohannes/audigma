//! The input-stage delay `TileProcessor` reports, checked with an impulse observed at the EQ site.
//!
//! Method: the processors here have no interpolation stages and a PCM target, so the cascade
//! copies its input and has no DC blocker: `channel_pcm` of every `_interpolated` dispatch is the
//! signal at the EQ site. An impulse at input frame `n` must then peak at EQ sample
//! `n * f_eq / f_in + delay` (`InputStageDelay`). Every input filter is a symmetric FIR, so where
//! that position is a whole sample the response is symmetric about it; elsewhere its largest
//! sample is the nearest one. Raw DSD has no isolated impulse: one flipped bit against the same
//! stream unflipped differs by `2 * h`, the filters being linear after unpacking.

use audigma_dsp::{
    Apodization, AppliedApodization, FilterPhase, PcmRateHz, SampleFormat, TargetRateSpec,
};
use audigma_engine::GainRamp;
use audigma_engine::TileProcessorExtras;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::traits::DsdDecodeConfig;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputStageDelay,
    InputTileControls,
};

const FRAMES: usize = 256;

enum Source {
    Pcm,
    /// Raw DSD decoded with this many stages.
    Dsd(usize),
}

/// A processor whose cascade is a copy (no stages, PCM target at the running rate).
fn processor(
    decoded_rate: PcmRateHz,
    running_rate: PcmRateHz,
    source: &Source,
    phase: FilterPhase,
) -> TileProcessor {
    let target = TargetRateSpec::Pcm {
        rate: running_rate,
        sample_format: SampleFormat::F64,
    };
    let topology = PipelineTopology::resolve(decoded_rate, target).unwrap();
    assert_eq!(topology.cascade_stages, 0);
    let config = InputDspConfig {
        pcm_decimation_stages: topology.decimation_stages,
        dsd: match source {
            Source::Pcm => None,
            Source::Dsd(stages) => Some(DsdDecodeConfig {
                decimation_stages: *stages,
                gain_db: 0.0,
            }),
        },
        resampling: if topology.requires_rational_src {
            InputResampling::Rational {
                input_rate: decoded_rate,
                output_rate: running_rate,
            }
        } else {
            InputResampling::None
        },
    };
    TileProcessor::new_with_input(
        1,
        phase,
        Apodization::Off,
        topology,
        FRAMES,
        None,
        false,
        config,
        None,
        TileProcessorExtras::default(),
    )
    .unwrap()
}

/// The EQ-site signal for one input block sequence (PCM frames or DSD bytes), flushed with
/// PCM silence.
fn eq_site(processor: &mut TileProcessor, pcm: &[f64], dsd: &[u8]) -> Vec<f64> {
    let gains = vec![FrameGain::Preserve; FRAMES];
    let controls = |frames| InputTileControls {
        frame_gains: &gains[..frames],
        gain: GainRamp::constant(1.0),
        drift_ppm: 0.0,
        eq: EqControls::none(),
        loudness: None,
        crossfeed: None,
        hook: audigma_engine::HookControls::none(),
        dsd_safety_margin_db: 0.0,
    };
    let mut out = Vec::new();
    for block in dsd.chunks(processor.input_dsd_byte_capacity().max(1)) {
        let frames = processor.dsd_baseband_frames(block.len()).unwrap();
        processor
            .process_input_dsd_interpolated(&[block], controls(frames))
            .unwrap();
        out.extend_from_slice(processor.channel_pcm(0));
    }
    let zeros = vec![0.0; processor.input_frame_capacity()];
    for block in pcm
        .chunks(zeros.len())
        .chain(std::iter::repeat_n(&zeros[..], 8))
    {
        let frames = processor.pcm_baseband_frames(block.len()).unwrap();
        processor
            .process_input_pcm_interpolated(&[block], controls(frames))
            .unwrap();
        out.extend_from_slice(processor.channel_pcm(0));
    }
    processor.reset().unwrap();
    out
}

/// Response at the EQ site to a unit impulse at input frame `n` (a DSD bit for raw DSD).
fn impulse_response(
    processor: &mut TileProcessor,
    source: &Source,
    n: usize,
    len: usize,
) -> Vec<f64> {
    match source {
        Source::Pcm => {
            let mut input = vec![0.0; len];
            input[n] = 1.0;
            eq_site(processor, &input, &[])
        }
        Source::Dsd(_) => {
            let base = vec![0x69u8; len / 8];
            let mut flipped = base.clone();
            flipped[n / 8] ^= 0x80 >> (n % 8);
            let a = eq_site(processor, &[], &flipped);
            let b = eq_site(processor, &[], &base);
            a.iter().zip(&b).map(|(a, b)| (a - b).abs() / 2.0).collect()
        }
    }
}

fn argmax(x: &[f64]) -> usize {
    x.iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        .unwrap()
        .0
}

/// Checks the reported delay against impulses at several input frames.
fn check(
    name: &str,
    input_rate: f64,
    decoded_rate: PcmRateHz,
    running_rate: PcmRateHz,
    source: Source,
    symmetry_tolerance: f64,
) {
    let mut delays = Vec::new();
    for phase in [FilterPhase::Linear, FilterPhase::Minimum] {
        let mut processor = processor(decoded_rate, running_rate, &source, phase);
        let reported = processor.input_stage_delay();
        let delay = match source {
            Source::Pcm => reported.pcm,
            Source::Dsd(_) => reported.dsd.unwrap(),
        };
        assert!(delay > 0.0, "{name}: no delay reported");
        delays.push(delay);
        let ratio = f64::from(running_rate.get()) / input_rate;
        let position = |n: usize| n as f64 * ratio + delay;
        // Input-rate samples per EQ-site sample, so the impulses below cover every phase.
        let len = ((4096.0 / ratio) as usize).next_multiple_of(64);
        let start = len / 4;

        // A whole-sample position: the peak is there and the response symmetric about it.
        let whole = (start..start + 4096)
            .find(|&n| (position(n) - position(n).round()).abs() < 1e-6)
            .unwrap_or_else(|| panic!("{name}: no whole-sample position"));
        let response = impulse_response(&mut processor, &source, whole, len);
        let s = position(whole).round() as usize;
        assert_eq!(argmax(&response), s, "{name} {phase:?}: impulse at {whole}");
        let peak = response[s].abs();
        for k in 1..4 {
            let (before, after) = (response[s - k], response[s + k]);
            assert!(
                (before - after).abs() <= symmetry_tolerance * peak,
                "{name} {phase:?}: asymmetric at ±{k}: {before} vs {after}"
            );
        }

        // Any other position: the largest sample is the nearest one.
        let mut checked = 0;
        for n in start..start + 64 {
            let frac = position(n).fract();
            if (frac - 0.5).abs() < 0.1 || frac < 0.1 || frac > 0.9 {
                continue;
            }
            let response = impulse_response(&mut processor, &source, n, len);
            assert_eq!(
                argmax(&response),
                position(n).round() as usize,
                "{name} {phase:?}: impulse at {n}, expected near {}",
                position(n)
            );
            checked += 1;
            if checked == 3 {
                break;
            }
        }
        assert_eq!(checked, 3, "{name}: no fractional positions");
    }
    // The cascade phase does not reach the input stage.
    assert_eq!(delays[0], delays[1], "{name}");
}

#[test]
fn pcm_decimation_delay_matches_an_impulse() {
    check(
        "176.4k -> 44.1k",
        176_400.0,
        PcmRateHz::PCM_176400,
        PcmRateHz::PCM_44100,
        Source::Pcm,
        1e-12,
    );
}

#[test]
fn rational_src_delay_matches_an_impulse() {
    for (from, to) in [
        (PcmRateHz::PCM_48000, PcmRateHz::PCM_44100),
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_48000),
    ] {
        check(
            &format!("{} -> {}", from.get(), to.get()),
            f64::from(from.get()),
            from,
            to,
            Source::Pcm,
            1e-6,
        );
    }
}

#[test]
fn dsd_decimation_delay_matches_an_impulse() {
    // DSD64 decoded straight to 44.1k, and decoded to 176.4k then PCM-decimated to 44.1k.
    for (stages, decoded) in [(6, PcmRateHz::PCM_44100), (4, PcmRateHz::PCM_176400)] {
        check(
            &format!("DSD64 / {}", 1 << stages),
            2_822_400.0,
            decoded,
            PcmRateHz::PCM_44100,
            Source::Dsd(stages),
            1e-12,
        );
    }
}

#[test]
fn no_input_stage_reports_no_delay() {
    let pool = ChannelWorkerPool::new(
        1,
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        PcmRateHz::PCM_44100,
        FRAMES,
        None,
        None,
    )
    .unwrap();
    assert_eq!(pool.input_stage_delay(), InputStageDelay::ZERO);
    let identity = processor(
        PcmRateHz::PCM_44100,
        PcmRateHz::PCM_44100,
        &Source::Pcm,
        FilterPhase::Linear,
    );
    assert_eq!(identity.input_stage_delay().pcm, 0.0);
}
