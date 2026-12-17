use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// High bit indicates whether the input gate is open; low 63 bits store the
/// monotonic cancellation epoch. Packing both into one `AtomicU64` makes
/// `open_for_epoch`, `trip`, and `allows` strictly atomic with no TOCTOU race.
const OPEN_BIT: u64 = 1 << 63;
const EPOCH_MASK: u64 = !OPEN_BIT;

/// Lock-free, nonblocking local stop latch shared between the task controller
/// and the OS input driver / global `CGEventTap` thread.
#[derive(Debug, Clone)]
pub struct StopLatch {
    state: Arc<AtomicU64>,
}

impl Default for StopLatch {
    fn default() -> Self {
        Self::new()
    }
}

impl StopLatch {
    pub fn new() -> Self {
        Self {
            state: Arc::new(AtomicU64::new(1)),
        }
    }

    #[inline]
    pub fn is_open(&self) -> bool {
        (self.state.load(Ordering::Acquire) & OPEN_BIT) != 0
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.state.load(Ordering::Acquire) & EPOCH_MASK
    }

    /// Atomically closes the input gate and advances the epoch.
    /// Returns the new epoch.
    #[inline]
    pub fn trip(&self) -> u64 {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let next_epoch = (cur & EPOCH_MASK).wrapping_add(1).max(1) & EPOCH_MASK;
            let next = next_epoch; // OPEN_BIT cleared
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return next_epoch,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically closes the gate and raises the epoch to at least `min_epoch`.
    #[inline]
    pub fn close_at(&self, min_epoch: u64) {
        let target_epoch = min_epoch & EPOCH_MASK;
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let cur_epoch = cur & EPOCH_MASK;
            let next = cur_epoch.max(target_epoch); // OPEN_BIT cleared
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically opens the gate strictly if the current epoch equals `expected_epoch`.
    /// Returns `true` if opened, `false` if a newer interruption already bumped the epoch.
    #[inline]
    pub fn open_for_epoch(&self, expected_epoch: u64) -> bool {
        let expected_epoch = expected_epoch & EPOCH_MASK;
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            if (cur & EPOCH_MASK) != expected_epoch {
                return false;
            }
            if (cur & OPEN_BIT) != 0 {
                return true;
            }
            let next = expected_epoch | OPEN_BIT;
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically checks whether the gate is open at `expected_epoch`.
    #[inline]
    pub fn allows(&self, expected_epoch: u64) -> bool {
        self.state.load(Ordering::Acquire) == ((expected_epoch & EPOCH_MASK) | OPEN_BIT)
    }
}
