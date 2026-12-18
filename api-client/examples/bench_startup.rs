//! Rust signer startup latency: cold + warm `SignerClient::new`.
//!
//! The main `bench_signer.rs` measures steady-state signing but does NOT measure
//! construction (it builds the signer once, untimed, before the loop). This
//! companion measures signer construction latency so the Rust SDK can be compared
//! against the Go/Python startup tables in RESULTS.md / LATENCY.md.
//!
//! Run: `cargo run --release -p api-client --example bench_startup`

use std::hint::black_box;
use std::time::{Duration, Instant};

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::SignerClient;

// Same 40-byte (80-hex) dummy key as bench_signer.rs. Not used on any network.
const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

fn main() {
    // Keep every constructed client alive so the optimizer cannot elide the
    // (side-effect-free) SignerClient::new calls.
    let mut clients: Vec<SignerClient> = Vec::with_capacity(101);

    // cold = first construction in this process (statically linked; no DLL, no aiohttp)
    let t0 = Instant::now();
    clients.push(SignerClient::new(DUMMY_KEY, 1, 0, CHAIN_ID_MAINNET).expect("SignerClient::new"));
    let cold = t0.elapsed();

    // warm = mean of 100 subsequent constructions
    let mut sum = Duration::ZERO;
    for _ in 0..100 {
        let t0 = Instant::now();
        clients
            .push(SignerClient::new(DUMMY_KEY, 1, 0, CHAIN_ID_MAINNET).expect("SignerClient::new"));
        sum += t0.elapsed();
    }
    let warm = sum / 100;

    let _ = black_box(&clients);

    // First signature in the process. This is where the fixed-base table for
    // Schnorr signing gets built (about 1 ms of named-curve preprocessing), so it
    // is reported separately from steady state: a long-running trader pays it once,
    // but a one-shot CLI process would feel it.
    let client = &clients[0];
    let hash = [7u8; 40];
    let t0 = Instant::now();
    let first_sig = client.sign(&hash).expect("sign");
    let first_sign = t0.elapsed();
    let t0 = Instant::now();
    let second_sig = client.sign(&hash).expect("sign");
    let warm_sign = t0.elapsed();
    assert_eq!(
        first_sig.len(),
        second_sig.len(),
        "both signatures must be the same scheme"
    );

    println!("=== Rust signer startup ===");
    println!("cold prepare   (import / DLL load) : N/A (statically linked, no DLL)");
    println!("cold construct (first SignerClient) : {:.2?}", cold);
    println!("warm construct (mean of 100)        : {:.2?}", warm);
    println!(
        "cold first sign                    : {:.2?}  (includes one-time table build)",
        first_sign
    );
    println!("  warm second sign                 : {:.2?}", warm_sign);
}
