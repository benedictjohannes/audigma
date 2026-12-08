//! The daemon's EQ change policy: which chain runs, which chain
//! fades in, and where a fade stands. No audio maths: the engine mechanism ([`EqControls`]) does the
//! fading, this type only decides *when*.
//!
//! One [`EqResolver`] lives on the streaming loop thread for the life of a run. Per tile the loop
//! calls [`EqResolver::begin`] for the controls and, after the dispatch, [`EqResolver::advance`]
//! with the EQ-site sample count the dispatch consumed.
//!
//! # Real-time contract
//! Neither call allocates, frees, or blocks: the slot is only `try_lock`ed, and every
//! `Arc<CompiledEq>` the resolver lets go of goes into the return queue (an `rtrb` ring drained by
//! [`DaemonControlHandle::publish_eq`](crate::DaemonControlHandle::publish_eq) on the apply thread),
//! so the last reference is dropped there. If the queue is full the chain waits in a four-entry
//! backlog and the resolver takes nothing new from the slot until the backlog is flushed. Three
//! of the four entries are enough: one promotion, one displaced pending chain or rejected chain, and one
//! same-as-current chain can be outstanding at once.
//!
//! # Fade lead
//! A minimum-phase fade starts at the next tile (`EqFade::start = 0`): the incoming chain's bank
//! starts from zero states and rings up under the fade, which costs no more than a running chain.
//! A linear-phase fade is scheduled `2 B` samples after the next tile, `B` being the convolver
//! block size at the running rate ([`block_size_for_rate`]), because the incoming filter's state is
//! then free to build. The convolver state starts a filter first seen with its output needed `2 B` or more
//! samples after the block now playing for nothing, whatever the phase of that block relative to the
//! tile (`start >= q + 2 B` for every call position, as `q` never exceeds the call's first sample), so a
//! preset change adds no burst to its tile (`ConvolverState::process_fade` has the cost of each
//! plan). `B` is 512 to 4096 samples across the rate tiers, about 11.6 ms at 44.1 kHz and 10.7 ms at 384 kHz, so `2 B` is
//! about 23 ms at every tier, small against the `~0.2 s` the linear stage already delays by. A new
//! publish while a fade is scheduled or running waits in the pending slot like any other, and the
//! fade is promoted `F` samples after its start, not after its creation.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use audigma_dsp::convolution::block_size_for_rate;
use audigma_dsp::{CompiledEq, FilterPhase, PcmRateHz};
use rtrb::Producer;

use crate::worker::EqControls;

/// The apply thread's mailbox: the outer `Some` is a newly published change, the inner `None` is
/// "no EQ" (bypass).
pub type EqSlot = Mutex<Option<Option<Arc<CompiledEq>>>>;

/// Chain-change policy of the live loop, see the module documentation.
#[derive(Debug)]
pub struct EqResolver {
    current: Option<Arc<CompiledEq>>,
    /// The fade target (`None` fades to no EQ) and the EQ-site samples elapsed since its start. Negative
    /// while the start is ahead: a fade is created at `-lead`, so it starts `lead` samples after the
    /// tile it is created for.
    fade: Option<(Option<Arc<CompiledEq>>, i64)>,
    /// A change taken while a fade ran; the newest wins and intermediate ones are skipped.
    pending: Option<Option<Arc<CompiledEq>>>,
    last_generation: u64,
    /// Chains that could not enter a full return queue yet.
    backlog: [Option<Arc<CompiledEq>>; 4],
    fade_samples: u64,
    /// Samples between the tile a fade is created for and its start, see the module documentation.
    lead: i64,
    rate: PcmRateHz,
    phase: FilterPhase,
    channels: usize,
}

impl EqResolver {
    /// `current` is the pipeline's prepared chain, `rate`, `phase` and `channels` the running pool's, and
    /// `fade_samples` its `eq_fade_samples()`. Whatever the slot holds at start is taken on the first
    /// `begin` (a duplicate of `current` is skipped there, anything else fades in).
    pub fn new(
        current: Option<Arc<CompiledEq>>,
        rate: PcmRateHz,
        phase: FilterPhase,
        channels: usize,
        fade_samples: usize,
    ) -> Self {
        let lead = match phase {
            FilterPhase::Minimum => 0,
            FilterPhase::Linear => 2 * block_size_for_rate(rate.get()) as i64,
        };
        Self {
            current,
            fade: None,
            pending: None,
            last_generation: 0,
            backlog: [None, None, None, None],
            fade_samples: fade_samples as u64,
            lead,
            rate,
            phase,
            channels,
        }
    }

