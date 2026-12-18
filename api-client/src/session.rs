//! One trading handle per `(account, api_key)` for market makers and bots.
//!
//! # Why this type exists
//!
//! The pieces a bot needs already exist — [`LighterClient`] for REST, [`WsOrderClient`] for the
//! order socket, [`SignerClient`] for signing, [`NonceAllocator`] for nonces — but assembling them
//! correctly is easy to get wrong, and the failure is intermittent. Two clients built for the same
//! key each own a nonce sequence; two tasks that each build their own client hand out the same
//! nonce; a REST cancel racing a WebSocket submit on one key does the same. The venue answers
//! `21104` and the bot loses an order. This was reproduced live during development.
//!
//! [`Session`] removes the possibility: one value per credential owns the nonce stream, the signer,
//! the REST pool and the order socket, and every submission — from any task, over either transport —
//! draws from that one stream in one order.
//!
//! # The two guarantees
//!
//! 1. **Unique, increasing nonces.** Allocation happens under one dispatch lock, so N concurrent
//!    tasks get N distinct nonces in allocation order. A nonce is given back only when the
//!    submission provably never left the process (see [`SubmitError::NotSent`]).
//! 2. **Ordered writes.** Signing and writing happen while holding the dispatch lock, so frames hit
//!    the socket in nonce order. Waiting for the acknowledgement happens *outside* the lock, so
//!    throughput is bounded by the venue's ~127 ms ack path and not by this type: the lock covers
//!    microseconds of signing, not the round trip.
//!
//! What this does **not** do: coordinate a second process using the same API key. One key belongs to
//! one writer; if another process signs with it, nothing in this process can know. Re-seed with
//! [`Session::resync_nonce`] when you have reason to believe the sequence moved.
//!
//! # Outcomes are tri-state
//!
//! A bot must never confuse "never sent" with "maybe executed", because the first is safe to
//! resubmit and the second is not. Every failure is classified:
//!
//! | variant | meaning | safe to resubmit? |
//! |---|---|---|
//! | [`SubmitError::NotSent`] | provably never transmitted; the nonce was reclaimed | **yes** |
//! | [`SubmitError::Rejected`] | the venue answered and refused it | yes, after fixing the cause |
//! | [`SubmitError::Ambiguous`] | transmitted, no usable answer | **no — reconcile first** |
//! | [`SubmitError::QueueFull`] | refused locally before a nonce was taken | yes |
//! | [`SubmitError::Closed`] | session was shut down | no |
//!
//! # Warm by construction
//!
//! [`Session::connect`] does not return until the signer tables are built, the nonce stream is
//! seeded, and the HTTP pool has a live connection (and the order socket, when a WS URL is given).
//! "Warm" here means exactly that and nothing more: it does not promise allocation-free signing or
//! that a connection never has to be re-established later.
//!
//! ```no_run
//! # use api_client::session::{Session, SessionConfig};
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let session = Session::connect(SessionConfig {
//!     base_url: "https://mainnet.zklighter.elliot.ai".into(),
//!     ws_url: Some("wss://mainnet.zklighter.elliot.ai/stream".into()),
//!     private_key_hex: "…".into(),
//!     account_index: 692_603,
//!     api_key_index: 5,
//!     chain_id: 304,
//!     max_in_flight: 64,
//!     prewarm_connections: 2,
//! })
//! .await?;
//! let handle = session.clone();          // one handle, shared nonce stream
//! tokio::spawn(async move { handle.client().get_info().await });
//! # Ok(())
//! # }
//! ```

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::tx::constants::DEFAULT_EXPIRE_TIME_MS;
use crate::tx::TxInfo;
use crate::ws_order_client::{WsOrderClient, WsOrderError};
use crate::{ApiError, LighterClient, NonceAllocator, Result, SignerClient};

/// How a [`Session`] is built.
#[derive(Clone)]
pub struct SessionConfig {
    /// REST base URL, e.g. `https://mainnet.zklighter.elliot.ai`.
    pub base_url: String,
    /// Order-socket URL. When `None` the session submits over REST only.
    pub ws_url: Option<String>,
    /// API private key, hex. Never logged by this module.
    pub private_key_hex: String,
    /// Lighter account index.
    pub account_index: i64,
    /// API key index this key was registered under.
    pub api_key_index: u8,
    /// L2 signing chain id (304 mainnet, 300 testnet, 466324 Robinhood).
    pub chain_id: u32,
    /// Submissions allowed to be outstanding at once. Reaching it returns
    /// [`SubmitError::QueueFull`] *before* a nonce is allocated.
    pub max_in_flight: usize,
    /// Extra loopback-warmed connections to open for parallel REST sends.
    pub prewarm_connections: usize,
}

impl std::fmt::Debug for SessionConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is the one field that must never reach a log.
        formatter
            .debug_struct("SessionConfig")
            .field("base_url", &self.base_url)
            .field("ws_url", &self.ws_url)
            .field("private_key_hex", &"<redacted>")
            .field("account_index", &self.account_index)
            .field("api_key_index", &self.api_key_index)
            .field("chain_id", &self.chain_id)
            .field("max_in_flight", &self.max_in_flight)
            .field("prewarm_connections", &self.prewarm_connections)
            .finish()
    }
}

/// Why a submission did not produce an acknowledgement.
#[derive(Debug)]
pub enum SubmitError {
    /// Refused locally: too many submissions outstanding. **No nonce was allocated**, so this costs
    /// nothing but a retry.
    QueueFull {
        /// The configured ceiling.
        max: usize,
    },
    /// Provably never transmitted. The nonce was returned to the stream when it was the last one
    /// issued, so the next submission normally uses it. **Safe to resubmit immediately.**
    ///
    /// A frame abandoned inside a [`Session::submit_many`] block is also `NotSent` — nothing reached
    /// the wire — even though that frame's own nonce cannot be handed back individually, and so is a
    /// frame whose write the socket refused after the nonce was already taken. In both cases the
    /// block stops there and the next allocation re-reads the venue's nonce first, so no gap
    /// survives. **Safe to resubmit immediately.**
    NotSent(String),
    /// The venue answered and refused the transaction. It did not execute.
    ///
    /// Live evidence (mainnet, 2026-12-08): a refusal does **not** consume the nonce. The venue's
    /// expected nonce stays where it was, so the session re-syncs before the next allocation rather
    /// than leaving a gap — see [`SubmitError::RateLimited`] and `Session`'s healing rule.
    Rejected(String),
    /// The venue refused the transaction because a quota is exhausted (`23000 Too Many Requests`).
    /// Nothing was applied — but, like every refusal, the nonce was not consumed either.
    RateLimited {
        /// The venue's error code, kept so callers can distinguish quotas.
        code: i64,
        /// The venue's message.
        message: String,
    },
    /// The transaction was transmitted and no usable answer came back. It **may have executed**:
    /// reconcile before resubmitting, or the bot will double up.
    Ambiguous(String),
    /// The session was shut down; nothing was sent.
    Closed,
}

impl SubmitError {
    /// `true` only for outcomes where the transaction may be live. A bot must reconcile first.
    pub fn may_have_executed(&self) -> bool {
        matches!(self, Self::Ambiguous(_))
    }

