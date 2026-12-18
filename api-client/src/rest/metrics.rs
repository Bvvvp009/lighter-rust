//! Fee-tier, PnL-leaderboard, price-oracle and historical-trades-export
//! endpoints.
//!
//! All four are `GET` wrappers; only `export/historicalTrades` needs auth, the
//! other three are public. Every wrapper is an inherent `impl LighterClient`
//! block so it can reuse the client's private fields and the crate-private
//! request helpers, and each response struct documents the schema it mirrors.
//!
//! The structs below are modelled from **live mainnet payloads**, which are
//! ahead of the vendored `lighter-python` v1.3.1 models: `UserFeeTier` carries
//! four fields the models lack (`twap_fee_ticks`, `taker_latency_ms`,
//! `send_tx_rate_limit`, `max_sub_accounts`), `PriceOracleMarket` carries
//! `pre_market`, and `PriceOraclePrice` carries `last_accepted_at_ms`,
//! `awaiting_sources`, `awaiting_verification` and `stale`.
//!
//! Query strings are built by the public free functions so request
//! construction can be asserted in tests without any HTTP call.
//!
//! The `exchangeMetrics` `(period, kind)` rule lives here as well, next to the
//! other measured-constraint tables, even though its request wrapper is still
//! in `lib.rs` — see [`validate_exchange_metrics_params`].

use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

// ─────────────────────────────────────────────────────────────────────────
// Number-or-numeric-string tolerance
// ─────────────────────────────────────────────────────────────────────────

/// Accept a JSON number *or* a numeric string as an `f64`.
///
/// These endpoints type their amounts as `Union[float, int]` in the OpenAPI
/// spec but quote them in some responses (the same field arrives as `1722500000`
/// on one call and `"1722500000"` on the next). A bare `f64` field would reject
/// the whole response for the quoted shape, so every amount here goes through
/// this helper instead.
fn number_or_string_f64<'de, D>(deserializer: D) -> std::result::Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom(format!("number {n} is not an f64"))),
        Value::String(s) => s.trim().parse::<f64>().map_err(|e| {
            serde::de::Error::custom(format!("expected a numeric string, got {s:?}: {e}"))
        }),
        other => Err(serde::de::Error::custom(format!(
            "expected a number or a numeric string, got {other}"
        ))),
    }
}

/// Accept a JSON number *or* a numeric string as an `i64`.
///
/// Same rationale as [`number_or_string_f64`]: ids, timestamps, tick counts and
/// staking requirements are emitted in both shapes. A string that is not an
/// integer is an error rather than a silent truncation.
fn number_or_string_i64<'de, D>(deserializer: D) -> std::result::Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Number(n) => n
            .as_i64()
            .ok_or_else(|| serde::de::Error::custom(format!("number {n} is not an i64"))),
        Value::String(s) => s.trim().parse::<i64>().map_err(|e| {
            serde::de::Error::custom(format!("expected an integer string, got {s:?}: {e}"))
        }),
        other => Err(serde::de::Error::custom(format!(
            "expected a number or an integer string, got {other}"
        ))),
    }
}

/// Accept the shapes the venue has used for its "pending source" fields: an
/// array of source names, a single name, or a scalar marker. Every element is
/// stringified, `null` / missing becomes an empty list.
///
/// `awaiting_sources` / `awaiting_verification` are not in the v1.3.1 models and
/// their shape has not been stable, so this normalises instead of pinning one
/// shape and failing the whole response on the next change.
fn flexible_string_list<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    fn render(value: &Value) -> Option<String> {
        match value {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Null => None,
            other => Some(other.to_string()),
        }
    }
    match Value::deserialize(deserializer)? {
        Value::Array(items) => Ok(items.iter().filter_map(render).collect()),
        Value::Null => Ok(Vec::new()),
        other => Ok(render(&other).into_iter().collect()),
    }
}

