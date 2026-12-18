//! Transaction layer — a Rust port of `lighter-go`'s `TxInfo` model.
//!
//! Each Lighter transaction is a struct implementing [`TxInfo`]. The trait
//! supplies the tx-type code, the Goldilocks element vector to hash, the
//! per-tx validation, the attached [`L2TxAttributes`], and the JSON payload to
//! send. [`TxInfo::message_hash`] folds the attributes into the transaction
//! hash exactly like Go's `AggregateTxHash`, so signatures are byte-identical
//! to the Go SDK.
//!
//! [`crate::LighterClient::send_tx`] is the generic orchestration: validate →
//! resolve nonce (fresh `GET /nextNonce` when not supplied, matching Go) →
//! fill `expired_at` → `message_hash` → Schnorr-sign → `to_tx_json` → POST.
//!
//! See [`constants`] for protocol codes/limits, [`attributes`] for per-tx
//! attributes, [`l1`] for L1 wallet signature bodies, and [`validation`] for
//! the shared range checks.

// Lighter tx structs mirror Go's `L2*TxInfo` and naturally carry many fields;
// suppressing `too_many_arguments` keeps the constructors ergonomic.
#![allow(clippy::too_many_arguments)]

pub mod attributes;
pub mod constants;
pub mod l1;
pub mod requests;
pub mod validation;

pub use attributes::{L2TxAttributes, L2TxAttributesBuilder};
pub use l1::L1SignatureBody;
pub use requests::*;

use poseidon_hash::{hash_to_quintic_extension, Fp5Element, Goldilocks};
use serde_json::Value;

use self::constants::DEFAULT_EXPIRE_TIME_MS;

/// Common fields shared by every L2 transaction (Go embeds `L2TxAttributes`
/// and carries `AccountIndex`/`ApiKeyIndex`/`ExpiredAt`/`Nonce` on every
/// `L2*TxInfo`).
#[derive(Debug, Clone, Default)]
pub struct TxCommon {
    /// Sender account index (filled from the client).
    pub account_index: i64,
    /// Sender API key index (filled from the client).
    pub api_key_index: u8,
    /// Nonce. `None` or `Some(-1)` mean "fetch a fresh nonce from the API"
    /// (Go: `nil`/`-1`). Otherwise the value is used as-is.
    pub nonce: Option<i64>,
    /// Tx expiry (ms since epoch). `0` means "use the default
    /// (`now + DEFAULT_EXPIRE_TIME_MS`)".
    pub expired_at: i64,
    /// Per-tx attributes. Defaults to empty (leaves the tx hash unchanged).
    pub attributes: L2TxAttributes,
}

impl TxCommon {
    /// The first six hash elements every tx shares:
    /// `chainId, txType, nonce, expiredAt, accountIndex, apiKeyIndex`.
    pub fn common_elems(&self, chain_id: u32, tx_type: u8) -> Vec<Goldilocks> {
        vec![
            Goldilocks::from_canonical_u64(chain_id as u64),
            Goldilocks::from_canonical_u64(tx_type as u64),
            Goldilocks::from_i64(self.nonce.unwrap_or(0)),
            Goldilocks::from_i64(self.expired_at),
            Goldilocks::from_i64(self.account_index),
            Goldilocks::from_canonical_u64(self.api_key_index as u64),
        ]
    }

    /// Shared validation (account/apikey/nonce/expired_at). Called by every
    /// tx's `validate()`; tx-specific checks are added on top.
    pub fn common_validate(&self) -> Result<(), String> {
        validation::account_index(self.account_index)?;
        validation::api_key_index(self.api_key_index)?;
        // nonce is resolved by send_tx before it matters; validate the
        // explicit value if one was provided.
        if let Some(n) = self.nonce {
            if n != -1 {
                validation::nonce(n)?;
            }
        }
        validation::expired_at(self.expired_at)?;
        self.attributes.validate()
    }
}

/// A Lighter L2 transaction, porting Go's `TxInfo` interface.
///
/// Implementations build the hash element vector ([`TxInfo::hash_elements`]),
/// declare their tx-type code, validate their fields, and serialize to the
/// JSON payload the sequencer expects. The blanket [`TxInfo::message_hash`]
/// folds in [`L2TxAttributes`] exactly as Go's `AggregateTxHash` does.
pub trait TxInfo {
    /// Lighter tx-type code (e.g. [`constants::TX_TYPE_L2_CREATE_ORDER`]).
    fn tx_type(&self) -> u8;

    /// Validate all fields (shared + tx-specific), returning a human-readable
    /// error string. Called before signing/sending.
    fn validate(&self) -> Result<(), String>;

    /// The nonce intent: `None`/`Some(-1)` ⇒ fetch fresh; `Some(n)` ⇒ use `n`.
    fn nonce(&self) -> Option<i64>;

    /// Set the resolved nonce (called by `send_tx` after fetching).
    fn set_nonce(&mut self, nonce: i64);

    /// Inject the client's account/api-key identity (called by `send_tx`).
    fn set_identity(&mut self, account_index: i64, api_key_index: u8);

    /// The expiry timestamp (already resolved; `send_tx` fills the default).
    fn expired_at(&self) -> i64;

    /// Set the expiry timestamp (called by `send_tx` when defaulting).
    fn set_expired_at(&mut self, expired_at: i64);

    /// Per-tx attributes attached to this transaction.
    fn attributes(&self) -> &L2TxAttributes;

    /// The full Goldilocks element vector to hash (tx-type specific fields
    /// appended after the common six).
    fn hash_elements(&self, chain_id: u32) -> Vec<Goldilocks>;

    /// JSON payload to POST to `/api/v1/sendTx` (PascalCase, `Sig` filled with
    /// `sig_base64`).
    fn to_tx_json(&self, sig_base64: &str) -> Value;

    /// Final 40-byte signed message hash = `AggregateTxHash(txHash, attrHash)`.
    ///
    /// Empty attributes ⇒ `tx_hash` unchanged (matches Go). Non-empty ⇒
    /// `HashToQuinticExtension([txHash..., attrHash...])`.
    fn message_hash(&self, chain_id: u32) -> [u8; 40] {
        let tx_hash: Fp5Element = hash_to_quintic_extension(&self.hash_elements(chain_id));
        self.attributes().aggregate(tx_hash)
    }
}

/// Helper for implementations: resolve `expired_at`, defaulting `0` to
/// `now_ms + DEFAULT_EXPIRE_TIME_MS`.
pub fn resolve_expired_at(now_ms: i64, expired_at: i64) -> i64 {
    if expired_at == 0 {
        now_ms + DEFAULT_EXPIRE_TIME_MS
    } else {
        expired_at
    }
}
