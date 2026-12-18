use futures::{stream::StreamExt, SinkExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::time::Duration;
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::binary_options::{BinaryOptionMarketStats, UpDownCandle};
use crate::types::{
    AccountPosition, BoPosition, JsonObject, Order, PriceLevel, Trade, WsAccountAllOrders,
    WsAccountAssets, WsAccountMessage, WsConnected, WsOrderBookUpdate,
};

/// Source of fresh auth tokens for WebSocket reconnection (e.g. a closure over
/// `LighterClient::create_auth_token`). Returning `Err` aborts reconnection.
pub type TokenSource = Arc<dyn Fn() -> Result<String, String> + Send + Sync>;

/// WebSocket client for Lighter Exchange.
///
/// By default `connect()` is single-shot: the receiver ends when the socket
/// drops. For long-lived streams, use [`WebSocketClient::connect_resilient`],
/// which reconnects with backoff, re-authenticates (optionally refreshing the
/// token via a [`TokenSource`]), and replays active subscriptions.
#[derive(Clone)]
pub struct WebSocketClient {
    url: String,
    auth_token: Option<String>,
    token_source: Option<TokenSource>,
    command_tx: Arc<tokio::sync::Mutex<Option<mpsc::UnboundedSender<Message>>>>,
    /// Token used by the current connection for private subscription payloads.
    connection_token: Arc<tokio::sync::RwLock<Option<String>>>,
    /// Active subscription channels, replayed on reconnect.
    subscriptions: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// Set by [`WebSocketClient::shutdown`] to stop the resilient reconnect loop.
    shutdown: Arc<std::sync::atomic::AtomicBool>,
}

/// Reconnect backoff policy for [`WebSocketClient::connect_resilient`].
#[derive(Debug, Clone)]
pub struct ReconnectPolicy {
    /// Maximum reconnect attempts (`None` = retry forever).
    pub max_attempts: Option<u32>,
    /// Base delay before the first reconnect.
    pub base_delay: Duration,
    /// Cap on the backoff delay between attempts.
    pub max_delay: Duration,
    /// Abandon the connection if no frame arrives for this long.
    ///
    /// A TCP connection can die without a FIN reaching us (NAT rebinding, a
    /// dropped route, a frozen peer). Without this the read loop waits forever and
    /// a connected client silently stops receiving market data — the worst
    /// failure mode for an always-on trading stream, because nothing errors.
    /// Lighter's server pings well inside this window, so silence really does mean
    /// dead. This client sends an application-level ping every 30 seconds and
    /// expects inbound traffic (normally the matching pong). `None` disables the check.
    pub read_idle_timeout: Option<Duration>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_attempts: Some(10),
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(30),
            read_idle_timeout: Some(Duration::from_secs(45)),
        }
    }
}

/// Typed message variants received over the WebSocket.
///
/// Each variant carries a strongly-typed struct instead of a raw `Value`,
/// giving callers compile-time field access.
#[derive(Debug, Clone)]
pub enum WsMessage {
    /// The websocket connected and assigned a session id.
    Connected(WsConnected),
    /// The server accepted the connection-level auth token.
    Authenticated,
    /// The server announced a graceful shutdown and its close deadline.
    Shutdown { close_in_ms: Option<u64> },
    /// Application-level ping response.
    Pong,
    /// An order book snapshot or delta for a market.
    OrderBook(WsOrderBookUpdate),
    /// Public trades (including liquidation trades) for a market.
    Trade(WsTradeUpdate),
    /// Binary-options market statistics for one market or all BO markets.
    BoMarketStats(WsBoMarketStats),
    /// Underlying-price candles for an up/down event series.
    UpDownCandle(WsUpDownCandle),
    /// Tradable-market candles from `candle/{market_id}/{resolution}`.
    Candle(WsCandleUpdate),
    /// Height heartbeat from the `height` channel.
    Height(WsHeight),
    /// Tradable-market statistics from `market_stats/{market_id}`.
    MarketStats(Box<WsMarketStats>),
    /// One account's data for a single market, including BO position.
    AccountMarket(Box<WsAccountMarket>),
    /// One account's orders for a single market.
    AccountOrders(WsAccountOrders),
    /// One account's public trade history, across markets.
    AccountAllTrades(WsAccountAllTrades),
    /// One account's positions, including BO positions.
    AccountAllPositions(WsAccountAllPositions),
    /// A general account payload for `account_all/...` channels.
    Account(WsAccountMessage),
    /// All account orders grouped by market for `account_all_orders/...`.
    AccountAllOrders(WsAccountAllOrders),
    /// Asset balances for the `account_all_assets/...` channel.
    AccountAssets(WsAccountAssets),
    /// A server application-level ping. The internal client has already sent
    /// the matching pong before forwarding this notification.
    Ping,
    /// The resilient loop is about to reconnect (after backoff). Carries the
    /// 1-based attempt number. Emitted only by [`WebSocketClient::connect_resilient`].
    Reconnecting(u32),
    /// A transport or parse error.
    Error(String),
    /// A message type not yet modelled; carries the raw JSON for forward-
    /// compatibility so consumers can inspect it themselves.
    Unknown(Value),
}

/// Public trade channel payload (`trade/{MARKET_ID}`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsTradeUpdate {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub nonce: i64,
    #[serde(default)]
    pub trades: Vec<Trade>,
    #[serde(default)]
    pub liquidation_trades: Vec<Trade>,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// Single-market stats or the market-ID keyed payload from `bo_market_stats/all`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WsBoMarketStatsPayload {
    All(BTreeMap<String, BinaryOptionMarketStats>),
    Single(Box<BinaryOptionMarketStats>),
}

impl Default for WsBoMarketStatsPayload {
    fn default() -> Self {
        Self::All(BTreeMap::new())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsBoMarketStats {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub bo_market_stats: WsBoMarketStatsPayload,
    #[serde(flatten)]
    pub extra: JsonObject,
}

impl WsBoMarketStats {
    /// Return stats for a market from either a single- or all-market update.
    ///
    /// A single-market message whose `market_id` could not be determined (no field, and a
    /// channel with no parseable id) matches **nothing** rather than every market: returning
    /// it for an unrelated id would hand the caller another market's prices.
    pub fn market(&self, market_id: i64) -> Option<&BinaryOptionMarketStats> {
        match &self.bo_market_stats {
            WsBoMarketStatsPayload::All(markets) => markets.get(&market_id.to_string()),
            WsBoMarketStatsPayload::Single(stats) => {
                (stats.market_id == Some(market_id)).then_some(stats.as_ref())
            }
        }
    }
}

/// `candle/{market_id}/{resolution}` payload.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsCandleUpdate {
    #[serde(rename = "type")]
    pub msg_type: String,
    /// Echoed as `candle:0:1m` — colon separated, unlike the slash form used to
    /// subscribe.
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub candles: Vec<WsMarketCandle>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// One OHLCV bucket from the `candle` channel.
///
/// The venue uses single-letter keys and never strings them. `t` is
/// **milliseconds** here, while `up_down_candle` reports seconds — do not mix the
/// two clocks.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct WsMarketCandle {
    /// Bucket start, unix **milliseconds**.
    #[serde(default)]
    pub t: i64,
    #[serde(default)]
    pub o: f64,
    #[serde(default)]
    pub h: f64,
    #[serde(default)]
    pub l: f64,
    #[serde(default)]
    pub c: f64,
    /// Base-asset volume.
    #[serde(default)]
    pub v: f64,
    /// Quote-asset volume; capital `V` on the wire.
    #[serde(default, rename = "V")]
    pub quote_volume: f64,
    /// Venue sequence number for the bucket.
    #[serde(default)]
    pub i: i64,
}

/// Payload of the `height` channel: the sequencer's current batch height.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsHeight {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    /// Batch height, strictly increasing.
    #[serde(default)]
    pub height: u64,
    /// Unix milliseconds when the height was emitted.
    #[serde(default)]
    pub timestamp: Option<i64>,
}

/// One market's live statistics from `market_stats/{market_id}`.
///
/// Prices arrive as **strings** (fixed-point on the wire) and the daily
/// aggregates as floats; both are kept as sent, so comparing a mark against a
/// boundary does not round-trip through `f64` first.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsMarketStats {
    #[serde(rename = "type", default)]
    pub msg_type: String,
    /// Echoed as `market_stats:0`.
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub market_stats: Option<WsMarketStatsInner>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsMarketStatsInner {
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub market_id: i64,
    #[serde(default)]
    pub index_price: String,
    #[serde(default)]
    pub mark_price: String,
    #[serde(default)]
    pub mid_price: String,
    #[serde(default)]
    pub best_ask_price: String,
    #[serde(default)]
    pub best_bid_price: String,
    #[serde(default)]
    pub open_interest: String,
    #[serde(default)]
    pub open_interest_limit: String,
    #[serde(default)]
    pub open_interest_usd: String,
    #[serde(default)]
    pub funding_clamp_small: String,
    #[serde(default)]
    pub funding_clamp_big: String,
    #[serde(default)]
    pub last_trade_price: String,
    #[serde(default)]
    pub current_funding_rate: String,
    #[serde(default)]
    pub funding_rate: String,
    #[serde(default)]
    pub funding_timestamp: Option<i64>,
    #[serde(default)]
    pub daily_base_token_volume: f64,
    #[serde(default)]
    pub daily_quote_token_volume: f64,
    #[serde(default)]
    pub daily_price_low: f64,
    #[serde(default)]
    pub daily_price_high: f64,
    #[serde(default)]
    pub daily_price_change: f64,
    #[serde(default)]
    pub base_interest_rate: String,
    #[serde(default)]
    pub premium: String,
}

