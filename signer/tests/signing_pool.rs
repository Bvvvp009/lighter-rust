//! Correctness tests for [`signer::SigningPool`].
//!
//! The pool is a pure latency optimisation: it must return **exactly** what signing sequentially
//! would, in the same order. ECDSA is deterministic (RFC 6979), so byte equality is a complete
//! check. Schnorr draws a random nonce, so its output can only be checked by verifying each
//! signature against the public key.

use goldilocks_crypto::verify_signature;
use signer::{physical_cores, recommended_threads, KeyKind, KeyManager, SigningPool};

/// Well-known throwaway secp256k1 key (Anvil account 0). Never funded, never used on a network.
const ECDSA_TEST_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
/// The Schnorr key the Go reference vectors are generated with.
const SCHNORR_TEST_KEY: &str =
    "825ed9fde4a049e5eb4a0a31dd3cc53ac657e4e0171f44ae1224ad301f8e51af5c4bbcafa28e1b55";

fn ecdsa_key() -> KeyManager {
    KeyManager::from_hex(ECDSA_TEST_KEY).expect("valid ECDSA test key")
}

fn schnorr_key() -> KeyManager {
    KeyManager::from_hex(SCHNORR_TEST_KEY).expect("valid Schnorr test key")
}

fn hashes(count: usize) -> Vec<[u8; 40]> {
    (0..count)
        .map(|i| {
            let mut hash = [0u8; 40];
            hash[0] = i as u8;
            hash[1] = (i >> 8) as u8;
            hash[2] = (i >> 16) as u8;
            // Make each hash distinct in a second position too, so a lane mix-up cannot hide.
            hash[39] = 0xFFu8.wrapping_sub(i as u8);
            hash
        })
        .collect()
}

#[test]
fn batch_matches_sequential_in_order_for_every_size() {
    let reference_key = ecdsa_key();

    for threads in [1usize, 2, 3, 5] {
        let pool = SigningPool::new(ecdsa_key(), threads);
        assert_eq!(pool.threads(), threads);
        assert_eq!(pool.key_kind(), KeyKind::Ecdsa);

        // Includes the sizes that straddle lane boundaries: total == lanes, total == lanes + 1,
        // and totals that leave a short final slice.
        for count in 0..=(threads * 3 + 2) {
            let batch = hashes(count);
            let got = pool.sign_batch(&batch).expect("batch signs");

            // Sequential expectation from an independent key instance.
            let want: Vec<_> = batch
                .iter()
                .map(|hash| reference_key.sign(hash).expect("sequential sign"))
                .collect();

            assert_eq!(
                got.len(),
                count,
                "wrong signature count for {count} hashes / {threads} threads"
            );
            assert_eq!(
                got, want,
                "pool output differs from sequential for {count} hashes / {threads} threads"
            );
        }
    }
}

#[test]
fn sizes_one_and_zero_are_handled() {
    let pool = SigningPool::new(ecdsa_key(), 4);
    assert!(pool.sign_batch(&[]).expect("empty batch").is_empty());

    let batch = hashes(1);
    let got = pool.sign_batch(&batch).expect("single batch");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0], ecdsa_key().sign(&batch[0]).expect("sequential"));
    assert_eq!(got[0], pool.sign(&batch[0]).expect("inline sign"));
}

#[test]
fn large_batch_is_correct_and_ordered() {
    let pool = SigningPool::new(ecdsa_key(), 3);
    let batch = hashes(257);
    let got = pool.sign_batch(&batch).expect("batch signs");

    let reference_key = ecdsa_key();
    for (index, (signature, hash)) in got.iter().zip(batch.iter()).enumerate() {
        assert_eq!(
            *signature,
            reference_key.sign(hash).expect("sequential sign"),
            "position {index} is wrong — results were not reassembled by input order"
        );
    }
}

#[test]
fn schnorr_batch_signatures_all_verify() {
    // Schnorr nonces are random, so equality with a reference is impossible; verification is the
    // only meaningful check, and it must hold for every position in every lane.
    let key = schnorr_key();
    let public_key = key.public_key_bytes();

    let pool = SigningPool::new(key, 3);
    assert_eq!(pool.key_kind(), KeyKind::Schnorr);

    let batch = hashes(23);
    let signatures = pool.sign_batch(&batch).expect("batch signs");
    assert_eq!(signatures.len(), batch.len());

    for (index, (signature, hash)) in signatures.iter().zip(batch.iter()).enumerate() {
        let bytes = signature.as_bytes();
        assert_eq!(
            bytes.len(),
            80,
            "position {index} is not an 80-byte Schnorr sig"
        );
        let valid = verify_signature(bytes, hash, &public_key).expect("verification runs");
        assert!(
            valid,
            "Schnorr signature at position {index} does not verify"
        );
    }

    // Signatures over distinct messages must also be distinct (a stuck nonce or a lane aliasing
    // bug would collapse them).
    let mut unique: Vec<&[u8]> = signatures.iter().map(|s| s.as_bytes()).collect();
    unique.sort_unstable();
    let before = unique.len();
    unique.dedup();
    assert_eq!(
        unique.len(),
        before,
        "duplicate signatures across the batch"
    );
}

#[test]
fn concurrent_callers_each_get_correct_results() {
    // Two market makers sharing one pool is the realistic shape; the channels must not interleave.
    let pool = std::sync::Arc::new(SigningPool::new(ecdsa_key(), 4));

    let handles: Vec<_> = (0..8usize)
        .map(|worker| {
            let pool = std::sync::Arc::clone(&pool);
            let reference_key = KeyManager::from_hex(ECDSA_TEST_KEY).expect("key");
            std::thread::spawn(move || {
                let batch = hashes(16 + worker * 3);
                let got = pool.sign_batch(&batch).expect("batch signs");
                let want: Vec<_> = batch
                    .iter()
                    .map(|hash| reference_key.sign(hash).expect("sequential"))
                    .collect();
                assert_eq!(got, want, "concurrent caller {worker} got wrong results");
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("caller thread finished");
    }
}

#[test]
fn core_count_discovery_is_sane() {
    let logical = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let physical = physical_cores();

    assert!(physical >= 1, "physical core count must be at least 1");
    assert!(
        physical <= logical,
        "physical ({physical}) cannot exceed logical ({logical})"
    );
    assert_eq!(
        recommended_threads(),
        physical,
        "the default must follow the one-thread-per-physical-core rule"
    );
}

#[test]
fn debug_never_renders_key_material() {
    let rendered = format!("{:?}", SigningPool::new(ecdsa_key(), 2));
    assert!(
        rendered.contains("Ecdsa"),
        "expected the scheme: {rendered}"
    );
    assert!(
        rendered.contains("threads"),
        "expected the size: {rendered}"
    );
    // Neither the hex nor any run of the private scalar may appear.
    assert!(
        !rendered.contains("ac0974") && !rendered.contains("ac09"),
        "Debug output leaked key material: {rendered}"
    );

    let rendered = format!("{:?}", SigningPool::new(schnorr_key(), 1));
    assert!(!rendered.contains("825ed9") && !rendered.contains("825e"));
}

#[test]
fn zero_threads_falls_back_to_one() {
    // A caller passing 0 is asking for "serial"; give them a working pool rather than a panic.
    let pool = SigningPool::new(ecdsa_key(), 0);
    assert_eq!(pool.threads(), 1);
    let batch = hashes(3);
    let got = pool.sign_batch(&batch).expect("batch signs");
    assert_eq!(got.len(), 3);
}
