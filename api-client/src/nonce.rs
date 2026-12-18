//! Local nonce allocation for signed L2 transactions.
//!
//! # The problem this solves
//!
//! Lighter requires a monotonically increasing nonce per `(account, api_key)`.
//! The reference SDKs obtain one by calling `GET /api/v1/nextNonce` immediately
//! before each send, which is correct only if sends are serialized. Two
//! concurrent sends both read the same "next" value and both sign with it, so one
//! of them is rejected — the failure is intermittent, load-dependent, and easy to
//! mistake for a signing bug.
//!
//! [`NonceAllocator`] fetches the nonce **once**, then hands out consecutive
//! values from memory. Concurrent callers each get a distinct nonce with no extra
//! round trip, which is both correct and faster: it removes one RTT from every
//! order after the first.
//!
//! # Single-flight seeding
//!
//! The first caller to arrive seeds from the server; concurrent callers wait on
//! the same future rather than each issuing their own fetch (a "thundering herd"
//! that would waste N-1 round trips and could strand callers with stale values).
//!
//! # Resynchronisation
//!
//! Local allocation drifts from the server if a send fails after allocating, or if
//! another process signs with the same key. [`NonceAllocator::invalidate`] drops
//! the cached value so the next reservation re-seeds; [`LighterClient::send_tx`](crate::LighterClient::send_tx)
//! calls it automatically when the server rejects a nonce.
//!
//! # What a failed send does to the stream
//!
//! Measured live: Lighter accepts a strictly increasing nonce sequence and rejects a
//! **gap** with `21104 invalid nonce`, so a skipped nonce is fatal for the stream, not
//! merely untidy.
//!
//! The allocator therefore refuses to hand out a nonce it cannot prove was unused.
//! [`NonceAllocator::release_if_last`] rewinds only when the failed reservation is the
//! last one issued — the only case where no intermediate nonce was consumed. Everything
//! else is handled one level up by [`Session`](crate::Session), which stops at the first
//! failed frame, reports the unwritten tail as `SubmitError::NotSent`, and re-reads
//! `/nextNonce` before the next allocation. Using [`LighterClient::send_tx`](crate::LighterClient::send_tx)
//! directly is still supported, but it gives you the allocator alone: after a failure,
//! call [`LighterClient::prime_nonce`](crate::LighterClient::prime_nonce) or
//! [`LighterClient::next_nonce`](crate::LighterClient::next_nonce) before submitting again.

use std::sync::atomic::{AtomicI64, Ordering};

use tokio::sync::Mutex;

use crate::Result;

/// Sentinel meaning "no cached value; the next reservation must seed".
const UNSEEDED: i64 = -1;

/// Allocates unique, increasing nonces for one `(account, api_key)` pair.
///
/// Cheap to share by reference and safe to use from many tasks at once. One
/// instance belongs to exactly one key pair — sharing between keys would hand out
/// nonces that are wrong for both.
#[derive(Debug, Default)]
pub struct NonceAllocator {
    /// Next nonce to hand out, or [`UNSEEDED`].
    next: AtomicI64,
    /// Held only while seeding, so concurrent first-callers collapse into one
    /// fetch instead of racing.
    seed_lock: Mutex<()>,
    /// Number of times the allocator has seeded from the server. Diagnostic: a
    /// count that keeps climbing at steady state means the server is rejecting
    /// nonces and the local view is repeatedly being thrown away.
    seeds: AtomicI64,
}

impl NonceAllocator {
    /// A fresh allocator with no cached value. The first
    /// [`reserve`](Self::reserve) seeds from the server.
    pub fn new() -> Self {
        Self {
            next: AtomicI64::new(UNSEEDED),
            seed_lock: Mutex::new(()),
            seeds: AtomicI64::new(0),
        }
    }

