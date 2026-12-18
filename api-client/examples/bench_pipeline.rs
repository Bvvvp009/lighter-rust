//! Where one order submission's CPU time actually goes — a stage-by-stage
//! latency breakdown, in the same spirit as
//! `goldilocks-crypto/examples/bench_components.rs` but one layer up: the
//! `api-client` signing + wire-encoding path a live submit pays for.
//!
//! `bench_signer` answers "how many signatures per second". This answers
//! "which stage should I attack to make a single order faster", which is the
//! number that matters for reaction latency — a 50 µs signature is invisible
//! if 30 µs of JSON encoding sits on top of it, and vice versa.
//!
//! Stages, in the order a submit executes them:
//!
//! | stage | what it is |
//! |---|---|
//! | `clone` | copying the `CreateOrderTx` template (the caller's own cost) |
//! | `validate` | `TxInfo::validate` — field range + cross-field matrix |
//! | `hash_elements` | building the Goldilocks element vector (allocates) |
//! | `message_hash` | `hash_elements` + Poseidon2 → 40-byte hash + attributes |
//! | `sign` | `SignerClient::sign` — Schnorr `R = k·G`, `e`, `s` |
//! | `to_tx_json` | building the `serde_json::Value` submit payload |
//! | `wire_encode` | `serde_json::to_string` of that payload (the bytes sent) |
//! | `sign_tx` | `validate` + `message_hash` + `sign` + `to_tx_json` |
//! | `submit_cpu` | `sign_tx` + `wire_encode` — everything before the socket |
//! | `ws_frame` (1, 50) | building the `jsonapi/sendtx(batch)` frame text |
//! | `ws_frame_naive` (50) | the same 50-tx batch built the obvious way, for comparison |
//!
//! Run in **release**; debug numbers are meaningless here:
//!
//! ```bash
//! cargo run --release -p api-client --example bench_pipeline
//! BENCH_N=20000 cargo run --release -p api-client --example bench_pipeline
//! ```
//!
//! Every op uses an explicit nonce (no `nextNonce`, no network) and a fixed
//! dummy key. Nothing here touches a Lighter host.

use std::hint::black_box;
use std::time::Instant;

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::SignerClient;
use base64::Engine;

/// Same throwaway 40-byte Schnorr key as `bench_signer`; never used online.
const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

/// 2100-01-01T00:00:00Z. Good-till-time needs a non-zero expiry; a constant
/// keeps the clock out of the loop.
const ORDER_EXPIRY: i64 = 4_102_444_800_000;

fn template() -> CreateOrderTx {
    CreateOrderTx::new(
        0,
        0,
        1000,
        405000,
        true,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        ORDER_EXPIRY,
    )
}

struct Stats {
    p50: f64,
    p90: f64,
    p99: f64,
    mean: f64,
}

fn summarize(mut samples: Vec<u64>) -> Stats {
    samples.sort_unstable();
    let n = samples.len();
    let pick = |p: f64| samples[((p / 100.0) * ((n - 1) as f64)).round() as usize] as f64 / 1000.0;
    let total: u64 = samples.iter().sum();
    Stats {
        p50: pick(50.0),
        p90: pick(90.0),
        p99: pick(99.0),
        mean: total as f64 / n as f64 / 1000.0,
    }
}

/// Time `f` `n` times, after a warm-up the compiler cannot elide.
fn bench<T>(label: &str, n: usize, mut f: impl FnMut() -> T) -> Stats {
    for _ in 0..(n / 20).clamp(200, 5_000) {
        black_box(f());
    }
    let mut samples = Vec::with_capacity(n);
    for _ in 0..n {
        let start = Instant::now();
        black_box(f());
        samples.push(start.elapsed().as_nanos() as u64);
    }
    let stats = summarize(samples);
    println!(
        "{label:<16} p50 {:>8.2} µs   p90 {:>8.2} µs   p99 {:>8.2} µs   mean {:>8.2} µs",
        stats.p50, stats.p90, stats.p99, stats.mean
    );
    stats
}

