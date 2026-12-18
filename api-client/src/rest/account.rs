//! Account-scoped REST wrappers: order lookup by client order index, transfer
//! fees, leaderboard and live-points totals.
//!
//! These endpoints take an `authorization` header in the OpenAPI spec. An
//! explicit token is sent as a `Bearer` header, and when the caller passes
//! `None` a short-lived token is minted from this client's key
//! ([`create_auth_token`](LighterClient::create_auth_token)) and sent in the same
//! `authorization` header — the API does not read it from the query string.

use crate::types::Orders;
use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Query string for `GET /api/v1/accountOrders` (auth token excluded).
///
/// `client_order_indexes` is a comma-separated string in the spec
/// (`"123,456"`), not a repeated parameter, so the commas are left unencoded.
pub fn account_orders_query(account_index: Option<i64>, client_order_indexes: &[i64]) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("account_index", account_index);
    q.push(
        "client_order_indexes",
        client_order_indexes
            .iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(","),
    );
    q.to_query()
}

impl LighterClient {
    /// Look up orders by their client order indexes.
    ///
    /// At most 20 indexes per call (spec limit); the whole call is rejected
    /// locally otherwise. `account_index` defaults to this client's account when
    /// `None` (the spec's own default is the `281474976710655` sentinel, which
    /// makes the server resolve the account from the auth token).
    ///
    /// OpenAPI: `GET /api/v1/accountOrders?client_order_indexes=..`.
    pub async fn get_account_orders(
        &self,
        account_index: Option<i64>,
        client_order_indexes: &[i64],
        authorization: Option<&str>,
    ) -> Result<Orders> {
        if client_order_indexes.is_empty() {
            return Err(ApiError::Validation(
                "get_account_orders requires at least one client order index".to_string(),
            ));
        }
        if client_order_indexes.len() > 20 {
            return Err(ApiError::Validation(format!(
                "get_account_orders accepts at most 20 client order indexes, got {}",
                client_order_indexes.len()
            )));
        }

        let query = account_orders_query(account_index, client_order_indexes);
        let path = format!("/api/v1/accountOrders?{}", query);
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;

        // The spec response is `{"orders": [...], "next_cursor": ..}`; a bare
        // array has been observed on some deployments, so accept both.
        if v.is_array() {
            let orders = Self::parse_list_or_wrapper(v, "orders")?;
            return Ok(Orders {
                code: None,
                next_cursor: None,
                orders,
            });
        }
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/transferFeeInfo
// ─────────────────────────────────────────────────────────────────────────

/// Transfer fee for the requested route.
///
/// OpenAPI: `TransferFeeInfo` (`code`, `message`, `transfer_fee_usdc`). The fee
/// is an integer in USDC base units, not a decimal string.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TransferFeeInfo {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub transfer_fee_usdc: i64,
}

/// Query string for `GET /api/v1/transferFeeInfo` (auth token excluded).
pub fn transfer_fee_info_query(account_index: i64, to_account_index: Option<i64>) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("account_index", account_index);
    q.push_opt("to_account_index", to_account_index);
    q.to_query()
}

impl LighterClient {
    /// Quote the fee for a sub-account / account transfer.
    ///
    /// `to_account_index` is omitted when `None` (the spec's default is `-1`).
    ///
    /// OpenAPI: `GET /api/v1/transferFeeInfo?account_index=..&to_account_index=..`.
    pub async fn get_transfer_fee_info(
        &self,
        account_index: i64,
        to_account_index: Option<i64>,
        authorization: Option<&str>,
    ) -> Result<TransferFeeInfo> {
        let query = transfer_fee_info_query(account_index, to_account_index);
        let path = format!("/api/v1/transferFeeInfo?{}", query);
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
// GET /api/v1/leaderboard
// ─────────────────────────────────────────────────────────────────────────

/// One leaderboard row.
///
/// OpenAPI: `LeaderboardEntry`. `entryId` is camelCase on the wire, and `points`
/// is a `float` (32-bit) in the spec; it is widened to `f64` here so no
/// precision is lost and so a `double` payload still parses.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LeaderboardEntry {
    #[serde(default)]
    pub l1_address: String,
    #[serde(default)]
    pub points: f64,
    #[serde(default)]
    pub entry: i32,
    #[serde(default, rename = "entryId", alias = "entry_id")]
    pub entry_id: i32,
    #[serde(default)]
    pub metadata: String,
}

/// Leaderboard payload.
///
/// OpenAPI: `Leaderboard`, which declares only `entries`; `code`/`message` are
/// accepted optionally because every other Lighter REST response carries them.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Leaderboard {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub entries: Vec<LeaderboardEntry>,
}

/// Leaderboard windows accepted by `type` (OpenAPI enum).
pub const LEADERBOARD_TYPES: [&str; 3] = ["weekly", "all", "competition"];

/// Query string for `GET /api/v1/leaderboard` (auth token excluded).
pub fn leaderboard_query(
    board_type: &str,
    l1_address: Option<&str>,
    competition_id: Option<&str>,
) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("type", board_type);
    q.push_opt("l1_address", l1_address);
    q.push_opt("competition_id", competition_id);
    q.to_query()
}

impl LighterClient {
    /// Fetch a leaderboard (`weekly`, `all` or `competition`).
    ///
    /// Authorization is optional in the spec, so it is only sent when the caller
    /// provides a token — no token is minted here.
    ///
    /// OpenAPI: `GET /api/v1/leaderboard?type=..&l1_address=..&competition_id=..`.
    pub async fn get_leaderboard(
        &self,
        board_type: &str,
        l1_address: Option<&str>,
        competition_id: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<Leaderboard> {
        if !LEADERBOARD_TYPES.contains(&board_type) {
            return Err(ApiError::Validation(format!(
                "unsupported leaderboard type {board_type:?}; expected one of {LEADERBOARD_TYPES:?}"
            )));
        }
        let url = format!(
            "{}/api/v1/leaderboard?{}",
            self.base_url,
            leaderboard_query(board_type, l1_address, competition_id)
        );
        let v: Value = Self::with_authorization(self.client.get(&url), authorization)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/livePoints/total
// ─────────────────────────────────────────────────────────────────────────

/// Total live points for an account.
///
/// OpenAPI: `LivePointsTotal` (`code`, `message`, `total_live_points`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LivePointsTotal {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub total_live_points: f64,
}

/// Query string for `GET /api/v1/livePoints/total` (auth token excluded).
pub fn live_points_total_query(account_index: i64) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("account_index", account_index);
    q.to_query()
}

impl LighterClient {
    /// Fetch the total live points for an account.
    ///
    /// OpenAPI: `GET /api/v1/livePoints/total?account_index=..`.
    ///
    /// **Measured live 2026-12-12**: auth is irrelevant here. With no token, with
    /// `authorization: <token>` and with `?auth=<token>` alike the path answers `403`
    /// with an **empty** body and `X-Cache: FunctionGeneratedResponse from cloudfront` —
    /// i.e. a CloudFront function denies the path outright, before any handler that
    /// could read a token. The caller-supplied `authorization` argument is still
    /// forwarded when given (a private deployment may not deny it), but no transport
    /// clears the 403 on mainnet today.
    pub async fn get_live_points_total(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<LivePointsTotal> {
        let url = format!(
            "{}/api/v1/livePoints/total?{}",
            self.base_url,
            live_points_total_query(account_index)
        );
        let v: Value = Self::with_authorization(self.client.get(&url), authorization)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}
