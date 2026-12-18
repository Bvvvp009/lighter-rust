//! Per-transaction attributes (`L2TxAttributes`) — a Rust port of
//! `lighter-go/types/txtypes/tx_attributes.go`.
//!
//! Lighter lets a transaction carry up to [`NB_ATTRIBUTES_PER_TX`] optional
//! attributes (integrator fees, skip-nonce, cancel-all market index, self-trade
//! behaviour/equality). When present, their hash is folded into the signed
//! message via [`L2TxAttributes::aggregate`], so the signature binds them.
//!
//! Rust matches Go exactly: an empty attribute set leaves the transaction
//! hash unchanged, while a non-empty set appends
//! `HashToQuinticExtension([txHash..., attributesHash...])`.

use std::collections::BTreeMap;

use poseidon_hash::{hash_to_quintic_extension, Fp5Element, Goldilocks};

use super::constants::{
    FEE_TICK, MAX_ACCOUNT_INDEX, NB_ATTRIBUTES_PER_TX, NIL_MARKET_INDEX,
    SELF_TRADE_BEHAVIOR_REDUCE, SELF_TRADE_EQUALITY_MASTER_ACCOUNT_INDEX,
};

/// Attribute type codes (Go `AttributeType*`).
pub mod attribute_type {
    pub const INTEGRATOR_ACCOUNT_INDEX: u8 = 1;
    pub const INTEGRATOR_TAKER_FEE: u8 = 2;
    pub const INTEGRATOR_MAKER_FEE: u8 = 3;
    pub const SKIP_TX_NONCE: u8 = 4;
    pub const CANCEL_ALL_MARKET_INDEX: u8 = 5;
    pub const SELF_TRADE_BEHAVIOR_MODE: u8 = 6;
    pub const SELF_TRADE_EQUALITY_MODE: u8 = 7;
}

/// Maximum attribute type (Go `MaxAttributeType`).
pub const MAX_ATTRIBUTE_TYPE: u8 = attribute_type::SELF_TRADE_EQUALITY_MODE;

/// Per-attribute validation config (Go `AttibuteConfig`).
#[derive(Copy, Clone, Debug)]
struct AttributeConfig {
    min_value: i64,
    max_value: i64,
    nil_value: i64,
}

/// Returns the validation config for `attr_type`, or `None` if unknown.
fn config_for(attr_type: u8) -> Option<AttributeConfig> {
    match attr_type {
        attribute_type::INTEGRATOR_ACCOUNT_INDEX => Some(AttributeConfig {
            min_value: 0,
            max_value: MAX_ACCOUNT_INDEX,
            nil_value: 0,
        }),
        attribute_type::INTEGRATOR_TAKER_FEE | attribute_type::INTEGRATOR_MAKER_FEE => {
            Some(AttributeConfig {
                min_value: 0,
                max_value: FEE_TICK,
                nil_value: 0,
            })
        }
        attribute_type::SKIP_TX_NONCE => Some(AttributeConfig {
            min_value: 1,
            max_value: 1,
            nil_value: 0,
        }),
        attribute_type::CANCEL_ALL_MARKET_INDEX => Some(AttributeConfig {
            min_value: 0,
            max_value: NIL_MARKET_INDEX as i64,
            nil_value: NIL_MARKET_INDEX as i64,
        }),
        attribute_type::SELF_TRADE_BEHAVIOR_MODE => Some(AttributeConfig {
            min_value: 0,
            max_value: 3,
            nil_value: 0,
        }),
        attribute_type::SELF_TRADE_EQUALITY_MODE => Some(AttributeConfig {
            min_value: 0,
            max_value: 1,
            nil_value: 0,
        }),
        _ => None,
    }
}

