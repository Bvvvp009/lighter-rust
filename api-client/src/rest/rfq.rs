//! Request-for-quote (`rfq`) REST wrappers: create, get, list, respond and
//! update.
//!
//! All five endpoints are authenticated: the token travels in the
//! `authorization` header (never in the form body or the query string). Passing
//! `Some(token)` forwards that token verbatim; passing `None` lets the client
//! mint a short-lived one from its signing key.

use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

// ─────────────────────────────────────────────────────────────────────────
// Shared response body
// ─────────────────────────────────────────────────────────────────────────

/// Price and slippage context attached to an RFQ.
///
/// OpenAPI: `RFQMetadata`. Every field is typed `StrictStr` in the spec, but
/// numeric JSON values are accepted as well and stringified, because the server
/// renders these decimals as strings only by convention.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct RfqMetadata {
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub requested_est_price: String,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub requested_max_slippage: String,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub requested_slippage: String,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub worst_price: String,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub mark_price: String,
}

/// One venue's answer to an RFQ.
///
/// OpenAPI: `RFQResponseEntry` (`account_index`, `status`, `responded_at`,
/// `updated_at`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct RfqResponseEntry {
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub account_index: i64,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub status: String,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub responded_at: i64,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub updated_at: i64,
}

/// The RFQ body shared by every payload the RFQ endpoints return.
///
/// The Python SDK models `RespCreateRFQ`, `RespGetRFQ`, `RespRespondToRFQ`,
/// `RespUpdateRFQ` and `RFQEntry` with the *same* field list, so it is written
/// once here and the public types wrap it with `#[serde(flatten)]` — each spec
/// type name stays addressable while the field list cannot drift. `RFQEntry`
/// (the element type of [`RespListRFQs::rfqs`]) omits the envelope's `code` /
/// `message`; those are `Option`s, so they simply stay `None` there.
///
/// `direction`, `status`, the two amounts and the timestamps are coerced from
/// either a JSON string or a JSON number (shared body, see the `de_*_flexible`
/// helpers at the bottom of this module): the API emits them as strings often
/// enough that a typed-only parse would fail on real traffic.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RfqDetail {
    #[serde(default, deserialize_with = "de_opt_i32_flexible")]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub id: i64,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub account_index: i64,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub market_index: i64,
    /// `0` = buy (bid), `1` = sell (ask), matching the trading API's direction
    /// encoding.
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub direction: i64,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub base_amount: String,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub quote_amount: String,
    #[serde(default, deserialize_with = "de_string_flexible")]
    pub status: String,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub metadata: RfqMetadata,
    #[serde(default, deserialize_with = "de_default_on_null")]
    pub responses: Vec<RfqResponseEntry>,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub created_at: i64,
    #[serde(default, deserialize_with = "de_i64_flexible")]
    pub updated_at: i64,
}

/// Response of `POST /api/v1/rfq/create`.
///
/// OpenAPI: `RespCreateRFQ` — [`RfqDetail`] flattened, so the wire object is
/// flat (no nested `rfq` key); read the fields through `.rfq`.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespCreateRFQ {
    #[serde(flatten)]
    pub rfq: RfqDetail,
}

/// Response of `GET /api/v1/rfq/get`.
///
/// OpenAPI: `RespGetRFQ` — [`RfqDetail`] flattened (see [`RespCreateRFQ`]).
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespGetRFQ {
    #[serde(flatten)]
    pub rfq: RfqDetail,
}

/// Response of `POST /api/v1/rfq/respond`.
///
/// OpenAPI: `RespRespondToRFQ` — [`RfqDetail`] flattened (see
/// [`RespCreateRFQ`]).
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespRespondToRFQ {
    #[serde(flatten)]
    pub rfq: RfqDetail,
}

/// Response of `POST /api/v1/rfq/update`.
///
/// OpenAPI: `RespUpdateRFQ` — [`RfqDetail`] flattened (see [`RespCreateRFQ`]).
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespUpdateRFQ {
    #[serde(flatten)]
    pub rfq: RfqDetail,
}

/// One entry of the RFQ list.
///
/// OpenAPI: `RFQEntry` — [`RfqDetail`] without `code` / `message`; flattened
/// here as well, so those two stay `None`.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RfqEntry {
    #[serde(flatten)]
    pub rfq: RfqDetail,
}

