//! WebSocket order-submission transport for the Lighter exchange.
//!
//! [`WsOrderClient`] holds a long-lived socket and submits *already signed*
//! transactions as `jsonapi/sendtx` / `jsonapi/sendtxbatch` frames, correlating
//! each reply with the client-generated `id` it sent. It owns no keys and does
//! no signing: compose it with `SignerClient` and pass the signed `tx_info`
//! object in.
//!
//! # Never resubmit a tx that may already have executed
//!
//! This transport **never retries a submission**, and that is the single most
//! important property of the module.
//!
//! Once a frame has been handed to the socket, a dropped connection or a missed
//! reply leaves the outcome genuinely unknown: the exchange may have enqueued
//! the transaction and died before answering. Those cases surface as
//! [`WsOrderError::Timeout`] and [`WsOrderError::Disconnected`], and both report
//! `true` from [`WsOrderError::may_have_executed`]. Retrying such a submission —
//! or "falling back to REST with a fresh nonce", which is the tempting and wrong
//! fix — can double-fill the order, because a fresh nonce does not cancel the
//! original.
//!
//! Reconcile instead: look the transaction up by hash, or compare nonces and
//! open orders, and only resubmit once the original is known not to exist.
//! [`WsOrderError::is_retryable`] is the narrow promise that the frame was
//! *provably never transmitted*, so resubmitting cannot duplicate anything.
//!
//! # Usage
//!
//! ```no_run
//! # use api_client::ws_order_client::{WsOrderClient, WsOrderSettings};
//! # use std::time::Duration;
//! # async fn run(tx_info: serde_json::Value) -> Result<(), Box<dyn std::error::Error>> {
//! let client = WsOrderSettings::default()
//!     .with_timeout(Duration::from_secs(5))
//!     .connect_resilient("wss://mainnet.zklighter.elliot.ai/stream")
//!     .await?;
//!
//! let ack = client.send_tx(14, tx_info).await?;
//! println!("accepted: {:?}", ack.tx_hash);
//! # Ok(())
//! # }
//! ```
//!
//! # Wire format (verified against live mainnet)
//!
//! A single transaction is one object, with `tx_info` as a **parsed object**:
//!
//! ```text
//! {"type":"jsonapi/sendtx","data":{"id":"<id>","tx_type":14,"tx_info":{ ...parsed object... }}}
//! ```
//!
//! A batch sends **both fields as JSON strings**, and every element of `tx_infos`
//! is *itself* a JSON string of the signed transaction. The double encoding is
//! the contract, not a slip:
//!
//! ```text
//! {"type":"jsonapi/sendtxbatch","data":{
//!   "id":"<id>",
//!   "tx_types":"[14,14]",
//!   "tx_infos":"[\"{\\\"AccountIndex\\\":692603,...}\",\"{\\\"AccountIndex\\\":692603,...}\"]"
//! }}
//! ```
//!
//! i.e. `tx_types = serde_json::to_string(&[14u8, 14u8])` and `tx_infos` is a
//! JSON string holding an array of JSON strings — exactly how REST encodes one
//! `tx_info` per field. Both mistakes were confirmed live: arrays for
//! `tx_types`/`tx_infos` draw
//! `{"error":{"code":30007,"message":"Invalid Data:  'tx_types' field not found"}}`,
//! and a string `tx_types` with objects in `tx_infos` draws
//! `{"error":{"code":21501,"message":"invalid tx info"}}`.
//!
//! The `id` lives inside `data` (not on the envelope). Replies echo it at the
//! top level:
//!
//! ```text
//! single ok : {"code":200,"id":"..","predicted_execution_time_ms":1796318742512,
//!              "remaining_send_tx":4999,"tx_hash":"5c8845cc..","type":"jsonapi/sendtx"}
//! single err: {"error":{"code":21104,"message":"invalid nonce"},"id":".."}
//! batch  ok : {"code":200,"id":"..","predicted_execution_time_ms":1796318862115,
//!              "remaining_send_tx":4999,"tx_hash":["ce5f1b..","52f1bf.."],
//!              "type":"jsonapi/sendtxbatch","volume_quota_remaining":1148}
//! batch  err: {"error":{"code":21501,"message":"invalid tx info"},"id":".."}
//! ```
//!
//! Two consequences, both of which this module used to get wrong:
//!
//! * **A batch gets exactly ONE reply**, and its `tx_hash` is an **array in
//!   input order**. Waiting for one reply per transaction hung on a batch the
//!   exchange had already accepted, and re-deriving the order from nonces was
//!   solving a problem the wire format had already solved.
//! * **A rejection must never decode as success.** `tx_hash` is a string for a
//!   single transaction and an array for a batch, and a rejection carries
//!   `error` with *no* `code` and *no* `tx_hash` — so a tolerant, all-defaults
//!   decode turned `invalid nonce` into an empty "acceptance". [`WsTxAck`] is
//!   therefore only built after the reply has been classified as an
//!   acknowledgement.
//!
//! Replies must echo that `id` (at the top level or inside `data`); anything that
//! does not match an in-flight request is ignored, so a reply that arrives
//! without an id is reported as a timeout rather than guessed at.
//! [`WsOrderClient::send_tx`] rejects a string `tx_info` rather than quietly
//! sending something the server cannot read.

use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot, watch, Semaphore};
use tokio::time::Instant;
use tokio_tungstenite::{connect_async, tungstenite::Message};

/// Maximum number of transactions the exchange accepts in one batch.
pub const MAX_BATCH_TXS: usize = 50;

/// Default per-request reply timeout.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Default cap on concurrent in-flight submissions.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 256;

/// Default interval between keepalive `PING` frames.
pub const DEFAULT_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// Default deadline for inbound frames before the socket is treated as dead.
pub const DEFAULT_READ_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

/// How long a socket must stay up before the reconnect budget is considered
/// healthy again (same rule as [`crate::websocket`]).
const HEALTHY_UPTIME: Duration = Duration::from_secs(1);

/// Deadline for the initial connection handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Stands in for "no read-idle deadline" (see [`WsOrderPolicy::read_idle_timeout`]).
const NO_READ_IDLE: Duration = Duration::from_secs(1_000_000_000);

// ─────────────────────────────────────────────────────────────────────────
// Errors
// ─────────────────────────────────────────────────────────────────────────

