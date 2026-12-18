//! Market-data REST wrappers: chain height, per-market order-book orders,
//! mark-price candles, price charts, synthetic spot info and the token list.

use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/currentHeight
// ─────────────────────────────────────────────────────────────────────────

/// Current L2 block height.
///
/// OpenAPI: `CurrentHeight` (`code`, `message`, `height`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CurrentHeight {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    /// Latest L2 block height the sequencer has committed.
    #[serde(default)]
    pub height: i64,
}

impl LighterClient {
    /// Fetch the current L2 block height.
    ///
    /// OpenAPI: `GET /api/v1/currentHeight`.
    ///
    /// **Measured live 2026-12-12**: no auth is involved. The path answers `403` with a
    /// CloudFront `403 ERROR` page (`X-Cache: Error from cloudfront`) for a bare request,
    /// for `authorization: <token>` and for `?auth=<token>` alike — and the same is true
    /// of the other block/tx reads (`blocks`, `txs`, `block`, `blockTxs`, `currentStatus`).
    /// It is a CDN/path-level block, not a permission check, so this method deliberately
    /// sends no token and keeps its signature; a `403` here is not something auth can fix.
    pub async fn get_current_height(&self) -> Result<CurrentHeight> {
        let url = format!("{}/api/v1/currentHeight", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/orderBookOrders
// ─────────────────────────────────────────────────────────────────────────

/// A resting order as returned by `orderBookOrders`.
///
/// OpenAPI: `SimpleOrder`. Note the *owner* field is `owner_account_index`
/// (not `account_index`) and sizes are decimal strings.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SimpleOrder {
    #[serde(default)]
    pub order_index: i64,
    #[serde(default)]
    pub order_id: String,
    #[serde(default)]
    pub owner_account_index: i64,
    #[serde(default)]
    pub initial_base_amount: String,
    #[serde(default)]
    pub remaining_base_amount: String,
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub order_expiry: i64,
    #[serde(default)]
    pub transaction_time: i64,
}

/// Resting orders on both sides of one market's book.
///
/// OpenAPI: `OrderBookOrders` (`code`, `message`, `total_asks`, `asks`,
/// `total_bids`, `bids`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrderBookOrders {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    /// Total number of ask levels on the book (may exceed `asks.len()`).
    #[serde(default)]
    pub total_asks: i64,
    #[serde(default)]
    pub asks: Vec<SimpleOrder>,
    #[serde(default)]
    pub total_bids: i64,
    #[serde(default)]
    pub bids: Vec<SimpleOrder>,
}

/// Query string for `GET /api/v1/orderBookOrders`.
pub fn order_book_orders_query(market_id: i16, limit: i64) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("market_id", market_id);
    q.push("limit", limit);
    q.to_query()
}

impl LighterClient {
    /// Fetch individual resting orders for one market's book.
    ///
    /// `limit` is 1..=250 per the spec. Unlike
    /// [`get_order_book`](LighterClient::get_order_book) this returns full order
    /// details (owner, order id, expiry) rather than aggregated price levels.
    ///
    /// OpenAPI: `GET /api/v1/orderBookOrders?market_id=<id>&limit=<n>`.
    pub async fn get_order_book_orders(
        &self,
        market_id: i16,
        limit: i64,
    ) -> Result<OrderBookOrders> {
        if !(1..=250).contains(&limit) {
            return Err(ApiError::Validation(format!(
                "limit {limit} out of range 1..=250"
            )));
        }
        let url = format!(
            "{}/api/v1/orderBookOrders?{}",
            self.base_url,
            order_book_orders_query(market_id, limit)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/markPriceCandles
// ─────────────────────────────────────────────────────────────────────────

/// One mark-price candle.
///
/// OpenAPI: `MarkPriceCandle`, whose wire keys are the short forms
/// `t`/`o`/`h`/`l`/`c`/`sc`; they are renamed here to readable names (same
/// pattern as `WsAccountMessage`'s `#[serde(rename = "type")]`). Values are
/// JSON numbers, unlike [`Candle`](crate::types::Candle) which carries decimal
/// strings.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarkPriceCandle {
    /// `t` — candle open timestamp (milliseconds).
    #[serde(default, rename = "t")]
    pub timestamp: i64,
    /// `o`
    #[serde(default, rename = "o")]
    pub open: f64,
    /// `h`
    #[serde(default, rename = "h")]
    pub high: f64,
    /// `l`
    #[serde(default, rename = "l")]
    pub low: f64,
    /// `c`
    #[serde(default, rename = "c")]
    pub close: f64,
    /// `sc` — number of mark-price samples folded into the candle.
    #[serde(default, rename = "sc")]
    pub sample_count: i64,
}

/// Mark-price candle series.
///
/// OpenAPI: `MarkPriceCandles`, whose body is `{"r": <resolution>,
/// "c": [<candle>, ...]}` — so both fields need renaming.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarkPriceCandles {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    /// `r` — echo of the requested resolution (e.g. `"1h"`).
    #[serde(default, rename = "r")]
    pub resolution: String,
    /// `c` — the candles.
    #[serde(default, rename = "c")]
    pub candles: Vec<MarkPriceCandle>,
}

/// Resolutions accepted by `markPriceCandles` (OpenAPI enum on `resolution`).
pub const MARK_PRICE_RESOLUTIONS: [&str; 8] = ["1m", "5m", "15m", "30m", "1h", "4h", "12h", "1d"];

/// Query string for `GET /api/v1/markPriceCandles`.
pub fn mark_price_candles_query(
    market_id: i16,
    resolution: &str,
    start_timestamp: i64,
    end_timestamp: i64,
    count_back: i64,
) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("market_id", market_id);
    q.push("resolution", resolution);
    q.push("start_timestamp", start_timestamp);
    q.push("end_timestamp", end_timestamp);
    q.push("count_back", count_back);
    q.to_query()
}

