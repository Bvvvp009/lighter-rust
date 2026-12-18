# lighter-rust

[![crates.io: lighter-rust-sdk](https://img.shields.io/crates/v/lighter-rust-sdk.svg)](https://crates.io/crates/lighter-rust-sdk)
[![crates.io: poseidon-hash](https://img.shields.io/crates/v/poseidon-hash.svg)](https://crates.io/crates/poseidon-hash)
[![docs.rs](https://img.shields.io/docsrs/lighter-rust-sdk)](https://docs.rs/lighter-rust-sdk)
[![CI](https://github.com/Bvvvp009/lighter-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/Bvvvp009/lighter-rust/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A native Rust SDK for the **Lighter** perpetual exchange: a typed async REST client covering all 90
paths the official Python client (`lighter-sdk` 1.3.1) calls, a WebSocket layer for both market data
and order submission (single and batched), and a pure-Rust signing stack — Goldilocks field,
Poseidon2, ECgFp5 Schnorr and secp256k1 ECDSA — with no C bindings, no DLLs and no Go toolchain.
Signing a full L2 create-order takes 54.8 µs at p50 on a single thread, and the SDK ships the
nonce-allocator and submit-ambiguity handling you need before you put real funds behind it.

> ### ⚠️ Security warning — unaudited
> The crypto stack is **internally hardened and test-verified** (see
> [`docs/crypto-hardening.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-hardening.md)
> and
> [`docs/crypto-audit-readiness.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-audit-readiness.md)),
> but there is **no external, independent audit** — of the crypto or of the funds-handling code.
> Use it at your own risk, and treat an audit as a prerequisite before moving meaningful capital
> through it.

**Status:** v0.2.0, published on crates.io. The protocol surface is complete (REST, WebSocket order
channel, Spot and perp, binary options, all L2 tx types). External audit pending; expect breaking
changes within the `0.x` series.

---

## Crates

Five workspace crates. The **package** name and the **library** name differ on four of them, because
the bare names were already taken on crates.io; the `[lib] name` is fixed so no `use` statement
changes.

| Published package | Version | Library (`use ...`) | Purpose |
|---|---|---|---|
| [`lighter-rust-sdk`](https://crates.io/crates/lighter-rust-sdk) | 0.2.0 | `lighter_sdk` | Umbrella crate: re-exports the whole surface plus a `prelude` |
| [`poseidon-hash`](https://crates.io/crates/poseidon-hash) | 0.1.5 | `poseidon_hash` | Goldilocks field, Fp5 extension, Poseidon2, Merkle helpers |
| [`lighter-goldilocks-crypto`](https://crates.io/crates/lighter-goldilocks-crypto) | 0.1.0 | `goldilocks_crypto` | ECgFp5 curve, Schnorr sign/verify, `verify_all`, scalar field, fixed-base signing |
| [`lighter-signer`](https://crates.io/crates/lighter-signer) | 0.2.0 | `signer` | Key management (Schnorr **and** ECDSA), auth tokens, L1 signatures, signing pool |
| [`lighter-api-client`](https://crates.io/crates/lighter-api-client) | 0.2.0 | `api_client` | REST + WebSocket clients, tx structs, nonce allocation, `Session` |

`lighter-goldilocks-crypto` is Lighter Protocol's ECgFp5 / Schnorr implementation under a
Lighter-scoped name. It is **not** the `goldilocks-crypto` crate on crates.io, and it is not a fork
of it — the two packages have diverged in both directions, so they are separate names rather than
competing versions of one.

---

## Install

Umbrella crate (recommended — one dependency, all five surfaces):

```toml
[dependencies]
lighter-rust-sdk = "0.2"     # library name: lighter_sdk
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

Just the layer you need:

```toml
# REST + WebSocket clients, tx structs, nonce allocation
lighter-api-client = "0.2"          # use api_client::...
# Key management and transaction signing
lighter-signer = "0.2"              # use signer::...
# ECgFp5 / Schnorr primitives
lighter-goldilocks-crypto = "0.1"   # use goldilocks_crypto::...
# Goldilocks field + Poseidon2 (also usable standalone)
poseidon-hash = "0.1"               # use poseidon_hash::...
```

Dependencies are layered
(`lighter-rust-sdk` → `lighter-api-client` → `lighter-signer` → `lighter-goldilocks-crypto` →
`poseidon-hash`); picking a lower crate does not drag in the ones above it.

---

## Networks

The L2 signing `chain_id` is **not** the L1 EVM chain id. Take the host and the chain id from the
same enum — `Network` in `lighter-signer` — so they cannot be paired wrongly.

| `Network` | REST host | WebSocket | L2 chain id | ECDSA keys |
|---|---|---|---|---|
| `Mainnet` | `mainnet.zklighter.elliot.ai` | `wss://mainnet.zklighter.elliot.ai/stream` | **304** | not yet accepted |
| `Testnet` | `testnet.zklighter.elliot.ai` | `wss://testnet.zklighter.elliot.ai/stream` | **300** | accepted |
| `Robinhood` | `api.rh.lighter.xyz` | `wss://api.rh.lighter.xyz/stream` | **466324** | unknown |
| `RobinhoodTestnet` | `api.rh-testnet.lighter.xyz` | `wss://api.rh-testnet.lighter.xyz/stream` | **300** | accepted |

`Testnet` and `RobinhoodTestnet` share chain id 300; only the host distinguishes them, so
`Network::from_chain_id(300)` returns `Testnet`. Use `from_base_url` or `from_name` when the
deployment matters.

### Key schemes

| Scheme | Private key | Public key | L2 signature | Notes |
|---|---|---|---|---|
| ECDSA (secp256k1) | 32 bytes | 33 bytes, compressed SEC1 | 64 bytes (`r‖s`) | accepted on testnet; **not yet on mainnet** |
| Schnorr (ECgFp5) | 40 bytes | 40 bytes | 80 bytes | accepted everywhere; deprecated upstream, not removed |

Dispatch is by key length only — 32 bytes selects ECDSA, 40 bytes selects Schnorr, anything else is
an error rather than a guess. Use `KeyManager::generate_for_chain(chain_id)` for new keys; a
wrong-scheme key signs locally and is rejected on submit.

---

## Quickstart

The `Session` path is the right starting point for a bot or market maker: it connects once, seeds
the nonce stream from the venue, keeps the order socket warm, and reports whether a failed submit
**may still have executed**. That last part is the reason to use it — a bare client cannot tell a
lost reply from a rejected order, and resubmitting the wrong one double-fills you.

```rust,no_run
use lighter_sdk::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let session = Session::connect(SessionConfig {
        base_url: "https://mainnet.zklighter.elliot.ai".to_string(),
        ws_url: Some("wss://mainnet.zklighter.elliot.ai/stream".to_string()),
        private_key_hex: "<API_PRIVATE_KEY_HEX>".to_string(),
        account_index: 361816,
        api_key_index: 4,
        chain_id: CHAIN_ID_MAINNET,
        max_in_flight: 32,
        prewarm_connections: 2,
    })
    .await?; // returns only once it is ready to trade

    // Expiry is unix milliseconds, 5 minutes to 30 days from now. A limit order
    // with expiry 0 is refused locally; 0 is for IOC and market orders only.
    let order_expiry: i64 = 1_800_000_010_000; // now + 10 min, in unix milliseconds

    let mut order = CreateOrderTx::new(
        0,                       // market index
        1234,                    // client order index
        10,                      // base amount, in the market's size units
        20_000,                  // price, in ticks
        false,                   // is_ask: false = buy
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,                   // reduce_only
        0,                       // trigger price (limit orders must not set one)
        order_expiry,
    );

    match session.submit(&mut order).await {
        Ok(ack) => println!("accepted: {:?}", ack.tx_hash),
        // Ambiguous: the venue may have taken it. Reconcile, never blindly resubmit.
        Err(err) if err.may_have_executed() => eprintln!("reconcile first: {err}"),
        Err(err) => eprintln!("safe to resubmit: {err}"),
    }
    Ok(())
}
```

Read-only, without the umbrella re-exports (this is the shape of
`api-client/examples/quickstart.rs`):

```rust,no_run
use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let client = LighterClient::new(
        "https://mainnet.zklighter.elliot.ai".to_string(),
        "<API_PRIVATE_KEY_HEX>",
        361816,             // account index
        4,                  // api key index
        CHAIN_ID_MAINNET,   // 304; CHAIN_ID_TESTNET for 300
    )?;

    let status = client.get_status().await?;
    println!("network_id={:?} timestamp={:?}", status.network_id, status.timestamp);
    Ok(())
}
```

Rules that keep you out of `21104 invalid nonce`:

- **One nonce allocator per `(account_index, api_key_index)`.** `Session` owns it; if you build
  clients yourself, share one via `LighterClient::shared_nonce_allocator()`. Two independent clients
  on one key each hold a private sequence and the venue rejects the second.
- **Never call `/nextNonce` yourself and never hard-code a nonce.** Leave `nonce` unset and let the
  allocator assign it.
- **Do not retry an ambiguous submit.** Reconcile with `get_account_active_orders`.
- **`order_expiry` must be at least 5 minutes out** (unix ms, 5 min – 30 days); a limit order with
  expiry 0 is refused locally, and the venue refuses short expiries with `21711 invalid expiry`.
- **The `$10` `min_quote_amount` and the market's `min_base_amount` both bind**, and a partial fill
  can leave a position below them.

More: [`docs/MM_INVARIANTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/MM_INVARIANTS.md)
is the operator card for what the venue guarantees and what it does not.

---

## Performance

Measured on one machine (`i7-10750H`, 12 logical cores) against the official SDKs signing the same
level of operation — a full L2 create-order including Poseidon2 hashing and JSON:

| Full L2 create-order, 1 thread | p50 | p99 | sig/s |
|---|---:|---:|---:|
| **Rust (this SDK)** | **54.8 µs** | **108.6 µs** | **17,354** |
| Go SDK | 408 µs | 731 µs | 2,319 |
| Python SDK (Go DLL via ctypes) | 426 µs | 758 µs | 2,230 |

| Parallel signing (`SigningPool`, 6 workers = physical cores) | p50 | p99.9 | sig/s |
|---|---:|---:|---:|
| 8 hashes per batch | 126 µs | 337 µs | 59,793 |

Cold start (process → first signature) is 8.7 ms for Rust, 8.9 ms for Go, 1,237 ms for Python. Size a
signing pool at **one thread per physical core**: 12 workers on 6 physical cores is 2.3× worse at
p99.9. POST latency is transport, not signing — signing is ~0.04 % of what the caller waits for.

Run-to-run spread, the pricing-table derivation and the full methodology are in
[`LATENCY.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/LATENCY.md).

---

## What is in the box

| Area | Detail |
|---|---|
| REST | 90 paths, at parity with the official Python client `lighter-sdk` 1.3.1; auth tokens travel in the `authorization` header, never in a URL. [`docs/REST_ENDPOINTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/REST_ENDPOINTS.md) |
| WebSocket — market data | A documented channel set, slash-subscribe / colon-echo grammar, `connect_resilient` with subscription replay and auth-token refresh. [`docs/WS_CHANNELS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/WS_CHANNELS.md) |
| WebSocket — orders | Single-tx and batch frames (batch capped at 50, double-encoded by contract), correlation by `id`, rejection classification before decode |
| Transactions | Every L2 tx type as a typed struct with local validation, plus L1 signature bodies. [`docs/tx-types.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/tx-types.md) |
| Nonces | `NonceAllocator` — one per key pair, contiguous atomic batch reservations, reuse of a refused nonce, re-seed after a failure |
| MM / bot path | `Session` — warm connect, tri-state submit outcomes (`NotSent` / `Rejected` / `Ambiguous`), batched signing |
| Crypto | `#![forbid(unsafe_code)]`, zeroized key material, Go-parity vectors, byte-exact conformance tests |

---

## Examples

`api-client/examples/` holds 61 registered, compiling examples; every one that submits a live
transaction refuses to run without an explicit opt-in. Start from
[`api-client/examples/README.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/api-client/examples/README.md),
which indexes all of them with their mode (`offline` / `read-only` / `live`), the env gate each one
requires, and what it demonstrates.

| Example | Purpose |
|---|---|
| `api-client/examples/quickstart.rs` | smallest read-only program |
| `api-client/examples/read_only_smoke.rs` | broad read-only smoke test |
| `api-client/examples/auth_check.rs` | proves an auth token reaches the server as a header |
| `api-client/examples/create_limit_order.rs` | place + cancel a limit order (live, self-cleaning) |
| `api-client/examples/sign_offline.rs` | offline tx signing and L1 body, no network |
| `api-client/examples/websocket_stream.rs` | order-book WebSocket stream |
| `lighter-sdk/examples/session_quickstart.rs` | the `Session` walkthrough, with a `DRY_RUN=1` offline path |
| `lighter-sdk/examples/mainnet_validation_matrix.rs` | one-command pass/fail table |
| `lighter-sdk/examples/mainnet_readonly_smoke.rs` | credential-free read-only smoke |
| `lighter-sdk/examples/mainnet_live_order_cycle.rs` | live, self-cleaning place/cancel cycle |

Live examples read `BASE_URL`, `ACCOUNT_INDEX`, `API_KEY_INDEX` and `API_PRIVATE_KEY` from the
environment (see `.env.example`), and refuse to submit anything without an explicit opt-in such as
`RUN_LIVE_ORDERS=true` or `LIGHTER_LIVE_CHECKS=1`. Never put a real key in shell history or a log —
auth tokens and private keys are bearer credentials.

---

## Documentation

| Document | Contents |
|---|---|
| [`docs/getting-started.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/getting-started.md) | integration walkthrough |
| [`docs/tx-types.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/tx-types.md) | every tx type: code, struct, fields, validation, L1-sig requirements |
| [`docs/architecture.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/architecture.md) | crate layering and design decisions |
| [`docs/REST_ENDPOINTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/REST_ENDPOINTS.md) | REST surface, auth shapes, measured venue behaviour |
| [`docs/WS_CHANNELS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/WS_CHANNELS.md) | WebSocket channels, payloads, grammar quirks |
| [`docs/MM_INVARIANTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/MM_INVARIANTS.md) | nonce and submission invariants for automated trading |
| [`docs/TROUBLESHOOTING.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/TROUBLESHOOTING.md) | common errors and what they actually mean |
| [`docs/crypto-hardening.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-hardening.md) | hardening posture, honestly stated |
| [`docs/crypto-audit-readiness.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-audit-readiness.md) | audit scope and checklist |
| [`docs/examples.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/examples.md) · [`docs/running-examples.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/running-examples.md) | example catalogue and how to run them |
| [`LATENCY.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/LATENCY.md) | benchmarking methodology and results |
| [`SECURITY.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/SECURITY.md) | vulnerability reporting and scope |

API docs on docs.rs:
[lighter-rust-sdk](https://docs.rs/lighter-rust-sdk) ·
[lighter-api-client](https://docs.rs/lighter-api-client) ·
[lighter-signer](https://docs.rs/lighter-signer) ·
[lighter-goldilocks-crypto](https://docs.rs/lighter-goldilocks-crypto) ·
[poseidon-hash](https://docs.rs/poseidon-hash).

---

## Security and audit posture

- `#![forbid(unsafe_code)]` in the crypto path.
- Private keys are zeroized and wiped on drop; `EcdsaKey`'s `Debug` redacts.
- Go-reference vectors and a parity harness prove the signer matches `lighter-go` byte-for-byte;
  the ECDSA conformance vectors are pinned to an upstream commit and tested byte-exactly.
- Nonces are allocated once per key pair and a refused nonce is reused, never skipped.
- A 5xx response is never classified as a venue refusal — it is ambiguous, because the request may
  have landed.
- **There is no external audit of the crypto or of the funds-handling code, and no bug bounty.**
  Report a vulnerability as described in [`SECURITY.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/SECURITY.md).

---

## Development

```bash
cargo test --workspace -j 1                                  # offline, mock-based
cargo clippy --workspace --all-targets -- -D warnings
cargo doc --workspace --no-deps
```

On Windows, `cargo test --workspace` occasionally fails to link with `LNK1104` under parallel
builds (a file lock on a fresh `.exe`). Re-run or pass `-j 1`.

## License

Licensed under either of Apache License, Version 2.0 or MIT license at your option.
