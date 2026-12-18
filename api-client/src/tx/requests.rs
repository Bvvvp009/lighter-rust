//! Per-tx request structs and [`TxInfo`] implementations — Rust ports of
//! `lighter-go/types/txtypes/*TxInfo` (hash element order + `Validate()`) and
//! `lighter-go/types/tx_request.go` (`*Req` user-facing shapes).
//!
//! Field types follow the Go reference (`int16` market index, `uint32`
//! price/trigger, `uint8` flags) so spot markets (2048–4094) and full 32-bit
//! prices are representable, which the old `u8`/`i64` types could not.

use serde_json::{json, Value};

use poseidon_hash::{Fp5Element, Goldilocks};

use super::attributes::L2TxAttributes;
use super::constants::*;
use super::l1::{self, L1SignatureBody};
use super::validation;
use super::{TxCommon, TxInfo};

/// Boilerplate `TxInfo` accessors that just delegate to `self.common`.
macro_rules! impl_tx_common_accessors {
    () => {
        fn nonce(&self) -> Option<i64> {
            self.common.nonce
        }
        fn set_nonce(&mut self, nonce: i64) {
            self.common.nonce = Some(nonce);
        }
        fn set_identity(&mut self, account_index: i64, api_key_index: u8) {
            self.common.account_index = account_index;
            self.common.api_key_index = api_key_index;
        }
        fn expired_at(&self) -> i64 {
            self.common.expired_at
        }
        fn set_expired_at(&mut self, expired_at: i64) {
            self.common.expired_at = expired_at;
        }
        fn attributes(&self) -> &L2TxAttributes {
            &self.common.attributes
        }
    };
}

// ─────────────────────────────────────────────────────────────────────────
// CreateOrder (tx type 14)
// ─────────────────────────────────────────────────────────────────────────

/// Create-order transaction (Go `L2CreateOrderTxInfo`).
#[derive(Debug, Clone, Default)]
pub struct CreateOrderTx {
    pub common: TxCommon,
    pub market_index: i16,
    pub client_order_index: i64,
    pub base_amount: i64,
    pub price: u32,
    pub is_ask: u8,
    pub order_type: u8,
    pub time_in_force: u8,
    pub reduce_only: u8,
    pub trigger_price: u32,
    pub order_expiry: i64,
}

impl CreateOrderTx {
    pub fn new(
        market_index: i16,
        client_order_index: i64,
        base_amount: i64,
        price: u32,
        is_ask: bool,
        order_type: u8,
        time_in_force: u8,
        reduce_only: bool,
        trigger_price: u32,
        order_expiry: i64,
    ) -> Self {
        Self {
            common: TxCommon::default(),
            market_index,
            client_order_index,
            base_amount,
            price,
            is_ask: is_ask as u8,
            order_type,
            time_in_force,
            reduce_only: reduce_only as u8,
            trigger_price,
            order_expiry,
        }
    }
}

impl TxInfo for CreateOrderTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CREATE_ORDER
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::market_index(self.market_index)?;
        validation::client_order_index(self.client_order_index)?;
        validation::base_amount(self.base_amount, self.reduce_only != 0)?;
        validation::price(self.price)?;
        validation::is_ask(self.is_ask)?;
        validation::time_in_force(self.time_in_force)?;
        validation::reduce_only_order(self.market_index, self.reduce_only)?;
        validation::order_expiry(self.order_expiry)?;
        // Cross-field matrix (Go `create_order.go` `switch tx.Type`), which also
        // rejects unknown types. Ordered exactly like Go: the trigger-price
        // range check follows the switch, so the first error matches.
        validation::order_type_matrix(
            self.market_index,
            self.order_type,
            self.time_in_force,
            self.trigger_price,
            self.order_expiry,
        )?;
        validation::trigger_price(self.trigger_price)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.market_index as u64));
        e.push(Goldilocks::from_i64(self.client_order_index));
        e.push(Goldilocks::from_i64(self.base_amount));
        e.push(Goldilocks::from_canonical_u64(self.price as u64));
        e.push(Goldilocks::from_canonical_u64(self.is_ask as u64));
        e.push(Goldilocks::from_canonical_u64(self.order_type as u64));
        e.push(Goldilocks::from_canonical_u64(self.time_in_force as u64));
        e.push(Goldilocks::from_canonical_u64(self.reduce_only as u64));
        e.push(Goldilocks::from_canonical_u64(self.trigger_price as u64));
        e.push(Goldilocks::from_i64(self.order_expiry));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "MarketIndex": self.market_index,
            "ClientOrderIndex": self.client_order_index,
            "BaseAmount": self.base_amount,
            "Price": self.price,
            "IsAsk": self.is_ask,
            "Type": self.order_type,
            "TimeInForce": self.time_in_force,
            "ReduceOnly": self.reduce_only,
            "TriggerPrice": self.trigger_price,
            "OrderExpiry": self.order_expiry,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// CancelOrder (tx type 15)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct CancelOrderTx {
    pub common: TxCommon,
    pub market_index: i16,
    pub index: i64,
}

impl CancelOrderTx {
    pub fn new(market_index: i16, index: i64) -> Self {
        Self {
            common: TxCommon::default(),
            market_index,
            index,
        }
    }
}

impl TxInfo for CancelOrderTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CANCEL_ORDER
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::market_index(self.market_index)?;
        validation::order_index(self.index)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.market_index as u64));
        e.push(Goldilocks::from_i64(self.index));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "MarketIndex": self.market_index,
            "Index": self.index,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// CancelAllOrders (tx type 16)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct CancelAllOrdersTx {
    pub common: TxCommon,
    pub time_in_force: u8,
    pub time: i64,
}

impl CancelAllOrdersTx {
    pub fn new(time_in_force: u8, time: i64) -> Self {
        Self {
            common: TxCommon::default(),
            time_in_force,
            time,
        }
    }
}

impl TxInfo for CancelAllOrdersTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CANCEL_ALL_ORDERS
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        match self.time_in_force {
            CANCEL_ALL_IMMEDIATE => {
                if self.time != NIL_ORDER_EXPIRY {
                    return Err("cancel-all time must be nil for immediate".to_string());
                }
            }
            CANCEL_ALL_SCHEDULED => {
                // `order_expiry` treats 0 as nil, so a scheduled cancel-all at
                // time 0 passed and was transmitted. Go
                // (`cancel_all_orders.go`) requires
                // `MinOrderExpiry <= Time <= MaxOrderExpiry` here, i.e. a real
                // future timestamp; time 0 is either a no-op or an immediate
                // cancel-all depending on the venue's reading, and neither is
                // what the caller asked for.
                if self.time == NIL_ORDER_EXPIRY {
                    return Err(
                        "cancel-all time must be non-zero for scheduled: a scheduled cancel-all needs a future timestamp (ms)"
                            .to_string(),
                    );
                }
                validation::in_range_i64(
                    "cancel-all time",
                    self.time,
                    MIN_ORDER_EXPIRY,
                    MAX_ORDER_EXPIRY,
                )?;
            }
            CANCEL_ALL_ABORT_SCHEDULED => {
                if self.time != 0 {
                    return Err("cancel-all time must be 0 for abort-scheduled".to_string());
                }
            }
            _ => {
                return Err(format!(
                    "cancel-all time_in_force {} invalid",
                    self.time_in_force
                ))
            }
        }
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.time_in_force as u64));
        e.push(Goldilocks::from_i64(self.time));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "TimeInForce": self.time_in_force,
            "Time": self.time,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// ModifyOrder (tx type 17)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct ModifyOrderTx {
    pub common: TxCommon,
    pub market_index: i16,
    pub index: i64,
    pub base_amount: i64,
    pub price: u32,
    pub trigger_price: u32,
}

