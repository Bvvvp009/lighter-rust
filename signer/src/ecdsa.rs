//! ECDSA (secp256k1) API-key support.
//!
//! Lighter's web and mobile UIs now mint **ECDSA API keys by default** (live on
//! testnet; Schnorr API keys are slated for deprecation). Both key types arrive
//! through the same private-key field, and the only client-side discriminator is
//! the decoded key length:
//!
//! | private key | scheme            | L2 signature                       |
//! |-------------|-------------------|------------------------------------|
//! | 32 bytes    | secp256k1 ECDSA   | 64-byte `r‖s`, recovery id trimmed |
//! | 40 bytes    | ECgFp5 Schnorr    | 80-byte                            |
//!
//! There are **two different EIP-191 constructions** here and confusing them
//! yields signatures the sequencer rejects:
//!
//! * **L2 transactions** sign the 40-byte Poseidon2 message hash through
//!   EIP-191, so the digest is
//!   `keccak256("\x19Ethereum Signed Message:\n40" ‖ hash)`.
//! * **Auth tokens** sign the *raw* `"deadline:account:apiKeyIndex"` string
//!   through EIP-191, so the decimal length in the prefix is the length of that
//!   string — it varies (e.g. `\n8` for `"1:2:3"`).
//!
//! Hard-coding `\n40` for both is the easiest way to mint tokens the server
//! rejects, so [`eip191_digest`] always derives the length from the message it
//! is handed rather than taking it as a parameter.
//!
//! Signing uses RFC 6979 deterministic nonces (matching go-ethereum's
//! `crypto.Sign`, which is libsecp256k1-backed), and the `ecdsa` crate
//! normalises `s` to the lower half of the curve order. Both are required for
//! byte-for-byte agreement with the reference implementation.

use k256::ecdsa::signature::hazmat::PrehashSigner;
use k256::ecdsa::{RecoveryId, Signature as K256Signature, SigningKey};
use sha3::{Digest, Keccak256};
use thiserror::Error;

/// Length of an ECDSA private key (secp256k1 scalar).
pub const ECDSA_PRIVATE_KEY_LENGTH: usize = 32;
/// Length of a compressed SEC1 public key (`02|03 ‖ x`).
pub const ECDSA_PUBLIC_KEY_LENGTH: usize = 33;
/// Length of an L2 ECDSA signature: `r‖s`, recovery id trimmed.
pub const ECDSA_SIGNATURE_LENGTH: usize = 64;

/// Length of an **L1** (Ethereum) signature: `r‖s‖v`. Unlike the L2 form the
/// recovery id is kept, because L1 verification recovers the signer.
pub const ECDSA_L1_SIGNATURE_LENGTH: usize = 65;

#[derive(Error, Debug)]
pub enum EcdsaError {
    #[error("invalid ECDSA private key length: expected 32 bytes, got {0}")]
    InvalidPrivateKeyLength(usize),
    #[error("invalid ECDSA private key: {0}")]
    InvalidPrivateKey(String),
    #[error("ECDSA signing failed: {0}")]
    SigningFailed(String),
}

/// EIP-191 (`personal_sign`) digest of an arbitrary message.
///
/// The decimal message length in the prefix is derived from `message` — never
/// hard-code it, because it differs between L2 hashes (always 40) and auth
/// token strings (variable).
pub fn eip191_digest(message: &[u8]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update(b"\x19Ethereum Signed Message:\n");
    hasher.update(message.len().to_string().as_bytes());
    hasher.update(message);
    hasher.finalize().into()
}

/// A secp256k1 signing key.
///
/// The inner [`SigningKey`] zeroizes its secret on drop, so no explicit `Drop`
/// impl is needed here (unlike the Schnorr [`ScalarField`], which needs one).
///
/// [`ScalarField`]: goldilocks_crypto::ScalarField
pub struct EcdsaKey {
    signing_key: SigningKey,
}

impl EcdsaKey {
    /// Build from a 32-byte big-endian private key.
    pub fn from_bytes(private_key_bytes: &[u8]) -> Result<Self, EcdsaError> {
        if private_key_bytes.len() != ECDSA_PRIVATE_KEY_LENGTH {
            return Err(EcdsaError::InvalidPrivateKeyLength(private_key_bytes.len()));
        }
        let signing_key = SigningKey::from_slice(private_key_bytes)
            .map_err(|e| EcdsaError::InvalidPrivateKey(e.to_string()))?;
        Ok(Self { signing_key })
    }

    /// Generate a fresh random key (cryptographically secure RNG).
    pub fn generate() -> Self {
        let signing_key = SigningKey::random(&mut k256::elliptic_curve::rand_core::OsRng);
        Self { signing_key }
    }

    /// The 32-byte big-endian private key. Handle with care.
    pub fn private_key_bytes(&self) -> [u8; ECDSA_PRIVATE_KEY_LENGTH] {
        self.signing_key.to_bytes().into()
    }

