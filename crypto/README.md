# lighter-goldilocks-crypto

[![Crates.io](https://img.shields.io/crates/v/lighter-goldilocks-crypto.svg)](https://crates.io/crates/lighter-goldilocks-crypto)
[![docs.rs](https://docs.rs/lighter-goldilocks-crypto/badge.svg)](https://docs.rs/lighter-goldilocks-crypto)
[![License: MIT / Apache-2.0](https://img.shields.io/crates/lighter-goldilocks-crypto.svg)](LICENSE-MIT)

> ### ⚠️ NOT SECURITY AUDITED
> This library has **not** been independently security-audited. Do not use in
> production without a professional cryptographic review. See [Security](#-security).

Rust implementation of **ECgFp5 elliptic curve** operations and **Schnorr
signatures** over the Goldilocks prime field — the signing primitives the Lighter
Protocol uses. Uses [`poseidon-hash`](https://crates.io/crates/poseidon-hash) for
Poseidon2-based hashing.

The package is `lighter-goldilocks-crypto` and the library is `goldilocks_crypto`:

```rust
use goldilocks_crypto::KeyPair;
```

> **Not the `goldilocks-crypto` crate.** This is Lighter Protocol's ECgFp5/Schnorr
> implementation published under a Lighter-scoped name. It is unrelated to — and
> not a fork of — the separate `goldilocks-crypto` package on crates.io, which is
> owned by someone else and has a different API. Both exist; do not substitute one
> for the other.

---

## What's Inside

| Type | Description |
|------|-------------|
| `KeyPair` | Random or seed-derived key pair with Schnorr signing |
| `Signature` | Schnorr signature: point-encoded `R` and scalar `s`, 80 bytes |
| `ScalarField` | 255-bit scalar arithmetic for private keys and nonces |
| `Point` / `AffinePoint` | ECgFp5 curve point: `add`, `double`, scalar `mul`, `encode` |
| `WeierstrassPoint` | Alias of `Point` |
| `verify_all` | Verify many `(signature, message, public_key)` triples — sequential, not a randomised batch verifier |
| `warmup_fixed_base` | Build the 6-bit fixed-base table up front (~2 ms) so the first signature does not pay for it |

---

## ⚠️ Security

**This library has NOT been independently security-audited.**

- **Do not deploy to production** without a professional cryptographic review.
- Signature verification passes 84 internal tests but the code has not been
  formally audited.
- Private keys are zeroized on drop via the [`zeroize`](https://crates.io/crates/zeroize)
  crate, but side-channel resistance has not been formally evaluated.
- `#![forbid(unsafe_code)]` is set — no unsafe Rust is used.
- This is an unofficial open-source port and is **not affiliated with or endorsed
  by the Lighter Protocol team**.
- Use at your own risk.

---

## Installation

```toml
[dependencies]
lighter-goldilocks-crypto = "0.1"   # library name: goldilocks_crypto
```

`poseidon-hash` is pulled in transitively; add `poseidon-hash = "0.1"` yourself only
if you call it directly.

With optional serde:

```toml
[dependencies]
lighter-goldilocks-crypto = { version = "0.1", features = ["serde"] }
```

---

## Usage

### Generate a key pair

```rust
use goldilocks_crypto::KeyPair;

// Random key pair
let kp = KeyPair::generate();
println!("Public key (40 bytes): {:?}", kp.public_key_bytes());
```

### Deterministic key from seed

```rust
use goldilocks_crypto::KeyPair;

let seed = [0x42u8; 32];
let kp = KeyPair::from_seed(&seed).unwrap();
```

### Sign and verify

```rust
use goldilocks_crypto::{verify_signature, KeyPair};

let kp  = KeyPair::generate();
let msg = [0u8; 40]; // 40-byte message (Fp5 digest)

let sig = kp.sign(&msg).unwrap();                    // Signature
assert!(kp.verify(&sig, &msg).unwrap());

// Or from raw bytes: 80-byte signature, 40-byte message, 40-byte public key
let ok = verify_signature(sig.as_bytes(), &msg, &kp.public_key_bytes()).unwrap();
assert!(ok);
```

### Verifying many signatures

```rust
use goldilocks_crypto::{verify_all, KeyPair};

let mut signatures = Vec::new();
let mut messages = Vec::new();
let mut public_keys = Vec::new();

for i in 0u8..8 {
    let kp = KeyPair::generate();
    let mut msg = [0u8; 40];
    msg[0] = i;
    let sig = kp.sign(&msg).unwrap();
    signatures.push(sig.as_bytes().to_vec());
    messages.push(msg);
    public_keys.push(kp.public_key_bytes());
}

// `verify_all` is sequential verification, not a randomised batch verifier —
// the name says so on purpose. `batch_verify` is a deprecated alias.
assert!(verify_all(&signatures, &messages, &public_keys).unwrap());
```

### Low-level scalar / point operations

```rust
use goldilocks_crypto::{Point, ScalarField};

let sk = ScalarField::sample_crypto();
let pk = Point::generator().mul(&sk);
let enc = pk.encode(); // Fp5Element (40 bytes when serialised)
```

---

## Algorithm

| Property | Value |
|----------|-------|
| Curve | ECgFp5 over GF(p⁵), `p = 2⁶⁴ − 2³² + 1` |
| Signature scheme | Schnorr |
| Hash-to-scalar | Poseidon2 (via `poseidon-hash`) |
| Scalar field order | 255-bit prime |

---

## Running Tests

```bash
cargo test -p lighter-goldilocks-crypto --all-targets
```

Suites: unit tests in `src/`, plus `tests/security_tests.rs`, `tests/go_reference_vectors.rs`,
`tests/scalar_reduction.rs`, `tests/schnorr_determinism_test.rs` and `tests/fixed_base_test.rs`. The
last one pins the 6-bit fixed-base signing fast path bit-identical to the generic ladder — a failure
there means the fast path broke, not that the test is flaky.

---

## Features

| Feature | Default | Description |
|---------|---------|-------------|
| `serde` | no | `Serialize` / `Deserialize` for public types |

---

## License

Licensed under either of:

- [Apache License, Version 2.0](LICENSE-APACHE)
- [MIT License](LICENSE-MIT)

at your option.

## Contributing

Issues and pull requests are welcome.