    /// `true` when resubmitting the identical transaction cannot double up.
    ///
    /// [`SubmitError::Rejected`] belongs here even though it is not "retryable" in the
    /// sense of "the same bytes will work": the venue answered and refused it, so a
    /// resend cannot fill twice. What a caller should do is fix the cause (price,
    /// margin, post-only cross, expiry) and send a corrected transaction. Omitting it
    /// from this set made the documented table above and this method disagree.
    pub fn safe_to_resubmit(&self) -> bool {
        matches!(
            self,
            Self::NotSent(_)
                | Self::Rejected(_)
                | Self::RateLimited { .. }
                | Self::QueueFull { .. }
                | Self::Closed
        )
    }

    /// `true` when the nonce this submission used may still be unused venue-side, so the stream has
    /// to be re-read before the next order.
    ///
    /// Only `NotSent` and `QueueFull` are outside this: `NotSent` proves nothing reached the wire and
    /// the nonce was reclaimed, and `QueueFull` never allocated one.
    fn leaves_stream_suspect(&self) -> bool {
        matches!(
            self,
            Self::Rejected(_) | Self::RateLimited { .. } | Self::Ambiguous(_)
        )
    }
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QueueFull { max } => write!(
                formatter,
                "too many submissions in flight (max {max}); nothing was sent"
            ),
            Self::NotSent(reason) => write!(formatter, "not transmitted: {reason}"),
            Self::Rejected(reason) => write!(formatter, "rejected by the venue: {reason}"),
            Self::RateLimited { code, message } => {
                write!(formatter, "rate limited by the venue ({code}): {message}")
            }
            Self::Ambiguous(reason) => write!(
                formatter,
                "outcome unknown, the transaction may have executed: {reason}"
            ),
            Self::Closed => write!(formatter, "session is shut down; nothing was sent"),
        }
    }
}

impl std::error::Error for SubmitError {}

/// A venue acknowledgement.
#[derive(Clone, Debug)]
pub struct SubmitAck {
    /// `"ws"` or `"rest"`.
    pub transport: &'static str,
    /// Transaction hash, the handle reconciliation uses.
    pub tx_hash: String,
    /// The raw reply, for callers that need fields this SDK does not model.
    pub raw: Value,
}

impl SubmitAck {
    /// Remaining rate-limit quota reported by the venue, when it says so.
    ///
    /// The venue reports this on every accepted `sendTx`, and it is the only
    /// advance warning a bot gets: the refusal itself is a rejection
    /// (`23000 Too Many Requests!:  Not enough volume quota`) that arrives
    /// *after* the budget is gone. Scripts that submit in a loop should read this
    /// and stop before it reaches zero rather than spend an attempt discovering it.
    ///
    /// Field names differ between transports — REST snakes it as
    /// `volume_quota_remaining`, the WS reply has been seen with the same name —
    /// so both spellings are checked.
    pub fn volume_quota_remaining(&self) -> Option<i64> {
        self.raw
            .get("volume_quota_remaining")
            .or_else(|| self.raw.get("volumeQuotaRemaining"))
            .and_then(value_as_i64)
    }

    /// The venue's predicted execution time for this transaction, in
    /// milliseconds, when reported. This is queueing plus matching, measured on
    /// their side; it is not a round-trip measurement.
    pub fn predicted_execution_time_ms(&self) -> Option<i64> {
        self.raw
            .get("predicted_execution_time_ms")
            .or_else(|| self.raw.get("predictedExecutionTimeMs"))
            .and_then(value_as_i64)
    }

    /// `true` when the venue reported a positive quota balance.
    ///
    /// `None` (the venue said nothing) is **not** treated as exhausted: a missing
    /// field must not stop a submitter that worked a moment ago.
    pub fn has_quota(&self) -> bool {
        self.volume_quota_remaining().map(|q| q > 0).unwrap_or(true)
    }
}

/// Accept a number or a numeric string, which the venue mixes freely.
fn value_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

struct Inner {
    client: LighterClient,
    nonces: Arc<NonceAllocator>,
    signer: SignerClient,
    ws: Option<WsOrderClient>,
    /// Serialises *allocate → sign → write*. Deliberately not held across the ack wait.
    dispatch: Mutex<()>,
    in_flight: Arc<Semaphore>,
    max_in_flight: usize,
    closed: AtomicBool,
    /// Set when a submission failed in a way that may have left our nonce stream out of step with the
    /// venue. Cleared by a successful re-sync.
    stream_suspect: AtomicBool,
    /// Acknowledgements still outstanding. A re-sync must not run while this is non-zero: the venue may
    /// still be applying a transaction, and a stale read would rewind us onto a live nonce. Counted
    /// separately from the admission semaphore because the caller of a healing submission holds one of
    /// those permits itself.
    acks_outstanding: AtomicUsize,
}

