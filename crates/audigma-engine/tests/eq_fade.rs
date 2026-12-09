//! The EQ crossfade mechanism at `TileProcessor` level: a fade between two chains (or to and from no
//! EQ) that starts mid-subtile, continues across dispatches and ends mid-subtile, against a
//! sequential reference built at the EQ site, bit for bit.
//!
//! Reference. The input stage does not depend on the EQ, so the serial reference first runs it over
//! every dispatch and concatenates the EQ-site signal `x` of the whole run. It then applies the EQ over
//! the whole signal in global sample positions, with no notion of dispatch or subtile: the current
//! chain up to the fade start `gs`, over `[gs, gs + F)` both chains on the same input (the incoming
//! chain from zero states at `gs`) mixed with `(1.0 - w) * yc + w * yi`, `w = j / F`, then the
//! incoming chain alone (it keeps its states: it is now the current chain). Only then does the
//! downstream serial chain (DC blocker, interpolation cascade, modulator) run over the dispatch-sized
//! pieces of the result. The engine under test gets, per dispatch, the controls a caller would build:
//! `start = gs - dispatch base`, negative once the fade began in an earlier dispatch.

use audigma_dsp::DcBlocker;
use audigma_dsp::fir::{HalfBandCascade, HalfBandDecimationCascade, PolyphaseResampler};
use audigma_dsp::modulator::Modulator;
use audigma_dsp::{
    Apodization, AppliedApodization, CompiledEq, DitherType, DsdBitRateHz,
    EQ_MAX_SECTIONS_PER_CHANNEL, EqFilter, EqFilterType, FilterPhase, ModulatorNtf, OverloadPolicy,
    PcmRateHz, PreampMode, SampleFormat, SvfState, TargetRateSpec,
};
use audigma_engine::GainRamp;
use audigma_engine::TileProcessorExtras;
use audigma_engine::decimator::ChannelDecimatorPool;
use audigma_engine::lifecycle::FrameGain;
use audigma_engine::pipeline_topology::PipelineTopology;
use audigma_engine::processor::TileProcessor;
use audigma_engine::traits::DsdDecodeConfig;
use audigma_engine::worker::{
    ChannelWorkerPool, EqControls, InputDspConfig, InputResampling, InputTileControls,
    TargetDsdConfig,
};

const SEED: u64 = 424242;
const CHANNELS: usize = 2;
/// Subtile length in EQ-site samples at a DSD target: 16384 output samples per subtile.
const DSD_SUBTILE_OUTPUT_SAMPLES: usize = 16_384;

// ---------------------------------------------------------------------------------------------
// Serial reference of the channel: input stage up to the EQ site, then everything after it.
// ---------------------------------------------------------------------------------------------

struct SerialChannel {
    dsd_decoder: Option<HalfBandDecimationCascade>,
    dsd_alignment: usize,
    dsd_residue: Vec<u8>,
    pcm_decimator: Option<ChannelDecimatorPool>,
    resampler: Option<PolyphaseResampler>,
    cascade: HalfBandCascade,
    dc_blocker: Option<DcBlocker>,
    modulator: Option<Modulator>,
    input_capacity: usize,
    output_capacity: usize,
}

impl SerialChannel {
    fn new(
        config: InputDspConfig,
        phase: FilterPhase,
        stages: usize,
        target: Option<&TargetDsdConfig>,
        channel: usize,
        pool: &ChannelWorkerPool,
    ) -> Self {
        let input_capacity = pool.input_frame_capacity();
        let output_capacity = pool.output_frame_capacity();
        let dsd_decoder = config.dsd.map(|dsd| {
            HalfBandDecimationCascade::new(
                dsd.decimation_stages,
                pool.input_dsd_byte_capacity() * 8,
            )
            .with_gain_db(dsd.gain_db)
        });
        let dsd_alignment = config
            .dsd
            .map_or(1, |dsd| (1usize << dsd.decimation_stages).div_ceil(8));
        let pcm_decimator = (config.pcm_decimation_stages > 0)
            .then(|| ChannelDecimatorPool::new(config.pcm_decimation_stages, 1, input_capacity));
        let resampler = match config.resampling {
            InputResampling::None => None,
            InputResampling::Rational {
                input_rate,
                output_rate,
            } => Some(PolyphaseResampler::new_rational(input_rate, output_rate).unwrap()),
            InputResampling::Adaptive { .. } => unreachable!(),
        };
        let modulator = target.map(|target| {
            let mut modulator = Modulator::new(
                target.modulator_order,
                target.modulator_ntf,
                target.bit_rate,
                target.dither,
                target.overload_policy,
            )
            .unwrap();
            modulator.set_dither_seed(target.seed_base.wrapping_add(channel as u64));
            modulator
        });
        let dc_blocker = target.map(|target| {
            DcBlocker::production(target.bit_rate.get() as f64 / (1usize << stages) as f64)
        });
        Self {
            dsd_decoder,
            dsd_alignment,
            dsd_residue: Vec::new(),
            pcm_decimator,
            resampler,
            dc_blocker,
            cascade: HalfBandCascade::new(phase, AppliedApodization::Off, stages, output_capacity),
            modulator,
            input_capacity,
            output_capacity,
        }
    }

