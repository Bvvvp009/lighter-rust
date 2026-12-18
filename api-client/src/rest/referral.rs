//! Referral-program REST wrappers: referral codes, kickback percentage, referral
//! points, referral stats and the user-referrals listing.
//!
//! Every wrapper is an inherent `impl LighterClient` block so it can reuse the
//! client's private `client`/`base_url` fields and the crate's authenticated
//! request builders. All eight endpoints are authenticated: the token travels in
//! the `authorization` **header** (the API never reads it from the query string),
//! and passing `None` makes the client mint a short-lived token from its own API
//! key instead.

use crate::rest::QueryString;
use crate::{ApiError, LighterClient, Result, ResultCode, SendGuarded};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// The `GET` paths below stay **bare** (`/api/..`, never a full URL):
// `authed_get_opt` hands the path to `LighterClient::endpoint`, which prepends
// `base_url` itself. Prefixing the host here as well applies it twice, which is
// what every referral `GET` did until this was fixed live:
// `https://hosthttps//host/api/v1/referral/get?account_index=..`.
const REFERRAL_GET_PATH: &str = "/api/v1/referral/get";
const REFERRAL_POINTS_PATH: &str = "/api/v1/referral/points";
const REFERRAL_STATS_PATH: &str = "/api/v1/referral/stats";
const REFERRAL_USER_REFERRALS_PATH: &str = "/api/v1/referral/userReferrals";

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/referral/get  and  POST /api/v1/referral/create
// ─────────────────────────────────────────────────────────────────────────

/// The referral code owned by an account.
///
/// OpenAPI: `ReferralCode` (`code`, `message`, `referral_code`). Both
/// `GET /api/v1/referral/get` and `POST /api/v1/referral/create` return this
/// body; on `create` the server allocates the code and hands it back here.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReferralCode {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    /// The account's referral code, e.g. `"ZKLIGHTER"`.
    #[serde(default)]
    pub referral_code: String,
}

/// Query string for `GET /api/v1/referral/get`.
pub fn referral_get_query(account_index: i64) -> String {
    let mut q = QueryString::new();
    q.push("account_index", account_index);
    q.to_query()
}

/// Path-and-query handed to `authed_get_opt` for `GET /api/v1/referral/get`.
fn referral_get_path(account_index: i64) -> String {
    format!("{REFERRAL_GET_PATH}?{}", referral_get_query(account_index))
}

/// The `application/x-www-form-urlencoded` fields for
/// `POST /api/v1/referral/create`.
pub fn referral_create_form_fields(account_index: i64) -> Vec<(&'static str, String)> {
    vec![("account_index", account_index.to_string())]
}