    /// The chain running now (the fade's source while one is running).
    pub fn current(&self) -> Option<&CompiledEq> {
        self.current.as_deref()
    }

    /// Whether a fade is running or scheduled ahead (its start is still to come).
    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
    }

    /// How far ahead of the next tile a fade is scheduled, in EQ-site samples: `0` in minimum phase,
    /// `2 B` in linear phase (see the module documentation).
    pub fn fade_lead_samples(&self) -> usize {
        self.lead as usize
    }

    /// Controls for the next dispatch. Call once per tile, before the dispatch.
    pub fn begin<'a>(
        &'a mut self,
        slot: &EqSlot,
        generation: &AtomicU64,
        returns: &mut Producer<Arc<CompiledEq>>,
    ) -> EqControls<'a> {
        self.flush_backlog(returns);
        if self.backlog.iter().all(Option::is_none) {
            let seen = generation.load(Ordering::Acquire);
            if seen != self.last_generation {
                let taken = match slot.try_lock() {
                    Ok(mut guard) => Some(guard.take()),
                    Err(TryLockError::Poisoned(e)) => Some(e.into_inner().take()),
                    Err(TryLockError::WouldBlock) => None,
                };
                if let Some(taken) = taken {
                    self.last_generation = seen;
                    if let Some(new) = taken {
                        self.accept(new, returns);
                    }
                }
            }
        }
        if self.fade.is_none()
            && let Some(next) = self.pending.take()
        {
            if same_chain(self.current.as_ref(), next.as_ref()) {
                self.retire(next, returns);
            } else {
                self.fade = Some((next, -self.lead));
            }
        }
        match &self.fade {
            None => EqControls::current(self.current.as_deref()),
            Some((incoming, elapsed)) => {
                EqControls::fading(self.current.as_deref(), incoming.as_deref(), -*elapsed)
            }
        }
    }

    /// Accounts for a finished dispatch: `eq_samples` is what `process_input_*` returned. Promotes
    /// the incoming chain once the fade has run its `F` samples, counted from the fade's actual start
    /// (`elapsed` is negative while the start is still ahead).
    pub fn advance(&mut self, eq_samples: usize, returns: &mut Producer<Arc<CompiledEq>>) {
        let Some((_, elapsed)) = &mut self.fade else {
            return;
        };
        *elapsed += eq_samples as i64;
        if *elapsed >= self.fade_samples as i64 {
            let (incoming, _) = self.fade.take().expect("fade checked above");
            let old = std::mem::replace(&mut self.current, incoming);
            self.retire(old, returns);
        }
    }

    fn accept(&mut self, new: Option<Arc<CompiledEq>>, returns: &mut Producer<Arc<CompiledEq>>) {
        if let Some(chain) = &new
            && (chain.rate() != self.rate
                || chain.channel_count() != self.channels
                || chain.phase() != self.phase)
        {
            // Compiled before a rate switch, for another layout, or for the other EQ phase: never
            // runs (the pool refuses it as well).
            self.retire(new, returns);
            return;
        }
        if let Some(old) = self.pending.replace(new) {
            self.retire(old, returns);
        }
    }

    fn flush_backlog(&mut self, returns: &mut Producer<Arc<CompiledEq>>) {
        for entry in &mut self.backlog {
            if let Some(chain) = entry.take()
                && let Err(rtrb::PushError::Full(chain)) = returns.push(chain)
            {
                *entry = Some(chain);
                return;
            }
        }
    }

    /// Hands a chain this thread must not free to the apply thread. `None` has nothing to free.
    fn retire(&mut self, chain: Option<Arc<CompiledEq>>, returns: &mut Producer<Arc<CompiledEq>>) {
        let Some(chain) = chain else { return };
        match returns.push(chain) {
            Ok(()) => {}
            Err(rtrb::PushError::Full(chain)) => {
                let free = self.backlog.iter_mut().find(|e| e.is_none());
                debug_assert!(free.is_some(), "EQ retire backlog overflow");
                match free {
                    Some(entry) => *entry = Some(chain),
                    // Unreachable by the bound (three outstanding at most, four entries). A leak
                    // beats a free on the real-time thread.
                    None => std::mem::forget(chain),
                }
            }
        }
    }
}

