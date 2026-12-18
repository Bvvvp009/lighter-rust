//! Lighter Exchange Rust SDK
//!
//! Async-first REST client for the Lighter Exchange with built-in signing,
//! WebSocket support, and optimized connection pooling for high-throughput
//! trading applications.
//!
//! # Quick Start
//!
//! ```no_run
//! use api_client::LighterClient;
//! use api_client::tx::{CreateOrderTx, constants::CHAIN_ID_MAINNET};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let client = LighterClient::new(
//!         "https://mainnet.zklighter.elliot.ai".to_string(),
//!         "0x...", // 80-char hex private key
//!         361816,  // account index
//!         0,       // api key index
//!         CHAIN_ID_MAINNET,
//!     )?;
//!
//!     let status = client.get_status().await?;
//!     println!("network_id={:?}", status.network_id);
//!     Ok(())
//! }
//! ```
//!
//! # Architecture
//!
//! Transactions are modeled by the [`tx::TxInfo`] trait (a port of the Go
//! SDK's `TxInfo`). Build a tx struct (e.g. [`tx::CreateOrderTx`]), then submit
//! it with [`LighterClient::send_tx`], which validates, resolves the nonce
//! (fresh `GET /nextNonce` when not supplied — matching the Go signer), signs,
//! and POSTs to `/api/v1/sendTx`, returning [`Err`] on a non-200 response.
//!
//! For offline signing (no HTTP), use [`SignerClient`].
//!
//! # Features
//!
//! - **Pick a client by audience, not by taste**:
//!   - [`Session`] — **use this for a bot or market maker.** One warm connection,
//!     one nonce allocator, [`SubmitError`] tells you whether a failed submit may
//!     have executed. Everything below is the layer it is built from.
//!   - [`LighterClient`] — the base REST + signing client; one call at a time.
//!   - [`CombinedClient`] — REST + a WS handle you drive yourself.
//!   - [`SignerClient`] — signing only, no HTTP pool (offline signing).
//!   - [`WsOrderClient`] / [`WsTradeClient`] — direct WS order entry and market data.
//! - **Go-faithful signing**: per-tx hash element ordering, `L2TxAttributes`
//!   folding, L1 signature bodies, and `Validate()` range checks ported from
//!   `lighter-go`.
//! - **Explicit chain id**: mainnet `304`, testnet `300` (no URL sniffing).
//! - **Optimized HTTP**: HTTP/2 multiplexing, connection pooling, 30s timeout.
//! - **Type-safe serialization**: strongly-typed request/response structures.

#![allow(clippy::needless_borrows_for_generic_args)]

use base64::Engine;
use reqwest::Client;
use serde_json::Value;
use signer::KeyManager;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub mod binary_options;
pub mod combined_client;
pub mod nonce;
pub mod rest;
pub mod session;
pub mod signer_client;
pub mod tx;
pub mod types;
pub mod venues;
pub mod websocket;
pub mod ws_order_client;
pub mod ws_trade_client;

pub use binary_options::{
    BinaryOptionMarketStats, BoEvent, BoEventMetadata, BoEventPnl, BoOutcomePnl, BoPnlResponse,
    EventOrderBookEntry, EventsQuery, EventsResponse, UpDownCandle, UpDownCandlesResponse,
};
pub use combined_client::CombinedClient;
pub use nonce::NonceAllocator;
pub use rest::{QueryString, RespSendTxBatch};
pub use session::{Session, SessionConfig, SubmitAck, SubmitError};
pub use signer_client::SignerClient;
pub use types::*;
pub use venues::{Venue, VenueClients};
pub use websocket::{
    is_candle_resolution, ReconnectPolicy, TokenSource, WebSocketClient, WsAccountAllPositions,
    WsAccountAllTrades, WsAccountMarket, WsAccountOrders, WsBoMarketStats, WsBoMarketStatsPayload,
    WsCandleUpdate, WsHeight, WsMarketCandle, WsMarketStats, WsMarketStatsInner, WsMessage,
    WsOrderBookApply, WsOrderBookState, WsTradeUpdate, WsUpDownCandle,
};
pub use ws_order_client::{
    encode_send_tx_batch_frame, encode_send_tx_frame, LighterWsTransaction, WsOrderClient,
    WsOrderError, WsOrderPolicy, WsOrderSettings, WsTxAck,
};
pub use ws_trade_client::{WsTradeClient, WsTradeError};

/// Re-export the transaction layer's public surface so callers can build and
/// inspect transactions without a separate `use api_client::tx::...`.
pub use tx::{
    attributes::{L2TxAttributes, L2TxAttributesBuilder},
    constants, l1, requests, validation, L1SignatureBody, TxCommon, TxInfo,
};
// Re-export tx request structs at the crate root for ergonomic access.
pub use tx::requests::*;

/// SDK error type aggregating all failure modes.
#[derive(Error, Debug)]
pub enum ApiError {
    #[error("Signer error: {0}")]
    Signer(#[from] signer::SignerError),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("System time error: {0}")]
    SystemTime(#[from] std::time::SystemTimeError),
    /// A transaction failed local validation before signing/sending. The
    /// string is a human-readable, field-level message (e.g.
    /// `"market index 300 out of range"`).
    #[error("Validation error: {0}")]
    Validation(String),
    /// An API-level error. For a non-200 server response from `send_tx` this is
    /// formatted as `"Lighter error (code <code>): <message>"`; a body with no
    /// venue code in it (a 4xx/5xx from an edge, a proxy page, an empty body)
    /// arrives as `"HTTP <status>: <truncated body>"`; for other API shape
    /// problems it carries a descriptive string.
    #[error("API error: {0}")]
    Api(String),
    /// The HTTP layer refused the request with `429 Too Many Requests`.
    ///
    /// This is distinct from the venue's in-body `23000` quota rejection: a 429 never reached the
    /// matching engine, so **nothing was applied**. `retry_after_secs` is the server's `Retry-After`
    /// header, when it sent one.
    #[error("rate limited by HTTP ({}), retry after {}s", .status, .retry_after_secs.map(|s| s.to_string()).unwrap_or_else(|| "unknown".into()))]
    RateLimited {
        /// The HTTP status line, e.g. `429 Too Many Requests`.
        status: String,
        /// The parsed `Retry-After` header, in seconds.
        retry_after_secs: Option<u64>,
    },
}

/// Result type for SDK operations.
pub type Result<T> = std::result::Result<T, ApiError>;

/// Cap on how much of a failed response body is kept for the error message.
///
/// The venue's own rejections are a few hundred bytes; a failed request can also
/// come back as a proxy's HTML page or a stack-trace dump, and buffering that
/// unbounded turns an error path into an allocation. Anything past the cap is
/// marked so a caller can tell a long body from a short one.
const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;

/// The one spelling of a venue rejection:
/// `Lighter error (code 21706): invalid order base or quote amount`.
///
/// The wording is load-bearing. [`session`](crate::session) parses this shape out
/// of `ApiError::Api`'s text to decide what a failed submission means: `23000` is
/// "back off" ([`SubmitError::RateLimited`](crate::session::SubmitError::RateLimited)),
/// any other code is "the venue refused it". Every path that reports a venue code
/// must go through here rather than write its own `format!`, or that parse starts
/// missing cases.
pub(crate) fn venue_error_message(code: i64, message: &str) -> String {
    format!("Lighter error (code {code}): {message}")
}

/// Send a request, turning `429 Too Many Requests` into [`ApiError::RateLimited`] and every other
/// non-2xx into an error that still carries what the venue said.
///
/// Every JSON call in the SDK goes through this, and `error_for_status()` alone gets both failures
/// wrong:
///
/// - a 429 becomes a generic HTTP error with the `Retry-After` header already consumed and
///   discarded — exactly the one response a market maker has to back off from deliberately rather
///   than retry blindly;
/// - every other non-2xx loses the body. `reqwest::Error`'s `Display` is the status line, so the
///   venue's `{"code":21706,"message":…}` — the only part that says *why* — disappeared on every
///   call site using this trait while the single-submit path (`send_tx`), which parses the body
///   itself, reported `Lighter error (code 21706): invalid order base or quote amount`.
///
/// The success path is untouched: a 2xx `Response` is returned with its body **unread**, because
/// most call sites `.json()` it themselves.
pub trait SendGuarded {
    /// Send, mapping a rate-limit response to [`ApiError::RateLimited`] and any other non-2xx to
    /// [`ApiError::Api`] carrying the venue's code or the status plus body.
    fn send_guarded(self) -> impl std::future::Future<Output = Result<reqwest::Response>>;
}

impl SendGuarded for reqwest::RequestBuilder {
    async fn send_guarded(self) -> Result<reqwest::Response> {
        let mut response = self.send().await?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry_after_secs = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok());
            // The body is left alone: `RateLimited` is decided from the status and
            // the header, and it has always been answered without draining.
            return Err(ApiError::RateLimited {
                status: status.to_string(),
                retry_after_secs,
            });
        }
        if !status.is_client_error() && !status.is_server_error() {
            return Ok(response);
        }
        let body = read_error_body_capped(&mut response).await;
        Err(api_error_for_failed_response(status, &body))
    }
}

/// Read at most [`MAX_ERROR_BODY_BYTES`] of a failed response body, as text.
///
/// `Response::text()` reads to the end, and a failed response is exactly the case
/// where the size is not ours to predict. A body that is not valid UTF-8 is
/// decoded lossily rather than dropped, and a body that fails mid-read keeps what
/// arrived: the status is already known to be an error, so a partial message beats
/// none.
async fn read_error_body_capped(response: &mut reqwest::Response) -> String {
    let mut body: Vec<u8> = Vec::new();
    while body.len() < MAX_ERROR_BODY_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) | Err(_) => break,
        }
    }
    let truncated = body.len() > MAX_ERROR_BODY_BYTES;
    body.truncate(MAX_ERROR_BODY_BYTES);
    let mut text = String::from_utf8_lossy(&body).trim().to_string();
    if truncated {
        text.push_str(" [... body truncated]");
    }
    text
}

/// The venue's error envelope — `{"code":21706,"message":"…"}` — when `body`
/// is one.
///
/// `code` is the discriminator: a REST rejection always names one, while a body
/// without a numeric code is an edge or gateway failure rather than a refusal from
/// the matching engine, and should not be dressed up as one. `code == 200` is not
/// an error envelope either, so a stray 4xx carrying a success-shaped body falls
/// through to the plain status report.
fn venue_error_in_body(body: &str) -> Option<(i64, String)> {
    let value: Value = serde_json::from_str(body).ok()?;
    let code = venue_code_of(&value)?;
    if code == 200 {
        return None;
    }
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error");
    Some((code, message.to_string()))
}

/// The venue's `code` field as an integer, accepting both spellings it uses: a JSON
/// number (`{"code":21104}`) and a quoted one (`{"code":"21104"}`).
///
/// Reading the string form is not politeness. A quoted refusal read with `as_i64()`
/// alone yields `None`, and a caller that then falls back to something else — the HTTP
/// status, say — reports a refused order as accepted. Every parse of this field goes
/// through here for that reason.
fn venue_code_of(value: &Value) -> Option<i64> {
    let code = value.get("code")?;
    code.as_i64()
        .or_else(|| code.as_str().and_then(|text| text.trim().parse().ok()))
}

/// `HTTP <status>: <body>` — a failure the venue did **not** refuse, with the body
/// capped so a proxy's HTML page or a stack-trace dump cannot dominate the message.
///
/// The absence of the `Lighter error (code N)` prefix is load-bearing:
/// [`session`](crate::session) reads that prefix as "the venue refused it, it did not
/// execute" and anything else that arrived as a body as "we do not know whether it
/// landed". This is the spelling for the second case.
fn status_error_message(status: reqwest::StatusCode, body: &str) -> String {
    let body = capped_error_text(body);
    if body.is_empty() {
        format!("HTTP {status}: empty response body")
    } else {
        format!("HTTP {status}: {body}")
    }
}