/// One handle per `(account, api_key)`; clone it freely and share it across tasks.
///
/// Every clone shares the same nonce stream, signer, REST pool and order socket.
#[derive(Clone)]
pub struct Session {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Session")
            .field("account_index", &self.inner.client.account_index())
            .field("api_key_index", &self.inner.client.api_key_index())
            .field("chain_id", &self.inner.client.chain_id())
            .field(
                "transport",
                &if self.inner.ws.is_some() {
                    "ws"
                } else {
                    "rest"
                },
            )
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl Session {
    /// Build a session and return only once it is ready to trade.
    ///
    /// Readiness means: signer tables built, nonce stream seeded from the venue, at least one warm
    /// HTTP connection, and — when `ws_url` is set — a connected order socket. Failures here are
    /// returned, never swallowed: a session that is not ready must not be used.
    pub async fn connect(config: SessionConfig) -> Result<Self> {
        // 1. Signer tables. Blocking (~2 ms, once per process) and therefore off the async threads.
        tokio::task::spawn_blocking(signer::warmup)
            .await
            .map_err(|error| ApiError::Api(format!("signer warmup panicked: {error}")))?;

        // 2. One nonce stream, shared by REST and WS from the first order.
        let nonces = Arc::new(NonceAllocator::new());
        let client = LighterClient::new(
            config.base_url.clone(),
            &config.private_key_hex,
            config.account_index,
            config.api_key_index,
            config.chain_id,
        )?
        .with_nonce_allocator(nonces.clone());

        // 3. HTTP: warm the pool, then open the requested number of connections in parallel so the
        //    first burst does not pay TLS setup per socket.
        client.warmup().await?;
        for _ in 0..config.prewarm_connections {
            let client = client.clone();
            tokio::spawn(async move {
                let _ = client.warmup().await;
            });
        }

        // 4. Prime the nonce stream now, not inside the first order. Priming does **not** consume a
        //    value: consuming one here would make the first order start at seed + 1, which is a gap.
        let _ = client.prime_nonce().await?;

        // 5. Order socket, if asked for.
        let ws = match &config.ws_url {
            Some(url) => Some(
                WsOrderClient::connect(url.as_str())
                    .await
                    .map_err(|error| {
                        ApiError::Api(format!("order socket did not connect: {error}"))
                    })?,
            ),
            None => None,
        };

        let signer = SignerClient::new(
            &config.private_key_hex,
            config.account_index,
            config.api_key_index,
            config.chain_id,
        )?;

        let max_in_flight = config.max_in_flight.max(1);
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                nonces,
                signer,
                ws,
                dispatch: Mutex::new(()),
                in_flight: Arc::new(Semaphore::new(max_in_flight)),
                max_in_flight,
                closed: AtomicBool::new(false),
                stream_suspect: AtomicBool::new(false),
                acks_outstanding: AtomicUsize::new(0),
            }),
        })
    }

    /// The REST client, for reads and reconciliation.
    pub fn client(&self) -> &LighterClient {
        &self.inner.client
    }

    /// The order socket, when the session was built with one.
    pub fn ws(&self) -> Option<&WsOrderClient> {
        self.inner.ws.as_ref()
    }

    /// The one nonce stream for this credential.
    pub fn nonces(&self) -> &Arc<NonceAllocator> {
        &self.inner.nonces
    }

    /// Whether [`shutdown`](Self::shutdown) has been called.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Force a re-seed of the nonce stream from the venue.
    ///
    /// Call this only when nothing is in flight — another writer on the key, a manual transaction, or
    /// an operator action. Re-seeding while submissions are outstanding can hand out a nonce that is
    /// already on the wire.
    pub async fn resync_nonce(&self) -> Result<i64> {
        self.inner.nonces.invalidate();
        self.inner.client.prime_nonce().await
    }

    /// Submit one transaction, in nonce order, and wait for the venue's acknowledgement.
    ///
    /// Uses the order socket when the session has one, otherwise REST. Both draw from the same nonce
    /// stream, so mixing this with [`submit_many`](Self::submit_many) or with other tasks cannot
    /// collide.
    pub async fn submit<T: TxInfo>(
        &self,
        tx: &mut T,
    ) -> std::result::Result<SubmitAck, SubmitError> {
        let permit = self.admit()?;
        match &self.inner.ws {
            Some(ws) => {
                // A write that may have reached the socket consumes a nonce without landing it, so
                // the stream has to be re-read before the next allocation; `note_outcome` ignores
                // the provably-not-sent cases.
                let pending = match self.write_ws(ws, tx).await {
                    Ok(pending) => pending,
                    Err(error) => {
                        self.note_outcome(&error);
                        return Err(error);
                    }
                };
                self.inner.acks_outstanding.fetch_add(1, Ordering::AcqRel);
                let outcome = ws.await_ack(pending).await.map_err(classify_ws);
                self.inner.acks_outstanding.fetch_sub(1, Ordering::AcqRel);
                drop(permit);
                let ack = outcome
                    .inspect_err(|_error| self.note_spent_nonce())
                    .map(ws_submit_ack)?;
                Ok(ack)
            }
            None => {
                let outcome = self.submit_rest(tx).await;
                drop(permit);
                outcome.inspect_err(|error| self.note_outcome(error))
            }
        }
    }

    /// Record that a failure may have left the nonce stream out of step with the venue.
    ///
    /// The venue's nonce is **strictly sequential and never skipped** (measured live: a burst written
    /// out of order is rejected `21104` from the first gap onwards, and a refused transaction leaves
    /// the venue's expected nonce untouched). So once any submission ends without a definite
    /// acknowledgement, the next allocation must re-read the venue's value instead of assuming ours.
    fn note_outcome(&self, error: &SubmitError) {
        if error.leaves_stream_suspect() {
            self.inner.stream_suspect.store(true, Ordering::Release);
        }
    }

    /// Record that a nonce was spent without a definite acknowledgement.
    ///
    /// Every failure on the *acknowledgement* path is that case, `NotSent` included: the frame was
    /// already written when the nonce was taken, so even an error that proves the bytes never
    /// reached the wire (the socket refused the write) leaves our numbering ahead of the venue's,
    /// and only a re-read closes it. This is set unconditionally here rather than through
    /// [`note_outcome`](Self::note_outcome), which correctly treats `NotSent` as free at the points
    /// where the nonce really is handed back.
    fn note_spent_nonce(&self) {
        self.inner.stream_suspect.store(true, Ordering::Release);
    }

    /// Submit several transactions in one ordered block.
    ///
    /// Nonces are reserved as one contiguous range and the frames are written in input order, so the
    /// venue sees them in that order regardless of how many tasks are competing. Over the order
    /// socket the writes are pipelined and only the acknowledgements are awaited together.
    ///
    /// # A block stops at its first failure that could break the sequence
    ///
    /// The venue's nonce never skips, and a nonce is only given back by `release_if_last` when it is
    /// the last one issued. So once a frame in the middle of a block fails, writing the rest is worse
    /// than useless: they would arrive numbered past a value the venue never consumed, get `21104`,
    /// and leave a hole that makes every later order fail the same way. The block therefore stops at
    /// that frame, the remaining frames are reported [`SubmitError::NotSent`], and the stream is
    /// marked suspect so the next allocation re-reads the venue's nonce first. The prefix that was
    /// already written keeps its ordinary outcome: it really was transmitted.
    pub async fn submit_many<T: TxInfo>(
        &self,
        txs: &mut [T],
    ) -> Vec<std::result::Result<SubmitAck, SubmitError>> {
        if txs.is_empty() {
            return Vec::new();
        }
        let mut permits = Vec::with_capacity(txs.len());
        for _ in 0..txs.len() {
            match self.admit() {
                Ok(permit) => permits.push(permit),
                Err(_) => {
                    // Nothing was written, so every transaction in the block is NotSent.
                    let refusal = if self.is_closed() {
                        SubmitError::Closed
                    } else {
                        SubmitError::QueueFull {
                            max: self.inner.max_in_flight,
                        }
                    };
                    return txs.iter().map(|_| Err(refusal_of(&refusal))).collect();
                }
            }
        }

        let Some(ws) = &self.inner.ws else {
            // REST has no write/ack split, so an ordered block is simply sequential. Each iteration
            // reserves its own nonce, so a purely local refusal (which hands the nonce back) does
            // not break the block; anything the venue has seen, or may have seen, does — the rest of
            // the block would then be numbered past a value the venue never consumed.
            let mut out = Vec::with_capacity(txs.len());
            for (index, tx) in txs.iter_mut().enumerate() {
                match self.submit_rest(tx).await {
                    Ok(ack) => out.push(Ok(ack)),
                    Err(error) => {
                        let breaks_block =
                            !error.safe_to_resubmit() || error.leaves_stream_suspect();
                        self.note_outcome(&error);
                        out.push(Err(error));
                        if breaks_block {
                            out.extend((index + 1..txs.len()).map(|_| Err(abandoned_in_block())));
                            break;
                        }
                    }
                }
            }
            return out;
        };

        let guard = self.inner.dispatch.lock().await;
        let nonces = match self.reserve_block(txs.len()).await {
            Ok(nonces) => nonces,
            Err(error) => {
                return txs
                    .iter()
                    .map(|_| Err(SubmitError::NotSent(error.to_string())))
                    .collect()
            }
        };

        // One slot per input frame, so a failure keeps its position in the returned vector.
        let mut pendings: Vec<Option<crate::ws_order_client::PendingAck>> =
            (0..txs.len()).map(|_| None).collect();
        let mut failures: Vec<Option<SubmitError>> = (0..txs.len()).map(|_| None).collect();
        for (index, tx) in txs.iter_mut().enumerate() {
            match self.write_ws_with_nonce(ws, tx, nonces[index]) {
                Ok(pending) => pendings[index] = Some(pending),
                Err(error) => {
                    // Do not write another frame: the sequence breaks at `index`. Frames after it
                    // were never written, and the rest of the reserved range cannot be handed back
                    // (`release_if_last` only rewinds the last value issued), so the gap is closed
                    // the only way left — by re-reading the venue's nonce before the next
                    // allocation. `peek` is the check for the one case that needs no healing: the
                    // failure landed on the last issued nonce and was given back.
                    if self.inner.nonces.peek() != Some(nonces[index]) {
                        self.inner.stream_suspect.store(true, Ordering::Release);
                    }
                    failures[index] = Some(error);
                    break;
                }
            }
        }
        // Count this block's outstanding acknowledgements before letting the dispatch lock go: they
        // are live on the wire even though the lock is not held, and `heal_stream` must not re-seed
        // onto a nonce the venue may still be applying.
        let outstanding = pendings.iter().filter(|pending| pending.is_some()).count();
        self.inner
            .acks_outstanding
            .fetch_add(outstanding, Ordering::AcqRel);
        drop(guard);
        drop(permits);

        let mut out = Vec::with_capacity(txs.len());
        for (index, pending) in pendings.into_iter().enumerate() {
            match (pending, failures[index].take()) {
                (Some(pending), _) => match ws.await_ack(pending).await {
                    Ok(ack) => out.push(Ok(ws_submit_ack(ack))),
                    Err(error) => {
                        let classified = classify_ws(error);
                        // The frame was written before the nonce was spent, so the stream has to be
                        // re-read whatever the classification says — `Rejected` did not consume the
                        // venue's nonce, and a `NotSent` here still consumed ours.
                        self.note_spent_nonce();
                        out.push(Err(classified));
                    }
                },
                (None, Some(error)) => out.push(Err(error)),
                (None, None) => out.push(Err(abandoned_in_block())),
            }
        }
        self.inner
            .acks_outstanding
            .fetch_sub(outstanding, Ordering::AcqRel);
        out
    }

    /// Stop accepting submissions and close the order socket.
    pub fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Some(ws) = &self.inner.ws {
            ws.shutdown();
        }
    }

    // ── internals ────────────────────────────────────────────────────────────

    fn admit(&self) -> std::result::Result<OwnedSemaphorePermit, SubmitError> {
        if self.is_closed() {
            return Err(SubmitError::Closed);
        }
        self.inner
            .in_flight
            .clone()
            .try_acquire_owned()
            .map_err(|_| SubmitError::QueueFull {
                max: self.inner.max_in_flight,
            })
    }

    async fn reserve_block(&self, count: usize) -> Result<Vec<i64>> {
        self.heal_stream_or_not_sent().await?;
        let client = self.inner.client.clone();
        self.inner
            .nonces
            .reserve_batch(count, async move { client.next_nonce().await })
            .await
    }

    /// Sign and write over the order socket, holding the dispatch lock for the whole
    /// allocate → sign → write sequence.
    async fn write_ws(
        &self,
        ws: &WsOrderClient,
        tx: &mut impl TxInfo,
    ) -> std::result::Result<crate::ws_order_client::PendingAck, SubmitError> {
        let guard = self.inner.dispatch.lock().await;
        let nonce = self.reserve_one().await?;
        let written = self.write_ws_with_nonce(ws, tx, nonce);
        drop(guard);
        written
    }

    /// Write with a nonce the caller already holds. Callers must hold the dispatch lock.
    fn write_ws_with_nonce(
        &self,
        ws: &WsOrderClient,
        tx: &mut impl TxInfo,
        nonce: i64,
    ) -> std::result::Result<crate::ws_order_client::PendingAck, SubmitError> {
        if tx.expired_at() == 0 {
            tx.set_expired_at(now_ms() + DEFAULT_EXPIRE_TIME_MS);
        }
        let tx_type = tx.tx_type();
        let signed = match self.inner.signer.sign_tx(tx, nonce) {
            Ok(signed) => signed,
            Err(error) => {
                self.inner.nonces.release_if_last(nonce);
                return Err(SubmitError::NotSent(format!("signing failed: {error}")));
            }
        };
        match ws.write_tx(tx_type, signed) {
            Ok(pending) => Ok(pending),
            Err(error) => {
                if !ws_error_transmitted(&error) {
                    self.inner.nonces.release_if_last(nonce);
                }
                Err(classify_ws(error))
            }
        }
    }

    /// Re-read the venue's nonce when a previous failure may have left our stream ahead of it.
    ///
    /// Refuses rather than guessing when an acknowledgement is still outstanding: the venue may be
    /// applying that transaction right now, so a re-read could rewind us onto a nonce that is already
    /// in flight. Waiting is bounded; `QueueFull` means "retry in a moment", not "you lost an order".
    async fn heal_stream(&self) -> std::result::Result<(), SubmitError> {
        if !self.inner.stream_suspect.load(Ordering::Acquire) {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while self.inner.acks_outstanding.load(Ordering::Acquire) > 0 {
            if std::time::Instant::now() >= deadline {
                return Err(SubmitError::QueueFull {
                    max: self.inner.max_in_flight,
                });
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let venue_next = self.resync_nonce().await.map_err(|error| {
            SubmitError::NotSent(format!("nonce re-sync failed, nothing was sent: {error}"))
        })?;
        self.inner.stream_suspect.store(false, Ordering::Release);
        log::debug!("nonce stream re-synced from the venue at {venue_next}");
        Ok(())
    }

    /// [`heal_stream`](Self::heal_stream) for call sites whose error type is `ApiError`.
    async fn heal_stream_or_not_sent(&self) -> Result<()> {
        self.heal_stream()
            .await
            .map_err(|error| crate::ApiError::Api(error.to_string()))
    }

    async fn reserve_one(&self) -> std::result::Result<i64, SubmitError> {
        self.heal_stream().await?;
        let client = self.inner.client.clone();
        self.inner
            .nonces
            .reserve(async move { client.next_nonce().await })
            .await
            .map_err(|error| SubmitError::NotSent(format!("nonce reservation failed: {error}")))
    }

    async fn submit_rest(
        &self,
        tx: &mut impl TxInfo,
    ) -> std::result::Result<SubmitAck, SubmitError> {
        // Expiry is part of a valid order (good-till-time and post-only reject a zero expiry), so it
        // is resolved first. Validation happens before a nonce is taken: a transaction that cannot be
        // built must not burn a value from the stream.
        if tx.expired_at() == 0 {
            tx.set_expired_at(now_ms() + DEFAULT_EXPIRE_TIME_MS);
        }
        if let Err(error) = tx.validate() {
            return Err(SubmitError::NotSent(format!("validation failed: {error}")));
        }
        let guard = self.inner.dispatch.lock().await;
        let nonce = self.reserve_one().await?;
        tx.set_identity(
            self.inner.client.account_index(),
            self.inner.client.api_key_index(),
        );
        tx.set_nonce(nonce);
        if tx.expired_at() == 0 {
            let now = now_ms();
            tx.set_expired_at(now + DEFAULT_EXPIRE_TIME_MS);
        }
        // Counted only around the transmission itself: `heal_stream` above ran before this, and a
        // REST submission counting itself would wait on itself forever.
        self.inner.acks_outstanding.fetch_add(1, Ordering::AcqRel);
        let response = self.inner.client.submit_signed_tx(tx).await;
        self.inner.acks_outstanding.fetch_sub(1, Ordering::AcqRel);
        drop(guard);
        match response {
            Ok(raw) => Ok(SubmitAck {
                transport: "rest",
                tx_hash: raw
                    .get("tx_hash")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                raw,
            }),
            Err(error) => {
                let classified = classify_rest(&error);
                if classified.safe_to_resubmit() {
                    self.inner.nonces.release_if_last(nonce);
                }
                Err(classified)
            }
        }
    }
}

/// A copyable description of a local refusal, so one refusal can be reported for every transaction in
/// a block that was rejected before anything was written.
fn refusal_of(error: &SubmitError) -> SubmitError {
    match error {
        SubmitError::QueueFull { max } => SubmitError::QueueFull { max: *max },
        SubmitError::Closed => SubmitError::Closed,
        other => SubmitError::NotSent(other.to_string()),
    }
}

/// The outcome for a frame in a block that was abandoned before it was reached.
///
/// Nothing was written to it, so [`SubmitError::NotSent`] is the honest classification and the
/// caller may resubmit it. Its reserved nonce is not given back individually — the session re-reads
/// the venue's nonce before the next allocation instead of trying to guess the range it still owns.
fn abandoned_in_block() -> SubmitError {
    SubmitError::NotSent(
        "not written: an earlier transaction in the same block failed, so the block stopped there; \
         nothing was transmitted and the nonce stream is re-read before the next submission"
            .into(),
    )
}

fn ws_submit_ack(ack: crate::ws_order_client::WsTxAck) -> SubmitAck {
    SubmitAck {
        transport: "ws",
        tx_hash: ack.tx_hash.first().cloned().unwrap_or_default(),
        raw: serde_json::json!({
            "id": ack.id,
            "tx_hash": ack.tx_hash,
            "predicted_execution_time_ms": ack.predicted_execution_time_ms,
            "remaining_send_tx": ack.remaining_send_tx,
            "volume_quota_remaining": ack.volume_quota_remaining,
        }),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// Did this error leave the frame possibly on the wire?
fn ws_error_transmitted(error: &WsOrderError) -> bool {
    !matches!(
        error,
        WsOrderError::NotConnected
            | WsOrderError::Shutdown
            | WsOrderError::SendFailed(_)
            | WsOrderError::Connect(_)
            | WsOrderError::TooManyInFlight { .. }
    )
}

/// Pull the venue's numeric error code out of a message the venue formatted, e.g.
/// `exchange rejected the transaction (23000): Too Many Requests!` or
/// `Lighter error (code 21104): invalid nonce`.
fn venue_code(message: &str) -> Option<i64> {
    let mut digits = String::new();
    for (index, character) in message.char_indices() {
        if character.is_ascii_digit() {
            digits.push(character);
            continue;
        }
        if digits.len() == 5 {
            let code: i64 = digits.parse().ok()?;
            // The digits must be the parenthesised code, not part of prose: judge the text that
            // precedes the digits, not the text including them.
            let start = index - digits.len();
            let before = message[..start].trim_end();
            if before.ends_with('(') || before.ends_with("code") {
                return Some(code);
            }
        }
        digits.clear();
        if index > 200 {
            break;
        }
    }
    if digits.len() == 5 {
        return digits.parse().ok();
    }
    None
}

/// The venue's own words, without the transport wrapper repeating the code.
///
/// The wrapped text reads `exchange rejected the transaction (23000): Too Many
/// Requests!:  Not enough volume quota`, and [`SubmitError::RateLimited`]'s own
/// `Display` already prints the code — so keeping the wrapper yields
/// `rate limited by the venue (23000): exchange rejected the transaction (23000): …`.
/// Callers and log greps want the venue's sentence, so strip the prefix once.
fn venue_detail(text: &str, code: i64) -> &str {
    let marker = format!("({code}):");
    match text.find(&marker) {
        Some(index) => text[index + marker.len()..].trim_start(),
        None => text,
    }
}

/// Codes that mean "the venue is asking you to slow down": nothing was applied.
const VENUE_CODE_RATE_LIMIT: i64 = 23000;

/// Classify a failed order-socket submission.
///
/// The distinction that matters to a caller is "may the venue have executed this?",
/// and it is decided by **what the venue said**, not by whether bytes were written:
///
/// - an error reply (`WsOrderError::Server`) means the venue saw the transaction and
///   refused it, so it did **not** execute — [`SubmitError::Rejected`]. Writing the
///   frame is not evidence of execution, and treating a refusal as
///   [`SubmitError::Ambiguous`] made every post-only cross, margin refusal and price
///   band rejection look like a possible fill on the transport this SDK recommends.
///   A market maker would then reconcile instead of repricing, on every quote.
/// - a rate-limit refusal is its own variant, because the correct response is to
///   back off rather than to reprice ([`SubmitError::RateLimited`]).
/// - a dropped connection after the frame was written
///   ([`WsOrderError::Disconnected`]) is genuinely [`SubmitError::Ambiguous`].
/// - anything that never left the process is [`SubmitError::NotSent`].
fn classify_ws(error: WsOrderError) -> SubmitError {
    let text = error.to_string();
    if let Some(code) = venue_code(&text) {
        if code == VENUE_CODE_RATE_LIMIT {
            return SubmitError::RateLimited {
                code,
                message: venue_detail(&text, code).to_string(),
            };
        }
        // Any other venue code is a refusal the venue itself reported: the
        // transaction was rejected, not applied.
        return SubmitError::Rejected(format!("{}: {}", code, venue_detail(&text, code)));
    }
    match &error {
        // The venue answered. Its answer says no.
        WsOrderError::Server { .. } => SubmitError::Rejected(text),
        // Written, then the socket died: the worst case is real.
        WsOrderError::Disconnected(_) => SubmitError::Ambiguous(text),
        // Provably never transmitted, so a retry cannot duplicate anything.
        other if other.is_retryable() => SubmitError::NotSent(text),
        // A reply that arrived but could not be decoded: the property is unknown, so
        // assume the expensive case.
        _ => {
            if ws_error_transmitted(&error) {
                SubmitError::Ambiguous(text)
            } else {
                SubmitError::NotSent(text)
            }
        }
    }
}

/// How a failed REST submission is classified, from the error's **message shape**.
///
/// Public because it is the crate's single answer to "did the venue refuse it, or do we not
/// know?" and callers that send over their own HTTP path need the same verdict. The rule:
///
/// - a `Lighter error (code N): …` envelope is the venue stating it refused the transaction —
///   [`SubmitError::Rejected`], which did not execute and is safe to resubmit;
/// - anything else that arrived as a body — a proxy 5xx page, a gateway timeout, an HTML error —
///   is [`SubmitError::Ambiguous`]: the request may have been applied and the answer lost.
///
/// That is why the producers of these messages are careful to use `Lighter error (code N)`
/// **only** when the venue itself named a non-200 code on a non-5xx status.
pub fn classify_rest(error: &ApiError) -> SubmitError {
    let text = error.to_string();
    if let Some(code) = venue_code(&text) {
        if code == VENUE_CODE_RATE_LIMIT {
            return SubmitError::RateLimited {
                code,
                message: venue_detail(&text, code).to_string(),
            };
        }
    }
    match error {
        // `ApiError::Api` now covers two very different situations, so the message decides.
        ApiError::Api(message) => {
            // A venue envelope (`Lighter error (code N): …`) is the venue stating it
            // refused the transaction: it did not execute.
            if message.contains("Lighter error (code ") || message.starts_with("Lighter error") {
                return SubmitError::Rejected(error.to_string());
            }
            // Anything else that reached us as a body — a proxy/load-balancer 5xx page,
            // an HTML error, a gateway timeout — is the *opposite*: the request may well
            // have been applied and the answer lost. Treating a 502 as `Rejected` would
            // tell a bot "not executed" about a submission that may be resting.
            SubmitError::Ambiguous(error.to_string())
        }
        // Local validation: nothing was built, let alone sent.
        ApiError::Validation(_) => SubmitError::NotSent(error.to_string()),
        // Transport-level failure: the request may or may not have reached the venue.
        ApiError::Http(_) => SubmitError::Ambiguous(error.to_string()),
        _ => SubmitError::Ambiguous(error.to_string()),
    }
}

#[cfg(test)]
mod ack_tests {
    use super::*;
    use serde_json::json;

    fn ack(raw: Value) -> SubmitAck {
        SubmitAck {
            transport: "rest",
            tx_hash: String::new(),
            raw,
        }
    }

    #[test]
    fn rate_limit_display_states_the_code_once() {
        // The exact live text the venue returned through the WS transport.
        let error = WsOrderError::Server {
            code: "23000".to_string(),
            message: "Too Many Requests!:  Not enough volume quota".to_string(),
        };
        let classified = classify_ws(error);
        let rendered = classified.to_string();
        assert_eq!(
            rendered,
            "rate limited by the venue (23000): Too Many Requests!:  Not enough volume quota",
            "the code must appear once, not once per wrapper: {rendered}"
        );
        assert!(!classified.may_have_executed());
        assert!(classified.safe_to_resubmit());
    }

    #[test]
    fn venue_detail_strips_the_wrapper_and_nothing_else() {
        assert_eq!(
            venue_detail(
                "exchange rejected the transaction (23000): Too Many Requests!",
                23000
            ),
            "Too Many Requests!"
        );
        // A different code in the text must not be mistaken for ours.
        assert_eq!(
            venue_detail(
                "exchange rejected the transaction (21711): invalid expiry",
                23000
            ),
            "exchange rejected the transaction (21711): invalid expiry"
        );
        // Text without a code at all survives untouched.
        assert_eq!(
            venue_detail("connection closed", 23000),
            "connection closed"
        );
    }

    #[test]
    fn quota_is_read_from_the_venue_reply() {
        // The live REST reply shape.
        let reply = ack(json!({
            "code": 200,
            "tx_hash": "abc",
            "predicted_execution_time_ms": 812,
            "volume_quota_remaining": 4999
        }));
        assert_eq!(reply.volume_quota_remaining(), Some(4999));
        assert_eq!(reply.predicted_execution_time_ms(), Some(812));
        assert!(reply.has_quota());
    }

    #[test]
    fn quota_arriving_as_a_string_still_parses() {
        let reply = ack(json!({ "volume_quota_remaining": "0" }));
        assert_eq!(reply.volume_quota_remaining(), Some(0));
        assert!(
            !reply.has_quota(),
            "a reported zero is the last warning before a 23000 refusal"
        );
    }

    #[test]
    fn a_silent_venue_is_not_treated_as_exhausted() {
        let reply = ack(json!({ "code": 200, "tx_hash": "abc" }));
        assert_eq!(reply.volume_quota_remaining(), None);
        assert!(
            reply.has_quota(),
            "a missing field must not stop a submitter that just succeeded"
        );
    }
}

/// Block submission against a loopback venue that enforces the rule the real venue enforces: a nonce
/// is accepted **only** when it is the next one, and a refused frame does not consume it.
///
/// That rule is what makes a mid-block failure lethal — the frames behind it are refused `21104`, and
/// so is every order after that — so a mock that accepted a gap would not have caught this defect.
#[cfg(test)]
mod block_failure_tests {
    use super::*;
    use crate::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
    use crate::tx::CreateOrderTx;
    use futures::{SinkExt, StreamExt};
    use serde_json::json;
    use std::sync::atomic::AtomicI64;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    const DUMMY_KEY: &str =
        "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";
    const ACCOUNT_INDEX: i64 = 692_603;
    const API_KEY_INDEX: u8 = 5;
    const SEED_NONCE: i64 = 1000;

    /// Both halves of one venue: `/nextNonce` for the healing read and the order socket. They share a
    /// single nonce counter, because a real venue has one.
    struct Venue {
        base_url: String,
        ws_url: String,
        venue_next: Arc<AtomicI64>,
        /// Nonces the socket received, in arrival order.
        ws_nonces: Arc<StdMutex<Vec<i64>>>,
        /// Paths the HTTP side served, so a test can prove the healing read happened.
        http_paths: Arc<StdMutex<Vec<String>>>,
        /// Refuse the next submission with a venue code, **without** consuming its nonce (0 = off).
        reject_next: Arc<AtomicI64>,
    }

    async fn start_venue() -> Venue {
        let http = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
        let http_address = http.local_addr().expect("http address");
        let socket = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let socket_address = socket.local_addr().expect("ws address");
        let venue_next = Arc::new(AtomicI64::new(SEED_NONCE));
        let ws_nonces = Arc::new(StdMutex::new(Vec::new()));
        let http_paths = Arc::new(StdMutex::new(Vec::new()));
        let reject_next = Arc::new(AtomicI64::new(0));

        let nonce = venue_next.clone();
        let paths = http_paths.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = http.accept().await else {
                    break;
                };
                let nonce = nonce.clone();
                let paths = paths.clone();
                tokio::spawn(async move {
                    let _ = serve_http(stream, nonce, paths).await;
                });
            }
        });

        let nonce = venue_next.clone();
        let seen = ws_nonces.clone();
        let rejections = reject_next.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = socket.accept().await else {
                    break;
                };
                let nonce = nonce.clone();
                let seen = seen.clone();
                let reject = rejections.clone();
                tokio::spawn(async move { serve_socket(stream, nonce, seen, reject).await });
            }
        });

        Venue {
            base_url: format!("http://{http_address}"),
            ws_url: format!("ws://{socket_address}/stream"),
            venue_next,
            ws_nonces,
            http_paths,
            reject_next,
        }
    }

    /// Serve one keep-alive connection. Only `/api/v1/nextNonce` matters; anything else (the warmup
    /// GET on `/`) just has to answer 200.
    async fn serve_http(
        mut stream: TcpStream,
        venue_next: Arc<AtomicI64>,
        http_paths: Arc<StdMutex<Vec<String>>>,
    ) -> std::io::Result<()> {
        let mut buffer = Vec::new();
        loop {
            let Some((target, _body)) = read_request(&mut stream, &mut buffer).await? else {
                return Ok(());
            };
            // Requests carry query strings; route on the path only.
            let path = target.split('?').next().unwrap_or(&target).to_string();
            http_paths
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(path.clone());
            let response = match path.as_str() {
                "/api/v1/nextNonce" => json!({
                    "code": 200,
                    "nonce": venue_next.load(Ordering::Acquire)
                }),
                _ => json!({ "code": 200 }),
            }
            .to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                response.len()
            );
            stream.write_all(head.as_bytes()).await?;
            stream.write_all(response.as_bytes()).await?;
            stream.flush().await?;
        }
    }

    /// Read one HTTP request, returning `(target, body)`. `None` on a clean EOF.
    async fn read_request(
        stream: &mut TcpStream,
        buffer: &mut Vec<u8>,
    ) -> std::io::Result<Option<(String, String)>> {
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(head_end) = find(buffer, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                let target = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let length = head
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let body_start = head_end + 4;
                while buffer.len() < body_start + length {
                    let read = stream.read(&mut chunk).await?;
                    if read == 0 {
                        return Ok(None);
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                }
                let body =
                    String::from_utf8_lossy(&buffer[body_start..body_start + length]).to_string();
                buffer.drain(..body_start + length);
                return Ok(Some((target, body)));
            }
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Ok(None);
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    /// The order socket: accept a frame only when its nonce is the one the venue is waiting for,
    /// otherwise answer with the refusal the venue really sends.
    async fn serve_socket(
        stream: TcpStream,
        venue_next: Arc<AtomicI64>,
        ws_nonces: Arc<StdMutex<Vec<i64>>>,
        reject_next: Arc<AtomicI64>,
    ) {
        let Ok(mut socket) = accept_async(stream).await else {
            return;
        };
        while let Some(next) = socket.next().await {
            let Ok(message) = next else { return };
            match message {
                Message::Text(text) => {
                    let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    // The client also sends `{"type":"PING"}`; only submissions get a reply.
                    if frame.get("type").and_then(Value::as_str) != Some("jsonapi/sendtx") {
                        continue;
                    }
                    let id = frame["data"]["id"].as_str().unwrap_or_default().to_string();
                    // Never panic here: a panic drops the socket and turns a nonce assertion into a
                    // transport error, hiding what actually went wrong.
                    let reply = match nonce_of(&frame) {
                        // A refusal the venue may send for any reason: it answers, applies nothing,
                        // and does **not** consume the nonce (measured live).
                        Some(nonce) if reject_next.swap(0, Ordering::AcqRel) != 0 => {
                            push(&ws_nonces, nonce);
                            json!({
                                "id": id,
                                "error": { "code": 21711, "message": "invalid expiry" }
                            })
                        }
                        Some(nonce) if nonce == venue_next.load(Ordering::Acquire) => {
                            push(&ws_nonces, nonce);
                            venue_next.fetch_add(1, Ordering::AcqRel);
                            json!({
                                "id": id,
                                "code": 200,
                                "tx_hash": [format!("0x{nonce:x}")],
                                "predicted_execution_time_ms": 1,
                                "remaining_send_tx": 500,
                                "volume_quota_remaining": 4999
                            })
                        }
                        Some(nonce) => {
                            push(&ws_nonces, nonce);
                            json!({
                                "id": id,
                                "error": { "code": 21104, "message": "invalid nonce" }
                            })
                        }
                        None => json!({ "id": id, "code": 400, "message": "unparsable tx_info" }),
                    };
                    if socket.send(Message::Text(reply.to_string())).await.is_err() {
                        return;
                    }
                }
                Message::Close(_) => return,
                _ => {}
            }
        }
    }

    fn push(nonces: &Arc<StdMutex<Vec<i64>>>, nonce: i64) {
        nonces
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(nonce);
    }

    fn observed(nonces: &Arc<StdMutex<Vec<i64>>>) -> Vec<i64> {
        nonces
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Pull the nonce out of the signed `tx_info` the frame carries. Signed payloads are PascalCase;
    /// both spellings are accepted so the test does not depend on which one a tx type renders.
    fn nonce_of(frame: &Value) -> Option<i64> {
        let info = frame.get("data")?.get("tx_info")?;
        info.get("Nonce").or_else(|| info.get("nonce"))?.as_i64()
    }

    /// A good-till-time order needs its own `order_expiry`, ten minutes out, as the venue requires.
    fn order_expiry() -> i64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as i64;
        now + 600_000
    }

    fn order(client_order_index: i64) -> CreateOrderTx {
        CreateOrderTx::new(
            1,
            client_order_index,
            30,
            47_000,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            order_expiry(),
        )
    }

    async fn connect(venue: &Venue) -> Session {
        Session::connect(SessionConfig {
            base_url: venue.base_url.clone(),
            ws_url: Some(venue.ws_url.clone()),
            private_key_hex: DUMMY_KEY.to_string(),
            account_index: ACCOUNT_INDEX,
            api_key_index: API_KEY_INDEX,
            chain_id: CHAIN_ID_MAINNET,
            max_in_flight: 8,
            prewarm_connections: 0,
        })
        .await
        .expect("the session connects to the loopback venue")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_mid_block_failure_stops_the_block_and_heals_the_nonce_stream() {
        // The venue's nonce never skips, so a frame refused in the middle of a block is a permanent
        // hole unless the SDK stops and re-reads: the frames behind it would be numbered past a value
        // the venue never consumed. Frame 1 below is refused by local validation inside the signer,
        // so nothing of it reaches the wire — exactly the case that used to look harmless while it
        // silently poisoned every order after it.
        let venue = start_venue().await;
        let session = connect(&venue).await;
        assert_eq!(
            session.nonces().peek(),
            Some(SEED_NONCE),
            "priming must not consume a nonce"
        );

        let mut block = vec![order(1), order(2), order(3), order(4)];
        block[1].base_amount = 0; // refused locally: zero size is not a valid order

        let outcomes = session.submit_many(&mut block).await;
        assert_eq!(outcomes.len(), 4, "one outcome per input frame");
        assert!(
            outcomes[0].is_ok(),
            "the prefix was written and acknowledged: {:?}",
            outcomes[0].as_ref().err().map(ToString::to_string)
        );

        let failure = outcomes[1]
            .as_ref()
            .expect_err("the locally refused frame must not be acknowledged");
        assert!(
            matches!(failure, SubmitError::NotSent(_)),
            "a frame that never reached the wire is NotSent, not transmitted: {failure}"
        );
        assert!(!failure.may_have_executed());
        assert!(failure.safe_to_resubmit());

        // (a) The tail must not be submitted after the failure. Before the fix these two were written
        // with the nonces reserved after the failure, and the venue refused them `21104`.
        for index in [2, 3] {
            match &outcomes[index] {
                Err(error) => {
                    assert!(
                        matches!(error, SubmitError::NotSent(_)),
                        "frame {index} was never written, so it must not be reported as \
                         transmitted: {error}"
                    );
                    assert!(error.safe_to_resubmit());
                }
                Ok(ack) => panic!("frame {index} must not have reached the socket: {ack:?}"),
            }
        }
        assert_eq!(
            observed(&venue.ws_nonces),
            vec![SEED_NONCE],
            "only the prefix may have been written; the rest of the block was abandoned"
        );

        // (b) The next submission must use the nonce the venue is actually waiting for. The mock
        // refuses anything else with `21104`, so a gap fails here instead of in production.
        let mut after = order(5);
        session
            .submit(&mut after)
            .await
            .expect("the session heals the nonce stream on its own");
        assert_eq!(
            observed(&venue.ws_nonces),
            vec![SEED_NONCE, SEED_NONCE + 1],
            "the abandoned tail must not leave a hole in the sequence"
        );
        let venue_next = venue.venue_next.load(Ordering::Acquire);
        assert_eq!(venue_next, SEED_NONCE + 2);
        assert_eq!(
            session.nonces().peek(),
            Some(venue_next),
            "the SDK's next nonce and the venue's must agree after the failure"
        );
        assert!(
            venue
                .http_paths
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .filter(|path| *path == "/api/v1/nextNonce")
                .count()
                >= 2,
            "the connect-time prime plus a healing re-read were both expected"
        );
    }

    #[test]
    fn a_gateway_error_body_is_ambiguous_not_rejected() {
        // `send_guarded` now surfaces body-bearing failures as `ApiError::Api`. A 5xx page
        // from a proxy means the submission may have been applied and the answer lost, so
        // classifying it as `Rejected` ("did not execute") would be the dangerous direction.
        let gateway = classify_rest(&ApiError::Api(
            "HTTP 502 Bad Gateway: <html>bad gateway</html>".to_string(),
        ));
        assert!(
            matches!(gateway, SubmitError::Ambiguous(_)),
            "got {gateway:?}"
        );
        assert!(gateway.may_have_executed());
        assert!(!gateway.safe_to_resubmit());

        // A venue envelope is still a refusal.
        let refused = classify_rest(&ApiError::Api(
            "Lighter error (code 21706): invalid order base or quote amount".to_string(),
        ));
        assert!(
            matches!(refused, SubmitError::Rejected(_)),
            "got {refused:?}"
        );
        assert!(!refused.may_have_executed());

        // And the quota code keeps its own variant so callers back off instead of repricing.
        let quota = classify_rest(&ApiError::Api(
            "Lighter error (code 23000): Too Many Requests!:  Not enough volume quota".to_string(),
        ));
        assert!(
            matches!(quota, SubmitError::RateLimited { code: 23000, .. }),
            "got {quota:?}"
        );
        assert!(quota.safe_to_resubmit());
    }

    #[test]
    fn a_venue_refusal_on_the_order_socket_is_rejected_not_ambiguous() {
        // The failure that mattered: every venue refusal on the recommended transport was
        // classified `Ambiguous`, so `may_have_executed()` was true for a post-only cross, a
        // margin refusal and a price-band rejection. A correct market maker then reconciles
        // instead of repricing — on every quote.
        let refusal = classify_ws(WsOrderError::Server {
            code: "21711".to_string(),
            message: "invalid expiry".to_string(),
        });
        assert!(
            matches!(refusal, SubmitError::Rejected(_)),
            "a venue error reply is a refusal, got {refusal:?}"
        );
        assert!(!refusal.may_have_executed());
        assert!(refusal.safe_to_resubmit());
        assert!(
            refusal.leaves_stream_suspect(),
            "a refusal does not consume the venue's nonce, so the stream must be re-read"
        );

        // A quota refusal keeps its own variant so the caller backs off instead of repricing.
        let quota = classify_ws(WsOrderError::Server {
            code: "23000".to_string(),
            message: "exchange rejected the transaction (23000): Too Many Requests!".to_string(),
        });
        assert!(
            matches!(quota, SubmitError::RateLimited { code: 23000, .. }),
            "got {quota:?}"
        );

        // A socket that died after the frame was written is the genuinely ambiguous case.
        let dropped = classify_ws(WsOrderError::Disconnected("reset by peer".to_string()));
        assert!(
            matches!(dropped, SubmitError::Ambiguous(_)),
            "got {dropped:?}"
        );
        assert!(dropped.may_have_executed());

        // Never transmitted: a retry cannot duplicate.
        let unsent = classify_ws(WsOrderError::NotConnected);
        assert!(matches!(unsent, SubmitError::NotSent(_)), "got {unsent:?}");
        assert!(unsent.safe_to_resubmit());
        assert!(!unsent.leaves_stream_suspect());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_rejection_inside_a_block_resyncs_before_the_next_order() {
        // The other half of the rule: a frame the venue *answered* and refused has been transmitted,
        // and the nonce is therefore spent locally while the venue's own never moved. The block's
        // remaining nonces were already reserved and cannot be given back, so the stream has to be
        // re-read before the next order — otherwise every later order is numbered past a nonce the
        // venue still expects, and fails `21104` from then on.
        let venue = start_venue().await;
        let session = connect(&venue).await;

        venue.reject_next.store(1, Ordering::Release);
        let mut block = vec![order(1), order(2)];
        let outcomes = session.submit_many(&mut block).await;
        let refusal = outcomes[0].as_ref().expect_err("the venue refused frame 0");
        assert!(
            refusal.to_string().contains("21711"),
            "the venue's code must survive classification: {refusal}"
        );
        // The variant matters more than the string: a venue refusal is the venue
        // stating it did not execute the transaction, so the caller must not be told
        // to reconcile. Asserting only the text let this be `Ambiguous` for months.
        assert!(
            matches!(refusal, SubmitError::Rejected(_)),
            "a venue refusal must classify as Rejected, got {refusal:?}"
        );
        assert!(
            !refusal.may_have_executed(),
            "the venue said no; reporting 'may have executed' costs a reconciliation on every              refused quote"
        );
        assert!(
            refusal.safe_to_resubmit(),
            "a refused transaction can be corrected and resubmitted"
        );
        match &outcomes[1] {
            Err(error) => assert!(
                !matches!(error, SubmitError::NotSent(_)),
                "frame 1 was written, so it must not be reported as never transmitted: {error}"
            ),
            Ok(ack) => {
                panic!("frame 1's nonce is ahead of the venue's, so it cannot be accepted: {ack:?}")
            }
        }

        // No manual resync: the next order is the one that has to notice.
        let mut after = order(3);
        session
            .submit(&mut after)
            .await
            .expect("the session re-reads the nonce stream before allocating");
        assert_eq!(
            observed(&venue.ws_nonces),
            vec![SEED_NONCE, SEED_NONCE + 1, SEED_NONCE],
            "the refused nonce must be reused, not skipped"
        );
        let venue_next = venue.venue_next.load(Ordering::Acquire);
        assert_eq!(venue_next, SEED_NONCE + 1);
        assert_eq!(session.nonces().peek(), Some(venue_next));
    }
}
