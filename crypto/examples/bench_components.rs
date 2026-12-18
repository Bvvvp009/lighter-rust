//! Where the signing time actually goes — per-component microbenchmark.
//!
//! Answers "what should we optimize next?" with measurements instead of intuition.
//! Every component of `sign()` is timed in isolation, so the numbers add up to the
//! total and any remaining gap is visible.
//!
//! ```bash
//! cargo run --release -p goldilocks-crypto --example bench_components
//! # custom sample count (default 100_000):
//! BENCH_N=20000 cargo run --release -p goldilocks-crypto --example bench_components
//! ```

use std::hint::black_box;
use std::time::Instant;

use goldilocks_crypto::schnorr::{sign, sign_with_nonce, Point};
use goldilocks_crypto::ScalarField;
use poseidon_hash::hash_to_quintic_extension;

/// Same pinned key as the other harnesses (40-byte Schnorr API key).
const PRIV_HEX: &str =
    "7b8e46924496e80d67db041f74591ba780c7cd2c6e4872ed60077c7c0b769bf5fb20cb5ae69dc921";
/// Same pinned canonical 40-byte message hash.
const HASH_HEX: &str =
    "4e44c5b57ad54f8038d6c278274b9fedd306f094f09f206ba3b27295896af86c3b1630503526febf";

fn bench<T>(label: &str, n: usize, mut f: impl FnMut() -> T) -> f64 {
    // Warm up (not timed).
    for _ in 0..(n / 50).max(1_000) {
        black_box(f());
    }
    let mut samples = Vec::with_capacity(n);
    for _ in 0..n {
        let t0 = Instant::now();
        black_box(f());
        samples.push(t0.elapsed().as_nanos() as u64);
    }
    samples.sort_unstable();
    let pick = |p: f64| samples[(((p / 100.0) * ((n - 1) as f64)).round() as usize).min(n - 1)];
    let p50 = pick(50.0) as f64 / 1000.0;
    let p99 = pick(99.0) as f64 / 1000.0;
    let total: u64 = samples.iter().sum();
    let mean = total as f64 / n as f64 / 1000.0;
    println!("{label:<38} p50 {p50:>9.2} us   p99 {p99:>9.2} us   mean {mean:>9.2} us");
    mean
}

fn main() {
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);

    let priv_bytes = hex::decode(PRIV_HEX).expect("priv hex");
    let hash_bytes = hex::decode(HASH_HEX).expect("hash hex");
    let hash: [u8; 40] = hash_bytes.as_slice().try_into().expect("40-byte hash");
    let mut fp5 = [poseidon_hash::Goldilocks::from_canonical_u64(0); 5];
    for (i, chunk) in hash.chunks(8).enumerate() {
        let mut b = [0u8; 8];
        b.copy_from_slice(chunk);
        fp5[i] = poseidon_hash::Goldilocks::from_canonical_u64(u64::from_le_bytes(b));
    }
    let fp5_el = poseidon_hash::Fp5Element(fp5);
    let scalar = ScalarField::from_fp5_element(&fp5_el);
    let nonce_bytes = hex::decode(PRIV_HEX).expect("nonce hex");

    println!("=== Schnorr sign() component breakdown — {n} samples ===");
    println!("Modelled scope: crypto only (no tx hashing, no JSON, no HTTP)\n");

    let mul_gen = bench("Point::mul_generator (the EC math)", n, || {
        Point::mul_generator(&scalar)
    });
    let sample = bench(
        "ScalarField::sample_crypto (CSPRNG)",
        n,
        ScalarField::sample_crypto,
    );
    let from_fp5 = bench("ScalarField::from_fp5_element", n, || {
        ScalarField::from_fp5_element(&fp5_el)
    });
    let poseidon = bench("hash_to_quintic_extension (Poseidon2)", n, || {
        let mut pre = [poseidon_hash::Goldilocks::from_canonical_u64(0); 10];
        pre[0] = fp5[0];
        hash_to_quintic_extension(&pre)
    });
    let with_nonce = bench("sign_with_nonce (no CSPRNG)", n, || {
        sign_with_nonce(&priv_bytes, &hash, &nonce_bytes).expect("sign")
    });
    let full = bench("sign() — full", n, || {
        sign(&priv_bytes, &hash).expect("sign")
    });

    println!();
    println!("share of sign() (mean-based):");
    let pct = |v: f64| v / full * 100.0;
    println!("  mul_generator            {:.1}%", pct(mul_gen));
    println!("  sample_crypto            {:.1}%", pct(sample));
    println!("  from_fp5_element         {:.1}%", pct(from_fp5));
    println!("  Poseidon2 challenge      {:.1}%", pct(poseidon));
    println!(
        "  sign_with_nonce total    {:.1}%  (so ~{:.1}% is scalar plumbing beyond the three above)",
        pct(with_nonce),
        pct(with_nonce) - pct(mul_gen) - pct(from_fp5) - pct(poseidon)
    );
    println!("  sign() total             {:.1}%", pct(full));
    println!();
    println!("  CSPRNG fraction of sign: {:.1}%", pct(sample));
    println!(
        "  EC math fraction of sign: {:.1}%  <- the only large term",
        pct(mul_gen)
    );
}