/// `body` trimmed and cut to [`MAX_ERROR_BODY_BYTES`], marked when it was cut.
///
/// The cut is taken over `char`s rather than bytes: a body is not guaranteed to be ASCII
/// and `&body[..MAX_ERROR_BODY_BYTES]` panics when it lands mid-character.
fn capped_error_text(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.len() <= MAX_ERROR_BODY_BYTES {
        return trimmed.to_string();
    }
    let mut capped: String = trimmed.chars().take(MAX_ERROR_BODY_BYTES).collect();
    capped.push_str(" [... body truncated]");
    capped
}

/// Turn a failed HTTP response into the error the caller sees. Both shapes are
/// [`ApiError::Api`]:
///
/// - a venue rejection keeps the venue's code and sentence through
///   [`venue_error_message`], so `session`'s code parse still works;
/// - anything else reports the status **and** the (truncated) body, because the
///   body is where a proxy or the venue explains itself, and `reqwest::Error`
///   would have thrown it away.
///
/// **5xx is special-cased, and the status outranks the body.** A gateway can answer for
/// the venue and invent a code — a `502`/`504` whose body is `{"code":20001,…}` or
/// `{"code":504}` is the edge failing, not the matching engine refusing. Turning that
/// into `Lighter error (code N)` is what `session::classify_rest` reads as *"the venue
/// refused it, it did not execute, resubmit"*, which is the wrong claim precisely when
/// the request may have landed and only the answer was lost. This function backs
/// [`SendGuarded::send_guarded`], so every guarded REST call inherits the rule; the
/// single-submit path ([`LighterClient::send_tx`]) applies the same one.
fn api_error_for_failed_response(status: reqwest::StatusCode, body: &str) -> ApiError {
    if status.is_server_error() {
        return ApiError::Api(status_error_message(status, body));
    }
    if let Some((code, message)) = venue_error_in_body(body) {
        return ApiError::Api(venue_error_message(code, &message));
    }
    ApiError::Api(status_error_message(status, body))
}

use tx::resolve_expired_at;

/// Main REST client for the Lighter Exchange.
///
/// Carries the signing identity (account/api-key/chain-id) and an HTTP pool.
/// Use [`LighterClient::send_tx`] to submit any [`tx::TxInfo`], or the
/// ergonomic high-level wrappers (`create_order`, `cancel_order`, …).
#[derive(Clone)]
pub struct LighterClient {
    client: Client,
    base_url: String,
    key_manager: Arc<KeyManager>,
    account_index: i64,
    api_key_index: u8,
    chain_id: u32,
    /// Local nonce source for this `(account, api_key)` pair. One client owns one
    /// key pair, so one allocator is correct; sharing a client across key pairs is
    /// not supported.
    ///
    /// Held behind an `Arc` so a single nonce stream can be shared with the WebSocket
    /// trader and with every task of a multi-threaded bot. Two allocators for one key
    /// is the bug this prevents: they hand out the same nonces and the venue answers
    /// `21104`.
    nonce_alloc: Arc<NonceAllocator>,
}

impl LighterClient {
    /// Create a client linked to a specific `(account, api_key)` pair on the
    /// given chain. `chain_id` is explicit (Go-faithful): use
    /// [`tx::constants::CHAIN_ID_MAINNET`] (304) or
    /// [`tx::constants::CHAIN_ID_TESTNET`] (300).
    pub fn new(
        base_url: String,
        private_key_hex: &str,
        account_index: i64,
        api_key_index: u8,
        chain_id: u32,
    ) -> Result<Self> {
        // Move the ~1.8 ms Schnorr table build off the latency-critical path: it runs on a
        // detached thread now, so the first order usually finds the table already built.
        // Spawn-once and `OnceLock`-guarded, so constructing many clients costs nothing.
        signer::warmup_in_background();
        let key_manager = Arc::new(KeyManager::from_hex(private_key_hex)?);
        // Advisory, never fatal: a wrong-scheme key still produces well-formed
        // signatures that the sequencer rejects, so the warning here is often the
        // only signal the caller gets before the first order fails.
        key_manager.warn_if_unsupported(chain_id);

        Ok(Self {
            client: Self::build_http_client()?,
            base_url,
            key_manager,
            account_index,
            api_key_index,
            chain_id,
            nonce_alloc: Arc::new(NonceAllocator::new()),
        })
    }

    /// Create a client for a known deployment, taking **both** the base URL and
    /// the chain id from the same [`Network`](signer::Network).
    ///
    /// This is the constructor to prefer for new code. [`new`](Self::new) takes
    /// the host and the chain id as separate arguments, so a copy-paste mistake can
    /// pair Core's host with Robinhood's chain id (or the reverse): the client then
    /// signs perfectly well for a chain the host does not serve, and the first
    /// order fails with an error that names neither field. Routing both through the
    /// network enum makes that pairing impossible.
    ///
    /// ```no_run
    /// # use api_client::LighterClient;
    /// # use signer::Network;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = LighterClient::for_network(Network::Robinhood, "0x…", 361816, 0)?;
    /// assert_eq!(client.chain_id(), 466_324);
    /// # Ok(())
    /// # }
    /// ```
    pub fn for_network(
        network: signer::Network,
        private_key_hex: &str,
        account_index: i64,
        api_key_index: u8,
    ) -> Result<Self> {
        Self::new(
            network.api_base_url().to_string(),
            private_key_hex,
            account_index,
            api_key_index,
            network.chain_id(),
        )
    }

    /// The WebSocket stream URL for this client's deployment.
    ///
    /// Derived from this client's base URL with the same rule
    /// [`CombinedClient`] uses (`https://h` -> `wss://h/stream`), so a client built
    /// through [`for_network`](Self::for_network) always matches
    /// [`Network::ws_url`](signer::Network::ws_url). Kept derived rather than
    /// stored because [`new`](Self::new) accepts arbitrary base URLs — including
    /// self-hosted ones that no [`Network`](signer::Network) knows about.
    pub fn ws_url(&self) -> String {
        combined_client::CombinedClient::derive_ws_url(&self.base_url)
    }

    /// Build the pooled HTTP client used for every REST call.
    ///
    /// Order latency is dominated by the transport, not by signing, so the pool is
    /// configured to keep sockets alive across the idle gaps between orders: a
    /// fresh connection costs a TCP handshake plus a TLS handshake (two round
    /// trips) before a single byte of the order is sent. Defaults would drop the
    /// socket after 90s of idleness and silently pay that again.
    fn build_http_client() -> Result<Client> {
        Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .connect_timeout(std::time::Duration::from_secs(10))
            // Long-lived idle sockets: the whole point of a warm trading client.
            .pool_idle_timeout(std::time::Duration::from_secs(300))
            .pool_max_idle_per_host(1000)
            .tcp_keepalive(std::time::Duration::from_secs(60))
            // Order messages are small and latency-critical; Nagle would coalesce
            // them with the next write for up to 40ms.
            .tcp_nodelay(true)
            // HTTP/2 PINGs keep intermediaries (CDNs, load balancers) from
            // reaping an idle connection between orders.
            .http2_keep_alive_interval(std::time::Duration::from_secs(20))
            .http2_keep_alive_timeout(std::time::Duration::from_secs(10))
            .http2_keep_alive_while_idle(true)
            .build()
            .map_err(ApiError::from)
    }

    /// Open the TCP+TLS path before the first order is sent.
    ///
    /// Costs one round trip now, and saves a TCP handshake **plus** a TLS
    /// handshake from the first latency-sensitive request. Call it once after
    /// construction (see `warmup_best_effort` for the fire-and-forget form).
    ///
    /// Any HTTP status counts as success — the goal is a pooled socket, not a
    /// payload. Errors are returned rather than swallowed so a bad host or a
    /// blocked egress port surfaces at startup instead of on the first order.
    pub async fn warmup(&self) -> Result<()> {
        // Two independent one-time costs, both moved off the first order:
        // the signer's constant tables (~1.7 ms, Schnorr only) and the TCP+TLS
        // path (one or two round trips).
        signer::warmup();
        // The root path is not part of the API surface and is cheap to serve or
        // cheap to 404; either way the connection ends up in the pool.
        self.client
            .get(format!("{}/", self.base_url))
            .send()
            .await?;
        Ok(())
    }

    /// [`warmup`](Self::warmup) for callers that treat it as an optimisation:
    /// failures are logged at debug level and never propagated.
    pub async fn warmup_best_effort(&self) {
        if let Err(e) = self.warmup().await {
            log::debug!("HTTP warmup skipped: {e}");
        }
    }

    /// The chain id this client signs for.
    pub fn chain_id(&self) -> u32 {
        self.chain_id
    }

    /// The deployment this client signs for, or `None` for an unknown chain id.
    pub fn network(&self) -> Option<signer::Network> {
        signer::Network::from_chain_id(self.chain_id)
    }

    /// The scheme of the loaded API key.
    pub fn key_kind(&self) -> signer::KeyKind {
        self.key_manager.kind()
    }

    /// Whether this client's key scheme is known to work on this chain.
    pub fn check_key_scheme(&self) -> signer::SchemeCheck {
        self.key_manager.check_chain_support(self.chain_id)
    }

    // ─────────────────────────────────────────────────────────────────────
    // Generic transaction submission
    // ─────────────────────────────────────────────────────────────────────

    /// Validate, resolve the nonce, sign, and submit any transaction.
    ///
    /// Nonce resolution matches the Go signer: if the tx's nonce is `None` or
    /// `Some(-1)`, a fresh nonce is fetched via `GET /nextNonce`; otherwise the
    /// supplied value is used. `expired_at == 0` defaults to
    /// `now + DEFAULT_EXPIRE_TIME_MS`. A non-200 server response is returned as
    /// [`ApiError::Api`].
    pub async fn send_tx<T: TxInfo>(&self, tx: &mut T) -> Result<Value> {
        // Validate first (before injecting identity), so bad input fails fast.
        tx.validate().map_err(ApiError::Validation)?;
        tx.set_identity(self.account_index, self.api_key_index);

        // One retry, and only for a nonce rejection. The retry re-allocates a
        // nonce and re-signs; after that the server's complaint is treated as
        // real rather than as a stale local view, because a second consecutive
        // nonce rejection usually means someone else holds the key.
        let mut attempt = 0u8;
        loop {
            let nonce = self.resolve_nonce(tx.nonce()).await?;
            tx.set_nonce(nonce);

            // Resolve expiry (idempotent once resolved: a non-zero value is kept).
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
            tx.set_expired_at(resolve_expired_at(now, tx.expired_at()));

            match self.submit_signed(tx).await {
                Ok(response) => return Ok(response),
                Err(e) if attempt == 0 && is_nonce_rejection(&e) => {
                    log::warn!(
                        "server rejected nonce {nonce} ({e}); resynchronising from the server and                          retrying once"
                    );
                    self.nonce_alloc.invalidate();
                    tx.set_nonce(-1);
                    attempt += 1;
                }
                Err(e) => {
                    // Measured live (mainnet): the venue's nonce is **strictly sequential** and a
                    // refusal of any kind leaves its expected value untouched — the transaction was
                    // not applied, so its nonce was not consumed. Our allocator has already advanced
                    // past it, so the next submission would be a gap and every order after it would
                    // be refused `21104` too. Drop the cached stream instead of wedging the key; the
                    // next call re-reads `/nextNonce` (one GET, ~11 ms) and picks up the right value.
                    self.nonce_alloc.invalidate();
                    return Err(e);
                }
            }
        }
    }

