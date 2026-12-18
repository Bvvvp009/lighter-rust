# lighter-signer

[![Crates.io](https://img.shields.io/crates/v/lighter-signer.svg)](https://crates.io/crates/lighter-signer)
[![docs.rs](https://docs.rs/lighter-signer/badge.svg)](https://docs.rs/lighter-signer)
[![License: MIT / Apache-2.0](https://img.shields.io/crates/lighter-signer.svg)](LICENSE-MIT)

Key management and transaction signing for the Lighter Protocol: both key schemes the venue accepts,
auth-token generation, L1 registration signatures, and a parallel signing pool.

The package is `lighter-signer` and the library is `signer`:

```rust
use signer::{KeyKind, KeyManager, Network};
```

> ### ⚠️ NOT SECURITY AUDITED
> This library is internally hardened and test-verified (see
> [`docs/crypto-hardening.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-hardening.md))
> but has **not** been independently audited. Use at your own risk.

---

## Install

```toml
[dependencies]
lighter-signer = "0.2"   # library name: signer
```

`lighter-goldilocks-crypto` and `poseidon-hash` are pulled in transitively — add them yourself only
if you call them directly:

```toml
lighter-goldilocks-crypto = "0.1"   # library name: goldilocks_crypto
poseidon-hash = "0.1"               # library name: poseidon_hash
```

---

## Key schemes

Lighter accepts two API-key schemes. They are **not** interchangeable, and a key of the wrong scheme
signs locally and is rejected on submit.

| Scheme | Private key | Public key | L2 signature | Auth-token signature |
|---|---|---|---|---|
| ECDSA (secp256k1) | 32 bytes | 33 bytes, compressed SEC1 | 64 bytes (`r‖s`, recovery id trimmed) | 64 bytes |
| Schnorr (ECgFp5) | 40 bytes | 40 bytes | 80 bytes | 80 bytes |

Dispatch is **by key length only**: 32 bytes selects ECDSA, 40 bytes selects Schnorr, anything else
is `SignerError::UnsupportedPrivateKeyLength` — never a guess.

| Network | L2 chain id | ECDSA accepted |
|---|---|---|
| Mainnet | 304 | **not yet** — Schnorr only for now |
| Testnet | 300 | yes |
| Robinhood | 466324 | unknown |
| RobinhoodTestnet | 300 | yes |

`Network::support_for(kind)` answers this in code, and
`KeyManager::warn_if_unsupported(chain_id)` logs and returns a `SchemeCheck` — advisory only, never
blocking; treat its `warning()` as a real defect signal.

### Creating keys

```rust
use signer::{KeyKind, KeyManager, Network};

// Pick the scheme the target network actually accepts: ECDSA where it is live,
// falling back to Schnorr (with a logged warning) where it is not.
let key = KeyManager::generate_for_chain(Network::Testnet.chain_id()); // ECDSA on testnet
assert_eq!(key.kind(), KeyKind::Ecdsa);

// Or state the scheme explicitly.
let schnorr = KeyManager::generate_with_kind(KeyKind::Schnorr);
let ecdsa   = KeyManager::generate_ecdsa();
```

`KeyManager::generate()` is the legacy Schnorr constructor, kept for backwards compatibility — do
not use it for new keys.

---

## Usage

### Load a key

```rust
use signer::KeyManager;

// From hex, with or without a `0x` prefix. 64 hex chars = 32 bytes = ECDSA,
// 80 hex chars = 40 bytes = Schnorr.
let key = KeyManager::from_hex("<API_PRIVATE_KEY_HEX>")?;

// From raw bytes (32 or 40).
let key = KeyManager::new(&private_key_bytes)?;

println!("scheme: {:?}", key.kind());
println!("public key: {}", hex::encode(key.public_key_bytes()));
```

`public_key_bytes()` returns 33 bytes for ECDSA or 40 for Schnorr; `private_key_bytes()` returns 32
or 40. Key material is zeroized on drop, and `Debug` redacts.

### Sign a 40-byte transaction hash

Every L2 transaction is first reduced to one 40-byte Poseidon2 hash; that hash is what gets signed.

```rust
let message: [u8; 40] = hash_bytes;
let signature = key.sign(&message)?;          // 80 bytes (Schnorr) or 64 bytes (ECDSA)
println!("{} bytes", signature.len());
```

* Schnorr signs the hash directly.
* ECDSA signs it through EIP-191 and returns `r‖s` with the recovery id trimmed — an L2 signature is
  64 bytes, an L1 signature keeps `v` and is 65 bytes.

### Auth tokens

```rust
use std::time::{SystemTime, UNIX_EPOCH};

let deadline = SystemTime::now()
    .duration_since(UNIX_EPOCH)?
    .as_secs() as i64
    + 600;

// Format: "deadline:account_index:api_key_index:signature_hex"
let token = key.create_auth_token(deadline, 361816, 4)?;
```

The two schemes sign **different things** here, and the crate handles it: Schnorr
Poseidon2-hashes `"deadline:account_index:api_key_index"` and signs the 40-byte result; ECDSA signs
the raw string through EIP-191, so the prefix length is the string's own length. The token suffix is
lowercase hex for both.

An auth token is a bearer credential equivalent to the API key for its lifetime: never log it, never
put it in a URL. Send it as an `authorization` header, verbatim, with no `Bearer ` prefix.

### Parallel signing

```rust
use signer::SigningPool;

let pool = SigningPool::with_default_threads(key);
let signatures = pool.sign_batch(&hashes)?;   // one signature per hash
let single = pool.sign(&hash)?;               // never touches a channel
```

`SigningPool` keeps one thread per **physical** core (`recommended_threads()` reads the SMT ratio
from CPUID, because `available_parallelism()` reports logical cores and is 2× too high on an SMT
machine) and signs a slice on the calling thread, so a batch of `n` costs
`ceil(n / (threads + 1))` signatures of latency.

---

## Ordering and parity

* Field order in the tx hash **is** the wire format. Adding, removing or reordering an element
  produces a valid-looking signature for a different transaction.
* Auth tokens, key derivation and signature formats are verified against `lighter-go` vectors; the
  ECDSA vectors are pinned byte-exactly to an upstream commit (`testdata/ecdsa_vectors.json`).
* Schnorr signatures are non-deterministic (random nonce per signature); ECDSA is deterministic
  (RFC 6979), so a nonce-length or encoding regression is a real defect.

## Testing

```bash
cargo test -p lighter-signer --all-targets
```

`tests/ecdsa_conformance.rs` is a conformance oracle: a failure there means the wire format broke,
not that the test is flaky.

## License

Licensed under either of Apache License, Version 2.0 or MIT license at your option.
