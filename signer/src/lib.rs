use goldilocks_crypto::{Goldilocks, ScalarField};
use thiserror::Error;
use zeroize::Zeroize;

/// Pre-build the constant tables Schnorr signing needs.
///
/// Building the fixed-base table costs about **1.7 ms**; paying it lazily means
/// the very first signature absorbs it, which is invisible in a long-running
/// process but dominant in a one-shot CLI that signs a single transaction.
///
/// Call this once at startup if you sign more than a handful of transactions or
/// care about the tail of the first one. Do **not** call it in a process that
/// signs exactly once and exits: the build costs more than it saves. Idempotent
/// and safe to call from several threads.
///
/// ECDSA keys do not need this — secp256k1 has a precomputed generator table in
/// the curve crate already.
pub fn warmup() {
    goldilocks_crypto::warmup_fixed_base();
}

/// Builds the Schnorr constant tables on a detached background thread.
///
/// The table costs ~1.8 ms to build and is paid by the first signature, so a process that
/// starts trading immediately absorbs it on its first order. This moves that cost off the
/// latency-critical path: by the time the first order is ready to sign, the work is usually
/// already done.
///
/// Why this is safe to call from anywhere, including a constructor:
///
/// * The table lives in a `OnceLock`, so concurrent callers block on the first build and then
///   see it instantly — it cannot be built twice or observed half-built.
/// * It performs no I/O, reads no environment, and touches no credentials.
/// * A spawn failure is not an error: the first signature then pays the build exactly as it
///   would have without this call.
///
/// Does nothing for ECDSA keys — secp256k1 already ships a precomputed generator table.
pub fn warmup_in_background() {
    static SPAWNED: std::sync::Once = std::sync::Once::new();
    SPAWNED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("lighter-signer-warmup".to_string())
            .spawn(warmup);
    });
}

pub mod ecdsa;
pub mod network;
pub mod pool;

pub use ecdsa::{
    eip191_digest, EcdsaError, EcdsaKey, ECDSA_L1_SIGNATURE_LENGTH, ECDSA_PRIVATE_KEY_LENGTH,
    ECDSA_PUBLIC_KEY_LENGTH, ECDSA_SIGNATURE_LENGTH,
};
pub use network::{check_scheme, Network, SchemeCheck, SchemeSupport};
pub use pool::{physical_cores, recommended_threads, SigningPool};

/// Length of an ECgFp5 Schnorr private key.
pub const SCHNORR_PRIVATE_KEY_LENGTH: usize = 40;
/// Length of a Schnorr public key (opaque Fp5 encoding).
pub const SCHNORR_PUBLIC_KEY_LENGTH: usize = 40;
/// Length of an ECgFp5 Schnorr L2 signature.
pub const SCHNORR_SIGNATURE_LENGTH: usize = 80;
/// Length of an L1 (secp256k1) signature: `r‖s‖v`.
pub const L1_SIGNATURE_LENGTH: usize = 65;

#[derive(Error, Debug)]
pub enum SignerError {
    #[error("Crypto error: {0}")]
    Crypto(#[from] goldilocks_crypto::CryptoError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("System time error: {0}")]
    SystemTime(#[from] std::time::SystemTimeError),
    #[error("Hex decode error: {0}")]
    HexDecode(#[from] hex::FromHexError),
    #[error("ECDSA error: {0}")]
    Ecdsa(#[from] EcdsaError),
    #[error(
        "unsupported private key length {0}: expected 32 bytes (ECDSA/secp256k1) or 40 bytes (Schnorr)"
    )]
    UnsupportedPrivateKeyLength(usize),
    #[error("signing pool error: {0}")]
    PoolWorker(String),
}

pub type Result<T> = std::result::Result<T, SignerError>;

/// Which signature scheme an API key uses.
///
/// Lighter accepts both; the wire value (0/1) is what the sequencer reports as
/// `key_type` on an API-key record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyKind {
    /// ECgFp5 Schnorr — 40-byte private key, 80-byte signature. Being deprecated.
    Schnorr,
    /// secp256k1 ECDSA — 32-byte private key, 64-byte signature. The current default.
    Ecdsa,
}

impl KeyKind {
    /// Infer the scheme from the decoded private-key length.
    ///
    /// This is the only signal the protocol gives us client-side: 32 bytes means
    /// ECDSA, 40 means Schnorr, anything else is an error. There is no version
    /// byte and no forward-compatibility margin, so an unrecognised length is
    /// rejected loudly rather than guessed at.
    pub fn from_private_key_len(len: usize) -> Option<Self> {
        match len {
            ECDSA_PRIVATE_KEY_LENGTH => Some(Self::Ecdsa),
            SCHNORR_PRIVATE_KEY_LENGTH => Some(Self::Schnorr),
            _ => None,
        }
    }

