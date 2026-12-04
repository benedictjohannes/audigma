//! Stereo crossfeed for headphones, layer 1: pure, config-free, plain values.
//!
//! Over headphones each ear hears one channel only, so a hard-panned source sits inside one ear. A crossfeed
//! mixes a low-passed, attenuated copy of each channel into the other, as a loudspeaker's sound reaches the far
//! ear around the head. This module is the design maths of that mix: parameters to realised sections, the
//! response of both paths, the auto-preamp and a glide between two designs. It has no I/O and no allocation
//! on the per-update path, so a daemon and an embedder that drives the converter itself use the same functions.
//!
//! # Structure
//!
//! The stage is the symmetric 2x2 matrix
//!
//! $$\begin{pmatrix} L' \\ R' \end{pmatrix} = \begin{pmatrix} H_d & H_c \\ H_c & H_d \end{pmatrix}
//! \begin{pmatrix} L \\ R \end{pmatrix}$$
//!
//! with $H_d$ the direct path and $H_c$ the cross path. Both paths are first order:
//!
//! $$H(s) = \frac{h_\infty\, s/\omega_p + h_0}{1 + s/\omega_p}$$
//!
//! the cross path a low-pass ($h_\infty = 0$), the direct path a shelf that rises from $h_0 < 1$ to $h_\infty = 1$
//! (it gives back the low-frequency level the cross path took from it). [`CrossfeedVariant`] chooses how the two
//! $(h_0, \omega_p)$ pairs follow from the cutoff and the feed level.
//!
//! # Variants
//!
//! Both variants take a cutoff $f_c$ (the cross path's pole) and a feed level $F$ in dB, defined alike: the
//! direct-to-cross level ratio at low frequencies, $F = 20 \log_{10}(H_d(0)/H_c(0))$.
//!
//! - [`CrossfeedVariant::Bauer`]: the filter of libbs2b (Boris Mikhaylov's "Bauer stereophonic-to-binaural"), which
//!   models Siegfried Linkwitz's 1971 headphone circuit (a refinement of Benjamin Bauer's 1961 inductor network;
//!   Chu Moy's 1998 revision). With $F$ in dB, $G_\text{lo}$ and $G_\text{hi}$ in the linear domain:
//!   $$GB_\text{lo} = -\tfrac56 F - 3,\quad GB_\text{hi} = \tfrac16 F - 3,\quad G_\text{lo} = 10^{GB_\text{lo}/20},
//!   \quad G_\text{hi} = 1 - 10^{GB_\text{hi}/20},$$
//!   the cross path is $G_\text{lo} / (1 + s/\omega_c)$ and the direct path
//!   $((1 - G_\text{hi}) + s/\omega_h) / (1 + s/\omega_h)$ with
//!   $f_h = f_c\, 2^{(GB_\text{lo} - 20 \log_{10} G_\text{hi}) / 12}$. libbs2b also scales both paths by
//!   $1 / (1 - G_\text{hi} + G_\text{lo})$ "against overloading"; here that scale is not part of the shape (it is
//!   the auto-preamp's job below, which finds the same value because the Bauer peak is at DC).
//! - [`CrossfeedVariant::Meier`]: Jan Meier's "natural crossfeed" network (Meier Audio Corda; HeadWize 1999):
//!   $H_c = a / (1 + s/\omega_c)$ and $H_d = 1 - H_c$ with $a = 1 / (1 + 10^{F/20})$. The network is a resistive
//!   bridge, so $H_d + H_c = 1$ at every frequency, in magnitude and phase: a mono signal passes unchanged and
//!   there is no comb filtering, which is the design's point. Its component values (1 kΩ, 470 nF, 2.2 kΩ) are
//!   $f_c$ = 650 Hz and $F$ = 10.1 dB. This is *not* libbs2b's "Jan Meier" preset (650 Hz / 9.5 dB of the Bauer
//!   structure above), which only borrows the numbers.
//!
//! # Fidelity target
//!
//! As the equalizer (`crate::eq`) each realised path reproduces its *analog prototype's* magnitude at every
//! running rate, so the same setting sounds the same on a 44.1 kHz and a 352.8 kHz stream. The first-order
//! counterpart of the equalizer's matched design:
//! - the **pole** is the analog pole mapped by $z = e^{sT}$ (exact position);
//! - the **zero** is chosen so the gain at DC and the magnitude at Nyquist equal the prototype's (the endpoint
//!   matching of Vicanek's matched filters, for one pole; see [`OnePoleSection`]). The error against the
//!   prototype is then below 0.03 dB for $f \le$ 2 kHz at 44.1 kHz and smaller at higher rates, and at most
//!   1 dB near Nyquist in the cross path's stopband (more than 35 dB down);
//! - for [`CrossfeedVariant::Meier`] the direct path's Nyquist magnitude is $1 - |H_c(\text{Nyq})|$, so the
//!   realised $H_d + H_c = 1$ exactly (not only in magnitude). Against the prototype's $|H_d|$ this costs under
//!   0.01 dB at 352.8 kHz and 0.11 dB at 44.1 kHz at the 2 kHz, 15 dB extreme.
//!
//! # Headroom
//!
//! The stage must not add level at any frequency: [`Crossfeed::auto_preamp`] measures the realised peak of
//! $\max_f (|H_d| + |H_c|)$ and folds the attenuation $-\max(0, \text{peak})$ into both paths
//! ([`Crossfeed::preamp_db`]). $|H_d| + |H_c|$ is the exact worst case over two sinusoids each at full scale
//! with any inter-channel phase (the sup-norm of the matrix row). The 2-norm of the matrix,
//! $\max_f \max(|H_d + H_c|, |H_d - H_c|)$ (mid/side gains, the matrix is circulant), is smaller whenever $H_d$ and
//! $H_c$ are not in phase; it bounds the energy, not the peak. For [`CrossfeedVariant::Bauer`] both are the DC
//! gain $1 - G_\text{hi} + G_\text{lo}$ and agree; for [`CrossfeedVariant::Meier`] the 2-norm is exactly 1 and the
//! sup-norm peaks near 1 kHz (0.56 dB at 650 Hz / 10 dB).
//!
//! # Gliding
//!
//! Every variant is the same pair of one-pole sections, so [`Crossfeed::lerp`] blends two [`Crossfeed::shape`]s
//! (poles and mixing coefficients, before any preamp) and every intermediate is a stable, valid design, whatever
//! changed: cutoff, feed level or variant. A caller steps it once per sub-block over the glide and applies
//! [`Crossfeed::auto_preamp`] to each blend, so the preamp follows the exact peak of that intermediate (a blend is
//! not the response of a blended parameter set; blending the endpoints' preamps instead would leave the peak up to
//! 0.1 dB high across the extreme corners of the parameter range). The cost per update is one peak search, a few
//! microseconds and no allocation ([`Crossfeed::peak_gain_db`]).

