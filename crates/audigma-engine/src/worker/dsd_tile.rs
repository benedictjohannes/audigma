//! One dispatch of a DSD target: pre-cascade stages, cascade, limiter and modulator per subtile,
//! for one channel or for two channels in step.
//!
//! A modulator is a serial feedback loop, so one channel cannot use vector lanes, but two channels
//! are independent and fill two. A thread that owns two channels therefore advances them together,
//! subtile by subtile, and modulates each pair of subtiles with [`Modulator::process_pair_bytes`]
//! while both are still hot. Every other stage runs per channel as usual. The output, the state and
//! the errors of a channel do not depend on whether it was paired, nor on its partner.

use super::{LimiterStage, PreCascade, TileControls, cascade_into, process_pcm_tile};
use crate::traits::EngineError;
use audigma_dsp::fir::{FirError, HalfBandCascade};
use audigma_dsp::modulator::{Modulator, ModulatorError};

/// One channel's dispatch, ready to run: its stages, its input and its output buffers.
///
/// Without a limiter the cascade writes into `pcm` and the modulator reads it back while it is hot;
/// with one, the cascade writes into the limiter's delay line, the modulator reads the delayed
/// blocks from it, and `pcm` is left untouched.
pub(super) struct DsdTile<'a> {
    cascade: &'a mut HalfBandCascade,
    pre: &'a mut PreCascade,
    limiter: Option<&'a mut LimiterStage>,
    /// The dispatch's limiter ceiling, read by [`begin`](Self::begin).
    ceiling: f64,
    controls: TileControls<'a>,
    input: &'a [f64],
    pcm: &'a mut [f64],
    dsd: &'a mut [u8],
    subtile_frames: usize,
    modulation: Modulation<'a>,
    /// A cascade error; ends this channel's dispatch.
    failed: Option<FirError>,
}

/// The modulator and its first error of the dispatch.
///
/// After an error (`OverloadPolicy::Error`) the modulator stops advancing while the FIR and the
/// limiter finish the dispatch, so both states and the PCM view match whole-tile execution.
struct Modulation<'a> {
    modulator: &'a mut Modulator,
    result: Result<(), ModulatorError>,
}

impl Modulation<'_> {
    fn run(&mut self, pcm: &[f64], dsd: &mut [u8]) {
        if self.result.is_ok() {
            self.result = self.modulator.process_tile_bytes(pcm, dsd);
        }
    }

    /// [`run`](Self::run) for two channels, in one kernel while neither has stopped.
    fn run_pair(a: &mut Self, b: &mut Self, pcm: [&[f64]; 2], dsd: [&mut [u8]; 2]) {
        if a.result.is_ok() && b.result.is_ok() {
            [a.result, b.result] =
                Modulator::process_pair_bytes([&mut *a.modulator, &mut *b.modulator], pcm, dsd);
        } else {
            let [dsd_a, dsd_b] = dsd;
            a.run(pcm[0], dsd_a);
            b.run(pcm[1], dsd_b);
        }
    }
}

/// One subtile of a [`DsdTile`], past the pre-cascade stages.
struct Subtile<'a, 'm> {
    cascade: &'a mut HalfBandCascade,
    limiter: Option<&'a mut LimiterStage>,
    ceiling: f64,
    /// Blocks into the dispatch.
    offset: usize,
    input: &'a [f64],
    pcm: &'a mut [f64],
    dsd: &'a mut [u8],
    modulation: &'a mut Modulation<'m>,
    failed: &'a mut Option<FirError>,
}