    /// The sequencer's `key_type` value (`KeyTypeSchnorr = 0`, `KeyTypeECDSA = 1`).
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Schnorr => 0,
            Self::Ecdsa => 1,
        }
    }

    /// Reverse of [`KeyKind::as_u8`]. Unknown discriminators yield `None` so a
    /// future key type can be detected rather than silently mis-handled.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Schnorr),
            1 => Some(Self::Ecdsa),
            _ => None,
        }
    }

    /// Expected signature length for L2 transactions under this scheme.
    pub fn signature_len(self) -> usize {
        match self {
            Self::Schnorr => SCHNORR_SIGNATURE_LENGTH,
            Self::Ecdsa => ECDSA_SIGNATURE_LENGTH,
        }
    }

    /// Expected public-key length for this scheme.
    pub fn public_key_len(self) -> usize {
        match self {
            Self::Schnorr => SCHNORR_PUBLIC_KEY_LENGTH,
            Self::Ecdsa => ECDSA_PUBLIC_KEY_LENGTH,
        }
    }
}

impl std::fmt::Display for KeyKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Schnorr => f.write_str("schnorr"),
            Self::Ecdsa => f.write_str("ecdsa"),
        }
    }
}

/// A signature over an L2 transaction hash (or, for L1, an L1 body).
///
/// One type covers every length the protocol uses so that adding the L1
/// `r‖s‖v` form does not require widening call sites a second time. Signature
/// bytes are public data (they go on the wire), so they are deliberately **not**
/// zeroized — the risk here is an unexpected length, not disclosure, and
/// [`Signature`] makes the length explicit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signature {
    /// 80-byte ECgFp5 Schnorr signature.
    Schnorr([u8; SCHNORR_SIGNATURE_LENGTH]),
    /// 64-byte secp256k1 `r‖s` with the recovery id trimmed (L2 transactions
    /// and auth tokens).
    Ecdsa([u8; ECDSA_SIGNATURE_LENGTH]),
    /// 65-byte secp256k1 `r‖s‖v` for L1 signatures.
    EcdsaL1([u8; L1_SIGNATURE_LENGTH]),
}

impl Signature {
    /// The raw signature bytes as sent on the wire.
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Schnorr(bytes) => bytes,
            Self::Ecdsa(bytes) => bytes,
            Self::EcdsaL1(bytes) => bytes,
        }
    }

    /// Signature length in bytes (80, 64 or 65).
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    /// Always `false` — a signature is never empty. Present to satisfy clippy.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The signature scheme this signature belongs to.
    pub fn kind(&self) -> KeyKind {
        match self {
            Self::Schnorr(_) => KeyKind::Schnorr,
            Self::Ecdsa(_) | Self::EcdsaL1(_) => KeyKind::Ecdsa,
        }
    }
}

/// An ECgFp5 Schnorr signing key.
struct SchnorrKey {
    private_key: ScalarField,
}

impl Drop for SchnorrKey {
    fn drop(&mut self) {
        self.private_key.zeroize();
    }
}

enum Inner {
    Schnorr(SchnorrKey),
    Ecdsa(EcdsaKey),
}