use std::f64::consts::PI;

use thiserror::Error;

use crate::eq::EQ_MIN_RATE_HZ;
use crate::rates::PcmRateHz;

/// Lowest accepted cutoff, Hz (libbs2b's `BS2B_MINFCUT`).
pub const CROSSFEED_CUTOFF_MIN_HZ: f64 = 300.0;
/// Highest accepted cutoff, Hz (libbs2b's `BS2B_MAXFCUT`).
pub const CROSSFEED_CUTOFF_MAX_HZ: f64 = 2000.0;
/// Lowest accepted feed level, dB (libbs2b's `BS2B_MINFEED`, 1 dB).
pub const CROSSFEED_FEED_MIN_DB: f64 = 1.0;
/// Highest accepted feed level, dB (libbs2b's `BS2B_MAXFEED`, 15 dB).
pub const CROSSFEED_FEED_MAX_DB: f64 = 15.0;
/// Lowest running rate [`Crossfeed::realise`] accepts (the equalizer's).
pub const CROSSFEED_MIN_RATE_HZ: u32 = EQ_MIN_RATE_HZ;

/// Which published crossfeed the parameters describe (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CrossfeedVariant {
    /// libbs2b / Linkwitz: low-pass cross path, high-shelf direct path, independent poles.
    Bauer,
    /// Jan Meier's natural crossfeed: $H_d = 1 - H_c$, one shared pole.
    Meier,
}

impl CrossfeedVariant {
    /// Default cutoff, Hz: 700 for [`Self::Bauer`] (libbs2b's default), 650 for [`Self::Meier`].
    pub const fn default_cutoff_hz(self) -> f64 {
        match self {
            Self::Bauer => 700.0,
            Self::Meier => 650.0,
        }
    }