/// Up/down underlying-price candle snapshot/update.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsUpDownCandle {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub candles: Vec<UpDownCandle>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// Per-market account snapshot/update. `bo_position` is a single object or null.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountMarket {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub account: i64,
    #[serde(default)]
    pub market_id: Option<i64>,
    #[serde(default)]
    pub assets: Option<Value>,
    #[serde(default)]
    pub funding_history: Option<Vec<Value>>,
    #[serde(default)]
    pub orders: Vec<Order>,
    #[serde(default)]
    pub position: Option<AccountPosition>,
    #[serde(default)]
    pub bo_position: Option<BoPosition>,
    #[serde(default)]
    pub trades: Vec<Trade>,
    #[serde(default)]
    pub transaction_time: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountOrders {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub account: i64,
    #[serde(default)]
    pub nonce: i64,
    #[serde(default)]
    pub orders: BTreeMap<String, Vec<Order>>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WsAccountTradesPayload {
    Snapshot(Vec<Trade>),
    ByMarket(BTreeMap<String, Vec<Trade>>),
}

impl Default for WsAccountTradesPayload {
    fn default() -> Self {
        Self::Snapshot(Vec::new())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountAllTrades {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub account: i64,
    #[serde(default)]
    pub trades: WsAccountTradesPayload,
    #[serde(default)]
    pub total_volume: Option<f64>,
    #[serde(default)]
    pub monthly_volume: Option<f64>,
    #[serde(default)]
    pub weekly_volume: Option<f64>,
    #[serde(default)]
    pub daily_volume: Option<f64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountAllPositions {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub account: i64,
    #[serde(default)]
    pub positions: BTreeMap<String, AccountPosition>,
    #[serde(default)]
    pub bo_positions: BTreeMap<String, BoPosition>,
    #[serde(default)]
    pub shares: Vec<Value>,
    #[serde(default)]
    pub last_funding_round: BTreeMap<String, String>,
    #[serde(default)]
    pub last_funding_discount: BTreeMap<String, String>,
    #[serde(default)]
    pub transaction_time: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// Result of applying one order-book frame to a local snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsOrderBookApply {
    Snapshot,
    Update,
    /// A delta arrived before a snapshot or after a detected nonce gap.
    AwaitingSnapshot,
    /// `begin_nonce` did not match the previous frame's `nonce`.
    Gap {
        expected: i64,
        received: i64,
    },
    Ignored,
}

/// Stateful order-book accumulator. It applies size-zero levels as deletions and
/// rejects deltas whose `begin_nonce` does not chain from the last applied nonce.
/// On `Gap`, discard the state, unsubscribe/resubscribe to the book, then call
/// [`reset`](Self::reset) before applying the next snapshot.
#[derive(Debug, Clone, Default)]
pub struct WsOrderBookState {
    market_id: Option<i64>,
    asks: BTreeMap<String, String>,
    bids: BTreeMap<String, String>,
    nonce: Option<i64>,
    initialized: bool,
    synced: bool,
}

impl WsOrderBookState {
    pub fn market_id(&self) -> Option<i64> {
        self.market_id
    }

    pub fn nonce(&self) -> Option<i64> {
        self.nonce
    }

    pub fn is_synced(&self) -> bool {
        self.synced
    }

    pub fn asks(&self) -> &BTreeMap<String, String> {
        &self.asks
    }

    pub fn bids(&self) -> &BTreeMap<String, String> {
        &self.bids
    }

    /// Best ask as exact `(price, size)` strings. Prices are parsed only to rank
    /// levels; the returned values retain the exchange's decimal representation.
    pub fn best_ask(&self) -> Option<(&str, &str)> {
        Self::best_level(&self.asks, false)
    }

    /// Best bid as exact `(price, size)` strings.
    pub fn best_bid(&self) -> Option<(&str, &str)> {
        Self::best_level(&self.bids, true)
    }

    fn best_level(levels: &BTreeMap<String, String>, highest: bool) -> Option<(&str, &str)> {
        let best = levels
            .iter()
            .filter_map(|(price, size)| {
                let numeric = price.parse::<f64>().ok()?;
                numeric.is_finite().then_some((price, size, numeric))
            })
            .max_by(|a, b| {
                if highest {
                    a.2.total_cmp(&b.2)
                } else {
                    b.2.total_cmp(&a.2)
                }
            })?;
        Some((best.0.as_str(), best.1.as_str()))
    }

    /// Mark the book empty so the next frame after a resubscription is treated
    /// as a full snapshot, even if the server uses `update/order_book` for it.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn apply(&mut self, update: &WsOrderBookUpdate) -> WsOrderBookApply {
        if update.msg_type == "subscribed/order_book" || !self.initialized {
            self.asks.clear();
            self.bids.clear();
            Self::apply_levels(&mut self.asks, &update.order_book.asks);
            Self::apply_levels(&mut self.bids, &update.order_book.bids);
            self.market_id = Some(update.market_id);
            self.nonce = Some(update.order_book.nonce);
            self.initialized = true;
            self.synced = true;
            return WsOrderBookApply::Snapshot;
        }
        if update.msg_type != "update/order_book" {
            return WsOrderBookApply::Ignored;
        }
        if self
            .market_id
            .is_some_and(|market_id| market_id != update.market_id)
        {
            return WsOrderBookApply::Ignored;
        }
        if !self.synced {
            return WsOrderBookApply::AwaitingSnapshot;
        }
        let Some(expected) = self.nonce else {
            self.synced = false;
            return WsOrderBookApply::AwaitingSnapshot;
        };
        if update.order_book.begin_nonce != expected {
            self.asks.clear();
            self.bids.clear();
            self.nonce = None;
            self.synced = false;
            return WsOrderBookApply::Gap {
                expected,
                received: update.order_book.begin_nonce,
            };
        }
        Self::apply_levels(&mut self.asks, &update.order_book.asks);
        Self::apply_levels(&mut self.bids, &update.order_book.bids);
        self.nonce = Some(update.order_book.nonce);
        WsOrderBookApply::Update
    }

    fn apply_levels(book: &mut BTreeMap<String, String>, levels: &[PriceLevel]) {
        for level in levels {
            if Self::is_zero_quantity(&level.quantity) {
                book.remove(&level.price);
            } else {
                book.insert(level.price.clone(), level.quantity.clone());
            }
        }
    }

    fn is_zero_quantity(value: &str) -> bool {
        let value = value.trim();
        let value = value
            .strip_prefix('-')
            .or_else(|| value.strip_prefix('+'))
            .unwrap_or(value);
        let mut has_digit = false;
        let mut has_decimal_point = false;
        for character in value.chars() {
            if character.is_ascii_digit() {
                has_digit = true;
                if character != '0' {
                    return false;
                }
            } else if character == '.' && !has_decimal_point {
                has_decimal_point = true;
            } else {
                return false;
            }
        }
        has_digit
    }
}

impl WebSocketClient {
    /// Create a new WebSocket client with a static auth token (single-shot or
    /// resilient; the token is reused on reconnect unless a `token_source` is
    /// set).
    pub fn new(url: String, auth_token: Option<String>) -> Self {
        Self {
            url,
            auth_token,
            token_source: None,
            command_tx: Arc::new(tokio::sync::Mutex::new(None)),
            connection_token: Arc::new(tokio::sync::RwLock::new(None)),
            subscriptions: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
            shutdown: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// The stream URL this client connects to.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether a connection auth token is configured (a token source counts:
    /// it supplies one on every (re)connect).
    pub fn has_auth_token(&self) -> bool {
        self.auth_token.is_some() || self.token_source.is_some()
    }

    /// Attach a token source used to mint a fresh auth token on each
    /// (re)connect — e.g. `Arc::new(move || rest.create_auth_token(600).map_err(|e| e.to_string()))`.
    /// When set, `connect_resilient` refreshes the token before each
    /// reconnect so long-lived streams stay authenticated.
    pub fn with_token_source(mut self, token_source: TokenSource) -> Self {
        self.token_source = Some(token_source);
        self
    }

    async fn record_subscription(&self, channel: String) {
        let mut subs = self.subscriptions.lock().await;
        subs.insert(channel);
    }

    async fn forget_subscription(&self, channel: &str) {
        let mut subs = self.subscriptions.lock().await;
        subs.remove(channel);
    }

    async fn current_auth_token(&self) -> Option<String> {
        self.connection_token
            .read()
            .await
            .clone()
            .or_else(|| self.auth_token.clone())
    }

    fn subscription_requires_auth(channel: &str) -> bool {
        matches!(
            channel.split('/').next(),
            Some(
                "account_market"
                    | "account_orders"
                    | "account_all_orders"
                    | "account_all_assets"
                    | "account_all_positions"
                    | "account_all_trades"
            )
        )
    }

    async fn subscribe_channel(
        &self,
        channel: String,
        auth_token: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.record_subscription(channel.clone()).await;
        let mut payload = json!({ "type": "subscribe", "channel": channel });
        if let Some(auth_token) = auth_token {
            payload["auth"] = json!(auth_token);
        }
        self.send_command(Message::Text(payload.to_string())).await
    }

    async fn subscribe_private_channel(
        &self,
        channel: String,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let auth_token = self.current_auth_token().await.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "this WebSocket channel requires an auth token",
            )
        })?;
        self.subscribe_channel(channel, Some(auth_token)).await
    }

    /// Connect to the WebSocket and start receiving typed messages.
    ///
    /// Single-shot: the receiver ends when the socket closes or errors. For a
    /// long-lived stream that reconnects and replays subscriptions, use
    /// [`WebSocketClient::connect_resilient`].
    pub async fn connect(
        &self,
    ) -> Result<mpsc::UnboundedReceiver<WsMessage>, Box<dyn std::error::Error>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let me = self.clone();
        let url = self.url.clone();
        let token = self.auth_token.clone();
        tokio::spawn(async move {
            // Single-shot still detects a wedged socket, otherwise `connect`
            // would hang forever on a silently dead connection. It uses the same
            // default deadline as the resilient policy.
            let idle = ReconnectPolicy::default().read_idle_timeout;
            if let Err(e) = me.run_once(url, token, tx, idle).await {
                // run_once only errors on connect failure; surface it.
                eprintln!("WebSocket connect failed: {e}");
            }
        });
        Ok(rx)
    }

    /// Connect with automatic reconnection.
    ///
    /// On disconnect, waits with exponential backoff (`base_delay` doubled per
    /// attempt, capped at `max_delay`), re-mints the auth token via the
    /// [`TokenSource`] if one is set (otherwise reuses the static token),
    /// re-authenticates, and **replays all active subscriptions**. Emits
    /// [`WsMessage::Reconnecting`] before each reconnect attempt.
    /// `true` once [`shutdown`](Self::shutdown) has been requested.
    fn is_shutdown(&self) -> bool {
        self.shutdown.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Permanently stop this client's reconnect loop.
    ///
    /// Without this, a task spawned by [`connect_resilient`](Self::connect_resilient)
    /// outlives its receiver and keeps reconnecting forever — a leak that is
    /// invisible until a process has cycled through thousands of clients. Dropping
    /// the receiver is not enough, because the loop treats delivery failure as
    /// normal and keeps running.
    ///
    /// The flag is sticky: a client that has been shut down cannot be reconnected.
    /// Construct a new one instead.
    ///
    /// Observed within one [`ReconnectPolicy::read_idle_timeout`] window, since the
    /// read loop only wakes on frames or on that timer.
    pub fn shutdown(&self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub async fn connect_resilient(
        &self,
        policy: ReconnectPolicy,
    ) -> Result<mpsc::UnboundedReceiver<WsMessage>, Box<dyn std::error::Error>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let me = self.clone();
        tokio::spawn(async move {
            let mut attempt: u32 = 0;
            loop {
                if me.is_shutdown() {
                    break;
                }
                let token = match &me.token_source {
                    Some(src) => match src() {
                        Ok(token) => Some(token),
                        Err(error) => {
                            let _ = tx.send(WsMessage::Error(format!(
                                "WebSocket auth token refresh failed: {error}"
                            )));
                            break;
                        }
                    },
                    None => me.auth_token.clone(),
                };
                let started = std::time::Instant::now();
                let outcome = me
                    .run_once(me.url.clone(), token, tx.clone(), policy.read_idle_timeout)
                    .await;
                // Reset the budget on a connection that actually worked, so
                // `max_attempts` bounds *consecutive connect failures* rather than
                // the lifetime total. A stream that drops once an hour must not
                // eventually give up while healthy. A connection that died
                // immediately still counts, otherwise a server that accepts and
                // instantly drops would spin at full speed.
                let was_healthy = outcome.is_ok() && started.elapsed() >= Duration::from_secs(1);
                if was_healthy {
                    attempt = 0;
                }
                if let Err(e) = outcome {
                    let _ = tx.send(WsMessage::Error(e));
                }
                if me.is_shutdown() {
                    break;
                }
                attempt = attempt.saturating_add(1);
                if let Some(max) = policy.max_attempts {
                    if attempt >= max {
                        let _ = tx.send(WsMessage::Error(
                            "reconnect attempts exhausted; giving up".to_string(),
                        ));
                        break;
                    }
                }
                let _ = tx.send(WsMessage::Reconnecting(attempt));
                let exp = attempt.min(16);
                let delay = (policy.base_delay.saturating_mul(2u32.saturating_pow(exp)))
                    .min(policy.max_delay);
                tokio::time::sleep(delay).await;
            }
        });
        Ok(rx)
    }

    /// Run one connection cycle: connect, (re-)auth, replay subscriptions, and
    /// pump the read/write loop until the socket ends. Returns `Err` only on
    /// connect failure.
    async fn run_once(
        &self,
        url: String,
        token: Option<String>,
        tx: mpsc::UnboundedSender<WsMessage>,
        read_idle_timeout: Option<Duration>,
    ) -> Result<(), String> {
        let (ws_stream, _) = match connect_async(&url).await {
            Ok(ok) => ok,
            Err(primary_err) => {
                if url.ends_with("/ws") {
                    let fallback_url = format!("{}/stream", url.trim_end_matches("/ws"));
                    connect_async(&fallback_url).await.map_err(|fallback_err| {
                        format!(
                            "Failed to connect to WebSocket: {}; fallback {} also failed: {}",
                            primary_err, fallback_url, fallback_err
                        )
                    })?
                } else {
                    return Err(format!("Failed to connect to WebSocket: {}", primary_err));
                }
            }
        };

        let (mut write, mut read) = ws_stream.split();
        let (command_tx, mut command_rx) = mpsc::unbounded_channel();

        {
            let mut guard = self.command_tx.lock().await;
            *guard = Some(command_tx);
        }

        *self.connection_token.write().await = token.clone();
        if let Some(auth_token) = token.as_deref() {
            let auth_msg = Self::connection_auth_payload(auth_token);
            if let Err(error) = write.send(Message::Text(auth_msg)).await {
                let _ = tx.send(WsMessage::Error(format!(
                    "WebSocket auth send error: {error}"
                )));
                return Ok(());
            }
        }

        // Subscriptions are replayed only after the server's `connected` frame.
        // This avoids racing channel requests ahead of server-side initialization.
        let mut replay_pending = true;

        // Lighter expects a client frame at least every two minutes. A 30-second
        // application ping keeps quiet market streams alive without relying on
        // market activity; its pong also supplies the idle-deadline heartbeat.
        let mut keepalive = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        let mut last_inbound = tokio::time::Instant::now();
        let no_idle_timeout = Duration::from_secs(365 * 24 * 3600);

        loop {
            let idle = read_idle_timeout.unwrap_or(no_idle_timeout);
            let until_idle = idle.saturating_sub(last_inbound.elapsed());
            tokio::select! {
                _ = keepalive.tick() => {
                    if let Err(error) = write.send(Message::Text(json!({"type": "ping"}).to_string())).await {
                        let _ = tx.send(WsMessage::Error(format!("WebSocket keepalive send error: {error}")));
                        break;
                    }
                }
                maybe_command = command_rx.recv() => {
                    match maybe_command {
                        Some(command) => {
                            if let Err(e) = write.send(command).await {
                                let _ = tx.send(WsMessage::Error(format!("WebSocket send error: {e}")));
                                break;
                            }
                        }
                        None => break,
                    }
                }
                maybe_msg = tokio::time::timeout(until_idle, read.next()) => {
                    let maybe_msg = match maybe_msg {
                        Ok(next) => next,
                        Err(_) => {
                            let _ = tx.send(WsMessage::Error(format!(
                                "no inbound WebSocket frame for {idle:?}; treating the connection as dead"
                            )));
                            break;
                        }
                    };
                    if maybe_msg.is_some() {
                        last_inbound = tokio::time::Instant::now();
                    }
                    match maybe_msg {
                        Some(Ok(Message::Text(text))) => {
                            match serde_json::from_str::<Value>(&text) {
                                Ok(json_val) => {
                                    if json_val.get("type").and_then(|value| value.as_str()) == Some("ping") {
                                        if let Err(e) = write.send(Message::Text(json!({"type": "pong"}).to_string())).await {
                                            let _ = tx.send(WsMessage::Error(format!("WebSocket pong send error: {e}")));
                                            break;
                                        }
                                        let _ = tx.send(WsMessage::Ping);
                                        continue;
                                    }
                                    let ws_message = Self::parse_message(json_val);
                                    if replay_pending && matches!(&ws_message, WsMessage::Connected(_)) {
                                        let subs: Vec<String> = self.subscriptions.lock().await.iter().cloned().collect();
                                        let mut replay_ok = true;
                                        for channel in subs {
                                            let mut payload = json!({
                                                "type": "subscribe",
                                                "channel": channel.clone(),
                                            });
                                            if Self::subscription_requires_auth(&channel) {
                                                if let Some(auth_token) = token.as_deref() {
                                                    payload["auth"] = json!(auth_token);
                                                }
                                            }
                                            if let Err(error) = write.send(Message::Text(payload.to_string())).await {
                                                let _ = tx.send(WsMessage::Error(format!("WebSocket subscription replay error: {error}")));
                                                replay_ok = false;
                                                break;
                                            }
                                        }
                                        replay_pending = false;
                                        if !replay_ok {
                                            break;
                                        }
                                    }
                                    let graceful_shutdown = matches!(
                                        &ws_message,
                                        WsMessage::Shutdown { .. }
                                    );
                                    let _ = tx.send(ws_message);
                                    if graceful_shutdown {
                                        // Returning lets `connect_resilient` open a fresh socket
                                        // while the old server is still in its drain window.
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let _ = tx.send(WsMessage::Error(format!("JSON parse error: {e}")));
                                }
                            }
                        }
                        Some(Ok(Message::Binary(data))) => {
                            let text = String::from_utf8_lossy(&data);
                            let _ = tx.send(WsMessage::Error(format!("Unexpected binary message: {text}")));
                        }
                        Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {
                            // tungstenite handles control-frame responses automatically.
                        }
                        Some(Ok(Message::Close(_))) => {
                            let _ = tx.send(WsMessage::Error("Connection closed".to_string()));
                            break;
                        }
                        Some(Ok(_)) => {
                            let _ = tx.send(WsMessage::Error("Unknown frame type".to_string()));
                        }
                        Some(Err(e)) => {
                            let _ = tx.send(WsMessage::Error(format!("WebSocket error: {e}")));
                            break;
                        }
                        None => break,
                    }
                }
            }
        }
        Ok(())
    }

    /// Deserialise a JSON value into the correct `WsMessage` variant.
    fn parse_message(v: Value) -> WsMessage {
        let msg_type = v
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();

        // The venue answers a refused subscribe (a bad or missing `auth`, an unknown channel) with
        // an error frame, not with silence. Those frames have no `type`, so without this they fell
        // through to `Unknown` and a caller subscribing with a bad token saw nothing at all.
        if let Some(error) = venue_error(&v) {
            return WsMessage::Error(error);
        }

        match msg_type.as_str() {
            "authenticated" => WsMessage::Authenticated,
            "shutdown" => WsMessage::Shutdown {
                close_in_ms: v.get("close_in_ms").and_then(Value::as_u64),
            },
            "pong" => WsMessage::Pong,
            "connected" => match serde_json::from_value::<WsConnected>(v) {
                Ok(mut message) => {
                    if message.session_id.is_none() {
                        message.session_id = message
                            .extra
                            .get("session_id")
                            .and_then(|value| value.as_str())
                            .map(|value| value.to_string());
                    }
                    WsMessage::Connected(message)
                }
                Err(e) => WsMessage::Error(format!("connected parse error: {}", e)),
            },
            "subscribed/order_book" | "update/order_book" => {
                match serde_json::from_value::<WsOrderBookUpdate>(v) {
                    Ok(mut message) => {
                        if message.market_id == 0 {
                            message.market_id =
                                Self::channel_id(&message.channel).unwrap_or_default();
                        }
                        WsMessage::OrderBook(message)
                    }
                    Err(e) => WsMessage::Error(format!("order_book parse error: {}", e)),
                }
            }
            "subscribed/account_all" | "update/account_all" => {
                match serde_json::from_value::<WsAccountMessage>(v) {
                    Ok(mut message) => {
                        if message.account_id == 0 {
                            message.account_id = message
                                .account
                                .as_ref()
                                .and_then(|value| value.as_i64())
                                .or_else(|| Self::channel_id(&message.channel))
                                .unwrap_or_default();
                        }
                        WsMessage::Account(message)
                    }
                    Err(e) => WsMessage::Error(format!("account_all parse error: {}", e)),
                }
            }
            "subscribed/trade" | "update/trade" => {
                match serde_json::from_value::<WsTradeUpdate>(v) {
                    Ok(message) => WsMessage::Trade(message),
                    Err(e) => WsMessage::Error(format!("trade parse error: {e}")),
                }
            }
            "subscribed/bo_market_stats" | "update/bo_market_stats" => {
                match serde_json::from_value::<WsBoMarketStats>(v) {
                    Ok(mut message) => {
                        // A single-market payload may omit `market_id`; without backfilling it
                        // from the channel name the stats would answer a query for any market.
                        let channel_id = Self::channel_id(&message.channel);
                        if let WsBoMarketStatsPayload::Single(stats) = &mut message.bo_market_stats
                        {
                            if stats.market_id.is_none() {
                                stats.market_id = channel_id;
                            }
                        }
                        WsMessage::BoMarketStats(message)
                    }
                    Err(e) => WsMessage::Error(format!("bo_market_stats parse error: {e}")),
                }
            }
            "subscribed/up_down_candle" | "update/up_down_candle" => {
                match serde_json::from_value::<WsUpDownCandle>(v) {
                    Ok(message) => WsMessage::UpDownCandle(message),
                    Err(e) => WsMessage::Error(format!("up_down_candle parse error: {e}")),
                }
            }
            "subscribed/candle" | "update/candle" => {
                match serde_json::from_value::<WsCandleUpdate>(v) {
                    Ok(message) => WsMessage::Candle(message),
                    Err(e) => WsMessage::Error(format!("candle parse error: {e}")),
                }
            }
            "subscribed/height" | "update/height" => match serde_json::from_value::<WsHeight>(v) {
                Ok(message) => WsMessage::Height(message),
                Err(e) => WsMessage::Error(format!("height parse error: {e}")),
            },
            "subscribed/market_stats" | "update/market_stats" => {
                match serde_json::from_value::<WsMarketStats>(v) {
                    Ok(mut message) => {
                        // The echo is colon separated; the id is not always repeated
                        // in the body, so recover it from the channel.
                        if let Some(stats) = message.market_stats.as_mut() {
                            if stats.market_id == 0 {
                                if let Some((_, id)) = message.channel.rsplit_once(':') {
                                    if let Ok(id) = id.parse::<i64>() {
                                        stats.market_id = id;
                                    }
                                }
                            }
                        }
                        WsMessage::MarketStats(Box::new(message))
                    }
                    Err(e) => WsMessage::Error(format!("market_stats parse error: {e}")),
                }
            }
            "subscribed/account_market" | "update/account_market" => {
                match serde_json::from_value::<WsAccountMarket>(v) {
                    Ok(mut message) => {
                        let ids: Vec<i64> = message
                            .channel
                            .split(':')
                            .skip(1)
                            .filter_map(|part| part.parse::<i64>().ok())
                            .collect();
                        if message.market_id.is_none() {
                            message.market_id = ids.first().copied();
                        }
                        if message.account == 0 {
                            message.account = ids.get(1).copied().unwrap_or_default();
                        }
                        WsMessage::AccountMarket(Box::new(message))
                    }
                    Err(e) => WsMessage::Error(format!("account_market parse error: {e}")),
                }
            }
            "subscribed/account_orders" | "update/account_orders" => {
                match serde_json::from_value::<WsAccountOrders>(v) {
                    Ok(message) => WsMessage::AccountOrders(message),
                    Err(e) => WsMessage::Error(format!("account_orders parse error: {e}")),
                }
            }
            "subscribed/account_all_trades" | "update/account_all_trades" => {
                match serde_json::from_value::<WsAccountAllTrades>(v) {
                    Ok(mut message) => {
                        if message.account == 0 {
                            message.account =
                                Self::channel_id(&message.channel).unwrap_or_default();
                        }
                        WsMessage::AccountAllTrades(message)
                    }
                    Err(e) => WsMessage::Error(format!("account_all_trades parse error: {e}")),
                }
            }
            "subscribed/account_all_positions" | "update/account_all_positions" => {
                match serde_json::from_value::<WsAccountAllPositions>(v) {
                    Ok(mut message) => {
                        if message.account == 0 {
                            message.account =
                                Self::channel_id(&message.channel).unwrap_or_default();
                        }
                        WsMessage::AccountAllPositions(message)
                    }
                    Err(e) => WsMessage::Error(format!("account_all_positions parse error: {e}")),
                }
            }
            "subscribed/account_all_orders" | "update/account_all_orders" => {
                match serde_json::from_value::<WsAccountAllOrders>(v) {
                    Ok(mut message) => {
                        if message.account == 0 {
                            message.account =
                                Self::channel_id(&message.channel).unwrap_or_default();
                        }
                        WsMessage::AccountAllOrders(message)
                    }
                    Err(e) => WsMessage::Error(format!("account_all_orders parse error: {}", e)),
                }
            }
            "subscribed/account_all_assets" | "update/account_all_assets" => {
                match serde_json::from_value::<WsAccountAssets>(v) {
                    Ok(mut message) => {
                        if message.account_id == 0 {
                            message.account_id =
                                Self::channel_id(&message.channel).unwrap_or_default();
                        }
                        WsMessage::AccountAssets(message)
                    }
                    Err(e) => WsMessage::Error(format!("account_all_assets parse error: {}", e)),
                }
            }
            _ => WsMessage::Unknown(v),
        }
    }

    fn channel_id(channel: &str) -> Option<i64> {
        channel
            .split_once(':')
            .or_else(|| channel.split_once('/'))
            .and_then(|(_, id)| id.parse::<i64>().ok())
    }

    /// Build a canonical slash-separated channel subscription payload.
    pub fn channel_subscribe_payload(channel: &str, auth_token: Option<&str>) -> String {
        let mut payload = json!({ "type": "subscribe", "channel": channel });
        if let Some(auth_token) = auth_token {
            payload["auth"] = json!(auth_token);
        }
        payload.to_string()
    }

    fn connection_auth_payload(auth_token: &str) -> String {
        json!({ "type": "auth", "auth": auth_token }).to_string()
    }

    /// Subscription payload for an order book snapshot and updates.
    pub fn order_book_subscribe_payload(market_index: u32) -> String {
        Self::channel_subscribe_payload(&format!("order_book/{market_index}"), None)
    }

    /// Public account snapshot channel; no channel auth is required by the protocol.
    /// The ignored token argument is retained for source compatibility.
    pub fn account_all_subscribe_payload(account_index: i64, _auth_token: Option<&str>) -> String {
        Self::channel_subscribe_payload(&format!("account_all/{account_index}"), None)
    }

    pub fn account_all_assets_subscribe_payload(
        account_index: i64,
        auth_token: Option<&str>,
    ) -> String {
        Self::channel_subscribe_payload(&format!("account_all_assets/{account_index}"), auth_token)
    }

    pub fn account_all_orders_subscribe_payload(
        account_index: i64,
        auth_token: Option<&str>,
    ) -> String {
        Self::channel_subscribe_payload(&format!("account_all_orders/{account_index}"), auth_token)
    }

    async fn subscribe_public_channel(
        &self,
        channel: String,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_channel(channel, None).await
    }

    pub async fn subscribe_order_book(
        &self,
        market_index: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_public_channel(format!("order_book/{market_index}"))
            .await
    }

    /// Subscribe to public trades for a market, including BO markets.
    pub async fn subscribe_trade(&self, market_id: i64) -> Result<(), Box<dyn std::error::Error>> {
        if market_id < 0 {
            return Err("market_id must be non-negative".into());
        }
        self.subscribe_public_channel(format!("trade/{market_id}"))
            .await
    }

    /// Subscribe to one market's binary-options statistics.
    pub async fn subscribe_bo_market_stats(
        &self,
        market_id: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if market_id < 0 {
            return Err("market_id must be non-negative".into());
        }
        self.subscribe_public_channel(format!("bo_market_stats/{market_id}"))
            .await
    }

    /// Subscribe to stats for all binary-options markets. This includes inactive,
    /// settled, and not-yet-open markets; check event metadata before trading.
    pub async fn subscribe_all_bo_market_stats(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_public_channel("bo_market_stats/all".to_string())
            .await
    }

    /// Subscribe to a market's OHLCV candles.
    ///
    /// `resolution` is the duration string the venue accepts (`1m`, `5m`, `15m`,
    /// `1h`, ...). It is checked against the `\d+[smhd]` shape rather than a fixed
    /// list, because the venue adds resolutions and a stale hard-coded list would
    /// refuse the new ones.
    ///
    /// Live: `candle/0/1m` subscribes; `candle/0` is refused with
    /// `30005 Invalid Channel: (candle requires market_id and resolution)`.
    pub async fn subscribe_candle(
        &self,
        market_id: i64,
        resolution: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if market_id < 0 {
            return Err("market_id must be non-negative".into());
        }
        if !is_candle_resolution(resolution) {
            return Err(format!(
                "invalid candle resolution {resolution:?}; expected a number followed by s, m, h or d (e.g. 1m)"
            )
            .into());
        }
        self.subscribe_public_channel(format!("candle/{market_id}/{resolution}"))
            .await
    }

    /// Subscribe to a market's live statistics (mark/index/mid, funding, OI).
    ///
    /// This is the tradable-market sibling of [`Self::subscribe_bo_market_stats`]:
    /// `bo_market_stats` covers binary-options markets and carries a different
    /// payload.
    pub async fn subscribe_market_stats(
        &self,
        market_id: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if market_id < 0 {
            return Err("market_id must be non-negative".into());
        }
        self.subscribe_public_channel(format!("market_stats/{market_id}"))
            .await
    }

    /// Subscribe to the sequencer height heartbeat.
    ///
    /// A stalled `update/height` is the cheapest liveness check available: this
    /// channel carries nothing else, so silence means the venue stopped producing
    /// blocks rather than "nobody traded".
    pub async fn subscribe_height(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_public_channel("height".to_string()).await
    }

    /// Subscribe to this account's notifications. Requires an auth token.
    ///
    /// Live: the venue answers `20001 invalid param : auth field is required:
    /// notification:<idx>` when the subscribe frame carries no `auth`, so a client
    /// without a token gets a venue error rather than silence.
    pub async fn subscribe_notification(
        &self,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_private_channel(format!("notification/{account_index}"))
            .await
    }

    /// Subscribe to the request-for-quote channel. Requires an auth token.
    ///
    /// Live: `30005`/`20001 invalid param : auth field is required: rfq` without a
    /// token. `rfq` carries no account suffix — the token scopes it.
    pub async fn subscribe_rfq(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_private_channel("rfq".to_string()).await
    }

    /// Subscribe to the underlying-price candles for an up/down event series.
    pub async fn subscribe_up_down_candle(
        &self,
        symbol: &str,
        duration: &str,
        resolution: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        fn valid_component(value: &str) -> bool {
            !value.is_empty()
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        }
        if !valid_component(symbol)
            || !valid_component(duration)
            || !matches!(resolution, "1s" | "30s")
        {
            return Err("invalid up_down_candle symbol, duration, or resolution".into());
        }
        self.subscribe_public_channel(format!("up_down_candle/{symbol}/{duration}/{resolution}"))
            .await
    }

    /// Subscribe to an account's general snapshot/updates (BO positions are in `bo_positions`).
    pub async fn subscribe_account_all(
        &self,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_public_channel(format!("account_all/{account_index}"))
            .await
    }

    /// Subscribe to all positions, including binary-options positions.
    ///
    /// This channel carries account state — open positions, their entry prices and unrealised PnL —
    /// so the subscribe frame must carry an auth token, exactly as `account_all_assets`,
    /// `account_all_orders`, `account_orders` and `account_market` do. The venue refuses it without
    /// one (`20001 invalid param : auth field is required`), which is why passing the token is not
    /// optional: without a token this returns a `PermissionDenied` error instead of silently
    /// subscribing to nothing.
    pub async fn subscribe_account_all_positions(
        &self,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_private_channel(format!("account_all_positions/{account_index}"))
            .await
    }

    /// Subscribe to an account's trades across markets.
    ///
    /// Also account data, and therefore also auth-required by the venue (measured: the channel
    /// answers `20001 invalid param : auth field is required` without a token).
    pub async fn subscribe_account_all_trades(
        &self,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_private_channel(format!("account_all_trades/{account_index}"))
            .await
    }

    /// Subscribe to per-market account state, including its singular `bo_position`.
    pub async fn subscribe_account_market(
        &self,
        market_id: i64,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if market_id < 0 {
            return Err("market_id must be non-negative".into());
        }
        self.subscribe_private_channel(format!("account_market/{market_id}/{account_index}"))
            .await
    }

    pub async fn subscribe_account_orders(
        &self,
        market_id: i64,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if market_id < 0 {
            return Err("market_id must be non-negative".into());
        }
        self.subscribe_private_channel(format!("account_orders/{market_id}/{account_index}"))
            .await
    }

    /// Subscribe to all account assets (requires a per-channel auth token).
    pub async fn subscribe_account_all_assets(
        &self,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_private_channel(format!("account_all_assets/{account_index}"))
            .await
    }

    /// Subscribe to all account orders (requires a per-channel auth token).
    pub async fn subscribe_account_all_orders(
        &self,
        account_index: i64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_private_channel(format!("account_all_orders/{account_index}"))
            .await
    }

    /// Backwards-compatible wrapper for earlier examples.
    pub async fn subscribe_orders(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_order_book(0).await
    }

    /// Backwards-compatible wrapper for earlier examples.
    pub async fn subscribe_market_data(
        &self,
        market_index: u8,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_order_book(market_index as u32).await
    }

    /// Backwards-compatible wrapper for earlier examples.
    pub async fn subscribe_positions(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.subscribe_account_all(0).await
    }

    /// Send an unsubscribe request for a channel.
    pub async fn unsubscribe(&self, channel: &str) -> Result<(), Box<dyn std::error::Error>> {
        self.forget_subscription(channel).await;
        let payload = json!({
            "type": "unsubscribe",
            "channel": channel,
        })
        .to_string();
        self.send_command(Message::Text(payload)).await?;
        Ok(())
    }

    async fn send_command(&self, message: Message) -> Result<(), Box<dyn std::error::Error>> {
        let sender = {
            let guard = self.command_tx.lock().await;
            guard.clone()
        };

        let sender = sender.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "WebSocket client is not connected",
            )
        })?;

        sender.send(message).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "WebSocket command channel closed",
            )
        })?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BoOutcome;

    #[test]
    fn test_websocket_client_creation() {
        let client = WebSocketClient::new(
            "wss://mainnet.zklighter.elliot.ai/ws".to_string(),
            Some("test_token".to_string()),
        );
        assert_eq!(client.url, "wss://mainnet.zklighter.elliot.ai/ws");
        assert!(client.auth_token.is_some());
    }

    #[test]
    fn test_order_book_subscription_payload() {
        let payload = WebSocketClient::order_book_subscribe_payload(12);
        assert!(payload.contains("order_book/12"));
    }

    #[test]
    fn test_account_all_orders_subscription_payload() {
        let payload = WebSocketClient::account_all_orders_subscribe_payload(12, Some("auth"));
        let value: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["channel"], "account_all_orders/12");
        assert_eq!(value["auth"], "auth");
    }

    #[test]
    fn parses_graceful_shutdown_notice() {
        assert!(matches!(
            WebSocketClient::parse_message(serde_json::json!({
                "type": "shutdown", "close_in_ms": 7350
            })),
            WsMessage::Shutdown {
                close_in_ms: Some(7350)
            }
        ));
    }

    #[test]
    fn auth_uses_the_documented_auth_field() {
        let value: Value =
            serde_json::from_str(&WebSocketClient::connection_auth_payload("secret-token"))
                .unwrap();
        assert_eq!(value["type"], "auth");
        assert_eq!(value["auth"], "secret-token");
        assert!(value.get("token").is_none());
    }

    #[test]
    fn parses_shared_trade_payload_with_binary_options_market_kind() {
        let parsed = WebSocketClient::parse_message(serde_json::json!({
            "type": "update/trade",
            "channel": "trade:15244",
            "nonce": 123,
            "trades": [{
                "trade_id": 16164557907i64,
                "trade_id_str": "16164557907",
                "tx_hash": "0xabc",
                "type": "trade",
                "market_id": 15244,
                "market_symbol": "BTC-UPDOWN-1H-1",
                "market_kind": "bo",
                "size": "5.0000",
                "price": "0.41",
                "usd_amount": "2.05",
                "ask_id": 281476612587355i64,
                "ask_id_str": "281476612587355",
                "bid_id": 562948334068259i64,
                "bid_id_str": "562948334068259",
                "ask_account_id": 7,
                "bid_account_id": 8,
                "is_maker_ask": false,
                "timestamp": 1773854156654i64,
                "transaction_time": 1773854156686065i64,
                "block_height": 198321831
            }],
            "liquidation_trades": []
        }));
        let WsMessage::Trade(update) = parsed else {
            panic!("expected typed trade update");
        };
        let trade = &update.trades[0];
        assert_eq!(trade.market_kind.as_deref(), Some("bo"));
        assert_eq!(trade.ask_account_id, Some(7));
        assert_eq!(trade.bid_account_id, Some(8));
        assert_eq!(trade.is_maker_ask, Some(false));
        assert_eq!(trade.price, "0.41");
    }

    #[test]
    fn parses_binary_option_market_stats_single_and_all() {
        let single = WebSocketClient::parse_message(serde_json::json!({
            "type": "update/bo_market_stats",
            "channel": "bo_market_stats:15244",
            "timestamp": 123,
            "bo_market_stats": {
                "market_id": 15244,
                "symbol": "BTC-UPDOWN-1H-1",
                "best_bid_price": "0.41",
                "best_ask_price": "0.43",
                "daily_quote_token_volume": 10,
                "status": "active",
                "outcome": 0
            }
        }));
        let WsMessage::BoMarketStats(single) = single else {
            panic!("expected typed single-market stats");
        };
        assert_eq!(
            single.market(15244).unwrap().best_bid_price.as_deref(),
            Some("0.41")
        );

        let all = WebSocketClient::parse_message(serde_json::json!({
            "type": "subscribed/bo_market_stats",
            "channel": "bo_market_stats:all",
            "bo_market_stats": {
                "15244": {"market_id": 15244, "status": "active"},
                "15254": {"market_id": 15254, "status": "settled"}
            }
        }));
        let WsMessage::BoMarketStats(all) = all else {
            panic!("expected typed all-market stats");
        };
        assert_eq!(
            all.market(15254).unwrap().status.as_deref(),
            Some("settled")
        );
    }

    #[test]
    fn parses_up_down_candles_and_bo_account_positions() {
        let candle = WebSocketClient::parse_message(serde_json::json!({
            "type": "subscribed/up_down_candle",
            "channel": "up_down_candle:btc:1h:1s",
            "timestamp": 123,
            "candles": [{
                "symbol": "btc", "duration": "1h", "resolution": "1s",
                "timestamp": 120, "open": "100.1", "high": "100.2",
                "low": "99.9", "close": "100.0", "provider": "chainlink",
                "feed_id": "0xfeed"
            }]
        }));
        let WsMessage::UpDownCandle(candle) = candle else {
            panic!("expected typed up/down candles");
        };
        assert_eq!(candle.candles[0].timestamp, 120);
        assert_eq!(candle.candles[0].close, "100.0");

        let positions = WebSocketClient::parse_message(serde_json::json!({
            "type": "subscribed/account_all_positions",
            "channel": "account_all_positions:7",
            "positions": {},
            "bo_positions": {
                "15244": {"market_id": 15244, "entry_quote": "2.5",
                    "avg_entry_price": "0.5", "sign": -1, "size": "5.0"}
            },
            "shares": [], "transaction_time": 123
        }));
        let WsMessage::AccountAllPositions(positions) = positions else {
            panic!("expected typed account positions");
        };
        assert_eq!(positions.account, 7);
        assert!(positions.bo_positions["15244"].is_no());
        assert_eq!(
            positions.bo_positions["15244"].outcome(),
            Some(BoOutcome::No)
        );
        assert_eq!(positions.bo_positions["15244"].signed_size(), Some(-5.0));
    }

    #[test]
    fn bo_position_without_sign_reports_no_side_instead_of_yes() {
        let positions = WebSocketClient::parse_message(serde_json::json!({
            "type": "subscribed/account_all_positions",
            "channel": "account_all_positions:7",
            "positions": {},
            "bo_positions": {
                "15244": {"market_id": 15244, "entry_quote": "2.5",
                    "avg_entry_price": "0.5", "size": "5.0"}
            },
            "shares": [], "transaction_time": 123
        }));
        let WsMessage::AccountAllPositions(positions) = positions else {
            panic!("expected typed account positions");
        };
        let position = &positions.bo_positions["15244"];
        // Absence of `sign` is unknown side, not YES.
        assert_eq!(position.sign, None);
        assert_eq!(position.outcome(), None);
        assert!(!position.is_no());
        assert_eq!(position.signed_size(), None);

        // An out-of-range sign is not guessed at either.
        let mut bad = (*position).clone();
        bad.sign = Some(0);
        assert_eq!(bad.outcome(), None);
        assert_eq!(bad.signed_size(), None);

        // A parseable size still yields a signed size once the side is known.
        let mut yes = (*position).clone();
        yes.sign = Some(1);
        assert_eq!(yes.outcome(), Some(BoOutcome::Yes));
        assert_eq!(yes.signed_size(), Some(5.0));
    }

    #[test]
    fn account_market_decodes_the_singular_bo_position() {
        let message = WebSocketClient::parse_message(serde_json::json!({
            "type": "update/account_market",
            "channel": "account_market:15244:7",
            "orders": [], "trades": [], "assets": null,
            "funding_history": null, "position": null,
            "bo_position": {"market_id": 15244, "entry_quote": "2.5",
                "avg_entry_price": "0.5", "sign": 1, "size": "5.0"}
        }));
        let WsMessage::AccountMarket(message) = message else {
            panic!("expected account_market message");
        };
        assert_eq!(message.market_id, Some(15244));
        assert_eq!(message.account, 7);
        assert_eq!(message.bo_position.unwrap().sign, Some(1));
    }

    #[test]
    fn bo_market_stats_backfills_the_market_id_from_the_channel() {
        let update = WebSocketClient::parse_message(serde_json::json!({
            "type": "update/bo_market_stats",
            "channel": "bo_market_stats/15244",
            "timestamp": 123,
            "bo_market_stats": {
                "symbol": "BTC-UPDOWN-1H-1",
                "best_bid_price": "0.41",
                "best_ask_price": "0.43",
                "status": "active"
            }
        }));
        let WsMessage::BoMarketStats(update) = update else {
            panic!("expected typed single-market stats");
        };
        let stats = update.market(15244).expect("own market id resolves");
        assert_eq!(stats.market_id, Some(15244));
        assert_eq!(stats.best_bid_price.as_deref(), Some("0.41"));
        // Another market must not be answered with this payload's prices.
        assert!(update.market(15254).is_none());
    }

    #[test]
    fn order_book_state_applies_deltas_deletions_and_detects_gaps() {
        assert!(WsOrderBookState::is_zero_quantity("0.0000"));
        assert!(WsOrderBookState::is_zero_quantity("-0"));
        assert!(!WsOrderBookState::is_zero_quantity(
            "0.0000000000000000000000001"
        ));
        let mut state = WsOrderBookState::default();
        let snapshot = WebSocketClient::parse_message(serde_json::json!({
            "type": "subscribed/order_book", "channel": "order_book:15244",
            "order_book": {
                "asks": [{"price": "0.52", "size": "3.0"}],
                "bids": [{"price": "0.48", "size": "5.0"}],
                "nonce": 10, "begin_nonce": 0
            }
        }));
        let WsMessage::OrderBook(snapshot) = snapshot else {
            panic!("expected book")
        };
        assert_eq!(state.apply(&snapshot), WsOrderBookApply::Snapshot);
        assert_eq!(state.market_id(), Some(15244));
        assert_eq!(state.best_ask(), Some(("0.52", "3.0")));
        assert_eq!(state.best_bid(), Some(("0.48", "5.0")));

        let delta = WebSocketClient::parse_message(serde_json::json!({
            "type": "update/order_book", "channel": "order_book:15244",
            "order_book": {
                "asks": [{"price": "0.52", "size": "0"}],
                "bids": [{"price": "0.49", "size": "2.0"}],
                "nonce": 12, "begin_nonce": 10
            }
        }));
        let WsMessage::OrderBook(delta) = delta else {
            panic!("expected book")
        };
        assert_eq!(state.apply(&delta), WsOrderBookApply::Update);
        assert!(!state.asks().contains_key("0.52"));
        assert_eq!(state.bids().get("0.49").map(String::as_str), Some("2.0"));
        assert_eq!(state.best_bid(), Some(("0.49", "2.0")));
        assert_eq!(state.best_ask(), None);

        let gap = WebSocketClient::parse_message(serde_json::json!({
            "type": "update/order_book", "channel": "order_book:15244",
            "order_book": {"asks": [], "bids": [], "nonce": 15, "begin_nonce": 13}
        }));
        let WsMessage::OrderBook(gap) = gap else {
            panic!("expected book")
        };
        assert_eq!(
            state.apply(&gap),
            WsOrderBookApply::Gap {
                expected: 12,
                received: 13
            }
        );
        assert!(!state.is_synced());
        assert_eq!(state.apply(&gap), WsOrderBookApply::AwaitingSnapshot);
        state.reset();
        assert_eq!(state.apply(&gap), WsOrderBookApply::Snapshot);
    }

    #[tokio::test]
    async fn reconnect_reauthenticates_and_replays_private_channels_after_connected() {
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (done_tx, done_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            for connection in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let (mut write, mut read) = socket.split();
                let auth_frame = tokio::time::timeout(Duration::from_secs(2), read.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let Message::Text(auth_frame) = auth_frame else {
                    panic!("expected connection auth frame");
                };
                let auth_json: Value = serde_json::from_str(&auth_frame).unwrap();
                assert_eq!(auth_json["type"], "auth");
                assert_eq!(auth_json["auth"], "test-token");

                if connection == 1 {
                    assert!(
                        tokio::time::timeout(Duration::from_millis(100), read.next())
                            .await
                            .is_err(),
                        "replayed subscriptions must wait for the connected frame"
                    );
                }
                write
                    .send(Message::Text(
                        json!({ "type": "connected", "session_id": format!("s{connection}") })
                            .to_string(),
                    ))
                    .await
                    .unwrap();

                let subscription = tokio::time::timeout(Duration::from_secs(2), read.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let Message::Text(subscription) = subscription else {
                    panic!("expected channel subscription");
                };
                let subscription: Value = serde_json::from_str(&subscription).unwrap();
                assert_eq!(subscription["type"], "subscribe");
                assert_eq!(subscription["channel"], "account_market/15244/7");
                assert_eq!(subscription["auth"], "test-token");

                if connection == 0 {
                    write
                        .send(Message::Text(
                            json!({ "type": "shutdown", "close_in_ms": 1000 }).to_string(),
                        ))
                        .await
                        .unwrap();
                } else {
                    let _ = done_tx.send(());
                    let _ = write.send(Message::Close(None)).await;
                    break;
                }
            }
        });

        let client = WebSocketClient::new(format!("ws://{address}"), Some("test-token".into()));
        let policy = ReconnectPolicy {
            max_attempts: None,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(10),
            read_idle_timeout: Some(Duration::from_secs(2)),
        };
        let mut rx = client.connect_resilient(policy).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if matches!(rx.recv().await, Some(WsMessage::Connected(_))) {
                    break;
                }
            }
        })
        .await
        .unwrap();
        client.subscribe_account_market(15244, 7).await.unwrap();

        tokio::time::timeout(Duration::from_secs(5), done_rx)
            .await
            .expect("second connection should replay")
            .expect("mock server should complete");
        client.shutdown();
        server.await.unwrap();
    }

    #[test]
    fn channel_names_and_private_auth_are_protocol_correct() {
        let public: Value = serde_json::from_str(&WebSocketClient::channel_subscribe_payload(
            "bo_market_stats/15244",
            None,
        ))
        .unwrap();
        assert_eq!(public["channel"], "bo_market_stats/15244");
        assert!(public.get("auth").is_none());
        let private: Value = serde_json::from_str(&WebSocketClient::channel_subscribe_payload(
            "account_market/15244/7",
            Some("auth-token"),
        ))
        .unwrap();
        assert_eq!(private["channel"], "account_market/15244/7");
        assert_eq!(private["auth"], "auth-token");
        assert!(WebSocketClient::subscription_requires_auth(
            "account_orders/1/2"
        ));
        assert!(!WebSocketClient::subscription_requires_auth(
            "order_book/15244"
        ));
    }

    #[tokio::test]
    async fn account_data_channels_refuse_to_subscribe_without_a_token() {
        // `account_all_positions` and `account_all_trades` carry account state (positions, entry
        // prices, unrealised PnL, fill history), and the venue refuses both without an `auth` field:
        // `20001 invalid param : auth field is required`. Subscribing to them through the public path
        // sent exactly that refused frame, so the caller got an error frame the parser
        // swallowed — silence instead of either data or an error.
        let client = WebSocketClient::new("ws://127.0.0.1:9/stream".to_string(), None);
        let positions = client
            .subscribe_account_all_positions(692_603)
            .await
            .expect_err("account data must not be subscribed without a token");
        assert!(
            positions.to_string().contains("auth token"),
            "got {positions}"
        );
        let trades = client
            .subscribe_account_all_trades(692_603)
            .await
            .expect_err("account data must not be subscribed without a token");
        assert!(trades.to_string().contains("auth token"), "got {trades}");
        for channel in ["account_all_positions/692603", "account_all_trades/692603"] {
            assert!(
                WebSocketClient::subscription_requires_auth(channel),
                "{channel} must be replayed with its token after a reconnect"
            );
        }

        // With a token the refusal changes from "no auth token" to "not connected": the token is
        // attached now and the only thing missing is a socket, which is what these tests refuse to
        // open.
        let authed = WebSocketClient::new(
            "ws://127.0.0.1:9/stream".to_string(),
            Some("tok".to_string()),
        );
        let error = authed
            .subscribe_account_all_positions(692_603)
            .await
            .expect_err("there is no server on port 9");
        assert!(!error.to_string().contains("auth token"), "got {error}");
        assert!(error.to_string().contains("not connected"), "got {error}");
    }
}

