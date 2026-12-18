# lighter-rust-sdk

[![Crates.io](https://img.shields.io/crates/v/lighter-rust-sdk.svg)](https://crates.io/crates/lighter-rust-sdk)
[![docs.rs](https://docs.rs/lighter-rust-sdk/badge.svg)](https://docs.rs/lighter-rust-sdk)
[![License: MIT / Apache-2.0](https://img.shields.io/crates/lighter-rust-sdk.svg)](LICENSE-MIT)

Unified umbrella crate for the Lighter Rust SDK. The package is `lighter-rust-sdk` and the library is
`lighter_sdk`:

```rust
use lighter_sdk::prelude::*;
```

> ### ⚠️ NOT SECURITY AUDITED
> The signing stack is internally hardened and test-verified but has **not** been independently
> audited. Use at your own risk. See
> [`docs/crypto-hardening.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-hardening.md).

## Install

```toml
[dependencies]
lighter-rust-sdk = "0.2"     # library name: lighter_sdk
```

It re-exports the four lower crates, so you can reach any layer through `lighter_sdk`:

| Re-export | Published package | Library |
|---|---|---|
| `api_client` | `lighter-api-client` 0.2.0 | `api_client` |
| `signer` | `lighter-signer` 0.2.0 | `signer` |
| `goldilocks_crypto` | `lighter-goldilocks-crypto` 0.1.0 | `goldilocks_crypto` |
| `poseidon_hash` | `poseidon-hash` 0.1.5 | `poseidon_hash` |

## What it exports

- `api_client` — async REST + WebSocket client types
- `signer` — key management and transaction signing
- `goldilocks_crypto` — Schnorr / ECgFp5 primitives
- `poseidon_hash` — Poseidon2 and Goldilocks field utilities
- `prelude` — the common surface in one `use`: `LighterClient`, `Session`, `SignerClient`,
  `KeyManager`, `SigningPool`, the tx structs, the constants (`CHAIN_ID_MAINNET`, `CHAIN_ID_TESTNET`,
  order enums), `ApiError`, `Result`, `WsMessage`
- `ChangeEcdsaPubKeyTx` (tx 54) is exported at the crate root

### Key schemes

ECDSA (secp256k1, 32-byte key) and Schnorr (ECgFp5, 40-byte key); dispatch is by key length only.
Mainnet (chain id 304) does **not** accept ECDSA yet — testnet (300) does. Use
`KeyManager::generate_for_chain(chain_id)` and treat `warn_if_unsupported` as a defect signal.

## Quick start — a bot should start at `Session`

`Session` connects once, seeds the nonce stream from the venue, keeps the order
socket warm, and reports whether a failed submit **may have executed**. That last
part is the reason to use it: a bare client cannot distinguish a lost reply from a
rejected order, and resubmitting the wrong one double-fills you.

```rust,no_run
use lighter_sdk::prelude::*;

# async fn example() -> std::result::Result<(), Box<dyn std::error::Error>> {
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
.await?; // returns only when it is ready to trade

let mut order = CreateOrderTx::new(
    0,                                  // market index
    1234,                               // client order index
    10,                                 // base amount, in the market's size units
    20_000,                             // price, in ticks
    false,                              // is_ask: false = buy
    ORDER_TYPE_LIMIT,
    TIME_IN_FORCE_GOOD_TILL_TIME,
    false,                              // reduce_only
    0,                                  // trigger price (limit orders must not set one)
    1_800_000_010_000,                  // order expiry: unix ms, 5 min to 30 days out
);

match session.submit(&mut order).await {
    Ok(ack) => println!("accepted: {:?}", ack.tx_hash),
    // Ambiguous means the venue may have taken it: reconcile, do not resubmit.
    Err(err) if err.may_have_executed() => eprintln!("reconcile before retrying: {err}"),
    Err(err) => eprintln!("safe to resubmit: {err}"),
}
# Ok(())
# }
```

`examples/session_quickstart.rs` is the runnable version of the flow above,
including a `DRY_RUN=1` path that needs no credentials and no network.

`docs/MM_INVARIANTS.md` in the repository root is the operator card: the nonce
rules, why cancels must leave by the same transport that submitted, and what the
venue does and does not guarantee.

## Quick start — examples

`examples/session_quickstart.rs` — the `Session` walkthrough: every
`SessionConfig` field annotated with what it controls and what breaks when it is
wrong, a `DRY_RUN=1` path that signs one order offline and prints its tx hash,
encoded size and the nonce it consumed, and a `RUN_LIVE_ORDERS=true` path that
submits one post-only order, handles all three `SubmitError` outcomes
(`Rejected` / `RateLimited` / `Ambiguous`), cancels through the same session, and
prints the measured nonce progression.

`examples/mainnet_readonly_smoke.rs` runs the public reads against mainnet without
credentials — exchange status, the order-book list, recent trades, and a
sign-only auth token — plus the account and API-key checks when `ACCOUNT_INDEX`
and API-key credentials are configured (otherwise those two rows report `SKIP`).
It sends no orders and touches no account history, token or metrics endpoints.

`examples/mainnet_validation_matrix.rs` prints a pass/fail/skip table covering
offline signing, those read-only REST rows and API-key verification, and — only
with `LIGHTER_LIVE_CHECKS=1` **and** credentials present — a place/cancel row
that submits a fixed-shape limit order. That row is a plumbing check, not a
valid-order demonstration: post-only, book-derived orders are what
`mainnet_live_order_cycle` and `session_quickstart` show.

`examples/mainnet_live_order_cycle.rs` is the live but self-cleaning cycle: it
derives a **post-only** bid a few percent under the best bid (size rounded up to
clear `min_base_amount` and the $10 `min_quote_amount`), prints that derivation,
places the order, cancels it, and prints the final `active_total`. It is gated on
`RUN_LIVE_ORDERS=1|true`; `DRY_RUN=1` prints the same derived values from
documented placeholders without fetching or sending anything.

```toml
[dependencies]
lighter-rust-sdk = "0.2"          # package name; the library is `lighter_sdk`
```

```rust,no_run
use lighter_sdk::prelude::*;

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let api_private_key = "<API_PRIVATE_KEY_HEX>";

    let _key_manager = lighter_sdk::signing::KeyManager::from_hex(api_private_key)?;

    // chain_id is explicit (Go-faithful): CHAIN_ID_MAINNET (304) / CHAIN_ID_TESTNET (300).
    let client = LighterClient::new(
        "https://mainnet.zklighter.elliot.ai".to_string(),
        api_private_key,
        361816,
        4,
        CHAIN_ID_MAINNET,
    )?;

    let _status = client.get_status().await?;
    Ok(())
}
```

## Documentation

- Repository and full docs: <https://github.com/Bvvvp009/lighter-rust>
- [`docs/MM_INVARIANTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/MM_INVARIANTS.md) — nonce and submission invariants
- [`docs/REST_ENDPOINTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/REST_ENDPOINTS.md) · [`docs/WS_CHANNELS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/WS_CHANNELS.md)
- [`LATENCY.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/LATENCY.md) — signing benchmarks
- [`SECURITY.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/SECURITY.md) — vulnerability reporting

## License

Licensed under either of Apache License, Version 2.0 or the MIT license at your option.