    /// Default feed level, dB: 4.5 for [`Self::Bauer`] (libbs2b's default), 10 for [`Self::Meier`].
    pub const fn default_feed_db(self) -> f64 {
        match self {
            Self::Bauer => 4.5,
            Self::Meier => 10.0,
        }
    }
}

/// What the listener asks for: plain values, no configuration types.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossfeedParams {
    pub variant: CrossfeedVariant,
    /// Cutoff of the cross path, Hz ([`CROSSFEED_CUTOFF_MIN_HZ`] to [`CROSSFEED_CUTOFF_MAX_HZ`]).
    pub cutoff_hz: f64,
    /// Feed level, dB: direct-to-cross level ratio at low frequencies ([`CROSSFEED_FEED_MIN_DB`] to
    /// [`CROSSFEED_FEED_MAX_DB`]); larger is less crossfeed.
    pub feed_db: f64,
}

/// Why a parameter value is not accepted.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum CrossfeedProblem {
    #[error("cutoff_hz {0} is outside {CROSSFEED_CUTOFF_MIN_HZ} to {CROSSFEED_CUTOFF_MAX_HZ}")]
    CutoffOutOfRange(f64),
    #[error("feed_db {0} is outside {CROSSFEED_FEED_MIN_DB} to {CROSSFEED_FEED_MAX_DB}")]
    FeedOutOfRange(f64),
}

impl CrossfeedParams {
    /// libbs2b's default: 700 Hz, 4.5 dB (between Linkwitz's original 3 dB and Chu Moy's 6 dB).
    pub const BAUER_DEFAULT: Self = Self::bauer(700.0, 4.5);
    /// libbs2b's `BS2B_CMOY_CLEVEL`: Chu Moy's revision of Linkwitz's circuit, 700 Hz, 6 dB.
    pub const CHU_MOY: Self = Self::bauer(700.0, 6.0);
    /// libbs2b's `BS2B_JMEIER_CLEVEL`: the Bauer structure at 650 Hz, 9.5 dB (not Meier's network).
    pub const JAN_MEIER_BS2B: Self = Self::bauer(650.0, 9.5);
    /// Meier's natural crossfeed network as published (1 kΩ / 470 nF / 2.2 kΩ: 650 Hz, 10.1 dB), rounded to 10 dB.
    pub const MEIER: Self = Self::meier(650.0, 10.0);

    pub const fn bauer(cutoff_hz: f64, feed_db: f64) -> Self {
        Self {
            variant: CrossfeedVariant::Bauer,
            cutoff_hz,
            feed_db,
        }
    }

    pub const fn meier(cutoff_hz: f64, feed_db: f64) -> Self {
        Self {
            variant: CrossfeedVariant::Meier,
            cutoff_hz,
            feed_db,
        }
    }

    /// The parameters of `variant` with every value left `None` at the variant's default
    /// ([`CrossfeedVariant::default_cutoff_hz`], [`CrossfeedVariant::default_feed_db`]).
    pub const fn new(
        variant: CrossfeedVariant,
        cutoff_hz: Option<f64>,
        feed_db: Option<f64>,
    ) -> Self {
        Self {
            variant,
            cutoff_hz: match cutoff_hz {
                Some(v) => v,
                None => variant.default_cutoff_hz(),
            },
            feed_db: match feed_db {
                Some(v) => v,
                None => variant.default_feed_db(),
            },
        }
    }

    /// Checks both ranges; NaN and infinities are out of range.
    pub fn validate(&self) -> Result<(), CrossfeedProblem> {
        if !(CROSSFEED_CUTOFF_MIN_HZ..=CROSSFEED_CUTOFF_MAX_HZ).contains(&self.cutoff_hz) {
            return Err(CrossfeedProblem::CutoffOutOfRange(self.cutoff_hz));
        }
        if !(CROSSFEED_FEED_MIN_DB..=CROSSFEED_FEED_MAX_DB).contains(&self.feed_db) {
            return Err(CrossfeedProblem::FeedOutOfRange(self.feed_db));
        }
        Ok(())
    }

    /// The analog prototype's response of both paths at `freq_hz` (rate independent, no preamp, parameters not
    /// validated: the caller guarantees finite, positive values).
    pub fn prototype_response(&self, freq_hz: f64) -> CrossfeedResponse {
        let [direct, cross] = self.paths();
        CrossfeedResponse {
            direct: direct.response(freq_hz),
            cross: cross.response(freq_hz),
        }
    }