/// Join `path` (leading `/`) and an optional query onto `base_url`, omitting a
/// dangling `?` when the query string is empty.
fn join_query(base_url: &str, path: &str, query: &str) -> String {
    if query.is_empty() {
        format!("{base_url}{path}")
    } else {
        format!("{base_url}{path}?{query}")
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/exchangeMetrics — the (period, kind) pair rule
// ─────────────────────────────────────────────────────────────────────────

/// `period` values accepted for every metric `kind` **except `tps`**.
///
/// The vendored spec advertises a single seven-value `period` enum (`h`, `d`,
/// `w`, `m`, `q`, `y`, `all`) for all kinds. That is not the real rule: the
/// intra-day buckets are refused unless the kind is `tps`.
pub const EXCHANGE_METRICS_PERIODS: [&str; 5] = ["w", "m", "q", "y", "all"];

/// `period` values accepted for `kind=tps`.
///
/// [`EXCHANGE_METRICS_PERIODS`] plus the intra-day buckets `h` and `d`, and
/// **without `all`** — `tps` is the one kind that rejects `all`.
pub const EXCHANGE_METRICS_TPS_PERIODS: [&str; 6] = ["h", "d", "w", "m", "q", "y"];

/// Allowed `period` values for one `kind`, or `None` when the kind is not in the
/// vendored spec's enum.
///
/// The kind → period-set mapping exists here and nowhere else, so adding a kind
/// is a deliberate act that has to pick a set. Every kind named in the spec's
/// `kind` enum gets an explicit arm even though all but `tps` share one slice:
/// the enumeration is what forces the decision.
///
/// `None` means "not measured", not "invalid". The caller must forward such a
/// kind untouched rather than guess a period set for it — the vendored spec has
/// been stale in both directions on this endpoint family (fields it lacks,
/// values it lists that the venue refuses).
pub fn exchange_metrics_periods(kind: &str) -> Option<&'static [&'static str]> {
    match kind {
        // The only kind with intra-day buckets, and the only one without `all`.
        "tps" => Some(&EXCHANGE_METRICS_TPS_PERIODS),
        "volume"
        | "maker_fee"
        | "taker_fee"
        | "liquidation_fee"
        | "trade_count"
        | "liquidation_count"
        | "liquidation_volume"
        | "inflow"
        | "outflow"
        | "transfer_fee"
        | "withdraw_fee"
        | "open_interest"
        | "account_count"
        | "active_account_count"
        | "buyback"
        | "buyback_usdc" => Some(&EXCHANGE_METRICS_PERIODS),
        _ => None,
    }
}

/// Reject an invalid `(period, kind)` pair for `GET /api/v1/exchangeMetrics`
/// before the request is made.
///
/// Both parameters are required, and the valid pairs are **not** the cross
/// product of the two enums the spec advertises:
///
/// - every `kind` except `tps` accepts `period` ∈ {`w`, `m`, `q`, `y`, `all`};
///   `h` and `d` are refused;
/// - `kind=tps` accepts `period` ∈ {`h`, `d`, `w`, `m`, `q`, `y`} and refuses
///   `all`.
///
/// A bad pair is answered `400` with the verbatim body
/// `{"code":20001,"message":"invalid param : invalid period for the requested
/// metric kind"}` — which names neither the offending value nor the periods that
/// would have worked. A bot polling metrics should not have to spend a round
/// trip, and parse a generic message, to learn a rule that is static. Hence the
/// local check: [`ApiError::Validation`] naming the pair and the allowed
/// periods for that kind.
///
/// The caller's `period` is **never** coerced to a valid one — silently
/// answering a different question than the one asked is worse than an error —
/// and an unmeasured `kind` (not in [`exchange_metrics_periods`]) is forwarded
/// unvalidated rather than rejected on a guess.
///
/// Measured live on **mainnet**: 119 requests covering all four period/kind
/// combinations (non-`tps` intra-day, non-`tps` longer, `tps` intra-day, `tps`
/// longer), 2026-12-12.
pub fn validate_exchange_metrics_params(period: &str, kind: &str) -> Result<()> {
    let Some(allowed) = exchange_metrics_periods(kind) else {
        return Ok(());
    };
    if allowed.contains(&period) {
        return Ok(());
    }
    Err(ApiError::Validation(format!(
        "exchangeMetrics: kind={kind} does not accept period={period}; valid periods are {}",
        allowed.join(", ")
    )))
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/feeTiers
// ─────────────────────────────────────────────────────────────────────────

/// One regular (perps/spot) user fee tier.
///
/// Live payload shape (superset of the v1.3.1 `UserFeeTier` model, which lacks
/// the last four fields):
/// `{name, level, maker_fee_ticks, taker_fee_ticks, required_lit_stakes,
/// required_volume, twap_fee_ticks, taker_latency_ms, send_tx_rate_limit,
/// max_sub_accounts}`. Fees are integer ticks; the thresholds are integers too
/// but are quoted in some responses, hence the `number_or_string_i64`
/// tolerance.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserFeeTier {
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub level: i64,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub maker_fee_ticks: i64,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub taker_fee_ticks: i64,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub required_lit_stakes: i64,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub required_volume: i64,
    /// TWAP-order fee, in the same tick units as `maker_fee_ticks`.
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub twap_fee_ticks: i64,
    /// Offered taker latency for this tier, in milliseconds.
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub taker_latency_ms: i64,
    /// `send_tx` allowance for this tier — a **count** of transactions.
    ///
    /// Integer on purpose: a bot compares against its own in-flight count, and a
    /// `f64` here only invites a lossy cast. A quoted limit still parses; a
    /// fractional one would fail loudly, which is the right outcome for a count.
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub send_tx_rate_limit: i64,
    /// Number of sub-accounts a tier may hold.
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub max_sub_accounts: i64,
}

/// Binary-options (BO) volume tier.
///
/// OpenAPI: `BoFeeTier` (`name`, `required_volume`, `fee_rate`). `fee_rate` is a
/// multiplier on the market's maker/taker fee, not a fee itself (live values
/// include `1` and `0.975`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoFeeTier {
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub required_volume: i64,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub fee_rate: f64,
}