/// Failure modes of a WebSocket order submission.
///
/// # Safety rule
///
/// **Never resubmit a transaction that may have been accepted.** Check
/// [`WsOrderError::may_have_executed`] before deciding; if it returns `true`,
/// reconcile via transaction lookup instead of resending. Only
/// [`WsOrderError::is_retryable`] errors are provably safe to resend, because
/// the frame never reached the exchange.
///
/// Variants fall into three retry classes:
///
/// 1. *Never transmitted* — [`WsOrderError::NotConnected`],
///    [`WsOrderError::SendFailed`], [`WsOrderError::Shutdown`],
///    [`WsOrderError::TooManyInFlight`], [`WsOrderError::InvalidBatchSize`],
///    [`WsOrderError::InvalidTxInfo`], [`WsOrderError::Encode`] and
///    [`WsOrderError::Connect`]. Resubmitting is safe; `is_retryable()` is
///    `true` for all of them.
/// 2. *Transmitted, no reply* — [`WsOrderError::Timeout`]. The submission may
///    or may not have executed.
/// 3. *Transmitted, connection lost* — [`WsOrderError::Disconnected`]. Same
///    ambiguity as class 2.
///
/// [`WsOrderError::UnexpectedReply`] means a reply arrived but could not be read
/// as an acknowledgement — that is ambiguous, so it reports
/// `may_have_executed() == true` as well.
///
/// [`WsOrderError::Server`] is the fourth case: a **definitive rejection**. The
/// exchange answered that it did not accept the transaction, so it reports
/// `may_have_executed() == false`. The reasoning, and the residual risk that
/// would invalidate it, are documented on
/// [`WsOrderError::may_have_executed`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum WsOrderError {
    /// The initial connection could not be established. Nothing was sent.
    #[error("failed to open the websocket: {0}")]
    Connect(String),

    /// No live socket to submit on (never connected, or the socket is gone).
    /// The transaction was never transmitted.
    #[error(
        "websocket is not connected; the transaction was never transmitted and is safe to resubmit"
    )]
    NotConnected,

    /// [`WsOrderClient::shutdown`] was called; this client will never transmit
    /// again. The transaction was never transmitted — use a new client.
    #[error("websocket client was shut down; the transaction was never transmitted")]
    Shutdown,

    /// Writing the frame failed, so it never reached the wire. Safe to resubmit.
    #[error("could not write the transaction frame ({0}); it was never transmitted and is safe to resubmit")]
    SendFailed(String),

    /// No reply arrived within the per-request timeout. **The transaction was
    /// transmitted and may have executed** — reconcile before resubmitting.
    #[error(
        "no reply to {id} within {timeout:?}; the transaction was transmitted and may have \
         executed — reconcile via transaction lookup before resubmitting"
    )]
    Timeout {
        /// Correlation id of the unanswered request.
        id: String,
        /// The per-request timeout that elapsed.
        timeout: Duration,
    },

    /// The socket dropped after the frame was transmitted. **The transaction
    /// may have executed** — reconcile before resubmitting.
    #[error(
        "websocket dropped after the transaction was transmitted ({0}); it may have \
         executed — reconcile via transaction lookup before resubmitting"
    )]
    Disconnected(String),

    /// The exchange replied that it refused this transaction, so it did not
    /// execute it.
    ///
    /// Produced for both verified rejection shapes: a bare
    /// `{"error":{"code":21104,"message":"invalid nonce"},"id":".."}` (note:
    /// no `code`, no `tx_hash`) and any reply whose `code` is present and not
    /// `200`.
    #[error("exchange rejected the transaction ({code}): {message}")]
    Server {
        /// Error code reported by the exchange as a decimal string, or
        /// `UNKNOWN` when the reply named none.
        code: String,
        /// Human-readable error message.
        message: String,
    },

    /// A reply arrived but could not be decoded as a transaction. The
    /// submission may have executed, so treat it as ambiguous.
    #[error(
        "could not decode the reply ({0}); the transaction may have executed — reconcile via \
         transaction lookup before resubmitting"
    )]
    UnexpectedReply(String),

    /// Too many requests are already in flight. Nothing was sent.
    #[error("too many requests in flight (max {max}); the transaction was never transmitted")]
    TooManyInFlight {
        /// The configured in-flight cap.
        max: usize,
    },

    /// A batch must contain `1..=50` transactions. Nothing was sent.
    #[error("a batch must contain 1..={max} transactions, got {got}; nothing was transmitted")]
    InvalidBatchSize {
        /// The number of transactions that were supplied.
        got: usize,
        /// The maximum the exchange accepts.
        max: usize,
    },

    /// `tx_info` was not a JSON object. Nothing was sent.
    #[error(
        "tx_info must be a parsed JSON object, got {0}; the websocket endpoint does not accept \
         the REST string form, and nothing was transmitted"
    )]
    InvalidTxInfo(&'static str),

    /// The request frame could not be serialised. Nothing was sent.
    #[error("could not encode the request frame ({0}); nothing was transmitted")]
    Encode(String),

    /// Invalid client configuration.
    #[error("invalid configuration: {0}")]
    Config(String),
}

