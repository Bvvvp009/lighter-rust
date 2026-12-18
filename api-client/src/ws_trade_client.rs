//! Trading client: nonce allocation, signing, and WebSocket submission in one call.
//!
//! [`WsTradeClient`] composes the three pieces that a latency-sensitive order path needs and that
//! are easy to wire up wrongly on your own:
//!
//! | piece | type | responsibility |
//! |---|---|---|
//! | identity | [`SignerClient`] | validation, `prepare_tx` (hash), signing, `finalize_tx` (JSON) |
//! | transport | [`WsOrderClient`] | one long-lived socket, `jsonapi/sendtx(batch)` frames, reply correlation |
//! | nonces | [`NonceAllocator`] | contiguous blocks without an extra `/nextNonce` round trip |
//!
//! # One transaction signs inline; N transactions sign in one pooled pass
//!
//! The single-transaction path is the latency-critical one (~55 µs end to end), so it runs
//! `prepare_tx` → sign → `finalize_tx` **on the calling thread** via [`SignerClient::sign_tx`] —
//! literally the same three steps, so the bytes cannot drift — and never touches the signing pool.
//! A single hash through [`SigningPool`] would only add a channel hop and a thread wake-up: the
//! pool signs a batch of one on the caller's thread anyway ([`SigningPool::sign_batch`] short
//! circuits `len == 1`), so routing one hash through it is pure overhead.
//!
//! [`WsTradeClient::send_batch`] is the opposite case. With a pool attached it prepares every hash
//! in input order, makes **one** [`SigningPool::sign_batch`] call, and then finalises each
//! transaction, so a batch of `lanes` transactions costs roughly one signature of latency instead
//! of `lanes`. Without a pool it signs sequentially, in input order, with the same primitives.
//! Both paths produce byte-identical JSON for the same input and nonce — for ECDSA keys the
//! signature is deterministic by construction, and both paths resolve `ExpiredAt` the same way
//! (`expired_at == 0` means "now + the default expiry", exactly as [`SignerClient::sign_tx`]
//! does, so a tx that leaves it at `0` can differ only by the wall clock, never by the path).
//!
//! # Nones are reserved as one indivisible block
//!
//! [`NonceAllocator::reserve_batch`] hands out `count` **contiguous** nonces low-to-high in one
//! atomic add. Transaction `i` of the slice therefore gets nonce `i` of the block even if other
//! tasks are allocating from the same allocator concurrently, and the pairing survives signing
//! because all hashes are prepared in input order and [`SigningPool::sign_batch`] returns
//! signatures in input order. The transport submits them in that order and the exchange answers a
//! batch with **one** reply whose `tx_hash` array is in input order, so `ack.tx_hash[i]` is the hash
//! that belongs to `txs[i]` — no nonce matching, no re-sorting.
//!
//! # Never resubmit a submission that may have executed
//!
//! The same rule as [`crate::ws_order_client`], one level up, and it is the most important
//! property here:
//!
//! * [`WsTradeError::may_have_executed`] — a `Timeout`, a `Disconnected`, or an undecodable reply.
//!   The exchange may hold the order. **Nothing is resent.** Retrying — or "falling back to REST
//!   with a fresh nonce", which is the tempting and wrong fix — can double-fill, because a fresh
//!   nonce does not cancel the original. Reconcile instead: look the transaction up by hash, or
//!   compare open orders and nonces, and resubmit only once the original is known not to exist.
//! * [`WsTradeError::is_retryable`] — the frame was **provably never transmitted**, so resubmitting
//!   cannot duplicate anything. Only these may be resent (and resending is the caller's decision,
//!   because it is the caller who knows whether the trade is still wanted).
//!
//! This module deliberately has **no HTTP fallback**. A fallback would have to sign again, and a
//! re-signed transaction carries a *new* nonce, which the exchange treats as a *new* order — so a
//! fallback that fires after a timeout is a copy of the retry bug with an extra hop.
//!
//! # What failure costs in nonces, and why a gap can be left behind
//!
//! The allocator is the only local record of "what the exchange will accept next", and it can only
//! move forward ([`NonceAllocator::observe`] never rewinds; the only way back is
//! [`release_if_last`](NonceAllocator::release_if_last), which is limited to the tail). Each failure
//! class therefore gets an explicit, documented treatment:
//!
//! | failure | resubmit? | allocator |
//! |---|---|---|
//! | `Timeout` / `Disconnected` / `UnexpectedReply` | never | [`invalidate`](NonceAllocator::invalidate) — the outcome is unknown, so the cached value is untrustworthy |
//! | `Server` rejection | not automatically | [`invalidate`](NonceAllocator::invalidate) — nothing was consumed, and a rejection usually means the exchange did not expect this nonce |
//! | provably pre-send (`NotConnected`, `SendFailed`, `Shutdown`, `TooManyInFlight`, …) | safe to resend | **left alone** — see below |
//!
//! The last row is the honest trade-off. When the frame never left, the exchange never saw those
//! nonces, so there is nothing to resynchronise *to*; but the block has already been handed out and
//! the transport has been called, so those nonces are **burned**. The consequence, stated
//! plainly: after such a failure the allocator's cached "next" is *ahead* of the exchange's by the
//! size of the reserved block (1 for [`send`](WsTradeClient::send), `N` for
//! [`send_batch`](WsTradeClient::send_batch)), and whether Lighter accepts a nonce gap is not
//! something this SDK assumes. In practice the gap is self-healing: the next submission is refused
//! by the exchange (`WsTradeError::Transport(WsOrderError::Server { .. })`), which invalidates the
//! cached value, so the submission after that re-seeds and is contiguous again — at the cost of one
//! rejected order. If that is not acceptable, call [`NonceAllocator::invalidate`] yourself (or
//! re-seed from `/nextNonce`) after such a failure, or use
//! [`send_with_nonce`](WsTradeClient::send_with_nonce) with your own nonces.
//!
//! # A nonce is never reserved for a transaction that will not be sent
//!
//! Signing failures (validation, hashing, pool) are **not** in that table, because they cost nothing:
//!
//! * **Validation runs before the reservation.** Every element of a batch — and the single
//!   transaction of [`send`](WsTradeClient::send) — is validated first, so an element that can never
//!   be signed consumes no nonce at all. The local typo that used to advance the stream by the whole
//!   block (`peek()` 1000 → 1050 for a 50-element batch, and then `21104 invalid nonce` on the next
//!   order) now leaves `peek()` exactly where it was and the next send hits the exchange's expected
//!   nonce.
//! * **A failure after the reservation hands the block back.** Signing needs a nonce, so hashing,
//!   key-manager and pool failures can only be detected once the block exists. Those bytes provably
//!   never left the process, so the block is returned with [`NonceAllocator::release_if_last`] — baked
//!   in the allocator as "reclaim only while this is still the tail of the stream". A concurrent
//!   sender that allocated after the block makes the compare-exchange fail, and the block is then
//!   genuinely burned. The error says which happened: [`WsTradeError::SignAfterReserve`] carries
//!   `returned` and `burned`.
//!
//! The reclaim window is deliberately limited to the phase where this client alone decides what
//! happens next. Once the transport has been called, "provably never written" is the transport's
//! verdict about one attempt, and the pre-existing rule above (burn, then re-seed on the next venue
//! refusal) is kept unchanged rather than adding a second repair mechanism for the same failure.
//!
//! ## Resynchronising needs a seed source
//!
//! [`invalidate`](NonceAllocator::invalidate) only clears the cache: the *next* reservation asks
//! for a fresh value, and [`WsTradeClient`] has no HTTP transport with which to fetch one. Supply
//! one with [`WsTradeClient::with_seed_source`] (typically
//! [`LighterClient::get_nonce`](crate::LighterClient::get_nonce)). Without a seed source an
//! unseeded allocator fails loudly with [`WsTradeError::Nonce`] instead of silently reusing a
//! nonce — a loud failure, never a duplicate fill.
//!
//! # Usage
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use api_client::nonce::NonceAllocator;
//! # use api_client::signer_client::SignerClient;
//! # use api_client::tx::{constants::CHAIN_ID_MAINNET, CreateOrderTx};
//! # use api_client::ws_order_client::WsOrderClient;
//! # use api_client::ws_trade_client::WsTradeClient;
//! # async fn run(mut order: CreateOrderTx) -> Result<(), Box<dyn std::error::Error>> {
//! let signer = SignerClient::new("0x…", 361_816, 0, CHAIN_ID_MAINNET)?;
//! let ws = WsOrderClient::connect_resilient("wss://mainnet.zklighter.elliot.ai/stream").await?;
//! let trade = WsTradeClient::new(signer, ws, Arc::new(NonceAllocator::new()));
//!
//! let accepted = trade.send(&mut order).await?;
//! println!("accepted: {:?}", accepted.tx_hash);
//! # Ok(())
//! # }
//! ```

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use signer::SigningPool;