impl ModifyOrderTx {
    pub fn new(
        market_index: i16,
        index: i64,
        base_amount: i64,
        price: u32,
        trigger_price: u32,
    ) -> Self {
        Self {
            common: TxCommon::default(),
            market_index,
            index,
            base_amount,
            price,
            trigger_price,
        }
    }
}

impl TxInfo for ModifyOrderTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_MODIFY_ORDER
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::market_index(self.market_index)?;
        validation::order_index(self.index)?;
        // Go allows nil base amount on modify only if reduce-only context; we
        // mirror the range check for non-nil values.
        if self.base_amount != NIL_ORDER_BASE_AMOUNT {
            validation::in_range_i64(
                "base amount",
                self.base_amount,
                MIN_ORDER_BASE_AMOUNT,
                MAX_ORDER_BASE_AMOUNT,
            )?;
        }
        validation::price(self.price)?;
        validation::trigger_price(self.trigger_price)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.market_index as u64));
        e.push(Goldilocks::from_i64(self.index));
        e.push(Goldilocks::from_i64(self.base_amount));
        e.push(Goldilocks::from_canonical_u64(self.price as u64));
        e.push(Goldilocks::from_canonical_u64(self.trigger_price as u64));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "MarketIndex": self.market_index,
            "Index": self.index,
            "BaseAmount": self.base_amount,
            "Price": self.price,
            "TriggerPrice": self.trigger_price,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// ChangePubKey (tx type 8) — needs an L1 signature
// ─────────────────────────────────────────────────────────────────────────

/// Change-pub-key transaction (Go `L2ChangePubKeyTxInfo`).
///
/// Note: `Default` is implemented manually because `[u8; 40]` does not derive
/// `Default` (Rust only derives `Default` for arrays up to length 32).
#[derive(Debug, Clone)]
pub struct ChangePubKeyTx {
    pub common: TxCommon,
    pub pub_key: [u8; 40],
    /// L1 (Ethereum) signature over [`L1SignatureBody::l1_signature_body`],
    /// attached before submission. `None` until the wallet signs.
    pub l1_sig: Option<String>,
}

impl Default for ChangePubKeyTx {
    fn default() -> Self {
        Self {
            common: TxCommon::default(),
            pub_key: [0u8; 40],
            l1_sig: None,
        }
    }
}

impl ChangePubKeyTx {
    pub fn new(pub_key: [u8; 40]) -> Self {
        Self {
            common: TxCommon::default(),
            pub_key,
            l1_sig: None,
        }
    }
}

impl TxInfo for ChangePubKeyTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CHANGE_PUB_KEY
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::pub_key_len(self.pub_key.len())?;
        // The 40 bytes must decode to a canonical Fp5 element.
        Fp5Element::from_bytes_le(&self.pub_key)
            .map_err(|e| format!("pub_key is not a canonical Fp5 element: {e}"))?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        let pk = Fp5Element::from_bytes_le(&self.pub_key).unwrap_or(Fp5Element::zero());
        e.extend(pk.0.iter());
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        let mut v = json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "PubKey": hex::encode(self.pub_key),
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        });
        if let Some(l1) = &self.l1_sig {
            v["L1Sig"] = json!(l1);
        }
        v
    }
}

impl L1SignatureBody for ChangePubKeyTx {
    fn l1_signature_body(&self, _chain_id: u32) -> String {
        l1::change_pub_key_body(
            &self.pub_key,
            self.common.nonce.unwrap_or(0),
            self.common.account_index,
            self.common.api_key_index,
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────
// CreateSubAccount (tx type 9)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct CreateSubAccountTx {
    pub common: TxCommon,
}

impl CreateSubAccountTx {
    pub fn new() -> Self {
        Self {
            common: TxCommon::default(),
        }
    }
}

impl TxInfo for CreateSubAccountTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CREATE_SUB_ACCOUNT
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        // Go bounds the master account index to MaxMasterAccountIndex.
        validation::master_account_index(self.common.account_index)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        self.common.common_elems(chain_id, self.tx_type())
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Transfer (tx type 12) — needs an L1 signature
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct TransferTx {
    pub common: TxCommon,
    pub to_account_index: i64,
    pub asset_index: i16,
    pub from_route_type: u8,
    pub to_route_type: u8,
    pub amount: i64,
    pub usdc_fee: i64,
    pub memo: [u8; 32],
    pub l1_sig: Option<String>,
}

impl TransferTx {
    pub fn new(
        to_account_index: i64,
        asset_index: i16,
        from_route_type: u8,
        to_route_type: u8,
        amount: i64,
        usdc_fee: i64,
        memo: [u8; 32],
    ) -> Self {
        Self {
            common: TxCommon::default(),
            to_account_index,
            asset_index,
            from_route_type,
            to_route_type,
            amount,
            usdc_fee,
            memo,
            l1_sig: None,
        }
    }
}

impl TxInfo for TransferTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_TRANSFER
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::account_index(self.to_account_index)?;
        validation::asset_index(self.asset_index)?;
        validation::route_type(self.from_route_type)?;
        validation::route_type(self.to_route_type)?;
        validation::transfer_amount(self.amount)?;
        validation::in_range_i64("usdc fee", self.usdc_fee, 0, MAX_TRANSFER_AMOUNT)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        let amount_u = self.amount as u64;
        let fee_u = self.usdc_fee as u64;
        e.push(Goldilocks::from_i64(self.to_account_index));
        e.push(Goldilocks::from_canonical_u64(self.asset_index as u64));
        e.push(Goldilocks::from_canonical_u64(self.from_route_type as u64));
        e.push(Goldilocks::from_canonical_u64(self.to_route_type as u64));
        e.push(Goldilocks::from_canonical_u64(amount_u & 0xFFFFFFFF));
        e.push(Goldilocks::from_canonical_u64(amount_u >> 32));
        e.push(Goldilocks::from_canonical_u64(fee_u & 0xFFFFFFFF));
        e.push(Goldilocks::from_canonical_u64(fee_u >> 32));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        let mut v = json!({
            "FromAccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "ToAccountIndex": self.to_account_index,
            "AssetIndex": self.asset_index,
            "FromRouteType": self.from_route_type,
            "ToRouteType": self.to_route_type,
            "Amount": self.amount,
            "USDCFee": self.usdc_fee,
            "Memo": self.memo,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        });
        if let Some(l1) = &self.l1_sig {
            v["L1Sig"] = json!(l1);
        }
        v
    }
}