    /// The EQ-site signal of one PCM dispatch.
    fn site_pcm(&mut self, input: &[f64], gains: &[FrameGain]) -> Vec<f64> {
        self.site(input.to_vec(), gains)
    }

    /// The EQ-site signal of one raw DSD dispatch.
    fn site_dsd(&mut self, input: &[u8], gains: &[FrameGain]) -> Vec<f64> {
        self.dsd_residue.extend_from_slice(input);
        let aligned = self.dsd_residue.len() / self.dsd_alignment * self.dsd_alignment;
        let mut pcm = vec![0.0; self.input_capacity];
        let frames = self
            .dsd_decoder
            .as_mut()
            .unwrap()
            .process_dsd_bytes(&self.dsd_residue[..aligned], &mut pcm)
            .unwrap();
        self.dsd_residue.drain(..aligned);
        pcm.truncate(frames);
        self.site(pcm, gains)
    }

    fn site(&mut self, mut baseband: Vec<f64>, gains: &[FrameGain]) -> Vec<f64> {
        if let Some(decimator) = self.pcm_decimator.as_mut() {
            let mut decimated = vec![0.0; self.input_capacity];
            let frames = decimator
                .process(&[&baseband], &mut [&mut decimated])
                .unwrap();
            decimated.truncate(frames);
            baseband = decimated;
        }
        assert_eq!(baseband.len(), gains.len());
        for (sample, gain) in baseband.iter_mut().zip(gains) {
            *sample = gain.apply(*sample);
        }
        GainRamp::constant(0.5).apply(&mut baseband);
        if !baseband.is_empty()
            && let Some(resampler) = self.resampler.as_mut()
        {
            resampler.set_drift_ppm(0.0);
            let mut resampled = vec![0.0; self.output_capacity];
            let (consumed, produced) = resampler.process(&baseband, &mut resampled);
            assert_eq!(consumed, baseband.len());
            resampled.truncate(produced);
            baseband = resampled;
        }
        baseband
    }

    /// DC blocker, interpolation cascade and modulator over the (post-EQ) signal of one dispatch.
    fn after(&mut self, mut baseband: Vec<f64>) -> (Vec<f64>, Vec<u8>) {
        if let Some(blocker) = self.dc_blocker.as_mut() {
            let input = baseband.clone();
            blocker.process(&input, &mut baseband);
        }
        let mut pcm = vec![0.0; baseband.len() * self.cascade.rate_multiplier()];
        self.cascade.process_tile(&baseband, &mut pcm).unwrap();
        let mut dsd = Vec::new();
        if let Some(modulator) = self.modulator.as_mut() {
            dsd.resize(pcm.len() / 8, 0);
            modulator.process_tile_bytes(&pcm, &mut dsd).unwrap();
        }
        (pcm, dsd)
    }
}