use crate::nonce::NonceAllocator;
use crate::signer_client::SignerClient;
use crate::tx::TxInfo;
use crate::ws_order_client::{WsOrderClient, WsOrderError, WsTxAck, MAX_BATCH_TXS};
use crate::ApiError;

/// A future that resolves to the exchange's next nonce for this key pair.
///
/// Boxed rather than generic because the allocator needs one per reservation and the source
/// outlives any single call.
type NonceSeed = Pin<Box<dyn Future<Output = std::result::Result<i64, ApiError>> + Send + 'static>>;

/// Supplies a fresh [`NonceSeed`] on demand (one per re-seed, never shared).
type SeedSource = Arc<dyn Fn() -> NonceSeed + Send + Sync + 'static>;

// ─────────────────────────────────────────────────────────────────────────
// Errors
// ─────────────────────────────────────────────────────────────────────────

/// Failure modes of a signed WebSocket submission.
///
/// Every variant answers the two questions that decide whether a resend is safe:
/// [`WsTradeError::may_have_executed`] (is the exchange maybe holding this order?) and
/// [`WsTradeError::is_retryable`] (is it *provable* that nothing was transmitted?).
// Not `Clone`: the wrapped [`ApiError`] is not (`reqwest::Error` cannot be duplicated), and nothing
// here needs to hand the same error to two callers.
#[derive(Debug, thiserror::Error)]
pub enum WsTradeError {
    /// Validation, hashing, or signing failed **before** any nonce was reserved, so nothing was
    /// transmitted and nothing was consumed: validation is the pre-flight step of both submission
    /// paths, and the stream is exactly where it was. Safe to retry as it stands.
    ///
    /// [`send_with_nonce`](WsTradeClient::send_with_nonce) also reports this variant and does not
    /// hand anything back, because the nonce is the caller's own and the mark was raised past it
    /// deliberately.
    #[error(transparent)]
    Sign(#[from] ApiError),

    /// Hashing or signing failed **after** the nonce block had been reserved — the one failure that
    /// can only be found once the nonce exists (a key-manager or [`SigningPool`] failure, or a hash
    /// that cannot be computed). Nothing was transmitted.
    ///
    /// The block is handed back with [`NonceAllocator::release_if_last`], which only succeeds while
    /// the value is still the tail of the stream, so the two counts say what the failure cost. Read
    /// `burned == 0` as "nothing was consumed, the stream did not move"; `burned > 0` means a
    /// concurrent sender allocated past the block, so those nonces can no longer be reclaimed and
    /// the caller re-seeds (or collects on the next venue refusal) exactly as for a pre-send
    /// transport failure.
    #[error(
        "signing failed after the nonce block was reserved: {returned} nonce(s) went back to the \
         allocator and {burned} stayed burned; nothing was transmitted: {source}"
    )]
    SignAfterReserve {
        /// The underlying signing failure.
        source: ApiError,
        /// Nonces returned to the allocator (still the tail when the failure was seen).
        returned: usize,
        /// Nonces that could not be reclaimed, because a later allocation superseded them.
        burned: usize,
    },

    /// A nonce could not be reserved, e.g. the allocator is unseeded and no
    /// [`seed source`](WsTradeClient::with_seed_source) is configured. Nothing was signed or
    /// transmitted.
    #[error("could not reserve a nonce: {0}")]
    Nonce(ApiError),

    /// The WebSocket submission failed. [`WsOrderError`] carries the retry class; it is wrapped
    /// rather than flattened so the transport's exact error (and its documented meaning) survives.
    #[error(transparent)]
    Transport(#[from] WsOrderError),

    /// A batch must contain `1..=50` transactions. Nothing was signed, no nonce was reserved, and
    /// nothing was transmitted.
    #[error(
        "a batch must contain 1..={max} transactions, got {got}; nothing was signed, no nonce was \
         reserved and nothing was transmitted"
    )]
    BatchSize {
        /// The number of transactions that were supplied.
        got: usize,
        /// The maximum the exchange accepts in one frame ([`MAX_BATCH_TXS`]).
        max: usize,
    },
}