impl LighterClient {
    /// Fetch mark-price candles for a market.
    ///
    /// `resolution` must be one of [`MARK_PRICE_RESOLUTIONS`].
    ///
    /// OpenAPI: `GET /api/v1/markPriceCandles?market_id=..&resolution=..&
    /// start_timestamp=..&end_timestamp=..&count_back=..`.
    pub async fn get_mark_price_candles(
        &self,
        market_id: i16,
        resolution: &str,
        start_timestamp: i64,
        end_timestamp: i64,
        count_back: i64,
    ) -> Result<MarkPriceCandles> {
        if !MARK_PRICE_RESOLUTIONS.contains(&resolution) {
            return Err(ApiError::Validation(format!(
                "unsupported resolution {resolution:?}; expected one of {MARK_PRICE_RESOLUTIONS:?}"
            )));
        }
        let url = format!(
            "{}/api/v1/markPriceCandles?{}",
            self.base_url,
            mark_price_candles_query(
                market_id,
                resolution,
                start_timestamp,
                end_timestamp,
                count_back
            )
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/marketPriceCharts
// ─────────────────────────────────────────────────────────────────────────

/// Recent price series for one market.
///
/// OpenAPI: `MarketPriceChart` (`market_id`, `prices`), where `prices` is an
/// array of *strings*.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarketPriceChart {
    #[serde(default)]
    pub market_id: i16,
    #[serde(default)]
    pub prices: Vec<String>,
}

/// Price charts for a set of markets.
///
/// OpenAPI: `MarketPriceCharts` (`code`, `message`, `resolution`,
/// `price_charts`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarketPriceCharts {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub price_charts: Vec<MarketPriceChart>,
}

/// Query string for `GET /api/v1/marketPriceCharts`.
///
/// `market_ids` is an OpenAPI `array` query parameter: the spec does not say
/// how it is encoded, so it is emitted as repeated keys
/// (`market_ids=1&market_ids=2`), which is what FastAPI/`httpx` produce for
/// `List[int]`. An empty slice omits the parameter (it is optional).
pub fn market_price_charts_query(market_ids: &[i16]) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_repeated("market_ids", market_ids);
    q.to_query()
}

impl LighterClient {
    /// Fetch price charts for several markets at once.
    ///
    /// OpenAPI: `GET /api/v1/marketPriceCharts?market_ids=..`.
    pub async fn get_market_price_charts(&self, market_ids: &[i16]) -> Result<MarketPriceCharts> {
        let query = market_price_charts_query(market_ids);
        let url = if query.is_empty() {
            format!("{}/api/v1/marketPriceCharts", self.base_url)
        } else {
            format!("{}/api/v1/marketPriceCharts?{}", self.base_url, query)
        };
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/syntheticSpotInfo
// ─────────────────────────────────────────────────────────────────────────

/// Synthetic-spot financing parameters for one symbol.
///
/// OpenAPI: `RespSyntheticSpotInfo` (`code`, `message`, `symbol`,
/// `expiry_time_ms`, `spot_close_ms`, `source`, `bps_per_day`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespSyntheticSpotInfo {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub expiry_time_ms: i64,
    #[serde(default)]
    pub spot_close_ms: i64,
    #[serde(default)]
    pub source: String,
    /// Daily financing rate in basis points.
    #[serde(default)]
    pub bps_per_day: f64,
}

/// Query string for `GET /api/v1/syntheticSpotInfo`.
pub fn synthetic_spot_info_query(symbol: &str) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("symbol", symbol);
    q.to_query()
}

impl LighterClient {
    /// Fetch synthetic-spot info (expiry, spot close, daily basis points).
    ///
    /// OpenAPI: `GET /api/v1/syntheticSpotInfo?symbol=<symbol>`.
    pub async fn get_synthetic_spot_info(&self, symbol: &str) -> Result<RespSyntheticSpotInfo> {
        let url = format!(
            "{}/api/v1/syntheticSpotInfo?{}",
            self.base_url,
            synthetic_spot_info_query(symbol)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/tokenlist
// ─────────────────────────────────────────────────────────────────────────

/// One listed token.
///
/// OpenAPI: `Token`. `market` is `"SPOT"`/`"PERPS"`, `asset_type` is
/// `"CRYPTO"`/`"RWA"`, `logo_extension` is `"svg"`/`"png"`; they are kept as
/// strings so an unknown value from a newer deployment does not fail the parse.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Token {
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub logo: String,
    #[serde(default)]
    pub logo_extension: String,
    #[serde(default)]
    pub description_key: String,
    #[serde(default)]
    pub gecko_id: String,
    #[serde(default)]
    pub paprika_id: String,
    #[serde(default)]
    pub market: String,
    #[serde(default)]
    pub asset_type: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub is_allowed_mainnet: bool,
    #[serde(default)]
    pub is_asset_allowed_mainnet: bool,
}

/// The listed-token catalogue.
///
/// OpenAPI: `TokenList` (`code`, `message`, `tokens`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TokenList {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub tokens: Vec<Token>,
}

impl LighterClient {
    /// Fetch the token list (logos, categories, mainnet allow-flags).
    ///
    /// Not the same endpoint as [`get_tokens`](LighterClient::get_tokens), which
    /// lists *API* tokens for an account.
    ///
    /// OpenAPI: `GET /api/v1/tokenlist`.
    pub async fn get_token_list(&self) -> Result<TokenList> {
        let url = format!("{}/api/v1/tokenlist", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        if v.is_array() {
            let tokens = Self::parse_list_or_wrapper(v, "tokens")?;
            return Ok(TokenList {
                code: None,
                message: None,
                tokens,
            });
        }
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}