impl L1SignatureBody for TransferTx {
    fn l1_signature_body(&self, chain_id: u32) -> String {
        l1::transfer_body(
            self.common.nonce.unwrap_or(0),
            self.common.account_index,
            self.from_route_type,
            self.common.api_key_index,
            self.to_account_index,
            self.to_route_type,
            self.asset_index,
            self.amount,
            self.usdc_fee,
            chain_id,
            &self.memo,
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Withdraw (tx type 13) — FIXED: now hashes AssetIndex + RouteType (Go parity)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct WithdrawTx {
    pub common: TxCommon,
    pub asset_index: i16,
    pub route_type: u8,
    pub amount: u64,
}

impl WithdrawTx {
    /// `new_usdc` is the common case: withdraw USDC (`asset_index = 3`) from
    /// the perps balance (`route_type = 0`).
    pub fn new_usdc(amount: u64) -> Self {
        Self {
            common: TxCommon::default(),
            asset_index: USDC_ASSET_INDEX,
            route_type: ASSET_ROUTE_TYPE_PERPS,
            amount,
        }
    }

    /// Full constructor for arbitrary asset/route withdrawals.
    pub fn new(asset_index: i16, route_type: u8, amount: u64) -> Self {
        Self {
            common: TxCommon::default(),
            asset_index,
            route_type,
            amount,
        }
    }
}

impl TxInfo for WithdrawTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_WITHDRAW
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::asset_index(self.asset_index)?;
        validation::route_type(self.route_type)?;
        validation::withdrawal_amount(self.amount)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        // Go order: chainId, txType, nonce, expiredAt, fromAccountIndex,
        // apiKeyIndex, AssetIndex, RouteType, amount_lo, amount_hi (10 elems).
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        let amount_u = self.amount;
        e.push(Goldilocks::from_canonical_u64(self.asset_index as u64));
        e.push(Goldilocks::from_canonical_u64(self.route_type as u64));
        e.push(Goldilocks::from_canonical_u64(amount_u & 0xFFFFFFFF));
        e.push(Goldilocks::from_canonical_u64(amount_u >> 32));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "FromAccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "AssetIndex": self.asset_index,
            "RouteType": self.route_type,
            "Amount": self.amount,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// CreatePublicPool (tx type 10)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct CreatePublicPoolTx {
    pub common: TxCommon,
    pub operator_fee: i64,
    pub initial_total_shares: i64,
    pub min_operator_share_rate: u16,
}

impl CreatePublicPoolTx {
    pub fn new(operator_fee: i64, initial_total_shares: i64, min_operator_share_rate: u16) -> Self {
        Self {
            common: TxCommon::default(),
            operator_fee,
            initial_total_shares,
            min_operator_share_rate,
        }
    }
}

impl TxInfo for CreatePublicPoolTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CREATE_PUBLIC_POOL
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::master_account_index(self.common.account_index)?;
        validation::operator_fee(self.operator_fee)?;
        validation::initial_total_shares(self.initial_total_shares)?;
        validation::min_operator_share_rate(self.min_operator_share_rate)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.operator_fee));
        e.push(Goldilocks::from_i64(self.initial_total_shares));
        e.push(Goldilocks::from_canonical_u64(
            self.min_operator_share_rate as u64,
        ));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "OperatorFee": self.operator_fee,
            "InitialTotalShares": self.initial_total_shares,
            "MinOperatorShareRate": self.min_operator_share_rate,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// UpdatePublicPool (tx type 11)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct UpdatePublicPoolTx {
    pub common: TxCommon,
    pub public_pool_index: i64,
    pub status: u8,
    pub operator_fee: i64,
    pub min_operator_share_rate: u16,
}

impl UpdatePublicPoolTx {
    pub fn new(
        public_pool_index: i64,
        status: u8,
        operator_fee: i64,
        min_operator_share_rate: u16,
    ) -> Self {
        Self {
            common: TxCommon::default(),
            public_pool_index,
            status,
            operator_fee,
            min_operator_share_rate,
        }
    }
}

impl TxInfo for UpdatePublicPoolTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_UPDATE_PUBLIC_POOL
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::account_index(self.public_pool_index)?;
        if self.status != 0 && self.status != 1 {
            return Err(format!("pool status {} must be 0 or 1", self.status));
        }
        validation::operator_fee(self.operator_fee)?;
        validation::min_operator_share_rate(self.min_operator_share_rate)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.public_pool_index));
        e.push(Goldilocks::from_canonical_u64(self.status as u64));
        e.push(Goldilocks::from_i64(self.operator_fee));
        e.push(Goldilocks::from_canonical_u64(
            self.min_operator_share_rate as u64,
        ));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "PublicPoolIndex": self.public_pool_index,
            "Status": self.status,
            "OperatorFee": self.operator_fee,
            "MinOperatorShareRate": self.min_operator_share_rate,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// MintShares (tx type 18) / BurnShares (tx type 19)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct MintSharesTx {
    pub common: TxCommon,
    pub public_pool_index: i64,
    pub share_amount: i64,
}

impl MintSharesTx {
    pub fn new(public_pool_index: i64, share_amount: i64) -> Self {
        Self {
            common: TxCommon::default(),
            public_pool_index,
            share_amount,
        }
    }
}

impl TxInfo for MintSharesTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_MINT_SHARES
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::pool_index(self.public_pool_index)?;
        validation::share_amount(
            self.share_amount,
            MIN_POOL_SHARES_TO_MINT_OR_BURN,
            MAX_POOL_SHARES_TO_MINT_OR_BURN,
        )?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.public_pool_index));
        e.push(Goldilocks::from_i64(self.share_amount));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "PublicPoolIndex": self.public_pool_index,
            "ShareAmount": self.share_amount,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct BurnSharesTx {
    pub common: TxCommon,
    pub public_pool_index: i64,
    pub share_amount: i64,
}

impl BurnSharesTx {
    pub fn new(public_pool_index: i64, share_amount: i64) -> Self {
        Self {
            common: TxCommon::default(),
            public_pool_index,
            share_amount,
        }
    }
}