fn frame_operations(frames: usize) -> Vec<FrameGain> {
    (0..frames)
        .map(|i| match i % 4 {
            0 => FrameGain::Preserve,
            1 => FrameGain::Multiply(0.75),
            2 => FrameGain::Silence,
            _ => FrameGain::Multiply(0.5),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Chains and the sequential EQ reference.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    A,
    B,
}

struct Chains {
    a: CompiledEq,
    b: CompiledEq,
}

impl Chains {
    /// A boosts (filters on `FL` only and on `FR` only), B cuts elsewhere, so every channel differs
    /// between the chains and from the dry signal.
    fn new(rate: PcmRateHz) -> Self {
        let compile = |filters: &[EqFilter]| {
            CompiledEq::compile(
                filters,
                None,
                &["FL", "FR"],
                rate,
                PreampMode::Auto,
                audigma_dsp::FilterPhase::Minimum,
            )
            .unwrap()
            .unwrap()
        };
        let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
        peak.gain_db = Some(6.0);
        let mut low = EqFilter::new(EqFilterType::LowShelf, 120.0);
        low.gain_db = Some(4.0);
        low.channels = Some(vec!["FL".into()]);
        let mut high = EqFilter::new(EqFilterType::HighShelf, 8_000.0);
        high.gain_db = Some(-3.0);
        high.channels = Some(vec!["FR".into()]);
        let a = compile(&[peak, low, high]);

        let mut notch = EqFilter::new(EqFilterType::Peaking, 300.0);
        notch.gain_db = Some(-5.0);
        notch.q = 2.0;
        let mut shelf = EqFilter::new(EqFilterType::LowShelf, 250.0);
        shelf.gain_db = Some(5.0);
        shelf.channels = Some(vec!["FR".into()]);
        let mut air = EqFilter::new(EqFilterType::HighShelf, 5_000.0);
        air.gain_db = Some(4.0);
        air.channels = Some(vec!["FL".into()]);
        let b = compile(&[notch, shelf, air]);
        Self { a, b }
    }

    fn get(&self, which: Option<Which>) -> Option<&CompiledEq> {
        match which {
            None => None,
            Some(Which::A) => Some(&self.a),
            Some(Which::B) => Some(&self.b),
        }
    }
}

/// One crossfade of the run, in global EQ-site sample positions.
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: Option<Which>,
    to: Option<Which>,
    /// Global index of the sample with weight 0.
    start: usize,
    /// The caller announces the fade one dispatch before the one it starts in: `start - base` is
    /// then at least that dispatch's frame count, and the incoming chain only gets its bank.
    early: bool,
}

/// `buf` through `chain` (or untouched for `None`) with `states` carried.
fn run_chain(chain: Option<&CompiledEq>, channel: usize, states: &mut [SvfState], buf: &mut [f64]) {
    if let Some(chain) = chain {
        let processed = chain.process(channel, states, buf);
        debug_assert!(processed, "the stage runs minimum-phase chains only");
    }
}

/// The EQ over the whole signal, sequentially, with no dispatch or subtile in sight.
fn reference_eq(
    x: &[f64],
    channel: usize,
    chains: &Chains,
    initial: Option<Which>,
    fades: &[Fade],
    f: usize,
) -> Vec<f64> {
    let mut y = Vec::with_capacity(x.len());
    let mut current = initial;
    let mut states = vec![SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL];
    let mut pos = 0;
    for fade in fades {
        assert_eq!(fade.from, current, "fade plan is not a chain");
        assert!(fade.start >= pos && fade.start + f <= x.len());
        let mut head = x[pos..fade.start].to_vec();
        run_chain(chains.get(current), channel, &mut states, &mut head);
        y.extend_from_slice(&head);

        let end = fade.start + f;
        let mut yc = x[fade.start..end].to_vec();
        run_chain(chains.get(current), channel, &mut states, &mut yc);
        let mut incoming_states = vec![SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL];
        let mut yi = x[fade.start..end].to_vec();
        run_chain(chains.get(fade.to), channel, &mut incoming_states, &mut yi);
        for j in 0..f {
            let w = j as f64 / f as f64;
            y.push((1.0 - w) * yc[j] + w * yi[j]);
        }
        current = fade.to;
        states = incoming_states;
        pos = end;
    }
    let mut tail = x[pos..].to_vec();
    run_chain(chains.get(current), channel, &mut states, &mut tail);
    y.extend_from_slice(&tail);
    y
}

/// The controls a caller builds for the dispatch covering global samples `[base, base + frames)`:
/// the fade whose window has not ended before the dispatch, promoted chains as `current`.
fn eq_for<'a>(
    chains: &'a Chains,
    initial: Option<Which>,
    fades: &[Fade],
    f: usize,
    base: usize,
    frames: usize,
    next_frames: usize,
) -> EqControls<'a> {
    let mut current = initial;
    for (i, fade) in fades.iter().enumerate() {
        assert_eq!(fade.from, current);
        if fade.start + f <= base {
            current = fade.to;
            continue;
        }
        // A fade flagged `early` is sent already in the dispatch before the one it starts in.
        let announced_until = base + frames + if fade.early { next_frames } else { 0 };
        if fade.start < announced_until {
            // At most one fade window per dispatch: the caller collapses the rest.
            if let Some(next) = fades.get(i + 1) {
                assert!(
                    next.start >= announced_until,
                    "two fades start in one dispatch"
                );
            }
            return EqControls::fading(
                chains.get(current),
                chains.get(fade.to),
                fade.start as i64 - base as i64,
            );
        }
        break;
    }
    EqControls::current(chains.get(current))
}

