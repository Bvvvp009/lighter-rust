//! True signer benchmark: 100k offline transaction signatures, sequential and
//! parallel (native OS threads), with a p50/p90/p95/p99/p99.9 table.
//!
//! What is measured per op: `SignerClient::sign_tx` on a `CreateOrderTx` —
//! i.e. validate → build Goldilocks elements → Poseidon2 `message_hash` →
//! Schnorr sign → `to_tx_json`. The nonce is supplied explicitly, so there is
//! **no network call** (no `nextNonce`). This isolates the signer's CPU cost.
//!
//! Signing is CPU-bound, so the parallel section uses real OS threads
//! (`std::thread::scope`), not async — that is the right tool for CPU-bound
//! parallelism. Run in release:
//!
//! ```bash
//! cargo run --release -p api-client --example bench_signer
//! # override:
//! BENCH_N=200000 BENCH_THREADS=16 cargo run --release -p api-client --example bench_signer
//! ```

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread;
use std::time::Instant;

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use api_client::SignerClient;

// A 40-byte (80-hex-char) dummy private key. Not used on any network.
const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

// Good-till-time orders require a non-zero `order_expiry` (0 is only legal for
// immediate-or-cancel). Any value in `[MinOrderExpiry, MaxOrderExpiry]` passes
// validation, and a constant keeps the clock out of the measured loop.
const ORDER_EXPIRY: i64 = 4_102_444_800_000; // 2100-01-01T00:00:00Z

fn build_tx(i: usize) -> CreateOrderTx {
    CreateOrderTx::new(
        0,        // market index
        i as i64, // client order index (varies so the compiler can't fold)
        10,       // base amount
        100,      // price
        false,    // buy
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false, // not reduce-only
        0,     // no trigger
        ORDER_EXPIRY,
    )
}

/// Sign one tx and black-box the result so the optimizer can't elide the work.
#[inline(always)]
fn sign_one(signer: &SignerClient, i: usize) {
    let mut tx = build_tx(i);
    // Explicit nonce => no `nextNonce` HTTP call. The hash + Schnorr sign is
    // the expensive part; the JSON Value construction is included (realistic).
    let signed = signer.sign_tx(&mut tx, i as i64).expect("sign_tx");
    let _ = black_box(signed);
    let _ = black_box(tx);
}

/// Sign one tx **and** serialize the POST body.
///
/// `sign_tx` returns a `serde_json::Value`; an HTTP client still has to render that to
/// a string before it goes on the wire. Go's `GetTxInfo` returns the marshalled bytes
/// and Python returns the decoded string, so comparing `sign_tx` alone against them
/// would hand Rust a handicap it does not have in practice.
#[inline(always)]
fn sign_one_post(signer: &SignerClient, i: usize) {
    let mut tx = build_tx(i);
    let signed = signer.sign_tx(&mut tx, i as i64).expect("sign_tx");
    let body = serde_json::to_string(&signed).expect("serialize POST body");
    let _ = black_box(body.len());
    let _ = black_box(tx);
}

fn run_sequential_post(n: usize, signer: &SignerClient) -> (Vec<u128>, std::time::Duration) {
    for i in 0..1_000.min(n) {
        sign_one_post(signer, i);
    }
    let mut samples = Vec::with_capacity(n);
    let start = Instant::now();
    for i in 0..n {
        let t0 = Instant::now();
        sign_one_post(signer, i);
        samples.push(t0.elapsed().as_nanos());
    }
    (samples, start.elapsed())
}

fn percentiles(mut samples: Vec<u128>) -> [u128; 6] {
    samples.sort_unstable();
    let n = samples.len();
    if n == 0 {
        return [0; 6];
    }
    let pick = |p: f64| -> u128 {
        let idx = ((p / 100.0) * (n as f64 - 1.0)).round() as usize;
        samples[idx.min(n - 1)]
    };
    [
        pick(50.0),
        pick(90.0),
        pick(95.0),
        pick(99.0),
        pick(99.9),
        pick(99.99),
    ]
}

/// `mean` in ns (u128 to avoid overflow on large sums).
fn mean_ns(samples: &[u128]) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    samples.iter().copied().sum::<u128>() / samples.len() as u128
}

/// Format nanoseconds as a human-friendly string.
fn fmt_ns(ns: u128) -> String {
    if ns < 1_000 {
        format!("{ns} ns")
    } else if ns < 1_000_000 {
        format!("{:.2} µs", ns as f64 / 1_000.0)
    } else {
        format!("{:.2} ms", ns as f64 / 1_000_000.0)
    }
}