    /// The 33-byte compressed SEC1 public key (`02|03 ‖ x`).
    pub fn public_key_compressed(&self) -> [u8; ECDSA_PUBLIC_KEY_LENGTH] {
        let point = self.signing_key.verifying_key().to_encoded_point(true);
        let bytes = point.as_bytes();
        debug_assert_eq!(bytes.len(), ECDSA_PUBLIC_KEY_LENGTH);
        let mut out = [0u8; ECDSA_PUBLIC_KEY_LENGTH];
        out.copy_from_slice(bytes);
        out
    }

    /// Sign a 40-byte Poseidon2 message hash as an L2 transaction signature.
    ///
    /// Applies EIP-191 over the 40-byte hash, then returns the 64-byte `r‖s`
    /// with the recovery id trimmed.
    pub fn sign_l2_hash(
        &self,
        message_hash: &[u8],
    ) -> Result<[u8; ECDSA_SIGNATURE_LENGTH], EcdsaError> {
        self.sign_eip191(message_hash)
    }

    /// Sign a raw message (auth tokens) as an EIP-191 `personal_sign`.
    ///
    /// The prefix length is derived from `message`, so a short
    /// `"1:2:3"` token signs over `\n5`, not `\n40`.
    pub fn sign_raw_message(
        &self,
        message: &[u8],
    ) -> Result<[u8; ECDSA_SIGNATURE_LENGTH], EcdsaError> {
        self.sign_eip191(message)
    }

    /// Sign an **L1** (Ethereum) message: `r‖s‖v`, 65 bytes, `v = 27 + recid`.
    ///
    /// This is the `L1Sig` field on key-registration transactions. It differs
    /// from [`sign_raw_message`](Self::sign_raw_message) in exactly one way — the
    /// recovery id is retained — but that difference is not cosmetic: L1
    /// verification recovers the signer from the signature instead of comparing
    /// against a known public key, so dropping `v` makes the signature
    /// unverifiable rather than merely unusual.
    ///
    /// `message` is the human-readable body (see
    /// [`L1SignatureBody`](../../api_client/tx/trait.L1SignatureBody.html)); the
    /// EIP-191 prefix and length are applied here, not by the caller.
    pub fn sign_l1_message_bytes(
        &self,
        message: &[u8],
    ) -> Result<[u8; ECDSA_L1_SIGNATURE_LENGTH], EcdsaError> {
        let digest = eip191_digest(message);
        let (signature, recovery_id) = self
            .signing_key
            .sign_prehash_recoverable(&digest)
            .map_err(|e| EcdsaError::SigningFailed(e.to_string()))?;
        let mut out = [0u8; ECDSA_L1_SIGNATURE_LENGTH];
        out[..64].copy_from_slice(&signature.to_bytes());
        // Ethereum convention: v is 27/28, not 0/1. The reference SDK emits 0x1b.
        out[64] = 27 + recovery_id.to_byte();
        Ok(out)
    }

    /// Sign an L1 message and return it as `0x`-prefixed lowercase hex — the
    /// exact string form the `L1Sig` JSON field expects.
    pub fn sign_l1_message(&self, message: &[u8]) -> Result<String, EcdsaError> {
        let bytes = self.sign_l1_message_bytes(message)?;
        Ok(format!("0x{}", hex::encode(bytes)))
    }

    /// Recover the signer's compressed public key from an L1 signature.
    ///
    /// Local self-check for the rotation flow: it proves the 65-byte signature we
    /// just produced recovers to our own key before the tx is submitted, which
    /// turns a silent server-side rejection into a local error.
    pub fn recover_l1_signer(
        message: &[u8],
        signature: &[u8; ECDSA_L1_SIGNATURE_LENGTH],
    ) -> Result<[u8; ECDSA_PUBLIC_KEY_LENGTH], EcdsaError> {
        let digest = eip191_digest(message);
        let sig = K256Signature::from_slice(&signature[..64])
            .map_err(|e| EcdsaError::SigningFailed(e.to_string()))?;
        let recovery_id = RecoveryId::from_byte(signature[64].wrapping_sub(27))
            .ok_or_else(|| EcdsaError::SigningFailed("invalid recovery id".to_string()))?;
        let verifying_key =
            k256::ecdsa::VerifyingKey::recover_from_prehash(&digest, &sig, recovery_id)
                .map_err(|e| EcdsaError::SigningFailed(e.to_string()))?;
        let point = verifying_key.to_encoded_point(true);
        let mut out = [0u8; ECDSA_PUBLIC_KEY_LENGTH];
        out.copy_from_slice(point.as_bytes());
        Ok(out)
    }

