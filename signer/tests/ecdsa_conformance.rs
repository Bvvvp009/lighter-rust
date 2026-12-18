//! Byte-exact conformance against the reference ECDSA implementation.
//!
//! The vectors in `data/ecdsa_vectors.json` were minted by building
//! **lighter-go PR #107** (`dec40624c3af1e15d527c2ba6436f6df8968514a`) — the
//! branch implementing the ECDSA API keys that are now live on testnet — and
//! calling its own exported `ECDSASigningHash` / `ConstructAuthToken` /
//! `ConstructChangeECDSAPubKeyTx` functions.
//!
//! secp256k1 signing with RFC 6979 is deterministic, so these are exact
//! assertions rather than "looks plausible" checks. If a signature here ever
//! stops matching, the signer is producing transactions the sequencer will
//! reject — most likely because the EIP-191 prefix length or the `s`
//! normalisation changed.
//!
//! The reference commit is pinned deliberately: when the upstream branch moves,
//! regenerate the vectors and diff them. A diff here is a wire-format change,
//! which is exactly the thing that must not slip through unnoticed.

use serde_json::Value;
use signer::{eip191_digest, EcdsaKey, KeyKind, KeyManager};

const VECTORS: &str = include_str!("../../testdata/ecdsa_vectors.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("vectors must parse")
}

fn hex_field(value: &Value, field: &str) -> Vec<u8> {
    let raw = value[field]
        .as_str()
        .unwrap_or_else(|| panic!("vector field `{field}` must be a string"));
    hex::decode(raw).unwrap_or_else(|e| panic!("vector field `{field}` is not valid hex: {e}"))
}

/// The 33-byte compressed SEC1 public key must match the Go derivation exactly,
/// otherwise key registration (`L2ChangeECDSAPubKey`) registers a key the
/// sequencer cannot match against our signatures.
#[test]
fn public_key_matches_go_derivation() {
    let v = vectors();
    let key = EcdsaKey::from_bytes(&hex_field(&v["key"], "priv_hex")).expect("valid test key");
    let expected = v["key"]["pub_compressed_hex"].as_str().unwrap();

    assert_eq!(hex::encode(key.public_key_compressed()), expected);
    assert_eq!(
        hex::encode(
            KeyManager::new(&hex_field(&v["key"], "priv_hex"))
                .unwrap()
                .public_key_bytes()
        ),
        expected
    );
}

/// EIP-191 digest for the 40-byte L2 message hash: prefix length must be `40`.
#[test]
fn l2_digests_match_go() {
    let v = vectors();
    for case in v["l2_signing"].as_array().expect("l2_signing array") {
        let msg_hash = hex_field(case, "msg_hash_hex");
        assert_eq!(msg_hash.len(), 40, "L2 message hash must be 40 bytes");
        assert_eq!(
            hex::encode(eip191_digest(&msg_hash)),
            case["digest_hex"].as_str().unwrap(),
            "digest mismatch for {}",
            case["label"].as_str().unwrap_or("unlabelled")
        );
    }
}

/// The 64-byte `r‖s` (recovery id trimmed) must be byte-identical to
/// go-ethereum's output.
#[test]
fn l2_signatures_are_byte_exact() {
    let v = vectors();
    let key = EcdsaKey::from_bytes(&hex_field(&v["key"], "priv_hex")).expect("valid test key");

    for case in v["l2_signing"].as_array().expect("l2_signing array") {
        let msg_hash = hex_field(case, "msg_hash_hex");
        let sig = key.sign_l2_hash(&msg_hash).expect("signs");
        assert_eq!(
            sig.len(),
            64,
            "ECDSA L2 signature must be 64 bytes (r||s, v trimmed)"
        );
        assert_eq!(
            hex::encode(sig),
            case["sig64_hex"].as_str().unwrap(),
            "signature mismatch for {}",
            case["label"].as_str().unwrap_or("unlabelled")
        );
    }
}

/// Auth tokens use EIP-191 over the **raw** `deadline:account:apiKeyIndex`
/// string, so the prefix length varies with the string. Getting this wrong
/// (e.g. hard-coding `\n40`) produces tokens the server rejects — this test is
/// the guard against that, and it covers 1- and 2-digit lengths.
#[test]
fn auth_tokens_are_byte_exact() {
    let v = vectors();
    let key_manager =
        KeyManager::from_hex(v["key"]["priv_hex"].as_str().unwrap()).expect("valid key");

    for case in v["auth_token"].as_array().expect("auth_token array") {
        let message = case["message"].as_str().unwrap();
        let mut parts = message.split(':');
        let deadline: i64 = parts.next().unwrap().parse().unwrap();
        let account_index: i64 = parts.next().unwrap().parse().unwrap();
        let api_key_index: u8 = parts.next().unwrap().parse().unwrap();
        assert!(
            parts.next().is_none(),
            "auth message must have exactly 3 fields"
        );

        assert_eq!(
            hex::encode(eip191_digest(message.as_bytes())),
            case["digest_hex"].as_str().unwrap(),
            "auth digest mismatch for {message}"
        );

        let token = key_manager
            .create_auth_token(deadline, account_index, api_key_index)
            .expect("auth token");
        assert_eq!(
            token,
            case["token"].as_str().unwrap(),
            "auth token mismatch for {message}"
        );

        // Suffix must be lowercase hex of the 64-byte signature — not base64.
        let suffix = token.rsplit(':').next().unwrap();
        assert_eq!(suffix.len(), 128, "auth token suffix must be 128 hex chars");
        assert!(suffix
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }
}

/// Key-scheme inference is length-only, so the length must be enforced exactly.
#[test]
fn key_scheme_dispatch_matches_protocol() {
    let v = vectors();
    let private_key = hex_field(&v["key"], "priv_hex");

    assert_eq!(private_key.len(), 32, "ECDSA keys are 32 bytes");
    assert_eq!(
        KeyManager::new(&private_key).unwrap().kind(),
        KeyKind::Ecdsa
    );

    let schnorr_bytes = [1u8; 40];
    assert_eq!(
        KeyManager::new(&schnorr_bytes).unwrap().kind(),
        KeyKind::Schnorr
    );

    for bad_len in [0usize, 31, 33, 39, 41, 64] {
        assert!(
            KeyManager::new(&vec![1u8; bad_len]).is_err(),
            "a {bad_len}-byte key must be rejected, not guessed at"
        );
    }
}