/// A cursor page of RFQs.
///
/// OpenAPI: `RespListRFQs` (`code`, `message`, `rfqs`, `next_cursor`).
/// `next_cursor` is `null` on the last page.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespListRFQs {
    #[serde(default, deserialize_with = "de_opt_i32_flexible")]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub rfqs: Vec<RfqEntry>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────────
// Request builders
// ─────────────────────────────────────────────────────────────────────────

/// Query string for `GET /api/v1/rfq/get`.
pub fn rfq_get_query(rfq_id: i64) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("rfq_id", rfq_id);
    q.to_query()
}

/// Query string for `GET /api/v1/rfq/list`.
///
/// Every filter is optional and omitted when `None`; an all-`None` call renders
/// the empty string, i.e. "list everything visible to the caller". `cursor` is
/// the opaque value from a previous [`RespListRFQs::next_cursor`].
pub fn rfq_list_query(
    account_index: Option<i64>,
    status: Option<&str>,
    cursor: Option<&str>,
    limit: Option<i64>,
) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("account_index", account_index);
    q.push_opt("status", status);
    q.push_opt("cursor", cursor);
    q.push_opt("limit", limit);
    q.to_query()
}

/// Form fields for `POST /api/v1/rfq/create`.
///
/// `metadata` is a JSON-encoded string on the wire (the spec types it
/// `StrictStr`) and is *omitted entirely* when `None`, rather than sent empty —
/// the server distinguishes "no metadata" from "empty metadata".
pub fn rfq_create_form_fields(
    market_index: i64,
    direction: i64,
    base_amount: &str,
    quote_amount: &str,
    metadata: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("market_index", market_index.to_string()),
        ("direction", direction.to_string()),
        ("base_amount", base_amount.to_string()),
        ("quote_amount", quote_amount.to_string()),
    ];
    if let Some(metadata) = metadata {
        fields.push(("metadata", metadata.to_string()));
    }
    fields
}

/// Form fields shared by `POST /api/v1/rfq/respond` and `POST
/// /api/v1/rfq/update` (both take exactly `rfq_id` + `status`).
pub fn rfq_status_form_fields(rfq_id: i64, status: &str) -> Vec<(&'static str, String)> {
    vec![
        ("rfq_id", rfq_id.to_string()),
        ("status", status.to_string()),
    ]
}

// ─────────────────────────────────────────────────────────────────────────
// Endpoints
// ─────────────────────────────────────────────────────────────────────────

