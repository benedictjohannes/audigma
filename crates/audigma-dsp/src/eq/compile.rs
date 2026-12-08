//! Compiled EQ chain: primary + overlay slots resolved into one section chain per channel with one preamp.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    EQ_MAX_FILTERS_PER_PRESET, EQ_MAX_SECTIONS_PER_CHANNEL, EQ_MIN_RATE_HZ, EqError, EqFilter,
    EqFilterType, EqSlot, SvfSection, SvfState, design, render_linear_taps,
};
use crate::config::FilterPhase;
use crate::convolution::{CompiledConvolution, ConvolutionFilter};
use crate::rates::PcmRateHz;

/// Lowest frequency of the auto-preamp log grid. DC is evaluated on its own; every resonant (complex) pole or
/// zero pair the accepted ranges produce lies above ~4 Hz (a 10 Hz low shelf at -30 dB), and the refine
/// points around it may extend below this, so no peak hides between DC and the grid.
const PEAK_MIN_HZ: f64 = 1.0;
/// Density of the auto-preamp search grid from [`PEAK_MIN_HZ`] to Nyquist.
const PEAK_POINTS_PER_OCTAVE: f64 = 24.0;
/// Extra search points around each section's pole and zero frequency (±3 bandwidths).
const PEAK_REFINE_POINTS: usize = 25;
/// Local grid maxima below this fraction of the grid's maximum (1 dB) are not refined.
const PEAK_REFINE_MARGIN: f64 = 0.891_250_938_133_745_5;
/// Golden-section iterations on each local maximum of the grid (bracket shrinks by 0.618 each).
const PEAK_GOLDEN_ITERATIONS: usize = 48;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How [`CompiledEq::compile`] sets the preamp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PreampMode {
    /// `-max(0, peak)`, the peak of the realised chain over every channel: the stage never adds gain at any
    /// frequency, so a boost cannot push the modulator past its input limit (`Design.md §4.4`). The daemon
    /// always uses this.
    Auto,
    /// This preamp in dB, applied verbatim. For an embedder that owns its gain budget (e.g. ReplayGain gain
    /// and peak plus [`CompiledEq::peak_gain_db`] against the modulator limit); overload is then its
    /// responsibility, with the overload policy as the backstop.
    Fixed(f64),
}

/// One channel's chain: a fixed-capacity array of sections plus the count in use. Never reallocated.
#[derive(Debug, Clone)]
pub struct EqChannelChain {
    sections: [SvfSection; EQ_MAX_SECTIONS_PER_CHANNEL],
    len: usize,
}

impl EqChannelChain {
    const EMPTY: Self = Self {
        sections: [SvfSection::IDENTITY; EQ_MAX_SECTIONS_PER_CHANNEL],
        len: 0,
    };

    /// The sections in processing order (primary filters, then overlay filters).
    pub fn sections(&self) -> &[SvfSection] {
        &self.sections[..self.len]
    }

    fn push(&mut self, section: SvfSection) {
        self.sections[self.len] = section;
        self.len += 1;
    }

    /// `|H(f)|` of the sections alone (no preamp).
    fn magnitude(&self, freq_hz: f64, rate: PcmRateHz) -> f64 {
        self.sections()
            .iter()
            .map(|s| s.magnitude(freq_hz, rate))
            .product()
    }
}

/// How a [`CompiledEq`] realises its response.
#[derive(Debug, Clone)]
pub enum Realisation {
    /// Minimum phase: one SVF section chain per channel ([`FilterPhase::Minimum`]).
    Iir(Vec<EqChannelChain>),
    /// Linear phase: one fixed-length symmetric FIR per channel ([`FilterPhase::Linear`], see
    /// [`super::linear_taps`]), compiled through [`CompiledConvolution::compile`] with the EQ's preamp
    /// folded in. `targets` keeps, per channel, the filters whose prototype product the FIR realises.
    Fir {
        convolution: CompiledConvolution,
        targets: Vec<Vec<EqFilter>>,
    },
}

/// A compiled EQ: per channel, the realised sections of every filter that applies to it, and one preamp
/// for all channels. Built off the real-time thread and immutable afterwards; the SVF states live with
/// the caller ([`SvfState`], one per section), so one chain can be shared by several runners.
#[derive(Debug, Clone)]
pub struct CompiledEq {
    id: u64,
    rate: PcmRateHz,
    realisation: Realisation,
    preamp_db: f64,
    preamp_gain: f64,
    peak_gain_db: f64,
    overlay_active: bool,
}