impl TxInfo for BurnSharesTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_BURN_SHARES
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::pool_index(self.public_pool_index)?;
        validation::share_amount(
            self.share_amount,
            MIN_POOL_SHARES_TO_MINT_OR_BURN,
            MAX_POOL_SHARES_TO_MINT_OR_BURN,
        )?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.public_pool_index));
        e.push(Goldilocks::from_i64(self.share_amount));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "PublicPoolIndex": self.public_pool_index,
            "ShareAmount": self.share_amount,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// UpdateLeverage (tx type 20)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct UpdateLeverageTx {
    pub common: TxCommon,
    pub market_index: i16,
    pub initial_margin_fraction: u16,
    pub margin_mode: u8,
}

impl UpdateLeverageTx {
    /// Convenience conversion `imf = 10_000 / leverage`.
    ///
    /// **It does not clamp.** `leverage = 0` (and any multiple above
    /// [`MAX_LEVERAGE`], where the integer division truncates the IMF to `0`)
    /// leaves `initial_margin_fraction = 0`, which [`TxInfo::validate`] rejects —
    /// so the transaction is refused locally instead of being silently signed as
    /// 100x, which is what `leverage.max(1)` used to do. Callers that hold raw
    /// user input should prefer [`Self::try_from_leverage`], which reports the
    /// same problem against the `leverage` field before a tx exists.
    pub fn from_leverage(market_index: i16, leverage: u16, margin_mode: u8) -> Self {
        // 0 is not a leverage the tick can represent; leave the IMF at 0 rather
        // than inventing one, and let `validate` say so.
        let imf = if leverage == 0 {
            0
        } else {
            (MARGIN_FRACTION_TICK as u32 / leverage as u32) as u16
        };
        Self {
            common: TxCommon::default(),
            market_index,
            initial_margin_fraction: imf,
            margin_mode,
        }
    }

    /// Checked [`Self::from_leverage`]: rejects a leverage outside
    /// `[MIN_LEVERAGE, MAX_LEVERAGE]` immediately, naming the leverage range.
    pub fn try_from_leverage(
        market_index: i16,
        leverage: u16,
        margin_mode: u8,
    ) -> Result<Self, String> {
        validation::leverage(leverage)?;
        Ok(Self::from_leverage(market_index, leverage, margin_mode))
    }

    pub fn new(market_index: i16, initial_margin_fraction: u16, margin_mode: u8) -> Self {
        Self {
            common: TxCommon::default(),
            market_index,
            initial_margin_fraction,
            margin_mode,
        }
    }
}

impl TxInfo for UpdateLeverageTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_UPDATE_LEVERAGE
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        if self.market_index == NIL_MARKET_INDEX {
            return Err("market index is nil".to_string());
        }
        // Market index is `i16` and hashed as `u64`, so a negative one would panic
        // in `from_canonical_u64` (debug) or hash a different market (release).
        validation::perps_market_index(self.market_index)?;
        validation::margin_mode(self.margin_mode)?;
        if self.initial_margin_fraction == 0 {
            return Err(format!(
                "initial margin fraction 0 out of range [1, {MARGIN_FRACTION_TICK}]: leverage must be in [{MIN_LEVERAGE}, {MAX_LEVERAGE}] (imf = {MARGIN_FRACTION_TICK} / leverage)"
            ));
        }
        validation::in_range_i64(
            "initial margin fraction",
            self.initial_margin_fraction as i64,
            1,
            MARGIN_FRACTION_TICK,
        )?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.market_index as u64));
        e.push(Goldilocks::from_canonical_u64(
            self.initial_margin_fraction as u64,
        ));
        e.push(Goldilocks::from_canonical_u64(self.margin_mode as u64));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "MarketIndex": self.market_index,
            "InitialMarginFraction": self.initial_margin_fraction,
            "MarginMode": self.margin_mode,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// UpdateMargin (tx type 29)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct UpdateMarginTx {
    pub common: TxCommon,
    pub market_index: i16,
    pub usdc_amount: i64,
    pub direction: u8,
}

impl UpdateMarginTx {
    pub fn new(market_index: i16, usdc_amount: i64, direction: u8) -> Self {
        Self {
            common: TxCommon::default(),
            market_index,
            usdc_amount,
            direction,
        }
    }
}

impl TxInfo for UpdateMarginTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_UPDATE_MARGIN
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::perps_market_index(self.market_index)?;
        validation::usdc_amount(self.usdc_amount)?;
        validation::margin_direction(self.direction)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        let amount_u = self.usdc_amount as u64;
        e.push(Goldilocks::from_canonical_u64(self.market_index as u64));
        e.push(Goldilocks::from_canonical_u64(amount_u & 0xFFFFFFFF));
        e.push(Goldilocks::from_canonical_u64(amount_u >> 32));
        e.push(Goldilocks::from_canonical_u64(self.direction as u64));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "MarketIndex": self.market_index,
            "USDCAmount": self.usdc_amount,
            "Direction": self.direction,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// UpdateAccountConfig (tx type 41)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct UpdateAccountConfigTx {
    pub common: TxCommon,
    pub account_trading_mode: u8,
}

impl UpdateAccountConfigTx {
    pub fn new(account_trading_mode: u8) -> Self {
        Self {
            common: TxCommon::default(),
            account_trading_mode,
        }
    }
}

impl TxInfo for UpdateAccountConfigTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_UPDATE_ACCOUNT_CONFIG
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::account_trading_mode(self.account_trading_mode)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(
            self.account_trading_mode as u64,
        ));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "AccountTradingMode": self.account_trading_mode,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// UpdateAccountAssetConfig (tx type 42) — NEW, was missing in Rust
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct UpdateAccountAssetConfigTx {
    pub common: TxCommon,
    pub asset_index: i16,
    pub asset_margin_mode: u8,
}

impl UpdateAccountAssetConfigTx {
    pub fn new(asset_index: i16, asset_margin_mode: u8) -> Self {
        Self {
            common: TxCommon::default(),
            asset_index,
            asset_margin_mode,
        }
    }
}

impl TxInfo for UpdateAccountAssetConfigTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_UPDATE_ACCOUNT_ASSET_CONFIG
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::asset_index(self.asset_index)?;
        validation::asset_margin_mode(self.asset_margin_mode)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        // Go order: chainId, txType, nonce, expiredAt, accountIndex, apiKeyIndex,
        // AssetIndex, AssetMarginMode (8 elems).
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.asset_index as u64));
        e.push(Goldilocks::from_canonical_u64(
            self.asset_margin_mode as u64,
        ));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "AssetIndex": self.asset_index,
            "AssetMarginMode": self.asset_margin_mode,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// StakeAssets (tx type 35) / UnstakeAssets (tx type 36)
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct StakeAssetsTx {
    pub common: TxCommon,
    pub staking_pool_index: i64,
    pub share_amount: i64,
}

impl StakeAssetsTx {
    pub fn new(staking_pool_index: i64, share_amount: i64) -> Self {
        Self {
            common: TxCommon::default(),
            staking_pool_index,
            share_amount,
        }
    }
}