/// LIT staking discount tier.
///
/// OpenAPI: `StakingFeeTier` (`name`, `required_lit_stakes`, `fee_rate`).
/// `fee_rate` is a multiplier applied on top of the BO tier rate.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StakingFeeTier {
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub required_lit_stakes: i64,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub fee_rate: f64,
}

/// Fee-tier tables.
///
/// Live payload shape: `{user_tiers: [UserFeeTier], bo_tiers: [BoFeeTier],
/// staking_tiers: [StakingFeeTier]}`. The `filter` query parameter decides which
/// arrays are populated; a filtered-out array comes back empty rather than
/// absent, and `#[serde(default)]` covers the absent case too.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FeeTiers {
    #[serde(default)]
    pub user_tiers: Vec<UserFeeTier>,
    #[serde(default)]
    pub bo_tiers: Vec<BoFeeTier>,
    #[serde(default)]
    pub staking_tiers: Vec<StakingFeeTier>,
}

/// `filter` values accepted by `GET /api/v1/feeTiers` (omitted means
/// everything).
///
/// `perps` / `spot` return the regular user tiers (both market types share
/// them), `bo` returns the BO volume tiers plus the LIT staking discount tiers,
/// and `all` returns everything.
pub const FEE_TIER_FILTERS: [&str; 4] = ["perps", "spot", "bo", "all"];

/// Query string for `GET /api/v1/feeTiers`.
///
/// `filter` must be one of [`FEE_TIER_FILTERS`] when supplied; it is omitted
/// when `None`.
pub fn fee_tiers_query(filter: Option<&str>) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("filter", filter);
    q.to_query()
}

/// Reject a `filter` value outside [`FEE_TIER_FILTERS`] before hitting the wire.
pub fn validate_fee_tier_filter(filter: Option<&str>) -> Result<()> {
    match filter {
        Some(filter) if !FEE_TIER_FILTERS.contains(&filter) => Err(ApiError::Validation(format!(
            "unsupported filter {filter:?}; expected one of {FEE_TIER_FILTERS:?}"
        ))),
        _ => Ok(()),
    }
}

impl LighterClient {
    /// Fetch the fee-tier tables.
    ///
    /// `filter` must be one of [`FEE_TIER_FILTERS`] when supplied. No auth is
    /// required.
    ///
    /// OpenAPI: `GET /api/v1/feeTiers?filter=..` (`AccountApi.feeTiers`).
    pub async fn get_fee_tiers(&self, filter: Option<&str>) -> Result<FeeTiers> {
        validate_fee_tier_filter(filter)?;
        let url = join_query(&self.base_url, "/api/v1/feeTiers", &fee_tiers_query(filter));
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/pnlLeaderboard
// ─────────────────────────────────────────────────────────────────────────

/// `time_window` values that return `200` on mainnet.
///
/// Measured live: `7d`, `30d` and `all` are accepted; `1d`, `daily`, `week`,
/// `month`, `1D` and `ALL` are rejected with `400`. Note that **`1d` is not
/// accepted** despite being the obvious daily window.
pub const PNL_TIME_WINDOWS: [&str; 3] = ["7d", "30d", "all"];

/// `sort_dir` values accepted by `GET /api/v1/pnlLeaderboard` (lowercase).
pub const PNL_SORT_DIRS: [&str; 2] = ["asc", "desc"];

/// One PnL-leaderboard row.
///
/// OpenAPI: `PnlLeaderboardEntry` (`rank`, `l1_address`, `account_value`,
/// `pnl`, `roi`, `volume`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PnlLeaderboardEntry {
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub rank: i64,
    #[serde(default)]
    pub l1_address: String,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub account_value: f64,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub pnl: f64,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub roi: f64,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub volume: f64,
}

/// A page of the PnL leaderboard.
///
/// OpenAPI: `PnlLeaderboard` (`code`, `message`, `entries`, `total`,
/// `updated_at`). `total` is the number of ranked accounts, not the page size.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PnlLeaderboard {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub entries: Vec<PnlLeaderboardEntry>,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub total: i64,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub updated_at: i64,
}