    /// The two analog first-order paths `[direct, cross]`.
    fn paths(&self) -> [FirstOrder; 2] {
        let fc = self.cutoff_hz;
        match self.variant {
            CrossfeedVariant::Bauer => {
                let gb_lo = -self.feed_db * 5.0 / 6.0 - 3.0;
                let gb_hi = self.feed_db / 6.0 - 3.0;
                let g_lo = 10f64.powf(gb_lo / 20.0);
                let g_hi = 1.0 - 10f64.powf(gb_hi / 20.0);
                let fh = fc * 2f64.powf((gb_lo - 20.0 * g_hi.log10()) / 12.0);
                [
                    FirstOrder {
                        dc: 1.0 - g_hi,
                        hf: 1.0,
                        pole_hz: fh,
                    },
                    FirstOrder {
                        dc: g_lo,
                        hf: 0.0,
                        pole_hz: fc,
                    },
                ]
            }
            CrossfeedVariant::Meier => {
                let a = 1.0 / (1.0 + 10f64.powf(self.feed_db / 20.0));
                [
                    FirstOrder {
                        dc: 1.0 - a,
                        hf: 1.0,
                        pole_hz: fc,
                    },
                    FirstOrder {
                        dc: a,
                        hf: 0.0,
                        pole_hz: fc,
                    },
                ]
            }
        }
    }
}

impl Default for CrossfeedParams {
    fn default() -> Self {
        Self::BAUER_DEFAULT
    }
}

/// A complex number (the crate has no other use for one).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Complex {
    pub re: f64,
    pub im: f64,
}

impl Complex {
    pub fn abs(self) -> f64 {
        self.re.hypot(self.im)
    }
}

impl std::ops::Add for Complex {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self {
            re: self.re + o.re,
            im: self.im + o.im,
        }
    }
}

impl std::ops::Sub for Complex {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self {
            re: self.re - o.re,
            im: self.im - o.im,
        }
    }
}

/// $H_d$ and $H_c$ at one frequency.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossfeedResponse {
    pub direct: Complex,
    pub cross: Complex,
}

impl CrossfeedResponse {
    /// $|H_d + H_c|$: the gain of a mono (L = R) signal.
    pub fn mid_gain(&self) -> f64 {
        (self.direct + self.cross).abs()
    }

    /// $|H_d - H_c|$: the gain of an anti-phase (L = -R) signal.
    pub fn side_gain(&self) -> f64 {
        (self.direct - self.cross).abs()
    }

    /// $\max(|H_d + H_c|, |H_d - H_c|)$: the 2-norm of the matrix at this frequency.
    pub fn eigen_gain(&self) -> f64 {
        self.mid_gain().max(self.side_gain())
    }

    /// $|H_d| + |H_c|$: the worst case on one channel for full-scale sinusoids on both, any phase between them.
    pub fn channel_gain(&self) -> f64 {
        self.direct.abs() + self.cross.abs()
    }
}

/// An analog first-order path `(hf s/wp + dc) / (1 + s/wp)`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FirstOrder {
    /// Gain at DC.
    dc: f64,
    /// Gain at infinity.
    hf: f64,
    pole_hz: f64,
}

impl FirstOrder {
    fn response(&self, freq_hz: f64) -> Complex {
        let x = freq_hz / self.pole_hz;
        // (dc + j x hf) / (1 + j x)
        let den = 1.0 + x * x;
        Complex {
            re: (self.dc + x * x * self.hf) / den,
            im: x * (self.hf - self.dc) / den,
        }
    }

    /// The one-pole section with this path's DC gain, the given gain at Nyquist and the pole mapped by
    /// `z = e^{-2 pi f_p / f_s}` (`g = tanh(pi f_p / f_s)`).
    fn realise(&self, rate_hz: f64, nyquist_gain: f64) -> OnePoleSection {
        let g = (PI * self.pole_hz / rate_hz).tanh();
        OnePoleSection {
            g,
            big_g: g / (1.0 + g),
            m0: nyquist_gain,
            m1: self.dc - nyquist_gain,
        }
    }
}

/// Integrator state of one [`OnePoleSection`]; zero is silence.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OnePoleState {
    s: f64,
}

impl OnePoleState {
    pub const ZERO: Self = Self { s: 0.0 };

    pub fn reset(&mut self) {
        *self = Self::ZERO;
    }
}