/// Key management for L2 transaction signing and auth-token generation.
///
/// The scheme is inferred from the private-key length: 32 bytes selects
/// secp256k1 ECDSA, 40 bytes selects ECgFp5 Schnorr. See [`KeyKind`].
///
/// Lighter's web and mobile UIs now mint **ECDSA** keys by default and Schnorr
/// API keys are slated for deprecation, so loading a 40-byte key logs a warning.
/// Both schemes remain fully supported.
pub struct KeyManager {
    inner: Inner,
}

impl KeyManager {
    /// Build a key manager from raw private-key bytes.
    ///
    /// Dispatches on length: 32 bytes → ECDSA, 40 bytes → Schnorr. Any other
    /// length is an error rather than a guess.
    pub fn new(private_key_bytes: &[u8]) -> Result<Self> {
        match KeyKind::from_private_key_len(private_key_bytes.len()) {
            Some(KeyKind::Ecdsa) => Ok(Self {
                inner: Inner::Ecdsa(EcdsaKey::from_bytes(private_key_bytes)?),
            }),
            Some(KeyKind::Schnorr) => {
                log::warn!(
                    "loading a Schnorr (ECgFp5) API key: Lighter has deprecated Schnorr API keys \
                     and mints ECDSA keys by default. Migrate to a 32-byte ECDSA key before the \
                     Schnorr cutoff."
                );
                Self::new_schnorr(private_key_bytes).map(|key| Self {
                    inner: Inner::Schnorr(key),
                })
            }
            None => Err(SignerError::UnsupportedPrivateKeyLength(
                private_key_bytes.len(),
            )),
        }
    }

    fn new_schnorr(private_key_bytes: &[u8]) -> Result<SchnorrKey> {
        debug_assert_eq!(private_key_bytes.len(), SCHNORR_PRIVATE_KEY_LENGTH);
        let private_key = ScalarField::from_bytes_le(private_key_bytes)
            .map_err(|_| SignerError::UnsupportedPrivateKeyLength(private_key_bytes.len()))?;
        Ok(SchnorrKey { private_key })
    }

    /// Build from a hex private key, with or without a `0x` prefix.
    pub fn from_hex(hex_str: &str) -> Result<Self> {
        let hex_str = hex_str.strip_prefix("0x").unwrap_or(hex_str);
        let bytes = hex::decode(hex_str)?;
        Self::new(&bytes)
    }

    /// Generate a fresh random **Schnorr** key.
    ///
    /// Kept for backwards compatibility — new integrations should use
    /// [`KeyManager::generate_ecdsa`], which matches the default that Lighter's
    /// web and mobile UIs now produce. Note that ECDSA support currently covers
    /// testnet; check the target network before relying on it in production.
    pub fn generate() -> Self {
        Self::generate_schnorr()
    }

    /// Generate a fresh random ECgFp5 Schnorr key.
    pub fn generate_schnorr() -> Self {
        Self {
            inner: Inner::Schnorr(SchnorrKey {
                private_key: ScalarField::sample_crypto(),
            }),
        }
    }

    /// Generate a fresh random **ECDSA** key.
    ///
    /// This is the key type Lighter now creates by default.
    pub fn generate_ecdsa() -> Self {
        Self {
            inner: Inner::Ecdsa(EcdsaKey::generate()),
        }
    }

    /// Generate a key of an explicit scheme, avoiding the silent-default trap in
    /// either direction.
    pub fn generate_with_kind(kind: KeyKind) -> Self {
        match kind {
            KeyKind::Schnorr => Self::generate_schnorr(),
            KeyKind::Ecdsa => Self::generate_ecdsa(),
        }
    }

    /// Which scheme this key uses.
    pub fn kind(&self) -> KeyKind {
        match self.inner {
            Inner::Schnorr(_) => KeyKind::Schnorr,
            Inner::Ecdsa(_) => KeyKind::Ecdsa,
        }
    }

    /// `true` when this key uses a scheme Lighter has deprecated.
    pub fn is_deprecated_scheme(&self) -> bool {
        self.kind() == KeyKind::Schnorr
    }

