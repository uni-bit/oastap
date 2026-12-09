//! Global body-capture memory budget (`--capture-budget`).
//!
//! Backed by a [`Semaphore`] where one permit represents 1 KiB of captured body memory.
//! Acquisition only ever uses `try_acquire_many_owned` (never `.await`), so the response path
//! cannot wait on the budget (P1). When the budget is exhausted, capture of that body stops and
//! the body is recorded as `Truncated { reason: BudgetExhausted }`.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Bytes represented by one semaphore permit.
pub const PERMIT_BYTES: u64 = 1024;

/// Shared capture budget handle (cheap to clone).
#[derive(Debug, Clone)]
pub struct CaptureBudget {
    sem: Arc<Semaphore>,
}

impl CaptureBudget {
    /// Creates a budget of `total_bytes` (rounded up to whole KiB, clamped to the semaphore maximum).
    #[must_use]
    pub fn new(total_bytes: u64) -> Self {
        let permits = total_bytes.div_ceil(PERMIT_BYTES);
        let permits = usize::try_from(permits)
            .unwrap_or(usize::MAX)
            .min(Semaphore::MAX_PERMITS);
        Self {
            sem: Arc::new(Semaphore::new(permits)),
        }
    }

    /// Currently available bytes (permit granularity). Intended for diagnostics and tests.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn available_bytes(&self) -> u64 {
        self.sem.available_permits() as u64 * PERMIT_BYTES
    }

    /// Grows `lease` so that it covers `total_bytes` of captured data.
    ///
    /// Returns `false` without waiting when the budget cannot cover the growth; the lease keeps
    /// whatever it already held.
    pub fn try_grow(&self, lease: &mut BudgetLease, total_bytes: u64) -> bool {
        let needed = total_bytes.div_ceil(PERMIT_BYTES);
        if needed <= lease.permits {
            return true;
        }
        let Ok(extra) = u32::try_from(needed - lease.permits) else {
            return false;
        };
        match Arc::clone(&self.sem).try_acquire_many_owned(extra) {
            Ok(permit) => {
                match &mut lease.permit {
                    Some(held) => held.merge(permit),
                    slot @ None => *slot = Some(permit),
                }
                lease.permits = needed;
                true
            }
            Err(_) => false,
        }
    }
}

/// Permits held for one captured body. Dropping the lease returns the memory to the budget.
#[derive(Debug, Default)]
pub struct BudgetLease {
    permit: Option<OwnedSemaphorePermit>,
    permits: u64,
}

impl BudgetLease {
    /// Releases all held permits immediately.
    pub fn release(&mut self) {
        self.permit = None;
        self.permits = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_incrementally_and_releases_on_drop() {
        let budget = CaptureBudget::new(4 * 1024);
        let mut lease = BudgetLease::default();
        assert!(budget.try_grow(&mut lease, 1));
        assert_eq!(budget.available_bytes(), 3 * 1024);
        // Growth within the same KiB does not take more permits.
        assert!(budget.try_grow(&mut lease, 1024));
        assert_eq!(budget.available_bytes(), 3 * 1024);
        assert!(budget.try_grow(&mut lease, 4 * 1024));
        assert_eq!(budget.available_bytes(), 0);
        let mut other = BudgetLease::default();
        assert!(!budget.try_grow(&mut other, 1));
        drop(lease);
        assert_eq!(budget.available_bytes(), 4 * 1024);
        assert!(budget.try_grow(&mut other, 10));
        other.release();
        assert_eq!(budget.available_bytes(), 4 * 1024);
    }
}
