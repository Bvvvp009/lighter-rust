//! Binary options ("BO"): read models and REST endpoints.
//!
//! # The thing worth knowing first
//!
//! **Binary options are traded with the ordinary order transactions.** A BO order is
//! a plain `CreateOrder` (tx 14) / `CancelOrder` (15) / `CancelAllOrders` (16) against
//! the BO market's *public* market index — exactly like a perp. There is no BO order
//! transaction, and nothing about placing one differs.
//!
//! Tx types 49 / 50 / 52 are **operator market management** (create / settle / update
//! the order book on a market slot) and are not needed to trade. This module covers
//! the parts a trader needs: discovering BO markets, reading BO positions, and pricing.
//!
//! # Discovery
//!
//! BO markets are **not** returned by `/api/v1/orderBooks`. Enumerate them through
//! [`LighterClient::get_events`], whose `EventDetail.order_books` carries the tradeable
//! markets. Looking for them in the order-book list silently returns nothing.
//!
//! # Fields that do not exist
//!
//! These markets are *up/down* series (e.g. `btc-updown-5m`), not strike-based. There is
//! no strike. The underlying can be selected from event `metadata.symbol` and
//! `metadata.duration`; the live underlying feed is the separate up/down candle stream.
//! Don't infer a strike or treat the candles as the binary-options order book.

use crate::SendGuarded;
use serde::{Deserialize, Serialize};

use crate::{ApiError, LighterClient, Result};

/// Open interest / multiplier metadata reported for a binary-options market.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BinaryOptionMarketStats {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub market_id: Option<i64>,
    #[serde(default)]
    pub mid_price: Option<String>,
    #[serde(default)]
    pub best_ask_price: Option<String>,
    #[serde(default)]
    pub best_bid_price: Option<String>,
    #[serde(default)]
    pub last_trade_price: Option<String>,
    #[serde(default)]
    pub daily_base_token_volume: Option<f64>,
    #[serde(default)]
    pub daily_quote_token_volume: Option<f64>,
    #[serde(default)]
    pub daily_price_low: Option<f64>,
    #[serde(default)]
    pub daily_price_high: Option<f64>,
    #[serde(default)]
    pub daily_price_change: Option<f64>,
    #[serde(default)]
    pub lifetime_quote_token_volume: Option<f64>,
    #[serde(default)]
    pub lifetime_base_token_volume: Option<f64>,
    #[serde(default)]
    pub open_interest: Option<String>,
    /// `inactive` | `active` | `waiting-for-settlement` | `in-settlement` | `settled`
    #[serde(default)]
    pub status: Option<String>,
    /// `0` = None, `1` = No, `2` = Yes.
    #[serde(default)]
    pub outcome: Option<u8>,
}