impl WsOrderError {
    /// `true` only when the submission was **provably never transmitted**, so
    /// resubmitting it cannot create a duplicate fill.
    ///
    /// Returns `false` for [`WsOrderError::Timeout`],
    /// [`WsOrderError::Disconnected`] and [`WsOrderError::UnexpectedReply`]:
    /// those may already have executed. It also returns `false` for
    /// [`WsOrderError::Server`], which is a definitive rejection rather than a
    /// transport failure — see [`WsOrderError::may_have_executed`] for the
    /// question that decides whether a resend is safe.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Connect(_)
                | Self::NotConnected
                | Self::Shutdown
                | Self::SendFailed(_)
                | Self::TooManyInFlight { .. }
                | Self::InvalidBatchSize { .. }
                | Self::InvalidTxInfo(_)
                | Self::Encode(_)
                | Self::Config(_)
        )
    }

    /// `true` when the exchange may be holding the transaction.
    ///
    /// Use this to decide whether a retry is safe: when it returns `true`, the
    /// only safe recovery is reconciliation (transaction lookup by hash, nonce
    /// or open orders), never a blind resend.
    ///
    /// # Why a [`Server`](Self::Server) rejection reports `false`
    ///
    /// A rejection is something the exchange said *about* the transaction: the
    /// verified shapes (`{"error":{"code":21104,"message":"invalid nonce"}}`,
    /// or a non-200 `code`) are produced while the request is being validated
    /// and never carry a `tx_hash`. So the exchange is stating it did not accept
    /// the frame — and there would be no hash to reconcile against even if we
    /// wanted to. Reporting `true` here would make every wrong-nonce retry
    /// demand a reconciliation it cannot perform.
    ///
    /// The residual risk is stated rather than hidden: this answer would be
    /// wrong for a *partial* failure (a batch where some transactions land and
    /// the reply is still an error). The evidence says that shape does not
    /// exist — one reply per batch, carrying either N hashes or none — and if it
    /// ever appears it needs its own variant rather than being squeezed into
    /// [`Server`](Self::Server). Nothing is auto-resent on this branch either
    /// way: [`is_retryable`](Self::is_retryable) is `false` for a rejection, so
    /// a caller must make a fresh decision instead of replaying an unknown
    /// submission.
    pub fn may_have_executed(&self) -> bool {
        matches!(
            self,
            Self::Timeout { .. } | Self::Disconnected(_) | Self::UnexpectedReply(_)
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Transactions
// ─────────────────────────────────────────────────────────────────────────

/// The exchange's acknowledgement of one submitted frame.
///
/// This — **not** [`LighterWsTransaction`] — is what a `jsonapi/sendtx` or
/// `jsonapi/sendtxbatch` reply contains. The shape is verified against live
/// mainnet: `code` and `id` are always there, `tx_hash` is a **string** for a
/// single transaction and an **array in input order** for a batch, and the two
/// quota fields appear when the account has quota to report. A rejected
/// submission never becomes a `WsTxAck`: `{"error":{..}}` is turned into
/// [`WsOrderError::Server`] first, and a reply with neither `code` nor `error`
/// is [`WsOrderError::UnexpectedReply`].
///
/// The hash count is *not* validated here, because the expected count belongs to
/// the caller: [`WsOrderClient::send_tx`] requires exactly one and
/// [`WsOrderClient::send_batch`] requires one per submitted transaction.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WsTxAck {
    /// The correlation id the server echoed back.
    #[serde(default)]
    pub id: Option<String>,
    /// Confirmed transaction hash(es), in the order the transactions were
    /// submitted. One entry for `jsonapi/sendtx`; one per transaction for
    /// `jsonapi/sendtxbatch`.
    ///
    /// Accepted as either a JSON string or a JSON array, because the server uses
    /// the string form for a single transaction and the array form for a batch.
    #[serde(default, deserialize_with = "de_hash_list")]
    pub tx_hash: Vec<String>,
    /// `predicted_execution_time_ms` exactly as the server sends it: a
    /// **millisecond Unix epoch timestamp** (e.g. `1796318742512`), not a
    /// duration and not an offset. Comparing it against a clock is meaningful;
    /// subtracting `now` from it yields "milliseconds in the future", and
    /// subtracting two of them yields a delta. Nothing here interprets it.
    #[serde(default)]
    pub predicted_execution_time_ms: Option<i64>,
    /// Send-transaction quota the server reports as remaining
    /// (`remaining_send_tx`).
    #[serde(default)]
    pub remaining_send_tx: Option<i64>,
    /// `volume_quota_remaining`, reported on batch acknowledgements when the
    /// account has a volume quota.
    #[serde(default)]
    pub volume_quota_remaining: Option<i64>,
}

impl WsTxAck {
    /// Classify a correlated reply and decode it into an acknowledgement.
    ///
    /// Three outcomes, in this order:
    ///
    /// 1. `error` present (non-null) → [`WsOrderError::Server`], whatever else
    ///    the frame says. This is the shape a rejection actually takes:
    ///    `{"error":{"code":21104,"message":"invalid nonce"},"id":".."}`,
    ///    with no `code` and no `tx_hash`.
    /// 2. `code` present and not `200` → [`WsOrderError::Server`].
    /// 3. neither `code` nor `error` → [`WsOrderError::UnexpectedReply`]: a
    ///    frame that cannot be classified is not an acceptance, even though a
    ///    tolerant decode of it would "succeed" with every field defaulted.
    ///
    /// Only after that is the frame deserialised, so a rejection can never be
    /// reported as an empty success.
    pub fn from_reply(value: Value) -> Result<Self, WsOrderError> {
        if let Some(rejection) = server_rejection(&value) {
            return Err(rejection);
        }
        if value.get("code").filter(|code| !code.is_null()).is_none() {
            return Err(WsOrderError::UnexpectedReply(format!(
                "the reply carried neither `code` nor `error`, so it cannot be read as an \
                 acknowledgement: {value}"
            )));
        }
        serde_json::from_value(value).map_err(|error| {
            WsOrderError::UnexpectedReply(format!(
                "the acknowledgement could not be decoded ({error})"
            ))
        })
    }

    /// `true` when the acknowledgement confirms at least one transaction.
    pub fn has_hashes(&self) -> bool {
        !self.tx_hash.is_empty()
    }
}

/// A transaction as reported by the exchange's account and transaction feeds.
///
/// This is **not** the shape of a `sendtx`/`sendtxbatch` reply — use [`WsTxAck`]
/// for that. It models the transaction objects the account feeds carry (as REST
/// `sendTxBatch` responses do), and is kept because it is part of the crate's
/// public surface.
///
/// Deserialisation is deliberately tolerant: unknown fields are kept in
/// [`LighterWsTransaction::extra`], missing fields default, and numbers may
/// arrive as JSON numbers or numeric strings. The exchange adds fields over
/// time, and a stricter type would turn a successful order into a decode error.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LighterWsTransaction {
    /// Transaction hash.
    #[serde(default, deserialize_with = "de_string")]
    pub hash: String,
    /// Transaction type (`14` = create order, `15` = cancel order, ...).
    #[serde(default, rename = "type", deserialize_with = "de_u8")]
    pub tx_type: u8,
    /// Raw `info` payload, as sent by the server.
    #[serde(default, deserialize_with = "de_string")]
    pub info: String,
    /// Raw `event_info` payload, as sent by the server.
    #[serde(default, deserialize_with = "de_string")]
    pub event_info: String,
    /// Transaction status as reported by the server.
    #[serde(default, deserialize_with = "de_u8")]
    pub status: u8,
    /// Position of the transaction within its block.
    #[serde(default, deserialize_with = "de_i64")]
    pub transaction_index: i64,
    /// L1 address of the signing account.
    #[serde(default, deserialize_with = "de_string")]
    pub l1_address: String,
    /// Account index.
    #[serde(default, deserialize_with = "de_i64")]
    pub account_index: i64,
    /// Nonce used by the transaction.
    #[serde(default, deserialize_with = "de_i64")]
    pub nonce: i64,
    /// Expiry timestamp carried by the transaction.
    #[serde(default, deserialize_with = "de_i64")]
    pub expire_at: i64,
    /// Block height the transaction landed in.
    #[serde(default, deserialize_with = "de_i64")]
    pub block_height: i64,
    /// Timestamp at which the transaction was queued.
    #[serde(default, deserialize_with = "de_i64")]
    pub queued_at: i64,
    /// Timestamp at which the transaction was executed.
    #[serde(default, deserialize_with = "de_i64")]
    pub executed_at: i64,
    /// Sequence index within the block.
    #[serde(default, deserialize_with = "de_i64")]
    pub sequence_index: i64,
    /// Parent transaction hash, when the server reports one.
    #[serde(default, deserialize_with = "de_string")]
    pub parent_hash: String,
    /// Fields this struct does not model yet, preserved for forward
    /// compatibility.
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

impl LighterWsTransaction {
    /// `true` if the server reported a transaction hash, i.e. this is a real
    /// transaction object rather than an empty default.
    pub fn has_hash(&self) -> bool {
        !self.hash.is_empty()
    }
}

fn de_u8<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(u8::try_from(coerce_i64(&value).unwrap_or(0)).unwrap_or(0))
}

fn de_i64<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(coerce_i64(&value).unwrap_or(0))
}

fn de_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(coerce_string(&Value::deserialize(deserializer)?).unwrap_or_default())
}