fn same_chain(a: Option<&Arc<CompiledEq>>, b: Option<&Arc<CompiledEq>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audigma_dsp::{EqFilter, EqFilterType, PreampMode, eq_fade_samples};
    use rtrb::{Consumer, RingBuffer};

    const RATE: u32 = 44_100;

    fn rate(hz: u32) -> PcmRateHz {
        PcmRateHz::new(hz).unwrap()
    }

    fn chain_at(hz: u32, channels: usize, gain_db: f64) -> Arc<CompiledEq> {
        let mut peak = EqFilter::new(EqFilterType::Peaking, 1000.0);
        peak.gain_db = Some(gain_db);
        let positions = &["FL", "FR", "FC", "LFE"][..channels];
        Arc::new(
            CompiledEq::compile(
                &[peak],
                None,
                positions,
                rate(hz),
                PreampMode::Auto,
                audigma_dsp::FilterPhase::Minimum,
            )
            .unwrap()
            .expect("non-flat"),
        )
    }

    fn chain(gain_db: f64) -> Arc<CompiledEq> {
        chain_at(RATE, 2, gain_db)
    }

    struct Rig {
        resolver: EqResolver,
        slot: EqSlot,
        generation: AtomicU64,
        tx: Producer<Arc<CompiledEq>>,
        rx: Consumer<Arc<CompiledEq>>,
        fade: u64,
    }

    impl Rig {
        fn new(current: Option<Arc<CompiledEq>>) -> Self {
            Self::with_phase(current, FilterPhase::Minimum)
        }

        fn with_phase(current: Option<Arc<CompiledEq>>, phase: FilterPhase) -> Self {
            let (tx, rx) = RingBuffer::new(16);
            let fade = eq_fade_samples(rate(RATE));
            Self {
                resolver: EqResolver::new(current, rate(RATE), phase, 2, fade),
                slot: Mutex::new(None),
                generation: AtomicU64::new(0),
                tx,
                rx,
                fade: fade as u64,
            }
        }

        fn publish(&self, chain: Option<Arc<CompiledEq>>) {
            *self.slot.lock().unwrap() = Some(chain);
            self.generation.fetch_add(1, Ordering::Release);
        }

        /// `(current id, fade (incoming id, start))` of the next dispatch.
        fn begin(&mut self) -> (Option<u64>, Option<(Option<u64>, i64)>) {
            let c = self
                .resolver
                .begin(&self.slot, &self.generation, &mut self.tx);
            (
                c.current.map(CompiledEq::id),
                c.fade.map(|f| (f.incoming.map(CompiledEq::id), f.start)),
            )
        }

        fn advance(&mut self, n: usize) {
            self.resolver.advance(n, &mut self.tx);
        }

        fn returned(&mut self) -> Vec<u64> {
            let mut out = Vec::new();
            while let Ok(c) = self.rx.pop() {
                out.push(c.id());
            }
            out
        }
    }

    #[test]
    fn publish_fades_and_promotes_after_f_samples() {
        let c0 = chain(3.0);
        let c1 = chain(-4.0);
        let (id0, id1) = (c0.id(), c1.id());
        let mut rig = Rig::new(Some(c0));
        assert_eq!(rig.begin(), (Some(id0), None));
        rig.publish(Some(c1));
        let n = (rig.fade as usize).div_ceil(3);
        for k in 0..3 {
            let (cur, fade) = rig.begin();
            assert_eq!(cur, Some(id0));
            assert_eq!(fade, Some((Some(id1), -((k * n) as i64))));
            // The third dispatch reaches F (3 * ceil(F / 3) >= F), the first two do not.
            rig.advance(n);
            if k < 2 {
                assert!(rig.resolver.is_fading());
                assert!(rig.returned().is_empty());
            }
        }
        assert!(!rig.resolver.is_fading());
        assert_eq!(rig.returned(), vec![id0]);
        assert_eq!(rig.begin(), (Some(id1), None));
    }

    fn linear_chain(gain_db: f64) -> Arc<CompiledEq> {
        let mut peak = EqFilter::new(EqFilterType::Peaking, 1000.0);
        peak.gain_db = Some(gain_db);
        Arc::new(
            CompiledEq::compile(
                &[peak],
                None,
                &["FL", "FR"],
                rate(RATE),
                PreampMode::Auto,
                FilterPhase::Linear,
            )
            .unwrap()
            .expect("non-flat"),
        )
    }

    /// `B` at 44.1 kHz.
    const B: i64 = 512;
    const TILE: usize = 256;

    #[test]
    fn lead_is_zero_in_minimum_phase_and_two_blocks_in_linear() {
        assert_eq!(Rig::new(None).resolver.fade_lead_samples(), 0);
        let rig = Rig::with_phase(None, FilterPhase::Linear);
        assert_eq!(rig.resolver.fade_lead_samples(), 2 * B as usize);
        let at_384k = EqResolver::new(None, rate(384_000), FilterPhase::Linear, 2, 7680);
        assert_eq!(at_384k.fade_lead_samples(), 8192);
    }

    #[test]
    fn linear_fade_starts_two_blocks_after_the_next_tile_and_promotes_f_after_its_start() {
        let c0 = linear_chain(3.0);
        let c1 = linear_chain(-4.0);
        let (id0, id1) = (c0.id(), c1.id());
        let mut rig = Rig::with_phase(Some(c0), FilterPhase::Linear);
        assert_eq!(rig.begin(), (Some(id0), None));
        rig.publish(Some(c1));
        // Dispatched in tiles: the fade runs `2 B` after the first one, then `F` samples, then is promoted.
        let tiles = (2 * B as usize + rig.fade as usize).div_ceil(TILE);
        for k in 0..tiles {
            let (cur, fade) = rig.begin();
            assert_eq!(cur, Some(id0));
            assert_eq!(
                fade,
                Some((Some(id1), 2 * B - (k * TILE) as i64)),
                "tile {k}"
            );
            assert!(rig.returned().is_empty());
            rig.advance(TILE);
            // Promoted once the elapsed time from the start reaches F, not before.
            let elapsed = ((k + 1) * TILE) as i64 - 2 * B;
            assert_eq!(
                rig.resolver.is_fading(),
                elapsed < rig.fade as i64,
                "tile {k}"
            );
        }
        assert_eq!(rig.returned(), vec![id0]);
        assert_eq!(rig.begin(), (Some(id1), None));
    }

    #[test]
    fn linear_publish_during_a_scheduled_fade_waits_and_the_newest_wins() {
        let c0 = linear_chain(3.0);
        let (c1, c2, c3) = (linear_chain(1.0), linear_chain(2.0), linear_chain(-5.0));
        let (id1, id2, id3) = (c1.id(), c2.id(), c3.id());
        let mut rig = Rig::with_phase(Some(c0), FilterPhase::Linear);
        rig.publish(Some(c1));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), 2 * B)));
        rig.advance(TILE);
        // Still ahead of its start: the new chain does not displace the scheduled fade.
        rig.publish(Some(c2));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), 2 * B - TILE as i64)));
        rig.advance(TILE);
        rig.publish(Some(c3));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), 2 * B - 2 * TILE as i64)));
        assert_eq!(rig.returned(), vec![id2], "c2 was displaced");
        // Run the scheduled fade to its end: promotion, then the pending chain is scheduled again.
        rig.advance(2 * B as usize - 2 * TILE + rig.fade as usize);
        assert!(!rig.resolver.is_fading());
        let (cur, fade) = rig.begin();
        assert_eq!(cur, Some(id1));
        assert_eq!(fade, Some((Some(id3), 2 * B)));
    }

    #[test]
    fn promotion_is_exact_at_f() {
        let c0 = chain(3.0);
        let mut rig = Rig::new(Some(c0));
        rig.publish(Some(chain(-4.0)));
        rig.begin();
        rig.advance(rig.fade as usize - 1);
        assert!(rig.resolver.is_fading());
        rig.begin();
        rig.advance(1);
        assert!(!rig.resolver.is_fading());
    }

    #[test]
    fn newest_wins_while_fading() {
        let c0 = chain(3.0);
        let (c1, c2, c3) = (chain(1.0), chain(2.0), chain(-5.0));
        let (id1, id2, id3) = (c1.id(), c2.id(), c3.id());
        let mut rig = Rig::new(Some(c0));
        rig.publish(Some(c1));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), 0)));
        rig.advance(10);
        rig.publish(Some(c2));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), -10)));
        rig.advance(10);
        rig.publish(Some(c3));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), -20)));
        // c2 was displaced.
        assert_eq!(rig.returned(), vec![id2]);
        rig.advance(rig.fade as usize);
        let (cur, fade) = rig.begin();
        assert_eq!(cur, Some(id1));
        assert_eq!(fade, Some((Some(id3), 0)));
    }

    #[test]
    fn duplicate_and_double_bypass_do_not_fade() {
        let c0 = chain(3.0);
        let id0 = c0.id();
        let mut rig = Rig::new(Some(c0.clone()));
        rig.publish(Some(c0));
        assert_eq!(rig.begin(), (Some(id0), None));
        assert_eq!(rig.returned(), vec![id0]);

        let mut rig = Rig::new(None);
        rig.publish(None);
        assert_eq!(rig.begin(), (None, None));
        assert!(rig.returned().is_empty());
    }

    #[test]
    fn bypass_round_trip() {
        let c0 = chain(3.0);
        let c0b = chain(3.0);
        let (id0, id0b) = (c0.id(), c0b.id());
        let mut rig = Rig::new(Some(c0));
        rig.publish(None);
        assert_eq!(rig.begin(), (Some(id0), Some((None, 0))));
        rig.advance(rig.fade as usize);
        assert_eq!(rig.returned(), vec![id0]);
        assert_eq!(rig.begin(), (None, None));
        rig.publish(Some(c0b));
        assert_eq!(rig.begin(), (None, Some((Some(id0b), 0))));
        rig.advance(rig.fade as usize);
        assert_eq!(rig.begin(), (Some(id0b), None));
    }

    #[test]
    fn wrong_rate_or_channels_is_ignored_and_retired() {
        let c0 = chain(3.0);
        let id0 = c0.id();
        let mut rig = Rig::new(Some(c0));
        let wrong_rate = chain_at(48_000, 2, 2.0);
        let wrong_channels = chain_at(RATE, 4, 2.0);
        let (a, b) = (wrong_rate.id(), wrong_channels.id());
        rig.publish(Some(wrong_rate));
        assert_eq!(rig.begin(), (Some(id0), None));
        rig.publish(Some(wrong_channels));
        assert_eq!(rig.begin(), (Some(id0), None));
        assert_eq!(rig.returned(), vec![a, b]);
    }

    #[test]
    fn wrong_phase_is_ignored_and_retired() {
        let c0 = chain(3.0);
        let id0 = c0.id();
        let mut rig = Rig::new(Some(c0));
        let mut peak = EqFilter::new(EqFilterType::Peaking, 1000.0);
        peak.gain_db = Some(2.0);
        let linear = Arc::new(
            CompiledEq::compile(
                &[peak],
                None,
                &["FL", "FR"],
                rate(RATE),
                PreampMode::Auto,
                FilterPhase::Linear,
            )
            .unwrap()
            .expect("non-flat"),
        );
        let id = linear.id();
        rig.publish(Some(linear));
        assert_eq!(rig.begin(), (Some(id0), None));
        assert_eq!(rig.returned(), vec![id]);
    }

    #[test]
    fn full_queue_parks_chains_in_backlog() {
        let c0 = chain(3.0);
        let id0 = c0.id();
        let mut rig = Rig::new(Some(c0));
        let fillers: Vec<_> = (0..16).map(|_| chain(1.0)).collect();
        let filler_ids: Vec<u64> = fillers.iter().map(|c| c.id()).collect();
        for f in fillers {
            rig.tx.push(f).unwrap();
        }
        let c1 = chain(-4.0);
        let id1 = c1.id();
        rig.publish(Some(c1));
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id1), 0)));
        rig.advance(rig.fade as usize);
        // Promoted, but c0 could not be returned.
        let c2 = chain(2.0);
        let id2 = c2.id();
        rig.publish(Some(c2));
        assert_eq!(
            rig.begin(),
            (Some(id1), None),
            "nothing taken while the backlog waits"
        );
        assert!(rig.resolver.pending.is_none());
        // Drain; the backlog flushes and the slot is taken on the next begin.
        assert_eq!(rig.returned(), filler_ids);
        let (_, fade) = rig.begin();
        assert_eq!(fade, Some((Some(id2), 0)));
        assert_eq!(rig.returned(), vec![id0]);
    }

    #[test]
    fn contended_slot_is_retried_next_tile() {
        let c0 = chain(3.0);
        let id0 = c0.id();
        let mut rig = Rig::new(Some(c0));
        let c1 = chain(-4.0);
        let id1 = c1.id();
        rig.publish(Some(c1));
        {
            let _held = rig.slot.lock().unwrap();
            let c = rig.resolver.begin(&rig.slot, &rig.generation, &mut rig.tx);
            assert!(c.fade.is_none());
        }
        assert_eq!(rig.begin(), (Some(id0), Some((Some(id1), 0))));
    }
}