impl<'a> DsdTile<'a> {
    /// `pcm` and `dsd` are sized for `input` exactly.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        cascade: &'a mut HalfBandCascade,
        modulator: &'a mut Modulator,
        pre: &'a mut PreCascade,
        limiter: Option<&'a mut LimiterStage>,
        controls: TileControls<'a>,
        input: &'a [f64],
        pcm: &'a mut [f64],
        dsd: &'a mut [u8],
        subtile_frames: usize,
    ) -> Self {
        Self {
            cascade,
            pre,
            limiter,
            ceiling: 0.0,
            controls,
            input,
            pcm,
            dsd,
            subtile_frames,
            modulation: Modulation {
                modulator,
                result: Ok(()),
            },
            failed: None,
        }
    }

    /// Cascade-input frames of the dispatch.
    pub(super) fn frames(&self) -> usize {
        self.input.len()
    }

    /// Runs the dispatch of one channel.
    pub(super) fn run(mut self) -> Result<(), EngineError> {
        // Preserve the original validation/error ordering: the FIR advances through
        // the entire tile even if the modulator rejects an unaligned input length.
        // Never taken with a limiter: it requires a multiplier divisible by 8.
        if !self.whole_bytes() {
            process_pcm_tile(
                self.cascade,
                self.pre,
                self.limiter,
                self.controls,
                self.input,
                self.pcm,
                self.subtile_frames,
            )?;
            let modulator = self.modulation.modulator;
            return Ok(modulator.process_tile_bytes(self.pcm, self.dsd)?);
        }
        self.begin();
        for index in 0..self.subtiles() {
            if self.failed.is_some() {
                break;
            }
            self.step(index);
        }
        self.finish()
    }

    /// Runs the dispatches of two channels, in step when they can be; one result per channel.
    pub(super) fn run_pair(mut a: Self, mut b: Self) -> [Result<(), EngineError>; 2] {
        if !a.pairs_with(&b) {
            return [a.run(), b.run()];
        }
        a.begin();
        b.begin();
        for index in 0..a.subtiles() {
            match (a.failed.is_none(), b.failed.is_none()) {
                (true, true) => Self::step_pair(&mut a, &mut b, index),
                (true, false) => a.step(index),
                (false, true) => b.step(index),
                (false, false) => break,
            }
        }
        [a.finish(), b.finish()]
    }

    fn whole_bytes(&self) -> bool {
        self.pcm.len().is_multiple_of(8)
    }

    fn subtiles(&self) -> usize {
        self.input.len().div_ceil(self.subtile_frames)
    }

    /// Whether two dispatches can run in step.
    ///
    /// Limiters must be at the same block position. Then the window both [`begin`](Self::begin)s
    /// fold never overlaps the slots either channel pushes ([`audigma_dsp::limiter::LinkHistory`]),
    /// so folding before the partner pushed reads what folding after it would, and both delay lines
    /// wrap at the same block. Positions differ only after a dispatch that failed in one channel, up
    /// to the next reset.
    fn pairs_with(&self, other: &Self) -> bool {
        debug_assert_eq!(self.subtile_frames, other.subtile_frames);
        let position = |tile: &Self| tile.limiter.as_ref().map(|stage| stage.limiter.position());
        self.input.len() == other.input.len()
            && self.pcm.len() == other.pcm.len()
            && self.whole_bytes()
            && position(self) == position(other)
    }

    /// Opens the limiter's dispatch.
    fn begin(&mut self) {
        if let Some(stage) = &mut self.limiter {
            self.ceiling = stage.begin(self.input.len());
        }
    }

    /// Runs the pre-cascade stages of subtile `index` and splits the borrows for the rest of it.
    fn subtile(&mut self, index: usize) -> Subtile<'_, 'a> {
        let total = self.input.len();
        let multiplier = self.cascade.rate_multiplier();
        let offset = index * self.subtile_frames;
        let end = (offset + self.subtile_frames).min(total);
        let samples = offset * multiplier..end * multiplier;
        Subtile {
            input: self
                .pre
                .process(&self.input[offset..end], &self.controls, offset, total),
            cascade: self.cascade,
            limiter: self.limiter.as_deref_mut(),
            ceiling: self.ceiling,
            offset,
            dsd: &mut self.dsd[samples.start / 8..samples.end / 8],
            pcm: &mut self.pcm[samples],
            modulation: &mut self.modulation,
            failed: &mut self.failed,
        }
    }

    fn step(&mut self, index: usize) {
        let s = self.subtile(index);
        match s.limiter {
            None => match s.cascade.process_tile(s.input, s.pcm) {
                Ok(_) => s.modulation.run(s.pcm, s.dsd),
                Err(e) => *s.failed = Some(e),
            },
            Some(stage) => {
                let ((), filled) = stage.process(
                    s.offset,
                    s.input.len(),
                    s.ceiling,
                    |head, tail| {
                        // Each slot is whole blocks of `m >= 8` samples: whole DSD bytes.
                        let (dsd_head, dsd_tail) = s.dsd.split_at_mut(head.len() / 8);
                        s.modulation.run(head, dsd_head);
                        s.modulation.run(tail, dsd_tail);
                    },
                    |head, tail| cascade_into(s.cascade, s.input, head, tail),
                );
                *s.failed = filled.err();
            }
        }
    }

    /// [`step`](Self::step) for two channels that [`pairs_with`](Self::pairs_with) accepted.
    fn step_pair(a: &mut Self, b: &mut Self, index: usize) {
        let (a, b) = (a.subtile(index), b.subtile(index));
        match a.limiter.zip(b.limiter) {
            None => {
                *a.failed = a.cascade.process_tile(a.input, a.pcm).err();
                *b.failed = b.cascade.process_tile(b.input, b.pcm).err();
                match (a.failed.is_none(), b.failed.is_none()) {
                    (true, true) => Modulation::run_pair(
                        a.modulation,
                        b.modulation,
                        [a.pcm, b.pcm],
                        [a.dsd, b.dsd],
                    ),
                    (true, false) => a.modulation.run(a.pcm, a.dsd),
                    (false, true) => b.modulation.run(b.pcm, b.dsd),
                    (false, false) => {}
                }
            }
            // Channel `b`'s limiter runs inside `a`'s `emit`: both delayed slices are readable there,
            // before either cascade overwrites its slots.
            Some((stage_a, stage_b)) => {
                let (filled_b, filled_a) = stage_a.process(
                    a.offset,
                    a.input.len(),
                    a.ceiling,
                    |head_a, tail_a| {
                        let ((), filled) = stage_b.process(
                            b.offset,
                            b.input.len(),
                            b.ceiling,
                            |head_b, tail_b| {
                                // Whole DSD bytes, as in `step`.
                                let (dsd_head_a, dsd_tail_a) = a.dsd.split_at_mut(head_a.len() / 8);
                                let (dsd_head_b, dsd_tail_b) = b.dsd.split_at_mut(head_b.len() / 8);
                                for (pcm, dsd) in [
                                    ([head_a, head_b], [dsd_head_a, dsd_head_b]),
                                    ([tail_a, tail_b], [dsd_tail_a, dsd_tail_b]),
                                ] {
                                    Modulation::run_pair(a.modulation, b.modulation, pcm, dsd);
                                }
                            },
                            |head, tail| cascade_into(b.cascade, b.input, head, tail),
                        );
                        filled
                    },
                    |head, tail| cascade_into(a.cascade, a.input, head, tail),
                );
                *a.failed = filled_a.err();
                *b.failed = filled_b.err();
            }
        }
    }

    /// A cascade error takes precedence over a modulator error.
    fn finish(self) -> Result<(), EngineError> {
        if let Some(e) = self.failed {
            return Err(e.into());
        }
        Ok(self.modulation.result?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::LimiterLink;
    use super::*;
    use audigma_dsp::config::{
        AppliedApodization, DitherType, FilterPhase, ModulatorNtf, OverloadPolicy,
    };
    use audigma_dsp::limiter::{LimiterConfig, LinkHistory};
    use audigma_dsp::rates::{DsdBitRateHz, PcmRateHz};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    const FRAMES: usize = 96;
    const SUBTILE: usize = 32;
    const STAGES: usize = 3;

    struct Channel {
        cascade: HalfBandCascade,
        modulator: Modulator,
        pre: PreCascade,
        limiter: Option<LimiterStage>,
        pcm: Vec<f64>,
        dsd: Vec<u8>,
    }

    impl Channel {
        fn tile<'a>(&'a mut self, input: &'a [f64]) -> DsdTile<'a> {
            let samples = input.len() * self.cascade.rate_multiplier();
            DsdTile::new(
                &mut self.cascade,
                &mut self.modulator,
                &mut self.pre,
                self.limiter.as_mut(),
                TileControls::none(),
                input,
                &mut self.pcm[..samples],
                &mut self.dsd[..samples / 8],
                SUBTILE,
            )
        }

        /// Output and state, as bits.
        fn snapshot(&self) -> (Vec<u64>, Vec<u8>, Vec<u64>, Option<u64>) {
            let bits = |x: &[f64]| x.iter().map(|x| x.to_bits()).collect();
            (
                bits(&self.pcm),
                self.dsd.clone(),
                bits(self.modulator.state_slice()),
                self.limiter.as_ref().map(|stage| stage.limiter.position()),
            )
        }
    }

    /// Two linked channels whose cascades take `capacity` frames per call.
    fn channels(capacity: [usize; 2], limiter: bool) -> [Channel; 2] {
        let config = LimiterConfig::new(352_800.0, 1 << STAGES, FRAMES);
        let link = Arc::new(LimiterLink {
            histories: (0..2).map(|_| LinkHistory::new(&config)).collect(),
            // Low enough to engage on the test signal.
            ceiling: AtomicU64::new(0.2f64.to_bits()),
        });
        [0, 1].map(|channel| {
            let mut modulator = Modulator::new(
                5,
                ModulatorNtf::Reference,
                DsdBitRateHz::DSD64,
                DitherType::Tpdf,
                OverloadPolicy::MuteRecover,
            )
            .unwrap();
            modulator.set_dither_seed(channel as u64 + 1);
            Channel {
                cascade: HalfBandCascade::new(
                    FilterPhase::Linear,
                    AppliedApodization::Off,
                    STAGES,
                    capacity[channel],
                ),
                modulator,
                pre: PreCascade::new(
                    channel,
                    PcmRateHz::PCM_352800,
                    FilterPhase::Minimum,
                    true,
                    SUBTILE,
                    None,
                    None,
                ),
                limiter: limiter
                    .then(|| LimiterStage::new(&config, Arc::clone(&link), channel, SUBTILE)),
                pcm: vec![0.0; FRAMES << STAGES],
                dsd: vec![0xa5; (FRAMES << STAGES) / 8],
            }
        })
    }

    /// A tone that grows with every dispatch, so newer limiter ratios are always lower.
    fn signal(channel: usize, dispatch: usize) -> Vec<f64> {
        let amplitude = 0.4 + 0.05 * dispatch as f64;
        (0..FRAMES)
            .map(|i| {
                let t = (dispatch * FRAMES + i) as f64;
                amplitude * (t * 0.03 * (channel + 1) as f64).sin()
            })
            .collect()
    }

    /// Runs `dispatches` over both channels, paired and one after the other; everything must agree.
    /// Returns the last results.
    fn compare(
        paired: &mut [Channel; 2],
        alone: &mut [Channel; 2],
        dispatches: std::ops::Range<usize>,
    ) -> [bool; 2] {
        let mut ok = [true; 2];
        for dispatch in dispatches {
            let input = [signal(0, dispatch), signal(1, dispatch)];
            let [a, b] = &mut *paired;
            let got = DsdTile::run_pair(a.tile(&input[0]), b.tile(&input[1]));
            for c in 0..2 {
                let want = alone[c].tile(&input[c]).run();
                assert_eq!(format!("{:?}", got[c]), format!("{want:?}"));
                assert!(paired[c].snapshot() == alone[c].snapshot(), "channel {c}");
                ok[c] = want.is_ok();
            }
        }
        ok
    }

    /// A cascade error ends its own channel's dispatch; the partner finishes.
    #[test]
    fn a_cascade_error_leaves_the_partner_running() {
        for limiter in [false, true] {
            for (capacity, want) in [
                ([SUBTILE, SUBTILE], [true, true]),
                ([SUBTILE - 1, SUBTILE], [false, true]),
                ([SUBTILE, SUBTILE - 1], [true, false]),
                ([SUBTILE - 1, SUBTILE - 1], [false, false]),
            ] {
                let mut paired = channels(capacity, limiter);
                let mut alone = channels(capacity, limiter);
                assert_eq!(compare(&mut paired, &mut alone, 0..1), want);
            }
        }
    }

    /// Limiters at different positions (one channel failed a dispatch) do not run in step, since
    /// folding the partner's history before it pushed could then read other ratios.
    #[test]
    fn limiters_out_of_step_run_one_after_the_other() {
        let mut paired = channels([SUBTILE; 2], true);
        let mut alone = channels([SUBTILE; 2], true);
        compare(&mut paired, &mut alone, 0..4);
        for set in [&mut paired, &mut alone] {
            set[0].tile(&signal(0, 4)[..SUBTILE]).run().unwrap();
        }
        compare(&mut paired, &mut alone, 5..24);
        let stats = alone[0].limiter.as_ref().unwrap().limiter.stats();
        assert!(stats.engaged_blocks > 0);
    }

    /// A dispatch that is not whole DSD bytes is refused before either modulator advances.
    #[test]
    fn unaligned_dispatches_leave_the_modulators_alone() {
        let set = || {
            channels([FRAMES; 2], false).map(|mut channel| {
                channel.cascade =
                    HalfBandCascade::new(FilterPhase::Linear, AppliedApodization::Off, 2, SUBTILE);
                channel
            })
        };
        let (mut paired, mut alone) = (set(), set());
        compare(&mut paired, &mut alone, 0..2);
        let input = [signal(0, 2), signal(1, 2)];
        let odd = [&input[0][..FRAMES - 1], &input[1][..FRAMES - 1]];
        let [a, b] = &mut paired;
        let got = DsdTile::run_pair(a.tile(odd[0]), b.tile(odd[1]));
        for c in 0..2 {
            let want = alone[c].tile(odd[c]).run();
            assert!(want.is_err());
            assert_eq!(format!("{:?}", got[c]), format!("{want:?}"));
            assert!(paired[c].snapshot() == alone[c].snapshot(), "channel {c}");
        }
        compare(&mut paired, &mut alone, 3..5);
    }

    #[test]
    fn a_cascade_error_is_reported_over_a_modulator_error() {
        let [mut channel, _] = channels([SUBTILE; 2], false);
        let input = signal(0, 0);
        let mut tile = channel.tile(&input);
        tile.modulation.result = Err(ModulatorError::UnsupportedOrder(3));
        tile.failed = Some(FirError::OutputBufferTooSmall {
            required: 2,
            provided: 1,
        });
        let error = format!("{:?}", tile.finish().unwrap_err());
        assert!(error.contains("OutputBufferTooSmall"), "{error}");
    }
}
