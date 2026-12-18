//! Offline BO tx signing conformance.
//!
//! BO orders are ordinary tx 14 payloads against the public event market id.
//! A maker-only API-key role is server-side; this test models key index 5 in the
//! hash and verifies the actual Schnorr signature locally. The gated live
//! example separately verifies that the configured key is listed as maker-only.

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::SignerClient;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use goldilocks_crypto::verify_signature;
use signer::KeyManager;

const SCHNORR_TEST_KEY: &str =
    "825ed9fde4a049e5eb4a0a31dd3cc53ac657e4e0171f44ae1224ad301f8e51af5c4bbcafa28e1b55";
const EXPECTED_HASH: &str =
    "a5090bdc84f06dfac1deac2a82012ccfaaf7e8d29bb3e60d57889e139bd7bb6d03169d4e4b6ef92e";
const ACCOUNT_INDEX: i64 = 1;
const MAKER_API_KEY_INDEX: u8 = 5;
const NONCE: i64 = 7;
const EXPIRED_AT: i64 = 1_700_000_000_000;
const ORDER_EXPIRY: i64 = 1_900_000_000_000;

#[test]
fn maker_key_signs_standard_tx14_for_binary_options_market() {
    let signer = SignerClient::new(
        SCHNORR_TEST_KEY,
        ACCOUNT_INDEX,
        MAKER_API_KEY_INDEX,
        CHAIN_ID_MAINNET,
    )
    .expect("test signer");
    let key = KeyManager::from_hex(SCHNORR_TEST_KEY).expect("test key");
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
        ORDER_EXPIRY,
    );
    tx.set_expired_at(EXPIRED_AT);

    assert!(
        tx.validate().is_ok(),
        "market 1001 must be accepted as a public market id"
    );
    let signed = signer.sign_tx(&mut tx, NONCE).expect("offline signature");
    let expected_hash = hex::decode(EXPECTED_HASH).expect("Go vector is hex");
    assert_eq!(tx.message_hash(CHAIN_ID_MAINNET).as_slice(), expected_hash);
    assert_eq!(signed["AccountIndex"], ACCOUNT_INDEX);
    assert_eq!(signed["ApiKeyIndex"], MAKER_API_KEY_INDEX);
    assert_eq!(signed["MarketIndex"], 1001);
    assert_eq!(signed["Nonce"], NONCE);
    assert_eq!(signed["Type"], ORDER_TYPE_LIMIT);
    assert_eq!(signed["TimeInForce"], TIME_IN_FORCE_POST_ONLY);

    let signature = STANDARD
        .decode(signed["Sig"].as_str().expect("base64 Sig"))
        .expect("valid base64 signature");
    assert_eq!(
        signature.len(),
        80,
        "mainnet Schnorr signatures are 80 bytes"
    );
    assert!(verify_signature(
        &signature,
        &tx.message_hash(CHAIN_ID_MAINNET),
        &key.public_key_bytes(),
    )
    .expect("signature verification runs"));
}