// ---------------------------------------------------------------------------------------------
// Rigs.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Setup {
    /// Decoded PCM rate (the input rate for PCM input; DSD input is decoded to it).
    input_rate: PcmRateHz,
    target: TargetRateSpec,
    dsd: Option<DsdDecodeConfig>,
    tile: usize,
}

struct Rig {
    processor: TileProcessor,
    topology: PipelineTopology,
    config: InputDspConfig,
    target: Option<TargetDsdConfig>,
    phase: FilterPhase,
}

impl Rig {
    fn new(setup: Setup) -> Self {
        let topology = PipelineTopology::resolve(setup.input_rate, setup.target).unwrap();
        let config = InputDspConfig {
            pcm_decimation_stages: topology.decimation_stages,
            dsd: setup.dsd,
            resampling: if topology.requires_rational_src {
                InputResampling::Rational {
                    input_rate: setup.input_rate,
                    output_rate: topology.intermediate_rate,
                }
            } else {
                InputResampling::None
            },
        };
        let target = match setup.target {
            TargetRateSpec::Dsd { bit_rate } => Some(TargetDsdConfig {
                bit_rate,
                modulator_order: 5,
                modulator_ntf: ModulatorNtf::Reference,
                dither: DitherType::Tpdf,
                overload_policy: OverloadPolicy::MuteRecover,
                seed_base: SEED,
            }),
            TargetRateSpec::Pcm { .. } => None,
        };
        let phase = FilterPhase::Minimum;
        let processor = TileProcessor::new_with_input(
            CHANNELS,
            phase,
            Apodization::Off,
            topology,
            setup.tile,
            target.clone(),
            false,
            config,
            None,
            TileProcessorExtras::default(),
        )
        .unwrap();
        Self {
            processor,
            topology,
            config,
            target,
            phase,
        }
    }

    fn serial(&self) -> Vec<SerialChannel> {
        (0..CHANNELS)
            .map(|ch| {
                SerialChannel::new(
                    self.config,
                    self.phase,
                    self.topology.cascade_stages,
                    self.target.as_ref(),
                    ch,
                    &self.processor,
                )
            })
            .collect()
    }

    /// Subtile length in EQ-site samples.
    fn subtile(&self) -> usize {
        if self.target.is_some() {
            self.topology.rate_multiplier.pipe_subtile()
        } else {
            self.processor.tile_baseband_frames()
        }
    }
}

trait PipeSubtile {
    fn pipe_subtile(self) -> usize;
}

impl PipeSubtile for usize {
    fn pipe_subtile(self) -> usize {
        (DSD_SUBTILE_OUTPUT_SAMPLES / self).max(1)
    }
}

/// Test signals: PCM frames or raw DSD bytes, per channel.
struct Signals {
    pcm: [Vec<f64>; CHANNELS],
    dsd: [Vec<u8>; CHANNELS],
    raw_dsd: bool,
}

impl Signals {
    fn new(processor: &TileProcessor, raw_dsd: bool, total: usize) -> Self {
        let n = processor.input_frame_capacity().max(total);
        let pcm = [
            (0..n)
                .map(|i| 0.3 * (i as f64 * 0.05).sin() + 0.1 * (i as f64 * 0.9).sin() + 0.05)
                .collect(),
            (0..n)
                .map(|i| 0.2 * (i as f64 * 0.31).cos() + 0.1 * (i as f64 * 0.013).sin())
                .collect(),
        ];
        let m = processor.input_dsd_byte_capacity().max(total);
        let dsd = [
            (0..m).map(|i| [0x69, 0x96, 0x5a][i % 3]).collect(),
            (0..m).map(|i| [0x96, 0x5a, 0x69][i % 3]).collect(),
        ];
        Self { pcm, dsd, raw_dsd }
    }
}

/// What a dispatch sequence looked like without EQ: per dispatch the baseband gains, the EQ-site
/// samples it produced, and the global position of its first one.
struct Layout {
    sizes: Vec<usize>,
    gains: Vec<Vec<FrameGain>>,
    frames: Vec<usize>,
    bases: Vec<usize>,
    /// The post-EQ-site signal per dispatch and channel, recorded only when the rig has no
    /// interpolation stage and no DC blocker (a PCM target), where it is the EQ-site signal.
    site: Vec<[Vec<f64>; CHANNELS]>,
}

impl Layout {
    fn total(&self) -> usize {
        self.frames.iter().sum()
    }
}

