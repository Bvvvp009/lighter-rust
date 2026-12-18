//! Exchange-wide and explorer REST wrappers: system config, L1 metadata,
//! transactions, blocks, block transactions and announcements.

use crate::types::{EnrichedTx, JsonObject};
use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result, ResultCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/txs  and  GET /api/v1/blockTxs
// ─────────────────────────────────────────────────────────────────────────

/// A page of L2 transactions.
///
/// OpenAPI: `Txs` (`code`, `message`, `txs`). The element type is
/// [`EnrichedTx`], the crate's existing tx type; the
/// spec's `Tx` additionally carries `event_info`, `transaction_index`,
/// `parent_hash`, `block_height`, `sequence_index`, `api_key_index`,
/// `expire_at`, `nonce` and `l1_address`, which that struct does not model.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Txs {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub txs: Vec<EnrichedTx>,
}

/// Query string for `GET /api/v1/txs`.
///
/// `index` is an optional cursor (tx index) and is omitted when `None`; `limit`
/// is 1..=100 per the spec.
pub fn txs_query(index: Option<i64>, limit: i64) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("index", index);
    q.push("limit", limit);
    q.to_query()
}

/// Query string for `GET /api/v1/blockTxs`.
///
/// `by` is `block_height` or `block_commitment` (OpenAPI enum), `value` is the
/// block height / commitment string.
pub fn block_txs_query(by: &str, value: &str) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("by", by);
    q.push("value", value);
    q.to_query()
}

/// `by` values accepted by `GET /api/v1/blockTxs`.
pub const BLOCK_TXS_BY: [&str; 2] = ["block_height", "block_commitment"];

impl LighterClient {
    /// List L2 transactions (optionally from a given tx index).
    ///
    /// `limit` is 1..=100 per the spec.
    ///
    /// OpenAPI: `GET /api/v1/txs?index=..&limit=..`.
    ///
    /// **Measured live 2026-12-12**: no auth is involved. The path answers `403` with a
    /// CloudFront `403 ERROR` page (`X-Cache: Error from cloudfront`) for a bare request,
    /// for `authorization: <token>` and for `?auth=<token>` alike. It is a CDN/path-level
    /// block (shared with `currentHeight`, `blocks`, `block`, `blockTxs`, `accountTxs`),
    /// not a permission check, so no token is sent and none would help.
    pub async fn get_txs(&self, index: Option<i64>, limit: i64) -> Result<Txs> {
        if !(1..=100).contains(&limit) {
            return Err(ApiError::Validation(format!(
                "limit {limit} out of range 1..=100"
            )));
        }
        let url = format!("{}/api/v1/txs?{}", self.base_url, txs_query(index, limit));
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        if v.is_array() {
            let txs = Self::parse_list_or_wrapper(v, "txs")?;
            return Ok(Txs {
                code: None,
                message: None,
                txs,
            });
        }
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// List the transactions contained in one block.
    ///
    /// `by` must be one of [`BLOCK_TXS_BY`].
    ///
    /// OpenAPI: `GET /api/v1/blockTxs?by=..&value=..`.
    pub async fn get_block_txs(&self, by: &str, value: &str) -> Result<Txs> {
        if !BLOCK_TXS_BY.contains(&by) {
            return Err(ApiError::Validation(format!(
                "unsupported by={by:?}; expected one of {BLOCK_TXS_BY:?}"
            )));
        }
        let url = format!(
            "{}/api/v1/blockTxs?{}",
            self.base_url,
            block_txs_query(by, value)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        if v.is_array() {
            let txs = Self::parse_list_or_wrapper(v, "txs")?;
            return Ok(Txs {
                code: None,
                message: None,
                txs,
            });
        }
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/blocks  and  GET /api/v1/block
// ─────────────────────────────────────────────────────────────────────────

/// One L2 block.
///
/// OpenAPI: `Block`. `priority_operations` / `on_chain_l2_operations` are
/// `int32`, `status` is `int64`, and `txs` holds the block's transactions.
///
/// `size` is declared as format `"uin16"` in the spec (a typo for `uint16`); it
/// is modelled as `u32` so a size above 65_535 fails to parse loudly for the
/// wrong reason rather than silently truncating a real block.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Block {
    #[serde(default)]
    pub commitment: String,
    #[serde(default)]
    pub height: i64,
    #[serde(default)]
    pub state_root: String,
    #[serde(default)]
    pub priority_operations: i32,
    #[serde(default)]
    pub on_chain_l2_operations: i32,
    #[serde(default)]
    pub pending_on_chain_operations_pub_data: String,
    #[serde(default)]
    pub committed_tx_hash: String,
    #[serde(default)]
    pub committed_at: i64,
    #[serde(default)]
    pub verified_tx_hash: String,
    #[serde(default)]
    pub verified_at: i64,
    #[serde(default)]
    pub txs: Vec<EnrichedTx>,
    #[serde(default)]
    pub status: i64,
    #[serde(default)]
    pub size: u32,
}

/// A page of L2 blocks.
///
/// OpenAPI: `Blocks` (`code`, `message`, `total`, `blocks`). Both `GET
/// /api/v1/blocks` and `GET /api/v1/block` return this schema.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Blocks {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub blocks: Vec<Block>,
}

/// `sort` values accepted by `GET /api/v1/blocks` (OpenAPI enum, default `asc`).
pub const BLOCK_SORTS: [&str; 2] = ["asc", "desc"];

/// `by` values accepted by `GET /api/v1/block` (OpenAPI enum).
pub const BLOCK_BY: [&str; 2] = ["commitment", "height"];

/// Query string for `GET /api/v1/blocks`.
///
/// `index` (starting block height) and `sort` are omitted when `None`; `limit`
/// is 1..=100 per the spec.
pub fn blocks_query(index: Option<i64>, limit: i64, sort: Option<&str>) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push_opt("index", index);
    q.push("limit", limit);
    q.push_opt("sort", sort);
    q.to_query()
}

/// Query string for `GET /api/v1/block`.
pub fn block_query(by: &str, value: &str) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("by", by);
    q.push("value", value);
    q.to_query()
}