/// `true` for a venue candle resolution such as `1m`, `15m`, `4h` or `1d`.
pub fn is_candle_resolution(resolution: &str) -> bool {
    let (digits, unit) = resolution.split_at(resolution.len().saturating_sub(1));
    !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
        && matches!(unit, "s" | "m" | "h" | "d")
}

/// Recognise the venue's error reply and render it as `venue error <code>: <message>`.
///
/// Two spellings have been seen live: nested
/// `{"error":{"code":20001,"message":"invalid param : auth field is required: rfq"}}` and flattened
/// `{"code":20001,"message":".."}`. Neither carries a `type`, so both used to fall through to
/// `WsMessage::Unknown` and a caller subscribing with a bad token saw no error at all.
///
/// Conservative on purpose: a normal payload that merely happens to carry a `code` field (a
/// `sendtx` acknowledgement carries `code: 200`) must still parse as its own variant, so a `code`
/// only makes a frame an error when it is not 200, and the flattened spelling is only read from a
/// frame with no `type`.
fn venue_error(value: &Value) -> Option<String> {
    fn code_of(value: &Value) -> Option<i64> {
        value.get("code").and_then(|code| {
            code.as_i64()
                .or_else(|| code.as_str().and_then(|text| text.trim().parse().ok()))
        })
    }
    fn message_of(value: &Value) -> String {
        value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }

    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        return Some(match code_of(error) {
            Some(code) => format!("venue error {code}: {}", message_of(error)),
            None => format!("venue error: {}", message_of(error)),
        });
    }
    if value.get("type").is_some() {
        return None;
    }
    let code = code_of(value)?;
    if code == 200 {
        return None;
    }
    Some(format!("venue error {code}: {}", message_of(value)))
}