    /// Sign the (already validated, nonce- and expiry-resolved) transaction and
    /// POST it. Split out of [`send_tx`](Self::send_tx) so the nonce retry can
    /// re-sign without repeating identity/expiry resolution.
    async fn submit_signed<T: TxInfo>(&self, tx: &T) -> Result<Value> {
        // Compute the signed message hash and sign it.
        let message_hash = tx.message_hash(self.chain_id);
        let signature = self.key_manager.sign(&message_hash)?;
        // 80 bytes for Schnorr, 64 for ECDSA - the length is the scheme.
        let sig_base64 = base64::engine::general_purpose::STANDARD.encode(signature.as_bytes());

        let tx_json = serde_json::to_string(&tx.to_tx_json(&sig_base64))?;
        let tx_type_str = tx.tx_type().to_string();

        let response = self
            .client
            .post(format!("{}/api/v1/sendTx", self.base_url))
            .form(&[
                ("tx_type", tx_type_str.as_str()),
                ("tx_info", tx_json.as_str()),
                ("price_protection", "true"),
            ])
            .send()
            .await?;

        // Deliberately **not** `error_for_status()`: the rejections this method
        // has to reason about (`nonce`, `invalid signature`) can arrive either as
        // a JSON body with `code != 200` on an HTTP 200, or as an HTTP 4xx whose
        // body still names the code. Parsing the body either way keeps the code
        // visible to `is_nonce_rejection`, which is what decides whether a
        // resync-and-retry is safe; an early status error would erase it and
        // turn a recoverable nonce collision into a hard failure.
        //
        // Who said `code` decides what it means, so the code and the status are read
        // as two separate claims rather than one from the other:
        //
        // - a body `code` (a number, or a quoted one) on a non-5xx status is the venue
        //   itself answering, so it is a refusal and is reported through
        //   `venue_error_message`. `session::classify_rest` reads that shape as "did not
        //   execute", which is what a refusal means, and 4xx nonce rejections have to
        //   keep arriving in it for `is_nonce_rejection` to see them.
        // - a 5xx is the edge failing, not the matching engine. Deriving a code from the
        //   status turned `504` + `null` into `Lighter error (code 504)` — "the venue
        //   refused it, resubmit" — precisely when the transaction may have been applied
        //   and the answer lost. A double fill costs more than a reconcile, so a 5xx is
        //   never read as a refusal, not even when a proxy invents a `{"code":504}` body.
        // - likewise a non-2xx with no code at all: the status is the whole of the
        //   evidence, and inventing a code for it claims more than we know.
        // - a 2xx with no code, a non-object body, or `code == 200` is an acknowledgement.
        let status = response.status();
        let body = response.text().await.map_err(|error| {
            ApiError::Api(format!(
                "sendTx reply was not JSON (HTTP {status}): {error}"
            ))
        })?;
        let response = serde_json::from_str::<Value>(&body).map_err(|error| {
            ApiError::Api(format!(
                "sendTx reply was not JSON (HTTP {status}): {error}"
            ))
        })?;

        if status.is_server_error() {
            return Err(ApiError::Api(status_error_message(status, &body)));
        }
        // `200` is not a refusal; a non-200 code is one whatever the status line says.
        if let Some(code) = venue_code_of(&response).filter(|code| *code != 200) {
            let message = response["message"].as_str().unwrap_or("unknown error");
            return Err(ApiError::Api(venue_error_message(code, message)));
        }
        if status.is_success() {
            return Ok(response);
        }
        // A success-shaped or codeless body on a non-2xx: the status is all we know, and
        // it does not say the venue saw the transaction.
        Err(ApiError::Api(status_error_message(status, &body)))
    }

    /// Resolve a nonce for the next transaction.
    ///
    /// An explicit `Some(n)` with `n != -1` is used as given (matching Go's
    /// `FullFillDefaultOps`), and is also fed to the allocator so later automatic
    /// allocations cannot collide with it. Otherwise the allocator hands out the
    /// next local value, fetching from `/nextNonce` only when it has none.
    ///
    /// The difference from a per-send fetch is what makes concurrent sends
    /// correct: two tasks calling this simultaneously get n and n+1, not n twice.
    async fn resolve_nonce(&self, provided: Option<i64>) -> Result<i64> {
        match provided {
            Some(n) if n != -1 => {
                self.nonce_alloc.observe(n + 1);
                Ok(n)
            }
            _ => {
                self.nonce_alloc
                    .reserve(async { self.fetch_next_nonce().await })
                    .await
            }
        }
    }

    /// The nonce allocator backing [`send_tx`](Self::send_tx).
    ///
    /// Exposed so callers can [`invalidate`](NonceAllocator::invalidate) after an
    /// out-of-band send with the same key (another process, another client).
    pub fn nonce_allocator(&self) -> &NonceAllocator {
        &self.nonce_alloc
    }

    /// A shared handle to this client's nonce stream.
    ///
    /// Hand this to [`WsTradeClient::new`](crate::WsTradeClient::new) and to any other
    /// task that submits with the same `(account, api_key)`: one allocator, one nonce sequence,
    /// no `21104`. Two clients built independently for the same key each have their own stream and
    /// **will** collide.
    pub fn shared_nonce_allocator(&self) -> Arc<NonceAllocator> {
        self.nonce_alloc.clone()
    }

    /// Replace this client's nonce allocator with a shared one.
    ///
    /// Use when the REST client and a WebSocket trader must submit with the same key. Build the
    /// allocator once, hand it to both, and every submission on that key draws from one sequence.
    #[must_use]
    pub fn with_nonce_allocator(mut self, allocator: Arc<NonceAllocator>) -> Self {
        self.nonce_alloc = allocator;
        self
    }

    /// Reserve the next nonce for this key, seeding from the server on first use.
    ///
    /// Exposed so a caller can complete nonce readiness **before** the first order instead of paying
    /// the seeding round trip inside it.
    pub async fn next_nonce(&self) -> Result<i64> {
        self.nonce_alloc
            .reserve(async { self.fetch_next_nonce().await })
            .await
    }

    /// Seed the nonce stream without consuming a value, and return the next nonce to be used.
    ///
    /// The readiness primitive: after this returns, the first order uses the venue's own next nonce
    /// instead of paying a seeding round trip inside it — and no nonce is skipped.
    pub async fn prime_nonce(&self) -> Result<i64> {
        self.nonce_alloc
            .prime(async { self.fetch_next_nonce().await })
            .await
    }

    /// Submit a transaction that is already fully prepared: identity, nonce and expiry set, signature
    /// applied inside this call.
    ///
    /// Unlike [`send_tx`](Self::send_tx) this performs **no nonce resolution and no retry**: whatever
    /// the venue answers is returned verbatim. That is what a bot needs — a silent retry after a
    /// nonce rejection hides a second writer on the key, and the caller must see it.
    pub async fn submit_signed_tx<T: TxInfo>(&self, tx: &T) -> Result<Value> {
        self.submit_signed(tx).await
    }

    /// Fetch the next nonce from `GET /api/v1/nextNonce`.
    async fn fetch_next_nonce(&self) -> Result<i64> {
        let url = format!(
            "{}/api/v1/nextNonce?account_index={}&api_key_index={}",
            self.base_url, self.account_index, self.api_key_index
        );
        let response_json: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let nonce = response_json["nonce"]
            .as_i64()
            .ok_or_else(|| ApiError::Api("Invalid nonce response format".to_string()))?;
        Ok(nonce)
    }

    /// Get a fresh nonce from the API (public; one round-trip per call).
    pub async fn get_nonce(&self) -> Result<i64> {
        self.fetch_next_nonce().await
    }

    /// Register a new **ECDSA** API key for this account (tx type 54).
    ///
    /// The transaction is authorized twice: the L2 signature comes from the
    /// *currently loaded* API key (this client's key), and the `L1Sig` comes from
    /// `l1_private_key`, the Ethereum key that owns the account. Rotating to ECDSA
    /// therefore requires both — you cannot authorize a new key with only the new
    /// key.
    ///
    /// `new_public_key` is the 33-byte compressed SEC1 public key of the key being
    /// registered (see [`signer::EcdsaKey::public_key_compressed`]).
    ///
    /// # Why this is not just `send_tx`
    ///
    /// The L1 body commits to the nonce and the expiry timestamp, so both have to
    /// be final before the L1 signature is produced. `send_tx` resolves them
    /// internally, which would leave the L1 signature covering stale values and
    /// produce a signature that verifies locally but is rejected by the sequencer.
    /// This method resolves them first, and re-derives the signer locally before
    /// spending the round trip.
    pub async fn register_ecdsa_key(
        &self,
        new_public_key: [u8; 33],
        l1_private_key: &[u8],
    ) -> Result<Value> {
        use tx::requests::ChangeEcdsaPubKeyTx;
        use tx::L1SignatureBody;

        let nonce = self.get_nonce().await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;

        let mut tx = ChangeEcdsaPubKeyTx::new(new_public_key);
        tx.set_identity(self.account_index, self.api_key_index);
        tx.set_nonce(nonce);
        tx.set_expired_at(resolve_expired_at(now, 0));

        let l1_key = signer::EcdsaKey::from_bytes(l1_private_key)
            .map_err(|e| ApiError::Validation(format!("invalid L1 private key: {e}")))?;
        let body = tx.l1_signature_body(self.chain_id);
        let sig = l1_key
            .sign_l1_message_bytes(body.as_bytes())
            .map_err(|e| ApiError::Validation(format!("L1 signing failed: {e}")))?;

        // Prove the signature recovers to our own key before sending. A local
        // mismatch is a bug in this method; a server rejection is instead
        // indistinguishable from having used the wrong L1 key, and much slower to
        // diagnose.
        let recovered = signer::EcdsaKey::recover_l1_signer(body.as_bytes(), &sig)
            .map_err(|e| ApiError::Validation(format!("L1 recovery failed: {e}")))?;
        if recovered != l1_key.public_key_compressed() {
            return Err(ApiError::Validation(
                "L1 signature did not recover to the signing key".to_string(),
            ));
        }
        tx.l1_sig = Some(format!("0x{}", hex::encode(sig)));

        self.send_tx(&mut tx).await
    }

    /// Generate a 12-byte random nonce converted to i64. Uses a
    /// cryptographically secure RNG.
    pub fn generate_random_nonce() -> i64 {
        use rand::RngCore;
        let mut rng = rand::thread_rng();
        let mut bytes = [0u8; 12];
        rng.fill_bytes(&mut bytes);
        let mut nonce_bytes = [0u8; 8];
        nonce_bytes.copy_from_slice(&bytes[..8]);
        i64::from_le_bytes(nonce_bytes)
    }