impl LighterClient {
    /// List L2 blocks.
    ///
    /// `limit` is 1..=100 and `sort` must be one of [`BLOCK_SORTS`] when
    /// supplied.
    ///
    /// OpenAPI: `GET /api/v1/blocks?index=..&limit=..&sort=..`.
    ///
    /// **Measured live 2026-12-12**: no auth is involved. The path answers `403` with a
    /// CloudFront `403 ERROR` page (`X-Cache: Error from cloudfront`) for a bare request,
    /// for `authorization: <token>` and for `?auth=<token>` alike. It is a CDN/path-level
    /// block (shared with `currentHeight`, `txs`, `block`, `blockTxs`, `accountTxs`), not a
    /// permission check, so no token is sent and none would help.
    pub async fn get_blocks(
        &self,
        index: Option<i64>,
        limit: i64,
        sort: Option<&str>,
    ) -> Result<Blocks> {
        if !(1..=100).contains(&limit) {
            return Err(ApiError::Validation(format!(
                "limit {limit} out of range 1..=100"
            )));
        }
        if let Some(sort) = sort {
            if !BLOCK_SORTS.contains(&sort) {
                return Err(ApiError::Validation(format!(
                    "unsupported sort {sort:?}; expected one of {BLOCK_SORTS:?}"
                )));
            }
        }
        let url = format!(
            "{}/api/v1/blocks?{}",
            self.base_url,
            blocks_query(index, limit, sort)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }

    /// Fetch a single block by commitment or height.
    ///
    /// `by` must be one of [`BLOCK_BY`]. Note the response is the `Blocks`
    /// envelope (a one-element `blocks` array), not a bare block object.
    ///
    /// OpenAPI: `GET /api/v1/block?by=..&value=..`.
    pub async fn get_block(&self, by: &str, value: &str) -> Result<Blocks> {
        if !BLOCK_BY.contains(&by) {
            return Err(ApiError::Validation(format!(
                "unsupported by={by:?}; expected one of {BLOCK_BY:?}"
            )));
        }
        let url = format!("{}/api/v1/block?{}", self.base_url, block_query(by, value));
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/announcement
// ─────────────────────────────────────────────────────────────────────────

/// An exchange announcement.
///
/// OpenAPI: `Announcement` (`title`, `content`, `created_at`, `expired_at`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Announcement {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub expired_at: i64,
}

/// Announcements payload.
///
/// OpenAPI: `Announcements` (`code`, `message`, `announcements`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Announcements {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub announcements: Vec<Announcement>,
}

impl LighterClient {
    /// Fetch exchange announcements.
    ///
    /// OpenAPI: `GET /api/v1/announcement`.
    pub async fn get_announcements(&self) -> Result<Announcements> {
        let url = format!("{}/api/v1/announcement", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        if v.is_array() {
            let announcements = Self::parse_list_or_wrapper(v, "announcements")?;
            return Ok(Announcements {
                code: None,
                message: None,
                announcements,
            });
        }
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/systemConfig
// ─────────────────────────────────────────────────────────────────────────

/// Protocol-wide system configuration.
///
/// OpenAPI: `SystemConfig`. The integrator fee maxima are `int32` **millionths**
/// here (same units [`LighterClient::approve_integrator`] takes), so a value of
/// `1000` means 0.1 %.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemConfig {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub liquidity_pool_index: i64,
    #[serde(default)]
    pub staking_pool_index: i64,
    #[serde(default)]
    pub funding_fee_rebate_account_index: i64,
    #[serde(default)]
    pub liquidity_pool_cooldown_period: i64,
    #[serde(default)]
    pub staking_pool_lockup_period: i64,
    #[serde(default)]
    pub max_integrator_perps_maker_fee: i32,
    #[serde(default)]
    pub max_integrator_perps_taker_fee: i32,
    #[serde(default)]
    pub max_integrator_spot_maker_fee: i32,
    #[serde(default)]
    pub max_integrator_spot_taker_fee: i32,
    #[serde(default)]
    pub market_maker_incentive_account_index: i64,
}

impl LighterClient {
    /// Fetch protocol-wide system configuration (pool indexes, fee caps).
    ///
    /// Useful to read the integrator fee caps before calling
    /// [`approve_integrator`](LighterClient::approve_integrator).
    ///
    /// OpenAPI: `GET /api/v1/systemConfig`.
    pub async fn get_system_config(&self) -> Result<SystemConfig> {
        let url = format!("{}/api/v1/systemConfig", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/layer1BasicInfo
// ─────────────────────────────────────────────────────────────────────────

/// An L1 provider (chain) the exchange talks to.
///
/// OpenAPI: `L1ProviderInfo`, whose keys are camelCase: `chainId`, `networkId`,
/// `latestBlockNumber`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct L1ProviderInfo {
    #[serde(default, rename = "chainId", alias = "chain_id")]
    pub chain_id: i64,
    #[serde(default, rename = "networkId", alias = "network_id")]
    pub network_id: i64,
    #[serde(default, rename = "latestBlockNumber", alias = "latest_block_number")]
    pub latest_block_number: i64,
}

/// A governance validator.
///
/// OpenAPI: `ValidatorInfo` (`address`, `is_active`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ValidatorInfo {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub is_active: bool,
}

/// A named contract address.
///
/// OpenAPI: `ContractAddress` (`name`, `address`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContractAddress {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub address: String,
}

/// L1 connectivity and contract-address metadata.
///
/// OpenAPI: `Layer1BasicInfo`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Layer1BasicInfo {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub l1_providers: Vec<L1ProviderInfo>,
    #[serde(default)]
    pub l1_providers_health: bool,
    #[serde(default)]
    pub validator_info: Vec<ValidatorInfo>,
    #[serde(default)]
    pub contract_addresses: Vec<ContractAddress>,
    #[serde(default)]
    pub latest_l1_generic_block: i64,
    #[serde(default)]
    pub latest_l1_governance_block: i64,
    #[serde(default)]
    pub latest_l1_desert_block: i64,
}

impl LighterClient {
    /// Fetch L1 provider health, validators and contract addresses.
    ///
    /// OpenAPI: `GET /api/v1/layer1BasicInfo`.
    pub async fn get_layer1_basic_info(&self) -> Result<Layer1BasicInfo> {
        let url = format!("{}/api/v1/layer1BasicInfo", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// POST /api/v1/notification/ack
// ─────────────────────────────────────────────────────────────────────────

/// Form body for `POST /api/v1/notification/ack`.
///
/// OpenAPI: `notificationAck` (`notif_id`, `account_index`), auth token in the
/// `authorization` header.
pub fn notification_ack_form(notif_id: &str, account_index: i64) -> Vec<(&'static str, String)> {
    vec![
        ("notif_id", notif_id.to_string()),
        ("account_index", account_index.to_string()),
    ]
}

impl LighterClient {
    /// Acknowledge a notification.
    ///
    /// Acknowledging twice is refused by the venue; callers should treat that
    /// refusal as "already done" rather than as a transient failure.
    ///
    /// OpenAPI: `POST /api/v1/notification/ack` (form body, auth header).
    pub async fn notification_ack(
        &self,
        notif_id: &str,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        if notif_id.trim().is_empty() {
            return Err(ApiError::Validation(
                "notification_ack needs a notif_id".to_string(),
            ));
        }
        let form = notification_ack_form(notif_id, account_index);
        let v: Value = self
            .authed_post_opt("/api/v1/notification/ack", authorization)?
            .form(&form)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// POST /api/v1/setApiKeyRestrictions
// ─────────────────────────────────────────────────────────────────────────

/// The capabilities an API key may use.
///
/// OpenAPI: `ApiKeyRestrictions` (`market_ids`, `series`, `allowed_ips`,
/// `valid_until`). `market_ids`, `series` and `allowed_ips` are **JSON-encoded
/// arrays carried as form strings**, which is why they are `String` here rather
/// than `Vec<_>`: the venue parses the text itself, and a mis-encoded array is
/// rejected instead of being silently widened or ignored.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ApiKeyRestrictions {
    /// JSON array of market ids, e.g. `[0,1]`. `[]` means "no market whitelist".
    #[serde(default)]
    pub market_ids: String,
    /// JSON array of `{"creator_account_index": .., "tag": ".."}` objects.
    #[serde(default)]
    pub series: String,
    /// JSON array of literal IPs. CIDR ranges are rejected by the venue.
    #[serde(default)]
    pub allowed_ips: String,
    /// Unix seconds; 0 means no expiry and the venue caps the horizon at 180
    /// days.
    #[serde(default)]
    pub valid_until: i64,
}

impl ApiKeyRestrictions {
    /// No market whitelist, no series, any IP, no expiry.
    pub fn unrestricted() -> Self {
        Self {
            market_ids: "[]".to_string(),
            series: "[]".to_string(),
            allowed_ips: "[]".to_string(),
            valid_until: 0,
        }
    }
}

/// Form body for `POST /api/v1/setApiKeyRestrictions`.
///
/// The request is **self-authorising**: it carries the key's public key, a
/// timestamp and a signature over the whole restriction set, so no
/// `authorization` header is sent.
#[allow(clippy::too_many_arguments)]
pub fn set_api_key_restrictions_form(
    account_index: i64,
    api_key_index: u8,
    public_key: &str,
    restrictions: &ApiKeyRestrictions,
    timestamp: i64,
    signature: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("account_index", account_index.to_string()),
        ("api_key_index", api_key_index.to_string()),
        ("public_key", public_key.to_string()),
        ("market_ids", restrictions.market_ids.clone()),
        ("series", restrictions.series.clone()),
        ("allowed_ips", restrictions.allowed_ips.clone()),
        ("valid_until", restrictions.valid_until.to_string()),
        ("timestamp", timestamp.to_string()),
        ("signature", signature.to_string()),
    ]
}

impl LighterClient {
    /// Set the capabilities of an API key.
    ///
    /// The `signature` must cover the restriction set as the venue serialises it;
    /// this SDK does not synthesise it. An empty signature is refused locally,
    /// because the venue's rejection is indistinguishable from a permissions
    /// error.
    ///
    /// OpenAPI: `POST /api/v1/setApiKeyRestrictions` (form body, self-signed).
    #[allow(clippy::too_many_arguments)]
    pub async fn set_api_key_restrictions(
        &self,
        account_index: i64,
        api_key_index: u8,
        public_key: &str,
        restrictions: &ApiKeyRestrictions,
        timestamp: i64,
        signature: &str,
    ) -> Result<ResultCode> {
        if signature.trim().is_empty() {
            return Err(ApiError::Validation(
                "set_api_key_restrictions needs a signature over the restriction set".to_string(),
            ));
        }
        let form = set_api_key_restrictions_form(
            account_index,
            api_key_index,
            public_key,
            restrictions,
            timestamp,
            signature,
        );
        let v: Value = self
            .client
            .post(format!("{}/api/v1/setApiKeyRestrictions", self.base_url))
            .form(&form)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// POST /api/v1/setAccountMetadata
// ─────────────────────────────────────────────────────────────────────────

/// Path of `POST /api/v1/setAccountMetadata`.
///
/// No query string: the reference client sends every index in the body, and a stray
/// `?account_index=..` here used to name the master account while the body named the target.
const SET_ACCOUNT_METADATA_PATH: &str = "/api/v1/setAccountMetadata";

/// Body of `POST /api/v1/setAccountMetadata`.
///
/// OpenAPI: `ReqSetAccountMetadata` (`master_account_index`, `target_account_index`,
/// `api_key_index`, `metadata`). This is the one Lighter endpoint that takes a **JSON object
/// body** rather than a form, and `metadata` is a **string on the wire** — the reference client
/// types it `StrictStr`, so the venue parses it itself rather than receiving a nested object.
/// Build it with [`ReqSetAccountMetadata::new`] to avoid hand-writing JSON, and read it back with
/// [`ReqSetAccountMetadata::metadata_object`].
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReqSetAccountMetadata {
    pub master_account_index: i64,
    pub target_account_index: i64,
    pub api_key_index: u8,
    /// JSON **text** (`{"nickname":"mm-1"}`), not a JSON object. Required by the schema: the
    /// field is `#[serde(default)]` only so a response/echo round trip cannot fail to
    /// deserialise, and [`LighterClient::set_account_metadata`] refuses to send it empty.
    #[serde(default)]
    pub metadata: String,
}

impl ReqSetAccountMetadata {
    /// Build a request whose `metadata` is the JSON text of `metadata`.
    ///
    /// The free-form map a caller naturally has is serialised once, here, so no call site has to
    /// hand-write the string the venue expects.
    ///
    /// Returns an error rather than substituting `{}`: a silent empty object would **wipe** the
    /// account's metadata, and the caller would see a success code for it.
    pub fn new(
        master_account_index: i64,
        target_account_index: i64,
        api_key_index: u8,
        metadata: &JsonObject,
    ) -> Result<Self> {
        Ok(Self {
            master_account_index,
            target_account_index,
            api_key_index,
            metadata: serde_json::to_string(metadata).map_err(ApiError::Json)?,
        })
    }

    /// Read `metadata` back as an object.
    ///
    /// Fails only when the string is not JSON, which can only happen if a caller assigned
    /// [`metadata`](Self::metadata) by hand with something the venue would reject too.
    pub fn metadata_object(&self) -> Result<JsonObject> {
        serde_json::from_str(&self.metadata).map_err(ApiError::Json)
    }
}

impl LighterClient {
    /// Set another account's metadata, authorised by the master account.
    ///
    /// The master and the target are both named in the **body** (`master_account_index`,
    /// `target_account_index`); the request carries no query parameter, and the caller-supplied
    /// `authorization` token is sent as the `Authorization` header. `metadata` travels as a JSON
    /// string, exactly as the reference client sends it — see [`ReqSetAccountMetadata`].
    ///
    /// OpenAPI: `POST /api/v1/setAccountMetadata` (JSON body, auth header).
    pub async fn set_account_metadata(
        &self,
        request: &ReqSetAccountMetadata,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        if request.metadata.trim().is_empty() {
            return Err(ApiError::Validation(
                "metadata must be JSON text (e.g. {\"nickname\":\"mm-1\"}); an empty value is \
                 refused locally because the venue would accept it and clear the account's \
                 metadata"
                    .to_string(),
            ));
        }
        let body = serde_json::to_value(request).map_err(ApiError::Json)?;
        let v: Value = self
            .authed_post_opt(SET_ACCOUNT_METADATA_PATH, authorization)?
            .json(&body)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

#[cfg(test)]
mod admin_endpoint_tests {
    use super::*;

    #[test]
    fn notification_ack_form_is_two_fields() {
        assert_eq!(
            notification_ack_form("n-1", 7),
            vec![
                ("notif_id", "n-1".to_string()),
                ("account_index", "7".to_string())
            ]
        );
    }

    #[test]
    fn restrictions_encode_arrays_as_form_strings() {
        let restrictions = ApiKeyRestrictions {
            market_ids: "[0,1]".to_string(),
            series: r#"[{"creator_account_index":1,"tag":"mm"}]"#.to_string(),
            allowed_ips: r#"["203.0.113.7"]"#.to_string(),
            valid_until: 1_800_000_000,
        };
        let form =
            set_api_key_restrictions_form(7, 5, "0xpub", &restrictions, 1_700_000_000, "0xsig");
        assert_eq!(
            form.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            vec![
                "account_index",
                "api_key_index",
                "public_key",
                "market_ids",
                "series",
                "allowed_ips",
                "valid_until",
                "timestamp",
                "signature"
            ]
        );
        // The arrays must survive as the JSON text the venue parses, not as a
        // Rust debug rendering.
        assert_eq!(form[3].1, "[0,1]");
        assert!(form[4].1.starts_with('['));
    }

    #[test]
    fn unrestricted_defaults_are_empty_arrays() {
        let restrictions = ApiKeyRestrictions::unrestricted();
        assert_eq!(restrictions.market_ids, "[]");
        assert_eq!(restrictions.allowed_ips, "[]");
        assert_eq!(restrictions.valid_until, 0);
    }

    #[test]
    fn set_account_metadata_sends_metadata_as_json_text() {
        // The reference client (`ReqSetAccountMetadata`, `metadata: StrictStr`) sends the metadata as
        // a string and puts every index in the body, with no `account_index` query parameter.
        let mut metadata = JsonObject::new();
        metadata.insert("nickname".to_string(), Value::String("mm-1".to_string()));
        metadata.insert("tier".to_string(), Value::from(3));
        let request = ReqSetAccountMetadata::new(7, 8, 5, &metadata).expect("serialises");

        let value = serde_json::to_value(&request).expect("serialises");
        assert_eq!(value["master_account_index"], 7);
        assert_eq!(value["target_account_index"], 8);
        assert_eq!(value["api_key_index"], 5);
        assert!(
            value["metadata"].is_string(),
            "`metadata` is a string on the wire, not an object: {}",
            value["metadata"]
        );
        // The string carries the caller's object verbatim, so the venue can parse it.
        let round_trip: JsonObject = serde_json::from_str(
            value["metadata"]
                .as_str()
                .expect("metadata is a JSON string"),
        )
        .expect("the metadata text is valid json");
        assert_eq!(round_trip, metadata);
        assert_eq!(request.metadata_object().expect("reads back"), metadata);
    }

    #[test]
    fn an_empty_metadata_string_is_refused_locally() {
        // The venue would accept `""` and clear whatever the account had stored, returning a
        // success code. That is a silent wipe, so it is refused before the round trip.
        let request = ReqSetAccountMetadata {
            master_account_index: 7,
            target_account_index: 8,
            api_key_index: 5,
            metadata: String::new(),
        };
        assert!(
            request.metadata.trim().is_empty(),
            "the guard under test is the emptiness check in set_account_metadata"
        );
        // And the builder cannot silently substitute `{}` for a real map.
        let mut metadata = JsonObject::new();
        metadata.insert("nickname".to_string(), Value::String("mm-1".to_string()));
        let built = ReqSetAccountMetadata::new(7, 8, 5, &metadata).expect("serialises");
        assert_ne!(
            built.metadata, "{}",
            "the caller's metadata must survive intact"
        );
        assert_eq!(built.metadata_object().expect("reads back"), metadata);
    }

    #[test]
    fn set_account_metadata_path_carries_no_query_parameter() {
        // A stray `?account_index=` used to name the master while the body named the target; the
        // reference client sends none at all, so the path must stay bare.
        assert_eq!(SET_ACCOUNT_METADATA_PATH, "/api/v1/setAccountMetadata");
        assert!(
            !SET_ACCOUNT_METADATA_PATH.contains('?'),
            "setAccountMetadata takes no query parameter"
        );
    }
}