/// A tradeable binary-options market, as embedded in an event.
///
/// Field names follow the API. Note `market_id` — the value you pass as
/// `market_index` when building an order.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EventOrderBookEntry {
    #[serde(default)]
    pub symbol: Option<String>,
    /// The public market index used by `CreateOrder`.
    #[serde(default, alias = "market_index")]
    pub market_id: Option<i64>,
    /// `perp` | `spot` | `binary_options`.
    #[serde(default)]
    pub market_type: Option<String>,
    /// BO-specific: `waiting-for-settlement`, `in-settlement`, `settled`.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub taker_fee: Option<String>,
    #[serde(default)]
    pub is_taker_fee_enabled: Option<bool>,
    #[serde(default)]
    pub maker_fee: Option<String>,
    #[serde(default)]
    pub is_maker_fee_enabled: Option<bool>,
    #[serde(default)]
    pub liquidation_fee: Option<String>,
    #[serde(default)]
    pub base_asset_id: Option<i64>,
    #[serde(default)]
    pub quote_asset_id: Option<i64>,
    #[serde(default)]
    pub min_base_amount: Option<String>,
    #[serde(default)]
    pub min_quote_amount: Option<String>,
    #[serde(default)]
    pub supported_size_decimals: Option<i32>,
    #[serde(default)]
    pub supported_price_decimals: Option<i32>,
    #[serde(default)]
    pub supported_quote_decimals: Option<i32>,
    #[serde(default)]
    pub order_quote_limit: Option<String>,
    #[serde(default)]
    pub open_interest_limit: Option<String>,
    #[serde(default)]
    pub market_deployer: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub multiplier: Option<String>,
    #[serde(default)]
    pub fee_collector_account_index: Option<i64>,
    #[serde(default)]
    pub size_decimals: Option<i32>,
    #[serde(default)]
    pub price_decimals: Option<i32>,
    /// Expiry window start, unix **milliseconds**.
    #[serde(default)]
    pub start_timestamp: Option<i64>,
    /// Expiry window end, unix **milliseconds**.
    #[serde(default)]
    pub end_timestamp: Option<i64>,
    /// `0` = Discrete, `1` = Continuous.
    #[serde(default)]
    pub settlement_type: Option<u8>,
    #[serde(default)]
    pub settlement_price: Option<i64>,
    #[serde(default)]
    pub settlement_cap: Option<i64>,
    /// `0` = None, `1` = No, `2` = Yes.
    #[serde(default)]
    pub outcome: Option<u8>,
    #[serde(default)]
    pub default_price: Option<i64>,
    #[serde(default)]
    pub operator_account_index: Option<i64>,
    #[serde(default)]
    pub is_frozen: Option<bool>,
    #[serde(default)]
    pub open_interest: Option<String>,
    #[serde(default)]
    pub stats: Option<BinaryOptionMarketStats>,
}

impl EventOrderBookEntry {
    /// The market index to pass to `CreateOrder`.
    pub fn market_index(&self) -> Option<i64> {
        self.market_id
    }

    /// `true` when the event reports an active, unfrozen market.
    ///
    /// This is only a discovery/preflight hint: callers must also check the
    /// trading window, freshest order book, and exchange-side validation.
    pub fn is_tradable(&self) -> bool {
        self.status.as_deref() == Some("active") && !self.is_frozen.unwrap_or(false)
    }
}

/// Event series metadata. `symbol` and `duration` identify its underlying candle stream.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoEventMetadata {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub duration: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub feed_id: Option<String>,
    #[serde(default)]
    pub market_id: Option<i64>,
    #[serde(default)]
    pub underlying_market_id: Option<i64>,
    #[serde(default, rename = "type")]
    pub event_type: Option<String>,
}

/// A binary-options event (a series or one-off question) with its markets.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoEvent {
    #[serde(default)]
    pub event_id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub creator_account_index: Option<i64>,
    #[serde(default)]
    pub created_at: Option<i64>,
    /// The series tag, e.g. `btc-updown-30s`. This is where the "underlying" lives.
    #[serde(default)]
    pub tag: String,
    /// `one_off` | `recurrent`.
    #[serde(default)]
    pub event_kind: Option<String>,
    #[serde(default)]
    pub recurrence_period_seconds: Option<i64>,
    #[serde(default)]
    pub metadata: Option<BoEventMetadata>,
    #[serde(default)]
    pub start_at: Option<i64>,
    #[serde(default)]
    pub end_at: Option<i64>,
    #[serde(default)]
    pub lifetime_quote_token_volume: Option<f64>,
    #[serde(default)]
    pub order_books: Vec<EventOrderBookEntry>,
}

/// Response wrapper for `GET /api/v1/events`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EventsResponse {
    #[serde(default)]
    pub code: i32,
    #[serde(default)]
    pub message: Option<String>,
    /// Cursor for the next page; `0` when exhausted (test for `0`, not only `None`).
    #[serde(default)]
    pub next_cursor: Option<i64>,
    #[serde(default)]
    pub events: Vec<BoEvent>,
}