/// A set of optional per-transaction attributes (Go `L2TxAttributes`).
///
/// Internally a `BTreeMap<u8, i64>` keyed by [`attribute_type`]; using a
/// `BTreeMap` gives the ascending key order Go's `getNormalizedTypes` relies
/// on. Construct with [`L2TxAttributesBuilder`] or `Default`.
#[derive(Debug, Clone, Default)]
pub struct L2TxAttributes {
    inner: BTreeMap<u8, i64>,
}

impl L2TxAttributes {
    /// An empty attribute set (the common case — leaves the tx hash unchanged).
    pub const fn new() -> Self {
        Self {
            inner: BTreeMap::new(),
        }
    }

    /// `true` when no non-nil attributes are set (Go `IsEmpty`).
    pub fn is_empty(&self) -> bool {
        for (attr_type, value) in &self.inner {
            if let Some(cfg) = config_for(*attr_type) {
                if *value != cfg.nil_value {
                    return false;
                }
            }
        }
        true
    }

    /// Insert an attribute, validating only its single-field range. Returns
    /// `Err` on unknown type or out-of-range value. Cross-field rules (fees
    /// require an integrator index, self-trade excludes fees, …) are checked
    /// by [`L2TxAttributes::validate`] / [`L2TxAttributesBuilder::build`], not
    /// here — otherwise setting fees before the integrator index would fail.
    pub fn set(mut self, attr_type: u8, value: i64) -> Result<Self, String> {
        let cfg =
            config_for(attr_type).ok_or_else(|| format!("invalid attribute type: {attr_type}"))?;
        if value < cfg.min_value || value > cfg.max_value {
            return Err(format!(
                "attribute {attr_type} value {value} out of range [{}, {}]",
                cfg.min_value, cfg.max_value
            ));
        }
        self.inner.insert(attr_type, value);
        Ok(self)
    }

    /// Validate the whole set (Go `L2TxAttributes.Validate`).
    pub fn validate(&self) -> Result<(), String> {
        if self.inner.len() > NB_ATTRIBUTES_PER_TX {
            return Err(format!(
                "too many attributes: {} > {NB_ATTRIBUTES_PER_TX}",
                self.inner.len()
            ));
        }

        for (attr_type, value) in &self.inner {
            let cfg = config_for(*attr_type)
                .ok_or_else(|| format!("invalid attribute type: {attr_type}"))?;
            if *value < cfg.min_value || *value > cfg.max_value {
                return Err(format!(
                    "attribute {attr_type} value {value} out of range [{}, {}]",
                    cfg.min_value, cfg.max_value
                ));
            }
        }

        let nil = |t: u8| -> bool {
            self.inner
                .get(&t)
                .map(|v| *v == config_for(t).unwrap().nil_value)
                .unwrap_or(true)
        };

        let has_fees = !nil(attribute_type::INTEGRATOR_TAKER_FEE)
            || !nil(attribute_type::INTEGRATOR_MAKER_FEE);
        let has_integrator_index = !nil(attribute_type::INTEGRATOR_ACCOUNT_INDEX);
        if has_fees && !has_integrator_index {
            return Err("integrator account index required when fees are non-zero".to_string());
        }

        let has_self_trade_spec = !nil(attribute_type::SELF_TRADE_BEHAVIOR_MODE)
            || !nil(attribute_type::SELF_TRADE_EQUALITY_MODE);
        if has_self_trade_spec && has_fees {
            return Err("self-trade specification not allowed with non-zero fees".to_string());
        }

        let is_master_equality = self
            .inner
            .get(&attribute_type::SELF_TRADE_EQUALITY_MODE)
            .map(|v| *v == SELF_TRADE_EQUALITY_MASTER_ACCOUNT_INDEX as i64)
            .unwrap_or(false);
        let is_reduce = self
            .inner
            .get(&attribute_type::SELF_TRADE_BEHAVIOR_MODE)
            .map(|v| *v == SELF_TRADE_BEHAVIOR_REDUCE as i64)
            .unwrap_or(false);
        if is_reduce && is_master_equality {
            return Err(
                "reduce self-trade mode not allowed with master-account-index equality".to_string(),
            );
        }

        Ok(())
    }

