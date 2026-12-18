//! REST wrappers for the Lighter API paths that the SDK did not previously
//! cover.
//!
//! Every wrapper here is an inherent `impl LighterClient` block living in a
//! descendant module of the crate root, so it can reuse the client's private
//! `client`/`base_url` fields and the crate-private parsing helpers without a
//! second client type. Path names, query parameters and response field names
//! follow `lighter-python/openapi.json` (the vendored OpenAPI spec); each type
//! documents the schema it mirrors.
//!
//! Pure query-string builders (`*_query`) and the `/sendTxBatch` body encoder
//! are public free functions so request construction can be asserted in tests
//! without any HTTP call.

pub mod account;
pub mod bridge;
pub mod market;
pub mod metrics;
pub mod misc;
pub mod referral;
pub mod rfq;

pub use account::*;
pub use bridge::*;
pub use market::*;
pub use metrics::*;
pub use misc::*;
pub use referral::*;
pub use rfq::*;

use crate::ws_order_client::MAX_BATCH_TXS;
use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Ordered, percent-encoded query-string builder.
///
/// Order is the order the parameters were pushed, which is what the tests
/// assert on; values are percent-encoded individually, keys are used verbatim.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryString {
    pairs: Vec<(String, String)>,
}

impl QueryString {
    /// An empty query string.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `key=value`.
    pub fn push<V: ToString>(&mut self, key: &str, value: V) -> &mut Self {
        self.pairs.push((key.to_string(), value.to_string()));
        self
    }

    /// Append `key=value` only when `value` is `Some`.
    pub fn push_opt<V: ToString>(&mut self, key: &str, value: Option<V>) -> &mut Self {
        if let Some(value) = value {
            self.push(key, value);
        }
        self
    }

    /// Append one `key=value` pair per element (repeated-key array encoding).
    pub fn push_repeated<V: ToString>(&mut self, key: &str, values: &[V]) -> &mut Self {
        for value in values {
            self.pairs.push((key.to_string(), value.to_string()));
        }
        self
    }