/// One realised path: a trapezoidal (TPT) one-pole low-pass with unity DC gain, mixed with its input,
/// $y = m_0 x + m_1\, \text{lp}(x)$.
///
/// Its analog-equivalent transfer function (the inverse bilinear transform of the realised filter) is
/// $(n_1 v + n_0)/(v + 1)$ with $v = (1 - z^{-1}) / (g (1 + z^{-1}))$, $n_1 = m_0$, $n_0 = m_0 + m_1$: $n_0$
/// is the gain at DC and $n_1$ the gain at Nyquist. The matched design sets $g = \tanh(\pi f_p / f_s)$ (the pole
/// at $z = e^{-2\pi f_p/f_s}$), $n_0$ = the prototype's DC gain and $n_1$ = its magnitude at Nyquist.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnePoleSection {
    /// Warped pole `g` and the update gain `g / (1 + g)` derived from it.
    g: f64,
    big_g: f64,
    m0: f64,
    m1: f64,
}

impl OnePoleSection {
    /// Passes its input unchanged.
    pub const IDENTITY: Self = Self {
        g: 1.0,
        big_g: 0.5,
        m0: 1.0,
        m1: 0.0,
    };
    /// Outputs silence.
    pub const SILENCE: Self = Self {
        g: 1.0,
        big_g: 0.5,
        m0: 0.0,
        m1: 0.0,
    };

    /// The section whose parameters (`g`, `m0`, `m1`) are the linear blend of two sections; `t = 0` gives `a` and
    /// `t = 1` gives `b`, bit for bit. `g` stays positive (convex combination), which is all the trapezoidal
    /// realisation needs; the update gain is rebuilt from the blended `g`.
    pub fn lerp(a: &Self, b: &Self, t: f64) -> Self {
        let s = 1.0 - t;
        let mix = |x: f64, y: f64| s * x + t * y;
        let g = mix(a.g, b.g);
        Self {
            g,
            big_g: g / (1.0 + g),
            m0: mix(a.m0, b.m0),
            m1: mix(a.m1, b.m1),
        }
    }

    /// One sample. No allocation.
    #[inline]
    pub fn process_sample(&self, state: &mut OnePoleState, x: f64) -> f64 {
        let v = self.big_g * (x - state.s);
        let lp = v + state.s;
        state.s = lp + v;
        self.m0 * x + self.m1 * lp
    }

    /// Filters `buf` in place, carrying `state`. No allocation.
    #[inline]
    pub fn process(&self, state: &mut OnePoleState, buf: &mut [f64]) {
        for x in buf.iter_mut() {
            *x = self.process_sample(state, *x);
        }
    }

    /// Realised response `H(e^{j 2 pi f / fs})` at `freq_hz` (0 to `rate / 2`).
    pub fn response(&self, freq_hz: f64, rate: PcmRateHz) -> Complex {
        // lp(z) = G (1 + z^-1) / (1 - (1 - 2G) z^-1), z^-1 = e^{-jw}.
        let w = 2.0 * PI * freq_hz / f64::from(rate.get());
        let (sin, cos) = w.sin_cos();
        let (zr, zi) = (cos, -sin);
        let big_g = self.big_g;
        let (nr, ni) = (big_g * (1.0 + zr), big_g * zi);
        let p = 1.0 - 2.0 * big_g;
        let (dr, di) = (1.0 - p * zr, -p * zi);
        let den = dr * dr + di * di;
        let lp = Complex {
            re: (nr * dr + ni * di) / den,
            im: (ni * dr - nr * di) / den,
        };
        Complex {
            re: self.m0 + self.m1 * lp.re,
            im: self.m1 * lp.im,
        }
    }
}

/// Integrator states of a [`Crossfeed`]: one per path per channel; zero is silence.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CrossfeedState {
    left_direct: OnePoleState,
    left_cross: OnePoleState,
    right_direct: OnePoleState,
    right_cross: OnePoleState,
}

impl CrossfeedState {
    pub const ZERO: Self = Self {
        left_direct: OnePoleState::ZERO,
        left_cross: OnePoleState::ZERO,
        right_direct: OnePoleState::ZERO,
        right_cross: OnePoleState::ZERO,
    };

    pub fn reset(&mut self) {
        *self = Self::ZERO;
    }
}

/// A realised crossfeed at one running rate: both paths, and the preamp folded into them.
///
/// [`Self::shape`] is the design without preamp (what a glide blends); [`Self::auto_preamp`] folds in the
/// attenuation that keeps the stage from adding level; [`Self::realise`] is both.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossfeed {
    direct: OnePoleSection,
    cross: OnePoleSection,
    preamp_db: f64,
}

