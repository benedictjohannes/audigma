//! Integration tests for external DSP hooks (S1 frame hook and S2 channel hooks).

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use audigma_dsp::convolution::CompiledConvolution;
use audigma_dsp::{
    Apodization, DsdBitRateHz, DsdMultiplier, FilterPhase, PcmRateHz, PreampMode, SampleFormat,
    TargetRateSpec,
};
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::traits::{DsdDecodeConfig, MockAudioInput, SeekableSink};
use audigma_engine::worker::{
    EqControls, InputDspConfig, InputResampling, InputTileControls, TargetDsdConfig,
};
use audigma_engine::{
    ChannelHook, ConvolutionBank, EngineError, FrameHook, GainRamp, GainSlew, HookControls,
    HookCtx, HookFactory, Linearity, OfflineHookControls, OfflinePipeline, TileProcessorExtras,
};
use audigma_format::AudioStreamInfo;
use audigma_settings::{OutputContainer, OutputTransport, PeakAnalysisMode, Settings};

const FRAMES: usize = 512;

fn build_processor(
    channels: usize,
    decoded_rate: PcmRateHz,
    target: TargetRateSpec,
    dsd_input: Option<DsdDecodeConfig>,
    hooks: Option<&dyn HookFactory>,
    convolution: Option<&ConvolutionBank>,
) -> TileProcessor {
    let topology = PipelineTopology::resolve(decoded_rate, target).unwrap();
    let input_config = InputDspConfig {
        pcm_decimation_stages: topology.decimation_stages,
        dsd: dsd_input,
        resampling: if topology.requires_rational_src {
            InputResampling::Rational {
                input_rate: decoded_rate,
                output_rate: topology.intermediate_rate,
            }
        } else {
            InputResampling::None
        },
    };
    let target_dsd = match target {
        TargetRateSpec::Dsd { bit_rate } => Some(TargetDsdConfig {
            bit_rate,
            modulator_order: 5,
            modulator_ntf: audigma_dsp::ModulatorNtf::default(),
            dither: audigma_dsp::DitherType::Tpdf,
            overload_policy: audigma_dsp::OverloadPolicy::MuteRecover,
            seed_base: 42,
        }),
        TargetRateSpec::Pcm { .. } => None,
    };
    TileProcessor::new_with_input(
        channels,
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        target_dsd,
        false,
        input_config,
        None,
        TileProcessorExtras {
            convolution,
            eq_phase: FilterPhase::Minimum,
            hooks,
            limiter: false,
        },
    )
    .unwrap()
}

fn plain_controls(frames: usize) -> (Vec<FrameGain>, GainRamp) {
    (vec![FrameGain::Preserve; frames], GainRamp::constant(1.0))
}

fn make_controls<'a>(
    gains: &'a [FrameGain],
    gain: GainRamp,
    hook: HookControls<'a>,
) -> InputTileControls<'a> {
    InputTileControls {
        frame_gains: gains,
        gain,
        drift_ppm: 0.0,
        eq: EqControls::none(),
        loudness: None,
        crossfeed: None,
        hook,
        dsd_safety_margin_db: 0.0,
    }
}

struct NoneFactory;
impl HookFactory for NoneFactory {}

// ---------------------------------------------------------------------------
// 1. Bit-identity: no factory vs factory returning Ok(None) everywhere
// ---------------------------------------------------------------------------