    /// Build a Lighter auth token valid `expiry_seconds` from now.
    pub fn create_auth_token(&self, expiry_seconds: i64) -> Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let deadline = now + expiry_seconds;
        self.key_manager
            .create_auth_token(deadline, self.account_index, self.api_key_index)
            .map_err(ApiError::Signer)
    }

    // ─────────────────────────────────────────────────────────────────────
    // Ergonomic high-level wrappers (build a tx struct → send_tx)
    // ─────────────────────────────────────────────────────────────────────

    /// Create an order.
    pub async fn create_order(&self, order: tx::CreateOrderTx) -> Result<Value> {
        let mut order = order;
        self.send_tx(&mut order).await
    }

    /// Convenience: create a market order (IOC, no trigger, nil expiry).
    ///
    /// `reduce_only` is a required argument, and there is deliberately no default:
    ///
    /// - `true` — the order may only shrink an existing position. It cannot open one, so a
    ///   stale, rounded or already-partially-filled close cannot flip the position. Use this
    ///   for every close/reduce path.
    /// - `false` — the order may open or add to a position. Use it only where opening is the
    ///   intent.
    ///
    /// A default would have to pick one of those two opposite behaviours for every caller, and
    /// whichever it picked would be invisible at the call site. That is exactly the bug this
    /// parameter replaces: `reduce_only` was hardcoded `false` here, so a bot that closed with a
    /// market order sent an order that could open the opposite position whenever the size was
    /// stale, rounded, or had already been partially filled elsewhere.
    pub async fn create_market_order(
        &self,
        market_index: i16,
        client_order_index: i64,
        base_amount: i64,
        avg_execution_price: u32,
        is_ask: bool,
        reduce_only: bool,
    ) -> Result<Value> {
        self.create_order(tx::CreateOrderTx::new(
            market_index,
            client_order_index,
            base_amount,
            avg_execution_price,
            is_ask,
            tx::constants::ORDER_TYPE_MARKET,
            tx::constants::TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            reduce_only,
            0,
            0,
        ))
        .await
    }

    /// Cancel a single order by market + order index.
    pub async fn cancel_order(&self, market_index: i16, order_index: i64) -> Result<Value> {
        let mut tx = tx::CancelOrderTx::new(market_index, order_index);
        self.send_tx(&mut tx).await
    }

    /// Cancel all orders (or schedule/abort a scheduled cancel).
    pub async fn cancel_all_orders(&self, time_in_force: u8, time: i64) -> Result<Value> {
        let mut tx = tx::CancelAllOrdersTx::new(time_in_force, time);
        self.send_tx(&mut tx).await
    }

    /// Modify an existing order.
    pub async fn modify_order(&self, request: tx::ModifyOrderTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Change the account's L2 public key (requires an L1 signature; set
    /// `tx.l1_sig` before submitting).
    pub async fn change_api_key(&self, new_public_key: [u8; 40]) -> Result<Value> {
        let mut tx = tx::ChangePubKeyTx::new(new_public_key);
        self.send_tx(&mut tx).await
    }

    /// Update leverage for a market. `leverage` is converted to
    /// `InitialMarginFraction = 10_000 / leverage`.
    pub async fn update_leverage(
        &self,
        market_index: i16,
        leverage: u16,
        margin_mode: u8,
    ) -> Result<Value> {
        let mut tx = tx::UpdateLeverageTx::from_leverage(market_index, leverage, margin_mode);
        self.send_tx(&mut tx).await
    }

    /// Transfer USDC between accounts using the default perps→perps route.
    pub async fn transfer(&self, request: tx::TransferTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Transfer an asset between arbitrary route types (perps/spot).
    #[allow(clippy::too_many_arguments)]
    pub async fn transfer_with_routes(
        &self,
        to_account_index: i64,
        asset_index: i16,
        from_route_type: u8,
        to_route_type: u8,
        amount: i64,
        usdc_fee: i64,
        memo: [u8; 32],
    ) -> Result<Value> {
        self.transfer(tx::TransferTx::new(
            to_account_index,
            asset_index,
            from_route_type,
            to_route_type,
            amount,
            usdc_fee,
            memo,
        ))
        .await
    }

    /// Withdraw USDC from L2 to L1 (perps route, USDC asset).
    pub async fn withdraw_usdc(&self, amount: u64) -> Result<Value> {
        let mut tx = tx::WithdrawTx::new_usdc(amount);
        self.send_tx(&mut tx).await
    }

    /// Withdraw an arbitrary asset/route.
    pub async fn withdraw(&self, request: tx::WithdrawTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Create a sub account.
    pub async fn create_sub_account(&self) -> Result<Value> {
        let mut tx = tx::CreateSubAccountTx::new();
        self.send_tx(&mut tx).await
    }

    /// Create a public pool.
    pub async fn create_public_pool(&self, request: tx::CreatePublicPoolTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Update a public pool.
    pub async fn update_public_pool(&self, request: tx::UpdatePublicPoolTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Mint shares in a public pool.
    pub async fn mint_shares(&self, request: tx::MintSharesTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Burn shares from a public pool.
    pub async fn burn_shares(&self, request: tx::BurnSharesTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Stake assets into a staking pool.
    pub async fn stake_assets(&self, request: tx::StakeAssetsTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Unstake assets from a staking pool.
    pub async fn unstake_assets(&self, request: tx::UnstakeAssetsTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Approve an integrator for fee sharing (requires an L1 signature; set
    /// `tx.l1_sig` before submitting).
    pub async fn approve_integrator(&self, request: tx::ApproveIntegratorTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Update margin for isolated margin positions.
    pub async fn update_margin(&self, request: tx::UpdateMarginTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    /// Update account config (e.g. UTA trading mode).
    pub async fn update_account_config(&self, account_trading_mode: u8) -> Result<Value> {
        let mut tx = tx::UpdateAccountConfigTx::new(account_trading_mode);
        self.send_tx(&mut tx).await
    }

    /// Update an account asset's margin mode (tx type 42 — new, Go parity).
    pub async fn update_account_asset_config(
        &self,
        asset_index: i16,
        asset_margin_mode: u8,
    ) -> Result<Value> {
        let mut tx = tx::UpdateAccountAssetConfigTx::new(asset_index, asset_margin_mode);
        self.send_tx(&mut tx).await
    }

    /// Create grouped orders (OCO/OTO/OTOCO).
    pub async fn create_grouped_orders(&self, request: tx::CreateGroupedOrdersTx) -> Result<Value> {
        let mut tx = request;
        self.send_tx(&mut tx).await
    }

    // ─────────────────────────────────────────────────────────────────────
    // Account / key accessors
    // ─────────────────────────────────────────────────────────────────────

    /// Get account index.
    pub fn account_index(&self) -> i64 {
        self.account_index
    }

    /// Get API key index.
    pub fn api_key_index(&self) -> u8 {
        self.api_key_index
    }

    /// Get key manager (for auth token generation / offline signing).
    pub fn key_manager(&self) -> &KeyManager {
        &self.key_manager
    }

    /// Check that the local key is the one registered for this account.
    ///
    /// `GET /api/v1/apikeys` is a **public** endpoint — verified live, it answers
    /// without a token — so this needs no auth header and costs one GET. The
    /// legacy `/api/v1/apiKey` spelling is gone from the venue (it answers 403 to
    /// everything, which read as "auth problem" rather than "no such path"); the
    /// endpoint is `/apikeys`, plural.
    ///
    /// A mismatch is unrecoverable at signing time — every signature is rejected —
    /// so check once at startup rather than discovering it on the first order.
    pub async fn check_api_key(&self) -> Result<()> {
        let url = format!(
            "{}/api/v1/apikeys?account_index={}&api_key_index={}",
            self.base_url, self.account_index, self.api_key_index
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: AccountApiKeys = serde_json::from_value(v).map_err(ApiError::Json)?;

        let local_pubkey_hex = hex::encode(self.key_manager.public_key_bytes());
        let target = self.api_key_index;
        let key = wrapper
            .api_keys
            .iter()
            .find(|key| key.api_key_index == Some(target) || wrapper.api_keys.len() == 1)
            .ok_or_else(|| {
                ApiError::Api(format!(
                    "account {} has no API key with index {target} registered",
                    self.account_index
                ))
            })?;

        let server_pubkey = key.public_key.as_deref().unwrap_or_default();
        let server_pubkey_clean = server_pubkey.strip_prefix("0x").unwrap_or(server_pubkey);
        if server_pubkey_clean == local_pubkey_hex {
            return Ok(());
        }
        Err(ApiError::Api(format!(
            "private key does not match the one on Lighter. ownPubKey: {} registered: {}",
            local_pubkey_hex, server_pubkey
        )))
    }

    /// Fetch full account details.
    ///
    /// OpenAPI: `GET /api/v1/account?by=index&value=<idx>`.
    pub async fn get_account(&self, account_index: i64) -> Result<Account> {
        let url = format!(
            "{}/api/v1/account?by=index&value={}",
            self.base_url, account_index
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: DetailedAccounts = serde_json::from_value(v).map_err(ApiError::Json)?;
        let mut account = wrapper.accounts.into_iter().next().ok_or_else(|| {
            ApiError::Api("account response did not contain any accounts".to_string())
        })?;
        if account.account_index == 0 {
            if let Some(idx) = account.index {
                account.account_index = idx;
            }
        }
        Ok(account)
    }

    /// Fetch the currently-authenticated account (uses `self.account_index`).
    pub async fn get_my_account(&self) -> Result<Account> {
        self.get_account(self.account_index).await
    }

    /// Fetch the exchange health / status document.
    ///
    /// OpenAPI: `GET /`.
    pub async fn get_status(&self) -> Result<Status> {
        let url = format!("{}/", self.base_url.trim_end_matches('/'));
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch root deployment info such as the core contract address.
    ///
    /// OpenAPI: `GET /info`.
    pub async fn get_info(&self) -> Result<ZkLighterInfo> {
        let url = format!("{}/info", self.base_url.trim_end_matches('/'));
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch account limits.
    ///
    /// OpenAPI: `GET /api/v1/accountLimits?account_index=<idx>&auth=<token>`.
    pub async fn get_account_limits(&self, account_index: i64) -> Result<AccountLimits> {
        let path = format!("/api/v1/accountLimits?account_index={account_index}");
        let auth = self.create_auth_token(600)?;
        let v: Value = self
            .authed_get_opt(&path, Some(&auth))?
            .send_guarded()
            .await?
            .json()
            .await?;
        let mut limits: AccountLimits = serde_json::from_value(v).map_err(ApiError::Json)?;
        limits.account_index = account_index;
        Ok(limits)
    }

    /// Fetch lightweight account metadata.
    ///
    /// OpenAPI: `GET /api/v1/accountMetadata?by=index&value=<idx>&auth=<token>`.
    pub async fn get_account_metadata(&self, account_index: i64) -> Result<AccountMetadata> {
        let auth = self.create_auth_token(600)?;
        let url = format!(
            "{}/api/v1/accountMetadata?by=index&value={}&auth={}",
            self.base_url,
            account_index,
            urlencoding::encode(&auth)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let metas: AccountMetadatas = serde_json::from_value(v).map_err(ApiError::Json)?;
        metas.account_metadatas.into_iter().next().ok_or_else(|| {
            ApiError::Api("account_metadata response did not contain any records".to_string())
        })
    }

    /// Look up all sub-accounts by L1 address.
    pub async fn get_accounts_by_l1_address(
        &self,
        l1_address: &str,
    ) -> Result<Vec<AccountMetadata>> {
        let url = format!(
            "{}/api/v1/accountsByL1Address?l1_address={}",
            self.base_url,
            urlencoding::encode(l1_address)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let arr = if v.is_array() {
            v
        } else if v.get("sub_accounts").is_some() {
            v["sub_accounts"].clone()
        } else {
            v["accounts"].clone()
        };
        let accounts: Vec<Account> = serde_json::from_value(arr).map_err(ApiError::Json)?;
        Ok(accounts
            .into_iter()
            .map(|a| AccountMetadata {
                account_index: a.index.unwrap_or(a.account_index),
                name: a.name,
                description: None,
                can_invite: None,
                referral_points_percentage: None,
                created_at: None,
                // `/accountsByL1Address` returns accounts, not their metadata:
                // these fields are only populated by `/accountMetadata`.
                can_rfq: None,
                can_rfq_market_ids: Vec::new(),
                agent_enabled: None,
                metadata: None,
            })
            .collect())
    }

    /// Fetch all order books.
    ///
    /// OpenAPI: `GET /api/v1/orderBooks`.
    pub async fn get_order_books(&self) -> Result<Vec<OrderBook>> {
        let url = format!("{}/api/v1/orderBooks", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: OrderBooks = serde_json::from_value(v).map_err(ApiError::Json)?;
        Ok(wrapper.order_books)
    }

    /// Fetch API keys for an account.
    ///
    /// OpenAPI: `GET /api/v1/apikeys?account_index=<idx>&api_key_index=<key>`.
    pub async fn get_api_keys(
        &self,
        account_index: i64,
        api_key_index: Option<u8>,
    ) -> Result<Vec<ApiKeyInfo>> {
        let url = format!(
            "{}/api/v1/apikeys?account_index={}&api_key_index={}",
            self.base_url,
            account_index,
            api_key_index.unwrap_or(255)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;

        if v.is_array() {
            return serde_json::from_value(v).map_err(ApiError::Json);
        }

        let wrapper: AccountApiKeys = serde_json::from_value(v).map_err(ApiError::Json)?;
        Ok(wrapper.api_keys)
    }

    /// Fetch maker-only API key indexes.
    ///
    /// OpenAPI: `GET /api/v1/getMakerOnlyApiKeys`.
    pub async fn get_maker_only_api_keys(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<RespGetMakerOnlyApiKeys> {
        let path = format!(
            "/api/v1/getMakerOnlyApiKeys?account_index={}",
            account_index
        );
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Set maker-only API key indexes.
    ///
    /// OpenAPI: `POST /api/v1/setMakerOnlyApiKeys`.
    pub async fn set_maker_only_api_keys(
        &self,
        account_index: i64,
        api_key_indexes: &[u16],
        authorization: Option<&str>,
    ) -> Result<RespSetMakerOnlyApiKeys> {
        // Both fields are form strings; `api_key_indexes` is a JSON-encoded array
        // carried as one value, which is what the reference client sends. Use
        // urlencoded form, not multipart: every other POST on this venue is
        // urlencoded and the array field needs no file-part encoding.
        let form = [
            ("account_index", account_index.to_string()),
            (
                "api_key_indexes",
                serde_json::to_string(api_key_indexes).unwrap_or_else(|_| "[]".to_string()),
            ),
        ];

        let v: Value = self
            .authed_post_opt("/api/v1/setMakerOnlyApiKeys", authorization)?
            .form(&form)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch partner statistics for an account.
    ///
    /// OpenAPI: `GET /api/v1/partnerStats`. The spec declares **no** auth
    /// parameter for this path, so no token is minted: nothing authenticated is
    /// derived from it, and a token in the URL would leak into access logs. An
    /// explicitly supplied token is still forwarded as a header, unchanged.
    pub async fn partner_stats(
        &self,
        account_index: i64,
        start_timestamp: Option<i64>,
        end_timestamp: Option<i64>,
        authorization: Option<&str>,
    ) -> Result<PartnerStats> {
        let mut path = format!("/api/v1/partnerStats?account_index={}", account_index);
        if let Some(start_timestamp) = start_timestamp {
            path.push_str(&format!("&start_timestamp={}", start_timestamp));
        }
        if let Some(end_timestamp) = end_timestamp {
            path.push_str(&format!("&end_timestamp={}", end_timestamp));
        }
        let v: Value =
            Self::with_authorization(self.client.get(self.endpoint(&path)), authorization)
                .send_guarded()
                .await?
                .json()
                .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch account PnL time-series data.
    ///
    /// OpenAPI: `GET /api/v1/pnl?by=index&value=<idx>`. The token is sent as the
    /// `authorization` header (optional in the spec).
    pub async fn get_pnl(
        &self,
        account_index: i64,
        resolution: &str,
        start_timestamp: i64,
        end_timestamp: i64,
        count_back: u32,
        ignore_transfers: Option<bool>,
    ) -> Result<AccountPnL> {
        let path = format!(
            "/api/v1/pnl?by=index&value={}&resolution={}&start_timestamp={}&end_timestamp={}&count_back={}&ignore_transfers={}",
            account_index,
            urlencoding::encode(resolution),
            start_timestamp,
            end_timestamp,
            count_back,
            ignore_transfers.unwrap_or(false)
        );
        let v: Value = self
            .authed_get(&path, &self.create_auth_token(600)?)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch order-book metadata for one market.
    ///
    /// OpenAPI: `GET /api/v1/orderBooks?market_id=<idx>`.
    pub async fn get_order_book(&self, market_index: u32) -> Result<OrderBook> {
        let url = format!(
            "{}/api/v1/orderBooks?market_id={}",
            self.base_url, market_index
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: OrderBooks = serde_json::from_value(v).map_err(ApiError::Json)?;
        wrapper.order_books.into_iter().next().ok_or_else(|| {
            ApiError::Api("order_books response did not contain any market".to_string())
        })
    }

    /// Fetch detailed configuration for a market / order book.
    ///
    /// OpenAPI: `GET /api/v1/orderBookDetails?market_id=<idx>`.
    pub async fn get_order_book_details(&self, market_index: u32) -> Result<OrderBookDetails> {
        let url = format!(
            "{}/api/v1/orderBookDetails?market_id={}",
            self.base_url, market_index
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: OrderBookDetailsResponse =
            serde_json::from_value(v).map_err(ApiError::Json)?;
        wrapper
            .order_book_details
            .into_iter()
            .next()
            .ok_or_else(|| {
                ApiError::Api("order_book_details response did not contain any market".to_string())
            })
    }

    /// Fetch all active (open) orders for an account.
    ///
    /// OpenAPI: `GET /api/v1/accountActiveOrders?account_index=<idx>&market_id=<id>`.
    /// The token is sent as the `authorization` header.
    ///
    /// `market_index: None` means **all markets** and is sent by **omitting
    /// `market_id`**, which is the venue's documented meaning of the parameter
    /// being absent: the vendored spec marks `market_id` optional with "If not
    /// specified, returns active orders for all markets", and the official Python
    /// client omits it when its argument is `None` (`order_api.py`:
    /// `if market_id is not None: _query_params.append(...)`).
    ///
    /// Do not "restore" the spec's advertised default, `market_id=255`. `255` is
    /// `NIL_MARKET_INDEX`, a placeholder, **not** a wildcard the venue expands, and
    /// the two readings are not interchangeable in practice: a live harness that
    /// passed `None` (→ `255`) counted one resting order where a `market_id=0`
    /// read counted none, and took that disagreement for a dirty account. Omission
    /// asks the question the spec documents. `Some(idx)` filters to one market, and
    /// nothing else on this endpoint means "all".
    pub async fn get_account_active_orders(
        &self,
        account_index: i64,
        market_index: Option<u32>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<Order>> {
        let mut path = format!(
            "/api/v1/accountActiveOrders?account_index={}",
            account_index
        );
        if let Some(market_index) = market_index {
            path.push_str(&format!("&market_id={}", market_index));
        }
        if let Some(l) = limit {
            path.push_str(&format!("&limit={}", l));
        }
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get(&path, &self.create_auth_token(600)?)
            .send_guarded()
            .await?
            .json()
            .await?;
        let orders: Orders = serde_json::from_value(v).map_err(ApiError::Json)?;
        Ok(Page {
            items: orders.orders,
            cursor: orders.next_cursor.map(|n| Cursor {
                next: Some(n),
                has_next: None,
            }),
        })
    }

    /// Fetch inactive (filled/cancelled) orders for an account.
    ///
    /// `market_index: None` omits `market_id` (all markets) for the same reason as
    /// [`get_account_active_orders`](Self::get_account_active_orders): `255` is a
    /// placeholder index, not the "all markets" the spec's default implies.
    ///
    /// OpenAPI: `GET /api/v1/accountInactiveOrders`.
    pub async fn get_account_inactive_orders(
        &self,
        account_index: i64,
        market_index: Option<u32>,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<Order>> {
        let mut path = format!(
            "/api/v1/accountInactiveOrders?account_index={}&limit={}",
            account_index,
            limit.unwrap_or(20)
        );
        if let Some(market_index) = market_index {
            path.push_str(&format!("&market_id={}", market_index));
        }
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get(&path, &self.create_auth_token(600)?)
            .send_guarded()
            .await?
            .json()
            .await?;
        let orders: Orders = serde_json::from_value(v).map_err(ApiError::Json)?;
        Ok(Page {
            items: orders.orders,
            cursor: orders.next_cursor.map(|n| Cursor {
                next: Some(n),
                has_next: None,
            }),
        })
    }

    /// Fetch recent trades for a market.
    ///
    /// OpenAPI: `GET /api/v1/recentTrades?market_id=<idx>&limit=<n>`.
    pub async fn get_recent_trades(
        &self,
        market_index: u32,
        limit: Option<u32>,
    ) -> Result<Vec<Trade>> {
        let url = format!(
            "{}/api/v1/recentTrades?market_id={}&limit={}",
            self.base_url,
            market_index,
            limit.unwrap_or(50)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: Trades = serde_json::from_value(v).map_err(ApiError::Json)?;
        Ok(wrapper.trades)
    }

    /// Fetch paginated trade history for a market.
    ///
    /// OpenAPI: `GET /api/v1/trades`.
    ///
    /// `sort_by` is **required** by the venue: without it the call answers
    /// `400 {"code":20001,"message":"invalid param "}` (measured live on mainnet,
    /// 2026-12-12). The SDK sends `sort_by=timestamp`; every other parameter the
    /// spec declares (`sort_dir`, `type`, `role`, `market_type`, `aggregate`,
    /// `from`, `ask_filter`, …) carries a venue default, and a page fetched with
    /// only `market_id` + `limit` + `sort_by` + `cursor` was measured to continue
    /// correctly, so none of them are sent.
    pub async fn get_trades(
        &self,
        market_index: u32,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<Trade>> {
        let mut url = format!(
            "{}/api/v1/trades?market_id={}&limit={}&sort_by=timestamp",
            self.base_url,
            market_index,
            limit.unwrap_or(100)
        );
        if let Some(c) = cursor {
            url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let wrapper: Trades = serde_json::from_value(v).map_err(ApiError::Json)?;
        Ok(Page {
            items: wrapper.trades,
            cursor: wrapper.next_cursor.map(|next| Cursor {
                next: Some(next),
                has_next: None,
            }),
        })
    }

    /// Fetch OHLCV candlestick data for a market.
    ///
    /// OpenAPI: `GET /api/v1/candles`.
    pub async fn get_candles(
        &self,
        market_index: u32,
        resolution: u32,
        start_time: Option<i64>,
        end_time: Option<i64>,
        limit: Option<u32>,
        set_timestamp_to_end: Option<bool>,
    ) -> Result<Vec<Candle>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let start = start_time.unwrap_or(now - 86_400);
        let end = end_time.unwrap_or(now);
        let count_back = limit.unwrap_or(200);
        let resolution = Self::resolution_to_str(resolution);
        let url = format!(
            "{}/api/v1/candles?market_id={}&resolution={}&start_timestamp={}&end_timestamp={}&count_back={}",
            self.base_url,
            market_index,
            resolution,
            start,
            end,
            count_back
        );
        let mut url = url;
        if let Some(set_timestamp_to_end) = set_timestamp_to_end {
            url.push_str(&format!("&set_timestamp_to_end={}", set_timestamp_to_end));
        }
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let arr = v
            .get("c")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        let candles = arr
            .into_iter()
            .map(|x| Candle {
                timestamp: x.get("t").and_then(|v| v.as_i64()).unwrap_or_default(),
                open: Self::value_to_string(x.get("o").or_else(|| x.get("O"))),
                open_raw: x
                    .get("O")
                    .or_else(|| x.get("o"))
                    .map(|value| Self::value_to_string(Some(value))),
                high: Self::value_to_string(x.get("h").or_else(|| x.get("H"))),
                high_raw: x
                    .get("H")
                    .or_else(|| x.get("h"))
                    .map(|value| Self::value_to_string(Some(value))),
                low: Self::value_to_string(x.get("l").or_else(|| x.get("L"))),
                low_raw: x
                    .get("L")
                    .or_else(|| x.get("l"))
                    .map(|value| Self::value_to_string(Some(value))),
                close: Self::value_to_string(x.get("c").or_else(|| x.get("C"))),
                close_raw: x
                    .get("C")
                    .or_else(|| x.get("c"))
                    .map(|value| Self::value_to_string(Some(value))),
                volume: Self::value_to_string(x.get("v").or_else(|| x.get("V"))),
                volume_raw: x
                    .get("V")
                    .or_else(|| x.get("v"))
                    .map(|value| Self::value_to_string(Some(value))),
                last_trade_id: x.get("i").and_then(|value| value.as_i64()),
                resolution: Some(resolution.to_string()),
            })
            .collect();
        Ok(candles)
    }

    /// Fetch historical funding values for a market.
    ///
    /// OpenAPI: `GET /api/v1/fundings`.
    pub async fn get_fundings(
        &self,
        _account_index: i64,
        market_index: Option<u32>,
        limit: Option<u32>,
        _cursor: Option<&str>,
    ) -> Result<Page<FundingEntry>> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let start = now - 86_400;
        let market_id = market_index.unwrap_or(0);
        let count_back = limit.unwrap_or(200);
        let url = format!(
            "{}/api/v1/fundings?market_id={}&resolution=1h&start_timestamp={}&end_timestamp={}&count_back={}",
            self.base_url,
            market_id,
            start,
            now,
            count_back
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let items =
            serde_json::from_value(v.get("fundings").cloned().unwrap_or(Value::Array(vec![])))
                .map_err(ApiError::Json)?;
        Ok(Page {
            items,
            cursor: None,
        })
    }

    /// Fetch funding rates across markets.
    ///
    /// OpenAPI: `GET /api/v1/funding-rates`.
    ///
    /// The vendored OpenAPI spec declares **no query parameters** for this endpoint. The filters are
    /// therefore forwarded on the query string rather than silently dropped: a discarded
    /// `market_index` would hand back every market's rates and read as a bug in the caller. If the
    /// server does not recognise them they are ignored upstream — which is what this method used to
    /// do unconditionally, just invisibly.
    pub async fn get_funding_rates(
        &self,
        market_index: u32,
        limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<FundingRate>> {
        let mut params = vec![format!("market_index={market_index}")];
        if let Some(limit) = limit {
            params.push(format!("limit={limit}"));
        }
        if let Some(cursor) = cursor {
            params.push(format!("cursor={}", urlencoding::encode(cursor)));
        }
        let url = format!(
            "{}/api/v1/funding-rates?{}",
            self.base_url,
            params.join("&")
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let items = serde_json::from_value(
            v.get("funding_rates")
                .cloned()
                .unwrap_or(Value::Array(vec![])),
        )
        .map_err(ApiError::Json)?;
        Ok(Page {
            items,
            cursor: None,
        })
    }

    /// Fetch deposit history for an account.
    ///
    /// OpenAPI: `GET /api/v1/deposit/history`.
    pub async fn get_deposit_history(
        &self,
        account_index: i64,
        _limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<DepositHistoryItem>> {
        let auth = self.create_auth_token(600)?;
        let account = self.get_account(account_index).await?;
        let l1_address = account.l1_address.ok_or_else(|| {
            ApiError::Api("account response did not include l1_address".to_string())
        })?;
        let mut path = format!(
            "/api/v1/deposit/history?account_index={}&l1_address={}",
            account_index,
            urlencoding::encode(&l1_address)
        );
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get(&path, &auth)
            .send_guarded()
            .await?
            .json()
            .await?;
        Self::parse_page(v, "deposits")
    }

    /// Fetch withdrawal history for an account.
    ///
    /// OpenAPI: `GET /api/v1/withdraw/history`.
    pub async fn get_withdraw_history(
        &self,
        account_index: i64,
        _limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<WithdrawHistoryItem>> {
        let auth = self.create_auth_token(600)?;
        let mut path = format!("/api/v1/withdraw/history?account_index={}", account_index);
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get(&path, &auth)
            .send_guarded()
            .await?
            .json()
            .await?;
        Self::parse_page(v, "withdraws")
    }

    /// Fetch transfer history for an account.
    ///
    /// OpenAPI: `GET /api/v1/transfer/history`.
    pub async fn get_transfer_history(
        &self,
        account_index: i64,
        _limit: Option<u32>,
        cursor: Option<&str>,
    ) -> Result<Page<TransferHistoryItem>> {
        let auth = self.create_auth_token(600)?;
        let mut path = format!("/api/v1/transfer/history?account_index={}", account_index);
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get(&path, &auth)
            .send_guarded()
            .await?
            .json()
            .await?;
        Self::parse_page(v, "transfers")
    }

    /// Fetch a single transaction by its L2 hash.
    ///
    /// OpenAPI: `GET /api/v1/tx?by=hash&value=<hash>`.
    pub async fn get_transaction(&self, tx_hash: &str) -> Result<EnrichedTx> {
        let url = format!(
            "{}/api/v1/tx?by=hash&value={}",
            self.base_url,
            urlencoding::encode(tx_hash)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch a transaction by its L1 (Ethereum) tx hash.
    ///
    /// OpenAPI: `GET /api/v1/txFromL1TxHash?hash=<hash>`.
    pub async fn get_transaction_by_l1_hash(&self, l1_tx_hash: &str) -> Result<EnrichedTx> {
        let url = format!(
            "{}/api/v1/txFromL1TxHash?hash={}",
            self.base_url,
            urlencoding::encode(l1_tx_hash)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch historical transactions for an account.
    ///
    /// Corresponds to `GET /api/v1/accountTxs`. Parameter contract, taken from the
    /// repository's own OpenAPI document (`lighter-python/openapi.json`) rather than from
    /// a memory of it:
    ///
    /// | param | in | required | type |
    /// |---|---|---|---|
    /// | `limit` | query | **yes** | int, 1..=100 |
    /// | `by` | query | **yes** | string, the single enum value `account_index` |
    /// | `value` | query | **yes** | string (the account index) |
    /// | `index` | query | no | **int64** — a transaction index, not an opaque cursor |
    /// | `types` | query | no | array of uint8 |
    /// | `authorization` / `auth` | header / query | no | token |
    ///
    /// The response is `{code, message?, txs: [...]}` with `code` and `txs` required, so a
    /// body without `txs` is a protocol error here — returning an empty page for it is what
    /// used to turn a 403 (missing token) into "this account never traded".
    ///
    /// **Measured live 2026-12-12**: the 403 is not an authentication decision. With no
    /// token, with `authorization: <token>` and with `?auth=<token>` alike this path
    /// answers `403` with a CloudFront `403 ERROR` HTML page (`X-Cache: Error from
    /// cloudfront`), while `/accountMetadata`, `/feeTiers` and `/trades` answer `200` from
    /// the same connection. The block sits at the CDN/path layer, so neither transport
    /// clears it and no SDK change can; `ApiError::Http` on the 403 is the honest result.
    /// The `auth` token is still sent when the caller passes one, because the spec
    /// declares both transports and the block may be lifted.
    pub async fn get_account_transactions(
        &self,
        account_index: i64,
        limit: u32,
        index: Option<i64>,
        types: Option<&[u8]>,
        auth: Option<&str>,
    ) -> Result<Page<EnrichedTx>> {
        // `limit` is required and bounded to 1..=100 by the spec; clamping here beats a
        // 400 that names a parameter the caller did pass.
        let limit = limit.clamp(1, 100);
        let mut path =
            format!("/api/v1/accountTxs?by=account_index&value={account_index}&limit={limit}");
        if let Some(index) = index {
            path.push_str(&format!("&index={index}"));
        }
        if let Some(types) = types {
            // The spec declares an array; repeated keys are how this venue encodes them.
            for tx_type in types {
                path.push_str(&format!("&types={tx_type}"));
            }
        }
        let token = auth.map(str::to_string);

        let v: Value = {
            let mut request = self.client.get(self.endpoint(&path));
            if let Some(token) = token.as_deref() {
                request = request.header("authorization", token);
            }
            request.send_guarded().await?.json().await?
        };

        // `code` and `txs` are both required. Anything else is a protocol error, not an
        // empty result: a silent `Ok(vec![])` hides exactly the failures a bot must see.
        let txs = v.get("txs").ok_or_else(|| {
            ApiError::Json(serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "accountTxs response has no `txs` array; the endpoint returns {code, txs} and \
                 treats both as required",
            )))
        })?;
        let items: Vec<EnrichedTx> = serde_json::from_value(txs.clone()).map_err(ApiError::Json)?;
        Ok(Page {
            items,
            cursor: None,
        })
    }

    /// Fetch global exchange statistics (volume, trades, open interest).
    ///
    /// Corresponds to `GET /api/v1/exchangeStats`.
    pub async fn get_exchange_stats(&self) -> Result<ExchangeStats> {
        let url = format!("{}/api/v1/exchangeStats", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch detailed information for a specific asset.
    ///
    /// OpenAPI: `GET /api/v1/assetDetails?asset_id=<idx>`.
    pub async fn get_asset_details(&self, asset_index: u32) -> Result<AssetDetails> {
        let url = format!(
            "{}/api/v1/assetDetails?asset_id={}",
            self.base_url, asset_index
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch metadata for public pools.
    ///
    /// OpenAPI: `GET /api/v1/publicPoolsMetadata`. The token is sent as the
    /// `authorization` header (optional in the spec).
    pub async fn get_public_pools_metadata(
        &self,
        operator_account_index: Option<i64>,
    ) -> Result<Vec<PublicPoolMetadata>> {
        let auth = self.create_auth_token(600)?;
        let mut path = "/api/v1/publicPoolsMetadata?filter=all&index=0&limit=100".to_string();
        if let Some(idx) = operator_account_index {
            path.push_str(&format!("&account_index={}", idx));
        }
        let v: Value = self
            .authed_get(&path, &auth)
            .send_guarded()
            .await?
            .json()
            .await?;
        let arr = if v.is_array() {
            v
        } else if v.get("public_pools_metadata").is_some() {
            v["public_pools_metadata"].clone()
        } else if v.get("public_pools").is_some() {
            v["public_pools"].clone()
        } else {
            v.get("items").cloned().unwrap_or(Value::Array(vec![]))
        };
        serde_json::from_value(arr).map_err(ApiError::Json)
    }

    /// Fetch L1 metadata for an address.
    ///
    /// OpenAPI: `GET /api/v1/l1Metadata?l1_address=<addr>`.
    pub async fn get_l1_metadata(
        &self,
        l1_address: &str,
        authorization: Option<&str>,
    ) -> Result<L1Metadata> {
        let path = format!(
            "/api/v1/l1Metadata?l1_address={}",
            urlencoding::encode(l1_address)
        );
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch lease options published by the API.
    ///
    /// OpenAPI: `GET /api/v1/leaseOptions`.
    pub async fn get_lease_options(&self) -> Result<Vec<LeaseOption>> {
        let url = format!("{}/api/v1/leaseOptions", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        let arr = if v.is_array() {
            v
        } else if v.get("lease_options").is_some() {
            v["lease_options"].clone()
        } else if v.get("leaseOptions").is_some() {
            v["leaseOptions"].clone()
        } else {
            v.get("items").cloned().unwrap_or(Value::Array(vec![]))
        };
        serde_json::from_value(arr).map_err(ApiError::Json)
    }

    /// Fetch LIT lease history for an account.
    ///
    /// OpenAPI: `GET /api/v1/leases`.
    pub async fn get_leases(
        &self,
        account_index: i64,
        limit: Option<u32>,
        cursor: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<Page<LeaseInfo>> {
        let mut path = format!(
            "/api/v1/leases?account_index={}&limit={}",
            account_index,
            limit.unwrap_or(20)
        );
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        Self::parse_page_by_keys(v, &["leases"])
    }

    /// Fetch liquidation history for an account.
    ///
    /// OpenAPI: `GET /api/v1/liquidations`.
    pub async fn get_liquidations(
        &self,
        account_index: i64,
        limit: Option<u32>,
        market_index: Option<u32>,
        cursor: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<Page<LiquidationInfo>> {
        let mut path = format!(
            "/api/v1/liquidations?account_index={}&market_id={}&limit={}",
            account_index,
            market_index.unwrap_or(255),
            limit.unwrap_or(20)
        );
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        Self::parse_page_by_keys(v, &["liquidations", "liquidation_infos"])
    }

    /// Fetch position funding entries for an account.
    ///
    /// OpenAPI: `GET /api/v1/positionFunding`.
    pub async fn get_position_funding(
        &self,
        account_index: i64,
        limit: Option<u32>,
        market_index: Option<u32>,
        cursor: Option<&str>,
        side: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<Page<PositionFundingInfo>> {
        let mut path = format!(
            "/api/v1/positionFunding?account_index={}&market_id={}&limit={}&side={}",
            account_index,
            market_index.unwrap_or(255),
            limit.unwrap_or(20),
            urlencoding::encode(side.unwrap_or("all"))
        );
        if let Some(c) = cursor {
            path.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        Self::parse_page_by_keys(v, &["position_fundings", "position_funding", "fundings"])
    }

    /// Fetch API tokens associated with an account.
    ///
    /// OpenAPI: `GET /api/v1/tokens`.
    pub async fn get_tokens(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<Vec<ApiTokenInfo>> {
        let path = format!("/api/v1/tokens?account_index={}", account_index);
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        let arr = if v.is_array() {
            v
        } else if v.get("tokens").is_some() {
            v["tokens"].clone()
        } else if v.get("api_tokens").is_some() {
            v["api_tokens"].clone()
        } else {
            v.get("items").cloned().unwrap_or(Value::Array(vec![]))
        };
        serde_json::from_value(arr).map_err(ApiError::Json)
    }

    /// Create a scoped API token for an account.
    ///
    /// OpenAPI: `POST /api/v1/tokens/create`.
    pub async fn create_token(
        &self,
        name: &str,
        account_index: i64,
        expiry: i64,
        sub_account_access: bool,
        scopes: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        let form_data = vec![
            ("name", name.to_string()),
            ("account_index", account_index.to_string()),
            ("expiry", expiry.to_string()),
            ("sub_account_access", sub_account_access.to_string()),
            ("scopes", scopes.unwrap_or("read.*").to_string()),
        ];
        // The request body schema has no `auth` field: the token belongs in the
        // `authorization` header.
        let v: Value = self
            .authed_post_opt("/api/v1/tokens/create", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Revoke a previously created API token.
    ///
    /// OpenAPI: `POST /api/v1/tokens/revoke`.
    pub async fn revoke_token(
        &self,
        token_id: &str,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        let form_data = vec![
            ("token_id", token_id.to_string()),
            ("account_index", account_index.to_string()),
        ];
        // The token belongs in the `authorization` header, not the form body.
        let v: Value = self
            .authed_post_opt("/api/v1/tokens/revoke", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Change the account tier.
    ///
    /// OpenAPI: `POST /api/v1/changeAccountTier`.
    pub async fn change_account_tier(
        &self,
        account_index: i64,
        new_tier: &str,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        let form_data = vec![
            ("account_index", account_index.to_string()),
            ("new_tier", new_tier.to_string()),
        ];
        // The token belongs in the `authorization` header, not the form body.
        let v: Value = self
            .authed_post_opt("/api/v1/changeAccountTier", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Request faucet funds (testnet-only on most deployments).
    ///
    /// OpenAPI: `GET /api/v1/faucet`.
    pub async fn request_faucet(
        &self,
        l1_address: &str,
        do_l1_transfer: bool,
    ) -> Result<ResultCode> {
        let url = format!(
            "{}/api/v1/faucet?l1_address={}&do_l1_transfer={}",
            self.base_url,
            urlencoding::encode(l1_address),
            do_l1_transfer
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Submit a LIT lease transfer.
    ///
    /// OpenAPI: `POST /api/v1/litLease`.
    pub async fn lit_lease(
        &self,
        tx_info: &str,
        lease_amount: &str,
        duration_days: u32,
        authorization: Option<&str>,
    ) -> Result<TxHashResponse> {
        let form_data = vec![
            ("tx_info", tx_info.to_string()),
            ("lease_amount", lease_amount.to_string()),
            ("duration_days", duration_days.to_string()),
        ];
        // The token belongs in the `authorization` header, not the form body.
        let v: Value = self
            .authed_post_opt("/api/v1/litLease", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch exchange metrics for a given period/kind.
    ///
    /// OpenAPI: `GET /api/v1/exchangeMetrics`.
    ///
    /// The `(period, kind)` pair is checked locally first: the venue's accepted
    /// period set depends on the kind (`tps` takes `h|d|w|m|q|y`, every other kind
    /// takes `w|m|q|y|all`), and a mismatch is answered `400` with a message that
    /// names neither the offending value nor the periods that would work. See
    /// [`validate_exchange_metrics_params`](crate::rest::metrics::validate_exchange_metrics_params)
    /// — an unmeasured `kind` is still forwarded unvalidated, and a valid
    /// `(period, kind)` pair is sent exactly as given.
    pub async fn get_exchange_metrics(
        &self,
        period: &str,
        kind: &str,
        filter: Option<&str>,
        value: Option<&str>,
    ) -> Result<Value> {
        rest::metrics::validate_exchange_metrics_params(period, kind)?;
        let mut url = format!(
            "{}/api/v1/exchangeMetrics?period={}&kind={}",
            self.base_url,
            urlencoding::encode(period),
            urlencoding::encode(kind)
        );
        if let Some(filter) = filter {
            url.push_str(&format!("&filter={}", urlencoding::encode(filter)));
        }
        if let Some(value) = value {
            url.push_str(&format!("&value={}", urlencoding::encode(value)));
        }
        self.client
            .get(&url)
            .send_guarded()
            .await?
            .json()
            .await
            .map_err(ApiError::Http)
    }

    /// Fetch execute stats for a given period.
    ///
    /// OpenAPI: `GET /api/v1/executeStats`.
    pub async fn get_execute_stats(&self, period: &str) -> Result<Value> {
        let url = format!(
            "{}/api/v1/executeStats?period={}",
            self.base_url,
            urlencoding::encode(period)
        );
        self.client
            .get(&url)
            .send_guarded()
            .await?
            .json()
            .await
            .map_err(ApiError::Http)
    }

    /// Export account or market data in raw API shape.
    ///
    /// OpenAPI: `GET /api/v1/export`.
    #[allow(clippy::too_many_arguments)]
    pub async fn export_data(
        &self,
        export_type: &str,
        account_index: Option<i64>,
        market_index: Option<u32>,
        start_timestamp: Option<i64>,
        end_timestamp: Option<i64>,
        side: Option<&str>,
        role: Option<&str>,
        trade_type: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<Value> {
        let mut path = format!("/api/v1/export?type={}", urlencoding::encode(export_type));
        if let Some(account_index) = account_index {
            path.push_str(&format!("&account_index={}", account_index));
        }
        if let Some(market_index) = market_index {
            path.push_str(&format!("&market_id={}", market_index));
        }
        if let Some(start_timestamp) = start_timestamp {
            path.push_str(&format!("&start_timestamp={}", start_timestamp));
        }
        if let Some(end_timestamp) = end_timestamp {
            path.push_str(&format!("&end_timestamp={}", end_timestamp));
        }
        if let Some(side) = side {
            path.push_str(&format!("&side={}", urlencoding::encode(side)));
        }
        if let Some(role) = role {
            path.push_str(&format!("&role={}", urlencoding::encode(role)));
        }
        if let Some(trade_type) = trade_type {
            path.push_str(&format!("&trade_type={}", urlencoding::encode(trade_type)));
        }

        self.authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await
            .map_err(ApiError::Http)
    }

    fn resolution_to_str(resolution: u32) -> &'static str {
        match resolution {
            1 => "1m",
            5 => "5m",
            15 => "15m",
            30 => "30m",
            60 => "1h",
            240 => "4h",
            720 => "12h",
            1440 => "1d",
            10080 => "1w",
            _ => "1h",
        }
    }

    fn value_to_string(v: Option<&Value>) -> String {
        match v {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            Some(other) => other.to_string(),
            None => String::new(),
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // Authenticated request construction
    // ─────────────────────────────────────────────────────────────────────

    /// Join a `/path?query` pair onto this client's base URL.
    ///
    /// The leading `/` is required; every call site below passes an absolute
    /// API path, never a full URL.
    fn endpoint(&self, path_and_query: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path_and_query)
    }

    /// Attach a minted auth token to a request as the `authorization` header.
    ///
    /// Single choke point for token transport: `openapi.json` declares
    /// `authorization` as an `in: header` parameter on every authenticated
    /// endpoint, and the API never reads it from the query string.
    fn with_auth_header(request: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
        request.header("authorization", token)
    }

    /// Builds an authenticated GET. The token goes in the `authorization` header —
    /// the API does not read it from the query string.
    fn authed_get(&self, path_and_query: &str, token: &str) -> reqwest::RequestBuilder {
        Self::with_auth_header(self.client.get(self.endpoint(path_and_query)), token)
    }

    /// POST equivalent of [`Self::authed_get`].
    fn authed_post(&self, path_and_query: &str, token: &str) -> reqwest::RequestBuilder {
        Self::with_auth_header(self.client.post(self.endpoint(path_and_query)), token)
    }

    /// Builds an authenticated GET for a call site that also accepts an explicit
    /// caller-supplied token.
    ///
    /// An explicit token wins and keeps its pre-existing `Bearer` convention;
    /// otherwise a short-lived token is minted from this client's key and sent in
    /// the `authorization` header.
    fn authed_get_opt(
        &self,
        path_and_query: &str,
        authorization: Option<&str>,
    ) -> Result<reqwest::RequestBuilder> {
        if authorization.is_some() {
            return Ok(Self::with_authorization(
                self.client.get(self.endpoint(path_and_query)),
                authorization,
            ));
        }
        Ok(self.authed_get(path_and_query, &self.create_auth_token(600)?))
    }

    /// POST equivalent of [`Self::authed_get_opt`].
    fn authed_post_opt(
        &self,
        path_and_query: &str,
        authorization: Option<&str>,
    ) -> Result<reqwest::RequestBuilder> {
        if authorization.is_some() {
            return Ok(Self::with_authorization(
                self.client.post(self.endpoint(path_and_query)),
                authorization,
            ));
        }
        Ok(self.authed_post(path_and_query, &self.create_auth_token(600)?))
    }

    fn with_authorization(
        request: reqwest::RequestBuilder,
        authorization: Option<&str>,
    ) -> reqwest::RequestBuilder {
        if let Some(token) = authorization {
            // Verbatim, with no `Bearer ` scheme prefix. Lighter's OpenAPI spec types this header as
            // a plain string and the official Python client assigns the raw token, so inventing a
            // scheme prefix produces a header the server does not recognise. A caller who really
            // does want a scheme prefix can pass the whole `Bearer <token>` string and it is
            // forwarded unchanged.
            request.header("Authorization", token)
        } else {
            request
        }
    }

    // ─────────────────────────────────────────────────────────────────────
    // Pagination helper
    // ─────────────────────────────────────────────────────────────────────

    /// Parse paginated payloads across mixed API response shapes.
    fn parse_page<T: serde::de::DeserializeOwned>(v: Value, items_key: &str) -> Result<Page<T>> {
        if v.is_array() {
            let items: Vec<T> = serde_json::from_value(v).map_err(ApiError::Json)?;
            return Ok(Page {
                items,
                cursor: None,
            });
        }
        let items_val = v.get(items_key).cloned().unwrap_or(Value::Array(vec![]));
        let items: Vec<T> = serde_json::from_value(items_val).map_err(ApiError::Json)?;
        let cursor = if let Some(next) = v.get("next_cursor").and_then(|x| x.as_str()) {
            Some(Cursor {
                next: Some(next.to_string()),
                has_next: None,
            })
        } else if let Some(next) = v.get("cursor").and_then(|x| x.as_str()) {
            Some(Cursor {
                next: Some(next.to_string()),
                has_next: None,
            })
        } else {
            v.get("cursor")
                .and_then(|c| serde_json::from_value(c.clone()).ok())
        };
        Ok(Page { items, cursor })
    }

    fn parse_page_by_keys<T: serde::de::DeserializeOwned>(
        v: Value,
        items_keys: &[&str],
    ) -> Result<Page<T>> {
        if v.is_array() {
            let items: Vec<T> = serde_json::from_value(v).map_err(ApiError::Json)?;
            return Ok(Page {
                items,
                cursor: None,
            });
        }

        for key in items_keys {
            if v.get(*key).is_some() {
                return Self::parse_page(v, key);
            }
        }

        Self::parse_page(v, "items")
    }
}

/// Whether an error is the server complaining about the nonce it received.
///
/// Deliberately string-based: the API returns a numeric code plus free-text
/// message, and the nonce codes are not documented stably enough to match on.
/// Erring toward false is the safe direction - a missed retry costs one failed
/// order, a spurious retry doubles a real failure.
fn is_nonce_rejection(err: &ApiError) -> bool {
    match err {
        ApiError::Api(message) => {
            let lower = message.to_lowercase();
            lower.contains("nonce") || lower.contains("invalid signature")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tx::constants::CHAIN_ID_MAINNET;

    const TEST_PRIVATE_KEY: &str =
        "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

    fn test_client() -> LighterClient {
        LighterClient::new(
            "https://mainnet.zklighter.elliot.ai".to_string(),
            TEST_PRIVATE_KEY,
            361816,
            4,
            CHAIN_ID_MAINNET,
        )
        .expect("test client")
    }

    #[tokio::test]
    async fn resolve_nonce_uses_supplied_value() {
        let client = test_client();
        // A supplied non-(-1) nonce is used as-is (no network call).
        assert_eq!(client.resolve_nonce(Some(42)).await.unwrap(), 42);
    }

    #[test]
    fn create_order_tx_validates_market_index() {
        let tx = tx::CreateOrderTx::new(
            -1, // negative market index is the one shape we reject locally
            1,
            10,
            100,
            false,
            tx::constants::ORDER_TYPE_LIMIT,
            tx::constants::TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            0,
        );
        let err = tx.validate().unwrap_err();
        assert!(err.contains("market index"), "err was: {err}");
    }

    #[test]
    fn withdraw_tx_hash_includes_asset_and_route() {
        // Regression guard for G1: the withdraw hash must include AssetIndex
        // and RouteType (10 elements), matching the Go signer.
        let mut tx = tx::WithdrawTx::new_usdc(1_000_000);
        tx.set_identity(1, 0);
        tx.set_nonce(7);
        tx.set_expired_at(1_700_000_000_000);
        let elems = tx.hash_elements(CHAIN_ID_MAINNET);
        assert_eq!(
            elems.len(),
            10,
            "withdraw must hash 10 elements (got {}): {elems:?}",
            elems.len()
        );
    }

    #[test]
    fn empty_attributes_leave_tx_hash_unchanged() {
        let mut tx = tx::CreateOrderTx::new(0, 1, 10, 100, false, 0, 0, false, 0, 0);
        tx.set_identity(1, 0);
        tx.set_nonce(5);
        tx.set_expired_at(1_700_000_000_000);
        let with_default = tx.message_hash(CHAIN_ID_MAINNET);

        // Explicitly empty attributes must produce the same hash.
        tx.common.attributes = L2TxAttributes::new();
        assert_eq!(tx.message_hash(CHAIN_ID_MAINNET), with_default);
    }

    #[test]
    fn parse_page_by_keys_handles_position_funding_payloads() {
        let payload = json!({
            "position_fundings": [
                {
                    "account_index": 7,
                    "market_id": 3,
                    "side": "all",
                    "timestamp": 1_700_000_000
                }
            ],
            "cursor": "next-page"
        });

        let page = LighterClient::parse_page_by_keys::<PositionFundingInfo>(
            payload,
            &["position_fundings", "position_funding"],
        )
        .expect("page parses");

        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].account_index, Some(7));
        assert_eq!(page.items[0].market_index, Some(3));
        assert_eq!(
            page.cursor.and_then(|cursor| cursor.next),
            Some("next-page".to_string())
        );
    }

    /// Client pointed at a host that cannot resolve, for request-shape tests.
    /// Building a `RequestBuilder` is local, so nothing here touches the network.
    fn offline_client() -> LighterClient {
        LighterClient::new(
            "http://example.invalid".to_string(),
            TEST_PRIVATE_KEY,
            361816,
            4,
            CHAIN_ID_MAINNET,
        )
        .expect("offline client")
    }

    #[test]
    fn auth_token_is_a_header_not_a_query_param_on_get() {
        let client = offline_client();
        let token = "0123456789abcdef0123456789abcdef";
        let request = client
            .authed_get(
                "/api/v1/accountActiveOrders?account_index=1&market_id=0",
                token,
            )
            .build()
            .expect("request builds offline");

        assert_eq!(
            request.headers()["authorization"]
                .to_str()
                .expect("header is visible ASCII"),
            token
        );
        assert_eq!(
            request.url().as_str(),
            "http://example.invalid/api/v1/accountActiveOrders?account_index=1&market_id=0"
        );
        assert!(
            !request.url().as_str().contains("auth="),
            "token leaked into the URL: {}",
            request.url()
        );
    }

    #[test]
    fn auth_token_is_a_header_not_a_query_param_on_post() {
        let client = offline_client();
        let token = "fedcba9876543210fedcba9876543210";
        let request = client
            .authed_post("/api/v1/setMakerOnlyApiKeys", token)
            .build()
            .expect("request builds offline");

        assert_eq!(
            request.headers()["authorization"]
                .to_str()
                .expect("header is visible ASCII"),
            token
        );
        assert!(
            !request.url().as_str().contains("auth="),
            "token leaked into the URL: {}",
            request.url()
        );
    }

    #[test]
    fn minted_token_is_a_header_when_no_explicit_token_is_given() {
        let client = offline_client();
        let request = client
            .authed_get_opt("/api/v1/accountLimits?account_index=1", None)
            .expect("token mints offline")
            .build()
            .expect("request builds offline");

        let minted = request.headers()["authorization"]
            .to_str()
            .expect("header is visible ASCII");
        assert!(!minted.is_empty(), "empty authorization header");
        assert!(
            !request.url().as_str().contains("auth="),
            "token leaked into the URL: {}",
            request.url()
        );
    }

    #[tokio::test]
    async fn exchange_metrics_rejects_an_impossible_pair_before_any_request() {
        // `offline_client` points at an unresolvable host: reaching the network
        // would fail, so a `Validation` error proves the check runs first. The
        // venue refuses this pair with a 400 that names neither the value nor the
        // periods that would work.
        let error = offline_client()
            .get_exchange_metrics("d", "volume", None, None)
            .await
            .expect_err("`d` is a tps-only period");
        match error {
            ApiError::Validation(message) => {
                assert!(message.contains("kind=volume"), "message was {message}");
                assert!(message.contains("period=d"), "message was {message}");
            }
            other => panic!("expected a local ApiError::Validation, got {other:?}"),
        }
    }

    /// `send_guarded` and the order reads, exercised against a real socket on
    /// loopback: what the venue said has to survive the error path, and a request
    /// URL can only be judged from the bytes that went out.
    ///
    /// Each test gets a one-shot server — one connection, one canned response, no
    /// network, no credentials.
    mod http_mock {
        use super::*;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;

        /// Serve exactly one canned HTTP/1.1 response and report the request line
        /// the client sent.
        async fn one_shot(
            status_line: &'static str,
            extra_headers: &'static str,
            body: &'static str,
        ) -> (String, oneshot::Receiver<String>) {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback");
            let addr = listener.local_addr().expect("local addr");
            let (request_line_tx, request_line_rx) = oneshot::channel();
            tokio::spawn(async move {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut buffer = [0u8; 2048];
                loop {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            head.extend_from_slice(&buffer[..read]);
                            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let text = String::from_utf8_lossy(&head);
                let mut lines = text.lines();
                let _ = request_line_tx.send(lines.next().unwrap_or_default().to_string());
                let response = format!(
                    "{status_line}\r\ncontent-length: {}\r\n{extra_headers}connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
            (format!("http://{addr}"), request_line_rx)
        }

        fn http() -> Client {
            Client::new()
        }

        #[tokio::test]
        async fn send_guarded_keeps_a_venue_error_body_and_its_code() {
            let (base_url, _sent) = one_shot(
                "HTTP/1.1 400 Bad Request",
                "content-type: application/json\r\n",
                r#"{"code":21706,"message":"invalid order base or quote amount"}"#,
            )
            .await;

            let error = http()
                .post(format!("{base_url}/api/v1/sendTxBatch"))
                .send_guarded()
                .await
                .expect_err("a 400 is an error, not an acceptance");

            match error {
                ApiError::Api(message) => {
                    assert_eq!(
                        message,
                        "Lighter error (code 21706): invalid order base or quote amount"
                    );
                    // The exact shape `session`'s code parse reads to tell a venue
                    // refusal from a transport failure.
                    assert!(message.contains("(code 21706)"), "message was {message}");
                }
                other => panic!("expected ApiError::Api carrying the venue code, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn send_guarded_reports_status_and_body_when_there_is_no_venue_code() {
            let (base_url, _sent) = one_shot(
                "HTTP/1.1 502 Bad Gateway",
                "content-type: text/html\r\n",
                "<html>upstream connect error</html>",
            )
            .await;

            let error = http()
                .get(format!("{base_url}/api/v1/status"))
                .send_guarded()
                .await
                .expect_err("a 502 is an error");

            match error {
                ApiError::Api(message) => {
                    assert!(message.contains("502"), "status is missing: {message}");
                    assert!(
                        message.contains("upstream connect error"),
                        "body is missing: {message}"
                    );
                }
                other => panic!("expected ApiError::Api carrying the body, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn send_guarded_truncates_an_oversized_error_body() {
            let body: &'static str =
                Box::leak("x".repeat(MAX_ERROR_BODY_BYTES * 2).into_boxed_str());
            let (base_url, _sent) = one_shot(
                "HTTP/1.1 500 Internal Server Error",
                "content-type: text/plain\r\n",
                body,
            )
            .await;

            let error = http()
                .get(format!("{base_url}/api/v1/status"))
                .send_guarded()
                .await
                .expect_err("a 500 is an error");

            match error {
                ApiError::Api(message) => {
                    assert!(
                        message.ends_with("[... body truncated]"),
                        "truncation is not marked: {} bytes",
                        message.len()
                    );
                    assert!(
                        message.len() < MAX_ERROR_BODY_BYTES + 128,
                        "body was not capped: {} bytes",
                        message.len()
                    );
                }
                other => panic!("expected ApiError::Api, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn send_guarded_still_reports_a_429_as_rate_limited() {
            let (base_url, _sent) = one_shot(
                "HTTP/1.1 429 Too Many Requests",
                "retry-after: 7\r\ncontent-type: application/json\r\n",
                r#"{"code":429,"message":"too many requests"}"#,
            )
            .await;

            let error = http()
                .get(format!("{base_url}/api/v1/status"))
                .send_guarded()
                .await
                .expect_err("429 refuses");

            match error {
                ApiError::RateLimited {
                    status,
                    retry_after_secs,
                } => {
                    assert!(status.contains("429"), "status line kept: {status}");
                    assert_eq!(retry_after_secs, Some(7));
                }
                other => panic!("a 429 must stay ApiError::RateLimited, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn send_guarded_leaves_a_success_body_unread() {
            let (base_url, _sent) = one_shot(
                "HTTP/1.1 200 OK",
                "content-type: application/json\r\n",
                r#"{"code":200,"ok":true}"#,
            )
            .await;

            let response = http()
                .get(format!("{base_url}/api/v1/status"))
                .send_guarded()
                .await
                .expect("a 200 passes through");
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            let value: Value = response
                .json()
                .await
                .expect("the caller still owns the body");
            assert_eq!(value["ok"], true);
        }

        #[tokio::test]
        async fn active_orders_omit_market_id_when_all_markets_are_asked_for() {
            let (base_url, sent) = one_shot(
                "HTTP/1.1 200 OK",
                "content-type: application/json\r\n",
                r#"{"orders":[]}"#,
            )
            .await;
            let client =
                LighterClient::new(base_url, TEST_PRIVATE_KEY, 361816, 4, CHAIN_ID_MAINNET)
                    .expect("client");

            let page = client
                .get_account_active_orders(361816, None, None, None)
                .await
                .expect("an empty page parses");
            assert!(page.items.is_empty());

            let request_line = sent.await.expect("the request line was captured");
            assert!(
                request_line.contains("accountActiveOrders"),
                "{request_line}"
            );
            assert!(
                !request_line.contains("market_id"),
                "`None` means all markets, so market_id must be omitted: {request_line}"
            );
        }

        #[tokio::test]
        async fn active_orders_send_an_explicit_market_filter() {
            let (base_url, sent) = one_shot(
                "HTTP/1.1 200 OK",
                "content-type: application/json\r\n",
                r#"{"orders":[]}"#,
            )
            .await;
            let client =
                LighterClient::new(base_url, TEST_PRIVATE_KEY, 361816, 4, CHAIN_ID_MAINNET)
                    .expect("client");

            client
                .get_account_active_orders(361816, Some(0), None, None)
                .await
                .expect("an empty page parses");

            let request_line = sent.await.expect("the request line was captured");
            assert!(
                request_line.contains("market_id=0"),
                "an explicit market is still sent: {request_line}"
            );
        }
    }
}