impl TxInfo for StakeAssetsTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_STAKE_ASSETS
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::pool_index(self.staking_pool_index)?;
        validation::share_amount(
            self.share_amount,
            MIN_STAKING_SHARES_TO_MINT_OR_BURN,
            MAX_STAKING_SHARES_TO_MINT_OR_BURN,
        )?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.staking_pool_index));
        e.push(Goldilocks::from_i64(self.share_amount));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "StakingPoolIndex": self.staking_pool_index,
            "ShareAmount": self.share_amount,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct UnstakeAssetsTx {
    pub common: TxCommon,
    pub staking_pool_index: i64,
    pub share_amount: i64,
}

impl UnstakeAssetsTx {
    pub fn new(staking_pool_index: i64, share_amount: i64) -> Self {
        Self {
            common: TxCommon::default(),
            staking_pool_index,
            share_amount,
        }
    }
}

impl TxInfo for UnstakeAssetsTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_UNSTAKE_ASSETS
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::pool_index(self.staking_pool_index)?;
        validation::share_amount(
            self.share_amount,
            MIN_STAKING_SHARES_TO_MINT_OR_BURN,
            MAX_STAKING_SHARES_TO_MINT_OR_BURN,
        )?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.staking_pool_index));
        e.push(Goldilocks::from_i64(self.share_amount));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "StakingPoolIndex": self.staking_pool_index,
            "ShareAmount": self.share_amount,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// ApproveIntegrator (tx type 45) — needs an L1 signature
// ─────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct ApproveIntegratorTx {
    pub common: TxCommon,
    pub integrator_account_index: i64,
    pub max_perps_taker_fee: u32,
    pub max_perps_maker_fee: u32,
    pub max_spot_taker_fee: u32,
    pub max_spot_maker_fee: u32,
    pub approval_expiry: i64,
    pub l1_sig: Option<String>,
}

impl ApproveIntegratorTx {
    pub fn new(
        integrator_account_index: i64,
        max_perps_taker_fee: u32,
        max_perps_maker_fee: u32,
        max_spot_taker_fee: u32,
        max_spot_maker_fee: u32,
        approval_expiry: i64,
    ) -> Self {
        Self {
            common: TxCommon::default(),
            integrator_account_index,
            max_perps_taker_fee,
            max_perps_maker_fee,
            max_spot_taker_fee,
            max_spot_maker_fee,
            approval_expiry,
            l1_sig: None,
        }
    }
}

impl TxInfo for ApproveIntegratorTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_APPROVE_INTEGRATOR
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        validation::account_index(self.integrator_account_index)?;
        for (name, v) in [
            ("max_perps_taker_fee", self.max_perps_taker_fee),
            ("max_perps_maker_fee", self.max_perps_maker_fee),
            ("max_spot_taker_fee", self.max_spot_taker_fee),
            ("max_spot_maker_fee", self.max_spot_maker_fee),
        ] {
            if v as i64 > FEE_TICK {
                return Err(format!("{name} {v} exceeds fee tick {FEE_TICK}"));
            }
        }
        // `approval_expiry == 0` means "revoke integrator approval"; a revocation
        // must carry all-zero fees. Matches lighter-go's
        // ErrApprovalExpiryZeroOnRevocation (upstream c26ac34).
        if self.approval_expiry == 0
            && (self.max_perps_taker_fee != 0
                || self.max_perps_maker_fee != 0
                || self.max_spot_taker_fee != 0
                || self.max_spot_maker_fee != 0)
        {
            return Err(
                "ApprovalExpiry should be zero when revoking integrator approval".to_string(),
            );
        }
        validation::expired_at(self.approval_expiry)?;
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_i64(self.integrator_account_index));
        e.push(Goldilocks::from_canonical_u64(
            self.max_perps_taker_fee as u64,
        ));
        e.push(Goldilocks::from_canonical_u64(
            self.max_perps_maker_fee as u64,
        ));
        e.push(Goldilocks::from_canonical_u64(
            self.max_spot_taker_fee as u64,
        ));
        e.push(Goldilocks::from_canonical_u64(
            self.max_spot_maker_fee as u64,
        ));
        e.push(Goldilocks::from_i64(self.approval_expiry));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        let mut v = json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "IntegratorAccountIndex": self.integrator_account_index,
            "MaxPerpsTakerFee": self.max_perps_taker_fee,
            "MaxPerpsMakerFee": self.max_perps_maker_fee,
            "MaxSpotTakerFee": self.max_spot_taker_fee,
            "MaxSpotMakerFee": self.max_spot_maker_fee,
            "ApprovalExpiry": self.approval_expiry,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        });
        if let Some(l1) = &self.l1_sig {
            v["L1Sig"] = json!(l1);
        }
        v
    }
}

impl L1SignatureBody for ApproveIntegratorTx {
    fn l1_signature_body(&self, chain_id: u32) -> String {
        l1::approve_integrator_body(
            self.common.nonce.unwrap_or(0),
            self.common.account_index,
            self.common.api_key_index,
            self.integrator_account_index,
            self.max_perps_taker_fee,
            self.max_perps_maker_fee,
            self.max_spot_taker_fee,
            self.max_spot_maker_fee,
            self.approval_expiry,
            chain_id,
        )
    }
}

// ─────────────────────────────────────────────────────────────────────────
// CreateGroupedOrders (tx type 28)
// ─────────────────────────────────────────────────────────────────────────

/// One order within a grouped-orders tx (Go `OrderInfo`).
#[derive(Debug, Clone, Default)]
pub struct GroupedOrder {
    pub market_index: i16,
    pub client_order_index: i64,
    pub base_amount: i64,
    pub price: u32,
    pub is_ask: u8,
    pub order_type: u8,
    pub time_in_force: u8,
    pub reduce_only: u8,
    pub trigger_price: u32,
    pub order_expiry: i64,
}