    /// An allocator that starts from a known-good value, skipping the first fetch.
    ///
    /// Useful when the caller already has a nonce (e.g. read it from
    /// `/apiKey`), or in tests.
    pub fn seeded(next: i64) -> Self {
        Self {
            next: AtomicI64::new(next.max(0)),
            seed_lock: Mutex::new(()),
            seeds: AtomicI64::new(0),
        }
    }

    /// The value that will be handed out next, or `None` if unseeded.
    pub fn peek(&self) -> Option<i64> {
        match self.next.load(Ordering::Acquire) {
            UNSEEDED => None,
            v => Some(v),
        }
    }

    /// How many times this allocator has seeded from the server.
    pub fn seed_count(&self) -> i64 {
        self.seeds.load(Ordering::Relaxed)
    }

    /// Discard the cached value so the next reservation re-seeds from the server.
    ///
    /// Call this after any failure that could have consumed a nonce without
    /// landing it, or whenever the server reports a nonce it did not expect.
    pub fn invalidate(&self) {
        self.next.store(UNSEEDED, Ordering::Release);
    }

    /// Raise the high-water mark to at least `nonce`.
    ///
    /// Used when a caller supplies an explicit nonce, so later automatic
    /// allocations do not collide with it. Never moves the mark backwards — a
    /// stale observation must not cause nonce reuse, which is the exact bug this
    /// type exists to prevent.
    pub fn observe(&self, nonce: i64) {
        let candidate = nonce.max(0);
        let mut current = self.next.load(Ordering::Acquire);
        while candidate > current && current != UNSEEDED {
            match self.next.compare_exchange_weak(
                current,
                candidate,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
        // Seeding from an observation is only meaningful if we know it is the
        // *next* nonce; an arbitrary observed value is not, so an unseeded
        // allocator stays unseeded here and seeds from the server instead.
    }

    /// Give back the nonce reserved most recently, after a submission that provably never left
    /// the process.
    ///
    /// Only correct when the caller knows **both** facts: the nonce was never transmitted, and no
    /// other reservation has happened since (a later allocation makes this a no-op). Reclaiming a
    /// nonce that was actually sent would reuse it, and reclaiming one that has been superseded
    /// would move the sequence backwards — the exact failures this type exists to prevent — so the
    /// compare-exchange is the guard, not the caller's promise alone.
    ///
    /// Returns `true` when the value was reclaimed.
    pub fn release_if_last(&self, nonce: i64) -> bool {
        if nonce < 0 {
            return false;
        }
        self.next
            .compare_exchange(nonce + 1, nonce, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Seed the allocator **without consuming a value**, and return the value the next reservation
    /// will hand out.
    ///
    /// This is what a session uses at startup. Reserving a nonce to prove readiness would burn it:
    /// the first order would then submit `seeded + 1`, which is a gap, and a gap is exactly what
    /// venues reject. Priming makes the first real submission start at the server's value.
    pub async fn prime<F>(&self, seed: F) -> Result<i64>
    where
        F: std::future::Future<Output = Result<i64>>,
    {
        let fast = self.next.load(Ordering::Acquire);
        if fast != UNSEEDED {
            return Ok(fast);
        }

        let _guard = self.seed_lock.lock().await;
        if self.next.load(Ordering::Acquire) == UNSEEDED {
            let server_next = seed.await?;
            if server_next < 0 {
                return Err(crate::ApiError::Api(format!(
                    "server returned a negative next nonce ({server_next})"
                )));
            }
            self.next.store(server_next, Ordering::Release);
            self.seeds.fetch_add(1, Ordering::Relaxed);
        }
        Ok(self.next.load(Ordering::Acquire))
    }

    /// Reserve the next nonce, seeding from `seed` if necessary.
    ///
    /// `seed` is only awaited when there is no cached value, so the common path is
    /// a single atomic increment. Concurrent callers that do need to seed collapse
    /// into one fetch.
    pub async fn reserve<F>(&self, seed: F) -> Result<i64>
    where
        F: std::future::Future<Output = Result<i64>>,
    {
        let fast = self.next.load(Ordering::Acquire);
        if fast != UNSEEDED {
            return Ok(self.next.fetch_add(1, Ordering::AcqRel));
        }

        let _guard = self.seed_lock.lock().await;
        // Re-check under the lock: the task that held it may have seeded already,
        // in which case this caller must NOT fetch again.
        if self.next.load(Ordering::Acquire) == UNSEEDED {
            let server_next = seed.await?;
            if server_next < 0 {
                return Err(crate::ApiError::Api(format!(
                    "server returned a negative next nonce ({server_next})"
                )));
            }
            self.next.store(server_next, Ordering::Release);
            self.seeds.fetch_add(1, Ordering::Relaxed);
        }
        Ok(self.next.fetch_add(1, Ordering::AcqRel))
    }

    /// Reserve `count` **contiguous** nonces, low to high.
    ///
    /// A batch submission needs its nonces to be consecutive *and* in the same order as the
    /// transactions in the batch, so they cannot be obtained by calling [`reserve`](Self::reserve)
    /// `count` times: another task could interleave and take the values between them. One atomic
    /// add over the whole range makes the block indivisible.
    ///
    /// Returns an empty vector for `count == 0`. Seeds from `seed` exactly like `reserve`.
    pub async fn reserve_batch<F>(&self, count: usize, seed: F) -> Result<Vec<i64>>
    where
        F: std::future::Future<Output = Result<i64>>,
    {
        if count == 0 {
            return Ok(Vec::new());
        }
        let width = i64::try_from(count).map_err(|_| {
            crate::ApiError::Validation("nonce batch larger than i64::MAX".to_string())
        })?;

        let start = {
            let fast = self.next.load(Ordering::Acquire);
            if fast != UNSEEDED {
                self.next.fetch_add(width, Ordering::AcqRel)
            } else {
                let _guard = self.seed_lock.lock().await;
                if self.next.load(Ordering::Acquire) == UNSEEDED {
                    let server_next = seed.await?;
                    if server_next < 0 {
                        return Err(crate::ApiError::Api(format!(
                            "server returned a negative next nonce ({server_next})"
                        )));
                    }
                    self.next.store(server_next, Ordering::Release);
                    self.seeds.fetch_add(1, Ordering::Relaxed);
                }
                self.next.fetch_add(width, Ordering::AcqRel)
            }
        };

        Ok((start..start + width).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::sync::Arc;

    /// A seed function that returns 100 on the first call and panics on any
    /// further call, so a second fetch fails the test loudly.
    async fn seed_once(calls: Arc<AtomicU32>) -> Result<i64> {
        let n = calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(n, 0, "allocator must seed exactly once");
        Ok(100)
    }

    #[tokio::test]
    async fn reserve_batch_hands_out_a_contiguous_indivisible_block() {
        let alloc = NonceAllocator::seeded(500);

        assert!(alloc
            .reserve_batch(0, async { Ok(0) })
            .await
            .unwrap()
            .is_empty());

        assert_eq!(
            alloc.reserve_batch(3, async { Ok(0) }).await.unwrap(),
            vec![500, 501, 502]
        );
        // A single reservation after the block must continue from the block's end.
        assert_eq!(alloc.reserve(async { Ok(0) }).await.unwrap(), 503);
        assert_eq!(
            alloc.reserve_batch(2, async { Ok(0) }).await.unwrap(),
            vec![504, 505]
        );
    }

    #[tokio::test]
    async fn concurrent_batches_never_interleave() {
        // The whole point of `reserve_batch` over N x `reserve`: two tasks taking blocks
        // concurrently must not produce overlapping or interleaved nonce ranges.
        let alloc = Arc::new(NonceAllocator::seeded(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let alloc = alloc.clone();
            handles.push(tokio::spawn(async move {
                alloc.reserve_batch(5, async { Ok(0) }).await.unwrap()
            }));
        }
        let mut all = Vec::new();
        for h in handles {
            let block = h.await.unwrap();
            assert_eq!(block.len(), 5);
            for pair in block.windows(2) {
                assert_eq!(pair[1], pair[0] + 1, "block must be contiguous");
            }
            all.extend(block);
        }
        all.sort_unstable();
        assert_eq!(
            all,
            (0..40).collect::<Vec<_>>(),
            "batches must partition the range exactly"
        );
    }

    #[tokio::test]
    async fn seeds_once_then_increments_locally() {
        let alloc = NonceAllocator::new();
        let calls = Arc::new(AtomicU32::new(0));

        assert_eq!(alloc.reserve(seed_once(calls.clone())).await.unwrap(), 100);
        assert_eq!(alloc.reserve(seed_once(calls.clone())).await.unwrap(), 101);
        assert_eq!(alloc.reserve(seed_once(calls.clone())).await.unwrap(), 102);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "only the first call may fetch"
        );
        assert_eq!(alloc.peek(), Some(103));
    }

    #[tokio::test]
    async fn concurrent_reservations_are_unique_and_ordered() {
        // The defect this type exists to prevent: N concurrent sends all reading
        // the same "next nonce" from the server.
        let alloc = Arc::new(NonceAllocator::new());
        let calls = Arc::new(AtomicU32::new(0));

        let mut handles = Vec::new();
        for _ in 0..64 {
            let alloc = alloc.clone();
            let calls = calls.clone();
            handles.push(tokio::spawn(async move {
                alloc.reserve(seed_once(calls)).await.unwrap()
            }));
        }

        let mut nonces = Vec::new();
        for h in handles {
            nonces.push(h.await.unwrap());
        }
        nonces.sort_unstable();
        let expected: Vec<i64> = (100..164).collect();
        assert_eq!(
            nonces, expected,
            "every concurrent caller needs a distinct nonce"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "concurrent seeding must be single-flight"
        );
    }

    #[tokio::test]
    async fn seeded_skips_the_fetch() {
        let alloc = NonceAllocator::seeded(7);
        assert_eq!(alloc.peek(), Some(7));
        let calls = Arc::new(AtomicU32::new(0));
        // If this awaited the seed it would panic with n != 0... except it never
        // runs, which is exactly the assertion.
        assert_eq!(alloc.reserve(seed_once(calls.clone())).await.unwrap(), 7);
        assert_eq!(alloc.seed_count(), 0);
    }

    #[tokio::test]
    async fn invalidate_forces_a_reseed() {
        let alloc = NonceAllocator::new();
        let calls = Arc::new(AtomicU32::new(0));
        assert_eq!(alloc.reserve(seed_once(calls.clone())).await.unwrap(), 100);

        alloc.invalidate();
        assert_eq!(alloc.peek(), None, "invalidate must clear the cached value");

        // Second fetch returns 500 rather than panicking.
        let fetched = async { Ok(500) };
        assert_eq!(alloc.reserve(fetched).await.unwrap(), 500);
        assert_eq!(alloc.seed_count(), 2);
    }

    #[tokio::test]
    async fn observe_only_moves_forward() {
        let alloc = NonceAllocator::seeded(10);
        alloc.observe(5);
        assert_eq!(
            alloc.peek(),
            Some(10),
            "a stale observation must not rewind"
        );
        alloc.observe(12);
        assert_eq!(alloc.peek(), Some(12));
    }

    #[tokio::test]
    async fn negative_server_nonce_is_rejected() {
        let alloc = NonceAllocator::new();
        let err = alloc.reserve(async { Ok(-5) }).await.unwrap_err();
        assert!(err.to_string().contains("negative"), "got: {err}");
        assert_eq!(
            alloc.peek(),
            None,
            "a rejected seed must not cache anything"
        );
    }
}