/// Query string for `GET /api/v1/pnlLeaderboard`.
///
/// `time_window`, `sort_by`, `sort_dir` and `limit` are required; `offset` and
/// `search` are omitted when `None`. `sort_by` is an unpublished free-form field
/// name (e.g. `pnl`, `roi`, `volume`) and is forwarded verbatim.
pub fn pnl_leaderboard_query(
    time_window: &str,
    sort_by: &str,
    sort_dir: &str,
    limit: i64,
    offset: Option<i64>,
    search: Option<&str>,
) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("time_window", time_window);
    q.push("sort_by", sort_by);
    q.push("sort_dir", sort_dir);
    q.push("limit", limit);
    q.push_opt("offset", offset);
    q.push_opt("search", search);
    q.to_query()
}

/// Validate the local-only invariants of `GET /api/v1/pnlLeaderboard`.
///
/// `time_window` must be one of [`PNL_TIME_WINDOWS`], `sort_dir` one of
/// [`PNL_SORT_DIRS`], `limit` 1..=100 and `offset` (when supplied) 0..=100000 —
/// the last two are the bounds the spec puts on the query parameters.
pub fn validate_pnl_leaderboard_params(
    time_window: &str,
    sort_dir: &str,
    limit: i64,
    offset: Option<i64>,
) -> Result<()> {
    if !PNL_TIME_WINDOWS.contains(&time_window) {
        return Err(ApiError::Validation(format!(
            "unsupported time_window {time_window:?}; expected one of {PNL_TIME_WINDOWS:?} \
             (note: \"1d\" is not accepted)"
        )));
    }
    if !PNL_SORT_DIRS.contains(&sort_dir) {
        return Err(ApiError::Validation(format!(
            "unsupported sort_dir {sort_dir:?}; expected one of {PNL_SORT_DIRS:?}"
        )));
    }
    if !(1..=100).contains(&limit) {
        return Err(ApiError::Validation(format!(
            "limit {limit} out of range 1..=100"
        )));
    }
    if let Some(offset) = offset {
        if !(0..=100_000).contains(&offset) {
            return Err(ApiError::Validation(format!(
                "offset {offset} out of range 0..=100000"
            )));
        }
    }
    Ok(())
}

impl LighterClient {
    /// Fetch a page of the PnL leaderboard.
    ///
    /// `time_window` must be one of [`PNL_TIME_WINDOWS`] (`7d`, `30d`, `all` —
    /// `1d` is **not** accepted and returns `400`), `sort_dir` one of
    /// [`PNL_SORT_DIRS`], `limit` 1..=100 and `offset` (when supplied) 0..=100000.
    /// `search` filters by L1 address when supplied.
    ///
    /// OpenAPI: `GET /api/v1/pnlLeaderboard?time_window=..&sort_by=..&sort_dir=..&limit=..&offset=..&search=..`
    /// (`AccountApi.pnlLeaderboard`).
    pub async fn get_pnl_leaderboard(
        &self,
        time_window: &str,
        sort_by: &str,
        sort_dir: &str,
        limit: i64,
        offset: Option<i64>,
        search: Option<&str>,
    ) -> Result<PnlLeaderboard> {
        validate_pnl_leaderboard_params(time_window, sort_dir, limit, offset)?;
        let url = join_query(
            &self.base_url,
            "/api/v1/pnlLeaderboard",
            &pnl_leaderboard_query(time_window, sort_by, sort_dir, limit, offset, search),
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/priceOracleInfo
// ─────────────────────────────────────────────────────────────────────────

/// One oracle price leg (either the index leg or the mark leg of a market).
///
/// Live payload shape — both `index` and `mark` use it verbatim:
/// `{source, using_median, using_internal_price, median_sources: [..],
/// price_cap_bps, price_cap_reference_price, last_accepted_at_ms,
/// awaiting_sources, awaiting_verification, stale}`. The last four are absent
/// from the v1.3.1 `PriceOraclePrice` model but are really sent. The cap bounds
/// the price to `ref * (1 -/+ bps / 10000)`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PriceOraclePrice {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub using_median: bool,
    #[serde(default)]
    pub using_internal_price: bool,
    #[serde(default)]
    pub median_sources: Vec<String>,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub price_cap_bps: f64,
    #[serde(default, deserialize_with = "number_or_string_f64")]
    pub price_cap_reference_price: f64,
    /// When this leg last received a quote the venue accepted.
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub last_accepted_at_ms: i64,
    /// Sources still missing from the median for this leg.
    #[serde(default, deserialize_with = "flexible_string_list")]
    pub awaiting_sources: Vec<String>,
    /// Sources whose quote has not passed verification yet.
    #[serde(default, deserialize_with = "flexible_string_list")]
    pub awaiting_verification: Vec<String>,
    /// True when the leg is being served from a stale quote.
    #[serde(default)]
    pub stale: bool,
}

/// Oracle state for one market.
///
/// Live payload shape: `{symbol, pre_market, index, mark}` — **both** `index`
/// and `mark` are nested [`PriceOraclePrice`] objects, not scalars, and
/// `pre_market` is not in the v1.3.1 `PriceOracleMarket` model.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PriceOracleMarket {
    #[serde(default)]
    pub symbol: String,
    /// True for a pre-market (not yet listed) market.
    #[serde(default)]
    pub pre_market: bool,
    #[serde(default)]
    pub index: PriceOraclePrice,
    #[serde(default)]
    pub mark: PriceOraclePrice,
}

/// The price-oracle snapshot across markets.
///
/// Live payload shape: `{code, message?, computed_at_ms, markets}`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespPriceOracleInfo {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, deserialize_with = "number_or_string_i64")]
    pub computed_at_ms: i64,
    #[serde(default)]
    pub markets: Vec<PriceOracleMarket>,
}