#[cfg(test)]
mod channel_parity_tests {
    use super::*;

    #[test]
    fn height_frames_parse_in_both_phases() {
        // Shapes captured live from wss://mainnet.zklighter.elliot.ai/stream.
        let snapshot = r#"{"channel":"height","height":421426864,"timestamp":1796753123304,"type":"subscribed/height"}"#;
        let update = r#"{"channel":"height","height":421426878,"timestamp":1796753123805,"type":"update/height"}"#;

        for raw in [snapshot, update] {
            let value: Value = serde_json::from_str(raw).expect("valid json");
            match WebSocketClient::parse_message(value) {
                WsMessage::Height(height) => {
                    assert_eq!(height.channel, "height");
                    assert!(height.height > 0, "height must be a height, not a default");
                    assert!(height.timestamp.is_some());
                }
                other => panic!("expected a height message, got {other:?}"),
            }
        }
    }

    #[test]
    fn candle_frames_parse_with_the_capital_v_quote_volume() {
        let raw = r#"{"candles":[{"t":1796753100000,"o":1434.3,"h":1435.1,"l":1432.68,"c":1432.74,"v":23.9186,"V":34282.58046999999,"i":43040332032}],"channel":"candle:0:1m","timestamp":1796753125419,"type":"subscribed/candle"}"#;
        let value: Value = serde_json::from_str(raw).expect("valid json");
        match WebSocketClient::parse_message(value) {
            WsMessage::Candle(candle) => {
                assert_eq!(candle.channel, "candle:0:1m");
                assert_eq!(candle.candles.len(), 1);
                let bar = &candle.candles[0];
                assert_eq!(bar.t, 1_796_753_100_000);
                assert!((bar.c - 1432.74).abs() < f64::EPSILON);
                assert!(
                    bar.quote_volume > bar.v,
                    "V is the quote volume: {} should exceed base volume {}",
                    bar.quote_volume,
                    bar.v
                );
                assert_eq!(bar.i, 43_040_332_032);
            }
            other => panic!("expected a candle message, got {other:?}"),
        }
    }

