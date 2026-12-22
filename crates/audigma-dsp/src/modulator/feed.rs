//! Where the one-channel byte loop takes its dither from.
//!
//! On aarch64 the samples are made a chunk ahead in a tight loop, which is much faster on
//! Cortex-A73 class cores than drawing them between the integrator updates. Elsewhere they are drawn
//! in the loop: on x86-64 buffering them is the slower form. The sample sequence is the same.

#[cfg(target_arch = "aarch64")]
use super::DITHER_CHUNK_BYTES;
use super::TpdfDither;

/// Draws each sample when the loop asks for it.
#[cfg(not(target_arch = "aarch64"))]
pub(super) struct DitherFeed(Option<TpdfDither>);

#[cfg(not(target_arch = "aarch64"))]
impl DitherFeed {
    #[inline(always)]
    pub(super) fn new(dither: Option<TpdfDither>) -> Self {
        Self(dither)
    }

    /// To be called before the 8 samples of output byte `byte` of a tile of `bytes`.
    #[inline(always)]
    pub(super) fn start_byte(&mut self, _byte: usize, _bytes: usize) {}

    /// The sample of bit `bit` of the current byte (0.0 without dither). Bits come in order, each
    /// once.
    #[inline(always)]
    pub(super) fn sample(&mut self, _bit: usize) -> f64 {
        match self.0 {
            Some(ref mut d) => d.next_sample(),
            None => 0.0,
        }
    }

    /// The generator as it is after the sample of bit `bit` of byte `byte`, the last one drawn.
    #[inline(always)]
    pub(super) fn after_step(self, _byte: usize, _bit: usize) -> Option<TpdfDither> {
        self.0
    }

    /// The generator after the whole tile.
    #[inline(always)]
    pub(super) fn finish(self) -> Option<TpdfDither> {
        self.0
    }
}

/// Holds the samples of [`DITHER_CHUNK_BYTES`] output bytes.
#[cfg(target_arch = "aarch64")]
pub(super) struct DitherFeed {
    /// Past the current chunk.
    ahead: Option<TpdfDither>,
    /// At the start of the current chunk.
    chunk_start: Option<TpdfDither>,
    /// Stays zero without dither.
    chunk: [[f64; 8]; DITHER_CHUNK_BYTES],
    /// The current byte within the chunk.
    at: usize,
}

#[cfg(target_arch = "aarch64")]
impl DitherFeed {
    #[inline(always)]
    pub(super) fn new(dither: Option<TpdfDither>) -> Self {
        Self {
            ahead: dither,
            chunk_start: None,
            chunk: [[0.0; 8]; DITHER_CHUNK_BYTES],
            at: 0,
        }
    }

    #[inline(always)]
    pub(super) fn start_byte(&mut self, byte: usize, bytes: usize) {
        self.at = byte % DITHER_CHUNK_BYTES;
        if self.at == 0 {
            self.chunk_start.clone_from(&self.ahead);
            if let Some(ref mut ahead) = self.ahead {
                // Never past the tile, so that `ahead` ends where drawing one by one would.
                let len = (bytes - byte).min(DITHER_CHUNK_BYTES);
                let mut d = ahead.clone();
                for sample in self.chunk[..len].as_flattened_mut() {
                    *sample = d.next_sample();
                }
                *ahead = d;
            }
        }
    }

    /// The sample of bit `bit` of the current byte (0.0 without dither). May be asked again.
    #[inline(always)]
    pub(super) fn sample(&self, bit: usize) -> f64 {
        self.chunk[self.at][bit]
    }

    pub(super) fn after_step(self, byte: usize, bit: usize) -> Option<TpdfDither> {
        let mut d = self.chunk_start?;
        for _ in 0..=8 * (byte % DITHER_CHUNK_BYTES) + bit {
            d.next_sample();
        }
        Some(d)
    }

    #[inline(always)]
    pub(super) fn finish(self) -> Option<TpdfDither> {
        self.ahead
    }
}