/// Query parameters for [`LighterClient::get_events`].
#[derive(Debug, Clone, Default)]
pub struct EventsQuery {
    /// Comma-separated event ids, max 50. Mutually exclusive with `market_ids`.
    pub event_ids: Option<String>,
    /// Comma-separated market ids, max 50.
    pub market_ids: Option<String>,
    pub creator_account_index: Option<i64>,
    pub cursor: Option<i64>,
    /// `true` returns only events with at least one tradeable outcome; `false` returns
    /// scheduled **and** closed events. It is a filter, not "no filter": `Some(false)`
    /// does not mean unconstrained. `None` is the only value that leaves `active` out
    /// of the request entirely.
    pub active: Option<bool>,
    pub limit: Option<u32>,
    /// Series tag, e.g. `btc-updown-30s`.
    pub tag: Option<String>,
    /// `one_off` | `recurrent`.
    pub event_kind: Option<String>,
    /// Inclusive `start_at` lower bound, unix ms.
    pub start_from: Option<i64>,
    /// Exclusive `start_at` upper bound, unix ms.
    pub start_before: Option<i64>,
}

impl EventsQuery {
    fn to_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::new();
        let mut push = |k: &'static str, v: Option<String>| {
            if let Some(v) = v {
                pairs.push((k, v));
            }
        };
        push("event_ids", self.event_ids.clone());
        push("market_ids", self.market_ids.clone());
        push(
            "creator_account_index",
            self.creator_account_index.map(|v| v.to_string()),
        );
        push("cursor", self.cursor.map(|v| v.to_string()));
        push("active", self.active.map(|v| v.to_string()));
        push("limit", self.limit.map(|v| v.to_string()));
        push("tag", self.tag.clone());
        push("event_kind", self.event_kind.clone());
        push("start_from", self.start_from.map(|v| v.to_string()));
        push("start_before", self.start_before.map(|v| v.to_string()));
        pairs
    }
}

/// Per-outcome P&L inside a BO event.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoOutcomePnl {
    #[serde(default)]
    pub market_id: i64,
    #[serde(default)]
    pub symbol: String,
    /// `0` = None, `1` = No, `2` = Yes.
    #[serde(default)]
    pub outcome: u8,
    /// Window end for this outcome. **The venue does not state the unit.** Values
    /// observed so far look like unix **seconds** (unlike the unix-millisecond
    /// [`EventOrderBookEntry::end_timestamp`] and `BoEvent::start_at`/`end_at`), so do
    /// not compare this against `now_ms` without normalising the units first.
    #[serde(default)]
    pub end_timestamp: i64,
    /// **`None` means "not settled yet"**, which is different from a real zero
    /// (`"0.000000"`). Do not collapse the two when reporting P&L.
    #[serde(default)]
    pub settlement_pnl: Option<String>,
    #[serde(default)]
    pub last_trade_id: i64,
    #[serde(default)]
    pub total_pnl: String,
}

/// P&L for one BO event.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoEventPnl {
    #[serde(default)]
    pub event_id: i64,
    #[serde(default)]
    pub event_title: String,
    #[serde(default)]
    pub event_description: String,
    #[serde(default)]
    pub total_pnl: String,
    #[serde(default)]
    pub outcomes: Vec<BoOutcomePnl>,
}

/// Response wrapper for `GET /api/v1/portfolio/boPnl`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoPnlResponse {
    #[serde(default)]
    pub code: i32,
    #[serde(default)]
    pub message: Option<String>,
    /// Cursor for the next page; `0` when exhausted (test for `0`, not only `None`).
    #[serde(default)]
    pub next_cursor: Option<i64>,
    #[serde(default)]
    pub events: Vec<BoEventPnl>,
}

