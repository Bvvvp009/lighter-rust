use base64::Engine;
use signer::KeyManager;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::tx::{resolve_expired_at, L1SignatureBody, TxInfo};
use crate::{ApiError, Result};

/// Standalone signing client for auth-token, transaction signing, and L1
/// signature-body flows — with **no HTTP transport**.
///
/// Use this when you want to sign offline (e.g. on a separate machine, or to
/// hand a signed payload to a different transport). It mirrors the signing
/// surface of [`crate::LighterClient`] without the connection pool.
pub struct SignerClient {
    key_manager: KeyManager,
    account_index: i64,
    api_key_index: u8,
    chain_id: u32,
}

impl SignerClient {
    /// Create a signer client from an API private key and account metadata.
    /// `chain_id` is explicit (use [`crate::tx::constants::CHAIN_ID_MAINNET`]
    /// or [`crate::tx::constants::CHAIN_ID_TESTNET`]).
    pub fn new(
        private_key_hex: &str,
        account_index: i64,
        api_key_index: u8,
        chain_id: u32,
    ) -> Result<Self> {
        let key_manager = KeyManager::from_hex(private_key_hex)?;
        Ok(Self {
            key_manager,
            account_index,
            api_key_index,
            chain_id,
        })
    }

    /// The chain id this signer signs for.
    pub fn chain_id(&self) -> u32 {
        self.chain_id
    }

    /// Sign a pre-hashed 40-byte message with the key manager.
    /// Byte length identifies the scheme: 80 for Schnorr, 64 for ECDSA.
    pub fn sign(&self, message: &[u8; 40]) -> Result<Vec<u8>> {
        Ok(self.key_manager.sign(message)?.as_bytes().to_vec())
    }

    /// Sign a transaction **offline** (no network). The caller must supply the
    /// nonce (e.g. fetched separately). Identity (`account_index`/`api_key_index`)
    /// and `expired_at` are filled from this client / the default expiry, then
    /// the tx is validated, hashed, and signed. Returns the JSON payload
    /// (PascalCase, with `Sig`) ready to submit via any transport.
    pub fn sign_tx<T: TxInfo>(&self, tx: &mut T, nonce: i64) -> Result<serde_json::Value> {
        let message_hash = self.prepare_tx(tx, nonce)?;
        let signature = self.key_manager.sign(&message_hash)?;
        self.finalize_tx(tx, &signature)
    }

    /// Stage one of signing: validate, inject identity/nonce/expiry, and return the 40-byte message
    /// hash — but do not sign it.
    ///
    /// This exists so that N transactions can be hash-signed in **one** batched pass (see
    /// [`signer::SigningPool`]) instead of paying a separate signing round-trip each. The hash is
    /// identical to the one [`sign_tx`](Self::sign_tx) signs; `sign_tx` is literally
    /// `prepare_tx` + sign + `finalize_tx`, so the two paths cannot drift.
    ///
    /// Call [`finalize_tx`](Self::finalize_tx) with the signature once you have it.
    pub fn prepare_tx<T: TxInfo>(&self, tx: &mut T, nonce: i64) -> Result<[u8; 40]> {
        tx.validate().map_err(ApiError::Validation)?;
        tx.set_identity(self.account_index, self.api_key_index);
        tx.set_nonce(nonce);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
        tx.set_expired_at(resolve_expired_at(now, tx.expired_at()));
        Ok(tx.message_hash(self.chain_id))
    }

    /// Stage two of signing: render the submitted JSON using a signature over
    /// [`prepare_tx`](Self::prepare_tx)'s hash.
    ///
    /// The signature may come from anywhere — this client's own key, or a
    /// [`signer::SigningPool`] worker — because the hash it must match is fixed by the tx itself.
    pub fn finalize_tx<T: TxInfo>(
        &self,
        tx: &T,
        signature: &signer::Signature,
    ) -> Result<serde_json::Value> {
        let sig_base64 = base64::engine::general_purpose::STANDARD.encode(signature.as_bytes());
        Ok(tx.to_tx_json(&sig_base64))
    }

    /// Build the L1 (Ethereum) wallet signature body for a transaction that
    /// requires one (`ChangePubKey`, `Transfer`, `ApproveIntegrator`). Sign the
    /// returned string with the user's L1 wallet and attach the result as the
    /// tx's `l1_sig` before submitting.
    pub fn l1_signature_body<T: L1SignatureBody>(&self, tx: &T) -> String {
        tx.l1_signature_body(self.chain_id)
    }

    /// Build a Lighter auth token valid `expiry_seconds` from now.
    pub fn create_auth_token(&self, expiry_seconds: i64) -> Result<String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let deadline = now + expiry_seconds;
        Ok(self
            .key_manager
            .create_auth_token(deadline, self.account_index, self.api_key_index)?)
    }

    /// Return the configured account index.
    pub fn account_index(&self) -> i64 {
        self.account_index
    }

    /// Return the configured API key index.
    pub fn api_key_index(&self) -> u8 {
        self.api_key_index
    }

    /// Get public key bytes for key registration flows.
    /// 33-byte compressed SEC1 for ECDSA keys, 40-byte Fp5 encoding for Schnorr.
    pub fn public_key_bytes(&self) -> Vec<u8> {
        self.key_manager.public_key_bytes()
    }

    /// Which signature scheme the configured key uses.
    pub fn key_kind(&self) -> signer::KeyKind {
        self.key_manager.kind()
    }
}
