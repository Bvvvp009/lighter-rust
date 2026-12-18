//! The fixed-base fast path must be bit-identical to the generic ladder.
//!
//! `Point::mul_generator` exists purely as an optimisation: a precomputed table
//! of `{1..15}·16^i·G` replaces the doubling ladder inside `Point::mul`. Any
//! divergence is a correctness bug that would show up as signatures the
//! sequencer rejects — with no local symptom, because the signature is still
//! self-consistent, just for the wrong point.
//!
//! These tests assert equivalence directly, so the optimisation can be changed
//! (or removed) without relying on the Go reference vectors to notice.

use goldilocks_crypto::{Point, ScalarField};

/// Compare by encoded bytes: the projective representations differ legitimately
/// between the two accumulation orders, but the affine point must not.
fn assert_same_point(scalar: &ScalarField, label: &str) {
    let generic = Point::generator().mul(scalar).encode().to_bytes_le();
    let fixed = Point::mul_generator(scalar).encode().to_bytes_le();
    assert_eq!(
        hex::encode(generic),
        hex::encode(fixed),
        "mul_generator diverged from mul for {label}"
    );
}

#[test]
fn matches_on_small_scalars() {
    // Small values exercise the leading-zero-nibble path, where the accumulator
    // stays neutral for many iterations — the case most likely to expose a
    // degenerate-point bug in `add_affine`.
    for value in 0u64..300 {
        assert_same_point(&ScalarField::from_u64(value), &format!("{value}"));
    }
}

#[test]
fn matches_on_nibble_boundaries() {
    // 16, 17, 255, 256, ... — where the active nibble index shifts.
    for shift in 0u32..12 {
        let base = 1u64 << (shift * 4);
        for delta in [0u64, 1, 15] {
            let value = base.wrapping_add(delta);
            if value == 0 {
                continue;
            }
            assert_same_point(&ScalarField::from_u64(value), &format!("{value}"));
        }
    }
}

#[test]
fn matches_on_random_scalars() {
    // Full-width scalars populate all 80 table positions.
    for i in 0..64 {
        let scalar = ScalarField::sample_crypto();
        assert_same_point(&scalar, &format!("random #{i}"));
    }
}

#[test]
fn is_deterministic() {
    let scalar = ScalarField::sample_crypto();
    let a = Point::mul_generator(&scalar).encode().to_bytes_le();
    let b = Point::mul_generator(&scalar).encode().to_bytes_le();
    assert_eq!(a, b);
}

#[test]
fn table_is_built_once_and_thread_safe() {
    // Concurrent first-use must not race the OnceLock into building twice or
    // observing a half-built table.
    let handles: Vec<_> = (0..16)
        .map(|i| {
            std::thread::spawn(move || {
                let scalar = ScalarField::from_u64(1_000 + i);
                Point::mul_generator(&scalar).encode().to_bytes_le()
            })
        })
        .collect();

    let from_threads: Vec<[u8; 40]> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    for (i, bytes) in from_threads.iter().enumerate() {
        let expected = Point::generator()
            .mul(&ScalarField::from_u64(1_000 + i as u64))
            .encode()
            .to_bytes_le();
        assert_eq!(bytes, &expected, "thread {i} diverged");
    }
}