fn main() {
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(20_000);

    let client = SignerClient::new(DUMMY_KEY, 1, 0, CHAIN_ID_MAINNET)
        .expect("dummy key is a valid 40-byte Schnorr key");

    // Fixed inputs for the isolated stages: one resolved hash and one signature
    // over it, both produced once and reused (that work is measured by its own
    // stages, so it must not leak into them).
    let mut fixed = template();
    let hash = client
        .prepare_tx(&mut fixed, 1)
        .expect("template validates");
    let signature = client.sign(&hash).expect("signs");
    let sig_b64 = base64::engine::general_purpose::STANDARD.encode(&signature);
    let payload: serde_json::Value = fixed.to_tx_json(&sig_b64);

    println!("=== Lighter submission latency breakdown ===");
    println!("operations per stage: {n} (release build only)");
    println!("tx: CreateOrder (type 14), explicit nonce, no network\n");

    let clone = bench("clone", n, || black_box(template()));

    let validate = bench("validate", n, || {
        black_box(fixed.validate()).expect("valid")
    });

    let hash_elements = bench("hash_elements", n, || {
        black_box(fixed.hash_elements(CHAIN_ID_MAINNET))
    });

    let message_hash = bench("message_hash", n, || {
        black_box(fixed.message_hash(CHAIN_ID_MAINNET))
    });

    let sign = bench("sign", n, || black_box(client.sign(&hash)).expect("signs"));

    let to_json = bench("to_tx_json", n, || black_box(fixed.to_tx_json(&sig_b64)));

    let encode = bench("wire_encode", n, || {
        black_box(serde_json::to_string(&payload)).expect("encodes")
    });

    let sign_tx = bench("sign_tx", n, || {
        let mut tx = template();
        black_box(client.sign_tx(&mut tx, 1)).expect("signs")
    });

    // Frame text for the WebSocket transport. The naive path is kept here as the
    // baseline the encoder replaced: an array of `String`s, `to_string` of that
    // array, a `json!` tree and `to_string` again.
    let batch: Vec<(u8, serde_json::Value)> = (0..50).map(|_| (14u8, payload.clone())).collect();
    let ws_frame_1 = bench("ws_frame(1)", n, || {
        black_box(api_client::encode_send_tx_frame("cli-1", 14, &payload)).expect("encodes")
    });
    let ws_frame_1_naive = bench("ws_frame1_naive", n, || {
        let frame = serde_json::json!({
            "type": "jsonapi/sendtx",
            "data": { "id": "cli-1", "tx_type": 14, "tx_info": payload.clone() },
        });
        black_box(serde_json::to_string(&frame)).expect("encodes")
    });
    let ws_frame_50 = bench("ws_frame(50)", n, || {
        black_box(api_client::encode_send_tx_batch_frame("cli-1", &batch)).expect("encodes")
    });
    let ws_frame_50_naive = bench("ws_frame50_naive", n, || {
        let mut tx_types: Vec<u8> = Vec::with_capacity(50);
        let mut tx_infos: Vec<String> = Vec::with_capacity(50);
        for (tx_type, tx_info) in &batch {
            tx_types.push(*tx_type);
            tx_infos.push(serde_json::to_string(tx_info).expect("encodes"));
        }
        let tx_types = serde_json::to_string(&tx_types).expect("encodes");
        let tx_infos = serde_json::to_string(&tx_infos).expect("encodes");
        let frame = serde_json::json!({
            "type": "jsonapi/sendtxbatch",
            "data": { "id": "cli-1", "tx_types": tx_types, "tx_infos": tx_infos },
        });
        black_box(serde_json::to_string(&frame)).expect("encodes")
    });

    let submit_cpu = bench("submit_cpu", n, || {
        let mut tx = template();
        let value = client.sign_tx(&mut tx, 1).expect("signs");
        black_box(serde_json::to_string(&value)).expect("encodes")
    });

    // The share table is the point of the whole exercise: it says what to fix.
    let accounted = message_hash.p50 + sign.p50 + to_json.p50 + encode.p50;
    println!("\n--- share of one submit's CPU path (p50) ---");
    let row = |label: &str, value: f64| {
        let share = if accounted > 0.0 {
            value / accounted * 100.0
        } else {
            0.0
        };
        println!("{label:<20} {value:>8.2} µs   {share:>5.1}%");
    };
    row("message_hash", message_hash.p50);
    row("  of which hash_elems", hash_elements.p50);
    row("sign", sign.p50);
    row("to_tx_json", to_json.p50);
    row("wire_encode", encode.p50);
    println!("{:<20} {:>8.2} µs", "accounted total", accounted);
    println!(
        "{:<20} {:>8.2} µs   (clone {:>5.2} µs, validate {:>5.2} µs)",
        "measured sign_tx", sign_tx.p50, clone.p50, validate.p50
    );
    println!(
        "{:<20} {:>8.2} µs   <- sign + encode, before the socket",
        "measured submit_cpu", submit_cpu.p50
    );

    println!(
        "
--- WebSocket frame text (p50) ---"
    );
    row("ws_frame (1 tx)", ws_frame_1.p50);
    row("ws_frame1_naive", ws_frame_1_naive.p50);
    row("ws_frame (50 tx)", ws_frame_50.p50);
    row("ws_frame_50 naive", ws_frame_50_naive.p50);
    println!(
        "{:<20} {:>8.2} µs   <- a `json!` envelope deep-copies the payload",
        "single envelope cost",
        ws_frame_1_naive.p50 - ws_frame_1.p50
    );
    println!(
        "{:<20} {:>8.2} µs   (parity: 50 serializations dominate the envelope)",
        "batch envelope cost",
        ws_frame_50_naive.p50 - ws_frame_50.p50
    );
}