    /// Public key bytes: 33-byte compressed SEC1 for ECDSA, 40-byte opaque Fp5
    /// encoding for Schnorr.
    pub fn public_key_bytes(&self) -> Vec<u8> {
        match &self.inner {
            Inner::Schnorr(key) => {
                use goldilocks_crypto::schnorr::Point;
                let generator = Point::generator();
                let public_point = generator.mul(&key.private_key);
                public_point.encode().to_bytes_le().to_vec()
            }
            Inner::Ecdsa(key) => key.public_key_compressed().to_vec(),
        }
    }

    /// Private key bytes: 32 for ECDSA, 40 for Schnorr.
    pub fn private_key_bytes(&self) -> Vec<u8> {
        match &self.inner {
            Inner::Schnorr(key) => key.private_key.to_bytes_le().to_vec(),
            Inner::Ecdsa(key) => key.private_key_bytes().to_vec(),
        }
    }

    /// Sign a 40-byte Poseidon2 L2 message hash.
    ///
    /// * Schnorr signs the hash directly.
    /// * ECDSA signs it through EIP-191 (`keccak256("\x19Ethereum Signed Message:\n40" ‖ hash)`)
    ///   and returns the 64-byte `r‖s` with the recovery id trimmed.
    pub fn sign(&self, message: &[u8; 40]) -> Result<Signature> {
        match &self.inner {
            Inner::Schnorr(key) => {
                let nonce_scalar = ScalarField::sample_crypto();
                let nonce_bytes = nonce_scalar.to_bytes_le();
                let pk_bytes = key.private_key.to_bytes_le();
                let signature =
                    goldilocks_crypto::sign_hashed_message(&pk_bytes, message, &nonce_bytes)?;
                let mut result = [0u8; SCHNORR_SIGNATURE_LENGTH];
                result.copy_from_slice(&signature);
                Ok(Signature::Schnorr(result))
            }
            Inner::Ecdsa(key) => Ok(Signature::Ecdsa(key.sign_l2_hash(message)?)),
        }
    }

    /// Build the auth token sent with authenticated requests.
    ///
    /// The two schemes sign **different things** here:
    ///
    /// * Schnorr Poseidon2-hashes `"deadline:account:apiKeyIndex"` and signs that 40-byte hash.
    /// * ECDSA signs the **raw string** through EIP-191, so the message length in the
    ///   prefix is the string's own length (it varies) — not 40.
    ///
    /// Both then append the signature as **lowercase hex**.
    pub fn create_auth_token(
        &self,
        deadline: i64,
        account_index: i64,
        api_key_index: u8,
    ) -> Result<String> {
        // Match Go: ConstructAuthToken format "deadline:account_index:api_key_index"
        let auth_data = format!("{}:{}:{}", deadline, account_index, api_key_index);

        match &self.inner {
            Inner::Schnorr(key) => {
                let elements = goldilocks_elements_from_bytes(auth_data.as_bytes());

                use poseidon_hash::hash_to_quintic_extension;
                let hash_fp5 = hash_to_quintic_extension(&elements);
                let message_bytes = hash_fp5.to_bytes_le();

                let nonce_scalar = ScalarField::sample_crypto();
                let nonce_bytes = nonce_scalar.to_bytes_le();
                let pk_bytes = key.private_key.to_bytes_le();
                let signature = goldilocks_crypto::sign_hashed_message(
                    &pk_bytes,
                    &message_bytes,
                    &nonce_bytes,
                )?;

                Ok(format!("{}:{}", auth_data, hex::encode(signature)))
            }
            Inner::Ecdsa(key) => {
                // ECDSA signs the raw string, not a Poseidon2 hash of it.
                let signature = key.sign_raw_message(auth_data.as_bytes())?;
                Ok(format!("{}:{}", auth_data, hex::encode(signature)))
            }
        }
    }
}