fn dispatch(
    processor: &mut TileProcessor,
    signals: &Signals,
    size: usize,
    gains: &[FrameGain],
    eq: EqControls<'_>,
    interpolated: bool,
) -> usize {
    let controls = InputTileControls {
        frame_gains: gains,
        gain: GainRamp::constant(0.5),
        drift_ppm: 0.0,
        eq,
        loudness: None,
        crossfeed: None,
        hook: audigma_engine::HookControls::none(),
        dsd_safety_margin_db: 0.0,
    };
    if signals.raw_dsd {
        let inputs = [&signals.dsd[0][..size], &signals.dsd[1][..size]];
        if interpolated {
            processor.process_input_dsd_interpolated(&inputs, controls)
        } else {
            processor.process_input_dsd(&inputs, controls)
        }
    } else {
        let inputs = [&signals.pcm[0][..size], &signals.pcm[1][..size]];
        if interpolated {
            processor.process_input_pcm_interpolated(&inputs, controls)
        } else {
            processor.process_input_pcm(&inputs, controls)
        }
    }
    .unwrap()
}

fn baseband_frames(processor: &TileProcessor, signals: &Signals, size: usize) -> usize {
    if signals.raw_dsd {
        processor.dsd_baseband_frames(size).unwrap()
    } else {
        processor.pcm_baseband_frames(size).unwrap()
    }
}

/// Runs `sizes` through a throwaway rig without EQ to learn the frame counts.
fn layout(setup: Setup, raw_dsd: bool, sizes: &[usize], record: bool) -> Layout {
    let mut rig = Rig::new(setup);
    let signals = Signals::new(&rig.processor, raw_dsd, *sizes.iter().max().unwrap());
    let mut out = Layout {
        sizes: sizes.to_vec(),
        gains: Vec::new(),
        frames: Vec::new(),
        bases: Vec::new(),
        site: Vec::new(),
    };
    let mut base = 0;
    for &size in sizes {
        let gains = frame_operations(baseband_frames(&rig.processor, &signals, size));
        let frames = dispatch(
            &mut rig.processor,
            &signals,
            size,
            &gains,
            EqControls::none(),
            true,
        );
        assert!(frames > 0, "empty dispatch");
        if record {
            out.site.push([
                rig.processor.channel_pcm(0).to_vec(),
                rig.processor.channel_pcm(1).to_vec(),
            ]);
        }
        out.gains.push(gains);
        out.frames.push(frames);
        out.bases.push(base);
        base += frames;
    }
    out
}

/// A fade at dispatch `d`, `k` samples in, from `from` to `to`.
fn fade_at(layout: &Layout, d: usize, k: usize, from: Option<Which>, to: Option<Which>) -> Fade {
    assert!(k < layout.frames[d]);
    Fade {
        from,
        to,
        start: layout.bases[d] + k,
        early: false,
    }
}

/// `(dispatch, offset in dispatch)` of global sample `g`.
fn locate(layout: &Layout, g: usize) -> (usize, usize) {
    let d = layout.bases.partition_point(|&b| b <= g) - 1;
    assert!(
        g < layout.bases[d] + layout.frames[d],
        "sample past the run"
    );
    (d, g - layout.bases[d])
}

/// The fade's first sample and the first sample after it (its end) each fall strictly inside a
/// subtile of their dispatch, the fade crosses a dispatch boundary and, when subtiles are shorter
/// than a dispatch, a subtile boundary.
fn assert_fade_geometry(layout: &Layout, fade: &Fade, f: usize, subtile: usize, dispatches: usize) {
    let (d0, k0) = locate(layout, fade.start);
    let (d1, k1) = locate(layout, fade.start + f);
    assert_ne!(k0 % subtile, 0, "fade start on a subtile boundary");
    assert_ne!(k1 % subtile, 0, "fade end on a subtile boundary");
    assert!(
        d1 >= d0 + dispatches,
        "fade spans {} dispatches, want {dispatches}",
        d1 - d0
    );
    let boundary_inside = (fade.start..fade.start + f)
        .any(|g| g > fade.start && (g - layout.bases[locate(layout, g).0]).is_multiple_of(subtile));
    assert!(boundary_inside, "no subtile boundary inside the fade");
}

fn compare(
    processor: &TileProcessor,
    channel: usize,
    expected: &(Vec<f64>, Vec<u8>),
    dsd: bool,
    context: &str,
) {
    assert_eq!(
        processor.channel_pcm(channel).len(),
        expected.0.len(),
        "{context}: channel {channel} length"
    );
    for (i, (actual, expected)) in processor
        .channel_pcm(channel)
        .iter()
        .zip(&expected.0)
        .enumerate()
    {
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "{context}: channel {channel} PCM sample {i}"
        );
    }
    if dsd {
        assert_eq!(processor.channel_dsd(channel), expected.1, "{context}: DSD");
    }
}