    /// Ascending, zero-padded non-nil attribute types (Go `getNormalizedTypes`).
    fn normalized_types(&self) -> [u8; NB_ATTRIBUTES_PER_TX] {
        let mut out = [0u8; NB_ATTRIBUTES_PER_TX];
        let mut i = 0;
        for (attr_type, value) in &self.inner {
            if let Some(cfg) = config_for(*attr_type) {
                if *value == cfg.nil_value {
                    continue;
                }
                if i < NB_ATTRIBUTES_PER_TX {
                    out[i] = *attr_type;
                    i += 1;
                }
            }
        }
        // BTreeMap iteration is already ascending; nothing to sort.
        out
    }

    /// Hash the attribute set to an `Fp5Element` (Go `L2TxAttributes.Hash`).
    pub fn hash(&self) -> Fp5Element {
        let types = self.normalized_types();
        let mut elems = Vec::with_capacity(NB_ATTRIBUTES_PER_TX * 2);
        for attr_type in types {
            let attr_value = if attr_type == 0 {
                0
            } else {
                self.inner.get(&attr_type).copied().unwrap_or(0)
            };
            elems.push(Goldilocks::from_canonical_u64(attr_type as u64));
            elems.push(Goldilocks::from_canonical_u64(attr_value as u64));
        }
        hash_to_quintic_extension(&elems)
    }

    /// Fold the attribute hash into the transaction hash (Go `AggregateTxHash`).
    ///
    /// Empty set → `tx_hash` unchanged. Non-empty →
    /// `HashToQuinticExtension([txHash..., attributesHash...])`.
    pub fn aggregate(&self, tx_hash: Fp5Element) -> [u8; 40] {
        if self.is_empty() {
            return tx_hash.to_bytes_le();
        }
        let attr_hash = self.hash();
        let mut combined = [Goldilocks::zero(); 10];
        combined[..5].copy_from_slice(&tx_hash.0);
        combined[5..].copy_from_slice(&attr_hash.0);
        hash_to_quintic_extension(&combined).to_bytes_le()
    }
}

/// Builder for [`L2TxAttributes`] with named setters mirroring Go's
/// `L2TxAttributes` struct fields.
#[derive(Debug, Clone, Default)]
pub struct L2TxAttributesBuilder {
    integrator_account_index: Option<i64>,
    integrator_taker_fee: Option<u32>,
    integrator_maker_fee: Option<u32>,
    skip_nonce: Option<u8>,
    cancel_all_market_index: Option<i16>,
    self_trade_behavior_mode: Option<u8>,
    self_trade_equality_mode: Option<u8>,
}