/// Accept `tx_hash` as a single string or as an array of strings.
///
/// Both forms occur: a `jsonapi/sendtx` reply sends a string, a
/// `jsonapi/sendtxbatch` reply sends an array. Absent or `null` yields an empty
/// vec, which the callers turn into [`WsOrderError::UnexpectedReply`] rather than
/// an acceptance.
fn de_hash_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::Null => Vec::new(),
        Value::String(text) => vec![text],
        Value::Array(items) => items.iter().filter_map(coerce_string).collect(),
        other => vec![other.to_string()],
    })
}

fn coerce_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|f| f as i64)),
        _ => None,
    }
}

fn coerce_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Configuration
// ─────────────────────────────────────────────────────────────────────────

/// Connection policy, matching the resilience rules already used by
/// [`crate::websocket::ReconnectPolicy`].
#[derive(Debug, Clone, Copy)]
pub struct WsOrderPolicy {
    /// Maximum consecutive reconnect attempts (`None` = retry forever).
    pub max_reconnect_attempts: Option<u32>,
    /// Delay before the first reconnect attempt; doubles per attempt.
    pub base_reconnect_delay: Duration,
    /// Cap on the backoff delay.
    pub max_reconnect_delay: Duration,
    /// Deadline for inbound frames before the socket is treated as dead.
    ///
    /// A TCP connection can die without a FIN reaching us, and a wedged socket
    /// that reports no error is the worst failure mode for an order path. Any
    /// inbound frame (including a `PONG`) resets the deadline, so it must be
    /// comfortably longer than [`WsOrderPolicy::keepalive_interval`].
    /// `None` disables the check.
    pub read_idle_timeout: Option<Duration>,
    /// Interval between keepalive `PING` frames.
    pub keepalive_interval: Duration,
}

impl Default for WsOrderPolicy {
    fn default() -> Self {
        Self {
            max_reconnect_attempts: Some(10),
            base_reconnect_delay: Duration::from_millis(500),
            max_reconnect_delay: Duration::from_secs(30),
            read_idle_timeout: Some(DEFAULT_READ_IDLE_TIMEOUT),
            keepalive_interval: DEFAULT_KEEPALIVE_INTERVAL,
        }
    }
}

/// Pre-connection configuration for [`WsOrderClient`].
///
/// These values are applied when the first socket is opened, so they must be
/// set before connecting — which is why this is a separate builder rather than
/// a method on the connected client.
#[derive(Debug, Clone)]
pub struct WsOrderSettings {
    policy: WsOrderPolicy,
    request_timeout: Duration,
    max_in_flight: usize,
}

impl Default for WsOrderSettings {
    fn default() -> Self {
        Self {
            policy: WsOrderPolicy::default(),
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
        }
    }
}