impl CompiledEq {
    /// Resolves the two slots into one chain per entry of `channel_positions` at `rate` (the running rate,
    /// i.e. the cascade input rate).
    ///
    /// - Both lists are validated ([`EqFilter::validate`]) and hold at most
    ///   [`EQ_MAX_FILTERS_PER_PRESET`] filters.
    /// - An `overlay` equal to `primary` is ignored ([`Self::overlay_active`] is `false`).
    /// - A filter's `channels` tokens resolve against `channel_positions`; a token matches every channel
    ///   with that label, and a token that is not a position is an error.
    /// - Peaking and shelf filters at 0 dB are dropped. When no section remains on any channel the result
    ///   is `Ok(None)`: no chain and no preamp, whatever `preamp` says.
    ///
    /// The order inside a chain is primary then overlay; it does not change the response (the sections
    /// are linear and time-invariant, so they commute), and one combined preamp is never larger in
    /// magnitude than two separate ones (a cut and a boost at the same frequency cancel).
    ///
    /// `phase` selects the realisation:
    ///
    /// - [`FilterPhase::Minimum`]: [`Realisation::Iir`], the SVF chains above.
    /// - [`FilterPhase::Linear`]: [`Realisation::Fir`]. Each channel's filters (flat ones dropped, and
    ///   all-pass ones too: `|H| = 1`, see [`super::LinearWarning::AllPass`]) are rendered by
    ///   [`super::render_linear_taps`] and compiled by [`CompiledConvolution::compile`] with `rate`, lead 0
    ///   and `preamp` (`Auto`: the guarded realised-FIR peak, maximised over channels; `Fixed`: verbatim).
    ///   When no filter remains on any channel the result is `Ok(None)`, as in minimum phase; a channel
    ///   with none while another has some gets a unit impulse. [`Self::peak_gain_db`] and
    ///   [`Self::preamp_db`] report the FIR's values. The corner clamp does not apply. A rate whose
    ///   FIR is longer than the convolution engine accepts is an [`EqError::Fir`].
    pub fn compile<S: AsRef<str>>(
        primary: &[EqFilter],
        overlay: Option<&[EqFilter]>,
        channel_positions: &[S],
        rate: PcmRateHz,
        preamp: PreampMode,
        phase: FilterPhase,
    ) -> Result<Option<Self>, EqError> {
        if channel_positions.is_empty() {
            return Err(EqError::NoChannels);
        }
        if rate.get() < EQ_MIN_RATE_HZ {
            return Err(EqError::RateTooLow(rate.get()));
        }
        if let PreampMode::Fixed(db) = preamp
            && !db.is_finite()
        {
            return Err(EqError::InvalidPreamp(db));
        }
        validate(EqSlot::Primary, primary, channel_positions)?;
        if let Some(overlay) = overlay {
            validate(EqSlot::Overlay, overlay, channel_positions)?;
        }
        let overlay = overlay.filter(|o| *o != primary);

        if phase == FilterPhase::Linear {
            return Self::compile_linear(primary, overlay, channel_positions, rate, preamp);
        }
        let mut chains = vec![EqChannelChain::EMPTY; channel_positions.len()];
        for filter in primary.iter().chain(overlay.into_iter().flatten()) {
            if filter.is_flat() {
                continue;
            }
            let section = design::design(filter, rate);
            for (chain, position) in chains.iter_mut().zip(channel_positions) {
                if filter.applies_to(position.as_ref()) {
                    chain.push(section);
                }
            }
        }
        if chains.iter().all(|c| c.len == 0) {
            return Ok(None);
        }

        let peak_gain_db = chains
            .iter()
            .map(|c| chain_peak_db(c, rate))
            .fold(f64::NEG_INFINITY, f64::max);
        let preamp_db = match preamp {
            // `min` rather than `-max`: a chain that never boosts gets `0.0`, not `-0.0`.
            PreampMode::Auto => (-peak_gain_db).min(0.0),
            PreampMode::Fixed(db) => db,
        };
        Ok(Some(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            rate,
            realisation: Realisation::Iir(chains),
            preamp_db,
            preamp_gain: 10f64.powf(preamp_db / 20.0),
            peak_gain_db,
            overlay_active: overlay.is_some(),
        }))
    }

    /// The linear branch of [`Self::compile`]; inputs are validated.
    fn compile_linear<S: AsRef<str>>(
        primary: &[EqFilter],
        overlay: Option<&[EqFilter]>,
        channel_positions: &[S],
        rate: PcmRateHz,
        preamp: PreampMode,
    ) -> Result<Option<Self>, EqError> {
        // Per channel, the filters that shape its response: flat ones change nothing and an all-pass has
        // `|H| = 1`, so neither is rendered.
        let mut targets: Vec<Vec<EqFilter>> = vec![Vec::new(); channel_positions.len()];
        for filter in primary.iter().chain(overlay.into_iter().flatten()) {
            if filter.is_flat() || filter.filter_type == EqFilterType::AllPass {
                continue;
            }
            for (list, position) in targets.iter_mut().zip(channel_positions) {
                if filter.applies_to(position.as_ref()) {
                    list.push(filter.clone());
                }
            }
        }
        if targets.iter().all(Vec::is_empty) {
            return Ok(None);
        }
        // Channels with the same filter list render once.
        let mut taps: Vec<Vec<f64>> = Vec::with_capacity(targets.len());
        for (i, list) in targets.iter().enumerate() {
            let taps_i = match targets[..i].iter().position(|prev| prev == list) {
                Some(prev) => taps[prev].clone(),
                None => {
                    let refs: Vec<&EqFilter> = list.iter().collect();
                    render_linear_taps(&refs, rate)
                }
            };
            taps.push(taps_i);
        }
        let convolution = CompiledConvolution::compile(rate.get(), &taps, 0, preamp)?;
        let preamp_db = convolution.preamp_db;
        Ok(Some(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            rate,
            preamp_db,
            preamp_gain: 10f64.powf(preamp_db / 20.0),
            peak_gain_db: convolution.peak_gain_db,
            overlay_active: overlay.is_some(),
            realisation: Realisation::Fir {
                convolution,
                targets,
            },
        }))
    }

    /// Unique per compile in this process (a stage keys its state banks by it).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The running rate the chain was designed for.
    pub fn rate(&self) -> PcmRateHz {
        self.rate
    }

    /// Number of channels (the length of `channel_positions` at compile).
    pub fn channel_count(&self) -> usize {
        match &self.realisation {
            Realisation::Iir(chains) => chains.len(),
            Realisation::Fir { targets, .. } => targets.len(),
        }
    }

    /// The phase characteristic the chain was compiled for.
    pub fn phase(&self) -> FilterPhase {
        match self.realisation {
            Realisation::Iir(_) => FilterPhase::Minimum,
            Realisation::Fir { .. } => FilterPhase::Linear,
        }
    }

    /// How the response is realised.
    pub fn realisation(&self) -> &Realisation {
        &self.realisation
    }

    /// The SVF chain of `channel`; `None` for a linear-phase EQ.
    pub fn chain(&self, channel: usize) -> Option<&EqChannelChain> {
        match &self.realisation {
            Realisation::Iir(chains) => Some(&chains[channel]),
            Realisation::Fir { .. } => None,
        }
    }

    /// The prepared FIR of `channel` (preamp folded in); `None` for a minimum-phase EQ.
    pub fn fir_filter(&self, channel: usize) -> Option<&Arc<ConvolutionFilter>> {
        match &self.realisation {
            Realisation::Iir(_) => None,
            Realisation::Fir { convolution, .. } => Some(&convolution.filters[channel]),
        }
    }

    /// The preamp in dB the chain applies ([`PreampMode`]).
    pub fn preamp_db(&self) -> f64 {
        self.preamp_db
    }

    /// `max_f |H(f)|` in dB of the realised sections (no preamp), maximised over all channels, from DC to
    /// Nyquist: DC, a log grid from 1 Hz refined at every section's pole and zero frequency, then a
    /// golden-section search at each local maximum. DC and the sub-10 Hz range keep a low-shelf boost near
    /// 10 Hz (whose gain keeps rising below its corner) inside the bound; evaluating up to Nyquist, not only
    /// to 20 kHz, does the same for a high shelf's ultrasonic plateau. Reported in [`PreampMode::Fixed`] too.
    pub fn peak_gain_db(&self) -> f64 {
        self.peak_gain_db
    }

    /// `false` when no overlay was given or it equalled the primary and was ignored.
    pub fn overlay_active(&self) -> bool {
        self.overlay_active
    }

    /// Realised `|H(f)|` of `channel` as [`Self::process`] applies it: the sections times the preamp.
    /// For a linear-phase EQ it is the *target*, the product of the analog prototypes times the preamp (the
    /// FIR realises it within the bound documented in `docs/processing/ParametricEq.md`).
    pub fn magnitude(&self, channel: usize, freq_hz: f64) -> f64 {
        match &self.realisation {
            Realisation::Iir(chains) => {
                self.preamp_gain * chains[channel].magnitude(freq_hz, self.rate)
            }
            Realisation::Fir { targets, .. } => {
                self.preamp_gain
                    * targets[channel]
                        .iter()
                        .map(|f| f.prototype_magnitude(freq_hz))
                        .product::<f64>()
            }
        }
    }

    /// Runs `channel`'s sections, then the preamp, over `buf` in place. `states` holds one state per
    /// section ([`EQ_MAX_SECTIONS_PER_CHANNEL`] always suffices) and carries across calls; zero it when
    /// the chain starts. No allocation.
    ///
    /// Returns `false` and leaves `buf` untouched for a linear-phase EQ, which runs on the convolution
    /// engine ([`Self::fir_filter`]) instead.
    #[must_use = "false means the EQ is linear-phase and nothing was processed"]
    pub fn process(&self, channel: usize, states: &mut [SvfState], buf: &mut [f64]) -> bool {
        let Some(chain) = self.chain(channel) else {
            return false;
        };
        let sections = chain.sections();
        assert!(
            states.len() >= sections.len(),
            "EQ state bank holds {} sections, chain has {}",
            states.len(),
            sections.len()
        );
        for (section, state) in sections.iter().zip(states.iter_mut()) {
            section.process(state, buf);
        }
        if self.preamp_db != 0.0 {
            let gain = self.preamp_gain;
            for x in buf.iter_mut() {
                *x *= gain;
            }
        }
        true
    }
}