/// Runs the real processor with the fades against the reference; returns the post-EQ reference
/// signal per channel (for the callers' extra checks).
fn check_run(
    setup: Setup,
    raw_dsd: bool,
    layout: &Layout,
    initial: Option<Which>,
    fades: &[Fade],
) -> Vec<Vec<f64>> {
    let mut rig = Rig::new(setup);
    let f = rig.processor.eq_fade_samples();
    assert_eq!(
        f,
        audigma_dsp::eq_fade_samples(rig.topology.intermediate_rate)
    );
    let chains = Chains::new(rig.topology.intermediate_rate);
    let signals = Signals::new(&rig.processor, raw_dsd, *layout.sizes.iter().max().unwrap());
    let dsd_out = rig.target.is_some();

    // Reference: site signals of the whole run, EQ over all of it, downstream per dispatch.
    let mut serial = rig.serial();
    let mut x: Vec<Vec<f64>> = vec![Vec::new(); CHANNELS];
    for (d, &size) in layout.sizes.iter().enumerate() {
        for (ch, channel) in serial.iter_mut().enumerate() {
            let piece = if raw_dsd {
                channel.site_dsd(&signals.dsd[ch][..size], &layout.gains[d])
            } else {
                channel.site_pcm(&signals.pcm[ch][..size], &layout.gains[d])
            };
            assert_eq!(piece.len(), layout.frames[d], "dispatch {d} frame count");
            x[ch].extend_from_slice(&piece);
        }
    }
    let y: Vec<Vec<f64>> = (0..CHANNELS)
        .map(|ch| reference_eq(&x[ch], ch, &chains, initial, fades, f))
        .collect();
    assert!(
        x.iter()
            .zip(&y)
            .all(|(x, y)| x.iter().zip(y).any(|(x, y)| x.to_bits() != y.to_bits())),
        "the EQ changed nothing"
    );
    let expected: Vec<Vec<(Vec<f64>, Vec<u8>)>> = (0..layout.sizes.len())
        .map(|d| {
            let range = layout.bases[d]..layout.bases[d] + layout.frames[d];
            serial
                .iter_mut()
                .enumerate()
                .map(|(ch, channel)| channel.after(y[ch][range.clone()].to_vec()))
                .collect()
        })
        .collect();

    let mut sent_early = 0;
    for d in 0..layout.sizes.len() {
        let eq = eq_for(
            &chains,
            initial,
            fades,
            f,
            layout.bases[d],
            layout.frames[d],
            layout.frames.get(d + 1).copied().unwrap_or(0),
        );
        sent_early +=
            eq.fade
                .is_some_and(|fade| fade.start >= layout.frames[d] as i64) as usize;
        let frames = dispatch(
            &mut rig.processor,
            &signals,
            layout.sizes[d],
            &layout.gains[d],
            eq,
            false,
        );
        assert_eq!(frames, layout.frames[d]);
        for (ch, expected) in expected[d].iter().enumerate() {
            compare(
                &rig.processor,
                ch,
                expected,
                dsd_out,
                &format!("{:?} dispatch {d}", setup.input_rate),
            );
        }
    }
    assert_eq!(
        sent_early,
        fades.iter().filter(|fade| fade.early).count(),
        "early fades were not sent early"
    );
    y
}

const PCM96_DSD128: Setup = Setup {
    input_rate: PcmRateHz::PCM_96000,
    target: TargetRateSpec::Dsd {
        bit_rate: DsdBitRateHz::DSD128,
    },
    dsd: None,
    tile: 2048,
};

const DSD64_DSD256: Setup = Setup {
    input_rate: PcmRateHz::PCM_176400,
    target: TargetRateSpec::Dsd {
        bit_rate: DsdBitRateHz::DSD256,
    },
    dsd: Some(DsdDecodeConfig {
        decimation_stages: 4,
        gain_db: -3.0,
    }),
    tile: 2048,
};

/// Both source kinds: PCM 96k through the rational SRC (88.2k at the EQ site, DSD128), and raw
/// DSD64 decoded to 176.4k (DSD256). `(setup, raw_dsd, dispatch size in input units, dispatches)`.
fn cases() -> [(Setup, bool, usize, usize, [usize; 3]); 2] {
    [
        (PCM96_DSD128, false, 300, 34, [2, 12, 22]),
        (DSD64_DSD256, true, 1000, 40, [2, 12, 22]),
    ]
}