    /// Render `a=1&b=2` (no leading `?`; empty when no pairs were pushed).
    pub fn to_query(&self) -> String {
        self.pairs
            .iter()
            .map(|(key, value)| format!("{}={}", key, urlencoding::encode(value)))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// `true` when nothing was pushed.
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

impl LighterClient {
    /// Parse a payload whose spec type is either `{"<key>": [...]}` or a bare
    /// `[...]`.
    ///
    /// Several Lighter read endpoints have shipped both shapes depending on the
    /// deployment, so the list wrappers accept either (same tolerance as
    /// `get_api_keys`).
    fn parse_list_or_wrapper<T: serde::de::DeserializeOwned>(
        v: Value,
        key: &str,
    ) -> Result<Vec<T>> {
        if v.is_array() {
            return serde_json::from_value(v).map_err(ApiError::Json);
        }
        let items = v.get(key).cloned().unwrap_or(Value::Array(vec![]));
        serde_json::from_value(items).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// POST /api/v1/sendTxBatch — batch submission of already-signed txs
// ─────────────────────────────────────────────────────────────────────────

/// Response of `POST /api/v1/sendTxBatch`.
///
/// OpenAPI: `RespSendTxBatch` (`code`, `message`, `tx_hash[]`,
/// `predicted_execution_time_ms`, `volume_quota_remaining`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespSendTxBatch {
    #[serde(default)]
    pub code: i32,
    #[serde(default)]
    pub message: Option<String>,
    /// One L2 tx hash per submitted tx, in submission order.
    #[serde(default)]
    pub tx_hash: Vec<String>,
    #[serde(default)]
    pub predicted_execution_time_ms: i64,
    #[serde(default)]
    pub volume_quota_remaining: i64,
}

/// Encode `(tx_type, signed_tx_json)` pairs into the two JSON-encoded strings
/// `POST /api/v1/sendTxBatch` expects.
///
/// Returns `(tx_types, tx_infos)` where `tx_types` is e.g. `"[14,14]"` and
/// `tx_infos` is e.g. `"[{...},{...}]"`. Both are *strings* on the wire
/// (`ReqSendTxBatch` has two required string fields).
pub fn encode_send_tx_batch(txs: &[(u8, Value)]) -> Result<(String, String)> {
    if txs.is_empty() {
        return Err(ApiError::Validation(
            "send_tx_batch requires at least one tx".to_string(),
        ));
    }
    let tx_types: Vec<u8> = txs.iter().map(|(tx_type, _)| *tx_type).collect();
    let tx_infos: Vec<&Value> = txs.iter().map(|(_, info)| info).collect();
    let tx_types = serde_json::to_string(&tx_types).map_err(ApiError::Json)?;
    let tx_infos = serde_json::to_string(&tx_infos).map_err(ApiError::Json)?;
    Ok((tx_types, tx_infos))
}

/// The exact `application/x-www-form-urlencoded` fields for
/// `POST /api/v1/sendTxBatch`.
///
/// Deliberately only two fields: unlike `sendTx`, `sendTxBatch` has no
/// `price_protection`. Both values must already be JSON-encoded arrays, and the
/// three guards the order socket applies to a batch frame are applied here too,
/// because this is the last place the crate can refuse without spending a round
/// trip — and because a venue refusal is the expensive way to learn something
/// that is decidable locally:
///
/// - `tx_infos` must be non-empty (an empty batch is not a batch);
/// - it may hold at most [`MAX_BATCH_TXS`] transactions, the same cap
///   [`WsOrderClient::send_batch`](crate::ws_order_client::WsOrderClient::send_batch)
///   enforces (`30_007 too many transactions in one batch` otherwise);
/// - every element must be a JSON **object** (the signed transaction), which is
///   the check the socket path makes with its own `ensure_object_ref`. A
///   double-encoded element — a JSON string where the object belongs — is a
///   round trip and a `21_501` away otherwise.
///
/// Nothing is dropped and nothing is truncated: an oversized or malformed batch
/// is refused whole, so a caller can retry or rebuild it without wondering which
/// prefix went out.
pub fn send_tx_batch_form_fields(
    tx_types_json: &str,
    tx_infos_json: &str,
) -> Result<Vec<(&'static str, String)>> {
    let _tx_types = parsed_json_array("tx_types", tx_types_json)?;
    // `tx_infos` is the transaction list; `tx_types` is its parallel type codes,
    // so the transaction count is the one that defines the batch size.
    let tx_infos = parsed_json_array("tx_infos", tx_infos_json)?;
    if tx_infos.is_empty() {
        return Err(ApiError::Validation(
            "send_tx_batch requires at least one tx: tx_infos is an empty array".to_string(),
        ));
    }
    if tx_infos.len() > MAX_BATCH_TXS {
        return Err(ApiError::Validation(format!(
            "send_tx_batch accepts at most {MAX_BATCH_TXS} txs per call, got {}; nothing was sent",
            tx_infos.len()
        )));
    }
    for (index, info) in tx_infos.iter().enumerate() {
        if !info.is_object() {
            return Err(ApiError::Validation(format!(
                "tx_infos[{index}] must be a JSON object (the signed transaction), not {}; a \
                 pre-encoded string element has to be parsed before submission",
                json_kind(info)
            )));
        }
    }
    Ok(vec![
        ("tx_types", tx_types_json.to_string()),
        ("tx_infos", tx_infos_json.to_string()),
    ])
}

/// Decode one `sendTxBatch` form field, which must be a JSON-encoded array.
fn parsed_json_array(name: &'static str, value: &str) -> Result<Vec<Value>> {
    match serde_json::from_str::<Value>(value) {
        Ok(Value::Array(items)) => Ok(items),
        Ok(_) => Err(ApiError::Validation(format!(
            "{name} must be a JSON-encoded array"
        ))),
        Err(e) => Err(ApiError::Validation(format!(
            "{name} is not valid JSON-encoded array: {e}"
        ))),
    }
}

/// The JSON type of `value`, for an error message that says what arrived instead
/// of what was expected.
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a JSON string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

impl LighterClient {
    /// Submit a batch of already-signed transactions in one round trip.
    ///
    /// Each element is `(tx_type_code, signed_tx_json)` — the same JSON that
    /// [`to_tx_json`](crate::tx::TxInfo::to_tx_json) produces for a single
    /// `sendTx` submission (PascalCase fields with `Sig` filled in). A non-200
    /// `code` in the response is returned as [`ApiError::Api`], matching
    /// `send_tx`.
    ///
    /// An empty batch, one larger than [`MAX_BATCH_TXS`], or one whose element is
    /// not a JSON object is refused locally as [`ApiError::Validation`] before any
    /// byte is written — see [`send_tx_batch_form_fields`].
    ///
    /// OpenAPI: `POST /api/v1/sendTxBatch` (`ReqSendTxBatch` form body).
    pub async fn send_tx_batch(&self, txs: Vec<(u8, Value)>) -> Result<RespSendTxBatch> {
        let (tx_types, tx_infos) = encode_send_tx_batch(&txs)?;
        self.send_tx_batch_raw(&tx_types, &tx_infos).await
    }

    /// Low-level `sendTxBatch`: submit the two pre-encoded JSON strings.
    ///
    /// Use this when the caller has already encoded `tx_types` / `tx_infos`.
    /// Prefer [`send_tx_batch`](Self::send_tx_batch).
    ///
    /// Pre-encoding skips no guard: the empty batch, the [`MAX_BATCH_TXS`] cap and
    /// the per-element object check are all applied to the decoded payloads
    /// ([`send_tx_batch_form_fields`]), so a hand-built body cannot reach the venue
    /// with something this crate would have refused for a typed one.
    pub async fn send_tx_batch_raw(
        &self,
        tx_types_json: &str,
        tx_infos_json: &str,
    ) -> Result<RespSendTxBatch> {
        let fields = send_tx_batch_form_fields(tx_types_json, tx_infos_json)?;
        let response = self
            .client
            .post(format!("{}/api/v1/sendTxBatch", self.base_url))
            .form(&fields)
            .send_guarded()
            .await?
            .json::<Value>()
            .await?;

        // A body `code` is the venue answering: a non-200 one is a refusal, whether it
        // arrives as a number or a quoted string. Absence is **not** a refusal — the
        // previous `unwrap_or(0)` turned every ack without a code into
        // `Lighter error (code 0)`, which `session` reads as "rejected, safe to
        // resubmit". `send_guarded` has already turned every non-2xx into an error, so a
        // codeless body here is an acknowledgement and is decoded as one.
        if let Some(code) = crate::venue_code_of(&response).filter(|code| *code != 200) {
            let message = response["message"].as_str().unwrap_or("unknown error");
            return Err(ApiError::Api(crate::venue_error_message(code, message)));
        }
        serde_json::from_value(response).map_err(ApiError::Json)
    }
}