fn validate<S: AsRef<str>>(
    slot: EqSlot,
    filters: &[EqFilter],
    positions: &[S],
) -> Result<(), EqError> {
    if filters.len() > EQ_MAX_FILTERS_PER_PRESET {
        return Err(EqError::TooManyFilters {
            slot,
            count: filters.len(),
        });
    }
    for (index, filter) in filters.iter().enumerate() {
        filter
            .validate()
            .map_err(|problem| EqError::InvalidFilter {
                slot,
                index,
                problem,
            })?;
        for token in filter.channels.iter().flatten() {
            if !positions.iter().any(|p| p.as_ref() == token) {
                return Err(EqError::UnknownChannel {
                    slot,
                    index,
                    token: token.clone(),
                });
            }
        }
    }
    Ok(())
}

/// `max_f 20 log10 |H(f)|` of `chain` from DC to Nyquist (see [`CompiledEq::peak_gain_db`]).
fn chain_peak_db(chain: &EqChannelChain, rate: PcmRateHz) -> f64 {
    if chain.len == 0 {
        return 0.0;
    }
    let nyq = 0.5 * f64::from(rate.get());
    let (lo, hi) = (PEAK_MIN_HZ.ln(), nyq.ln());
    let grid_points = ((hi - lo) / std::f64::consts::LN_2 * PEAK_POINTS_PER_OCTAVE).ceil() as usize;
    let mut ln_f: Vec<f64> = (0..=grid_points)
        .map(|i| lo + (hi - lo) * i as f64 / grid_points as f64)
        .collect();
    for section in chain.sections() {
        for (centre, bandwidth) in section.resonances(rate) {
            let half_span = 3.0 * bandwidth.clamp(1e-4, 1.0);
            for i in 0..PEAK_REFINE_POINTS {
                let x = -1.0 + 2.0 * i as f64 / (PEAK_REFINE_POINTS - 1) as f64;
                let v = centre.ln() + half_span * x;
                if v < hi {
                    ln_f.push(v);
                }
            }
        }
    }
    ln_f.sort_by(f64::total_cmp);
    ln_f.dedup();

    let gain = |v: f64| chain.magnitude(v.exp(), rate);
    let g: Vec<f64> = ln_f.iter().map(|&v| gain(v)).collect();
    let grid_peak = g.iter().copied().fold(chain.magnitude(0.0, rate), f64::max);
    let mut peak = grid_peak;
    for i in 0..g.len() {
        let left = if i > 0 { g[i - 1] } else { f64::NEG_INFINITY };
        let right = g.get(i + 1).copied().unwrap_or(f64::NEG_INFINITY);
        // Strict on the left so a flat stretch (all-pass, a shelf plateau) is refined once. A local maximum
        // more than PEAK_REFINE_MARGIN below the grid's cannot be the peak: the refine points sample every
        // resonance within 1/8 of its bandwidth (under 0.3 dB short of its top).
        if g[i] > left && g[i] >= right && g[i] >= grid_peak * PEAK_REFINE_MARGIN {
            let a = ln_f[i.saturating_sub(1)];
            let b = ln_f[(i + 1).min(ln_f.len() - 1)];
            peak = peak.max(golden_max(gain, a, b));
        }
    }
    20.0 * peak.log10()
}

/// Maximum of `f` on `[a, b]` by golden-section search (`f` unimodal there).
fn golden_max(f: impl Fn(f64) -> f64, mut a: f64, mut b: f64) -> f64 {
    const INV_PHI: f64 = 0.618_033_988_749_894_9;
    let mut c = b - INV_PHI * (b - a);
    let mut d = a + INV_PHI * (b - a);
    let (mut fc, mut fd) = (f(c), f(d));
    for _ in 0..PEAK_GOLDEN_ITERATIONS {
        if fc >= fd {
            b = d;
            d = c;
            fd = fc;
            c = b - INV_PHI * (b - a);
            fc = f(c);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + INV_PHI * (b - a);
            fd = f(d);
        }
    }
    fc.max(fd).max(f(a)).max(f(b))
}