/// A -> B starting mid-subtile of a dispatch, lasting over more than three dispatches (several
/// subtiles), ending mid-subtile; then the caller promotes B and runs on.
#[test]
fn fade_between_chains_spans_dispatches_and_subtiles_bit_exact() {
    for (setup, raw_dsd, size, count, _) in cases() {
        let sizes = vec![size; count];
        let lay = layout(setup, raw_dsd, &sizes, false);
        let rig = Rig::new(setup);
        let (f, subtile) = (rig.processor.eq_fade_samples(), rig.subtile());
        let fade = fade_at(&lay, 3, 100, Some(Which::A), Some(Which::B));
        assert_fade_geometry(&lay, &fade, f, subtile, 3);
        let (end_dispatch, _) = locate(&lay, fade.start + f);
        assert!(end_dispatch + 2 < count, "run ends too soon after the fade");
        check_run(setup, raw_dsd, &lay, Some(Which::A), &[fade]);
    }
}

/// None -> A, A -> None, then None -> A again: the chain that left and came back starts from
/// zero states, and the bypass side of each fade is the dry signal.
#[test]
fn fades_to_and_from_no_eq_are_bit_exact() {
    for (setup, raw_dsd, size, count, starts) in cases() {
        let sizes = vec![size; count];
        let lay = layout(setup, raw_dsd, &sizes, false);
        let rig = Rig::new(setup);
        let (f, subtile) = (rig.processor.eq_fade_samples(), rig.subtile());
        let fades = [
            fade_at(&lay, starts[0], 50, None, Some(Which::A)),
            // These two are sent one dispatch early: `start - base >= frames` for that dispatch.
            Fade {
                early: true,
                ..fade_at(&lay, starts[1], 30, Some(Which::A), None)
            },
            Fade {
                early: true,
                ..fade_at(&lay, starts[2], 200, None, Some(Which::A))
            },
        ];
        for fade in &fades {
            assert_fade_geometry(&lay, fade, f, subtile, 2);
        }
        for pair in fades.windows(2) {
            // A whole dispatch between the end of one fade and the start of the next (the
            // promotion dispatch, which for the second fade also leaves A unreferenced).
            let (d_end, _) = locate(&lay, pair[0].start + f);
            let (d_next, _) = locate(&lay, pair[1].start);
            assert!(
                d_next > d_end + 1,
                "no dispatch between two fades: {d_end} {d_next} {:?}",
                &lay.frames[..4]
            );
        }
        let (last_end, _) = locate(&lay, fades[2].start + f);
        assert!(last_end + 1 < count);
        check_run(setup, raw_dsd, &lay, None, &fades);
    }
}