fn run_sequential(n: usize, signer: &SignerClient) -> (Vec<u128>, std::time::Duration) {
    // Warm up (not timed) so branch predictors / caches are hot.
    for i in 0..1_000.min(n) {
        sign_one(signer, i);
    }

    let mut samples = Vec::with_capacity(n);
    let start = Instant::now();
    for i in 0..n {
        let t0 = Instant::now();
        sign_one(signer, i);
        samples.push(t0.elapsed().as_nanos());
    }
    (samples, start.elapsed())
}

fn run_parallel(
    n: usize,
    threads: usize,
    signer: &SignerClient,
) -> (Vec<u128>, std::time::Duration) {
    // Warm up on the main thread.
    for i in 0..1_000.min(n) {
        sign_one(signer, i);
    }

    let counter = AtomicUsize::new(0);
    let start = Instant::now();
    let per_thread: Vec<Vec<u128>> = thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut local: Vec<u128> = Vec::with_capacity(n / threads + 1);
                    loop {
                        let i = counter.fetch_add(1, Relaxed);
                        if i >= n {
                            break;
                        }
                        let t0 = Instant::now();
                        sign_one(signer, i);
                        local.push(t0.elapsed().as_nanos());
                    }
                    local
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("thread panicked"))
            .collect()
    });
    let elapsed = start.elapsed();

    let mut all = Vec::with_capacity(n);
    for v in per_thread {
        all.extend(v);
    }
    (all, elapsed)
}

fn print_row(label: &str, samples: &[u128], elapsed: std::time::Duration, threads: usize) {
    let [p50, p90, p95, p99, p999, p9999] = percentiles(samples.to_vec());
    let mean = mean_ns(samples);
    let min = samples.iter().copied().min().unwrap_or(0);
    let max = samples.iter().copied().max().unwrap_or(0);
    let ops = samples.len() as u64;
    let wall_s = elapsed.as_secs_f64();
    let ops_per_s = if wall_s > 0.0 {
        ops as f64 / wall_s
    } else {
        0.0
    };

    println!(
        "{label:<11} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>9} {:>10}",
        fmt_ns(p50),
        fmt_ns(p90),
        fmt_ns(p95),
        fmt_ns(p99),
        fmt_ns(p999),
        fmt_ns(p9999),
        fmt_ns(mean),
        fmt_ns(min),
        fmt_ns(max),
        format!("{:.2}s", wall_s),
        format!("{:.0}/s ({} threads)", ops_per_s, threads),
    );
}

fn main() {
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let threads: usize = std::env::var("BENCH_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        });

    let signer = SignerClient::new(DUMMY_KEY, 1, 0, CHAIN_ID_MAINNET).expect("signer");

    println!("=== Lighter signer benchmark ===");
    println!("operations: {n} | parallel threads: {threads} | chain_id: {CHAIN_ID_MAINNET}");
    println!("per-op = SignerClient::sign_tx(CreateOrderTx, explicit nonce) — no network");
    println!();

    let header = format!(
        "{:<11} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10} {:>9} {:>10}",
        "mode",
        "p50",
        "p90",
        "p95",
        "p99",
        "p99.9",
        "p99.99",
        "mean",
        "min",
        "max",
        "wall",
        "throughput"
    );
    println!("{header}");
    println!("{}", "-".repeat(header.len()));

    let (seq_samples, seq_elapsed) = run_sequential(n, &signer);
    print_row("sequential", &seq_samples, seq_elapsed, 1);

    let (post_samples, post_elapsed) = run_sequential_post(n, &signer);
    print_row("seq+POST", &post_samples, post_elapsed, 1);

    let (par_samples, par_elapsed) = run_parallel(n, threads, &signer);
    print_row("parallel", &par_samples, par_elapsed, threads);

    println!();
    let seq_ops_s = (n as f64) / seq_elapsed.as_secs_f64().max(1e-9);
    let par_ops_s = (n as f64) / par_elapsed.as_secs_f64().max(1e-9);
    let speedup = par_ops_s / seq_ops_s.max(1e-9);
    println!(
        "parallel speedup: {:.2}x ({} threads) — sequential {:.0}/s vs parallel {:.0}/s",
        speedup, threads, seq_ops_s, par_ops_s
    );
}