impl LighterClient {
    /// Open a request for quote.
    ///
    /// `direction` uses the trading API's encoding (`0` = buy, `1` = sell) and
    /// at least one of `base_amount` / `quote_amount` must be non-empty.
    /// `metadata` is the JSON-encoded string form of
    /// [`RfqMetadata`]; pass `None` to omit the field.
    ///
    /// OpenAPI: `POST /api/v1/rfq/create` (form body, `authorization` header).
    pub async fn rfq_create(
        &self,
        market_index: i64,
        direction: i64,
        base_amount: &str,
        quote_amount: &str,
        metadata: Option<&str>,
        authorization: Option<&str>,
    ) -> Result<RespCreateRFQ> {
        if base_amount.is_empty() && quote_amount.is_empty() {
            return Err(ApiError::Validation(
                "rfq_create requires base_amount or quote_amount".to_string(),
            ));
        }
        let form_data =
            rfq_create_form_fields(market_index, direction, base_amount, quote_amount, metadata);
        // The token belongs in the `authorization` header, not the form body.
        let v: Value = self
            .authed_post_opt("/api/v1/rfq/create", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch one RFQ by id.
    ///
    /// OpenAPI: `GET /api/v1/rfq/get?rfq_id=..` (`authorization` header).
    pub async fn rfq_get(&self, rfq_id: i64, authorization: Option<&str>) -> Result<RespGetRFQ> {
        let path = format!("/api/v1/rfq/get?{}", rfq_get_query(rfq_id));
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// List RFQs visible to the authenticated account.
    ///
    /// Every filter is optional; `cursor` continues from
    /// [`RespListRFQs::next_cursor`] and `limit` pages the result.
    ///
    /// OpenAPI: `GET /api/v1/rfq/list?account_index=..&status=..&cursor=..&limit=..`
    /// (`authorization` header).
    pub async fn rfq_list(
        &self,
        account_index: Option<i64>,
        status: Option<&str>,
        cursor: Option<&str>,
        limit: Option<i64>,
        authorization: Option<&str>,
    ) -> Result<RespListRFQs> {
        let query = rfq_list_query(account_index, status, cursor, limit);
        // Omit the `?` entirely when no filter is set rather than emitting a
        // bare trailing `?`.
        let path = if query.is_empty() {
            "/api/v1/rfq/list".to_string()
        } else {
            format!("/api/v1/rfq/list?{query}")
        };
        let v: Value = self
            .authed_get_opt(&path, authorization)?
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Answer an RFQ (`status` is the caller's response state).
    ///
    /// OpenAPI: `POST /api/v1/rfq/respond` (form body `rfq_id`, `status`;
    /// `authorization` header).
    pub async fn rfq_respond(
        &self,
        rfq_id: i64,
        status: &str,
        authorization: Option<&str>,
    ) -> Result<RespRespondToRFQ> {
        if status.is_empty() {
            return Err(ApiError::Validation(
                "rfq_respond requires a non-empty status".to_string(),
            ));
        }
        let form_data = rfq_status_form_fields(rfq_id, status);
        // The token belongs in the `authorization` header, not the form body.
        let v: Value = self
            .authed_post_opt("/api/v1/rfq/respond", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Update the status of an RFQ this account created.
    ///
    /// OpenAPI: `POST /api/v1/rfq/update` (form body `rfq_id`, `status`;
    /// `authorization` header).
    pub async fn rfq_update(
        &self,
        rfq_id: i64,
        status: &str,
        authorization: Option<&str>,
    ) -> Result<RespUpdateRFQ> {
        if status.is_empty() {
            return Err(ApiError::Validation(
                "rfq_update requires a non-empty status".to_string(),
            ));
        }
        let form_data = rfq_status_form_fields(rfq_id, status);
        // The token belongs in the `authorization` header, not the form body.
        let v: Value = self
            .authed_post_opt("/api/v1/rfq/update", authorization)?
            .form(&form_data)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// JSON tolerance helpers
// ─────────────────────────────────────────────────────────────────────────

// The RFQ endpoints are inconsistent about scalar encodings in practice: the
// spec says `direction` / `account_index` / `market_index` / `*_at` are
// integers and `base_amount` / `quote_amount` / `status` / the metadata prices
// are strings, but responses arrive with the opposite typing often enough that
// a strict parse would reject otherwise valid payloads. Each helper therefore
// accepts both shapes; a value it cannot coerce falls back to the field default
// instead of failing the whole response (same tolerance as `de_i64` in
// `ws_order_client`).

fn de_i64_flexible<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<i64, D::Error> {
    Ok(coerce_i64(&Value::deserialize(deserializer)?).unwrap_or(0))
}

fn de_opt_i32_flexible<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<i32>, D::Error> {
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(coerce_i64)
        .and_then(|n| i32::try_from(n).ok()))
}

fn de_string_flexible<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    Ok(coerce_string(&Value::deserialize(deserializer)?).unwrap_or_default())
}

/// Read `T` from a value that may also be `null` (an absent object/array is
/// rendered as `null` by some deployments, e.g. `metadata` on a fresh RFQ).
fn de_default_on_null<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn coerce_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| number.as_f64().map(|f| f as i64)),
        Value::String(text) => {
            let text = text.trim();
            text.parse::<i64>()
                .ok()
                .or_else(|| text.parse::<f64>().ok().map(|f| f as i64))
        }
        _ => None,
    }
}

fn coerce_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        // `Value::to_string` keeps the literal JSON text of a number, so a
        // decimal price is not rounded through `f64`.
        other => Some(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_query_with_all_params() {
        assert_eq!(
            rfq_list_query(Some(42), Some("active"), Some("cur_1"), Some(10)),
            "account_index=42&status=active&cursor=cur_1&limit=10"
        );
    }

    #[test]
    fn list_query_with_no_params_is_empty() {
        assert_eq!(rfq_list_query(None, None, None, None), "");
    }

    #[test]
    fn get_query_carries_rfq_id() {
        assert_eq!(rfq_get_query(7788), "rfq_id=7788");
    }

    #[test]
    fn create_form_omits_metadata_when_none() {
        let fields = rfq_create_form_fields(1, 0, "0.010", "650.0", None);
        let names: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            vec!["market_index", "direction", "base_amount", "quote_amount"]
        );
        assert_eq!(fields[0].1, "1");
        assert_eq!(fields[1].1, "0");
        assert_eq!(fields[2].1, "0.010");
        assert_eq!(fields[3].1, "650.0");
    }

    #[test]
    fn create_form_appends_metadata_when_some() {
        let metadata = r#"{"requested_est_price":"65000.0"}"#;
        let fields = rfq_create_form_fields(1, 1, "0.010", "", Some(metadata));
        assert_eq!(fields.len(), 5);
        assert_eq!(fields[4].0, "metadata");
        assert_eq!(fields[4].1, metadata);
    }

    #[test]
    fn status_form_fields_are_rfq_id_then_status() {
        assert_eq!(
            rfq_status_form_fields(9, "responded"),
            vec![
                ("rfq_id", "9".to_string()),
                ("status", "responded".to_string())
            ]
        );
    }

    #[test]
    fn resp_get_rfq_parses_stringified_numbers() {
        // Realistic payload: the server stringifies the integer fields and
        // sends some decimals as JSON numbers.
        let payload = serde_json::json!({
            "code": "200",
            "message": null,
            "id": "7788",
            "account_index": "42",
            "market_index": "1",
            "direction": "0",
            "base_amount": "0.0100",
            "quote_amount": 650.0,
            "status": "active",
            "metadata": {
                "requested_est_price": "65000.0",
                "requested_max_slippage": 0.01,
                "requested_slippage": "0.005",
                "worst_price": 64450,
                "mark_price": "65010.5"
            },
            "responses": [
                {
                    "account_index": "77",
                    "status": "pending",
                    "responded_at": "1700000000",
                    "updated_at": 1700000001
                }
            ],
            "created_at": "1700000000",
            "updated_at": 1700000002
        });

        let resp: RespGetRFQ = serde_json::from_value(payload).unwrap();
        assert_eq!(resp.rfq.code, Some(200));
        assert_eq!(resp.rfq.message, None);
        assert_eq!(resp.rfq.id, 7788);
        assert_eq!(resp.rfq.account_index, 42);
        assert_eq!(resp.rfq.market_index, 1);
        assert_eq!(resp.rfq.direction, 0);
        assert_eq!(resp.rfq.base_amount, "0.0100");
        assert_eq!(resp.rfq.quote_amount, "650.0");
        assert_eq!(resp.rfq.status, "active");
        assert_eq!(resp.rfq.metadata.requested_est_price, "65000.0");
        assert_eq!(resp.rfq.metadata.requested_max_slippage, "0.01");
        assert_eq!(resp.rfq.metadata.worst_price, "64450");
        assert_eq!(resp.rfq.responses.len(), 1);
        assert_eq!(resp.rfq.responses[0].account_index, 77);
        assert_eq!(resp.rfq.responses[0].status, "pending");
        assert_eq!(resp.rfq.responses[0].responded_at, 1_700_000_000);
        assert_eq!(resp.rfq.created_at, 1_700_000_000);
        assert_eq!(resp.rfq.updated_at, 1_700_000_002);
    }

    #[test]
    fn resp_list_rfqs_parses_entries_nulls_and_cursor() {
        let payload = serde_json::json!({
            "code": 200,
            "message": null,
            "rfqs": [
                {
                    "id": 1,
                    "account_index": 42,
                    "market_index": 1,
                    "direction": 1,
                    "base_amount": "0.5",
                    "quote_amount": "32000.0",
                    "status": "filled",
                    "metadata": null,
                    "responses": null,
                    "created_at": 1700000000,
                    "updated_at": 1700000100
                }
            ],
            "next_cursor": "cur_2"
        });

        let resp: RespListRFQs = serde_json::from_value(payload).unwrap();
        assert_eq!(resp.code, Some(200));
        assert_eq!(resp.next_cursor.as_deref(), Some("cur_2"));
        assert_eq!(resp.rfqs.len(), 1);
        let entry = &resp.rfqs[0];
        assert_eq!(entry.rfq.id, 1);
        assert_eq!(entry.rfq.direction, 1);
        assert_eq!(entry.rfq.status, "filled");
        // `RFQEntry` has no `code`/`message`.
        assert_eq!(entry.rfq.code, None);
        // `null` metadata/responses fall back to empty instead of failing.
        assert_eq!(entry.rfq.metadata, RfqMetadata::default());
        assert!(entry.rfq.responses.is_empty());
    }
}
