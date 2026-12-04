//! Loop-side control of the crossfeed stage: the glide between designs and the per-tile
//! [`CrossfeedControls`] the pool runs (the design maths is [`audigma_dsp::crossfeed`]).
//!
//! The stage runs on the caller's thread inside `process_input_*`, right after input decimation and
//! before the dispatch, at the post-decimation (pre-SRC) rate ([`crate::PipelineTopology::baseband_rate`]);
//! its position, headroom and live-change contract are `Design.md §3.4` and `docs/processing/Crossfeed.md`
//! §1, §5 and §6.
//! The caller owns one [`CrossfeedSlew`], calls [`next`](CrossfeedSlew::next) once per tile beside
//! [`LoudnessSlew`](crate::LoudnessSlew) and decides when the target changes; the pool only runs what
//! the controls say. One controller serves both channels (the stage is the symmetric 2x2 matrix, so
//! there is no per-channel state here).
//!
//! # Glide
//!
//! Nothing crossfades. A changed target glides from the current design to the new one over
//! [`CROSSFEED_GLIDE_SECS`] (20 ms, the equalizer's fade): the pool blends the two
//! [`Crossfeed::shape`]s with [`Crossfeed::lerp`] once per sub-block and applies
//! [`Crossfeed::auto_preamp`] to each blend, so no blend adds level at any frequency (the measured transient
//! above that, at most 0.05 dB, is in `docs/processing/Crossfeed.md` §6). Switching on glides from
//! [`Crossfeed::BYPASS`], switching off
//! glides to it, and a retarget in mid-glide starts from the blend reached so far. The first call
//! starts at its target (a new stream, or a static offline conversion).
//!
//! # Idle
//!
//! With the stage off and any glide finished [`next`](CrossfeedSlew::next) returns `None`: the pool runs
//! no stage and zeroes its state, so a pipeline with crossfeed off is bit-identical to one without it.
//! Starting a glide from the bypass shape with that zero state is exact: the cross path has weight 0 at
//! the glide's start.

use audigma_dsp::crossfeed::{Crossfeed, CrossfeedParams, CrossfeedState};
use audigma_dsp::rates::PcmRateHz;

/// Duration of a glide between two designs, seconds.
pub const CROSSFEED_GLIDE_SECS: f64 = 0.020;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    /// A realised design (preamp folded in) for the whole dispatch.
    Static(Crossfeed),
    /// Two shapes (no preamp) and the blend position at the dispatch's start and end.
    Glide {
        from: Crossfeed,
        to: Crossfeed,
        t_start: f64,
        t_end: f64,
    },
}

/// What the pool runs for one dispatch: a static design or a glide, at `rate`.
///
/// A glide's positions run over the dispatch's whole post-decimation length: the pool blends at
/// `t_start + (t_end - t_start) * p / length` for sample `p`, once per sub-block
/// ([`crate::worker`]'s crossfeed stage), so a controller that steps `t` by the tile's frames gives a
/// continuous glide across dispatches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossfeedControls {
    /// The rate the designs were made at; the pool refuses controls for another rate.
    pub rate: PcmRateHz,
    pub(crate) kind: Kind,
}

/// Samples per blend at `rate_hz`: the duration of 32 samples at 44.1 kHz, at least 16. The corners
/// (300 Hz and up) move far more slowly than the loudness sections' sweep, which takes 8.
fn subblock_samples(rate_hz: u32) -> usize {
    ((f64::from(rate_hz) * 32.0 / 44_100.0).round() as usize).max(16)
}

/// Replaces non-finite samples by 0.
fn sanitise(samples: &mut [f64]) {
    for s in samples {
        if !s.is_finite() {
            *s = 0.0;
        }
    }
}

impl CrossfeedControls {
    /// A static stage: the realised `design` ([`Crossfeed::realise`]) for the whole dispatch.
    pub const fn constant(rate: PcmRateHz, design: Crossfeed) -> Self {
        Self {
            rate,
            kind: Kind::Static(design),
        }
    }

    /// A glide from the shape `from` to the shape `to` ([`Crossfeed::shape`], no preamp), moving from
    /// blend position `t_start` to `t_end` (each in `0..=1`) over the dispatch.
    pub const fn glide(
        rate: PcmRateHz,
        from: Crossfeed,
        to: Crossfeed,
        t_start: f64,
        t_end: f64,
    ) -> Self {
        Self {
            rate,
            kind: Kind::Glide {
                from,
                to,
                t_start,
                t_end,
            },
        }
    }

