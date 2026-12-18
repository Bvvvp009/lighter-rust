# lighter-api-client

[![Crates.io](https://img.shields.io/crates/v/lighter-api-client.svg)](https://crates.io/crates/lighter-api-client)
[![docs.rs](https://docs.rs/lighter-api-client/badge.svg)](https://docs.rs/lighter-api-client)
[![License: MIT / Apache-2.0](https://img.shields.io/crates/lighter-api-client.svg)](LICENSE-MIT)

Async Rust client for the Lighter exchange: REST (90 paths, at parity with the official Python client
`lighter-sdk` 1.3.1), WebSocket market data and order submission, typed transaction structs, nonce
allocation, and the `Session` entry point for automated trading.

The package is `lighter-api-client` and the library is `api_client`:

```rust
use api_client::LighterClient;
```

> ### ⚠️ NOT SECURITY AUDITED
> The signing stack this crate drives is internally hardened and test-verified but has **not** been
> independently audited. Use at your own risk. See
> [`docs/crypto-hardening.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/crypto-hardening.md).

---

## Install

```toml
[dependencies]
lighter-api-client = "0.2"   # library name: api_client
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

Or take the umbrella crate, which re-exports this one:

```toml
lighter-rust-sdk = "0.2"     # library name: lighter_sdk
```

---

## Clients

| Type | Role |
|---|---|
| `LighterClient` | REST + signing. Owns a `NonceAllocator`; the primary client |
| `SignerClient` | Signing only — auth tokens, offline tx signing. No HTTP |
| `CombinedClient` | REST + WebSocket market-data client bundled |
| `WebSocketClient` | Market-data stream, with `connect_resilient` |
| `WsOrderClient` | Order submission over a socket (single and batch frames) |
| `WsTradeClient` | `WsOrderClient` + nonce allocation + signing |
| `Session` | Warm connect, one nonce stream, tri-state submit outcomes — **start here for a bot** |

---

## Quickstart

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

    // Once, at startup: moves the Schnorr table build and the TCP/TLS handshake
    // off the first order.
    client.warmup().await?;

    let status = client.get_status().await?;
    println!("network_id={:?}", status.network_id);

    let account = client.get_my_account().await?;
    println!("account_index={}", account.account_index);

    Ok(())
}
```

`LighterClient::for_network(Network::Testnet, key, account_index, api_key_index)` takes the host
*and* the chain id from one enum, so they cannot be paired wrongly.

### Submit a transaction

Transactions are typed structs. `send_tx` validates, allocates a nonce, signs and sends:

```rust,no_run
use api_client::tx::constants::{
    CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME,
};
use api_client::tx::CreateOrderTx;
use api_client::LighterClient;

# async fn run(client: LighterClient) -> std::result::Result<(), Box<dyn std::error::Error>> {
let mut order = CreateOrderTx::new(
    0,                        // market index
    1234,                     // client order index
    10,                       // base amount, in the market's size units
    20_000,                   // price, in ticks
    false,                    // is_ask: false = buy
    ORDER_TYPE_LIMIT,
    TIME_IN_FORCE_GOOD_TILL_TIME,
    false,                    // reduce_only
    0,                        // trigger price (limit orders must not set one)
    1_800_000_010_000,        // order expiry: unix ms, 5 min to 30 days out
);

let resp = client.send_tx(&mut order).await?;
# Ok(()) }
```

- **Leave `nonce` unset.** The client's `NonceAllocator` seeds once and increments locally, so
  concurrent sends get distinct nonces. Never fetch `/nextNonce` yourself.
- **`order_expiry` is unix milliseconds**, 5 minutes to 30 days from now. A limit order with expiry
  0 is refused locally; 0 is only for IOC and market orders.
- **One client (or one allocator) per `(account_index, api_key_index)`.** Two independent clients on
  the same key produce `21104 invalid nonce`; share one with
  `LighterClient::shared_nonce_allocator()` / `with_nonce_allocator()`.
- If a send fails with a nonce error, the client resyncs and retries once. If another process uses the
  same key, call `client.nonce_allocator().invalidate()`.

### Submit over WebSocket

```rust,no_run
use std::sync::Arc;
use api_client::{NonceAllocator, SignerClient, WsOrderClient, WsTradeClient};

# async fn run(key_hex: &str) -> std::result::Result<(), Box<dyn std::error::Error>> {
let signer = SignerClient::new(key_hex, 361816, 4, 304)?;
let ws = WsOrderClient::connect("wss://mainnet.zklighter.elliot.ai/stream").await?;
let trader = WsTradeClient::new(signer, ws, Arc::new(NonceAllocator::new()));

// one order, inline signing
// trader.send(&mut order).await?;
// N orders, one frame (max 50):
// trader.send_batch(&mut [tx_a, tx_b]).await?;
# Ok(()) }
```

Batch frames are **double-encoded** by contract (`tx_types` and `tx_infos` are JSON strings, and the
elements of `tx_infos` are JSON strings too) and a batch draws **one** reply whose `tx_hash` is an
array in input order. A rejection arrives as `{"error":{...}}` with no `tx_hash`, and is classified
before decoding. `may_have_executed()` is true for `Timeout`, `Disconnected` and `UnexpectedReply` —
**never resubmit those**; reconcile with `get_account_active_orders`. There is deliberately no
automatic REST fallback.

### Market data

```rust,no_run
use api_client::{CombinedClient, WsMessage};

# async fn run(client: CombinedClient) -> std::result::Result<(), Box<dyn std::error::Error>> {
let ws = client.ws();
let mut rx = ws.connect().await?;
ws.subscribe_order_book(0).await?;

while let Some(msg) = rx.recv().await {
    match msg {
        WsMessage::OrderBook(data) => println!("book update: market {}", data.market_id),
        WsMessage::Connected(data) => println!("connected: session {}", data.session_id),
        _ => {}
    }
}
# Ok(()) }
```

`connect_resilient` replays subscriptions, refreshes auth tokens per reconnect, resets its retry
budget after a healthy connection, and treats 45 s of silence as a dead socket. Call `shutdown()` when
done — dropping the receiver alone leaves the loop running. Channel list, payloads and grammar quirks:
[`docs/WS_CHANNELS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/WS_CHANNELS.md).

---

## Errors

| Variant | Meaning |
|---|---|
| `ApiError::Validation(String)` | local; nothing was sent, safe to fix and retry |
| `ApiError::Api("Lighter error (code N): ...")` | the venue answered and **refused** it |
| `ApiError::RateLimited` | HTTP 429, carries `Retry-After`; the venue also rate-limits per key (`23000`) |
| `ApiError::Http(..)` | transport-level failure — never a venue verdict |
| `ApiError::Signer(..)` | key or signing problem; nothing was sent |

A **5xx is never a venue refusal**: a gateway `502`/`504` means the request may have landed, so it
classifies as ambiguous and no code is derived from the status or the body.

---

## Environment

Examples read from `.env` or the process environment (see `.env.example`):

```env
BASE_URL=https://mainnet.zklighter.elliot.ai
ACCOUNT_INDEX=<your_account_index>
API_KEY_INDEX=<your_api_key_index>
API_PRIVATE_KEY=<your_private_key_hex>
ORDER_BOOK_INDEX=0
# LIGHTER_CHAIN_ID=304
```

Everything that submits a transaction is gated: `RUN_LIVE_ORDERS=true` for order examples,
`LIVE_SMOKE=yes` for the `*_smoke` family, `LIGHTER_LIVE_CHECKS=1` for the validation matrix. See
[`examples/README.md`](./examples/README.md) for the per-example gate and mode — 61 registered
examples, each with one.

---

## Documentation

- API methods reference: [`docs/api-methods.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/api-methods.md)
- Transaction types: [`docs/tx-types.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/tx-types.md)
- REST surface and measured venue behaviour: [`docs/REST_ENDPOINTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/REST_ENDPOINTS.md)
- Nonce and submission invariants: [`docs/MM_INVARIANTS.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/MM_INVARIANTS.md)
- Troubleshooting: [`docs/TROUBLESHOOTING.md`](https://github.com/Bvvvp009/lighter-rust/blob/lighter-rust-sdk/docs/TROUBLESHOOTING.md)
- Repository: <https://github.com/Bvvvp009/lighter-rust>

## License

Licensed under either of Apache License, Version 2.0 or the MIT license at your option.
