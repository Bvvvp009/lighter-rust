//! Equivalence tests for the scalar reduction and digit-splitting paths.
//!
//! `ScalarField::from_fp5_element` and `ScalarField::sample_crypto` used to build `BigUint`s on
//! every call. They now work directly on 5 little-endian limbs. These tests pin the new code
//! against a `BigUint` reference implementation of the *old* algorithm, so "faster" can never
//! quietly mean "different".
//!
//! The reduction is the delicate part: a 5-limb value is below 2^320 while `N` is 319 bits, so
//! the quotient is at most 3. The tests deliberately include values that require all three
//! subtractions, because a single-subtract implementation passes the small cases and fails here.

use goldilocks_crypto::{Fp5Element, Goldilocks, ScalarField};

/// `N` in big-endian hex — the scalar field order.
const ORDER_HEX: &str =
    "7ffffffd800000077ffffff1000000167fffffe6cfb80639e8885c39d724a09ce80fd996948bffe1";

fn order_biguint() -> num_bigint::BigUint {
    num_bigint::BigUint::from_bytes_be(&hex::decode(ORDER_HEX).expect("valid ORDER hex"))
}

/// The **old** `from_fp5_element`: assemble a BigUint, take it modulo `N`, convert to limbs.
fn reference_from_fp5_limbs(limbs: &[u64; 5]) -> [u64; 5] {
    let mut value = num_bigint::BigUint::from(0u64);
    for i in (0..5).rev() {
        value <<= 64;
        value += num_bigint::BigUint::from(limbs[i]);
    }
    let reduced = &value % order_biguint();

    let bytes = reduced.to_bytes_le();
    let mut out = [0u64; 5];
    for (i, chunk) in bytes.chunks(8).enumerate().take(5) {
        let mut limb_bytes = [0u8; 8];
        limb_bytes[..chunk.len()].copy_from_slice(chunk);
        out[i] = u64::from_le_bytes(limb_bytes);
    }
    out
}

fn to_fp5(limbs: &[u64; 5]) -> Fp5Element {
    let mut e = [Goldilocks::from_canonical_u64(0); 5];
    for (i, limb) in limbs.iter().enumerate() {
        e[i] = Goldilocks::from_canonical_u64(*limb);
    }
    Fp5Element(e)
}

/// The limbs of `N`, so the assembled value is just under `2^320` and needs 3 subtractions.
fn max_limbs() -> [u64; 5] {
    let bytes = order_biguint().to_bytes_le();
    let mut out = [0u64; 5];
    for (i, chunk) in bytes.chunks(8).enumerate().take(5) {
        let mut limb_bytes = [0u8; 8];
        limb_bytes[..chunk.len()].copy_from_slice(chunk);
        out[i] = u64::from_le_bytes(limb_bytes);
    }
    out
}

#[test]
fn matches_biguint_reference_on_edge_cases() {
    let n_limbs = max_limbs();
    let goldilocks_max = Goldilocks::MODULUS - 1;
    let mut cases: Vec<[u64; 5]> = vec![
        [0, 0, 0, 0, 0],
        [1, 0, 0, 0, 0],
        // Limbs must stay below the Goldilocks modulus to be a valid Fp5Element, so `u64::MAX` is
        // not a legal input here — `goldilocks_max` is the largest limb that is.
        [goldilocks_max, 0, goldilocks_max, 0, goldilocks_max],
        [0, goldilocks_max, 0, goldilocks_max, 0],
        [
            goldilocks_max,
            goldilocks_max,
            goldilocks_max,
            goldilocks_max,
            goldilocks_max,
        ],
        n_limbs,
        // N + 1, 2N and 3N territory: the values that need 1, 2 and 3 subtractions.
        {
            let mut v = n_limbs;
            v[0] += 1;
            v
        },
        max_limbs(),
    ];
    // Last-limb-heavy values approach 2^320 and therefore need the most subtractions.
    for last in 1..=5u64 {
        let mut v = [0u64; 5];
        // `/8` keeps `goldilocks_max / 8 * 5` below `u64::MAX`.
        v[4] = (goldilocks_max / 8) * last;
        cases.push(v);
    }

    for case in cases {
        let got = ScalarField::from_fp5_element(&to_fp5(&case));
        let want = reference_from_fp5_limbs(&case);
        assert_eq!(
            got.limbs(),
            want,
            "mismatch for input limbs {case:?} — reduction is not equivalent to the BigUint path"
        );
    }
}