/// One up/down price observation bucket.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpDownCandle {
    /// The underlying, e.g. `btc`. This is the only place the underlying appears.
    #[serde(default)]
    pub symbol: String,
    /// Series duration, e.g. `5m`.
    #[serde(default)]
    pub duration: String,
    /// `1s` | `30s`.
    #[serde(default)]
    pub resolution: String,
    /// Bucket start, unix **seconds** (note: not milliseconds).
    #[serde(default)]
    pub timestamp: i64,
    #[serde(default)]
    pub open: String,
    #[serde(default)]
    pub high: String,
    #[serde(default)]
    pub low: String,
    #[serde(default)]
    pub close: String,
    /// Price provider, e.g. `chainlink`.
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub feed_id: String,
}

/// Response wrapper for `GET /api/v1/upDownCandles`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpDownCandlesResponse {
    #[serde(default)]
    pub code: i32,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub candles: Vec<UpDownCandle>,
    /// Start timestamp of the next page; `0` when exhausted.
    #[serde(default)]
    pub next_cursor: Option<i64>,
}

impl LighterClient {
    /// List binary-options events, including their tradeable markets.
    ///
    /// This is the **only** way to discover BO markets: they are absent from
    /// `/api/v1/orderBooks`. Filter with [`EventsQuery::tag`] to a series (e.g.
    /// `btc-updown-30s`) and `active: Some(true)` to skip settled ones.
    ///
    /// OpenAPI: `GET /api/v1/events`.
    pub async fn get_events(&self, query: &EventsQuery) -> Result<EventsResponse> {
        let mut request = self.client.get(format!("{}/api/v1/events", self.base_url));
        let pairs = query.to_pairs();
        if !pairs.is_empty() {
            let borrowed: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();
            request = request.query(&borrowed);
        }
        let value: serde_json::Value = request.send_guarded().await?.json().await?;
        serde_json::from_value(value).map_err(ApiError::Json)
    }

    /// Binary-options P&L for the client's account, grouped by event.
    ///
    /// A `settlement_pnl` of `None` means the outcome has not settled, which is
    /// **not** the same as zero. `limit` is server-capped at 100.
    ///
    /// **Authenticated** (measured live on mainnet, 2026-12-12): without a token the
    /// venue answers `400 {"code":20001,"message":"invalid param : auth query param and
    /// Authorization header are both empty"}`, and both transports then answer `200` —
    /// this sends the `authorization` header with a self-minted token, the same treatment
    /// as [`LighterClient::create_auth_token`] + `authed_get`. The endpoint post-dates the
    /// 1.3.1 OpenAPI document (it is absent from the vendored `openapi.json`), so the spec
    /// cannot say which transport it wants; only the probe did.
    ///
    /// `GET /api/v1/portfolio/boPnl`.
    pub async fn get_bo_pnl(
        &self,
        event_id: Option<i64>,
        cursor: Option<i64>,
        limit: Option<u32>,
    ) -> Result<BoPnlResponse> {
        let mut path = format!(
            "/api/v1/portfolio/boPnl?account_index={}",
            self.account_index
        );
        if let Some(event_id) = event_id {
            path.push_str(&format!("&event_id={event_id}"));
        }
        if let Some(cursor) = cursor {
            path.push_str(&format!("&cursor={cursor}"));
        }
        if let Some(limit) = limit {
            path.push_str(&format!("&limit={}", limit.min(100)));
        }
        let value: serde_json::Value = self
            .authed_get(&path, &self.create_auth_token(600)?)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(value).map_err(ApiError::Json)
    }

