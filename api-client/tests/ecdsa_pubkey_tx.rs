//! Conformance for the ECDSA key-registration transaction (tx type 54).
//!
//! Vectors minted from **lighter-go PR #107** (`dec4062`), calling its
//! `ConstructChangeECDSAPubKeyTx`. These assert the parts that are wire-visible
//! and therefore unrecoverable if they drift: the Poseidon2 element ordering
//! (which produces the signed hash), the derived signature, the L1 body string,
//! and the fact that `PubKey` serializes as a **number array**.

use api_client::tx::requests::{
    ecdsa_pub_key_field_elements, ChangeEcdsaPubKeyTx, ECDSA_PUB_KEY_LEN,
};
use api_client::tx::{L1SignatureBody, TxInfo};
use serde_json::Value;
use signer::KeyManager;

const VECTORS: &str = include_str!("../../testdata/ecdsa_vectors.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("vectors must parse")
}

fn build_tx(v: &Value) -> ChangeEcdsaPubKeyTx {
    let t = &v["tx54_json"];
    let pub_key_bytes = hex::decode(t["pub_compressed_hex"].as_str().unwrap()).unwrap();
    let pub_key: [u8; ECDSA_PUB_KEY_LEN] = pub_key_bytes.as_slice().try_into().expect("33 bytes");

    let mut tx = ChangeEcdsaPubKeyTx::new(pub_key);
    tx.common.account_index = t["account_index"].as_i64().unwrap();
    tx.common.api_key_index = t["api_key_index"].as_u64().unwrap() as u8;
    tx.common.nonce = Some(t["nonce"].as_i64().unwrap());
    tx.common.expired_at = t["expired_at"].as_i64().unwrap();
    tx
}

/// The nine pubkey elements: eight reversed big-endian limbs of `x`, then parity.
#[test]
fn pub_key_field_elements_layout() {
    let v = vectors();
    let tx = build_tx(&v);
    let elements = ecdsa_pub_key_field_elements(&tx.pub_key);
    assert_eq!(elements.len(), 9, "8 x-coordinate limbs + parity");

    // Round-trip the limbs back to the x-coordinate to prove the reversal is
    // lossless and correctly ordered.
    let mut limbs: Vec<u32> = elements[..8].iter().map(|e| e.0 as u32).collect();
    limbs.reverse();
    let mut x = Vec::new();
    for limb in limbs {
        x.extend_from_slice(&limb.to_be_bytes());
    }
    assert_eq!(
        x,
        tx.pub_key[1..].to_vec(),
        "x-coordinate limbs must reconstruct pub_key[1..]"
    );

    // SEC1 prefix 0x02 / 0x03 carries the y-parity.
    let expected_parity = u64::from(tx.pub_key[0] == 0x03);
    assert_eq!(elements[8].0, expected_parity);
}

/// The signed 40-byte hash must match the reference byte-for-byte — this is the
/// assertion that catches any reordering of the Poseidon2 elements.
#[test]
fn message_hash_matches_go() {
    let v = vectors();
    let t = &v["tx54_json"];

    for (label, chain_id, expected) in [
        (
            "testnet",
            t["chain_id"].as_u64().unwrap() as u32,
            t["msg_hash_hex"].as_str().unwrap(),
        ),
        (
            "mainnet",
            t["chain_id_mainnet_304"]["chain_id"].as_u64().unwrap() as u32,
            t["chain_id_mainnet_304"]["msg_hash_hex"].as_str().unwrap(),
        ),
    ] {
        let tx = build_tx(&v);
        assert_eq!(
            hex::encode(tx.message_hash(chain_id)),
            expected,
            "tx54 hash mismatch on {label}"
        );
    }
}

/// Signing that hash with the ECDSA key must reproduce the reference signature.
#[test]
fn signature_matches_go() {
    let v = vectors();
    let t = &v["tx54_json"];
    let chain_id = t["chain_id"].as_u64().unwrap() as u32;

    let tx = build_tx(&v);
    let key = KeyManager::from_hex(v["key"]["priv_hex"].as_str().unwrap()).unwrap();
    let signature = key.sign(&tx.message_hash(chain_id)).expect("signs");

    assert_eq!(signature.len(), 64, "ECDSA L2 signature is 64 bytes");
    assert_eq!(
        hex::encode(signature.as_bytes()),
        t["sig64_hex"].as_str().unwrap()
    );
}

/// The L1 registration body carries `expired at` + `chainId` and omits the
/// "Only sign this message..." suffix that the Schnorr body has.
#[test]
fn l1_signature_body_matches_go() {
    let v = vectors();
    let t = &v["tx54_json"];
    let chain_id = t["chain_id"].as_u64().unwrap() as u32;

    let tx = build_tx(&v);
    assert_eq!(
        tx.l1_signature_body(chain_id),
        t["l1_signature_body"].as_str().unwrap()
    );
}

/// `PubKey` must be a 33-element JSON number array, and `L1Sig` must always be
/// present (empty string when unset) — both differ from the base64 convention
/// used by the other transactions.
#[test]
fn pub_key_serializes_as_number_array() {
    let v = vectors();
    let tx = build_tx(&v);
    let json = tx.to_tx_json("SIG");

    let pub_key = json["PubKey"]
        .as_array()
        .expect("PubKey must be a JSON array");
    assert_eq!(pub_key.len(), ECDSA_PUB_KEY_LEN);
    assert!(
        pub_key.iter().all(|n| n.is_u64()),
        "PubKey entries must be numbers, not base64"
    );

    // And the numbers must equal the bytes of the compressed key.
    let expected: Vec<u64> = tx.pub_key.iter().map(|b| *b as u64).collect();
    let actual: Vec<u64> = pub_key.iter().map(|n| n.as_u64().unwrap()).collect();
    assert_eq!(
        actual, expected,
        "PubKey numbers must be the raw compressed bytes"
    );

    assert_eq!(
        json["L1Sig"].as_str(),
        Some(""),
        "L1Sig must be present even when unset"
    );
    assert!(
        json["L2TxAttributes"].is_null(),
        "attributes serialize as null, matching Go"
    );
    assert_eq!(json["Nonce"].as_i64(), Some(42));
}

/// A malformed pubkey must be rejected before it can be signed and sent.
#[test]
fn rejects_uncompressed_or_degenerate_pub_keys() {
    let mut tx = ChangeEcdsaPubKeyTx::new([0u8; ECDSA_PUB_KEY_LEN]);
    assert!(tx.validate().is_err(), "all-zero pubkey must be rejected");

    tx.pub_key = [0u8; ECDSA_PUB_KEY_LEN];
    tx.pub_key[0] = 0x04; // uncompressed marker
    assert!(tx.validate().is_err(), "uncompressed SEC1 must be rejected");

    tx.pub_key[0] = 0x02; // valid prefix, but x is still zero
    assert!(tx.validate().is_err(), "zero x-coordinate must be rejected");
}