#[test]
fn matches_biguint_reference_on_pseudorandom_limbs() {
    // Deterministic xorshift: reproducible failures, no dependency on `rand` internals.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    for _ in 0..3_000 {
        // Mask below the Goldilocks modulus so `from_canonical_u64` stays valid, while keeping
        // the top limb large enough to exercise the multi-subtraction path regularly.
        let mut limbs = [0u64; 5];
        for limb in limbs.iter_mut() {
            *limb = next() & 0xFFFF_FFFF_0000_0000;
        }
        let got = ScalarField::from_fp5_element(&to_fp5(&limbs));
        let want = reference_from_fp5_limbs(&limbs);
        assert_eq!(got.limbs(), want, "mismatch for limbs {limbs:?}");
    }
}

#[test]
fn from_fp5_output_is_always_canonical() {
    let goldilocks_max = Goldilocks::MODULUS - 1;
    for last in 0..=8u64 {
        let mut limbs = [0u64; 5];
        limbs[4] = (goldilocks_max / 8) * last;
        limbs[3] = goldilocks_max;
        let out = ScalarField::from_fp5_element(&to_fp5(&limbs));
        assert!(
            out.is_canonical(),
            "from_fp5_element produced a non-canonical scalar for {limbs:?}"
        );
    }
}

#[test]
fn sample_crypto_is_canonical_nonzero_and_varies() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..2_000 {
        let s = ScalarField::sample_crypto();
        assert!(s.is_canonical(), "sampled scalar must be < N");
        assert!(!s.is_zero(), "sampled scalar must not be zero");
        seen.insert(s.to_bytes_le());
    }
    // 2000 draws from a 319-bit space must not collide; a stuck RNG would show up here.
    assert_eq!(seen.len(), 2_000, "sampler returned duplicates");

    // The high limbs must actually vary — a sampler that only filled low bytes would still be
    // canonical and non-zero, but would be catastrophically insecure.
    let mut high_limb_values = std::collections::HashSet::new();
    for _ in 0..200 {
        high_limb_values.insert(ScalarField::sample_crypto().limbs()[4]);
    }
    assert!(
        high_limb_values.len() > 100,
        "top limb barely varies ({} distinct in 200 draws) — sampler is not filling 40 bytes",
        high_limb_values.len()
    );
}

#[test]
fn six_bit_digits_reassemble_to_the_scalar() {
    // The fixed-base window reads the nonce through `split_to_6bit_limbs`, whose windows straddle
    // 64-bit limb boundaries. A boundary bug there would still produce a plausible-looking point
    // multiplication, so this reconstructs the scalar from the digits and demands an exact match
    // rather than trusting that signing happens to work.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut cases: Vec<[u64; 5]> = vec![[0, 0, 0, 0, 0], [1, 0, 0, 0, 0], max_limbs(), {
        // `N - 1`: the largest scalar that can actually appear as a nonce.
        let mut v = max_limbs();
        v[0] -= 1;
        v
    }];
    for _ in 0..2_000 {
        let mut limbs = [0u64; 5];
        for limb in limbs.iter_mut() {
            *limb = next() & 0xFFFF_FFFF_0000_0000;
        }
        cases.push(limbs);
    }

    for limbs in cases {
        let scalar = ScalarField::from_fp5_element(&to_fp5(&limbs));
        let digits = scalar.split_to_6bit_limbs();

        assert_eq!(digits.len(), 54, "expected 54 six-bit digits");

        let mut rebuilt = num_bigint::BigUint::from(0u64);
        for digit in digits.iter().rev() {
            assert!(*digit < 64, "digit {digit} does not fit in 6 bits");
            rebuilt = rebuilt * 64u32 + num_bigint::BigUint::from(*digit);
        }

        let mut original = num_bigint::BigUint::from(0u64);
        for i in (0..5).rev() {
            original <<= 64;
            original += num_bigint::BigUint::from(scalar.limbs()[i]);
        }

        assert_eq!(
            rebuilt, original,
            "6-bit digits do not reassemble the scalar for limbs {limbs:?}"
        );
    }
}