    fn sign_eip191(&self, message: &[u8]) -> Result<[u8; ECDSA_SIGNATURE_LENGTH], EcdsaError> {
        let digest = eip191_digest(message);
        // RFC 6979 deterministic nonce; `s` is normalised to the low half.
        let signature: K256Signature = self
            .signing_key
            .sign_prehash(&digest)
            .map_err(|e| EcdsaError::SigningFailed(e.to_string()))?;
        let bytes = signature.to_bytes();
        let mut out = [0u8; ECDSA_SIGNATURE_LENGTH];
        out.copy_from_slice(&bytes);
        Ok(out)
    }
}

impl std::fmt::Debug for EcdsaKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcdsaKey")
            .field("public_key", &hex::encode(self.public_key_compressed()))
            .field("private_key", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EIP-191 prefix length must be derived from the message, not hard-coded.
    #[test]
    fn eip191_prefix_length_varies_with_message() {
        // 40-byte L2 hash ⇒ "\n40"
        let hash = [0u8; 40];
        let mut expected = Keccak256::new();
        expected.update(b"\x19Ethereum Signed Message:\n40");
        expected.update(hash);
        assert_eq!(eip191_digest(&hash), <[u8; 32]>::from(expected.finalize()));

        // 5-byte auth string ⇒ "\n5", NOT "\n40"
        let short = b"1:2:3";
        let mut expected = Keccak256::new();
        expected.update(b"\x19Ethereum Signed Message:\n5");
        expected.update(short);
        assert_eq!(eip191_digest(short), <[u8; 32]>::from(expected.finalize()));
        assert_ne!(eip191_digest(short), eip191_digest(&[0u8; 5]));
    }

    #[test]
    fn rejects_wrong_key_length() {
        assert!(EcdsaKey::from_bytes(&[1u8; 40]).is_err());
        assert!(EcdsaKey::from_bytes(&[1u8; 31]).is_err());
        assert!(EcdsaKey::from_bytes(&[1u8; 32]).is_ok());
    }

    #[test]
    fn public_key_is_compressed_sec1() {
        let key = EcdsaKey::from_bytes(&[7u8; 32]).unwrap();
        let pubkey = key.public_key_compressed();
        assert_eq!(pubkey.len(), 33);
        assert!(
            pubkey[0] == 0x02 || pubkey[0] == 0x03,
            "must carry an SEC1 parity prefix"
        );
    }

    /// RFC 6979 makes signing deterministic — this is what lets us byte-diff
    /// against the Go reference implementation.
    #[test]
    fn signing_is_deterministic() {
        let key = EcdsaKey::from_bytes(&[9u8; 32]).unwrap();
        let hash = [3u8; 40];
        assert_eq!(
            key.sign_l2_hash(&hash).unwrap(),
            key.sign_l2_hash(&hash).unwrap()
        );
    }

    #[test]
    fn signature_is_64_bytes() {
        let key = EcdsaKey::from_bytes(&[11u8; 32]).unwrap();
        assert_eq!(key.sign_l2_hash(&[0u8; 40]).unwrap().len(), 64);
        assert_eq!(key.sign_raw_message(b"1:2:3").unwrap().len(), 64);
    }

    #[test]
    fn l1_signature_is_65_bytes_with_ethereum_v() {
        let key = EcdsaKey::generate();
        let body = b"Register Lighter Account

pubkey: 0x02";
        let sig = key.sign_l1_message_bytes(body).unwrap();
        assert_eq!(sig.len(), 65);
        // Ethereum uses 27/28, not the raw 0/1 recovery id.
        assert!(
            sig[64] == 27 || sig[64] == 28,
            "v must be 27 or 28, got {}",
            sig[64]
        );

        let hex_form = key.sign_l1_message(body).unwrap();
        assert!(hex_form.starts_with("0x"));
        assert_eq!(hex_form.len(), 2 + 130);
        assert_eq!(hex_form, hex_form.to_lowercase(), "hex must be lowercase");
    }

    #[test]
    fn l1_signature_recovers_to_the_signing_key() {
        let key = EcdsaKey::generate();
        let body = b"Register Lighter Account

nonce: 0x000000000000002a";
        let sig = key.sign_l1_message_bytes(body).unwrap();
        let recovered = EcdsaKey::recover_l1_signer(body, &sig).unwrap();
        assert_eq!(recovered, key.public_key_compressed());

        // A different message must not recover to the same key: this is what makes
        // the check meaningful rather than tautological.
        let other = EcdsaKey::recover_l1_signer(b"something else", &sig);
        assert!(other
            .map(|k| k != key.public_key_compressed())
            .unwrap_or(true));
    }

    #[test]
    fn l1_signature_keeps_low_s() {
        let key = EcdsaKey::generate();
        let sig = key.sign_l1_message_bytes(b"body").unwrap();
        // secp256k1 group order / 2, big-endian.
        let half = hex::decode("7FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF5D576E7357A4501DDFE92F46681B20A0")
            .unwrap();
        assert!(sig[32..64].to_vec() <= half, "s must be in the low half");
    }
}