impl WsOrderSettings {
    /// Default settings: 10s reply timeout, 256 in-flight requests, default
    /// [`WsOrderPolicy`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the connection policy (reconnect budget, keepalive, read-idle).
    pub fn with_policy(mut self, policy: WsOrderPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Set the per-request reply timeout (default 10s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Set the maximum number of concurrent in-flight submissions (default 256).
    pub fn with_max_in_flight(mut self, max: usize) -> Self {
        self.max_in_flight = max;
        self
    }

    /// Connect a single-shot client. The socket is opened before this returns.
    pub async fn connect(self, url: impl Into<String>) -> Result<WsOrderClient, WsOrderError> {
        WsOrderClient::open(self, url.into(), false).await
    }

    /// Connect a client that reconnects in the background. The initial
    /// connection is attempted before this returns, so a bad URL fails fast.
    pub async fn connect_resilient(
        self,
        url: impl Into<String>,
    ) -> Result<WsOrderClient, WsOrderError> {
        WsOrderClient::open(self, url.into(), true).await
    }
}

#[derive(Clone)]
struct Options {
    request_timeout: Duration,
    max_in_flight: usize,
    in_flight: Arc<Semaphore>,
}

// ─────────────────────────────────────────────────────────────────────────
// Shared state
// ─────────────────────────────────────────────────────────────────────────

type Reply = Result<Value, WsOrderError>;

/// A frame queued for the socket writer, carrying the id it answers so the
/// writer can mark it as transmitted.
struct Outbound {
    id: String,
    text: String,
}

struct Pending {
    replies: mpsc::UnboundedSender<Reply>,
    /// Set once the frame was fully written to the socket. This is what
    /// separates "never transmitted" from "outcome unknown" when the socket
    /// dies.
    written: bool,
}

enum SocketOutcome {
    ConnectFailed(String),
    Closed(String),
}

struct Conn {
    url: String,
    outbound: StdMutex<Option<mpsc::UnboundedSender<Outbound>>>,
    pending: Arc<StdMutex<HashMap<String, Pending>>>,
    connected: AtomicBool,
    shutdown: AtomicBool,
    next_id: AtomicU64,
    policy: watch::Sender<WsOrderPolicy>,
}

impl Conn {
    fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    fn policy(&self) -> WsOrderPolicy {
        *self.policy.borrow()
    }

    fn sender(&self) -> Result<mpsc::UnboundedSender<Outbound>, WsOrderError> {
        if self.is_shutdown() {
            return Err(WsOrderError::Shutdown);
        }
        lock(&self.outbound)
            .clone()
            .ok_or(WsOrderError::NotConnected)
    }

    fn pending_handle(&self) -> Arc<StdMutex<HashMap<String, Pending>>> {
        self.pending.clone()
    }

    fn next_request_id(&self) -> String {
        let sequence = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        format!("tx_{}_{sequence}", now_millis())
    }

    fn mark_written(&self, id: &str) {
        if let Some(entry) = lock(&self.pending).get_mut(id) {
            entry.written = true;
        }
    }

    fn fail_one(&self, id: &str, error: WsOrderError) {
        let mut pending = lock(&self.pending);
        if let Some(entry) = pending.remove(id) {
            let _ = entry.replies.send(Err(error));
        }
    }

    /// Fail every in-flight request. Requests whose frame reached the wire are
    /// reported as [`WsOrderError::Disconnected`]; the rest were provably never
    /// transmitted.
    fn fail_all_pending(&self, reason: &str) {
        let mut pending = lock(&self.pending);
        for (_, entry) in pending.drain() {
            let error = if entry.written {
                WsOrderError::Disconnected(reason.to_string())
            } else {
                WsOrderError::SendFailed(format!(
                    "socket closed before the frame was written ({reason})"
                ))
            };
            let _ = entry.replies.send(Err(error));
        }
    }

    /// Route one inbound frame to the request it answers.
    ///
    /// Anything that is not a reply to a pending request — market data,
    /// subscription acks, keepalive frames, replies to other clients' requests,
    /// or a reply that arrived after its request timed out — is ignored, so it
    /// cannot corrupt correlation.
    fn dispatch(&self, text: &str) {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if let Some(kind) = value.get("type").and_then(Value::as_str) {
            if kind.eq_ignore_ascii_case("ping") || kind.eq_ignore_ascii_case("pong") {
                return;
            }
        }

        let mut pending = lock(&self.pending);
        // Only a reply carrying the id of a request this client is still
        // waiting for is a reply to this client. Guessing — "exactly one
        // request is pending, so this must be it" — is deliberately not done:
        // attributing another trader's transaction (or a stale reply) to a
        // caller would hand it the wrong hash, and the hash is what
        // reconciliation depends on. A missing echo costs a timeout, which is
        // reported honestly as outcome-unknown; a wrong echo would be a silent
        // lie about which transaction to reconcile.
        let Some(id) = correlation_id(&value).filter(|id| pending.contains_key(id)) else {
            return;
        };
        let Some(sender) = pending.get(&id).map(|entry| entry.replies.clone()) else {
            return;
        };

        match server_rejection(&value) {
            Some(error) => {
                let _ = sender.send(Err(error));
                pending.remove(&id);
            }
            None => {
                let _ = sender.send(Ok(unwrap_result(value)));
            }
        }
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Removes the pending entry when the request scope ends, including when the
/// caller's future is dropped mid-await (e.g. wrapped in `tokio::time::timeout`).
/// Without this a cancelled request would leave an entry — and its reply channel
/// — in the map for the lifetime of the socket.
/// A frame that has been **written to the socket** whose acknowledgement has not been awaited yet.
///
/// Produced by [`WsOrderClient::write_tx`] and consumed by [`WsOrderClient::await_ack`]. It owns the
/// in-flight permit, the reply channel and the pending-map guard, so the request stays correlated
/// and accounted for no matter how long the caller holds it.
pub struct PendingAck {
    id: String,
    replies: mpsc::UnboundedReceiver<Reply>,
    _permit: tokio::sync::OwnedSemaphorePermit,
    _guard: PendingGuard,
}

impl PendingAck {
    /// The correlation id of the written request, for logs and reconciliation.
    pub fn request_id(&self) -> &str {
        &self.id
    }
}

struct PendingGuard {
    pending: Arc<StdMutex<HashMap<String, Pending>>>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock(&self.pending).remove(&self.id);
    }
}

fn correlation_id(value: &Value) -> Option<String> {
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            value
                .get("data")
                .and_then(|data| data.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|id| !id.is_empty())
}

/// Peel the `{"success":..,"result":..}` envelope the server may wrap replies in.
fn unwrap_result(value: Value) -> Value {
    match value {
        Value::Object(mut object) => match object.remove("result") {
            Some(result) if !result.is_null() => result,
            _ => Value::Object(object),
        },
        other => other,
    }
}

/// `Some(`[`WsOrderError::Server`]`)` when the reply is a *rejection* rather
/// than an acknowledgement.
///
/// Two verified shapes, and both have to be caught before any deserialisation
/// runs — that ordering is the whole fix:
///
/// * `{"error":{"code":21104,"message":"invalid nonce"},"id":".."}` — the
///   shape a rejection takes. It carries no `code` field and no `tx_hash`, which
///   is exactly why an all-defaults decode of it used to be reported as an
///   accepted order.
/// * `{"code":<non-200>, ...}` — an API-style error code.
///
/// `error` wins over `code`: a frame that names an error is never an acceptance,
/// even if it also carries `code: 200`.
fn server_rejection(value: &Value) -> Option<WsOrderError> {
    let error = value.get("error").filter(|error| !error.is_null());
    let rejected_code = value
        .get("code")
        .filter(|code| !code.is_null())
        .filter(|code| !is_success_code(code));

    if error.is_none() && rejected_code.is_none() {
        return None;
    }
    let code = error
        .and_then(|error| error.get("code"))
        .or(rejected_code)
        .and_then(code_text)
        .unwrap_or_else(|| "UNKNOWN".to_string());
    let message = match error {
        Some(Value::String(text)) => text.clone(),
        Some(object @ Value::Object(_)) => object
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| object.to_string()),
        Some(other) => other.to_string(),
        None => value
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "request rejected".to_string()),
    };
    Some(WsOrderError::Server { code, message })
}

/// `code == 200`, whether the server sent it as a number or as a numeric string.
fn is_success_code(code: &Value) -> bool {
    coerce_i64(code).map(|code| code == 200).unwrap_or(false)
}

fn code_text(code: &Value) -> Option<String> {
    match code {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn now_millis() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        Err(_) => 0,
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Client
// ─────────────────────────────────────────────────────────────────────────

/// Transport-only WebSocket order submission client.
///
/// Signs nothing: pass in an already-signed `tx_info` object (the parsed JSON
/// form, not the REST string form). Cloning shares the same socket and pending
/// requests, exactly like [`Arc`].
///
/// See the [module documentation](self) for the no-resubmit rule — it is the
/// property that matters when a submission fails.
#[derive(Clone)]
pub struct WsOrderClient {
    conn: Arc<Conn>,
    options: Options,
}

impl std::fmt::Debug for WsOrderClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WsOrderClient")
            .field("url", &self.conn.url)
            .field("connected", &self.is_connected())
            .field("pending", &self.pending_requests())
            .field("request_timeout", &self.options.request_timeout)
            .field("max_in_flight", &self.options.max_in_flight)
            .finish()
    }
}

impl WsOrderClient {
    /// Connect to a Lighter WebSocket URL (e.g. `wss://host/stream`).
    ///
    /// Public market/order sockets need no token; an auth token, when one is
    /// required, can be appended as a query parameter by the caller.
    pub async fn connect(url: impl Into<String>) -> Result<Self, WsOrderError> {
        WsOrderSettings::default().connect(url).await
    }

    /// Connect and keep reconnecting in the background.
    ///
    /// [`WsOrderClient::shutdown`] is sticky: once called, this client never
    /// reconnects and never transmits again. Pending requests are **not**
    /// replayed after a reconnect (replaying would be an automatic retry of a
    /// submission whose outcome is unknown).
    pub async fn connect_resilient(url: impl Into<String>) -> Result<Self, WsOrderError> {
        WsOrderSettings::default().connect_resilient(url).await
    }

    /// Start from explicit settings instead of the defaults.
    pub fn settings() -> WsOrderSettings {
        WsOrderSettings::new()
    }

    async fn open(
        settings: WsOrderSettings,
        url: String,
        resilient: bool,
    ) -> Result<Self, WsOrderError> {
        if settings.max_in_flight == 0 {
            return Err(WsOrderError::Config(
                "max_in_flight must be at least 1".to_string(),
            ));
        }
        let (policy_tx, _) = watch::channel(settings.policy);
        let conn = Arc::new(Conn {
            url: url.clone(),
            outbound: StdMutex::new(None),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            connected: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            next_id: AtomicU64::new(0),
            policy: policy_tx,
        });
        let client = Self {
            conn: conn.clone(),
            options: Options {
                request_timeout: settings.request_timeout,
                max_in_flight: settings.max_in_flight,
                in_flight: Arc::new(Semaphore::new(settings.max_in_flight)),
            },
        };

        let (ready_tx, ready_rx) = oneshot::channel();
        let supervisor = conn.clone();
        tokio::spawn(async move {
            run_supervisor(supervisor, resilient, Some(ready_tx)).await;
        });

        let first = tokio::time::timeout(CONNECT_TIMEOUT, ready_rx).await;
        let failure = match first {
            Ok(Ok(Ok(()))) => return Ok(client),
            Ok(Ok(Err(message))) => WsOrderError::Connect(message),
            Ok(Err(_)) => WsOrderError::Connect(format!("connection supervisor stopped: {url}")),
            Err(_) => WsOrderError::Connect(format!(
                "connecting to {url} took longer than {CONNECT_TIMEOUT:?}"
            )),
        };
        // The caller is about to drop a half-built client; make sure a resilient
        // supervisor does not keep retrying behind its back.
        conn.shutdown.store(true, Ordering::Release);
        Err(failure)
    }