    /// Crossfeeds `left` and `right` (the dispatch's decimated frames, equal lengths) in place,
    /// carrying `state`. The pool calls this on the caller's thread after decimation; no allocation.
    ///
    /// - **Sanitises first** (`docs/processing/Crossfeed.md` §7). Decimation is per channel, so a NaN
    ///   or infinity cannot cross channels before this stage, but the crossfeed mixes the channels and
    ///   keeps recursive state: one bad sample would reach the other channel and stay in the state.
    ///   Every non-finite sample of both
    ///   channels is therefore replaced by 0 first. Lifecycle silence discards non-finite input only
    ///   after this stage, and `FrameGain::Preserve`/`Multiply` do not discard it at all, so this is
    ///   the one place that protects the state. When the stage does not run (no controls) nothing is
    ///   touched, and non-finite input behaves as it always did.
    /// - **Blends per sub-block, not per sample.** A glide blends two shapes ([`Crossfeed::lerp`]) and
    ///   folds in the exact preamp of the blend ([`Crossfeed::auto_preamp`], a peak search of a few
    ///   microseconds), so it runs once per sub-block and holds the blend inside it. The sub-block has a
    ///   fixed duration, 32 samples at 44.1 kHz (0.73 ms) at every rate (`subblock_samples`): a 20 ms
    ///   glide has about 28 steps, paid only while it runs (`docs/processing/Crossfeed.md` §6 and §10). The
    ///   staircase against a per-sample blend is -50 dB re the signal's rms on full-band noise for the
    ///   widest glide the parameters allow (`tests/crossfeed_stage.rs`).
    /// - **Blends by position in the dispatch.** The position of a sub-block is the midpoint of its
    ///   samples over the dispatch's length; the controller steps its glide by the same length, so the
    ///   glide is continuous across dispatches.
    ///
    /// # Panics
    /// If the slices differ in length.
    pub fn process(&self, state: &mut CrossfeedState, left: &mut [f64], right: &mut [f64]) {
        sanitise(left);
        sanitise(right);
        match self.kind {
            Kind::Static(design) => design.process(state, left, right),
            Kind::Glide {
                from,
                to,
                t_start,
                t_end,
            } => {
                let total = left.len();
                let step = subblock_samples(self.rate.get());
                let mut offset = 0;
                while offset < total {
                    let n = step.min(total - offset);
                    let mid = (offset as f64 + 0.5 * n as f64) / total as f64;
                    let t = t_start + (t_end - t_start) * mid;
                    Crossfeed::lerp(&from, &to, t)
                        .auto_preamp(self.rate)
                        .process(
                            state,
                            &mut left[offset..offset + n],
                            &mut right[offset..offset + n],
                        );
                    offset += n;
                }
            }
        }
    }
}

/// Coordinator state of the crossfeed stage across tiles.
#[derive(Debug, Clone)]
pub struct CrossfeedSlew {
    rate: PcmRateHz,
    started: bool,
    /// The target being run or glided to (`None`: off).
    target: Option<CrossfeedParams>,
    /// The glide's endpoints (shapes); `t >= 1` means settled at `to`.
    from: Crossfeed,
    to: Crossfeed,
    t: f64,
    /// `to` with its auto-preamp, valid once settled on a target.
    realised: Crossfeed,
    active: bool,
    last_preamp_db: f64,
}

impl CrossfeedSlew {
    /// A controller designing at `rate`, the pool's post-decimation rate
    /// ([`crate::TileProcessor::crossfeed_rate`]).
    ///
    /// # Panics
    /// If `rate` is below [`audigma_dsp::CROSSFEED_MIN_RATE_HZ`].
    pub fn new(rate: PcmRateHz) -> Self {
        assert!(
            rate.get() >= audigma_dsp::CROSSFEED_MIN_RATE_HZ,
            "crossfeed rate {} Hz is below {} Hz",
            rate.get(),
            audigma_dsp::CROSSFEED_MIN_RATE_HZ
        );
        Self {
            rate,
            started: false,
            target: None,
            from: Crossfeed::BYPASS,
            to: Crossfeed::BYPASS,
            t: 1.0,
            realised: Crossfeed::BYPASS,
            active: false,
            last_preamp_db: 0.0,
        }
    }

    /// Forgets all state: the next call starts at its target (a new stream).
    pub fn reset(&mut self) {
        *self = Self::new(self.rate);
    }

    /// The rate the controller designs at.
    pub fn rate(&self) -> PcmRateHz {
        self.rate
    }

    /// The stage ran (or glided) in the last tile.
    pub fn active(&self) -> bool {
        self.active
    }

    /// The target of the last call, `None` when off (a glide to bypass still counts as off).
    pub fn params(&self) -> Option<CrossfeedParams> {
        self.target
    }

    /// A glide is in progress after the last call.
    pub fn gliding(&self) -> bool {
        self.t < 1.0
    }

    /// The preamp, dB (at most 0), of the design at the end of the last tile (0 when inactive).
    pub fn preamp_db(&self) -> f64 {
        self.last_preamp_db
    }