    /// Up/down price candles for a BO series.
    ///
    /// `symbol` is the underlying (`btc`, case-insensitive) and `duration` the series
    /// (`30s`, `5m`). Timestamps are **unix seconds** here while the market metadata
    /// on [`EventOrderBookEntry`] uses milliseconds — mixing the two silently yields
    /// an empty range.
    ///
    /// `resolution` is `1s` or `30s`. The window may not exceed 24 hours.
    ///
    /// OpenAPI: `GET /api/v1/upDownCandles`.
    pub async fn get_updown_candles(
        &self,
        symbol: &str,
        duration: &str,
        start_timestamp: i64,
        end_timestamp: i64,
        resolution: Option<&str>,
        limit: Option<u32>,
    ) -> Result<UpDownCandlesResponse> {
        let mut request = self
            .client
            .get(format!("{}/api/v1/upDownCandles", self.base_url))
            .query(&[
                ("symbol", symbol.to_string()),
                ("duration", duration.to_string()),
                ("start_timestamp", start_timestamp.to_string()),
                ("end_timestamp", end_timestamp.to_string()),
            ]);
        if let Some(resolution) = resolution {
            request = request.query(&[("resolution", resolution.to_string())]);
        }
        if let Some(limit) = limit {
            request = request.query(&[("limit", limit.min(3600).to_string())]);
        }
        let value: serde_json::Value = request.send_guarded().await?.json().await?;
        serde_json::from_value(value).map_err(ApiError::Json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_event_with_a_tradeable_market() {
        // Shape taken from the OpenAPI schema for EventDetail/EventOrderBookEntry.
        let stats = serde_json::json!({
            "symbol": "BTC-UPDOWN-30S", "market_id": 1001,
            "mid_price": "0.50", "best_ask_price": "0.98",
            "best_bid_price": "0.02", "last_trade_price": "0.00",
            "daily_base_token_volume": 1, "daily_quote_token_volume": 2,
            "daily_price_low": 0.02, "daily_price_high": 0.98,
            "daily_price_change": 0, "lifetime_quote_token_volume": 3,
            "lifetime_base_token_volume": 4, "open_interest": "93.0",
            "status": "active", "outcome": 0
        });
        let book = serde_json::json!({
            "symbol": "BTC-UPDOWN-30S", "market_id": 1001,
            "market_type": "binary_options", "status": "active",
            "start_timestamp": 1789551600000i64, "end_timestamp": 1789551900000i64,
            "base_asset_id": 3, "quote_asset_id": 3,
            "taker_fee": "1.0000", "is_taker_fee_enabled": true,
            "maker_fee": "0.0000", "is_maker_fee_enabled": false,
            "liquidation_fee": "0.0000", "min_base_amount": "5.0000",
            "min_quote_amount": "0.000001", "order_quote_limit": "281474976.710655",
            "supported_size_decimals": 4, "supported_price_decimals": 2,
            "supported_quote_decimals": 6, "created_at": "1789551599800",
            "multiplier": "1.000000000000000000", "size_decimals": 4,
            "price_decimals": 2, "fee_collector_account_index": 0,
            "open_interest_limit": "140737488.3553", "settlement_type": 0,
            "outcome": 0, "is_frozen": false, "open_interest": "93.0",
            "stats": stats
        });
        let json = serde_json::json!({
            "code": 200,
            "next_cursor": 0,
            "events": [{
                "event_id": 42,
                "title": "BTC up or down?",
                "description": "",
                "tag": "btc-updown-30s",
                "event_kind": "recurrent",
                "metadata": {
                    "duration": "30s", "feed_id": "0xfeed", "market_id": 1001,
                    "provider": "chainlink", "symbol": "btc", "type": "updown",
                    "underlying_market_id": 1
                },
                "start_at": 1789551600000i64,
                "end_at": 1789551900000i64,
                "order_books": [book]
            }]
        });

        let parsed: EventsResponse = serde_json::from_value(json).unwrap();
        let event = &parsed.events[0];
        assert_eq!(event.tag, "btc-updown-30s");
        let metadata = event.metadata.as_ref().unwrap();
        assert_eq!(metadata.symbol.as_deref(), Some("btc"));
        assert_eq!(metadata.duration.as_deref(), Some("30s"));
        assert_eq!(metadata.feed_id.as_deref(), Some("0xfeed"));
        let book = &event.order_books[0];
        assert_eq!(book.market_index(), Some(1001), "the index an order uses");
        assert_eq!(book.market_type.as_deref(), Some("binary_options"));
        assert_eq!(book.is_taker_fee_enabled, Some(true));
        assert_eq!(book.min_base_amount.as_deref(), Some("5.0000"));
        assert_eq!(book.supported_quote_decimals, Some(6));
        assert_eq!(book.created_at.as_deref(), Some("1789551599800"));
        assert_eq!(book.multiplier.as_deref(), Some("1.000000000000000000"));
        assert_eq!(book.fee_collector_account_index, Some(0));
        assert_eq!(
            book.stats.as_ref().unwrap().best_bid_price.as_deref(),
            Some("0.02")
        );
        assert!(book.is_tradable());
        // Milliseconds, unlike candle timestamps.
        assert_eq!(book.end_timestamp, Some(1_789_551_900_000));
    }

    #[test]
    fn settled_and_frozen_markets_are_not_tradable() {
        let mut book = EventOrderBookEntry {
            status: Some("active".into()),
            is_frozen: Some(false),
            ..Default::default()
        };
        assert!(book.is_tradable());

        book.is_frozen = Some(true);
        assert!(!book.is_tradable(), "a frozen book is not tradable");

        book.is_frozen = Some(false);
        for status in [
            "inactive",
            "waiting-for-settlement",
            "in-settlement",
            "settled",
        ] {
            book.status = Some(status.to_string());
            assert!(!book.is_tradable(), "{status} must not be tradable");
        }
        book.status = None;
        assert!(!book.is_tradable(), "a missing status is not tradeable");
    }

    #[test]
    fn unsettled_pnl_is_none_not_zero() {
        // The API distinguishes "no settlement yet" (null) from a real zero
        // ("0.000000"); collapsing them reports settled losses as pending.
        let json = serde_json::json!({
            "code": 200,
            "events": [{
                "event_id": 1,
                "event_title": "e",
                "event_description": "",
                "total_pnl": "0.000000",
                "outcomes": [
                    {"market_id": 1001, "symbol": "A", "outcome": 2, "end_timestamp": 1,
                     "settlement_pnl": null, "last_trade_id": 1, "total_pnl": "0.000000"},
                    {"market_id": 1002, "symbol": "B", "outcome": 1, "end_timestamp": 1,
                     "settlement_pnl": "0.000000", "last_trade_id": 2, "total_pnl": "0.000000"}
                ]
            }]
        });
        let parsed: BoPnlResponse = serde_json::from_value(json).unwrap();
        let outcomes = &parsed.events[0].outcomes;
        assert_eq!(outcomes[0].settlement_pnl, None, "unsettled");
        assert_eq!(
            outcomes[1].settlement_pnl.as_deref(),
            Some("0.000000"),
            "settled flat"
        );
    }

    #[test]
    fn parses_updown_candles_in_seconds() {
        let json = serde_json::json!({
            "code": 200,
            "candles": [{
                "symbol": "btc", "duration": "5m", "resolution": "30s",
                "timestamp": 1789551600i64,
                "open": "115342.123456789012345678", "high": "115350.5",
                "low": "115300.25", "close": "115340.123456789012345678",
                "provider": "chainlink", "feed_id": "0x00"
            }],
            "next_cursor": 1789551630i64
        });
        let parsed: UpDownCandlesResponse = serde_json::from_value(json).unwrap();
        let candle = &parsed.candles[0];
        assert_eq!(candle.symbol, "btc");
        // Seconds, ~1.79e9, not the ~1.79e12 of millisecond fields.
        assert_eq!(candle.timestamp, 1_789_551_600);
        assert_eq!(parsed.next_cursor, Some(1_789_551_630));
        assert!(
            candle.open.contains('.'),
            "prices are decimal strings, keep them"
        );
    }

    #[test]
    fn events_query_omits_unset_params() {
        let query = EventsQuery {
            tag: Some("btc-updown-30s".into()),
            active: Some(true),
            ..Default::default()
        };
        let pairs = query.to_pairs();
        assert_eq!(
            pairs,
            vec![
                ("active", "true".to_string()),
                ("tag", "btc-updown-30s".to_string()),
            ],
            "unset params must not be sent as empty strings"
        );
    }
}