impl WsTradeError {
    /// `true` only when nothing could have executed, so resubmitting cannot create a duplicate
    /// order.
    ///
    /// Delegates to [`WsOrderError::is_retryable`] for transport failures, which is the narrow
    /// promise that the frame never reached the wire. Note that a `Server` rejection is *not*
    /// retryable in this sense: the exchange answered, so there is nothing ambiguous to resend —
    /// but a resend would be a new submission that needs a new nonce and a fresh decision, not a
    /// replay of an unknown one.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Sign(_) | Self::Nonce(_) | Self::BatchSize { .. } => true,
            // The signature failed locally; nothing was transmitted either.
            Self::SignAfterReserve { .. } => true,
            Self::Transport(error) => error.is_retryable(),
        }
    }

    /// `true` when the exchange may be holding the order, so a blind resubmit risks a duplicate
    /// fill. Reconcile instead (transaction lookup by hash, open orders, nonces).
    pub fn may_have_executed(&self) -> bool {
        match self {
            Self::Transport(error) => error.may_have_executed(),
            Self::Sign(_) | Self::Nonce(_) | Self::BatchSize { .. } => false,
            Self::SignAfterReserve { .. } => false,
        }
    }

    /// How many reserved nonces this failure left burned, i.e. how far the local stream is now ahead
    /// of the exchange because of it.
    ///
    /// `0` for every variant that fails before or instead of a reservation. For a
    /// pre-send **transport** failure this returns `0` even though the reserved block is burned (the
    /// module docs explain why that rule is unchanged), so read the count from
    /// [`SignAfterReserve`](Self::SignAfterReserve) rather than as a general ledger.
    pub fn burned_nonces(&self) -> usize {
        match self {
            Self::SignAfterReserve { burned, .. } => *burned,
            Self::Sign(_) | Self::Nonce(_) | Self::BatchSize { .. } | Self::Transport(_) => 0,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Client
// ─────────────────────────────────────────────────────────────────────────

/// Nonce allocation + signing + WebSocket submission for one `(account, api_key)` pair.
///
/// Holds a [`SignerClient`] (not `Clone`, so it is owned rather than shared), a
/// [`WsOrderClient`] (cheap to clone; clones share the socket), an [`Arc`]-shared
/// [`NonceAllocator`], and optionally an [`Arc`]-shared [`SigningPool`] used **only** for batches.
///
/// See the [module documentation](self) for the no-resubmit rule, the inline-vs-pooled signing
/// split, and the nonce-gap consequences of a pre-send failure.
pub struct WsTradeClient {
    signer: SignerClient,
    ws: WsOrderClient,
    nonces: Arc<NonceAllocator>,
    /// Only ever consulted by [`WsTradeClient::send_batch`]'s multi-transaction path; the single
    /// transaction path signs inline on the calling thread.
    pool: Option<Arc<SigningPool>>,
    seed: Option<SeedSource>,
}

impl std::fmt::Debug for WsTradeClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render key material — `SignerClient` has no `Debug` for exactly that reason.
        formatter
            .debug_struct("WsTradeClient")
            .field("account_index", &self.signer.account_index())
            .field("api_key_index", &self.signer.api_key_index())
            .field("chain_id", &self.signer.chain_id())
            .field("connected", &self.ws.is_connected())
            .field(
                "pool_threads",
                &self.pool.as_ref().map(|pool| pool.threads()),
            )
            .field("seed_source", &self.seed.is_some())
            .finish()
    }
}