/// Convert arbitrary bytes to Goldilocks elements, matching Go's
/// `ArrayFromCanonicalLittleEndianBytes`: one little-endian `u64` per 8-byte
/// chunk, with the final partial chunk zero-padded.
fn goldilocks_elements_from_bytes(bytes: &[u8]) -> Vec<Goldilocks> {
    let mut elements = Vec::with_capacity(bytes.len().div_ceil(8));
    let mut i = 0;
    while i < bytes.len() {
        let next_start = (i + 8).min(bytes.len());
        let chunk = &bytes[i..next_start];

        let mut buf = [0u8; 8];
        buf[..chunk.len()].copy_from_slice(chunk);
        elements.push(Goldilocks::from_canonical_u64(u64::from_le_bytes(buf)));

        i = next_start;
    }
    elements
}

/// `Debug` for [`KeyManager`] never prints the private key.
impl std::fmt::Debug for KeyManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyManager")
            .field("kind", &self.kind().to_string())
            .field("public_key", &hex::encode(self.public_key_bytes()))
            .field("private_key", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatches_on_key_length() {
        assert_eq!(
            KeyManager::new(&[1u8; 32]).unwrap().kind(),
            KeyKind::Ecdsa,
            "32-byte keys are ECDSA"
        );
        assert_eq!(
            KeyManager::new(&[1u8; 40]).unwrap().kind(),
            KeyKind::Schnorr,
            "40-byte keys are Schnorr"
        );
        assert!(
            KeyManager::new(&[1u8; 33]).is_err(),
            "33 bytes is neither scheme"
        );
        assert!(KeyManager::new(&[]).is_err());
    }

    #[test]
    fn key_kind_wire_values_match_sequencer() {
        assert_eq!(KeyKind::Schnorr.as_u8(), 0);
        assert_eq!(KeyKind::Ecdsa.as_u8(), 1);
        assert_eq!(KeyKind::from_u8(0), Some(KeyKind::Schnorr));
        assert_eq!(KeyKind::from_u8(1), Some(KeyKind::Ecdsa));
        assert_eq!(
            KeyKind::from_u8(2),
            None,
            "unknown discriminator must not be guessed"
        );
    }

    #[test]
    fn ecdsa_signature_is_64_bytes_and_schnorr_is_80() {
        let ecdsa = KeyManager::new(&[5u8; 32]).unwrap();
        let sig = ecdsa.sign(&[0u8; 40]).unwrap();
        assert_eq!(sig.len(), 64);
        assert_eq!(sig.kind(), KeyKind::Ecdsa);

        let schnorr = KeyManager::new(&[5u8; 40]).unwrap();
        let sig = schnorr.sign(&[0u8; 40]).unwrap();
        assert_eq!(sig.len(), 80);
        assert_eq!(sig.kind(), KeyKind::Schnorr);
    }

    #[test]
    fn auth_tokens_differ_per_scheme() {
        let ecdsa = KeyManager::new(&[3u8; 32]).unwrap();
        let schnorr = KeyManager::new(&[3u8; 40]).unwrap();

        let ecdsa_token = ecdsa.create_auth_token(1_700_000_000_000, 42, 3).unwrap();
        let schnorr_token = schnorr.create_auth_token(1_700_000_000_000, 42, 3).unwrap();

        // Both are "<message>:<hex>" and must not leak the key.
        assert!(ecdsa_token.starts_with("1700000000000:42:3:"));
        assert!(schnorr_token.starts_with("1700000000000:42:3:"));

        // ECDSA suffix is 64 bytes ⇒ 128 hex chars; Schnorr is 80 ⇒ 160.
        assert_eq!(ecdsa_token.rsplit(':').next().unwrap().len(), 128);
        assert_eq!(schnorr_token.rsplit(':').next().unwrap().len(), 160);

        // Deterministic for ECDSA (RFC 6979), random for Schnorr.
        assert_eq!(
            ecdsa_token,
            ecdsa.create_auth_token(1_700_000_000_000, 42, 3).unwrap()
        );
    }

    #[test]
    fn public_key_lengths_are_scheme_specific() {
        assert_eq!(
            KeyManager::new(&[1u8; 32])
                .unwrap()
                .public_key_bytes()
                .len(),
            33
        );
        assert_eq!(
            KeyManager::new(&[1u8; 40])
                .unwrap()
                .public_key_bytes()
                .len(),
            40
        );
    }
}
