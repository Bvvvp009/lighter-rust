# Using Standalone Cryptographic Libraries

The `poseidon-hash` and `lighter-goldilocks-crypto` crates can be used independently of the full
Lighter Rust SDK. They implement rare Rust primitives for Zero-Knowledge proof systems and are
suitable for any project that needs Goldilocks-field cryptography or Poseidon2 hashing.

`lighter-goldilocks-crypto` is Lighter Protocol's ECgFp5/Schnorr implementation under a
Lighter-scoped name. It is **not** the `goldilocks-crypto` crate on crates.io and not a fork of it —
the two have diverged in both directions.

## `poseidon-hash`

Poseidon2 hash function over the Goldilocks field.

### Add to `Cargo.toml`

```toml
[dependencies]
poseidon-hash = "0.1"
```

### Usage

```rust
use poseidon_hash::{hash_no_pad, Goldilocks};

// Hash an array of field elements. `Goldilocks` wraps a `u64` in canonical form.
let inputs = [Goldilocks(1), Goldilocks(2), Goldilocks(3)];
let digest: poseidon_hash::HashOut = hash_no_pad(&inputs);
println!("Hash: {digest:?}");
```

### Merkle Tree

A leaf is a `HashOut` (four field elements), not arbitrary bytes — hash your data first.

```rust
use poseidon_hash::merkle::MerkleTree;
use poseidon_hash::{hash_no_pad, Goldilocks, HashOut};

let leaves: Vec<HashOut> = (0u64..4).map(|i| hash_no_pad(&[Goldilocks(i)])).collect();
let tree = MerkleTree::build(&leaves);
let root = tree.root();
let proof = tree.prove(0).expect("leaf 0 exists");
assert!(MerkleTree::verify(root, &proof, leaves[0]));
```

---

## `lighter-goldilocks-crypto`

Schnorr signatures over the ECgFp5 elliptic curve, defined over the Goldilocks field. The package is
`lighter-goldilocks-crypto`; the library is `goldilocks_crypto`.

### Add to `Cargo.toml`

```toml
[dependencies]
lighter-goldilocks-crypto = "0.1"   # library name: goldilocks_crypto
```

### Key Generation

```rust
use goldilocks_crypto::KeyPair;

// Generate a random key pair
let keypair = KeyPair::generate();
let private_key = keypair.private_key();    // &ScalarField
let public_key  = keypair.public_key_bytes(); // [u8; 40]

// From bytes (40-byte little-endian scalar)
let keypair = KeyPair::from_private_key_bytes(&private_key_bytes)?;
```

### Signing and Verification

```rust
use goldilocks_crypto::{sign, verify_signature, KeyPair};

let keypair = KeyPair::generate();

// Message must be exactly 40 bytes
let message: [u8; 40] = [0u8; 40];

// Raw-bytes API: 40-byte private key in, 80-byte signature out.
let signature = sign(&keypair.private_key_bytes(), &message)?;
let valid = verify_signature(&signature, &message, &keypair.public_key_bytes())?;
assert!(valid);
```

### Verifying many signatures

```rust
use goldilocks_crypto::verify_all;

// Verify many signatures at once. This is sequential verification, not a
// randomised batch verifier — the name is honest about that.
let ok = verify_all(&signatures, &messages, &public_keys)?;
```

---

## Security Notes

- Private keys are 40-byte Goldilocks scalars (Schnorr) or 32-byte secp256k1 scalars (ECDSA), **not** interchangeable with each other. Dispatch is by length only.
- These libraries are **internally hardened and test-verified**, not externally audited. See [Crypto Hardening Status](./crypto-hardening.md) for details.
- The `lighter-goldilocks-crypto` crate uses `zeroize` to clear key material from memory on drop (`KeyPair`) and via `KeyManager`'s `Drop` impl.

## See Also

- [Crypto Documentation](./crypto.md)
- [Poseidon Hash Documentation](./poseidon-hash.md)
- [Crypto Hardening Status](./crypto-hardening.md)
- [Crypto Audit Readiness](./crypto-audit-readiness.md)