impl WsTradeClient {
    /// Compose a trading client from an identity, a transport, and a shared nonce allocator.
    ///
    /// The allocator must belong to the same `(account, api_key)` pair as `signer` — one allocator
    /// per key pair, never shared between keys, or the two will hand out nonces for one another.
    pub fn new(signer: SignerClient, ws: WsOrderClient, nonces: Arc<NonceAllocator>) -> Self {
        Self {
            signer,
            ws,
            nonces,
            pool: None,
            seed: None,
        }
    }

    /// Attach a signing pool, used by [`send_batch`](Self::send_batch) to sign all hashes of a
    /// batch in one parallel pass.
    ///
    /// The pool must be built from **the same key** as the [`SignerClient`], otherwise the
    /// signatures will not match the account that submits them. [`send`](Self::send) never uses
    /// the pool: one hash is cheaper to sign inline than to ship to a worker thread.
    pub fn with_pool(mut self, pool: Arc<SigningPool>) -> Self {
        self.pool = Some(pool);
        self
    }

    /// Attach a nonce seed source: how to ask the exchange for the next nonce when the allocator
    /// has none (first use, or after a failure invalidated the cached value).
    ///
    /// `source` is called once per re-seed and must return a *fresh* future, i.e.
    /// `|| async { client.get_nonce().await }`. Without a seed source an unseeded allocator fails
    /// with [`WsTradeError::Nonce`] rather than reusing a nonce.
    pub fn with_seed_source<F, Fut>(mut self, source: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<i64, ApiError>> + Send + 'static,
    {
        self.seed = Some(Arc::new(move || Box::pin(source()) as NonceSeed));
        self
    }

    /// The signing identity backing this client (account/api-key indices, `create_auth_token`, …).
    pub fn signer(&self) -> &SignerClient {
        &self.signer
    }

    /// The WebSocket transport, e.g. to read `is_connected` or `shutdown`.
    pub fn ws(&self) -> &WsOrderClient {
        &self.ws
    }

    /// The nonce allocator, e.g. to `invalidate` it after an out-of-band send with the same key.
    pub fn nonces(&self) -> &Arc<NonceAllocator> {
        &self.nonces
    }

    /// The signing pool, when one was attached.
    pub fn pool(&self) -> Option<&Arc<SigningPool>> {
        self.pool.as_ref()
    }

    // ─────────────────────────────────────────────────────────────────────
    // Submission
    // ─────────────────────────────────────────────────────────────────────

    /// Reserve one nonce, sign inline, and submit over the WebSocket.
    ///
    /// This is the latency-critical path: the transaction is hashed and signed on the calling
    /// thread (`prepare_tx` → sign → `finalize_tx`, i.e. exactly [`SignerClient::sign_tx`]) and
    /// then handed to [`WsOrderClient::send_tx`]. No signing pool, no channel hop, one frame.
    ///
    /// On an ambiguous failure the nonce allocator is invalidated so the next send re-seeds — and
    /// the transaction is **not** resent. See the [module documentation](self).
    pub async fn send<T: TxInfo>(&self, tx: &mut T) -> Result<WsTxAck, WsTradeError> {
        // Ordering rather than cleanup: a transaction that cannot be signed must not consume a
        // nonce, so validation runs before the reservation. `sign_tx` validates again with the same
        // `&self` check, so this cannot accept anything signing would later refuse.
        preflight(tx, None)?;

        // Nothing else may consume a nonce between the reservation and the send: the whole point of
        // the allocator is that "reserve then hand to the socket" is atomic with respect to other
        // senders.
        let nonce = self.reserve_one().await?;

        match self.sign_and_send(tx, nonce).await {
            Ok(transaction) => Ok(transaction),
            // Signing needs the nonce, so this is the one pre-send failure that can only be found
            // after the reservation. Nothing was transmitted, so give the nonce back.
            Err(WsTradeError::Sign(source)) => Err(self.abandon(&[nonce], source)),
            Err(error) => {
                self.resync_after_failure(&error);
                Err(error)
            }
        }
    }

    /// Submit one transaction with a caller-supplied nonce, leaving the allocator untouched apart
    /// from a high-water mark.
    ///
    /// Nothing is consumed from the allocator, but the mark is raised to `nonce + 1` so a later
    /// automatic send cannot hand out the same value. Nonce reconciliation after a failure is
    /// **the caller's responsibility** in this mode (the allocator is never invalidated here) —
    /// that is the point of supplying the nonce yourself.
    ///
    /// This is also the safe way to resend a transaction whose previous attempt reported
    /// [`is_retryable`](WsTradeError::is_retryable): nothing was transmitted, so reusing the same
    /// nonce cannot duplicate anything and cannot leave a gap.
    pub async fn send_with_nonce<T: TxInfo>(
        &self,
        tx: &mut T,
        nonce: i64,
    ) -> Result<WsTxAck, WsTradeError> {
        if nonce < 0 {
            // `prepare_tx` would reject it as well, but saying so before touching the allocator
            // keeps the negative-nonce path free of side effects.
            return Err(WsTradeError::Sign(ApiError::Validation(format!(
                "nonce {nonce} is negative"
            ))));
        }
        // Raise the mark first: whatever happens below, later automatic sends must not reuse this
        // value. `observe` never moves backwards, so an already-higher mark is left alone.
        self.nonces.observe(nonce.saturating_add(1));
        self.sign_and_send(tx, nonce).await
    }

    /// Reserve `N` contiguous nonces, batch-sign, and submit as a single
    /// `jsonapi/sendtxbatch` frame.
    ///
    /// Transaction `i` gets the `i`-th nonce of the block, and the single reply that covers the
    /// batch carries its hashes **in input order**, so `ack.tx_hash[i]` is the hash of `txs[i]`.
    /// With a [pool](Self::with_pool) attached all hashes are prepared first and signed in one
    /// [`SigningPool::sign_batch`] call; without one they are signed sequentially. Both paths emit
    /// the same bytes.
    ///
    /// An empty batch or one larger than [`MAX_BATCH_TXS`] is rejected with
    /// [`WsTradeError::BatchSize`] **before** any nonce is reserved, and every element is validated
    /// **before** the reservation too, so a locally invalid element costs no nonce at all rather than
    /// leaving the stream ahead of the exchange. A failure that can only be detected once the nonces
    /// exist (hashing, key manager, pool) hands the block back when it is still the tail and reports
    /// what came back in [`WsTradeError::SignAfterReserve`].
    ///
    /// Note that [`SigningPool::sign_batch`] blocks the calling thread for the duration of the
    /// batch (it signs one lane's worth itself). In a single-threaded runtime that occupies the
    /// executor; it is still the right trade for a batch, which is why the pool is opt-in per
    /// client.
    pub async fn send_batch<T: TxInfo>(&self, txs: &mut [T]) -> Result<WsTxAck, WsTradeError> {
        let count = txs.len();
        if count == 0 || count > MAX_BATCH_TXS {
            // Deliberately before the reservation: a rejected batch must not burn nonces.
            return Err(WsTradeError::BatchSize {
                got: count,
                max: MAX_BATCH_TXS,
            });
        }

        // Validate every element **before** the block is reserved. This is the whole fix for the
        // silent gap: a batch with one locally invalid element used to reserve 50 nonces and then
        // fail, so every later submission was a gap the exchange refused with `21104`. Validation is
        // `&self` and identical to what `prepare_tx` runs, so nothing reaches signing that this
        // check would have accepted.
        for (index, tx) in txs.iter().enumerate() {
            preflight(tx, Some(index))?;
        }

        // One indivisible block: `reserve_batch` adds the whole width in a single atomic step, so a
        // concurrent sender on the same allocator cannot take a value out of the middle.
        let nonces = self.reserve(count).await?;

        let frames = match &self.pool {
            Some(pool) => self.sign_with_pool(pool, txs, &nonces),
            None => self.sign_sequentially(txs, &nonces),
        };
        let frames = match frames {
            Ok(frames) => frames,
            // Hashing/signing/key-manager failure: the bytes never left, so hand the block back.
            Err(WsTradeError::Sign(source)) => return Err(self.abandon(&nonces, source)),
            // Unreachable today (the signing helpers only produce `Sign`), but a catch-all that
            // returned the frames anyway would be a silent bug; report it as-is instead.
            Err(error) => return Err(error),
        };

        match self.ws.send_batch(frames).await {
            Ok(ack) => Ok(ack),
            Err(error) => {
                let error = WsTradeError::Transport(error);
                self.resync_after_failure(&error);
                Err(error)
            }
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // Internals
    // ─────────────────────────────────────────────────────────────────────

    /// Sign one transaction inline and submit it. Does not touch the nonce allocator, so the two
    /// public entry points keep their own (documented) recovery rules.
    async fn sign_and_send<T: TxInfo>(
        &self,
        tx: &mut T,
        nonce: i64,
    ) -> Result<WsTxAck, WsTradeError> {
        let tx_type = tx.tx_type();
        // Inline signing. `sign_tx` *is* `prepare_tx` + sign + `finalize_tx`; spelling it out here
        // instead would only duplicate that composition and risk drifting from it. The pool is
        // never involved for a single hash — see the module docs.
        let tx_info = self.signer.sign_tx(tx, nonce).map_err(WsTradeError::Sign)?;
        self.ws
            .send_tx(tx_type, tx_info)
            .await
            .map_err(WsTradeError::Transport)
    }

    /// Prepare every hash in input order, sign them all in one pool call, then finalise each tx.
    fn sign_with_pool<T: TxInfo>(
        &self,
        pool: &SigningPool,
        txs: &mut [T],
        nonces: &[i64],
    ) -> Result<Vec<(u8, serde_json::Value)>, WsTradeError> {
        debug_assert_eq!(txs.len(), nonces.len(), "nonce block must match the batch");

        // Stage 1, in input order: validate, inject identity/nonce/expiry, and collect the 40-byte
        // hash. Nothing is signed yet, which is what keeps nonce/tx pairing trivial — position in,
        // position out.
        let mut hashes = Vec::with_capacity(txs.len());
        for (tx, nonce) in txs.iter_mut().zip(nonces) {
            hashes.push(
                self.signer
                    .prepare_tx(tx, *nonce)
                    .map_err(WsTradeError::Sign)?,
            );
        }

        // Stage 2: ONE batched signing pass. `sign_batch` returns signatures in input order
        // regardless of which worker finished first, so they zip straight back onto the hashes.
        let signatures = pool
            .sign_batch(&hashes)
            .map_err(|error| WsTradeError::Sign(error.into()))?;
        if signatures.len() != hashes.len() {
            return Err(WsTradeError::Sign(ApiError::Api(format!(
                "signing pool returned {} signatures for {} hashes",
                signatures.len(),
                hashes.len()
            ))));
        }

        // Stage 3: render the submitted JSON. Re-hashing the tx here is not needed — the signature
        // was produced over exactly the fields `finalize_tx` serialises.
        let mut frames = Vec::with_capacity(txs.len());
        for (tx, signature) in txs.iter().zip(&signatures) {
            let tx_info = self
                .signer
                .finalize_tx(tx, signature)
                .map_err(WsTradeError::Sign)?;
            frames.push((tx.tx_type(), tx_info));
        }
        Ok(frames)
    }

    /// No pool: sign each transaction in turn, in input order, with the same inline primitives the
    /// single-transaction path uses. Byte-identical to [`Self::sign_with_pool`] for the same input.
    fn sign_sequentially<T: TxInfo>(
        &self,
        txs: &mut [T],
        nonces: &[i64],
    ) -> Result<Vec<(u8, serde_json::Value)>, WsTradeError> {
        debug_assert_eq!(txs.len(), nonces.len(), "nonce block must match the batch");

        let mut frames = Vec::with_capacity(txs.len());
        for (tx, nonce) in txs.iter_mut().zip(nonces) {
            let tx_info = self
                .signer
                .sign_tx(tx, *nonce)
                .map_err(WsTradeError::Sign)?;
            frames.push((tx.tx_type(), tx_info));
        }
        Ok(frames)
    }

    /// Reserve `count` contiguous nonces, seeding from the configured source if needed.
    async fn reserve(&self, count: usize) -> Result<Vec<i64>, WsTradeError> {
        let nonces = self
            .nonces
            .reserve_batch(count, self.seed_future())
            .await
            .map_err(WsTradeError::Nonce)?;
        if nonces.len() != count {
            return Err(WsTradeError::Nonce(ApiError::Api(format!(
                "nonce allocator returned {} nonces, expected {count}",
                nonces.len()
            ))));
        }
        Ok(nonces)
    }

    /// Reserve exactly one nonce.
    async fn reserve_one(&self) -> Result<i64, WsTradeError> {
        let mut block = self.reserve(1).await?;
        block.pop().ok_or_else(|| {
            WsTradeError::Nonce(ApiError::Api(
                "nonce allocator returned an empty block".to_string(),
            ))
        })
    }

    /// The future the allocator awaits to re-seed, or an honest error if no source is configured.
    fn seed_future(&self) -> NonceSeed {
        match &self.seed {
            Some(source) => source(),
            None => Box::pin(async {
                Err(ApiError::Api(
                    "the nonce allocator is unseeded and this client has no seed source; pre-seed it \
                     with NonceAllocator::seeded(next_nonce) or configure one with \
                     with_seed_source"
                        .to_string(),
                ))
            }),
        }
    }

    /// Give a reserved block back after a **pre-send** failure, and report what actually came back.
    ///
    /// Safe by construction: neither the signed bytes nor a frame ever left this process, so a
    /// reclaimed nonce cannot collide with anything the exchange has seen. [`NonceAllocator::release_if_last`]
    /// reclaims only while the value is still the tail of the stream — a concurrent sender that
    /// allocated after this block makes the compare-exchange fail and the loop stops immediately,
    /// rather than rewinding onto a value someone else now owns. The tail end of the block is tried
    /// first so a block that is partially superseded gives back exactly the free suffix.
    fn abandon(&self, nonces: &[i64], source: ApiError) -> WsTradeError {
        let mut returned = 0;
        for nonce in nonces.iter().rev() {
            if !self.nonces.release_if_last(*nonce) {
                break;
            }
            returned += 1;
        }
        WsTradeError::SignAfterReserve {
            source,
            returned,
            burned: nonces.len() - returned,
        }
    }

    /// Discard the cached nonce when the failure left the local view untrustworthy.
    ///
    /// Never resubmits — see [`nonce_view_is_stale`] for which failures qualify and the module docs
    /// for the ones that do not.
    fn resync_after_failure(&self, error: &WsTradeError) {
        let WsTradeError::Transport(transport) = error else {
            // Nothing reached the wire, and there is no block left to hand back (`abandon` already
            // did that, or the failure happened before the reservation), so the exchange's view has
            // not moved and there is nothing to re-seed for.
            return;
        };
        if !nonce_view_is_stale(transport) {
            return;
        }
        log::warn!(
            "ws trade client: nonce view discarded after {transport}; the next send re-seeds. \
             Do not resubmit — reconcile the transaction first"
        );
        self.nonces.invalidate();
    }
}

/// Validate one transaction **before** a nonce is reserved for it.
///
/// `index` names the element of a batch, so the error says which transaction has to be fixed rather
/// than leaving the caller to bisect the slice. This is exactly the check
/// [`SignerClient::prepare_tx`] runs (same `&self` method, same message), so it can never reject an
/// element that signing would have accepted — it only moves the verdict earlier, to before the
/// nonce block exists.
fn preflight<T: TxInfo>(tx: &T, index: Option<usize>) -> Result<(), WsTradeError> {
    tx.validate().map_err(|message| {
        let message = match index {
            Some(index) => format!("batch element {index}: {message}"),
            None => message,
        };
        WsTradeError::Sign(ApiError::Validation(message))
    })
}

/// Does this transport failure leave the cached "next nonce" untrustworthy?
///
/// * Ambiguous outcomes (`Timeout`, `Disconnected`, `UnexpectedReply`): an unknown number of the
///   reserved nonces may have been consumed, so the cached value must be thrown away.
/// * `Server`: the exchange refused, so nothing was consumed — but a refusal is most often a nonce
///   the exchange did not expect, and re-seeding is the documented recovery. The cost is one
///   `/nextNonce` round trip on a path that is already an error path.
/// * Anything provably pre-send: the exchange never saw the frame, so there is nothing to
///   resynchronise to; the reserved nonces stay burned rather than forcing a pointless fetch.
fn nonce_view_is_stale(error: &WsOrderError) -> bool {
    error.may_have_executed() || matches!(error, WsOrderError::Server { .. })
}

// The client is shared across tasks (an Arc<WsTradeClient> is the expected shape for a maker/bot
// loop), so `Send + Sync` is part of its contract rather than an accident of its fields. This fails
// to compile — instead of failing in a user's `tokio::spawn` — if a field ever loses it.
// `allow(dead_code)`: some older rustc releases treat the assert fn as unreferenced even
// though the `const _` below forces its evaluation.
#[allow(dead_code)]
const fn assert_send_sync<T: Send + Sync>() {}
const _: () = assert_send_sync::<WsTradeClient>();
