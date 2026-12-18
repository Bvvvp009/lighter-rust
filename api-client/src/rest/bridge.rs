//! Bridge / deposit / withdrawal REST wrappers: withdrawal delay, supported
//! deposit networks, latest deposit, fast-bridge limits, fast-withdraw limits,
//! fast withdrawal submission and intent-address creation.

use crate::SendGuarded;
use crate::{ApiError, LighterClient, Result, ResultCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/withdrawalDelay
// ─────────────────────────────────────────────────────────────────────────

/// Withdrawal delay.
///
/// OpenAPI: `RespWithdrawalDelay`. This is one of the few Lighter responses with
/// no `code`/`message` envelope — the body is literally `{"seconds": 86400}`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespWithdrawalDelay {
    #[serde(default)]
    pub seconds: i64,
}

impl LighterClient {
    /// Fetch the withdrawal delay in seconds.
    ///
    /// OpenAPI: `GET /api/v1/withdrawalDelay`.
    pub async fn get_withdrawal_delay(&self) -> Result<RespWithdrawalDelay> {
        let url = format!("{}/api/v1/withdrawalDelay", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/deposit/networks
// ─────────────────────────────────────────────────────────────────────────

/// A chain the deposit bridge supports.
///
/// OpenAPI: `BridgeSupportedNetwork` (`name`, `chain_id`, `explorer`).
/// `chain_id` is a **string** in the spec (EVM chain ids do not fit its int
/// formats consistently), so it is kept as a string.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeSupportedNetwork {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub chain_id: String,
    #[serde(default)]
    pub explorer: String,
}

/// Chains supported by the deposit bridge.
///
/// OpenAPI: `BridgeSupportedNetworks` (`code`, `message`, `networks`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeSupportedNetworks {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub networks: Vec<BridgeSupportedNetwork>,
}

impl LighterClient {
    /// List the chains the deposit bridge supports.
    ///
    /// OpenAPI: `GET /api/v1/deposit/networks`.
    pub async fn get_deposit_networks(&self) -> Result<BridgeSupportedNetworks> {
        let url = format!("{}/api/v1/deposit/networks", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        if v.is_array() {
            let networks = Self::parse_list_or_wrapper(v, "networks")?;
            return Ok(BridgeSupportedNetworks {
                code: None,
                message: None,
                networks,
            });
        }
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/deposit/latest
// ─────────────────────────────────────────────────────────────────────────

/// The most recent deposit for an L1 address.
///
/// OpenAPI: `Deposit`. Every field is required in the spec, and the tx hashes /
/// `intent_address` / `description` can be empty strings, so they default to
/// `""` rather than `Option`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Deposit {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    /// Deposit route (e.g. the bridge or CCTP source).
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_chain_id: String,
    #[serde(default)]
    pub fast_bridge_tx_hash: String,
    #[serde(default)]
    pub batch_claim_tx_hash: String,
    #[serde(default)]
    pub cctp_burn_tx_hash: String,
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub intent_address: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub is_external_deposit: bool,
    #[serde(default)]
    pub is_next_bridge_fast: bool,
}

/// Query string for `GET /api/v1/deposit/latest`.
pub fn deposit_latest_query(l1_address: &str) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("l1_address", l1_address);
    q.to_query()
}

impl LighterClient {
    /// Fetch the most recent deposit for an L1 address.
    ///
    /// OpenAPI: `GET /api/v1/deposit/latest?l1_address=..`.
    pub async fn get_latest_deposit(&self, l1_address: &str) -> Result<Deposit> {
        let url = format!(
            "{}/api/v1/deposit/latest?{}",
            self.base_url,
            deposit_latest_query(l1_address)
        );
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/fastbridge/info
// ─────────────────────────────────────────────────────────────────────────

/// Fast-bridge limits.
///
/// OpenAPI: `RespGetFastBridgeInfo` (`code`, `message`, `fast_bridge_limit`).
/// The limit is a decimal **string**.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespGetFastBridgeInfo {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub fast_bridge_limit: String,
}

impl LighterClient {
    /// Fetch the fast-bridge limit.
    ///
    /// OpenAPI: `GET /api/v1/fastbridge/info`.
    pub async fn get_fast_bridge_info(&self) -> Result<RespGetFastBridgeInfo> {
        let url = format!("{}/api/v1/fastbridge/info", self.base_url);
        let v: Value = self.client.get(&url).send_guarded().await?.json().await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// GET /api/v1/fastwithdraw/info
// ─────────────────────────────────────────────────────────────────────────

/// Fast-withdraw limits for an account.
///
/// OpenAPI: `RespGetFastwithdrawalInfo` (`code`, `message`, `to_account_index`,
/// `withdraw_limit`, `max_withdrawal_amount`); both limits are decimal strings.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespGetFastwithdrawalInfo {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub to_account_index: i64,
    #[serde(default)]
    pub withdraw_limit: String,
    #[serde(default)]
    pub max_withdrawal_amount: String,
}

/// Query string for `GET /api/v1/fastwithdraw/info` (auth token excluded).
pub fn fastwithdraw_info_query(account_index: i64) -> String {
    let mut q = crate::rest::QueryString::new();
    q.push("account_index", account_index);
    q.to_query()
}

impl LighterClient {
    /// Fetch fast-withdraw limits for an account.
    ///
    /// OpenAPI: `GET /api/v1/fastwithdraw/info?account_index=..`.
    pub async fn get_fast_withdraw_info(
        &self,
        account_index: i64,
        authorization: Option<&str>,
    ) -> Result<RespGetFastwithdrawalInfo> {
        let query = fastwithdraw_info_query(account_index);
        let path = format!("/api/v1/fastwithdraw/info?{}", query);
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
// POST /api/v1/fastwithdraw
// ─────────────────────────────────────────────────────────────────────────

/// Form body for `POST /api/v1/fastwithdraw`.
///
/// OpenAPI: `fastwithdraw` takes `tx_info` (the signed fast-withdraw payload as
/// the venue serialises it) and `to_address`, with the auth token in the
/// `authorization` header. Only `ResultCode` comes back — the withdrawal's
/// progress is read from `GET /api/v1/withdraw/history`.
pub fn fastwithdraw_form(tx_info: &str, to_address: &str) -> Vec<(&'static str, String)> {
    vec![
        ("tx_info", tx_info.to_string()),
        ("to_address", to_address.to_string()),
    ]
}

impl LighterClient {
    /// Submit a **pre-signed** fast withdrawal.
    ///
    /// The SDK does not build `tx_info` for you: the payload must be produced by
    /// the signer that owns the withdrawal, and signing it here would hide which
    /// key authorised a transfer. Build it, then hand the serialised string to
    /// this method.
    ///
    /// OpenAPI: `POST /api/v1/fastwithdraw` (form body, auth header).
    pub async fn fast_withdraw(
        &self,
        tx_info: &str,
        to_address: &str,
        authorization: Option<&str>,
    ) -> Result<ResultCode> {
        if tx_info.trim().is_empty() {
            return Err(ApiError::Validation(
                "fast_withdraw needs a signed tx_info payload".to_string(),
            ));
        }
        if to_address.trim().is_empty() {
            return Err(ApiError::Validation(
                "fast_withdraw needs a destination address".to_string(),
            ));
        }
        let form = fastwithdraw_form(tx_info, to_address);
        let v: Value = self
            .authed_post_opt("/api/v1/fastwithdraw", authorization)?
            .form(&form)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

// ─────────────────────────────────────────────────────────────────────────
// POST /api/v1/createIntentAddress
// ─────────────────────────────────────────────────────────────────────────

/// Response of `POST /api/v1/createIntentAddress`.
///
/// OpenAPI: `CreateIntentAddressResp` (`code`, `message`, `intent_address`). The
/// address is deterministic for a given `(chain_id, from_addr, amount,
/// is_external_deposit)` tuple, so the same call is idempotent.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreateIntentAddressResp {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub intent_address: String,
}

/// Form body for `POST /api/v1/createIntentAddress` (auth token excluded).
pub fn create_intent_address_form(
    chain_id: i64,
    from_addr: &str,
    amount: &str,
    is_external_deposit: bool,
) -> Vec<(&'static str, String)> {
    vec![
        ("chain_id", chain_id.to_string()),
        ("from_addr", from_addr.to_string()),
        ("amount", amount.to_string()),
        ("is_external_deposit", is_external_deposit.to_string()),
    ]
}

impl LighterClient {
    /// Derive the intent address a deposit should be sent to.
    ///
    /// `amount` is a decimal string in the chain's base units; `chain_id` is the
    /// **L1** chain id (1 for Ethereum mainnet), not Lighter's L2 signing chain
    /// id — mixing the two silently produces an address nobody controls.
    ///
    /// OpenAPI: `POST /api/v1/createIntentAddress` (form body).
    pub async fn create_intent_address(
        &self,
        chain_id: i64,
        from_addr: &str,
        amount: &str,
        is_external_deposit: bool,
    ) -> Result<CreateIntentAddressResp> {
        let form = create_intent_address_form(chain_id, from_addr, amount, is_external_deposit);
        let v: Value = self
            .client
            .post(format!("{}/api/v1/createIntentAddress", self.base_url))
            .form(&form)
            .send_guarded()
            .await?
            .json()
            .await?;
        serde_json::from_value(v).map_err(ApiError::Json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fastwithdraw_form_carries_only_the_two_required_fields() {
        let form = fastwithdraw_form("0xdeadbeef", "0xabc");
        assert_eq!(
            form,
            vec![
                ("tx_info", "0xdeadbeef".to_string()),
                ("to_address", "0xabc".to_string())
            ]
        );
    }

    #[test]
    fn create_intent_address_form_uses_the_l1_chain_id() {
        let form = create_intent_address_form(1, "0xfrom", "1000000", true);
        assert_eq!(
            form,
            vec![
                ("chain_id", "1".to_string()),
                ("from_addr", "0xfrom".to_string()),
                ("amount", "1000000".to_string()),
                ("is_external_deposit", "true".to_string())
            ]
        );
    }

    #[test]
    fn intent_address_response_parses_the_venue_envelope() {
        let parsed: CreateIntentAddressResp = serde_json::from_value(serde_json::json!({
            "code": 200,
            "message": "",
            "intent_address": "0x1234"
        }))
        .expect("parses");
        assert_eq!(parsed.code, Some(200));
        assert_eq!(parsed.intent_address, "0x1234");
    }
}