/// Log-spaced points of the peak search, from [`PEAK_MIN_HZ`] to Nyquist (DC is added).
const PEAK_GRID_POINTS: usize = 192;
/// Lowest grid frequency of the peak search; below it every path is within 1e-6 of its DC gain.
const PEAK_MIN_HZ: f64 = 1.0;
/// Golden-section iterations around the best grid point (the bracket shrinks to 0.618^40 of two grid steps).
const PEAK_GOLDEN_ITERATIONS: usize = 40;

impl Crossfeed {
    /// Direct path unity, no cross path, no preamp: the stage as a bypass.
    pub const BYPASS: Self = Self {
        direct: OnePoleSection::IDENTITY,
        cross: OnePoleSection::SILENCE,
        preamp_db: 0.0,
    };

    /// The matched design of `params` at `rate` (see the module documentation), without preamp. The parameters
    /// are not validated ([`CrossfeedParams::validate`]). No allocation.
    ///
    /// # Panics
    /// If `rate` is below [`CROSSFEED_MIN_RATE_HZ`].
    pub fn shape(params: &CrossfeedParams, rate: PcmRateHz) -> Self {
        assert!(
            rate.get() >= CROSSFEED_MIN_RATE_HZ,
            "crossfeed running rate {} Hz is below {CROSSFEED_MIN_RATE_HZ} Hz",
            rate.get()
        );
        let fs = f64::from(rate.get());
        let nyquist = 0.5 * fs;
        let [direct, cross] = params.paths();
        let cross_nyquist = cross.response(nyquist).abs();
        // Meier: `H_d = 1 - H_c` must hold for the realised sections too, so the direct path's Nyquist magnitude
        // is the complement of the cross path's (the prototype's `|H_d|` differs from it by under 0.01 dB).
        let direct_nyquist = match params.variant {
            CrossfeedVariant::Bauer => direct.response(nyquist).abs(),
            CrossfeedVariant::Meier => 1.0 - cross_nyquist,
        };
        Self {
            direct: direct.realise(fs, direct_nyquist),
            cross: cross.realise(fs, cross_nyquist),
            preamp_db: 0.0,
        }
    }

    /// [`Self::shape`] followed by [`Self::auto_preamp`]: the design whose realised
    /// $\max_f (|H_d| + |H_c|)$ is 0 dB (or lower, when the shape never exceeds it).
    ///
    /// Cost: one peak search (about 240 response evaluations, a few microseconds), no allocation.
    ///
    /// # Panics
    /// If `rate` is below [`CROSSFEED_MIN_RATE_HZ`].
    pub fn realise(params: &CrossfeedParams, rate: PcmRateHz) -> Self {
        Self::shape(params, rate).auto_preamp(rate)
    }

    /// The blend of two designs at the same rate, `t` in `0..=1`: [`OnePoleSection::lerp`] per path, and the
    /// preamp (of the blended gains, as sections carry it) as the blend of the two linear gains. `t = 0` gives
    /// `a` and `t = 1` gives `b`, bit for bit. A glide blends [`Self::shape`]s and calls [`Self::auto_preamp`] on
    /// each blend (one peak search per sub-block, see [`Self::peak_gain_db`]).
    pub fn lerp(a: &Self, b: &Self, t: f64) -> Self {
        let gain = |x: &Self| 10f64.powf(x.preamp_db / 20.0);
        let preamp_db = if t == 0.0 {
            a.preamp_db
        } else if t == 1.0 {
            b.preamp_db
        } else {
            20.0 * ((1.0 - t) * gain(a) + t * gain(b)).log10()
        };
        Self {
            direct: OnePoleSection::lerp(&a.direct, &b.direct, t),
            cross: OnePoleSection::lerp(&a.cross, &b.cross, t),
            preamp_db,
        }
    }

    /// `self` with its gain changed by `delta_db` (both paths), accumulated in [`Self::preamp_db`].
    #[must_use]
    pub fn with_gain_db(mut self, delta_db: f64) -> Self {
        let k = 10f64.powf(delta_db / 20.0);
        for s in [&mut self.direct, &mut self.cross] {
            s.m0 *= k;
            s.m1 *= k;
        }
        self.preamp_db += delta_db;
        self
    }

