//! Persistent signing pool vs the two obvious alternatives.
//!
//! Signing is CPU-bound, so signing a batch faster means using more cores. There are three ways to
//! do that and only one of them is fast:
//!
//! 1. **Sequential** — one core, no coordination. The baseline.
//! 2. **Spawn per batch** (`std::thread::scope`) — correct, but pays thread creation on every
//!    batch. That cost is comparable to a signature for the small batches a market maker places.
//! 3. **Persistent pool** — threads created once, batch split across them, and the calling thread
//!    signs a slice itself instead of waiting on a reply.
//!
//! Run: `cargo run --release -p signer --example signing_pool`
//!
//! Environment:
//!   POOL_BATCH    hashes per batch          (default 8)
//!   POOL_ITERS    batches to time           (default 2000)
//!   POOL_THREADS  worker threads            (default: physical cores)

use signer::{recommended_threads, KeyManager, SigningPool};
use std::time::Instant;

/// The Schnorr key the cross-SDK benchmarks use — Schnorr is the expensive scheme, so it is where
/// parallelism has the most to recover.
const KEY_HEX: &str =
    "825ed9fde4a049e5eb4a0a31dd3cc53ac657e4e0171f44ae1224ad301f8e51af5c4bbcafa28e1b55";

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = ((sorted.len() - 1) as f64 * fraction).round() as usize;
    sorted[index]
}

fn report(label: &str, mut samples: Vec<f64>, hashes_per_batch: usize) {
    samples.sort_by(|a, b| a.partial_cmp(b).expect("no NaN"));
    let total: f64 = samples.iter().sum();
    let mean = total / samples.len() as f64;
    println!(
        "{label:<26} p50 {:>8.1}  p99 {:>8.1}  p99.9 {:>8.1}  mean {:>8.1} us/batch  {:>7.0} sig/s",
        percentile(&samples, 0.50),
        percentile(&samples, 0.99),
        percentile(&samples, 0.999),
        mean,
        (hashes_per_batch as f64 / mean) * 1e6,
    );
}

fn main() {
    let batch_size = env_usize("POOL_BATCH", 8).max(1);
    let iterations = env_usize("POOL_ITERS", 2_000).max(10);
    let threads = env_usize("POOL_THREADS", recommended_threads()).max(1);

    let pool = SigningPool::new(KeyManager::from_hex(KEY_HEX).expect("test key"), threads);
    let sequential_key = KeyManager::from_hex(KEY_HEX).expect("test key");

    let batches: Vec<Vec<[u8; 40]>> = (0..iterations)
        .map(|iteration| {
            (0..batch_size)
                .map(|order| {
                    let mut hash = [0u8; 40];
                    hash[0..8].copy_from_slice(&(iteration as u64).to_le_bytes());
                    hash[8..16].copy_from_slice(&(order as u64).to_le_bytes());
                    hash
                })
                .collect()
        })
        .collect();

    println!(
        "=== signing {batch_size} hashes per batch, {iterations} batches, {} workers (+ caller) ===",
        pool.threads()
    );
    println!(
        "logical cores {}, physical cores {}\n",
        {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        },
        signer::physical_cores()
    );

    // Warm the table and let the CPU ramp before timing anything.
    for batch in batches.iter().take(32) {
        let _ = pool.sign_batch(batch);
    }

    // 1. Sequential.
    let mut samples = Vec::with_capacity(iterations);
    let mut sink = 0usize;
    for batch in &batches {
        let start = Instant::now();
        for hash in batch {
            sink += sequential_key.sign(hash).expect("sign").len();
        }
        samples.push(start.elapsed().as_secs_f64() * 1e6);
    }
    report("sequential (1 core)", samples, batch_size);

    // 2. Spawn a thread per lane for every batch — what `std::thread::scope` costs.
    let lanes = pool.threads() + 1;
    let chunk = batch_size / lanes + usize::from(!batch_size.is_multiple_of(lanes));
    let mut samples = Vec::with_capacity(iterations);
    for batch in &batches {
        let key = KeyManager::from_hex(KEY_HEX).expect("test key");
        let start = Instant::now();
        // Joining is included in the measurement, because a real caller has to wait too.
        let signed = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .chunks(chunk.max(1))
                .map(|slice| {
                    let key = &key;
                    scope.spawn(move || {
                        slice
                            .iter()
                            .map(|hash| key.sign(hash).expect("sign").len())
                            .sum::<usize>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("lane joins"))
                .sum::<usize>()
        });
        sink += signed;
        samples.push(start.elapsed().as_secs_f64() * 1e6);
    }
    report("spawn per batch (scoped)", samples, batch_size);

    // 3. The pool.
    let mut samples = Vec::with_capacity(iterations);
    for batch in &batches {
        let start = Instant::now();
        let signatures = pool.sign_batch(batch).expect("batch signs");
        samples.push(start.elapsed().as_secs_f64() * 1e6);
        sink += signatures.iter().map(|s| s.len()).sum::<usize>();
    }
    report("persistent pool", samples, batch_size);

    // A single signature must not be penalised by the pool's existence.
    let mut samples = Vec::with_capacity(iterations);
    for batch in &batches {
        let start = Instant::now();
        sink += pool.sign(&batch[0]).expect("sign").len();
        samples.push(start.elapsed().as_secs_f64() * 1e6);
    }
    report("pool, single hash", samples, 1);

    println!("\n(checksum {sink} — keeps the work from being optimised away)");
}