impl GroupedOrder {
    pub fn new(
        market_index: i16,
        client_order_index: i64,
        base_amount: i64,
        price: u32,
        is_ask: bool,
        order_type: u8,
        time_in_force: u8,
        reduce_only: bool,
        trigger_price: u32,
        order_expiry: i64,
    ) -> Self {
        Self {
            market_index,
            client_order_index,
            base_amount,
            price,
            is_ask: is_ask as u8,
            order_type,
            time_in_force,
            reduce_only: reduce_only as u8,
            trigger_price,
            order_expiry,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateGroupedOrdersTx {
    pub common: TxCommon,
    pub grouping_type: u8,
    pub orders: Vec<GroupedOrder>,
}

impl CreateGroupedOrdersTx {
    pub fn new(grouping_type: u8, orders: Vec<GroupedOrder>) -> Self {
        Self {
            common: TxCommon::default(),
            grouping_type,
            orders,
        }
    }
}

impl TxInfo for CreateGroupedOrdersTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CREATE_GROUPED_ORDERS
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        if self.orders.is_empty() || self.orders.len() > MAX_GROUPED_ORDER_COUNT {
            return Err(format!(
                "grouped order count {} out of range [1, {MAX_GROUPED_ORDER_COUNT}]",
                self.orders.len()
            ));
        }
        // Grouping type + the child count that type requires (Go
        // `ValidateOCO`/`ValidateOTO`/`ValidateOTOCO`). An unknown type used to
        // pass here and be refused — or reinterpreted — by the venue.
        validation::grouping_type(self.grouping_type, self.orders.len())?;
        // All orders share the first order's market index.
        let first_market = self.orders[0].market_index;
        validation::perps_market_index(first_market)?;
        let mut seen = std::collections::HashSet::new();
        for o in &self.orders {
            if o.market_index != first_market {
                return Err("grouped orders must share one market index".to_string());
            }
            validation::client_order_index(o.client_order_index)?;
            if o.client_order_index != NIL_CLIENT_ORDER_INDEX && !seen.insert(o.client_order_index)
            {
                return Err("duplicate client order index within group".to_string());
            }
            validation::base_amount(o.base_amount, o.reduce_only != 0)?;
            validation::price(o.price)?;
            validation::is_ask(o.is_ask)?;
            validation::time_in_force(o.time_in_force)?;
            validation::reduce_only_order(o.market_index, o.reduce_only)?;
            validation::order_expiry(o.order_expiry)?;
            validation::trigger_price(o.trigger_price)?;
            // Same per-order type matrix as a standalone create-order tx. Go's
            // `create_grouped_orders.go` runs its range checks in this loop and
            // the type-specific rules in ValidateOCO/OTO/OTOCO; applying the
            // full matrix per order is a subset of those (never rejects a group
            // Go would accept) and the group is perps-only either way.
            validation::order_type_matrix(
                o.market_index,
                o.order_type,
                o.time_in_force,
                o.trigger_price,
                o.order_expiry,
            )?;
        }
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        use poseidon_hash::{empty_hash_out, hash_n_to_one, hash_no_pad};

        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.push(Goldilocks::from_canonical_u64(self.grouping_type as u64));

        // Hash each order with HashNoPad, aggregate with HashNToOne (Go parity).
        let mut aggregated = empty_hash_out();
        for (i, o) in self.orders.iter().enumerate() {
            let order_fields = vec![
                Goldilocks::from_canonical_u64(o.market_index as u64),
                Goldilocks::from_i64(o.client_order_index),
                Goldilocks::from_i64(o.base_amount),
                Goldilocks::from_canonical_u64(o.price as u64),
                Goldilocks::from_canonical_u64(o.is_ask as u64),
                Goldilocks::from_canonical_u64(o.order_type as u64),
                Goldilocks::from_canonical_u64(o.time_in_force as u64),
                Goldilocks::from_canonical_u64(o.reduce_only as u64),
                Goldilocks::from_canonical_u64(o.trigger_price as u64),
                Goldilocks::from_i64(o.order_expiry),
            ];
            let order_hash = hash_no_pad(&order_fields);
            if i == 0 {
                aggregated = order_hash;
            } else {
                aggregated = hash_n_to_one(&[aggregated, order_hash]);
            }
        }
        e.extend(aggregated.iter());
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        let orders: Vec<Value> = self
            .orders
            .iter()
            .map(|o| {
                json!({
                    "MarketIndex": o.market_index,
                    "ClientOrderIndex": o.client_order_index,
                    "BaseAmount": o.base_amount,
                    "Price": o.price,
                    "IsAsk": o.is_ask,
                    "Type": o.order_type,
                    "TimeInForce": o.time_in_force,
                    "ReduceOnly": o.reduce_only,
                    "TriggerPrice": o.trigger_price,
                    "OrderExpiry": o.order_expiry,
                })
            })
            .collect();
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "GroupingType": self.grouping_type,
            "Orders": orders,
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Go-parity tests: assert the Rust `message_hash` equals the Go signer's
// `txInfo.Hash(chainId)` for fixed inputs. Vectors are generated by
// `tools/hash-verification` (run `go run .` there to regenerate).
// ─────────────────────────────────────────────────────────────────────────
// ─────────────────────────────────────────────────────────────────────────
// ChangeECDSAPubKey (tx type 54) — needs an L1 signature
// ─────────────────────────────────────────────────────────────────────────

/// Compressed SEC1 length of a secp256k1 public key (`02|03 ‖ x`).
pub const ECDSA_PUB_KEY_LEN: usize = 33;

/// Split a 33-byte compressed SEC1 public key into the nine Goldilocks elements
/// the sequencer hashes (Go `ECDSAPubKeyFieldElements`).
///
/// The `x` coordinate occupies `pub_key[1..]` as 32 big-endian bytes; it is
/// chunked into eight 4-byte limbs and the **limb order is reversed** to match
/// the little-endian limb layout Poseidon2 consumes. The ninth element is the
/// `y`-parity bit carried by the SEC1 prefix (`0x02` → 0, `0x03` → 1).
pub fn ecdsa_pub_key_field_elements(pub_key: &[u8; ECDSA_PUB_KEY_LEN]) -> Vec<Goldilocks> {
    let mut elements = Vec::with_capacity(9);
    for chunk in pub_key[1..].chunks(4) {
        let limb = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        elements.push(Goldilocks::from_canonical_u64(limb as u64));
    }
    elements.reverse();
    let parity = match pub_key[0] {
        0x03 => 1u64,
        _ => 0u64,
    };
    elements.push(Goldilocks::from_canonical_u64(parity));
    elements
}

/// ECDSA key-registration transaction (Go `L2ChangeECDSAPubKeyTxInfo`).
///
/// `Default` is implemented manually because `[u8; 33]` does not derive
/// `Default` (Rust only derives it for arrays up to length 32).
#[derive(Debug, Clone)]
pub struct ChangeEcdsaPubKeyTx {
    pub common: TxCommon,
    /// 33-byte compressed SEC1 public key.
    pub pub_key: [u8; ECDSA_PUB_KEY_LEN],
    /// L1 (Ethereum) signature over [`L1SignatureBody::l1_signature_body`].
    /// Always serialized — empty string when not yet attached, matching Go.
    pub l1_sig: Option<String>,
}

impl Default for ChangeEcdsaPubKeyTx {
    fn default() -> Self {
        Self {
            common: TxCommon::default(),
            pub_key: [0u8; ECDSA_PUB_KEY_LEN],
            l1_sig: None,
        }
    }
}

impl ChangeEcdsaPubKeyTx {
    pub fn new(pub_key: [u8; ECDSA_PUB_KEY_LEN]) -> Self {
        Self {
            common: TxCommon::default(),
            pub_key,
            l1_sig: None,
        }
    }
}

impl TxInfo for ChangeEcdsaPubKeyTx {
    fn tx_type(&self) -> u8 {
        TX_TYPE_L2_CHANGE_ECDSA_PUB_KEY
    }
    impl_tx_common_accessors!();

    fn validate(&self) -> Result<(), String> {
        self.common.common_validate()?;
        match self.pub_key[0] {
            0x02 | 0x03 => {}
            other => {
                return Err(format!(
                "pub_key must be a compressed SEC1 point (prefix 0x02 or 0x03), got 0x{other:02x}"
            ))
            }
        }
        if self.pub_key[1..].iter().all(|b| *b == 0) {
            return Err("pub_key x-coordinate must not be zero".to_string());
        }
        Ok(())
    }

    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks> {
        let mut e = self.common.common_elems(chain_id, self.tx_type());
        e.extend(ecdsa_pub_key_field_elements(&self.pub_key));
        e
    }

    fn to_tx_json(&self, sig_base64: &str) -> Value {
        // `PubKey` is a JSON *number array* here, not base64: Go's field is a
        // fixed `[33]byte`, which encoding/json marshals as numbers. Every other
        // tx's `PubKey` is a `[]byte` and is base64. Matching this exactly is
        // what keeps us wire-compatible with the reference SDK.
        json!({
            "AccountIndex": self.common.account_index,
            "ApiKeyIndex": self.common.api_key_index,
            "PubKey": self.pub_key.as_slice(),
            "L1Sig": self.l1_sig.clone().unwrap_or_default(),
            "ExpiredAt": self.common.expired_at,
            "Nonce": self.common.nonce.unwrap_or(0),
            "Sig": sig_base64,
            "L2TxAttributes": null,
        })
    }
}

impl L1SignatureBody for ChangeEcdsaPubKeyTx {
    fn l1_signature_body(&self, chain_id: u32) -> String {
        l1::change_ecdsa_pub_key_body(
            &self.pub_key,
            self.common.nonce.unwrap_or(0),
            self.common.account_index,
            self.common.api_key_index,
            self.common.expired_at,
            chain_id,
        )
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::tx::attributes::L2TxAttributesBuilder;
    use crate::tx::constants::CHAIN_ID_MAINNET;

    const CHAIN: u32 = CHAIN_ID_MAINNET;
    const ACCOUNT: i64 = 1;
    const API_KEY: u8 = 0;
    const NONCE: i64 = 7;
    const EXPIRED: i64 = 1_700_000_000_000;

    fn hash_hex<T: TxInfo>(tx: &mut T) -> String {
        hash_hex_with_api_key(tx, API_KEY)
    }

    fn hash_hex_with_api_key<T: TxInfo>(tx: &mut T, api_key_index: u8) -> String {
        tx.set_identity(ACCOUNT, api_key_index);
        tx.set_nonce(NONCE);
        tx.set_expired_at(EXPIRED);
        hex::encode(tx.message_hash(CHAIN))
    }

    // Vectors captured from `go run ./tools/hash-verification`.
    const V_CREATE_ORDER: &str =
        "5fdd204697e915dd255ae0a126e55aaa9636e33db674639791c716a20f0cfdfbf4aa3b06f91c31d5";
    const V_CREATE_ORDER_WITH_ATTRS: &str =
        "4674edbf1fb6b56d5d49a37e4c876bfb208aa5df026128caba6d4314f06935998540285eab9001f9";
    const V_CANCEL_ORDER: &str =
        "ceb6b72ac2d4d24561fac44390f2b9bf5f3f1d35417e872ce8117499b9b41fd63d49d63ad6836d4e";
    const V_WITHDRAW_USDC: &str =
        "aa368b5bbe2c708833fb51b5e892f6d6d091fff78df4e7a998154a5d6337d373d65b9cc37a98c1dc";
    const V_TRANSFER: &str =
        "69aeb1c565b34deb4080edcc75d7e580d873b69fa9bb6b1f50d475bea6f8efec29513081615e21d1";
    const V_UPDATE_LEVERAGE: &str =
        "08dfe0ecb7b3bee1295eb0367a191f33fa2db9d20b0e1c14575a2f57d8f758671f897466c1496405";
    const V_UPDATE_MARGIN: &str =
        "d4346286c8d50f9fc4ffb01093637dbe17d0617cd915f4b5573d5b45397bac0730ad873ab49b9c60";
    const V_UPDATE_ACCOUNT_ASSET_CONFIG: &str =
        "3bb7c78910bfbbae0243901f4a246c9b856d562cc75b5af7b5ddc6b041f69a51a5bd284e822c2b85";
    const V_CHANGE_PUB_KEY: &str =
        "f9fab5c8b9a700c22c865a59182977a697f0d9a9a9d925e15e57158735cf195fadd8fb7cbb49b7b0";
    const V_APPROVE_INTEGRATOR: &str =
        "2822ede4c147b98f5102cdc6af5f7537458232a9235420cc327367a0743ea807dd4aafc6f28515fc";

    const V_CANCEL_ALL_ORDERS: &str =
        "e7d1a0a9023db4e5286c917f8ee84c585cbfa9bfb863c6c5c8c64ae08f63d0e950022d61f13b88e1";
    const V_MODIFY_ORDER: &str =
        "8aedad9970901d9df15b5643b3e7bf6421e6e633485ac209602c6578da068c7e7c14a3c68bdbe316";
    const V_CREATE_SUB_ACCOUNT: &str =
        "5651d4a155f1b69a9f8745d96e8253e53e7b7ae3e03444888f5ad09e24a8686645000e417cc93cb2";
    const V_CREATE_PUBLIC_POOL: &str =
        "491ae3e1f9bccff31a555ccdd98ffb89b34825c2dc91b1f976f7c53760199e9d2d16e98cd84f5061";
    const V_UPDATE_PUBLIC_POOL: &str =
        "ab0b24a11fa23862f09fce908488184a83815dde17b7c6161688a51a0c39dd8eec39dfdee42c52ab";
    const V_MINT_SHARES: &str =
        "d8f3e4fa006d1650e4e9f8b6036ed1bc6c24dfa81435fcc865b7e46dd0324a62013b964d71eaff1e";
    const V_BURN_SHARES: &str =
        "f500f80be63f801a4cc1bd34ade0631e1b2de832eac039647584c07966219848650f98c4fb4079ac";
    const V_UPDATE_ACCOUNT_CONFIG: &str =
        "f367b3a0a847199690090571ac6f09d1804b4549746d66f584bb2399afb46289ee43d5af82bdfab2";
    const V_STAKE_ASSETS: &str =
        "bf841616b8e5fdaead3f90b9a4b5bbc4e7594b0d37b43668bed5aea3b93e2d9427446881c45b715d";
    const V_UNSTAKE_ASSETS: &str =
        "fc1d27da75a1b77c96ffaeacae832eb05e86cf75de755ad6b0a73a87a698af4a5880b0fe6009661b";
    const V_GROUPED_ORDERS: &str =
        "d279b2bec50838255111fb7e75d602cd22c95502fc8482f6f2cf6331bc5461fe8d318839093a667c";
    const V_BO_CREATE_ORDER_MAKER_KEY: &str =
        "a5090bdc84f06dfac1deac2a82012ccfaaf7e8d29bb3e60d57889e139bd7bb6d03169d4e4b6ef92e";

    #[test]
    fn parity_create_order() {
        let mut tx = CreateOrderTx::new(0, 1, 10, 100, false, 0, 0, false, 0, 0);
        assert_eq!(hash_hex(&mut tx), V_CREATE_ORDER);
    }

    #[test]
    fn parity_create_order_with_attributes() {
        let mut tx = CreateOrderTx::new(0, 1, 10, 100, false, 0, 0, false, 0, 0);
        tx.common.attributes = L2TxAttributesBuilder::new()
            .integrator(42, 1000, 2000)
            .build()
            .unwrap();
        assert_eq!(hash_hex(&mut tx), V_CREATE_ORDER_WITH_ATTRS);
    }

    #[test]
    fn parity_cancel_order() {
        let mut tx = CancelOrderTx::new(0, 5);
        assert_eq!(hash_hex(&mut tx), V_CANCEL_ORDER);
    }

    #[test]
    fn parity_withdraw_usdc() {
        let mut tx = WithdrawTx::new_usdc(1_000_000);
        assert_eq!(hash_hex(&mut tx), V_WITHDRAW_USDC);
    }

    #[test]
    fn parity_transfer() {
        let mut tx = TransferTx::new(2, 3, 0, 0, 1_000_000, 0, [0u8; 32]);
        assert_eq!(hash_hex(&mut tx), V_TRANSFER);
    }

    #[test]
    fn parity_update_leverage() {
        let mut tx = UpdateLeverageTx::new(0, 3333, 0);
        assert_eq!(hash_hex(&mut tx), V_UPDATE_LEVERAGE);
    }

    #[test]
    fn parity_update_margin() {
        let mut tx = UpdateMarginTx::new(0, 500_000, 1);
        assert_eq!(hash_hex(&mut tx), V_UPDATE_MARGIN);
    }

    #[test]
    fn parity_update_account_asset_config() {
        let mut tx = UpdateAccountAssetConfigTx::new(3, 1);
        assert_eq!(hash_hex(&mut tx), V_UPDATE_ACCOUNT_ASSET_CONFIG);
    }

    #[test]
    fn parity_change_pub_key() {
        // Go uses the zero Fp5 element as the pubkey (40 zero bytes).
        let mut tx = ChangePubKeyTx::new([0u8; 40]);
        assert_eq!(hash_hex(&mut tx), V_CHANGE_PUB_KEY);
    }

    #[test]
    fn parity_approve_integrator() {
        let mut tx = ApproveIntegratorTx::new(42, 10, 20, 30, 40, 1_900_000_000_000);
        assert_eq!(hash_hex(&mut tx), V_APPROVE_INTEGRATOR);
    }

    // lighter-go (upstream c26ac34): expiry 0 means revocation and must carry
    // all-zero fees.
    #[test]
    fn approve_integrator_expiry_zero_with_fees_is_rejected() {
        let tx = ApproveIntegratorTx::new(42, 10, 20, 30, 40, 0);
        assert!(tx.validate().is_err());
        // A revocation with all-zero fees stays valid.
        let tx = ApproveIntegratorTx::new(42, 0, 0, 0, 0, 0);
        assert!(tx.validate().is_ok());
    }

    #[test]
    fn parity_cancel_all_orders() {
        let mut tx = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
        assert_eq!(hash_hex(&mut tx), V_CANCEL_ALL_ORDERS);
    }

    #[test]
    fn parity_modify_order() {
        let mut tx = ModifyOrderTx::new(1, 5, 100, 110, 10);
        assert_eq!(hash_hex(&mut tx), V_MODIFY_ORDER);
    }

    #[test]
    fn parity_create_sub_account() {
        let mut tx = CreateSubAccountTx::new();
        assert_eq!(hash_hex(&mut tx), V_CREATE_SUB_ACCOUNT);
    }

    #[test]
    fn parity_create_public_pool() {
        let mut tx = CreatePublicPoolTx::new(1000, 1_000_000, 500);
        assert_eq!(hash_hex(&mut tx), V_CREATE_PUBLIC_POOL);
    }

    #[test]
    fn parity_update_public_pool() {
        let mut tx = UpdatePublicPoolTx::new(2, 1, 1000, 500);
        assert_eq!(hash_hex(&mut tx), V_UPDATE_PUBLIC_POOL);
    }

    #[test]
    fn parity_mint_shares() {
        let mut tx = MintSharesTx::new(2, 1000);
        assert_eq!(hash_hex(&mut tx), V_MINT_SHARES);
    }

    #[test]
    fn parity_burn_shares() {
        let mut tx = BurnSharesTx::new(2, 1000);
        assert_eq!(hash_hex(&mut tx), V_BURN_SHARES);
    }

    #[test]
    fn parity_update_account_config() {
        let mut tx = UpdateAccountConfigTx::new(1);
        assert_eq!(hash_hex(&mut tx), V_UPDATE_ACCOUNT_CONFIG);
    }

    #[test]
    fn parity_stake_assets() {
        let mut tx = StakeAssetsTx::new(2, 1000);
        assert_eq!(hash_hex(&mut tx), V_STAKE_ASSETS);
    }

    #[test]
    fn parity_unstake_assets() {
        let mut tx = UnstakeAssetsTx::new(2, 1000);
        assert_eq!(hash_hex(&mut tx), V_UNSTAKE_ASSETS);
    }

    #[test]
    fn parity_grouped_orders() {
        let mut tx = CreateGroupedOrdersTx::new(
            2,
            vec![
                GroupedOrder::new(1, 101, 200, 300, false, 0, 1, false, 0, 1_700_003_600_000),
                GroupedOrder::new(1, 102, 200, 250, true, 0, 1, false, 0, 1_700_003_600_000),
            ],
        );
        assert_eq!(hash_hex(&mut tx), V_GROUPED_ORDERS);
    }

    #[test]
    fn parity_binary_options_create_order_uses_maker_key_index() {
        // BO uses ordinary tx 14. Maker-only permission is server-side; API key
        // index 5 is in the signed hash and market 1001 is the public market id.
        let mut tx = CreateOrderTx::new(
            1001,
            123,
            100,
            250,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            1_900_000_000_000,
        );
        assert!(tx.validate().is_ok());
        assert_eq!(
            hash_hex_with_api_key(&mut tx, 5),
            V_BO_CREATE_ORDER_MAKER_KEY
        );
        assert_eq!(tx.tx_type(), TX_TYPE_L2_CREATE_ORDER);
    }
}