    /// Set the per-request reply timeout (default 10s). Applies to requests
    /// issued through this handle.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.options.request_timeout = timeout;
        self
    }

    /// Set the maximum number of concurrent in-flight submissions (default 256).
    pub fn with_max_in_flight(mut self, max: usize) -> Self {
        self.options.max_in_flight = max.max(1);
        self.options.in_flight = Arc::new(Semaphore::new(self.options.max_in_flight));
        self
    }

    /// Replace the connection policy. Takes effect on the next reconnect; use
    /// [`WsOrderClient::settings`] to configure the initial socket.
    pub fn set_policy(&self, policy: WsOrderPolicy) {
        let _ = self.conn.policy.send(policy);
    }

    /// `true` while a socket is open and the client has not been shut down.
    pub fn is_connected(&self) -> bool {
        self.conn.connected.load(Ordering::Acquire) && !self.conn.is_shutdown()
    }

    /// Number of requests currently awaiting a reply.
    pub fn pending_requests(&self) -> usize {
        lock(&self.conn.pending).len()
    }

    /// Stop this client for good.
    ///
    /// Sticky: the socket is closed, in-flight requests fail with
    /// [`WsOrderError::Disconnected`] or [`WsOrderError::SendFailed`], future
    /// submissions fail with [`WsOrderError::Shutdown`], and the resilient loop
    /// never reconnects.
    pub fn shutdown(&self) {
        if !self.conn.shutdown.swap(true, Ordering::AcqRel) {
            // Dropping the writer channel ends the supervisor loop promptly.
            lock(&self.conn.outbound).take();
        }
    }

    /// Submit one signed transaction and wait for its reply.
    ///
    /// `tx_type` is the L2 transaction type (`14` = create order) and
    /// `tx_info` must be the parsed JSON object the exchange expects — passing
    /// the REST string form is rejected with [`WsOrderError::InvalidTxInfo`]
    /// rather than silently sent.
    ///
    /// The returned [`WsTxAck`] carries exactly **one** hash. A rejection is
    /// [`WsOrderError::Server`] and never an empty success: a reply that parsed
    /// is not a reply that succeeded.
    ///
    /// # A `code:200` with no `tx_hash` is an error, not an acceptance
    ///
    /// Every verified live success carried a hash, and the hash is the only
    /// handle reconciliation has. Reporting such a reply as an acceptance would
    /// hand the caller a "succeeded" with nothing to look up; reporting it as
    /// [`WsOrderError::UnexpectedReply`] keeps `may_have_executed() == true`, so
    /// the caller is pushed onto the safe path (reconcile by open orders or
    /// nonce) instead of trusting a claim the exchange did not make. If the
    /// exchange ever really does acknowledge without a hash, this loud error is
    /// the signal to model that shape explicitly.
    ///
    /// On [`WsOrderError::Timeout`] or [`WsOrderError::Disconnected`] the
    /// transaction may already have executed: reconcile before resubmitting.
    pub async fn send_tx(&self, tx_type: u8, tx_info: Value) -> Result<WsTxAck, WsOrderError> {
        let pending = self.write_tx(tx_type, tx_info)?;
        self.await_ack(pending).await
    }

    /// Write a `jsonapi/sendtx` frame **now** and return a handle that awaits its acknowledgement
    /// later.
    ///
    /// This is the split that makes ordered, pipelined submission possible: a caller can allocate a
    /// nonce, sign, and write in strict nonce order while awaiting the acknowledgements concurrently
    /// instead of serialising on the ~127 ms venue ack path. Every existing invariant is kept — the
    /// in-flight permit, the pending-map entry and its guard all move into the returned handle, so
    /// the reply is still correlated by id and a dropped handle still cleans up after itself.
    ///
    /// Dropping the handle without awaiting is safe but leaves the caller ignorant of the outcome;
    /// use [`await_ack`](Self::await_ack), which distinguishes *not transmitted* from *outcome
    /// unknown*.
    pub fn write_tx(&self, tx_type: u8, tx_info: Value) -> Result<PendingAck, WsOrderError> {
        let permit = self.acquire_permit()?;
        let sender = self.conn.sender()?;
        let id = self.conn.next_request_id();
        let replies = self.register(&id);
        let guard = self.pending_guard(&id);
        let frame = encode_send_tx_frame(&id, tx_type, &tx_info)?;
        self.write_text(&sender, &id, frame)?;
        Ok(PendingAck {
            id,
            replies,
            _permit: permit,
            _guard: guard,
        })
    }

    /// Await the acknowledgement for a frame written by [`write_tx`](Self::write_tx).
    pub async fn await_ack(&self, pending: PendingAck) -> Result<WsTxAck, WsOrderError> {
        let PendingAck {
            id,
            mut replies,
            _permit,
            _guard,
        } = pending;
        let value = self.next_reply(&id, &mut replies).await?;
        let ack = WsTxAck::from_reply(value)?;
        match ack.tx_hash.len() {
            1 => Ok(ack),
            0 => Err(WsOrderError::UnexpectedReply(format!(
                "the exchange acknowledged `{id}` with a success code but returned no `tx_hash`; \
                 the transaction may have executed and there is no hash to reconcile with"
            ))),
            count => Err(WsOrderError::UnexpectedReply(format!(
                "a single-transaction reply carried {count} hashes for `{id}`; only the batch \
                 endpoint returns more than one"
            ))),
        }
    }