impl LighterClient {
    /// Create the referral code for `account_index`.
    ///
    /// The account gets a single code; a second `create` is rejected by the
    /// server (a non-200 `code` is reported as [`ApiError::Api`] only on
    /// transport errors — the parsed body still comes back typed, so check
    /// `code` on the result if you need to distinguish).
    ///
    /// OpenAPI: `POST /api/v1/referral/create` (`account_index` form field,
    /// `authorization` header) -> `ReferralCode`.
    pub async fn referral_create(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<ReferralCode> {
        let form_data = referral_create_form_fields(account_index);
        let v: Value = self
            .authed_post_opt("/api/v1/referral/create", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch the referral code owned by `account_index`.
    ///
    /// OpenAPI: `GET /api/v1/referral/get?account_index=..` (`authorization`
    /// header) -> `ReferralCode`.
    pub async fn referral_get(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<ReferralCode> {
        let path = referral_get_path(account_index);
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
// POST /api/v1/referral/update
// ─────────────────────────────────────────────────────────────────────────

/// Result of `POST /api/v1/referral/update`.
///
/// OpenAPI: `RespUpdateReferralCode` (`code`, `message`, `success`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespUpdateReferralCode {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub success: bool,
}

/// The `application/x-www-form-urlencoded` fields for
/// `POST /api/v1/referral/update`.
pub fn referral_update_form_fields(
    account_index: i64,
    new_referral_code: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("account_index", account_index.to_string()),
        ("new_referral_code", new_referral_code.to_string()),
    ]
}

impl LighterClient {
    /// Rename the account's referral code.
    ///
    /// `new_referral_code` is validated server-side (length/charset/availability);
    /// a rejected rename comes back as `success: false` with a non-200 `code`.
    ///
    /// OpenAPI: `POST /api/v1/referral/update` (`account_index`,
    /// `new_referral_code` form fields, `authorization` header) ->
    /// `RespUpdateReferralCode`.
    pub async fn referral_update(
        &self,
        account_index: i64,
        new_referral_code: &str,
        authorization: Option<&str>,
    ) -> Result<RespUpdateReferralCode> {
        let form_data = referral_update_form_fields(account_index, new_referral_code);
        let v: Value = self
            .authed_post_opt("/api/v1/referral/update", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// POST /api/v1/referral/use
// ─────────────────────────────────────────────────────────────────────────

/// The `application/x-www-form-urlencoded` fields for
/// `POST /api/v1/referral/use`.
///
/// The five trailing fields are optional *as keys*: each is omitted entirely
/// when `None`. That distinction matters — the server treats an **absent**
/// `discord`/`telegram`/`x`/`source` differently from an **empty string**, so a
/// caller who has nothing to send must leave the key out, not blank it. Order
/// follows the OpenAPI form parameter order.
#[allow(clippy::too_many_arguments)]
pub fn referral_use_form_fields(
    l1_address: &str,
    referral_code: &str,
    discord: Option<&str>,
    telegram: Option<&str>,
    x: Option<&str>,
    signature: Option<&str>,
    source: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut form_data = vec![
        ("l1_address", l1_address.to_string()),
        ("referral_code", referral_code.to_string()),
    ];
    for (key, value) in [
        ("discord", discord),
        ("telegram", telegram),
        ("x", x),
        ("signature", signature),
        ("source", source),
    ] {
        if let Some(value) = value {
            form_data.push((key, value.to_string()));
        }
    }
    form_data
}

impl LighterClient {
    /// Apply someone else's referral code to `l1_address`.
    ///
    /// `signature` is the L1 signature the referral program asks for when the
    /// code is being attached without a wallet session; `discord`, `telegram`,
    /// `x` and `source` are optional attribution metadata. Each optional field
    /// is omitted from the form body when `None` — see
    /// [`referral_use_form_fields`] for why an empty string is not equivalent.
    ///
    /// Note this endpoint is keyed by L1 address, not an account index, and the
    /// code is applied for the whole L1 identity.
    ///
    /// OpenAPI: `POST /api/v1/referral/use` (`l1_address`, `referral_code` and
    /// optional `discord`/`telegram`/`x`/`signature`/`source` form fields,
    /// `authorization` header) -> `ResultCode`.
    #[allow(clippy::too_many_arguments)]
    pub async fn referral_use(
        &self,
        l1_address: &str,
        referral_code: &str,
        discord: Option<&str>,
        telegram: Option<&str>,
        x: Option<&str>,
        signature: Option<&str>,
        source: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        let form_data = referral_use_form_fields(
            l1_address,
            referral_code,
            discord,
            telegram,
            x,
            signature,
            source,
        );
        let v: Value = self
            .authed_post_opt("/api/v1/referral/use", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/referral/points
// ─────────────────────────────────────────────────────────────────────────

/// One referral's point totals inside a [`ReferralPoints`] payload.
///
/// OpenAPI: `ReferralPointEntry` (`l1_address`, `total_points`, `week_points`,
/// `total_reward_points`, `week_reward_points`, `reward_point_multiplier`). The
/// point counts are `number` (int-or-float) in the spec, hence `f64`; the
/// multiplier is a **string** and stays `String` so the printed precision is
/// preserved.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReferralPointEntry {
    #[serde(default)]
    pub l1_address: String,
    #[serde(default)]
    pub total_points: f64,
    #[serde(default)]
    pub week_points: f64,
    #[serde(default)]
    pub total_reward_points: f64,
    #[serde(default)]
    pub week_reward_points: f64,
    #[serde(default)]
    pub reward_point_multiplier: String,
}

/// Referral points earned by an account and by every account it referred.
///
/// OpenAPI: `ReferralPoints` (`referrals`, `user_total_points`,
/// `user_last_week_points`, `user_total_referral_reward_points`,
/// `user_last_week_referral_reward_points`, `reward_point_multiplier`). No
/// `code`/`message` envelope on this schema.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReferralPoints {
    #[serde(default)]
    pub referrals: Vec<ReferralPointEntry>,
    #[serde(default)]
    pub user_total_points: f64,
    #[serde(default)]
    pub user_last_week_points: f64,
    #[serde(default)]
    pub user_total_referral_reward_points: f64,
    #[serde(default)]
    pub user_last_week_referral_reward_points: f64,
    #[serde(default)]
    pub reward_point_multiplier: String,
}

/// Query string for `GET /api/v1/referral/points`.
pub fn referral_points_query(account_index: i64) -> String {
    let mut q = QueryString::new();
    q.push("account_index", account_index);
    q.to_query()
}

/// Path-and-query handed to `authed_get_opt` for `GET /api/v1/referral/points`.
fn referral_points_path(account_index: i64) -> String {
    format!(
        "{REFERRAL_POINTS_PATH}?{}",
        referral_points_query(account_index)
    )
}

impl LighterClient {
    /// Fetch an account's referral points (all-time and last week, own and
    /// referred).
    ///
    /// The spec marks the `authorization` header required on this one (unlike
    /// its siblings); passing `None` still works because the client mints a
    /// token from its own API key.
    ///
    /// OpenAPI: `GET /api/v1/referral/points?account_index=..` (`authorization`
    /// header) -> `ReferralPoints`.
    pub async fn referral_points(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<ReferralPoints> {
        let path = referral_points_path(account_index);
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
// GET /api/v1/referral/stats
// ─────────────────────────────────────────────────────────────────────────

/// Volume/fee statistics for one referral or one stats window.
///
/// OpenAPI: `TradeStats`. The counts are `int64`; the volumes and fees are
/// **strings** in the spec (decimal amounts), and are kept as `String` so no
/// precision is lost and a formatted amount round-trips unchanged.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TradeStats {
    #[serde(default)]
    pub count: i64,
    #[serde(default)]
    pub volume: String,
    #[serde(default)]
    pub web_count: i64,
    #[serde(default)]
    pub web_volume: String,
    #[serde(default)]
    pub mobile_app_count: i64,
    #[serde(default)]
    pub mobile_app_volume: String,
    #[serde(default)]
    pub mobile_browser_count: i64,
    #[serde(default)]
    pub mobile_browser_volume: String,
    #[serde(default)]
    pub maker_fees_paid: String,
    #[serde(default)]
    pub non_free_taker_volume: String,
    #[serde(default)]
    pub non_free_maker_volume: String,
    #[serde(default)]
    pub free_taker_volume: String,
    #[serde(default)]
    pub taker_fees_paid: String,
    #[serde(default)]
    pub free_maker_volume: String,
}

/// One stats bucket: a `[start_timestamp, end_timestamp)` window and its
/// [`TradeStats`].
///
/// OpenAPI: `ReferralStat`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReferralStat {
    #[serde(default)]
    pub start_timestamp: i64,
    #[serde(default)]
    pub end_timestamp: i64,
    #[serde(default)]
    pub trade_stats: TradeStats,
}

/// `GET /api/v1/referral/stats` payload.
///
/// OpenAPI: `ReferralStats` (`code`, `message`, `stats`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReferralStats {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub stats: Vec<ReferralStat>,
}

/// Query string for `GET /api/v1/referral/stats`.
///
/// `auth` is an odd — but genuine — spec parameter: a string the endpoint
/// accepts alongside the `authorization` header. `l1_address` is required;
/// `auth` and `is_eligible` are omitted when `None`.
pub fn referral_stats_query(
    auth: Option<&str>,
    l1_address: &str,
    is_eligible: Option<bool>,
) -> String {
    let mut q = QueryString::new();
    q.push_opt("auth", auth);
    q.push("l1_address", l1_address);
    q.push_opt("is_eligible", is_eligible);
    q.to_query()
}

/// Path-and-query handed to `authed_get_opt` for `GET /api/v1/referral/stats`.
fn referral_stats_path(auth: Option<&str>, l1_address: &str, is_eligible: Option<bool>) -> String {
    format!(
        "{REFERRAL_STATS_PATH}?{}",
        referral_stats_query(auth, l1_address, is_eligible)
    )
}

impl LighterClient {
    /// Fetch per-window trade stats for `l1_address`.
    ///
    /// `is_eligible` asks the server to report eligibility-adjusted numbers;
    /// `auth` is passed through verbatim as the spec's `auth` query parameter.
    ///
    /// OpenAPI: `GET /api/v1/referral/stats?auth=..&l1_address=..&is_eligible=..`
    /// (`authorization` header) -> `ReferralStats`.
    pub async fn referral_stats(
        &self,
        l1_address: &str,
        auth: Option<&str>,
        is_eligible: Option<bool>,
        authorization: Option<&str>,
    ) -> Result<ReferralStats> {
        let path = referral_stats_path(auth, l1_address, is_eligible);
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
// GET /api/v1/referral/userReferrals
// ─────────────────────────────────────────────────────────────────────────

/// One referred account.
///
/// OpenAPI: `Referral` (`l1_address`, `referral_code`, `used_at`,
/// `trade_stats`, `tier`). `used_at` is a Unix timestamp in seconds.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Referral {
    #[serde(default)]
    pub l1_address: String,
    #[serde(default)]
    pub referral_code: String,
    #[serde(default)]
    pub used_at: i64,
    #[serde(default)]
    pub trade_stats: TradeStats,
    #[serde(default)]
    pub tier: String,
}

/// Aggregate totals across every referral of the queried account.
///
/// OpenAPI: `ReferralTotals` (`count`, `volume`, `free_maker_volume`,
/// `free_taker_volume`, `non_free_maker_volume`, `non_free_taker_volume`,
/// `maker_fees_paid`, `taker_fees_paid`, `total_referrals`,
/// `total_premium_referrals`). Volumes and fees are decimal **strings**.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReferralTotals {
    #[serde(default)]
    pub count: i64,
    #[serde(default)]
    pub volume: String,
    #[serde(default)]
    pub free_maker_volume: String,
    #[serde(default)]
    pub free_taker_volume: String,
    #[serde(default)]
    pub non_free_maker_volume: String,
    #[serde(default)]
    pub non_free_taker_volume: String,
    #[serde(default)]
    pub maker_fees_paid: String,
    #[serde(default)]
    pub taker_fees_paid: String,
    #[serde(default)]
    pub total_referrals: i64,
    #[serde(default)]
    pub total_premium_referrals: i64,
}

/// A page of the account's referrals.
///
/// OpenAPI: `UserReferrals` (`code`, `message`, `cursor`, `referrals`,
/// `used_code`, `totals`). `cursor` is opaque: echo it back to fetch the next
/// page, and stop when the server returns an empty one.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserReferrals {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub cursor: String,
    #[serde(default)]
    pub referrals: Vec<Referral>,
    /// The referral code this account itself used, empty when it used none.
    #[serde(default)]
    pub used_code: String,
    #[serde(default)]
    pub totals: ReferralTotals,
}

/// Query string for `GET /api/v1/referral/userReferrals`.
///
/// `l1_address` is required; the rest are optional and omitted when `None`.
/// `stats_start_timestamp`/`stats_end_timestamp` bound the per-referral
/// [`TradeStats`] window (Unix seconds), `limit` caps the page, and `cursor` is
/// the opaque continuation token from the previous page.
pub fn referral_user_referrals_query(
    l1_address: &str,
    cursor: Option<&str>,
    stats_start_timestamp: Option<i64>,
    stats_end_timestamp: Option<i64>,
    limit: Option<i64>,
    is_eligible: Option<bool>,
) -> String {
    let mut q = QueryString::new();
    q.push("l1_address", l1_address);
    q.push_opt("cursor", cursor);
    q.push_opt("stats_start_timestamp", stats_start_timestamp);
    q.push_opt("stats_end_timestamp", stats_end_timestamp);
    q.push_opt("limit", limit);
    q.push_opt("is_eligible", is_eligible);
    q.to_query()
}

/// Path-and-query handed to `authed_get_opt` for
/// `GET /api/v1/referral/userReferrals`.
#[allow(clippy::too_many_arguments)]
fn referral_user_referrals_path(
    l1_address: &str,
    cursor: Option<&str>,
    stats_start_timestamp: Option<i64>,
    stats_end_timestamp: Option<i64>,
    limit: Option<i64>,
    is_eligible: Option<bool>,
) -> String {
    format!(
        "{REFERRAL_USER_REFERRALS_PATH}?{}",
        referral_user_referrals_query(
            l1_address,
            cursor,
            stats_start_timestamp,
            stats_end_timestamp,
            limit,
            is_eligible,
        )
    )
}

impl LighterClient {
    /// List the accounts that used this account's referral code, with their
    /// trade stats and the aggregate totals.
    ///
    /// Page by passing the previous response's `cursor`; omit it for the first
    /// page. `is_eligible` asks the server to report eligibility-adjusted
    /// numbers.
    ///
    /// OpenAPI: `GET
    /// /api/v1/referral/userReferrals?l1_address=..&cursor=..&stats_start_timestamp=..&stats_end_timestamp=..&limit=..&is_eligible=..`
    /// (`authorization` header) -> `UserReferrals`.
    #[allow(clippy::too_many_arguments)]
    pub async fn referral_user_referrals(
        &self,
        l1_address: &str,
        cursor: Option<&str>,
        stats_start_timestamp: Option<i64>,
        stats_end_timestamp: Option<i64>,
        limit: Option<i64>,
        is_eligible: Option<bool>,
        authorization: Option<&str>,
    ) -> Result<UserReferrals> {
        let path = referral_user_referrals_path(
            l1_address,
            cursor,
            stats_start_timestamp,
            stats_end_timestamp,
            limit,
            is_eligible,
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
// POST /api/v1/referral/kickback/update
// ─────────────────────────────────────────────────────────────────────────

/// Result of `POST /api/v1/referral/kickback/update`.
///
/// OpenAPI: `RespUpdateKickback` (`code`, `message`, `success`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespUpdateKickback {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub success: bool,
}

/// The `application/x-www-form-urlencoded` fields for
/// `POST /api/v1/referral/kickback/update`.
pub fn referral_kickback_update_form_fields(
    account_index: i64,
    kickback_percentage: f64,
) -> Vec<(&'static str, String)> {
    vec![
        ("account_index", account_index.to_string()),
        ("kickback_percentage", kickback_percentage.to_string()),
    ]
}

impl LighterClient {
    /// Set the kickback percentage shared with this account's referrals.
    ///
    /// `kickback_percentage` is a percentage in `0..=100` and is rejected
    /// locally outside that range (the spec caps it at 100 too) rather than
    /// silently clamping.
    ///
    /// OpenAPI: `POST /api/v1/referral/kickback/update` (`account_index`,
    /// `kickback_percentage` form fields, `authorization` header) ->
    /// `RespUpdateKickback`.
    pub async fn referral_kickback_update(
        &self,
        account_index: i64,
        kickback_percentage: f64,
        authorization: Option<&str>,
    ) -> Result<RespUpdateKickback> {
        if !(0.0..=100.0).contains(&kickback_percentage) {
            return Err(ApiError::Validation(format!(
                "kickback_percentage {kickback_percentage} out of range 0..=100"
            )));
        }
        let form_data = referral_kickback_update_form_fields(account_index, kickback_percentage);
        let v: Value = self
            .authed_post_opt("/api/v1/referral/kickback/update", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Request-construction tests (no HTTP, no network)
// ─────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    fn keys_of(form_data: &[(&str, String)]) -> Vec<String> {
        form_data.iter().map(|(key, _)| key.to_string()).collect()
    }

    #[test]
    fn referral_get_and_points_query_is_account_index_only() {
        assert_eq!(referral_get_query(361_816), "account_index=361816");
        assert_eq!(referral_points_query(361_816), "account_index=361816");
    }

    #[test]
    fn referral_points_query_has_no_extra_parameters() {
        // Guards against the `auth`/`is_eligible` parameters of /stats leaking
        // into /points, which the spec does not accept.
        let q = referral_points_query(7);
        assert_eq!(q.split('&').count(), 1, "q was: {q}");
        assert!(!q.contains("auth="), "q was: {q}");
    }

    #[test]
    fn referral_stats_query_orders_and_omits_optional_params() {
        assert_eq!(
            referral_stats_query(None, "0xABC", None),
            "l1_address=0xABC"
        );
        assert_eq!(
            referral_stats_query(Some("tok"), "0xABC", Some(true)),
            "auth=tok&l1_address=0xABC&is_eligible=true"
        );
        assert_eq!(
            referral_stats_query(None, "0xABC", Some(false)),
            "l1_address=0xABC&is_eligible=false"
        );
    }

    #[test]
    fn referral_user_referrals_query_with_every_optional_param() {
        assert_eq!(
            referral_user_referrals_query(
                "0xabc",
                Some("cursor-1"),
                Some(1_700_000_000),
                Some(1_700_604_800),
                Some(50),
                Some(true),
            ),
            "l1_address=0xabc&cursor=cursor-1&stats_start_timestamp=1700000000\
             &stats_end_timestamp=1700604800&limit=50&is_eligible=true"
        );
    }

    #[test]
    fn referral_user_referrals_query_with_no_optional_params() {
        assert_eq!(
            referral_user_referrals_query("0xabc", None, None, None, None, None),
            "l1_address=0xabc"
        );
    }

    #[test]
    fn referral_user_referrals_query_encodes_the_address() {
        // A cursor with characters that need escaping must not break the URL.
        assert_eq!(
            referral_user_referrals_query("0xabc", Some("a&b=c"), None, None, None, None),
            "l1_address=0xabc&cursor=a%26b%3Dc"
        );
    }

    #[test]
    fn referral_use_form_omits_absent_optional_keys() {
        let form_data =
            referral_use_form_fields("0xabc", "ZKLIGHTER", None, None, None, None, None);
        assert_eq!(
            form_data,
            vec![
                ("l1_address", "0xabc".to_string()),
                ("referral_code", "ZKLIGHTER".to_string()),
            ]
        );
        assert_eq!(keys_of(&form_data), vec!["l1_address", "referral_code"]);
    }

    #[test]
    fn referral_use_form_keeps_empty_strings_that_were_passed() {
        // `Some("")` is *not* the same as `None`: an explicitly empty value is
        // forwarded, an absent one is dropped.
        let form_data =
            referral_use_form_fields("0xabc", "ZKLIGHTER", Some(""), None, None, None, None);
        assert_eq!(
            keys_of(&form_data),
            vec!["l1_address", "referral_code", "discord"]
        );
        assert_eq!(form_data[2], ("discord", String::new()));
    }

    #[test]
    fn referral_use_form_with_every_optional_field() {
        let form_data = referral_use_form_fields(
            "0xabc",
            "ZKLIGHTER",
            Some("discord#1"),
            Some("t.me/x"),
            Some("x_handle"),
            Some("0xsig"),
            Some("web"),
        );
        assert_eq!(
            form_data,
            vec![
                ("l1_address", "0xabc".to_string()),
                ("referral_code", "ZKLIGHTER".to_string()),
                ("discord", "discord#1".to_string()),
                ("telegram", "t.me/x".to_string()),
                ("x", "x_handle".to_string()),
                ("signature", "0xsig".to_string()),
                ("source", "web".to_string()),
            ]
        );
    }

    #[test]
    fn referral_use_form_keeps_partial_optional_fields_in_spec_order() {
        let form_data = referral_use_form_fields(
            "0xabc",
            "ZKLIGHTER",
            None,
            Some("t.me/x"),
            None,
            Some("0xsig"),
            None,
        );
        assert_eq!(
            keys_of(&form_data),
            vec!["l1_address", "referral_code", "telegram", "signature"]
        );
    }

    #[test]
    fn referral_post_form_fields_match_the_spec() {
        assert_eq!(
            referral_create_form_fields(9),
            vec![("account_index", "9".to_string())]
        );
        assert_eq!(
            referral_update_form_fields(9, "NEWCODE"),
            vec![
                ("account_index", "9".to_string()),
                ("new_referral_code", "NEWCODE".to_string()),
            ]
        );
        assert_eq!(
            referral_kickback_update_form_fields(9, 5.0),
            vec![
                ("account_index", "9".to_string()),
                ("kickback_percentage", "5".to_string()),
            ]
        );
        assert_eq!(
            referral_kickback_update_form_fields(9, 12.5),
            vec![
                ("account_index", "9".to_string()),
                ("kickback_percentage", "12.5".to_string()),
            ]
        );
    }

    // ─────────────────────────────────────────────────────────────────────
    // Request-path regression: the base URL must never end up inside the path
    //
    // Every `GET` wrapper used to build its own URL with
    // `format!("{}/api/v1/referral/..", self.base_url)` and hand that to
    // `authed_get_opt`, which joins paths onto `base_url` itself. The host was
    // applied twice, so all four read endpoints failed before reaching the
    // venue (`https://hosthttps//host/api/v1/referral/get?account_index=..`).
    // ─────────────────────────────────────────────────────────────────────

    /// Throwaway 32-byte key. Every wrapper below is called with an explicit
    /// `authorization` token, so this key never signs anything.
    const TEST_KEY_HEX: &str = "0101010101010101010101010101010101010101010101010101010101010101";

    /// The paths the `GET` wrappers hand to `authed_get_opt`, built exactly as
    /// the wrappers build them.
    #[test]
    fn read_paths_are_bare_api_paths() {
        let paths = [
            referral_get_path(361_816),
            referral_points_path(361_816),
            referral_stats_path(None, "0xabc", Some(true)),
            referral_user_referrals_path("0xabc", Some("c"), None, None, Some(2), None),
        ];
        for path in &paths {
            assert!(path.starts_with("/api/"), "path was: {path}");
            assert!(!path.contains("http"), "path was: {path}");
            assert!(!path.contains("//"), "path was: {path}");
        }
        assert_eq!(paths[0], "/api/v1/referral/get?account_index=361816");
        assert_eq!(paths[1], "/api/v1/referral/points?account_index=361816");
        assert_eq!(
            paths[2],
            "/api/v1/referral/stats?l1_address=0xabc&is_eligible=true"
        );
        assert_eq!(
            paths[3],
            "/api/v1/referral/userReferrals?l1_address=0xabc&cursor=c&limit=2"
        );
    }

    /// Drives all eight wrappers against a loopback server and asserts the
    /// request-target the client actually sent. A double-prefixed URL never
    /// reaches the socket, so this fails on the bug rather than on a detail.
    #[tokio::test]
    async fn every_referral_endpoint_requests_its_bare_api_path() {
        let (base_url, seen) = start_mock().await;
        let client = LighterClient::new(
            base_url,
            TEST_KEY_HEX,
            361_816,
            0,
            crate::tx::constants::CHAIN_ID_TESTNET,
        )
        .expect("client builds");
        // An explicit token keeps signing (and any real credential) out of the test.
        let auth = Some("test-token");

        let calls = [
            client.referral_create(361_816, auth).await.map(|_| ()),
            client.referral_get(361_816, auth).await.map(|_| ()),
            client
                .referral_update(361_816, "NEWCODE", auth)
                .await
                .map(|_| ()),
            client
                .referral_use("0xabc", "ZKLIGHTER", None, None, None, None, None, auth)
                .await
                .map(|_| ()),
            client.referral_points(361_816, auth).await.map(|_| ()),
            client
                .referral_stats("0xabc", None, None, auth)
                .await
                .map(|_| ()),
            client
                .referral_user_referrals("0xabc", None, None, None, None, None, auth)
                .await
                .map(|_| ()),
            client
                .referral_kickback_update(361_816, 5.0, auth)
                .await
                .map(|_| ()),
        ];
        let names = [
            "referral_create",
            "referral_get",
            "referral_update",
            "referral_use",
            "referral_points",
            "referral_stats",
            "referral_user_referrals",
            "referral_kickback_update",
        ];
        for (name, result) in names.iter().zip(calls) {
            result.unwrap_or_else(|error| panic!("{name} did not reach the venue: {error}"));
        }

        let targets = seen
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        assert_eq!(
            targets,
            vec![
                "/api/v1/referral/create",
                "/api/v1/referral/get?account_index=361816",
                "/api/v1/referral/update",
                "/api/v1/referral/use",
                "/api/v1/referral/points?account_index=361816",
                "/api/v1/referral/stats?l1_address=0xabc",
                "/api/v1/referral/userReferrals?l1_address=0xabc",
                "/api/v1/referral/kickback/update",
            ]
        );
        for target in &targets {
            assert!(target.starts_with("/api/"), "target was: {target}");
            assert!(!target.contains("http"), "target was: {target}");
        }
    }

    /// A loopback HTTP server that answers every request with `200 {}` and
    /// records the request-target it saw. Loopback only: nothing leaves the host.
    async fn start_mock() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds a loopback port");
        let address = listener.local_addr().expect("has a local address");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    let Some(target) = read_target(&mut stream).await else {
                        return;
                    };
                    sink.lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .push(target);
                    // Every referral payload is all-`serde(default)` fields, so an
                    // empty object deserializes into each of the eight types.
                    let body = "{}";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.flush().await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{address}"), seen)
    }

    /// Reads one request off `stream`, drains any body, returns its target.
    async fn read_target(stream: &mut TcpStream) -> Option<String> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break position + 4;
            }
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        };

        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        let mut lines = head.split("\r\n");
        let target = lines.next()?.split(' ').nth(1)?.to_string();
        let length: usize = lines
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
            .unwrap_or(0);
        let mut body_read = buffer.len() - header_end;
        while body_read < length {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            body_read += read;
        }
        Some(target)
    }
}
