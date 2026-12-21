use std::future::Future;
use std::sync::Arc;

use qioqio_core::{CoreError, CoreResult};
use qioqio_llm::{RateLimitTracker, is_rate_limit_error};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};

use super::super::types::PLUGIN_ID;

#[derive(Clone)]
pub(crate) struct ConcurrencyGate {
    tracker: Arc<RateLimitTracker>,
    threshold: u32,
    parallel_sem: Arc<Semaphore>,
    frontier_sem: Arc<Semaphore>,
    serial_mutex: Arc<AsyncMutex<()>>,
}

impl ConcurrencyGate {
    pub(crate) fn new(
        tracker: Arc<RateLimitTracker>,
        threshold: u32,
        max_concurrent: usize,
    ) -> Self {
        Self {
            tracker,
            threshold,
            parallel_sem: Arc::new(Semaphore::new(max_concurrent.max(1))),
            frontier_sem: Arc::new(Semaphore::new(2)),
            serial_mutex: Arc::new(AsyncMutex::new(())),
        }
    }

    pub(crate) fn with_frontier_slots(mut self, max_frontier_slots: usize) -> Self {
        self.frontier_sem = Arc::new(Semaphore::new(max_frontier_slots.max(1)));
        self
    }

    pub(crate) fn try_acquire_frontier_slot(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.frontier_sem).try_acquire_owned().ok()
    }

    pub(crate) fn tracker(&self) -> &Arc<RateLimitTracker> {
        &self.tracker
    }

    pub(crate) async fn run_gated<F, Fut, T>(&self, fut_fn: F) -> CoreResult<(T, bool)>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = CoreResult<T>>,
    {
        let mut serialized = false;
        // One lock order for every caller (permit, then serial mutex): the previous branches
        // acquired them in opposite orders and deadlocked the whole swarm once a 429 flipped the
        // shared tracker while workers were queued on the semaphore.
        let _sem_permit: OwnedSemaphorePermit = Arc::clone(&self.parallel_sem)
            .acquire_owned()
            .await
            .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?;
        let _serial_guard: Option<tokio::sync::MutexGuard<'_, ()>> =
            if self.tracker.is_rate_limited(self.threshold) {
                serialized = true;
                Some(self.serial_mutex.lock().await)
            } else {
                None
            };

        let res = fut_fn().await;
        if let Err(ref err) = res
            && is_rate_limit_error(err)
        {
            self.tracker.observe_429();
        }
        res.map(|v| (v, serialized))
    }
}
