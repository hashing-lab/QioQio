use std::future::Future;
use std::sync::Arc;

use qioqio_core::{CoreError, CoreResult};
use qioqio_llm::{RateLimitTracker, is_rate_limit_error};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, watch};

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

    /// Creates a child concurrency gate with its own per-parent `parallel_sem` and `serial_mutex`
    /// (preventing parent-waits-on-child deadlocks) while sharing the process-wide
    /// `RateLimitTracker` and non-blocking `frontier_sem` slot pool.
    pub(crate) fn child_gate(&self, max_concurrent: usize) -> Self {
        Self {
            tracker: Arc::clone(&self.tracker),
            threshold: self.threshold,
            parallel_sem: Arc::new(Semaphore::new(max_concurrent.max(1))),
            frontier_sem: Arc::clone(&self.frontier_sem),
            serial_mutex: Arc::new(AsyncMutex::new(())),
        }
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
        self.run_gated_with_cancel(None, fut_fn).await
    }

    pub(crate) async fn run_gated_with_cancel<F, Fut, T>(
        &self,
        mut cancel_rx: Option<watch::Receiver<bool>>,
        fut_fn: F,
    ) -> CoreResult<(T, bool)>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = CoreResult<T>>,
    {
        if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Err(CoreError::Cancelled);
        }
        let mut serialized = false;
        // One lock order for every caller (permit, then serial mutex): the previous branches
        // acquired them in opposite orders and deadlocked the whole swarm once a 429 flipped the
        // shared tracker while workers were queued on the semaphore.
        let _sem_permit: OwnedSemaphorePermit = if let Some(ref mut rx) = cancel_rx {
            tokio::select! {
                biased;
                _ = async {
                    if *rx.borrow() {
                        return;
                    }
                    let _ = rx.changed().await;
                } => return Err(CoreError::Cancelled),
                res = Arc::clone(&self.parallel_sem).acquire_owned() => {
                    res.map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?
                }
            }
        } else {
            Arc::clone(&self.parallel_sem)
                .acquire_owned()
                .await
                .map_err(|_| CoreError::plugin(PLUGIN_ID, "concurrency semaphore closed"))?
        };
        let _serial_guard: Option<tokio::sync::MutexGuard<'_, ()>> =
            if self.tracker.is_rate_limited(self.threshold) {
                serialized = true;
                if let Some(ref mut rx) = cancel_rx {
                    tokio::select! {
                        biased;
                        _ = async {
                            if *rx.borrow() {
                                return;
                            }
                            let _ = rx.changed().await;
                        } => return Err(CoreError::Cancelled),
                        guard = self.serial_mutex.lock() => Some(guard),
                    }
                } else {
                    Some(self.serial_mutex.lock().await)
                }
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