/// Query string for `GET /api/v1/priceOracleInfo`.
///
/// `symbol` is optional; `None` returns every market and yields an empty query
/// string (the caller must then omit the `?`).
pub fn price_oracle_info_query(symbol: Option<&str>) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("symbol", symbol);
    q.to_query()
}

impl LighterClient {
    /// Fetch price-oracle state (source in use, median exchanges, price cap) for
    /// every market, or for one `symbol` when supplied.
    ///
    /// No auth is required.
    ///
    /// OpenAPI: `GET /api/v1/priceOracleInfo?symbol=..` (`InfoApi.priceOracleInfo`).
    pub async fn get_price_oracle_info(&self, symbol: Option<&str>) -> Result<RespPriceOracleInfo> {
        let url = join_query(
            &self.base_url,
            "/api/v1/priceOracleInfo",
            &price_oracle_info_query(symbol),
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/export/historicalTrades
// ─────────────────────────────────────────────────────────────────────────

/// Presigned location of a historical-trades export.
///
/// OpenAPI: `HistoricalTradesExportData` (`code`, `message`, `data_url`,
/// `expires_at`). `data_url` is an S3 URL valid for about an hour and
/// `expires_at` is a timestamp string, not an integer.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HistoricalTradesExportData {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub data_url: String,
    #[serde(default)]
    pub expires_at: String,
}

/// True when `date` is exactly `YYYY-MM-DD` with a month in 1..=12 and a day in
/// 1..=31.
///
/// Checked by hand rather than with a date library: the wire format is the only
/// thing the server needs, and the few bytes of arithmetic keep `chrono` out of
/// the dependency tree. Calendar validity (Feb 30) is left to the server.
pub fn is_valid_export_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let digits = bytes[0..4].iter().chain(&bytes[5..7]).chain(&bytes[8..10]);
    if !digits.into_iter().all(u8::is_ascii_digit) {
        return false;
    }
    let month = u32::from(bytes[5] - b'0') * 10 + u32::from(bytes[6] - b'0');
    let day = u32::from(bytes[8] - b'0') * 10 + u32::from(bytes[9] - b'0');
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// Validate the `date` query value of `GET /api/v1/export/historicalTrades`.
///
/// The spec wants a UTC day in `YYYY-MM-DD`; the Python client forwards it
/// untouched, so a malformed day only surfaces as a generic `400` from the
/// server. Rejecting it locally keeps the failure attached to the field.
pub fn validate_export_date(date: &str) -> Result<()> {
    if is_valid_export_date(date) {
        Ok(())
    } else {
        Err(ApiError::Validation(format!(
            "date {date:?} is not a YYYY-MM-DD UTC day (month 1-12, day 1-31)"
        )))
    }
}

/// Query string for `GET /api/v1/export/historicalTrades`.
///
/// `auth` is an optional in-query token kept for clients that cannot send the
/// `authorization` header; `l1_address` and `date` are required.
pub fn historical_trades_export_query(auth: Option<&str>, l1_address: &str, date: &str) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("auth", auth);
    q.push("l1_address", l1_address);
    q.push("date", date);
    q.to_query()
}

impl LighterClient {
    /// Export the global historical trades for one UTC day.
    ///
    /// **Auth is required**: with neither the `auth` query parameter nor the
    /// `authorization` header the venue answers `400 invalid param : auth query
    /// param and Authorization header are empty`. Passing `authorization: None`
    /// still sends a header, because a short-lived token is minted from this
    /// client's key; pass `auth` only for clients that cannot set headers.
    ///
    /// The export is refreshed daily at 20:00 UTC and the presigned URL it
    /// returns expires after about an hour, so download promptly. `date` must be
    /// exactly `YYYY-MM-DD`; anything else is rejected locally with
    /// [`ApiError::Validation`] before the request is made.
    ///
    /// OpenAPI: `GET /api/v1/export/historicalTrades?auth=..&l1_address=..&date=..`
    /// (`OrderApi.export_historicalTrades`).
    pub async fn export_historical_trades(
        &self,
        l1_address: &str,
        date: &str,
        auth: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<HistoricalTradesExportData> {
        validate_export_date(date)?;
        let path = format!(
            "/api/v1/export/historicalTrades?{}",
            historical_trades_export_query(auth, l1_address, date)
        );
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exchange_metrics_rejects_intraday_periods_for_non_tps_kinds() {
        for kind in ["volume", "trade_count", "buyback_usdc"] {
            for period in ["h", "d"] {
                let err = validate_exchange_metrics_params(period, kind)
                    .expect_err("intra-day period must be rejected for non-tps kinds");
                assert!(matches!(err, ApiError::Validation(_)), "{period}/{kind}");
            }
        }
    }

    #[test]
    fn exchange_metrics_accepts_weekly_and_longer_periods_for_non_tps_kinds() {
        for period in ["w", "m", "q", "y", "all"] {
            validate_exchange_metrics_params(period, "volume")
                .unwrap_or_else(|e| panic!("{period} must be accepted for volume: {e:?}"));
        }
        // The shared slice is what every non-`tps` arm returns, so one check per
        // value covers all of them; assert the slice itself is exactly that set.
        assert_eq!(
            exchange_metrics_periods("volume"),
            Some(&["w", "m", "q", "y", "all"][..])
        );
    }

    #[test]
    fn exchange_metrics_tps_rejects_all() {
        let err = validate_exchange_metrics_params("all", "tps").expect_err("tps rejects all");
        assert!(matches!(err, ApiError::Validation(_)), "got {err:?}");
    }

    #[test]
    fn exchange_metrics_tps_accepts_intraday_periods() {
        for period in EXCHANGE_METRICS_TPS_PERIODS {
            validate_exchange_metrics_params(period, "tps")
                .unwrap_or_else(|e| panic!("tps must accept {period}: {e:?}"));
        }
    }

    #[test]
    fn exchange_metrics_error_names_kind_and_allowed_periods() {
        let err = validate_exchange_metrics_params("d", "volume").expect_err("d/volume fails");
        let ApiError::Validation(msg) = err else {
            panic!("expected ApiError::Validation, got {err:?}");
        };
        assert_eq!(
            msg,
            "exchangeMetrics: kind=volume does not accept period=d; \
             valid periods are w, m, q, y, all"
        );
        // The `tps` arm must name its own set, including the two the other arm
        // refuses and excluding `all`.
        let err = validate_exchange_metrics_params("all", "tps").expect_err("all/tps fails");
        let ApiError::Validation(msg) = err else {
            panic!("expected ApiError::Validation, got {err:?}");
        };
        assert!(
            msg.contains("kind=tps") && msg.contains("period=all"),
            "{msg}"
        );
        assert!(msg.contains("h, d, w, m, q, y"), "{msg}");
        assert!(!msg.contains(", all"), "tps must not list all: {msg}");
    }

    #[test]
    fn exchange_metrics_unmeasured_kind_is_forwarded_unvalidated() {
        // A kind the spec does not list is not our rule to invent: the venue is
        // the authority, and the caller still gets its request.
        assert_eq!(exchange_metrics_periods("some_new_kind"), None);
        assert!(validate_exchange_metrics_params("h", "some_new_kind").is_ok());
        assert!(validate_exchange_metrics_params("all", "some_new_kind").is_ok());
    }

    #[test]
    fn fee_tiers_query_omits_absent_filter() {
        assert_eq!(fee_tiers_query(None), "");
        assert_eq!(fee_tiers_query(Some("bo")), "filter=bo");
    }

    #[test]
    fn fee_tier_filter_validation() {
        assert!(validate_fee_tier_filter(None).is_ok());
        for good in FEE_TIER_FILTERS {
            assert!(validate_fee_tier_filter(Some(good)).is_ok(), "{good}");
        }
        let err = validate_fee_tier_filter(Some("perps,spot")).expect_err("comma list must fail");
        assert!(matches!(err, ApiError::Validation(_)));
    }

    #[test]
    fn pnl_leaderboard_query_orders_required_params_first() {
        assert_eq!(
            pnl_leaderboard_query("7d", "pnl", "desc", 50, None, None),
            "time_window=7d&sort_by=pnl&sort_dir=desc&limit=50"
        );
        assert_eq!(
            pnl_leaderboard_query("all", "roi", "asc", 100, Some(200), Some("0xabc")),
            "time_window=all&sort_by=roi&sort_dir=asc&limit=100&offset=200&search=0xabc"
        );
    }

    #[test]
    fn pnl_leaderboard_validation_matches_live_behaviour() {
        for good in PNL_TIME_WINDOWS {
            assert!(
                validate_pnl_leaderboard_params(good, "desc", 10, None).is_ok(),
                "{good} must be accepted"
            );
        }
        for bad in ["1d", "daily", "week", "month", "1D", "ALL"] {
            let err = validate_pnl_leaderboard_params(bad, "desc", 10, None)
                .expect_err("time_window must be rejected");
            assert!(matches!(err, ApiError::Validation(_)), "{bad}");
        }
        assert!(validate_pnl_leaderboard_params("7d", "DESC", 10, None).is_err());
        assert!(validate_pnl_leaderboard_params("7d", "desc", 0, None).is_err());
        assert!(validate_pnl_leaderboard_params("7d", "desc", 101, None).is_err());
        assert!(validate_pnl_leaderboard_params("7d", "desc", 10, Some(-1)).is_err());
        assert!(validate_pnl_leaderboard_params("7d", "desc", 10, Some(100_000)).is_ok());
    }

    #[test]
    fn price_oracle_info_query_is_empty_without_symbol() {
        assert_eq!(price_oracle_info_query(None), "");
        assert_eq!(price_oracle_info_query(Some("BTC")), "symbol=BTC");
    }

    #[test]
    fn historical_trades_export_query_puts_auth_first() {
        assert_eq!(
            historical_trades_export_query(None, "0x4fd0", "2026-12-08"),
            "l1_address=0x4fd0&date=2026-12-08"
        );
        assert_eq!(
            historical_trades_export_query(Some("tok"), "0x4fd0", "2026-12-08"),
            "auth=tok&l1_address=0x4fd0&date=2026-12-08"
        );
    }

    #[test]
    fn export_date_accepts_only_yyyy_mm_dd() {
        assert!(is_valid_export_date("2026-12-08"));
        assert!(is_valid_export_date("1999-01-31"));
        for bad in ["2026-13-01", "2026-1-01", "not-a-date"] {
            assert!(!is_valid_export_date(bad), "{bad} must be rejected");
        }
        for bad in ["2026-00-10", "2026-12-00", "2026-12-32", "2026/12/08", ""] {
            assert!(!is_valid_export_date(bad), "{bad} must be rejected");
        }
    }

    #[test]
    fn export_date_validation_surfaces_as_validation_error() {
        let err = validate_export_date("2026-13-01").expect_err("month 13 must fail");
        assert!(
            matches!(err, ApiError::Validation(_)),
            "got unexpected error: {err:?}"
        );
        assert!(validate_export_date("2026-12-08").is_ok());
    }

    #[test]
    fn join_query_drops_dangling_question_mark() {
        assert_eq!(
            join_query("https://h", "/api/v1/feeTiers", ""),
            "https://h/api/v1/feeTiers"
        );
        assert_eq!(
            join_query("https://h", "/api/v1/feeTiers", "filter=bo"),
            "https://h/api/v1/feeTiers?filter=bo"
        );
    }

    /// The live `feeTiers` shape, including the four user-tier fields the
    /// v1.3.1 model does not know about.
    #[test]
    fn fee_tiers_parses_live_payload_shape() {
        let payload = json!({
            "user_tiers": [
                {
                    "name": "Standard",
                    "level": 0,
                    "maker_fee_ticks": 200,
                    "taker_fee_ticks": 500,
                    "required_lit_stakes": 0,
                    "required_volume": 0,
                    "twap_fee_ticks": 190,
                    "taker_latency_ms": 800,
                    "send_tx_rate_limit": 60,
                    "max_sub_accounts": 32
                },
                {
                    "name": "Premium",
                    "level": "1",
                    "maker_fee_ticks": "100",
                    "taker_fee_ticks": "400",
                    "required_lit_stakes": "1000",
                    "required_volume": "5000000",
                    "twap_fee_ticks": "95",
                    "taker_latency_ms": "600",
                    "send_tx_rate_limit": "120",
                    "max_sub_accounts": "64"
                }
            ],
            "bo_tiers": [
                {"name": "BO1", "required_volume": 0, "fee_rate": 1},
                {"name": "BO2", "required_volume": "5000000", "fee_rate": 0.975}
            ],
            "staking_tiers": [
                {"name": "LIT1", "required_lit_stakes": 0, "fee_rate": 1},
                {"name": "LIT2", "required_lit_stakes": "10000", "fee_rate": 0.95}
            ]
        });
        let tiers: FeeTiers = serde_json::from_value(payload).expect("live fee tiers must parse");
        assert_eq!(tiers.user_tiers.len(), 2);
        let premium = &tiers.user_tiers[1];
        assert_eq!(premium.level, 1);
        assert_eq!(premium.maker_fee_ticks, 100);
        assert_eq!(premium.taker_fee_ticks, 400);
        assert_eq!(premium.required_lit_stakes, 1000);
        assert_eq!(premium.required_volume, 5_000_000);
        assert_eq!(premium.twap_fee_ticks, 95);
        assert_eq!(premium.taker_latency_ms, 600);
        assert_eq!(premium.send_tx_rate_limit, 120);
        assert_eq!(premium.max_sub_accounts, 64);
        assert_eq!(tiers.bo_tiers[0].fee_rate, 1.0);
        assert_eq!(tiers.bo_tiers[1].fee_rate, 0.975);
        assert_eq!(tiers.staking_tiers[1].required_lit_stakes, 10_000);
        assert_eq!(tiers.staking_tiers[1].fee_rate, 0.95);

        // A filtered response may omit arrays entirely.
        let empty: FeeTiers = serde_json::from_value(json!({})).expect("empty payload");
        assert!(empty.user_tiers.is_empty() && empty.bo_tiers.is_empty());
        assert!(empty.staking_tiers.is_empty());

        // A genuinely non-numeric string must fail loudly, not silently zero.
        let bad = json!({
            "user_tiers": [],
            "bo_tiers": [],
            "staking_tiers": [{"name": "x", "required_lit_stakes": 0, "fee_rate": "not-a-rate"}]
        });
        assert!(serde_json::from_value::<FeeTiers>(bad).is_err());
    }

    /// The live `priceOracleInfo?symbol=BTC` shape: `pre_market` on the market,
    /// both legs present with the four extra per-leg fields.
    #[test]
    fn price_oracle_info_parses_live_payload_shape() {
        let leg = |source: &str, median: bool| {
            json!({
                "source": source,
                "using_median": median,
                "using_internal_price": !median,
                "median_sources": ["binance", "okx", "bybit"],
                "price_cap_bps": "500",
                "price_cap_reference_price": "43210.55",
                "last_accepted_at_ms": "1700000000123",
                "awaiting_sources": ["kraken"],
                "awaiting_verification": [],
                "stale": false
            })
        };
        let payload = json!({
            "code": 200,
            "computed_at_ms": 1_700_000_000_123_i64,
            "markets": [{
                "symbol": "BTC",
                "pre_market": false,
                "index": leg("median", true),
                "mark": leg("internal", false)
            }]
        });
        let info: RespPriceOracleInfo =
            serde_json::from_value(payload).expect("live price oracle payload must parse");
        assert_eq!(info.code, Some(200));
        assert_eq!(info.message, None);
        assert_eq!(info.computed_at_ms, 1_700_000_000_123);
        assert_eq!(info.markets.len(), 1);
        let market = &info.markets[0];
        assert_eq!(market.symbol, "BTC");
        assert!(!market.pre_market);
        // Both legs share one shape; values differ per leg.
        assert_eq!(market.index.source, "median");
        assert!(market.index.using_median);
        assert!(!market.index.using_internal_price);
        assert_eq!(market.index.median_sources.len(), 3);
        assert_eq!(market.index.price_cap_bps, 500.0);
        assert_eq!(market.index.price_cap_reference_price, 43210.55);
        assert_eq!(market.index.last_accepted_at_ms, 1_700_000_000_123);
        assert_eq!(market.index.awaiting_sources, vec!["kraken"]);
        assert!(market.index.awaiting_verification.is_empty());
        assert!(!market.index.stale);
        assert_eq!(market.mark.source, "internal");
        assert!(market.mark.using_internal_price);
        assert_eq!(market.mark.price_cap_bps, 500.0);
    }

    #[test]
    fn pnl_leaderboard_entry_parses_mixed_number_shapes() {
        let payload = json!({
            "code": 200,
            "entries": [
                {"rank": 1, "l1_address": "0xabc", "account_value": "1234.5",
                 "pnl": "-12.25", "roi": 0.031, "volume": "900000"},
                {"rank": "2", "l1_address": "0xdef", "account_value": 5,
                 "pnl": 0, "roi": "0", "volume": 1}
            ],
            "total": "2",
            "updated_at": 1_700_000_000_000_i64
        });
        let board: PnlLeaderboard = serde_json::from_value(payload).expect("leaderboard");
        assert_eq!(board.entries.len(), 2);
        assert_eq!(board.entries[0].rank, 1);
        assert_eq!(board.entries[0].account_value, 1234.5);
        assert_eq!(board.entries[0].pnl, -12.25);
        assert_eq!(board.entries[0].volume, 900_000.0);
        assert_eq!(board.entries[1].rank, 2);
        assert_eq!(board.total, 2);
        assert_eq!(board.updated_at, 1_700_000_000_000);
    }
}