    #[test]
    fn market_stats_frames_recover_the_market_id_from_the_colon_channel() {
        let raw = r#"{"channel":"market_stats:0","market_stats":{"symbol":"ETH","market_id":0,"index_price":"1433.50","mark_price":"1432.84","mid_price":"1432.65","best_ask_price":"1432.69","best_bid_price":"1432.60","open_interest":"55397506.339768","open_interest_limit":"72057594037927936.000000","open_interest_usd":"110795012.679536","funding_clamp_small":"0.0500","funding_clamp_big":"4.0000","last_trade_price":"1432.68","current_funding_rate":"0.0012","funding_rate":"0.0012","funding_timestamp":1796752800001,"daily_base_token_volume":147985.6305,"daily_quote_token_volume":213341580.05275,"daily_price_low":1406.24,"daily_price_high":1465.81,"daily_price_change":-1.4729241877256318,"base_interest_rate":"0.0100","premium":"-0.0335"},"timestamp":1796753124455,"type":"subscribed/market_stats"}"#;
        let value: Value = serde_json::from_str(raw).expect("valid json");
        match WebSocketClient::parse_message(value) {
            WsMessage::MarketStats(stats) => {
                let inner = stats.market_stats.as_ref().expect("stats body");
                assert_eq!(inner.symbol, "ETH");
                assert_eq!(inner.index_price, "1433.50", "prices stay strings");
                assert_eq!(inner.funding_timestamp, Some(1_796_752_800_001));
                assert!((inner.daily_price_change + 1.4729241877256318).abs() < 1e-12);
            }
            other => panic!("expected market stats, got {other:?}"),
        }
    }