    /// `self` with the preamp that brings [`Self::peak_gain_db`] to 0 dB folded in, `-max(0, peak)`: the stage
    /// then never adds level at any frequency. A shape whose peak is already below 0 dB is left as it is.
    /// Cost: one [`Self::peak_gain_db`]; no allocation.
    #[must_use]
    pub fn auto_preamp(self, rate: PcmRateHz) -> Self {
        let peak = self.peak_gain_db(rate);
        self.with_gain_db(-peak.max(0.0))
    }

    /// The gain folded into the sections by [`Self::auto_preamp`] / [`Self::with_gain_db`], dB (0 for a shape).
    pub fn preamp_db(&self) -> f64 {
        self.preamp_db
    }

    /// Realised response of both paths at `freq_hz` (0 to `rate / 2`), preamp included.
    pub fn response(&self, freq_hz: f64, rate: PcmRateHz) -> CrossfeedResponse {
        CrossfeedResponse {
            direct: self.direct.response(freq_hz, rate),
            cross: self.cross.response(freq_hz, rate),
        }
    }

    /// `max_f 20 log10 (|H_d| + |H_c|)` of the realised sections from DC to Nyquist, preamp included.
    ///
    /// A fixed grid of DC and 192 log-spaced frequencies from 1 Hz to Nyquist, then a golden-section refinement
    /// of the best point between its neighbours (both paths are first order, so $|H_d| + |H_c|$ has one maximum
    /// in that bracket). Cost: about 192 + 42 response evaluations, a few microseconds at any rate; no
    /// allocation, so it can run once per sub-block of a glide.
    pub fn peak_gain_db(&self, rate: PcmRateHz) -> f64 {
        let gain = |f: f64| self.response(f, rate).channel_gain();
        let nyquist = 0.5 * f64::from(rate.get());
        let step = (nyquist / PEAK_MIN_HZ).ln() / (PEAK_GRID_POINTS - 1) as f64;
        let at = |i: usize| {
            if i == 0 {
                0.0
            } else {
                PEAK_MIN_HZ * (step * (i - 1) as f64).exp()
            }
        };
        let (mut best, mut best_i) = (gain(0.0), 0);
        for i in 1..=PEAK_GRID_POINTS {
            let g = gain(at(i));
            if g > best {
                (best, best_i) = (g, i);
            }
        }
        // The bracket is in ln f; DC counts as PEAK_MIN_HZ / 2 (a flat approach to DC makes this harmless).
        let ln_at = |i: usize| at(i.max(1)).ln() - if i == 0 { step } else { 0.0 };
        let lo = ln_at(best_i.saturating_sub(1));
        let hi = ln_at((best_i + 1).min(PEAK_GRID_POINTS));
        let mut peak = best;
        if best_i > 0 {
            let (mut a, mut b) = (lo, hi);
            const INV_PHI: f64 = 0.618_033_988_749_894_9;
            let g = |v: f64| gain(v.exp());
            let (mut c, mut d) = (b - INV_PHI * (b - a), a + INV_PHI * (b - a));
            let (mut fc, mut fd) = (g(c), g(d));
            for _ in 0..PEAK_GOLDEN_ITERATIONS {
                if fc >= fd {
                    (b, d, fd) = (d, c, fc);
                    c = b - INV_PHI * (b - a);
                    fc = g(c);
                } else {
                    (a, c, fc) = (c, d, fd);
                    d = a + INV_PHI * (b - a);
                    fd = g(d);
                }
            }
            peak = peak.max(fc).max(fd);
        }
        20.0 * peak.log10()
    }

    /// Crossfeeds `left` and `right` in place, carrying `state`: `L' = H_d L + H_c R`, `R' = H_c L + H_d R`.
    /// No allocation.
    ///
    /// # Panics
    /// If the slices differ in length.
    pub fn process(&self, state: &mut CrossfeedState, left: &mut [f64], right: &mut [f64]) {
        assert_eq!(
            left.len(),
            right.len(),
            "crossfeed channels differ in length"
        );
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (xl, xr) = (*l, *r);
            *l = self.direct.process_sample(&mut state.left_direct, xl)
                + self.cross.process_sample(&mut state.right_cross, xr);
            *r = self.direct.process_sample(&mut state.right_direct, xr)
                + self.cross.process_sample(&mut state.left_cross, xl);
        }
    }
}

#[cfg(test)]
mod tests;