/// A fade that ends at an input frame. Input frame `N` reaches the EQ site at sample
/// `N * f_eq / f_in + delay` (`TileProcessor::input_stage_delay`). To have the fade finished by the
/// time input frame `N` arrives, the target sample is `s = ceil(N * f_eq / f_in + delay)` and the
/// fade starts at the global sample `s - F`; the caller turns that into a per-dispatch `start` by
/// subtracting each dispatch's first global sample. The rig has a PCM target with no interpolation
/// stage, so `channel_pcm` is the EQ output. From sample `s` on it must be the incoming chain alone
/// (B over the EQ-site signal from the global fade start, zero states), the samples before `s`
/// must still carry the outgoing chain's share.
#[test]
fn fade_placed_to_end_at_an_input_frame() {
    // PCM decimation (176.4k -> 44.1k) and rational SRC both ways (44.1k <-> 48k).
    let cases = [
        (PcmRateHz::PCM_176400, PcmRateHz::PCM_44100, 1200, 6000),
        (PcmRateHz::PCM_44100, PcmRateHz::PCM_48000, 300, 2000),
        (PcmRateHz::PCM_48000, PcmRateHz::PCM_44100, 300, 2000),
    ];
    for (input_rate, running_rate, size, input_frame) in cases {
        let setup = Setup {
            input_rate,
            target: TargetRateSpec::Pcm {
                rate: running_rate,
                sample_format: SampleFormat::F64,
            },
            dsd: None,
            tile: 1024,
        };
        let sizes = vec![size; 24];
        let lay = layout(setup, false, &sizes, true);
        let rig = Rig::new(setup);
        let f = rig.processor.eq_fade_samples();
        let delay = rig.processor.input_stage_delay().pcm;
        assert!(delay > 0.0);
        let ratio = f64::from(running_rate.get()) / f64::from(input_rate.get());
        let s = (input_frame as f64 * ratio + delay).ceil() as usize;
        assert!(
            s > f && s + 2 * size < lay.total(),
            "placement is off the run"
        );
        let fade = Fade {
            from: Some(Which::A),
            to: Some(Which::B),
            start: s - f,
            early: false,
        };
        // Reaches the dispatch boundaries from both sides.
        let (d0, _) = locate(&lay, fade.start);
        let (d1, _) = locate(&lay, s);
        assert!(d1 > d0, "the fade should span a dispatch boundary");

        let y = check_run(setup, false, &lay, Some(Which::A), &[fade]);

        let chains = Chains::new(running_rate);
        for ch in 0..CHANNELS {
            let x: Vec<f64> = lay
                .site
                .iter()
                .flat_map(|d| d[ch].iter().copied())
                .collect();
            // B alone from the global fade start, zero states.
            let mut states = vec![SvfState::ZERO; EQ_MAX_SECTIONS_PER_CHANNEL];
            let mut incoming = x[fade.start..].to_vec();
            let processed = chains.b.process(ch, &mut states, &mut incoming);
            debug_assert!(processed, "the stage runs minimum-phase chains only");
            for g in s..x.len() {
                assert_eq!(
                    y[ch][g].to_bits(),
                    incoming[g - fade.start].to_bits(),
                    "{running_rate:?} channel {ch} sample {g} (fade ends at {s})"
                );
            }
            // Before `s` the outgoing chain still has weight: sample s - 1 is not B alone.
            assert_ne!(
                y[ch][s - 1].to_bits(),
                incoming[s - 1 - fade.start].to_bits(),
                "fade already over before sample {s}"
            );
            let differing = (fade.start..s)
                .filter(|&g| y[ch][g].to_bits() != incoming[g - fade.start].to_bits())
                .count();
            assert!(differing > f - f / 100, "{differing} of {f} samples differ");
        }
    }
}

/// An incoming chain compiled for another rate or channel count is refused before dispatch, whether
/// the current chain is fine, absent or also set.
#[test]
fn incoming_chain_must_match_the_pool_channels_and_rate() {
    let config = InputDspConfig {
        pcm_decimation_stages: 0,
        dsd: None,
        resampling: InputResampling::None,
    };
    let mut pool = ChannelWorkerPool::new_with_input(
        2,
        FilterPhase::Linear,
        AppliedApodization::Off,
        1,
        PcmRateHz::PCM_44100,
        256,
        None,
        Some(config),
        None,
        TileProcessorExtras::default(),
    )
    .unwrap();
    let mut peak = EqFilter::new(EqFilterType::Peaking, 1_000.0);
    peak.gain_db = Some(3.0);
    let compile = |positions: &[&str], rate| {
        CompiledEq::compile(
            &[peak.clone()],
            None,
            positions,
            rate,
            PreampMode::Auto,
            audigma_dsp::FilterPhase::Minimum,
        )
        .unwrap()
        .unwrap()
    };
    let good = compile(&["FL", "FR"], PcmRateHz::PCM_44100);
    let other_good = compile(&["FL", "FR"], PcmRateHz::PCM_44100);
    let wrong_rate = compile(&["FL", "FR"], PcmRateHz::PCM_48000);
    let wrong_channels = compile(&["FL"], PcmRateHz::PCM_44100);
    let input = [0.1; 256];
    let gains = [FrameGain::Preserve; 256];
    assert_eq!(pool.eq_fade_samples(), 882);
    let mut run = |eq: EqControls<'_>| {
        pool.process_input_pcm(
            &[&input, &input],
            InputTileControls {
                frame_gains: &gains,
                gain: GainRamp::constant(1.0),
                drift_ppm: 0.0,
                eq,
                loudness: None,
                crossfeed: None,
                hook: audigma_engine::HookControls::none(),
                dsd_safety_margin_db: 0.0,
            },
        )
    };
    for current in [Some(&good), None] {
        assert!(run(EqControls::fading(current, Some(&wrong_rate), -5)).is_err());
        assert!(run(EqControls::fading(current, Some(&wrong_channels), 10)).is_err());
    }
    // Accepted: a matching incoming chain, and a fade to no EQ.
    assert_eq!(
        run(EqControls::fading(Some(&good), Some(&other_good), 10)).unwrap(),
        256
    );
    assert_eq!(run(EqControls::fading(Some(&good), None, 0)).unwrap(), 256);
}