#[test]
fn none_factory_is_bit_identical_for_pcm_and_dsd() {
    let left: Vec<f64> = (0..FRAMES).map(|i| 0.3 * (i as f64 * 0.07).sin()).collect();
    let right: Vec<f64> = (0..FRAMES)
        .map(|i| 0.25 * (i as f64 * 0.11).cos())
        .collect();
    let (gains, gain) = plain_controls(FRAMES);

    // PCM input -> PCM target
    {
        let target = TargetRateSpec::Pcm {
            rate: PcmRateHz::PCM_176400,
            sample_format: SampleFormat::F64,
        };
        let mut p0 = build_processor(2, PcmRateHz::PCM_44100, target, None, None, None);
        let mut p1 = build_processor(
            2,
            PcmRateHz::PCM_44100,
            target,
            None,
            Some(&NoneFactory),
            None,
        );

        let n0 = p0
            .process_input_pcm(
                &[&left, &right],
                make_controls(&gains, gain, HookControls::none()),
            )
            .unwrap();
        let n1 = p1
            .process_input_pcm(
                &[&left, &right],
                make_controls(&gains, gain, HookControls::none()),
            )
            .unwrap();
        assert_eq!(n0, n1);
        for ch in 0..2 {
            let a = p0.channel_pcm(ch);
            let b = p1.channel_pcm(ch);
            assert_eq!(a.len(), b.len());
            for (x, y) in a.iter().zip(b) {
                assert_eq!(x.to_bits(), y.to_bits());
            }
        }
    }

    // PCM input -> DSD64 target
    {
        let target = TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD64,
        };
        let mut p0 = build_processor(2, PcmRateHz::PCM_44100, target, None, None, None);
        let mut p1 = build_processor(
            2,
            PcmRateHz::PCM_44100,
            target,
            None,
            Some(&NoneFactory),
            None,
        );

        let n0 = p0
            .process_input_pcm(
                &[&left, &right],
                make_controls(&gains, gain, HookControls::none()),
            )
            .unwrap();
        let n1 = p1
            .process_input_pcm(
                &[&left, &right],
                make_controls(&gains, gain, HookControls::none()),
            )
            .unwrap();
        assert_eq!(n0, n1);
        for ch in 0..2 {
            assert_eq!(p0.channel_dsd(ch), p1.channel_dsd(ch));
        }
    }

    // Raw DSD64 input -> DSD64 target
    {
        let dsd_cfg = DsdDecodeConfig {
            decimation_stages: 6,
            gain_db: 0.0,
        };
        let target = TargetRateSpec::Dsd {
            bit_rate: DsdBitRateHz::DSD64,
        };
        let mut p0 = build_processor(2, PcmRateHz::PCM_44100, target, Some(dsd_cfg), None, None);
        let mut p1 = build_processor(
            2,
            PcmRateHz::PCM_44100,
            target,
            Some(dsd_cfg),
            Some(&NoneFactory),
            None,
        );
        let bytes = p0.input_dsd_byte_capacity();
        let dsd_l = vec![0x69u8; bytes];
        let dsd_r = vec![0x96u8; bytes];
        let bb = p0.dsd_baseband_frames(bytes).unwrap();
        let (dgains, dgain) = plain_controls(bb);

        let n0 = p0
            .process_input_dsd(
                &[&dsd_l, &dsd_r],
                make_controls(&dgains, dgain, HookControls::none()),
            )
            .unwrap();
        let n1 = p1
            .process_input_dsd(
                &[&dsd_l, &dsd_r],
                make_controls(&dgains, dgain, HookControls::none()),
            )
            .unwrap();
        assert_eq!(n0, n1);
        for ch in 0..2 {
            assert_eq!(p0.channel_dsd(ch), p1.channel_dsd(ch));
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Latency propagation & impulse alignment
// ---------------------------------------------------------------------------

struct DelayFrameHook {
    delay: usize,
    queues: Vec<VecDeque<f64>>,
}

impl DelayFrameHook {
    fn new(channels: usize, delay: usize) -> Self {
        Self {
            delay,
            queues: (0..channels)
                .map(|_| VecDeque::from(vec![0.0; delay]))
                .collect(),
        }
    }
}

impl FrameHook for DelayFrameHook {
    fn process(&mut self, channels: &mut [&mut [f64]], _ctx: &HookCtx<'_>) {
        if self.delay == 0 {
            return;
        }
        for (ch, q) in channels.iter_mut().zip(&mut self.queues) {
            for s in ch.iter_mut() {
                q.push_back(*s);
                *s = q.pop_front().unwrap();
            }
        }
    }

    fn reset(&mut self) {
        for q in &mut self.queues {
            for s in q.iter_mut() {
                *s = 0.0;
            }
        }
    }

    fn latency_samples(&self) -> f64 {
        self.delay as f64
    }

    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }

    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct DelayChannelHook {
    delay: usize,
    queue: VecDeque<f64>,
}

impl DelayChannelHook {
    fn new(delay: usize) -> Self {
        Self {
            delay,
            queue: VecDeque::from(vec![0.0; delay]),
        }
    }
}

impl ChannelHook for DelayChannelHook {
    fn process(&mut self, io: &mut [f64], _ctx: &HookCtx<'_>) {
        if self.delay == 0 {
            return;
        }
        for s in io.iter_mut() {
            self.queue.push_back(*s);
            *s = self.queue.pop_front().unwrap();
        }
    }

    fn reset(&mut self) {
        for s in self.queue.iter_mut() {
            *s = 0.0;
        }
    }

    fn latency_samples(&self) -> f64 {
        self.delay as f64
    }

    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }

    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct DelayFactory {
    s1_delay: usize,
    s2_delay: usize,
}

impl HookFactory for DelayFactory {
    fn frame_hook(
        &self,
        channels: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn FrameHook>>, String> {
        Ok(
            (self.s1_delay > 0)
                .then(|| Box::new(DelayFrameHook::new(channels, self.s1_delay)) as _),
        )
    }

    fn channel_hook(
        &self,
        _channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok((self.s2_delay > 0).then(|| Box::new(DelayChannelHook::new(self.s2_delay)) as _))
    }
}

#[test]
fn latency_propagation_and_impulse_alignment() {
    for (decoded_rate, target_rate) in [
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_176400),
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_192000),
    ] {
        let target = TargetRateSpec::Pcm {
            rate: target_rate,
            sample_format: SampleFormat::F64,
        };
        let baseline = build_processor(2, decoded_rate, target, None, None, None);
        let factory = DelayFactory {
            s1_delay: 13,
            s2_delay: 17,
        };
        let mut p = build_processor(2, decoded_rate, target, None, Some(&factory), None);

        let lat0 = baseline.latency(false).unwrap();
        let lat1 = p.latency(false).unwrap();
        let ratio = f64::from(p.cascade_input_rate().get()) / f64::from(decoded_rate.get());
        let mult = p.rate_multiplier() as f64;
        let expected_s1_out = 13.0 * ratio * mult;
        let expected_s2_out = 17.0 * mult;
        assert!(
            ((lat1.input.output_samples - lat0.input.output_samples) - expected_s1_out).abs()
                < 1e-9
        );
        assert!((lat1.hooks.output_samples - expected_s2_out).abs() < 1e-9);
        assert!(
            ((lat1.total.output_samples - lat0.total.output_samples)
                - (expected_s1_out + expected_s2_out))
                .abs()
                < 1e-9
        );
        assert_eq!(p.hook_latency_samples(), 17.0);
        // stage_drain_frames includes S2 (17) but NOT S1 (13).
        let expected_drain = (17.0 * f64::from(p.input_baseband_rate().get())
            / f64::from(p.cascade_input_rate().get()))
        .ceil() as usize;
        assert_eq!(p.stage_drain_frames(), expected_drain);

        // Impulse at sample 0 -> hook shifts the output peak by `expected_s1_out + expected_s2_out`
        // relative to the baseline (no-hook) processor.
        let run_impulse = |proc: &mut TileProcessor| -> usize {
            let mut out = Vec::new();
            for block in 0..4 {
                let mut l = vec![0.0; FRAMES];
                let mut r = vec![0.0; FRAMES];
                if block == 0 {
                    l[0] = 0.8;
                    r[0] = 0.8;
                }
                let (gains, gain) = plain_controls(FRAMES);
                let n = proc
                    .process_input_pcm(&[&l, &r], make_controls(&gains, gain, HookControls::none()))
                    .unwrap();
                assert_eq!(proc.channel_pcm(0).len(), n * proc.rate_multiplier());
                out.extend_from_slice(proc.channel_pcm(0));
            }
            out.iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap())
                .unwrap()
                .0
        };
        let mut base = build_processor(2, decoded_rate, target, None, None, None);
        let base_peak = run_impulse(&mut base);
        let hook_peak = run_impulse(&mut p);
        let expected_shift = (expected_s1_out + expected_s2_out).round() as usize;
        assert!(
            ((hook_peak - base_peak) as isize - expected_shift as isize).abs() <= 1,
            "impulse shifted by {} (base={base_peak}, hook={hook_peak}), expected {expected_shift}",
            hook_peak - base_peak
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Output trim for B > 0 (Design.md §3.4)
// ---------------------------------------------------------------------------

struct GainHook {
    linear_gain: f64,
    bound_db: f64,
}

impl FrameHook for GainHook {
    fn process(&mut self, channels: &mut [&mut [f64]], _ctx: &HookCtx<'_>) {
        for ch in channels {
            for s in ch.iter_mut() {
                *s *= self.linear_gain;
            }
        }
    }
    fn reset(&mut self) {}
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        self.bound_db
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

impl ChannelHook for GainHook {
    fn process(&mut self, io: &mut [f64], _ctx: &HookCtx<'_>) {
        for s in io.iter_mut() {
            *s *= self.linear_gain;
        }
    }
    fn reset(&mut self) {}
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        self.bound_db
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct GainHookFactory {
    s1: Option<(f64, f64)>,
    s2: Option<(f64, f64)>,
}

impl HookFactory for GainHookFactory {
    fn frame_hook(
        &self,
        _channels: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn FrameHook>>, String> {
        Ok(self.s1.map(|(g, b)| {
            Box::new(GainHook {
                linear_gain: g,
                bound_db: b,
            }) as _
        }))
    }

    fn channel_hook(
        &self,
        _channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok(self.s2.map(|(g, b)| {
            Box::new(GainHook {
                linear_gain: g,
                bound_db: b,
            }) as _
        }))
    }
}

#[test]
fn output_trim_cancels_positive_bound_and_leaves_negative_bound_untouched() {
    let target = TargetRateSpec::Pcm {
        rate: PcmRateHz::PCM_44100,
        sample_format: SampleFormat::F64,
    };
    let left: Vec<f64> = (0..FRAMES).map(|i| 0.4 * (i as f64 * 0.05).sin()).collect();
    let right = left.clone();
    let (gains, gain) = plain_controls(FRAMES);

    let mut dry = build_processor(2, PcmRateHz::PCM_44100, target, None, None, None);
    dry.process_input_pcm(
        &[&left, &right],
        make_controls(&gains, gain, HookControls::none()),
    )
    .unwrap();
    let dry_out = dry.channel_pcm(0).to_vec();

    let gain_6db = 10.0_f64.powf(6.0 / 20.0);
    for factory in [
        GainHookFactory {
            s1: Some((gain_6db, 6.0)),
            s2: None,
        },
        GainHookFactory {
            s1: None,
            s2: Some((gain_6db, 6.0)),
        },
    ] {
        let mut p = build_processor(2, PcmRateHz::PCM_44100, target, None, Some(&factory), None);
        p.process_input_pcm(
            &[&left, &right],
            make_controls(&gains, gain, HookControls::none()),
        )
        .unwrap();
        for (a, b) in p.channel_pcm(0).iter().zip(&dry_out) {
            assert!((a - b).abs() < 1e-12, "trimmed {a} != dry {b}");
        }
    }

    // Negative bound (-6 dB) gets no trim (signal stays attenuated by 0.5).
    let atten = GainHookFactory {
        s1: None,
        s2: Some((0.5, -6.0)),
    };
    let mut p = build_processor(2, PcmRateHz::PCM_44100, target, None, Some(&atten), None);
    p.process_input_pcm(
        &[&left, &right],
        make_controls(&gains, gain, HookControls::none()),
    )
    .unwrap();
    for (a, b) in p.channel_pcm(0).iter().zip(&dry_out) {
        assert!((a - 0.5 * b).abs() < 1e-12, "atten {a} != 0.5 * {b}");
    }
}

// ---------------------------------------------------------------------------
// 4. Controls snapshot & HookCtx across subtiles & GainSlew
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
struct TestCtrl {
    tag: u64,
}

#[derive(Clone, Debug)]
struct CtxEntry {
    channel: usize,
    tag: u64,
    offset: usize,
    total: usize,
    gain_frames: usize,
    gain_first: f64,
    gain_last: f64,
}

#[derive(Clone, Default)]
struct CtxLog {
    s1: Arc<Mutex<Vec<CtxEntry>>>,
    s2: Arc<Mutex<Vec<CtxEntry>>>,
}

struct LoggingS1(CtxLog);
impl FrameHook for LoggingS1 {
    fn process(&mut self, channels: &mut [&mut [f64]], ctx: &HookCtx<'_>) {
        let tag = ctx
            .controls
            .and_then(|c| c.downcast_ref::<TestCtrl>())
            .map_or(0, |c| c.tag);
        let len = channels[0].len();
        self.0.s1.lock().unwrap().push(CtxEntry {
            channel: 0,
            tag,
            offset: ctx.offset,
            total: ctx.total,
            gain_frames: ctx.gain_frames,
            gain_first: ctx.gain_at(0),
            gain_last: ctx.gain_at(len - 1),
        });
    }
    fn reset(&mut self) {}
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct LoggingS2(usize, CtxLog);
impl ChannelHook for LoggingS2 {
    fn process(&mut self, io: &mut [f64], ctx: &HookCtx<'_>) {
        let tag = ctx
            .controls
            .and_then(|c| c.downcast_ref::<TestCtrl>())
            .map_or(0, |c| c.tag);
        self.1.s2.lock().unwrap().push(CtxEntry {
            channel: self.0,
            tag,
            offset: ctx.offset,
            total: ctx.total,
            gain_frames: ctx.gain_frames,
            gain_first: ctx.gain_at(0),
            gain_last: ctx.gain_at(io.len() - 1),
        });
    }
    fn reset(&mut self) {}
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct LoggingFactory(CtxLog);
impl HookFactory for LoggingFactory {
    fn frame_hook(
        &self,
        _channels: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn FrameHook>>, String> {
        Ok(Some(Box::new(LoggingS1(self.0.clone()))))
    }

    fn channel_hook(
        &self,
        channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok(Some(Box::new(LoggingS2(channel, self.0.clone()))))
    }
}

#[test]
fn controls_snapshot_and_hook_ctx_across_subtiles_and_gain_slew() {
    let log = CtxLog::default();
    let factory = LoggingFactory(log.clone());
    // DSD64 splits 512 baseband frames into multiple subtiles (DSD_SUBTILE_SAMPLES / 64 = 128).
    let target = TargetRateSpec::Dsd {
        bit_rate: DsdBitRateHz::DSD64,
    };
    let mut p = build_processor(2, PcmRateHz::PCM_44100, target, None, Some(&factory), None);
    let mut slew = GainSlew::new();
    slew.next(0.0, false, 1, 44_100.0);
    let ramp = slew.next(-6.0, false, FRAMES, 44_100.0);

    let gains = vec![FrameGain::Preserve; FRAMES];
    let left = vec![0.1; FRAMES];
    let right = vec![0.1; FRAMES];
    let c1 = TestCtrl { tag: 111 };
    let c2 = TestCtrl { tag: 222 };
    p.process_input_pcm(
        &[&left, &right],
        make_controls(
            &gains,
            ramp,
            HookControls {
                s1: Some(&c1),
                s2: Some(&c2),
            },
        ),
    )
    .unwrap();

    let s1_entries = log.s1.lock().unwrap();
    assert_eq!(s1_entries.len(), 1);
    assert_eq!(s1_entries[0].tag, 111);
    assert_eq!(s1_entries[0].offset, 0);
    assert_eq!(s1_entries[0].total, FRAMES);
    assert_eq!(s1_entries[0].gain_frames, FRAMES);
    assert!((s1_entries[0].gain_first - ramp.gain_at(0)).abs() < 1e-12);
    assert!((s1_entries[0].gain_last - ramp.gain_at(FRAMES - 1)).abs() < 1e-12);

    let s2_entries = log.s2.lock().unwrap();
    for ch in 0..2 {
        let ch_entries: Vec<_> = s2_entries.iter().filter(|e| e.channel == ch).collect();
        assert!(ch_entries.len() >= 2, "expected multiple subtiles");
        for e in &ch_entries {
            assert_eq!(e.tag, 222);
            assert_eq!(e.total, FRAMES);
            assert_eq!(e.gain_frames, FRAMES);
            assert!(e.gain_first >= e.gain_last); // falling ramp
        }
        assert_eq!(ch_entries.first().unwrap().offset, 0);
        assert!((ch_entries.first().unwrap().gain_first - ramp.gain_at(0)).abs() < 1e-12);
        assert!((ch_entries.last().unwrap().gain_last - ramp.gain_at(FRAMES - 1)).abs() < 1e-12);
    }
}

// ---------------------------------------------------------------------------
// 5. Contract validation
// ---------------------------------------------------------------------------

struct BadFactory {
    s1_err: bool,
    s2_err: bool,
    s2_lat: [f64; 2],
    s2_none_ch1: bool,
    bound: f64,
}

impl HookFactory for BadFactory {
    fn frame_hook(
        &self,
        _channels: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn FrameHook>>, String> {
        if self.s1_err {
            return Err("bad s1".into());
        }
        Ok(None)
    }

    fn channel_hook(
        &self,
        channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        if self.s2_err {
            return Err("bad s2".into());
        }
        if self.s2_none_ch1 && channel == 1 {
            return Ok(None);
        }
        struct Custom(f64, f64);
        impl ChannelHook for Custom {
            fn process(&mut self, _io: &mut [f64], _ctx: &HookCtx<'_>) {}
            fn reset(&mut self) {}
            fn latency_samples(&self) -> f64 {
                self.0
            }
            fn peak_gain_bound_db(&self) -> f64 {
                self.1
            }
            fn linearity(&self) -> Linearity {
                Linearity::Lti
            }
        }
        Ok(Some(Box::new(Custom(self.s2_lat[channel], self.bound))))
    }
}

fn try_build(factory: &dyn HookFactory) -> Result<TileProcessor, EngineError> {
    let target = TargetRateSpec::Pcm {
        rate: PcmRateHz::PCM_44100,
        sample_format: SampleFormat::F64,
    };
    let topology = PipelineTopology::resolve(PcmRateHz::PCM_44100, target).unwrap();
    TileProcessor::new_with_input(
        2,
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        None,
        false,
        InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        },
        None,
        TileProcessorExtras {
            convolution: None,
            eq_phase: FilterPhase::Minimum,
            hooks: Some(factory),
            limiter: false,
        },
    )
}

#[test]
fn contract_validation_rejects_invalid_hooks_with_invalid_topology() {
    let cases = [
        BadFactory {
            s1_err: true,
            s2_err: false,
            s2_lat: [0.0, 0.0],
            s2_none_ch1: false,
            bound: 0.0,
        },
        BadFactory {
            s1_err: false,
            s2_err: true,
            s2_lat: [0.0, 0.0],
            s2_none_ch1: false,
            bound: 0.0,
        },
        BadFactory {
            s1_err: false,
            s2_err: false,
            s2_lat: [-1.0, -1.0],
            s2_none_ch1: false,
            bound: 0.0,
        },
        BadFactory {
            s1_err: false,
            s2_err: false,
            s2_lat: [f64::NAN, f64::NAN],
            s2_none_ch1: false,
            bound: 0.0,
        },
        BadFactory {
            s1_err: false,
            s2_err: false,
            s2_lat: [f64::INFINITY, f64::INFINITY],
            s2_none_ch1: false,
            bound: 0.0,
        },
        BadFactory {
            s1_err: false,
            s2_err: false,
            s2_lat: [0.0, 0.0],
            s2_none_ch1: false,
            bound: f64::NAN,
        },
        BadFactory {
            s1_err: false,
            s2_err: false,
            s2_lat: [2.0, 3.0],
            s2_none_ch1: false,
            bound: 0.0,
        },
        BadFactory {
            s1_err: false,
            s2_err: false,
            s2_lat: [4.0, 0.0],
            s2_none_ch1: true,
            bound: 0.0,
        },
    ];
    for case in &cases {
        assert!(
            matches!(try_build(case), Err(EngineError::InvalidTopology { .. })),
            "expected InvalidTopology"
        );
    }

    // Reconfigure also surfaces InvalidTopology cleanly
    let mut p = try_build(&NoneFactory).unwrap();
    let target = TargetRateSpec::Pcm {
        rate: PcmRateHz::PCM_44100,
        sample_format: SampleFormat::F64,
    };
    let topology = PipelineTopology::resolve(PcmRateHz::PCM_44100, target).unwrap();
    let err = p.reconfigure(
        FilterPhase::Linear,
        Apodization::Off,
        topology,
        FRAMES,
        None,
        false,
        Some(InputDspConfig {
            pcm_decimation_stages: 0,
            dsd: None,
            resampling: InputResampling::None,
        }),
        TileProcessorExtras {
            convolution: None,
            eq_phase: FilterPhase::Minimum,
            hooks: Some(&cases[0]),
            limiter: false,
        },
    );
    assert!(matches!(err, Err(EngineError::InvalidTopology { .. })));
}

// ---------------------------------------------------------------------------
// 6. Sanitise before S1
// ---------------------------------------------------------------------------

#[test]
fn non_finite_samples_are_sanitised_to_zero_before_s1() {
    struct AssertFiniteS1;
    impl FrameHook for AssertFiniteS1 {
        fn process(&mut self, channels: &mut [&mut [f64]], _ctx: &HookCtx<'_>) {
            for ch in channels.iter() {
                for s in ch.iter() {
                    assert!(s.is_finite(), "non-finite sample reached S1: {s}");
                }
            }
            assert_eq!(channels[0][0], 0.0);
            assert_eq!(channels[0][1], 0.0);
            assert_eq!(channels[1][2], 0.0);
            assert_eq!(channels[0][3], 0.25);
        }
        fn reset(&mut self) {}
        fn latency_samples(&self) -> f64 {
            0.0
        }
        fn peak_gain_bound_db(&self) -> f64 {
            0.0
        }
        fn linearity(&self) -> Linearity {
            Linearity::Lti
        }
    }
    struct F;
    impl HookFactory for F {
        fn frame_hook(
            &self,
            _channels: usize,
            _rate: PcmRateHz,
            _max_frames: usize,
        ) -> Result<Option<Box<dyn FrameHook>>, String> {
            Ok(Some(Box::new(AssertFiniteS1)))
        }
    }

    let target = TargetRateSpec::Pcm {
        rate: PcmRateHz::PCM_44100,
        sample_format: SampleFormat::F64,
    };
    let mut p = build_processor(2, PcmRateHz::PCM_44100, target, None, Some(&F), None);
    let mut l = vec![0.0; FRAMES];
    let mut r = vec![0.0; FRAMES];
    l[0] = f64::NAN;
    l[1] = f64::INFINITY;
    r[2] = f64::NEG_INFINITY;
    l[3] = 0.25;
    let (gains, gain) = plain_controls(FRAMES);
    p.process_input_pcm(&[&l, &r], make_controls(&gains, gain, HookControls::none()))
        .unwrap();
    assert_eq!(p.channel_pcm(0)[0], 0.0);
    assert_eq!(p.channel_pcm(0)[3], 0.25);
}

// ---------------------------------------------------------------------------
// 7 & 8. Reset scope and Output-only paths skip hooks
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Counters {
    s1_calls: Arc<AtomicUsize>,
    s2_calls: Arc<AtomicUsize>,
    s1_resets: Arc<AtomicUsize>,
    s2_resets: Arc<AtomicUsize>,
}

struct CountingS1(Counters);
impl FrameHook for CountingS1 {
    fn process(&mut self, _channels: &mut [&mut [f64]], _ctx: &HookCtx<'_>) {
        self.0.s1_calls.fetch_add(1, Ordering::Relaxed);
    }
    fn reset(&mut self) {
        self.0.s1_resets.fetch_add(1, Ordering::Relaxed);
    }
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct CountingS2(Counters);
impl ChannelHook for CountingS2 {
    fn process(&mut self, _io: &mut [f64], _ctx: &HookCtx<'_>) {
        self.0.s2_calls.fetch_add(1, Ordering::Relaxed);
    }
    fn reset(&mut self) {
        self.0.s2_resets.fetch_add(1, Ordering::Relaxed);
    }
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }
    fn linearity(&self) -> Linearity {
        Linearity::Lti
    }
}

struct CountingFactory(Counters);
impl HookFactory for CountingFactory {
    fn frame_hook(
        &self,
        _channels: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn FrameHook>>, String> {
        Ok(Some(Box::new(CountingS1(self.0.clone()))))
    }
    fn channel_hook(
        &self,
        _channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok(Some(Box::new(CountingS2(self.0.clone()))))
    }
}

#[test]
fn reset_scope_and_output_only_paths() {
    let c = Counters::default();
    let factory = CountingFactory(c.clone());
    let target = TargetRateSpec::Dsd {
        bit_rate: DsdBitRateHz::DSD64,
    };
    let mut p = build_processor(2, PcmRateHz::PCM_44100, target, None, Some(&factory), None);

    let zeros = vec![0.0; FRAMES];
    p.process_tile_pcm(&[&zeros, &zeros]).unwrap();
    p.process_tile_dsd(&[&zeros, &zeros]).unwrap();
    assert_eq!(c.s1_calls.load(Ordering::Relaxed), 0);
    assert_eq!(c.s2_calls.load(Ordering::Relaxed), 0);

    p.reset_output().unwrap();
    assert_eq!(c.s1_resets.load(Ordering::Relaxed), 0);
    assert_eq!(c.s2_resets.load(Ordering::Relaxed), 2);

    p.reset().unwrap();
    assert_eq!(c.s1_resets.load(Ordering::Relaxed), 1);
    assert_eq!(c.s2_resets.load(Ordering::Relaxed), 4);
}

// ---------------------------------------------------------------------------
// 9. Offline two-pass with nonlinear hooks & composition (Design.md §3.4)
// ---------------------------------------------------------------------------

struct TanhHook {
    homogeneous: bool,
}

impl ChannelHook for TanhHook {
    fn process(&mut self, io: &mut [f64], ctx: &HookCtx<'_>) {
        if self.homogeneous {
            for (i, s) in io.iter_mut().enumerate() {
                let g = ctx.gain_at(i).max(1e-9);
                *s = (*s / g).tanh() * g;
            }
        } else {
            for s in io.iter_mut() {
                *s = s.tanh();
            }
        }
    }
    fn reset(&mut self) {}
    fn latency_samples(&self) -> f64 {
        0.0
    }
    fn peak_gain_bound_db(&self) -> f64 {
        0.0
    }
    fn linearity(&self) -> Linearity {
        Linearity::NonLinear
    }
}

struct TanhFactory {
    homogeneous: bool,
}

impl HookFactory for TanhFactory {
    fn channel_hook(
        &self,
        _channel: usize,
        _rate: PcmRateHz,
        _max_frames: usize,
    ) -> Result<Option<Box<dyn ChannelHook>>, String> {
        Ok(Some(Box::new(TanhHook {
            homogeneous: self.homogeneous,
        })))
    }
}

fn dsd_settings(peak: PeakAnalysisMode) -> Settings {
    let mut settings = Settings::default_offline(OutputContainer::Dsf);
    let target = settings.target.as_mut().unwrap();
    target.dsd_rate = Some(DsdMultiplier::Dsd64);
    settings.output.as_mut().unwrap().transport = Some(OutputTransport::Native);
    settings.gain.as_mut().unwrap().peak_analysis = peak;
    settings
}

fn sine_input(rate: PcmRateHz, amp: f64, seconds: f64) -> MockAudioInput {
    let n = (f64::from(rate.get()) * seconds) as usize;
    let l: Vec<f64> = (0..n)
        .map(|i| {
            amp * (2.0 * std::f64::consts::PI * 997.0 * i as f64 / f64::from(rate.get())).sin()
        })
        .collect();
    let r = l.clone();
    let info = AudioStreamInfo::new_pcm(rate, 2, Some(n as u64), Some(24));
    MockAudioInput::new(info, l, r, true)
}

#[test]
fn offline_two_pass_nonlinear_homogeneous_lti_and_single_pass() {
    let rate = PcmRateHz::PCM_44100;
    let settings = dsd_settings(PeakAnalysisMode::TwoPass);
    let plan = settings.explain_for_input_rate(rate).unwrap();
    let ceiling_db = plan.dsp_config.max_safe_gain_db(0.0);

    // Non-homogeneous tanh(x) on 0 dBFS sine at 0 dB total configured gain -> exercises secant
    // step and converges on the 2nd verify pass (3 passes total).
    {
        let mut settings_0db = settings.clone();
        settings_0db.gain.as_mut().unwrap().preamp_db -= plan.dsp_config.total_configured_gain_db();
        let pipeline = OfflinePipeline::prepare(settings_0db, rate)
            .unwrap()
            .with_hooks(
                Arc::new(TanhFactory { homogeneous: false }),
                OfflineHookControls::default(),
            )
            .unwrap();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(
                &mut sine_input(rate, 1.0, 0.1),
                Box::new(SeekableSink(&mut out)),
            )
            .unwrap();
        assert!(report.peak_converged, "{report:?}");
        assert_eq!(report.peak_passes, 3, "{report:?}");
        assert!(report.measured_peak_dbfs.is_some());
        let verified = report.verified_peak_dbfs.unwrap();
        assert!(
            verified <= ceiling_db + 0.01,
            "verified {verified} > ceiling {ceiling_db}"
        );
        assert_eq!(report.overload_count, 0);
    }

    // Non-converging hook whose output peak stays fixed above the ceiling regardless of input gain:
    // exhausts 3 verify passes (4 total), reports !peak_converged, verified_peak_dbfs holds verify
    // pass 3's peak, and applied_gain_db is stepped down below verify pass 3's gain.
    {
        #[derive(Clone, Default)]
        struct SeenGains(Arc<Mutex<Vec<f64>>>);

        struct FixedLevelHook(SeenGains, bool);
        impl ChannelHook for FixedLevelHook {
            fn process(&mut self, io: &mut [f64], ctx: &HookCtx<'_>) {
                if !self.1 && ctx.offset == 0 {
                    let g = ctx.gain_at(0);
                    self.0.0.lock().unwrap().push(20.0 * g.log10());
                }
                for s in io.iter_mut() {
                    if s.abs() > 1e-6 {
                        *s = s.signum() * 1.1;
                    }
                }
            }
            fn reset(&mut self) {}
            fn latency_samples(&self) -> f64 {
                0.0
            }
            fn peak_gain_bound_db(&self) -> f64 {
                0.0
            }
            fn linearity(&self) -> Linearity {
                Linearity::NonLinear
            }
        }
        struct FixedLevelFactory(SeenGains);
        impl HookFactory for FixedLevelFactory {
            fn channel_hook(
                &self,
                channel: usize,
                _rate: PcmRateHz,
                _max_frames: usize,
            ) -> Result<Option<Box<dyn ChannelHook>>, String> {
                Ok(Some(Box::new(FixedLevelHook(self.0.clone(), channel != 0))))
            }
        }

        let seen = SeenGains::default();
        let mut settings_pcm = Settings::default_offline(OutputContainer::Wav);
        let t = settings_pcm.target.as_mut().unwrap();
        t.rate_family = audigma_settings::TargetRateFamily::Hz44100;
        t.pcm_rate_hz = Some(rate);
        t.sample_format = Some(SampleFormat::F32);
        t.dither = Some(audigma_dsp::DitherType::None);
        settings_pcm.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
        settings_pcm.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::TwoPass;
        settings_pcm.gain.as_mut().unwrap().preamp_db = 0.0;
        let pcm_ceiling_db = settings_pcm
            .explain_for_input_rate(rate)
            .unwrap()
            .dsp_config
            .max_safe_gain_db(0.0);
        let pipeline = OfflinePipeline::prepare(settings_pcm, rate)
            .unwrap()
            .with_hooks(
                Arc::new(FixedLevelFactory(seen.clone())),
                OfflineHookControls::default(),
            )
            .unwrap();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(
                &mut sine_input(rate, 0.5, 0.1),
                Box::new(SeekableSink(&mut out)),
            )
            .unwrap();
        assert!(!report.peak_converged, "{report:?}");
        assert_eq!(report.peak_passes, 4, "{report:?}");
        assert!(report.verified_peak_dbfs.unwrap() > pcm_ceiling_db + 0.01);
        let gains = seen.0.lock().unwrap();
        let applied_seen_db = gains[gains.len() - 1];
        assert_eq!(applied_seen_db, report.applied_gain_db);
        let verify3_gain_db = gains
            .iter()
            .rev()
            .copied()
            .find(|&g| (g - report.applied_gain_db).abs() > 1e-6)
            .expect("expected distinct verify pass 3 gain");
        assert!(
            report.applied_gain_db < verify3_gain_db,
            "applied_gain_db {} should be < verify3_gain_db {verify3_gain_db}",
            report.applied_gain_db
        );
    }

    // Gain-homogeneous tanh -> converges on first verify (peak_passes == 2)
    {
        let pipeline = OfflinePipeline::prepare(settings.clone(), rate)
            .unwrap()
            .with_hooks(
                Arc::new(TanhFactory { homogeneous: true }),
                OfflineHookControls::default(),
            )
            .unwrap();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(
                &mut sine_input(rate, 1.0, 0.1),
                Box::new(SeekableSink(&mut out)),
            )
            .unwrap();
        assert!(report.peak_converged, "{report:?}");
        assert_eq!(report.peak_passes, 2, "{report:?}");
        let verified = report.verified_peak_dbfs.unwrap();
        assert!(verified <= ceiling_db + 0.01);
        assert_eq!(report.overload_count, 0);
    }

    // Quiet signal where G_0 == 0.0 -> skips redundant verify (peak_passes == 1)
    {
        let mut settings_zero = Settings::default_offline(OutputContainer::Wav);
        let t = settings_zero.target.as_mut().unwrap();
        t.rate_family = audigma_settings::TargetRateFamily::Hz44100;
        t.pcm_rate_hz = Some(rate);
        t.sample_format = Some(SampleFormat::F32);
        t.dither = Some(audigma_dsp::DitherType::None);
        settings_zero.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
        settings_zero.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::TwoPass;
        settings_zero.gain.as_mut().unwrap().preamp_db = 0.0;
        let pipeline = OfflinePipeline::prepare(settings_zero, rate)
            .unwrap()
            .with_hooks(
                Arc::new(TanhFactory { homogeneous: false }),
                OfflineHookControls::default(),
            )
            .unwrap();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(
                &mut sine_input(rate, 0.1, 0.1),
                Box::new(SeekableSink(&mut out)),
            )
            .unwrap();
        assert!(report.peak_converged, "{report:?}");
        assert_eq!(report.peak_passes, 1, "{report:?}");
        assert_eq!(report.applied_gain_db, 0.0);
        assert_eq!(report.verified_peak_dbfs, report.measured_peak_dbfs);
    }

    // LTI-only hook pipeline -> single pass (peak_passes == 1, verified_peak_dbfs == None)
    {
        let pipeline = OfflinePipeline::prepare(settings.clone(), rate)
            .unwrap()
            .with_hooks(
                Arc::new(DelayFactory {
                    s1_delay: 5,
                    s2_delay: 7,
                }),
                OfflineHookControls::default(),
            )
            .unwrap();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(
                &mut sine_input(rate, 0.8, 0.1),
                Box::new(SeekableSink(&mut out)),
            )
            .unwrap();
        assert!(report.peak_converged);
        assert_eq!(report.peak_passes, 1);
        assert!(report.measured_peak_dbfs.is_some());
        assert_eq!(report.verified_peak_dbfs, None);
    }

    // SinglePass with nonlinear hook -> 0 passes, converged true, no measured/verified peak
    {
        let sp = dsd_settings(PeakAnalysisMode::SinglePass);
        let pipeline = OfflinePipeline::prepare(sp, rate)
            .unwrap()
            .with_hooks(
                Arc::new(TanhFactory { homogeneous: false }),
                OfflineHookControls::default(),
            )
            .unwrap();
        let mut out = Cursor::new(Vec::new());
        let report = pipeline
            .run(
                &mut sine_input(rate, 0.5, 0.1),
                Box::new(SeekableSink(&mut out)),
            )
            .unwrap();
        assert!(report.peak_converged);
        assert_eq!(report.peak_passes, 0);
        assert_eq!(report.measured_peak_dbfs, None);
        assert_eq!(report.verified_peak_dbfs, None);
    }
}

#[test]
fn offline_with_convolution_and_with_hooks_compose_in_both_orders_and_align() {
    let rate = PcmRateHz::PCM_44100;
    let mut settings = Settings::default_offline(OutputContainer::Wav);
    let target = settings.target.as_mut().unwrap();
    target.rate_family = audigma_settings::TargetRateFamily::Hz44100;
    target.pcm_rate_hz = Some(rate);
    target.sample_format = Some(SampleFormat::F32);
    target.dither = Some(audigma_dsp::DitherType::None);
    settings.output.as_mut().unwrap().transport = Some(OutputTransport::Pcm);
    settings.gain.as_mut().unwrap().peak_analysis = PeakAnalysisMode::SinglePass;

    let mut taps = vec![0.0; 9];
    taps[8] = 1.0;
    let compiled =
        CompiledConvolution::compile(rate.get(), &[taps.clone(), taps], 8, PreampMode::Fixed(0.0))
            .unwrap();
    let mut bank = ConvolutionBank::new();
    bank.insert(rate.get(), Arc::new(compiled)).unwrap();

    let hooks: Arc<dyn HookFactory> = Arc::new(DelayFactory {
        s1_delay: 11,
        s2_delay: 19,
    });

    // Order A: with_convolution then with_hooks
    let p_a = OfflinePipeline::prepare(settings.clone(), rate)
        .unwrap()
        .with_convolution(&bank)
        .unwrap()
        .with_hooks(Arc::clone(&hooks), OfflineHookControls::default())
        .unwrap();
    // Order B: with_hooks then with_convolution
    let p_b = OfflinePipeline::prepare(settings, rate)
        .unwrap()
        .with_hooks(hooks, OfflineHookControls::default())
        .unwrap()
        .with_convolution(&bank)
        .unwrap();

    let lat_a = p_a.processor().latency(false).unwrap();
    let lat_b = p_b.processor().latency(false).unwrap();
    assert_eq!(lat_a, lat_b);
    assert!(lat_a.convolution.output_samples > 0.0);
    assert_eq!(lat_a.hooks.output_samples, 19.0);

    // Impulse at frame 500 stays at frame 500 in the WAV output for both orders.
    let make_impulse = || {
        let mut l = vec![0.0; 2048];
        l[500] = 0.5;
        let r = l.clone();
        MockAudioInput::new(
            AudioStreamInfo::new_pcm(rate, 2, Some(2048), Some(24)),
            l,
            r,
            true,
        )
    };
    for p in [p_a, p_b] {
        let mut out = Cursor::new(Vec::new());
        p.run(&mut make_impulse(), Box::new(SeekableSink(&mut out)))
            .unwrap();
        let samples: Vec<f32> = hound::WavReader::new(Cursor::new(out.into_inner()))
            .unwrap()
            .samples::<f32>()
            .map(Result::unwrap)
            .collect();
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        let peak_idx = left
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).unwrap())
            .unwrap()
            .0;
        assert_eq!(peak_idx, 500);
    }
}