    /// Submit a batch of signed transactions in one `jsonapi/sendtxbatch` frame
    /// and wait for the **single** reply that covers the whole batch.
    ///
    /// A batch must contain `1..=50` transactions. Both `tx_types` and `tx_infos`
    /// are sent as JSON **strings**, and every element of `tx_infos` is itself a
    /// JSON string of the signed transaction — `serde_json::to_string` applied
    /// twice, deliberately. See the [module documentation](self) for the frames
    /// that were rejected live when either field was an array.
    ///
    /// The reply's `tx_hash` array is **in input order** (verified live: a
    /// two-transaction batch returned both hashes in the order they were
    /// submitted), so `ack.tx_hash[i]` belongs to `txs[i]` and no nonce matching
    /// is involved. A reply whose hash count differs from the input count is
    /// [`WsOrderError::UnexpectedReply`]: position is the only link there is, and
    /// a guess would silently attribute the wrong hash.
    pub async fn send_batch(&self, txs: Vec<(u8, Value)>) -> Result<WsTxAck, WsOrderError> {
        let count = txs.len();
        if count == 0 || count > MAX_BATCH_TXS {
            return Err(WsOrderError::InvalidBatchSize {
                got: count,
                max: MAX_BATCH_TXS,
            });
        }

        let _permit = self.acquire_permit()?;
        let sender = self.conn.sender()?;
        let id = self.conn.next_request_id();
        let mut replies = self.register(&id);
        let _pending = self.pending_guard(&id);

        // The double encoding, spelled out: `tx_types` is the JSON text of a
        // number array, and `tx_infos` is the JSON text of an array whose
        // elements are the JSON text of each signed transaction. Both are
        // escaped into the frame in a single pass — see `encode_send_tx_batch_frame`.
        let frame = encode_send_tx_batch_frame(&id, &txs)?;
        self.write_text(&sender, &id, frame)?;

        // ONE reply for the whole batch. This used to collect `count` replies,
        // so a healthy batch timed out even though the exchange had accepted
        // every transaction in it and said so once.
        let value = self.next_reply(&id, &mut replies).await?;
        let ack = WsTxAck::from_reply(value)?;
        if ack.tx_hash.len() != count {
            return Err(WsOrderError::UnexpectedReply(format!(
                "the batch reply for `{id}` carried {} hashes for {count} submitted transactions; \
                 hashes are in input order, so a mismatch cannot be attributed safely",
                ack.tx_hash.len()
            )));
        }
        Ok(ack)
    }

    fn acquire_permit(&self) -> Result<tokio::sync::OwnedSemaphorePermit, WsOrderError> {
        self.options
            .in_flight
            .clone()
            .try_acquire_owned()
            .map_err(|_| WsOrderError::TooManyInFlight {
                max: self.options.max_in_flight,
            })
    }

    fn register(&self, id: &str) -> mpsc::UnboundedReceiver<Reply> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.conn.pending).insert(
            id.to_string(),
            Pending {
                replies: tx,
                written: false,
            },
        );
        rx
    }

    fn pending_guard(&self, id: &str) -> PendingGuard {
        PendingGuard {
            pending: self.conn.pending_handle(),
            id: id.to_string(),
        }
    }

    fn write_text(
        &self,
        sender: &mpsc::UnboundedSender<Outbound>,
        id: &str,
        text: String,
    ) -> Result<(), WsOrderError> {
        sender
            .send(Outbound {
                id: id.to_string(),
                text,
            })
            .map_err(|_| WsOrderError::NotConnected)
    }

    async fn next_reply(
        &self,
        id: &str,
        replies: &mut mpsc::UnboundedReceiver<Reply>,
    ) -> Result<Value, WsOrderError> {
        match tokio::time::timeout(self.options.request_timeout, replies.recv()).await {
            Ok(Some(reply)) => reply,
            Ok(None) => Err(WsOrderError::Disconnected(
                "the socket closed before a reply arrived".to_string(),
            )),
            Err(_) => Err(WsOrderError::Timeout {
                id: id.to_string(),
                timeout: self.options.request_timeout,
            }),
        }
    }
}

/// Encode a `jsonapi/sendtx` frame as text.
///
/// Public because pre-encoding is legitimate: an integrator that signs a burst
/// of transactions before the socket is ready can encode the frames off the hot
/// path and hand them to the client in order. The client uses this same
/// function, so what is timed and what is sent cannot drift apart.
///
/// The `tx_info` must already be a parsed object — a JSON **string** is rejected
/// here rather than sent, because the endpoint would reject it too.
pub fn encode_send_tx_frame(
    id: &str,
    tx_type: u8,
    tx_info: &Value,
) -> Result<String, WsOrderError> {
    ensure_object_ref(tx_info)?;
    let body =
        serde_json::to_string(tx_info).map_err(|error| WsOrderError::Encode(error.to_string()))?;

    let mut frame = String::with_capacity(96 + body.len());
    frame.push_str("{\"type\":\"jsonapi/sendtx\",\"data\":{\"id\":");
    push_json_string(&mut frame, id)?;
    frame.push_str(",\"tx_type\":");
    push_u8(&mut frame, tx_type);
    frame.push_str(",\"tx_info\":");
    frame.push_str(&body);
    frame.push_str("}}");
    Ok(frame)
}

/// Encode a `jsonapi/sendtxbatch` frame as text.
///
/// `tx_types` and `tx_infos` are JSON **strings** in the frame, and every element
/// of `tx_infos` is itself the JSON text of one signed transaction — that double
/// encoding is what the live endpoint accepts (see the [module documentation](self)).
///
/// This skips the `json!` envelope the frames used to be built from, so the
/// payloads are escaped straight into the frame instead of being copied into a
/// `Value` tree first. On a 50-transaction batch that is worth nothing measurable
/// — the 50 serializations dominate, and the tree costs a fraction of one of them
/// (`bench_pipeline` measures the batch at parity). It is kept for the shape, not
/// for the cycles: one encoder serves the client and the benchmark, so the frame
/// that is measured is the frame that is sent. The single-transaction path is
/// where the envelope tree actually hurt — 4.5 us against 0.8 us.
pub fn encode_send_tx_batch_frame(id: &str, txs: &[(u8, Value)]) -> Result<String, WsOrderError> {
    if txs.is_empty() || txs.len() > MAX_BATCH_TXS {
        return Err(WsOrderError::InvalidBatchSize {
            got: txs.len(),
            max: MAX_BATCH_TXS,
        });
    }
    for (_, tx_info) in txs {
        ensure_object_ref(tx_info)?;
    }

    // `[14,14]` — one digit per type in practice, so `3 * len` is ample.
    let mut tx_types: Vec<u8> = Vec::with_capacity(txs.len());
    let mut texts: Vec<String> = Vec::with_capacity(txs.len());
    for (tx_type, tx_info) in txs {
        tx_types.push(*tx_type);
        texts.push(
            serde_json::to_string(tx_info)
                .map_err(|error| WsOrderError::Encode(error.to_string()))?,
        );
    }
    let tx_types = serde_json::to_string(&tx_types)
        .map_err(|error| WsOrderError::Encode(error.to_string()))?;

    // `serde_json` owns the escaping — it is the reference implementation, and a
    // hand-written escaper measured 1.6x slower per byte here. One call over the
    // whole array also beats escaping each transaction separately: a per-element
    // `to_string` pays serializer setup 50 times instead of once.
    let tx_infos =
        serde_json::to_string(&texts).map_err(|error| WsOrderError::Encode(error.to_string()))?;

    // The outer frame is written by hand rather than through a `json!` tree:
    // the two payloads are already JSON text and only need escaping, so a tree
    // would copy every byte of a 50-order batch once more for nothing.
    let mut frame = String::with_capacity(112 + tx_types.len() * 3 + tx_infos.len() * 2);
    frame.push_str("{\"type\":\"jsonapi/sendtxbatch\",\"data\":{\"id\":");
    push_json_string(&mut frame, id)?;
    frame.push_str(",\"tx_types\":");
    push_json_string(&mut frame, &tx_types)?;
    frame.push_str(",\"tx_infos\":");
    push_json_string(&mut frame, &tx_infos)?;
    frame.push_str("}}");
    Ok(frame)
}

