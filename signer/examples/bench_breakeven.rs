//! Break-even measurement: **fresh process, N signatures, cumulative time after each.**
//!
//! Companion to `bench-external/go/cmd/breakeven` (same pinned key, same pinned 40-byte hash).
//! Answers one question: from which signature onward is this SDK's cold-start advantage real?
//!
//! Run one fresh process per N — a warm process would hide the one-time cost being measured:
//!
//! ```bash
//! for n in 1 2 3 4 5 6 10 100 1000; do
//!   ./target/release/examples/bench_breakeven $n
//! done
//! ```

use std::time::Instant;

use signer::KeyManager;

/// Same pinned key as the Go harness (`bench-external/go/main.go`).
const API_PRIV_KEY_HEX: &str =
    "7b8e46924496e80d67db041f74591ba780c7cd2c6e4872ed60077c7c0b769bf5fb20cb5ae69dc921";

/// Same pinned canonical 40-byte message hash as the Go harness.
const FIXED_MSG_HASH_HEX: &str =
    "4e44c5b57ad54f8038d6c278274b9fedd306f094f09f206ba3b27295896af86c3b1630503526febf";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let n: usize = std::env::args()
        .nth(1)
        .map(|v| v.parse().expect("N must be a positive integer"))
        .unwrap_or(5);
    assert!(n >= 1, "N must be >= 1");

    let hash_bytes = hex::decode(FIXED_MSG_HASH_HEX)?;
    let hash: [u8; 40] = hash_bytes.as_slice().try_into().expect("40-byte hash");

    // Cold construction — no warmup(). This is what a fresh process actually pays.
    let t_construct = Instant::now();
    let key = KeyManager::from_hex(API_PRIV_KEY_HEX)?;
    let construct_us = t_construct.elapsed().as_secs_f64() * 1e6;

    let start = Instant::now();
    let mut after_first_us = 0.0;
    for i in 0..n {
        let sig = key.sign(&hash)?;
        assert_eq!(sig.len(), 80, "Schnorr signature is 80 bytes");
        if i == 0 {
            after_first_us = start.elapsed().as_secs_f64() * 1e6;
        }
    }
    let total_us = start.elapsed().as_secs_f64() * 1e6;
    let warm_us = if n > 1 {
        (total_us - after_first_us) / (n - 1) as f64
    } else {
        0.0
    };

    // Machine-readable: the driver script parses these six fields.
    println!(
        "rust n={n} construct_us={construct_us:.1} first_us={after_first_us:.1} \
         warm_us={warm_us:.1} total_us={total_us:.1} per_sig_us={:.1}",
        total_us / n as f64
    );
    Ok(())
}