impl L2TxAttributesBuilder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn integrator(mut self, account_index: i64, taker_fee: u32, maker_fee: u32) -> Self {
        self.integrator_account_index = Some(account_index);
        self.integrator_taker_fee = Some(taker_fee);
        self.integrator_maker_fee = Some(maker_fee);
        self
    }
    /// Ask the venue to allocate the nonce itself for this transaction.
    ///
    /// **This desynchronises any local nonce stream.** The venue consumes the next
    /// nonce without the SDK knowing, so the following ordinary order is numbered one
    /// too low and is refused with `21104 invalid nonce`, costing a re-read of
    /// `/nextNonce`. Measured: a refusal does *not* consume the nonce, but a
    /// skip-nonce transaction does.
    ///
    /// Use it only when you are not allocating locally — one-off tooling, a
    /// human-in-the-loop flow — and call
    /// [`LighterClient::prime_nonce`](crate::LighterClient::prime_nonce) afterwards if
    /// the same client keeps trading.
    pub fn skip_nonce(mut self, skip: bool) -> Self {
        self.skip_nonce = Some(if skip { 1 } else { 0 });
        self
    }
    pub fn cancel_all_market_index(mut self, market_index: i16) -> Self {
        self.cancel_all_market_index = Some(market_index);
        self
    }
    pub fn self_trade(mut self, behavior_mode: u8, equality_mode: u8) -> Self {
        self.self_trade_behavior_mode = Some(behavior_mode);
        self.self_trade_equality_mode = Some(equality_mode);
        self
    }

    /// Build the [`L2TxAttributes`], validating ranges (Go `ConstructL2TxAttributes`).
    pub fn build(self) -> Result<L2TxAttributes, String> {
        let mut attrs = L2TxAttributes::new();
        if let Some(v) = self.integrator_account_index {
            attrs = attrs.set(attribute_type::INTEGRATOR_ACCOUNT_INDEX, v)?;
        }
        if let Some(v) = self.integrator_taker_fee {
            attrs = attrs.set(attribute_type::INTEGRATOR_TAKER_FEE, v as i64)?;
        }
        if let Some(v) = self.integrator_maker_fee {
            attrs = attrs.set(attribute_type::INTEGRATOR_MAKER_FEE, v as i64)?;
        }
        if let Some(v) = self.skip_nonce {
            attrs = attrs.set(attribute_type::SKIP_TX_NONCE, v as i64)?;
        }
        if let Some(v) = self.cancel_all_market_index {
            attrs = attrs.set(attribute_type::CANCEL_ALL_MARKET_INDEX, v as i64)?;
        }
        if let Some(v) = self.self_trade_behavior_mode {
            attrs = attrs.set(attribute_type::SELF_TRADE_BEHAVIOR_MODE, v as i64)?;
        }
        if let Some(v) = self.self_trade_equality_mode {
            attrs = attrs.set(attribute_type::SELF_TRADE_EQUALITY_MODE, v as i64)?;
        }
        Ok(attrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_attributes_passthrough() {
        let tx_hash = Fp5Element::from_uint64_array([1, 2, 3, 4, 5]);
        let attrs = L2TxAttributes::new();
        assert!(attrs.is_empty());
        assert_eq!(attrs.aggregate(tx_hash), tx_hash.to_bytes_le());
    }

    #[test]
    fn non_empty_attributes_change_hash() {
        let tx_hash = Fp5Element::from_uint64_array([1, 2, 3, 4, 5]);
        let attrs = L2TxAttributesBuilder::new()
            .integrator(42, 1000, 2000)
            .build()
            .unwrap();
        assert!(!attrs.is_empty());
        assert_ne!(attrs.aggregate(tx_hash), tx_hash.to_bytes_le());
    }

    #[test]
    fn fees_without_integrator_rejected() {
        // set() accepts the taker fee on its own (range ok)...
        let with_fee = L2TxAttributes::new()
            .set(attribute_type::INTEGRATOR_TAKER_FEE, 100)
            .unwrap();
        // ...but validate() enforces the cross-field rule.
        assert!(
            with_fee.validate().is_err(),
            "fees without an integrator account index must be rejected"
        );

        // Adding the integrator index makes it valid.
        let valid = with_fee
            .set(attribute_type::INTEGRATOR_ACCOUNT_INDEX, 42)
            .unwrap();
        assert!(valid.validate().is_ok());
    }

    #[test]
    fn too_many_attributes_rejected() {
        let attrs = L2TxAttributes::new()
            .set(attribute_type::SKIP_TX_NONCE, 1)
            .unwrap()
            .set(attribute_type::SELF_TRADE_BEHAVIOR_MODE, 1)
            .unwrap()
            .set(attribute_type::SELF_TRADE_EQUALITY_MODE, 0)
            .unwrap()
            .set(attribute_type::CANCEL_ALL_MARKET_INDEX, 0)
            .unwrap()
            .set(attribute_type::INTEGRATOR_ACCOUNT_INDEX, 5)
            .unwrap();
        let res = attrs.validate();
        assert!(res.is_err(), "5 attributes should exceed the limit");
    }
}