fn push_u8(out: &mut String, value: u8) {
    // `serde_json` writes a `u8` as its decimal digits; `itoa`-style manual
    // formatting would be marginally faster but this is not the hot path.
    out.push_str(&value.to_string());
}

/// Push `value` into `out` as an escaped, quoted JSON string.
///
/// `serde_json` owns the escaping rules: which control characters get short forms,
/// which need a four-hex-digit escape, and which bytes pass through untouched. A
/// hand-written escaper measured slower per byte and would be one more thing that
/// has to stay byte-exact, so the reference implementation does it.
fn push_json_string(out: &mut String, value: &str) -> Result<(), WsOrderError> {
    let quoted =
        serde_json::to_string(value).map_err(|error| WsOrderError::Encode(error.to_string()))?;
    out.push_str(&quoted);
    Ok(())
}

fn ensure_object_ref(value: &Value) -> Result<(), WsOrderError> {
    match value {
        Value::Object(_) => Ok(()),
        Value::String(_) => Err(WsOrderError::InvalidTxInfo(
            "a JSON string (parse it first: the websocket endpoint takes objects, not the REST string form)",
        )),
        Value::Null => Err(WsOrderError::InvalidTxInfo("null")),
        Value::Array(_) => Err(WsOrderError::InvalidTxInfo("an array")),
        Value::Bool(_) => Err(WsOrderError::InvalidTxInfo("a boolean")),
        Value::Number(_) => Err(WsOrderError::InvalidTxInfo("a number")),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Connection supervisor
// ─────────────────────────────────────────────────────────────────────────

async fn run_supervisor(
    conn: Arc<Conn>,
    resilient: bool,
    mut ready: Option<oneshot::Sender<Result<(), String>>>,
) {
    let mut attempt: u32 = 0;
    loop {
        if conn.is_shutdown() {
            break;
        }
        let policy = conn.policy();
        let started = Instant::now();
        // `run_socket` reports the outcome of the handshake through `ready` as
        // soon as it is known, so a caller of `connect()` is released as soon
        // as the socket is open rather than when it closes.
        let outcome = run_socket(&conn, policy, &mut ready).await;
        // Surface *why* the socket ended. The reason used to be carried and then dropped, which
        // made "connection keeps closing" impossible to diagnose from the caller's side.
        match &outcome {
            SocketOutcome::ConnectFailed(reason) => {
                log::debug!("ws order client: connect failed: {reason}")
            }
            SocketOutcome::Closed(reason) => {
                log::debug!("ws order client: socket closed: {reason}")
            }
        }

        // Same rule as `websocket.rs`: the budget bounds *consecutive* connect
        // failures, so a stream that drops once an hour never gives up while a
        // server that accepts and instantly drops still backs off.
        let healthy =
            matches!(outcome, SocketOutcome::Closed(_)) && started.elapsed() >= HEALTHY_UPTIME;
        if healthy {
            attempt = 0;
        }
        if !resilient || conn.is_shutdown() {
            break;
        }

        attempt = attempt.saturating_add(1);
        if let Some(max) = policy.max_reconnect_attempts {
            if attempt >= max {
                break;
            }
        }
        let exponent = attempt.min(16);
        let delay = policy
            .base_reconnect_delay
            .saturating_mul(2u32.saturating_pow(exponent))
            .min(policy.max_reconnect_delay);
        tokio::time::sleep(delay).await;
    }
}

async fn run_socket(
    conn: &Arc<Conn>,
    policy: WsOrderPolicy,
    ready: &mut Option<oneshot::Sender<Result<(), String>>>,
) -> SocketOutcome {
    let (stream, _) = match connect_async(&conn.url).await {
        Ok(stream) => stream,
        Err(error) => {
            let message = format!("{}: {error}", conn.url);
            if let Some(sender) = ready.take() {
                let _ = sender.send(Err(message.clone()));
            }
            return SocketOutcome::ConnectFailed(message);
        }
    };
    let (mut write, mut read) = stream.split();

    let (frame_tx, mut frame_rx) = mpsc::unbounded_channel::<Outbound>();
    let mut keepalive =
        tokio::time::interval(policy.keepalive_interval.max(Duration::from_millis(1)));
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    *lock(&conn.outbound) = Some(frame_tx);
    if conn.is_shutdown() {
        // `shutdown()` landed while the handshake was in flight; do not hand a
        // socket to a client that has already been stopped.
        lock(&conn.outbound).take();
        return SocketOutcome::Closed("client was shut down".to_string());
    }
    conn.connected.store(true, Ordering::Release);
    if let Some(sender) = ready.take() {
        let _ = sender.send(Ok(()));
    }
    // The first tick of an interval completes immediately.
    keepalive.tick().await;

    let reason = loop {
        let idle = conn.policy().read_idle_timeout.unwrap_or(NO_READ_IDLE);
        tokio::select! {
            queued = frame_rx.recv() => {
                let Some(frame) = queued else {
                    break "outbound channel closed".to_string();
                };
                if let Err(error) = write.send(Message::Text(frame.text)).await {
                    // `Sink::send` only resolves once the frame is handed to the
                    // socket, so a failure here means it never reached the wire.
                    conn.fail_one(&frame.id, WsOrderError::SendFailed(error.to_string()));
                    break format!("write failed: {error}");
                }
                conn.mark_written(&frame.id);
            }
            _ = keepalive.tick() => {
                let ping = json!({ "type": "PING", "timestamp": now_millis() }).to_string();
                if write.send(Message::Text(ping)).await.is_err() {
                    break "keepalive write failed".to_string();
                }
            }
            next = tokio::time::timeout(idle, read.next()) => {
                match next {
                    Err(_) => break format!("no frame received in {idle:?}; treating the socket as dead"),
                    Ok(None) => break "socket closed by the exchange".to_string(),
                    Ok(Some(Err(error))) => break format!("read error: {error}"),
                    Ok(Some(Ok(Message::Text(text)))) => conn.dispatch(&text),
                    Ok(Some(Ok(Message::Close(_)))) => break "close frame received".to_string(),
                    Ok(Some(Ok(Message::Ping(payload)))) => {
                        if write.send(Message::Pong(payload)).await.is_err() {
                            break "pong write failed".to_string();
                        }
                    }
                    Ok(Some(Ok(_))) => {}
                }
            }
        }
    };

    conn.connected.store(false, Ordering::Release);
    lock(&conn.outbound).take();
    conn.fail_all_pending(&reason);
    SocketOutcome::Closed(reason)
}
