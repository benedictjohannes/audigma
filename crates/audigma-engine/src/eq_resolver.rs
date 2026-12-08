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

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use audigma_dsp::{CompiledEq, PcmRateHz};
use rtrb::Producer;

use crate::worker::EqControls;

/// The apply thread's mailbox: the outer `Some` is a newly published change, the inner `None` is
/// "no EQ" (bypass).
pub type EqSlot = Mutex<Option<Option<Arc<CompiledEq>>>>;

/// Chain-change policy of the live loop, see the module documentation.
#[derive(Debug)]
pub struct EqResolver {
    current: Option<Arc<CompiledEq>>,
    /// The fade target (`None` fades to no EQ) and the EQ-site samples elapsed since it began.
    fade: Option<(Option<Arc<CompiledEq>>, u64)>,
    /// A change taken while a fade ran; the newest wins and intermediate ones are skipped.
    pending: Option<Option<Arc<CompiledEq>>>,
    last_generation: u64,
    /// Chains that could not enter a full return queue yet.
    backlog: [Option<Arc<CompiledEq>>; 4],
    fade_samples: u64,
    rate: PcmRateHz,
    channels: usize,
}

impl EqResolver {
    /// `current` is the pipeline's prepared chain, `rate` and `channels` the running pool's, and
    /// `fade_samples` its `eq_fade_samples()`. Whatever the slot holds at start is taken on the first
    /// `begin` (a duplicate of `current` is skipped there, anything else fades in).
    pub fn new(
        current: Option<Arc<CompiledEq>>,
        rate: PcmRateHz,
        channels: usize,
        fade_samples: usize,
    ) -> Self {
        Self {
            current,
            fade: None,
            pending: None,
            last_generation: 0,
            backlog: [None, None, None, None],
            fade_samples: fade_samples as u64,
            rate,
            channels,
        }
    }

    /// The chain running now (the fade's source while one is running).
    pub fn current(&self) -> Option<&CompiledEq> {
        self.current.as_deref()
    }

    /// Whether a fade is running.
    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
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
                self.fade = Some((next, 0));
            }
        }
        match &self.fade {
            None => EqControls::current(self.current.as_deref()),
            Some((incoming, elapsed)) => EqControls::fading(
                self.current.as_deref(),
                incoming.as_deref(),
                -(*elapsed as i64),
            ),
        }
    }

    /// Accounts for a finished dispatch: `eq_samples` is what `process_input_*` returned. Promotes
    /// the incoming chain once the fade has run its `F` samples.
    pub fn advance(&mut self, eq_samples: usize, returns: &mut Producer<Arc<CompiledEq>>) {
        let Some((_, elapsed)) = &mut self.fade else {
            return;
        };
        *elapsed += eq_samples as u64;
        if *elapsed >= self.fade_samples {
            let (incoming, _) = self.fade.take().expect("fade checked above");
            let old = std::mem::replace(&mut self.current, incoming);
            self.retire(old, returns);
        }
    }

    fn accept(&mut self, new: Option<Arc<CompiledEq>>, returns: &mut Producer<Arc<CompiledEq>>) {
        if let Some(chain) = &new
            && (chain.rate() != self.rate || chain.channel_count() != self.channels)
        {
            // Compiled before a rate switch or for another layout: never runs.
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
            let (tx, rx) = RingBuffer::new(16);
            let fade = eq_fade_samples(rate(RATE));
            Self {
                resolver: EqResolver::new(current, rate(RATE), 2, fade),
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
