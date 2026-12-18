# Crypto Hardening Status

> **Honest status:** the `poseidon-hash` and `goldilocks-crypto` crates are
> **internally hardened and test-verified**. They have **not** been reviewed by
> an external, independent cryptography auditor. Treat them as such before
> relying on them for significant value.

This page replaces an earlier reference to a `docs/crypto-internal-audit-report.md`
file that did not exist in the repository. Rather than point at a missing
document, this page states plainly what hardening is present today and what an
external auditor should still check. For the audit-prep checklist, see
[Crypto Audit Readiness](./crypto-audit-readiness.md).

## What is in place

### Memory safety

- `#![forbid(unsafe_code)]` in both `poseidon-hash` and `goldilocks-crypto`.
- Secret material (`ScalarField`, `Goldilocks`, `Fp5Element`, `KeyPair`,
  `KeyManager`) derives `zeroize::Zeroize`.
- `crypto::keypair::KeyPair` and `signer::KeyManager` implement `Drop` to wipe
  the private scalar when dropped (deriving `Zeroize` alone does **not** run on
  drop — see review issue #2).
- `Debug` impls for `KeyPair` and `KeyManager` redact the private key.

### Constant-time / side-channel hygiene

- `ScalarField` equality uses `subtle::ConstantTimeEq` (`ct_eq`).
- `ScalarField::is_zero` is constant-time.
- The secret-scalar path in `Point::mul` uses constant-time `lookup_unsigned`
  (branchless `ct_select`).
- `ScalarField::select` and the affine-point lookup use branchless masking.

> Note: `Point::mul_add2` (used in **verification**, where `s` and `e` are public
> signature values) uses variable-time table indexing. This is acceptable
> because those scalars are not secret, and is documented on
> `Point::lookup_var_time`.

### Canonical encoding enforcement

- Private keys, nonces, and signature scalars are parsed as **canonical**
  little-endian bytes; non-canonical encodings are rejected with typed errors
  (`NonCanonicalScalar`, `ZeroScalar`).
- `message_to_fp5` rejects 40-byte messages whose 8-byte chunks exceed the
  Goldilocks modulus (`NonCanonicalMessage`), which prevents two distinct
  messages mapping to the same field element and breaking signature binding.
- `Goldilocks::to_bytes_le` / `from_bytes_le` and `Fp5Element` byte codecs
  enforce canonical representation.

### Compatibility with the reference signer

- Field arithmetic, Poseidon2 constants/rounds, ECgFp5 point arithmetic, and
  the Schnorr scheme are ports of `elliottech/poseidon_crypto` (the Go reference
  used by the Lighter sequencer).
- `Goldilocks::from_i64` intentionally performs the same raw `int64 → uint64`
  cast as Go's `GoldilocksField(int64Value)`, so signatures stay byte-identical
  across the Go, Python and Rust SDKs. `Goldilocks::from_signed_i64` is
  provided for callers who need the true modular representative instead.
- Go-reference vector tests live in `crypto/tests/go_reference_vectors.rs` and
  `poseidon-hash/tests/go_reference_vectors.rs`. The `tools/hash-verification`
  Go program is the source of those vectors.

### Test and fuzz surface

- Unit tests, property-style tests, Go reference-vector tests.
- libFuzzer targets: `crypto/fuzz/fuzz_targets/parse_and_verify.rs`,
  `poseidon-hash/fuzz/fuzz_targets/decode_and_merkle.rs`.
- Criterion benchmarks for hot crypto paths.

## What an external auditor should still review

1. Montgomery / scalar multiplication correctness and edge cases.
2. EC group law completeness and exceptional-case handling (e.g. point doubling
   vs. addition invariants — `Point::add` documents that it must not be used
   for doubling).
3. Point encoding/decoding soundness and subgroup assumptions.
4. Constant-time behaviour and timing side-channel exposure end-to-end.
5. Cross-language differential validation against the Go implementation and
   protocol test vectors, including every transaction type's hash element
   ordering.
6. libFuzzer / `cargo-fuzz` campaigns over public decoding and parsing
   surfaces.

## Reproducible verification

```bash
cargo test -p goldilocks-crypto --all-targets
cargo test -p poseidon-hash --all-targets
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
```

## Sign-off position

Internally hardened and test-verified. **Not** externally audited. An
independent review is recommended before broad production promotion.