    #[test]
    fn a_market_stats_frame_without_a_body_does_not_panic() {
        let value: Value =
            serde_json::from_str(r#"{"channel":"market_stats:7","type":"update/market_stats"}"#)
                .expect("valid json");
        match WebSocketClient::parse_message(value) {
            WsMessage::MarketStats(stats) => assert!(stats.market_stats.is_none()),
            other => panic!("expected market stats, got {other:?}"),
        }
    }

    #[test]
    fn candle_resolution_validation_matches_the_venue_grammar() {
        for good in ["1s", "1m", "5m", "15m", "30m", "1h", "4h", "1d"] {
            assert!(is_candle_resolution(good), "{good} should be accepted");
        }
        for bad in [
            "", "m", "1", "1M", "1w", "1 m", "1m
", "-1m", "1.5m",
        ] {
            assert!(!is_candle_resolution(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn subscribe_payloads_match_the_documented_channel_grammar() {
        assert_eq!(
            WebSocketClient::channel_subscribe_payload("candle/0/1m", None),
            r#"{"channel":"candle/0/1m","type":"subscribe"}"#
        );
        assert_eq!(
            WebSocketClient::channel_subscribe_payload("height", None),
            r#"{"channel":"height","type":"subscribe"}"#
        );
        // Auth-required channels carry the token inside the frame, not the header.
        let with_auth =
            WebSocketClient::channel_subscribe_payload("notification/692603", Some("tok"));
        assert!(with_auth.contains(r#""auth":"tok""#), "got {with_auth}");
    }

    #[test]
    fn account_all_frames_parse_the_snapshot_shape() {
        // Shape of a captured `subscribed/account_all` frame: the account block, a positions array,
        // the asset map and the binary-options map all ride in one message.
        let value = json!({
            "type": "subscribed/account_all",
            "channel": "account_all:692603",
            "account_id": 692603,
            "available_balance": "12450.512000",
            "account_trading_mode": 0,
            "account": {
                "account_index": 692603,
                "l1_address": "0x1a2b3c",
                "available_balance": "12450.512000",
                "margin_mode": 0
            },
            "positions": [{
                "market_id": 1, "symbol": "BTC", "sign": 1, "position": "0.00005",
                "avg_entry_price": "47000.00", "position_value": "2.35",
                "unrealized_pnl": "-0.01", "liquidation_price": "0.00",
                "margin_mode": 0, "open_order_count": 2
            }],
            "orders": [],
            "assets": { "USDC": { "asset_id": 3, "balance": "12450.512000" } },
            "bo_positions": {
                "15244": {"market_id": 15244, "entry_quote": "2.5",
                    "avg_entry_price": "0.5", "sign": -1, "size": "5.0"}
            },
            "timestamp": 1796753123304i64
        });
        match WebSocketClient::parse_message(value) {
            WsMessage::Account(account) => {
                assert_eq!(account.msg_type, "subscribed/account_all");
                assert_eq!(account.channel, "account_all:692603");
                assert_eq!(account.account_id, 692_603);
                assert_eq!(account.available_balance.as_deref(), Some("12450.512000"));
                assert_eq!(account.account_trading_mode, Some(0));
                let positions = account
                    .positions
                    .as_ref()
                    .and_then(Value::as_array)
                    .expect("positions array");
                assert_eq!(positions.len(), 1);
                assert_eq!(positions[0]["sign"], 1);
                let bo = account.bo_positions.as_ref().expect("bo positions");
                assert!(bo["15244"].is_no(), "sign -1 is the NO outcome");
            }
            other => panic!("expected an account_all message, got {other:?}"),
        }
    }

    #[test]
    fn account_orders_frames_parse_orders_grouped_by_market() {
        let value = json!({
            "type": "update/account_orders",
            "channel": "account_orders:1:692603",
            "account": 692603,
            "nonce": 1796753123304000i64,
            "orders": {
                "1": [{
                    "order_index": 281476612587355i64,
                    "client_order_index": 281474976710656i64,
                    "order_id": "281476612587355",
                    "client_order_id": "281474976710656",
                    "market_index": 1,
                    "base_amount": "0.0010",
                    "price": "47000.00",
                    "remaining_base_amount": "0.0010",
                    "filled_base_amount": "0.0000",
                    "filled_quote_amount": "0.0000",
                    "is_ask": true,
                    "side": "sell",
                    "type": "limit",
                    "time_in_force": "good-till-time",
                    "reduce_only": false,
                    "trigger_price": "0.00",
                    "status": "open",
                    "created_at": 1773854156654i64,
                    "updated_at": 1773854156654i64
                }]
            }
        });
        match WebSocketClient::parse_message(value) {
            WsMessage::AccountOrders(orders) => {
                assert_eq!(orders.msg_type, "update/account_orders");
                assert_eq!(orders.channel, "account_orders:1:692603");
                assert_eq!(orders.account, 692_603);
                assert_eq!(orders.nonce, 1_796_753_123_304_000);
                let market = orders.orders.get("1").expect("orders keyed by market id");
                assert_eq!(market.len(), 1);
                assert_eq!(market[0].order_index, 281_476_612_587_355);
                assert_eq!(market[0].base_amount, "0.0010");
                assert_eq!(market[0].price, "47000.00");
                assert!(market[0].is_ask, "is_ask must not be dropped on the floor");
                assert_eq!(market[0].order_type.as_deref(), Some("limit"));
            }
            other => panic!("expected account_orders, got {other:?}"),
        }
    }

    #[test]
    fn account_all_assets_frames_parse_balances_and_recover_the_account() {
        let value = json!({
            "type": "subscribed/account_all_assets",
            "channel": "account_all_assets:692603",
            "assets": {
                "USDC": {
                    "asset_id": 3, "symbol": "USDC", "balance": "12450.512000",
                    "available_balance": "12000.000000", "locked_balance": "450.512000"
                },
                "LIT": {
                    "asset_id": 1, "symbol": "LIT", "balance": "0.000000",
                    "available_balance": "0.000000", "locked_balance": "0.000000"
                }
            }
        });
        match WebSocketClient::parse_message(value) {
            WsMessage::AccountAssets(assets) => {
                // The venue omits `account_id` on this channel, so it is recovered from the channel
                // name — a default of 0 would answer a query for any account.
                assert_eq!(assets.account_id, 692_603);
                assert_eq!(assets.channel, "account_all_assets:692603");
                assert_eq!(assets.assets.len(), 2);
                let usdc = assets.assets.get("USDC").expect("USDC balance");
                assert_eq!(usdc.asset_index, 3, "`asset_id` is the asset index");
                assert_eq!(usdc.total_balance.as_deref(), Some("12450.512000"));
                assert_eq!(usdc.available_balance.as_deref(), Some("12000.000000"));
                assert_eq!(usdc.locked_balance.as_deref(), Some("450.512000"));
            }
            other => panic!("expected account assets, got {other:?}"),
        }
    }

    #[test]
    fn account_all_orders_frames_parse_orders_keyed_by_market() {
        let value = json!({
            "type": "update/account_all_orders",
            "channel": "account_all_orders:692603",
            "account": 692603,
            "nonce": 1796753123304000i64,
            "orders": {
                "0": [{
                    "order_index": 562948334068259i64,
                    "client_order_index": 281474976710657i64,
                    "market_index": 0,
                    "base_amount": "0.5000",
                    "price": "1432.70",
                    "remaining_base_amount": "0.5000",
                    "is_ask": false,
                    "side": "buy",
                    "type": "limit",
                    "time_in_force": "post-only",
                    "reduce_only": false,
                    "status": "open"
                }],
                "15244": [{
                    "order_index": 562948334068260i64,
                    "market_index": 15244,
                    "base_amount": "5.0000",
                    "price": "0.41",
                    "is_ask": true,
                    "type": "limit",
                    "time_in_force": "good-till-time",
                    "status": "open"
                }]
            }
        });
        match WebSocketClient::parse_message(value) {
            WsMessage::AccountAllOrders(orders) => {
                assert_eq!(orders.account, 692_603);
                assert_eq!(orders.channel, "account_all_orders:692603");
                assert_eq!(orders.nonce, 1_796_753_123_304_000);
                assert_eq!(orders.orders.len(), 2, "both markets must survive");
                let eth = orders.orders.get("0").expect("ETH market");
                assert_eq!(eth[0].price, "1432.70");
                assert!(!eth[0].is_ask);
                let bo = orders.orders.get("15244").expect("binary-options market");
                assert_eq!(bo[0].market_index, 15_244);
                assert!(bo[0].is_ask);
            }
            other => panic!("expected account_all_orders, got {other:?}"),
        }
    }

    #[test]
    fn account_all_trades_frames_parse_the_snapshot_and_the_volumes() {
        let value = json!({
            "type": "subscribed/account_all_trades",
            "channel": "account_all_trades:692603",
            "account": 692603,
            "trades": [{
                "trade_id": 16164557907i64,
                "trade_id_str": "16164557907",
                "tx_hash": "0x8f2a",
                "type": "trade",
                "market_id": 0,
                "size": "0.5000",
                "price": "1432.68",
                "usd_amount": "716.34",
                "ask_id": 281476612587355i64,
                "bid_id": 562948334068259i64,
                "ask_account_id": 692603,
                "bid_account_id": 1234,
                "is_maker_ask": false,
                "timestamp": 1773854156654i64,
                "transaction_time": 1773854156686065i64,
                "block_height": 198321831
            }],
            "total_volume": 1234567.89,
            "monthly_volume": 12345.67,
            "weekly_volume": 3456.78,
            "daily_volume": 567.89
        });
        match WebSocketClient::parse_message(value) {
            WsMessage::AccountAllTrades(trades) => {
                assert_eq!(trades.account, 692_603);
                assert_eq!(trades.channel, "account_all_trades:692603");
                assert_eq!(trades.daily_volume, Some(567.89));
                let WsAccountTradesPayload::Snapshot(snapshot) = &trades.trades else {
                    panic!(
                        "a list of trades must decode as a snapshot, got {:?}",
                        trades.trades
                    );
                };
                assert_eq!(snapshot.len(), 1);
                let trade = &snapshot[0];
                assert_eq!(trade.trade_id, Some(16_164_557_907));
                assert_eq!(trade.market_index, 0);
                assert_eq!(trade.base_amount, "0.5000");
                assert_eq!(trade.price, "1432.68");
                assert_eq!(trade.is_maker_ask, Some(false));
                assert_eq!(trade.ask_account_id, Some(692_603));
            }
            other => panic!("expected account_all_trades, got {other:?}"),
        }
    }

    #[test]
    fn venue_error_frames_are_surfaced_in_both_spellings() {
        // Captured live for a subscribe whose frame carried no `auth` field.
        let nested =
            r#"{"error":{"code":20001,"message":"invalid param : auth field is required: rfq"}}"#;
        match WebSocketClient::parse_message(serde_json::from_str(nested).expect("valid json")) {
            WsMessage::Error(text) => assert_eq!(
                text,
                "venue error 20001: invalid param : auth field is required: rfq"
            ),
            other => panic!("a nested venue error must be surfaced, got {other:?}"),
        }

        // The same refusal, flattened, and with the request id echoed alongside it.
        let flattened = r#"{"id":"7","code":20001,"message":"invalid param : auth field is required: notification:692603"}"#;
        match WebSocketClient::parse_message(serde_json::from_str(flattened).expect("valid json")) {
            WsMessage::Error(text) => assert!(
                text.starts_with("venue error 20001: ") && text.contains("notification:692603"),
                "got {text}"
            ),
            other => panic!("a flattened venue error must be surfaced, got {other:?}"),
        }
    }

    #[test]
    fn a_payload_that_merely_carries_code_200_is_not_an_error() {
        // `sendtx` acknowledgements and several subscribed/ echoes carry `code: 200`. Treating any
        // frame with a `code` as an error would turn a healthy stream into a wall of errors.
        let assets = json!({
            "type": "subscribed/account_all_assets",
            "channel": "account_all_assets:7",
            "code": 200,
            "assets": { "USDC": { "asset_id": 3, "balance": "1.000000" } }
        });
        match WebSocketClient::parse_message(assets) {
            WsMessage::AccountAssets(parsed) => assert_eq!(parsed.account_id, 7),
            other => panic!("code 200 must not hide the typed payload, got {other:?}"),
        }
        // An untyped success frame is unmodelled, not an error.
        assert!(matches!(
            WebSocketClient::parse_message(json!({ "code": 200, "tx_hash": ["0xabc"] })),
            WsMessage::Unknown(_)
        ));
        // A numeric string is a code too — the venue mixes the two freely.
        match WebSocketClient::parse_message(
            json!({ "code": "30005", "message": "Invalid Channel" }),
        ) {
            WsMessage::Error(text) => assert_eq!(text, "venue error 30005: Invalid Channel"),
            other => panic!("expected a venue error, got {other:?}"),
        }
    }
}