    /// The controls for the next `frames` post-decimation frames, moving toward `target` (`None`: off);
    /// `None` when the stage does nothing. The parameters must be valid
    /// ([`CrossfeedParams::validate`]). Advances the state past the tile. No allocation.
    pub fn next(
        &mut self,
        target: Option<&CrossfeedParams>,
        frames: usize,
    ) -> Option<CrossfeedControls> {
        let goal = target.copied();
        let goal_shape = goal.map_or(Crossfeed::BYPASS, |p| Crossfeed::shape(&p, self.rate));
        if !self.started {
            self.started = true;
            self.target = goal;
            self.from = goal_shape;
            self.to = goal_shape;
            self.t = 1.0;
            self.realised = goal_shape.auto_preamp(self.rate);
        } else if goal != self.target {
            self.from = Crossfeed::lerp(&self.from, &self.to, self.t.min(1.0));
            self.to = goal_shape;
            self.t = 0.0;
            self.target = goal;
        }

        if self.t >= 1.0 {
            return match self.target {
                None => {
                    self.active = false;
                    self.last_preamp_db = 0.0;
                    None
                }
                Some(_) => {
                    self.active = true;
                    self.last_preamp_db = self.realised.preamp_db();
                    Some(CrossfeedControls::constant(self.rate, self.realised))
                }
            };
        }

        let t_start = self.t;
        let t_end = (t_start + frames as f64 / (f64::from(self.rate.get()) * CROSSFEED_GLIDE_SECS))
            .min(1.0);
        self.t = t_end;
        if t_end >= 1.0 && self.target.is_some() {
            self.realised = self.to.auto_preamp(self.rate);
        }
        self.active = true;
        self.last_preamp_db = Crossfeed::lerp(&self.from, &self.to, t_end)
            .auto_preamp(self.rate)
            .preamp_db();
        Some(CrossfeedControls::glide(
            self.rate, self.from, self.to, t_start, t_end,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: PcmRateHz = PcmRateHz::PCM_44100;
    const TILE: usize = 256;

    fn kind(c: Option<CrossfeedControls>) -> Kind {
        c.expect("stage runs").kind
    }

    #[test]
    fn first_call_is_static_and_off_is_none() {
        let mut slew = CrossfeedSlew::new(RATE);
        assert_eq!(slew.next(None, TILE), None);
        assert!(!slew.active());
        let mut slew = CrossfeedSlew::new(RATE);
        let p = CrossfeedParams::BAUER_DEFAULT;
        let k = kind(slew.next(Some(&p), TILE));
        assert_eq!(k, Kind::Static(Crossfeed::realise(&p, RATE)));
        assert!(slew.active() && !slew.gliding());
        assert!(slew.preamp_db() < 0.0);
        assert_eq!(slew.params(), Some(p));
    }

    #[test]
    fn switching_on_glides_from_bypass_for_twenty_milliseconds() {
        let mut slew = CrossfeedSlew::new(RATE);
        assert_eq!(slew.next(None, TILE), None);
        let p = CrossfeedParams::MEIER;
        let tiles = (CROSSFEED_GLIDE_SECS * 44_100.0 / TILE as f64).ceil() as usize;
        let mut ends = Vec::new();
        for i in 0..tiles {
            match kind(slew.next(Some(&p), TILE)) {
                Kind::Glide {
                    from,
                    t_start,
                    t_end,
                    ..
                } => {
                    assert_eq!(from, Crossfeed::BYPASS);
                    ends.push((t_start, t_end));
                    assert!(slew.gliding() == (i + 1 < tiles));
                }
                Kind::Static(_) => panic!("glide expected in tile {i}"),
            }
        }
        assert_eq!(ends[0].0, 0.0);
        assert_eq!(ends.last().unwrap().1, 1.0);
        assert!(ends.windows(2).all(|w| w[0].1 == w[1].0));
        assert!(matches!(
            kind(slew.next(Some(&p), TILE)),
            Kind::Static(c) if c == Crossfeed::realise(&p, RATE)
        ));
    }

    #[test]
    fn switching_off_glides_to_bypass_then_drops_out() {
        let mut slew = CrossfeedSlew::new(RATE);
        let p = CrossfeedParams::CHU_MOY;
        slew.next(Some(&p), TILE);
        let mut tiles = 0;
        while slew.next(None, TILE).is_some() {
            tiles += 1;
            assert!(tiles < 100);
        }
        assert_eq!(tiles, 4);
        assert!(!slew.active() && slew.params().is_none());
        assert_eq!(slew.preamp_db(), 0.0);
    }

    #[test]
    fn retarget_mid_glide_continues_from_the_blend_so_far() {
        let mut slew = CrossfeedSlew::new(RATE);
        slew.next(None, TILE);
        let a = CrossfeedParams::BAUER_DEFAULT;
        let b = CrossfeedParams::MEIER;
        slew.next(Some(&a), TILE);
        let Kind::Glide { from, to, .. } = kind(slew.next(Some(&a), TILE)) else {
            panic!("glide");
        };
        let t = slew.t;
        let Kind::Glide {
            from: from_b,
            t_start,
            ..
        } = kind(slew.next(Some(&b), TILE))
        else {
            panic!("glide");
        };
        assert_eq!(from_b, Crossfeed::lerp(&from, &to, t));
        assert_eq!(t_start, 0.0);
    }
}
