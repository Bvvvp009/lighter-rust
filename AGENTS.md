# AGENTS.md

Operating instructions for an AI coding agent (or a new human) working **in or against** the `lighter-rust` SDK. Optimised for correctness under the failure modes this protocol actually has: wrong key scheme, reused nonce, wrong chain id, wrong bytes in a signature.

Read this before writing code that signs or submits anything. Deeper references: `docs/tx-types.md`, `docs/architecture.md`, `LATENCY.md`, `docs/TROUBLESHOOTING.md`.

---

## 1. What this repo is

A Rust port of Lighter Protocol's official Go/Python SDKs. Five crates:

| Crate | Package name | Role |
|---|---|---|
| `poseidon-hash` | `poseidon_hash` | Poseidon2 over Goldilocks, quintic extension, Merkle helpers |
| `crypto` | `goldilocks-crypto` | ECgFp5 curve, Schnorr sign/verify, scalar field |
| `signer` | `signer` | Key management: Schnorr **and** ECDSA, auth tokens, L1 signatures |
| `api-client` | `api_client` | REST + WS, tx structs, nonce allocation |
| `lighter-sdk` | `lighter_sdk` | Convenience re-export surface |

`#![forbid(unsafe_code)]` in the crypto path. `lighter-go/` and `lighter-python/` are **vendored reference clones, gitignored** — never edit them, never depend on them.

## 1b. Crates: directory != published package name

| directory | published package | library name (what you `use`) |
|---|---|---|
| `poseidon-hash/` | `poseidon-hash` 0.1.4 (published, unchanged) | `poseidon_hash` |
| `crypto/` | `lighter-goldilocks-crypto` 0.1.0 | `goldilocks_crypto` |
| `signer/` | `lighter-signer` 0.2.0 | `signer` |
| `api-client/` | `lighter-api-client` 0.2.0 | `api_client` |
| `lighter-sdk/` | `lighter-rust-sdk` 0.2.0 | `lighter_sdk` |

Every renamed crate carries an explicit `[lib] name`, so **no `use` statement anywhere changes** — only
the `[dependencies]` key a consumer writes. In the workspace the dependencies are aliased
(`signer = { path = "../signer", version = "0.2.0", package = "lighter-signer" }`), which keeps the
dependency key, and therefore the extern name, at the old name.

`crypto/` is published under its own name because it has **diverged in both directions** from the
`goldilocks-crypto` on crates.io: local adds `warmup_fixed_base` (the signer calls it at startup) and
`verify_all`; published 0.1.2 adds `SchnorrError`, `Scalar` and the Montgomery helpers. Shipping the
local source as `goldilocks-crypto` 0.1.3 would have silently **removed** public API from a crate with
~519k downloads. A separate name avoids that without touching that crate.

**Publish order is forced** — each package needs the previous one in the index:
`lighter-goldilocks-crypto` -> `lighter-signer` -> `lighter-api-client` -> `lighter-rust-sdk`.
`cargo package -p <crate>` fails with "no matching package named ..." until the dependency is live, which
is how you can tell the order is right. A `path`-only dependency is unpublishable: Cargo needs a
`version` so it can rewrite it to a registry dependency at package time.

## 2. The signing model (understand this or nothing else will make sense)

Every L2 transaction becomes **one 40-byte hash**, then that hash is signed.

```
hash = Poseidon2( [chain_id, tx_type, nonce, expired_at, account_index, api_key_index, ...tx-specific...] )
       -> quintic extension element -> 40 bytes
signature = sign(hash)
```

- **Field order is the wire format.** Adding, removing, or reordering a single element silently produces a valid-looking signature for a *different* transaction. The sequencer rejects it; nothing local fails.
- **`chain_id` here is the L2 signing chain id, not the L1 EVM chain id.** They are different numbers.
- **Integrator/attribute fields are inside the hash.** Attribution is signed, not metadata.

### Key schemes — the highest-risk decision

| Scheme | Private key | Public key | L2 signature |
|---|---|---|---|
| Schnorr (ECgFp5) | 40 bytes | 40 bytes | 80 bytes |
| ECDSA (secp256k1) | 32 bytes | 33 bytes (compressed SEC1) | 64 bytes (`r‖s`, **no** recovery id) |

Dispatch is **by key length only** — 32 → ECDSA, 40 → Schnorr, anything else is an error, never a guess.

```rust
use signer::{KeyManager, KeyKind, Network};

// Pick the scheme the deployment actually accepts.
let key = KeyManager::generate_for_chain(Network::Testnet.chain_id());
assert_eq!(key.kind(), KeyKind::Ecdsa);

// Reach for an explicit scheme only when you mean it.
let forced = KeyManager::generate_with_kind(KeyKind::Schnorr);
```

**Do not use `KeyManager::generate()` for new keys.** It is the legacy Schnorr constructor, kept for compatibility. Use `generate_for_chain` / `generate_ecdsa`.

### Network table — put this in your head

| Network | API host | L2 chain id | ECDSA accepted |
|---|---|---|---|
| `mainnet` | `mainnet.zklighter.elliot.ai` | **304** | **not yet** |
| `testnet` | `testnet.zklighter.elliot.ai` | **300** | yes |
| `robinhood` | `api.rh.lighter.xyz` | **466324** | unknown |
| `robinhood-testnet` | `api.rh-testnet.lighter.xyz` | **300** | yes |

`testnet` and `robinhood-testnet` share chain id 300 — **only the host distinguishes them**. `Network::from_chain_id(300)` therefore cannot tell them apart and returns `Testnet`.

A wrong-scheme key is not a local error. It signs fine and gets rejected on submit. `key.warn_if_unsupported(chain_id)` is advisory and never blocks; treat its warning as a real defect signal.

### Auth tokens differ per scheme

```
Schnorr: sign( Poseidon2( message ) )
ECDSA:   sign( message )            // raw UTF-8 string
```

Both wrap the result in EIP-191. The **prefix length is derived from the message length**, never hard-coded — 40 for L2 hashes, 5 or 9 or 20 for `deadline:account:apiKey`. The token suffix is **lowercase hex** for ECDSA and base64 for the `Sig` field. Mixing these up produces a token that looks plausible and always fails.

Use `key.create_auth_token(...)`. Do not re-implement it.

## 3. Submitting a transaction — the only correct sequence

```rust
use api_client::{LighterClient, tx::CreateOrderTx};
use signer::Network;

let chain_id = Network::Testnet.chain_id();
let client = LighterClient::new(host, &private_key_hex, account_index, api_key_index, chain_id)?;

// Once, at startup. Moves two one-time costs off the first order:
//   - Schnorr fixed-base table  (~1.7 ms; no-op for ECDSA)
//   - TCP + TLS handshake       (1-2 round trips)
client.warmup().await?;

// Do NOT set the nonce yourself. Leave it None and let the allocator work.
let mut tx = CreateOrderTx::default();
client.send_tx(&mut tx).await?;
```

Rules:

- **Never fetch `/nextNonce` yourself and never hard-code a nonce.** `LighterClient` owns a `NonceAllocator` that seeds once and increments locally, so concurrent sends get distinct nonces. Hand-rolled fetching is how the official SDKs produce duplicate-nonce failures under load.
- **One `LighterClient` per `(account_index, api_key_index)`.** The allocator is per key pair; sharing a client across keys hands out nonces that are wrong for both.
- **If a send fails with a nonce error**, the client resyncs and retries once automatically. If you send out-of-band with the same key (another process), call `client.nonce_allocator().invalidate()`.
- **`expired_at: 0` means "default"** (`now + 599s`). Set it explicitly only when you have a reason.
- **`send_tx` validates before signing.** A `ApiError::Validation` means nothing was sent — safe to fix and retry.

### Reading errors

- `ApiError::Validation(String)` — local, nothing was sent, field-level message.
- `ApiError::Api("Lighter error (code N): ...")` — the sequencer rejected it. Common: `[21706]` order below `min_quote_amount` ($10); nonce errors; wrong key scheme.
- `ApiError::Http(..)` — the **body could not be read**. `send_guarded` now preserves venue error bodies, so any rejection the venue actually answered with arrives as `ApiError::Api` carrying its `code` (`Lighter error (code N): ...`, or `HTTP <status>: <body>` when the body carries no venue code). `Http` therefore means a transport-level failure — never classify it as a venue verdict.
- `ApiError::Signer(..)` — key/signing problem, nothing was sent.

## 3b. Submitting over WebSocket (the fast path)

REST is one TCP/TLS-secured POST per order. `WsOrderClient` keeps a socket open and puts orders on
it, which removes the per-order HTTP round trip. `WsTradeClient` is the batteries-included version:
it allocates nonces, signs, and submits, with optional parallel signing.

```rust
use std::sync::Arc;
use api_client::{LighterClient, SignerClient, WsOrderClient, WsTradeClient, NonceAllocator};
use signer::SigningPool;

let signer = SignerClient::new(&key_hex, account_index, api_key_index, chain_id)?;
let ws = WsOrderClient::connect("wss://testnet.zklighter.elliot.ai/stream").await?;
let nonces = Arc::new(NonceAllocator::new());
let trader = WsTradeClient::new(signer, ws, nonces.clone())
    .with_seed_source(|| async { client.get_next_nonce().await })   // lets the allocator re-seed
    .with_pool(Arc::new(SigningPool::with_default_threads(key_manager)));

trader.send(&mut tx).await?;              // one order: inline signing, never the pool
trader.send_batch(&mut [tx_a, tx_b]).await?;  // N orders: one frame, batched signing
```

Rules — these are safety properties, not style:

- **`id` goes INSIDE `data`.** For a single transaction `tx_info` is a parsed JSON **object** (REST
  takes it as a *string*; the single-tx WS frame does not). Sending the string form is the single most
  likely way to break this client.
- **The batch frame is DOUBLE-encoded, and a batch gets exactly ONE reply.** `tx_types` is the JSON
  *text* of a number array (`"[14,14]"`) and `tx_infos` is the JSON *text* of an array of JSON texts
  of the signed txs (`"[\"{...}\",\"{...}\"]"`) — `serde_json::to_string` applied twice, on purpose.
  Arrays draw `{"error":{"code":30007,"message":"Invalid Data:  'tx_types' field not found"}}`; a
  string `tx_types` with objects in `tx_infos` draws `21501 invalid tx info`. The one reply's
  `tx_hash` is an **array in input order** (a single-tx reply's `tx_hash` is a plain **string**), so
  position identifies the transaction — waiting for N replies hangs on an already-accepted batch.
- **A rejection is `{"error":{"code":..,"message":..}}` with NO `code` and NO `tx_hash`.** Classify
  before decoding, or a tolerant all-defaults decode silently reports a refused order as accepted.
  `WsOrderError::Server` reports `may_have_executed() == false` (the exchange said it refused) and is
  never `is_retryable()`; `Timeout`/`Disconnected`/`UnexpectedReply` remain `true`.
- **Never resubmit a submission that may have executed.** `WsTradeError::may_have_executed()` is true
  for `Timeout`, `Disconnected` and `UnexpectedReply` — the frame reached the socket, so the order may
  be live. `is_retryable()` is true *only* when the frame provably never left. Reconcile ambiguous
  outcomes via `get_account_active_orders`, never by resending. (The TypeScript SDK's HTTP fallback
  re-signs with a fresh nonce, which double-fills if the first landed — do not copy that.)
- **There is deliberately no automatic REST fallback.** Same reason.
- **Batch nonces come from `NonceAllocator::reserve_batch`, not a loop of `reserve`.** A block must be
  contiguous and atomic, or another task interleaves and splits it.
- **A batch is capped at 50** per frame; larger batches are rejected before any nonce is reserved.
- **`sendTxBatch` is atomic at the venue** — measured, not assumed
  (`examples/batch_atomicity_probe.rs`, mainnet): a batch whose second element was an impossible
  `cancel(order_index = 2^60-1)` was refused whole with `21501 invalid tx info`, and the **valid**
  first element did not apply — the order stayed resting across three reads at ~700 ms spacing. So a
  batch error means **nothing changed** and the caller may fix the cause and resend; there is no
  half-applied state to reconcile. Do not weaken this into "assume atomic" for a *transport* failure
  though: an ambiguous batch (no ack) is still unknown and must be reconciled by reading active
  orders — atomicity governs refusals, not silence.
- **A validation failure consumes no nonce; a signing failure gives the block back.** `send` and
  `send_batch` run `tx.validate()` on every element *before* reserving (`preflight`), so a locally
  invalid argument moves the allocator not at all. Signing genuinely needs the nonce, so a
  hash/key-manager/pool failure surfaces after the reservation as `SignAfterReserve { returned,
  burned }`: `burned == 0` means the block was released tail-first and the stream is unmoved,
  `burned > 0` means a concurrent sender superseded it and those nonces are gone. Both report
  `is_retryable()` and neither reports `may_have_executed()` — nothing was transmitted. Pre-send
  *transport* failures still burn (the older rule); do not "fix" that by rolling the mark back, which
  reintroduces nonce reuse.

## 3b-ii. MM / bot path — `Session` (read `docs/MM_INVARIANTS.md`)

`src/session.rs` is the supported entry point for automated trading: one cloneable handle per
`(account, api_key)` that owns the signer, the nonce stream, the REST pool and the order socket.

- **Never** build two clients for one key. Independent `LighterClient`s (or a `WsTradeClient` with its
  own `NonceAllocator`) each hold a private nonce sequence and the venue answers `21104`. Reproduced
  live, twice. `LighterClient::shared_nonce_allocator()` / `with_nonce_allocator()` exist so one stream
  can be shared; `Session` does it for you.
- `Session::connect` **primes** the nonce (`prime_nonce`) and must not consume a value, or the first
  order starts at `seed + 1` and leaves a gap. `release_if_last` reclaims only when nothing else was
  allocated since.
- Failures are tri-state (`NotSent` / `Rejected` / `Ambiguous`); `may_have_executed()` is true only for
  `Ambiguous`, and retrying that case risks a duplicate order.
- `WsOrderClient::write_tx` + `await_ack` split the write from the acknowledgement, which lets the
  dispatch lock cover *allocate → sign → write* while acks are awaited concurrently.
- `tests/session_nonce.rs` proves it: 128 submits across 32 tasks produce exactly the seeded contiguous
  nonce range, in arrival order. Keep that test green.
- **Measured venue semantics** (`examples/live_nonce_matrix.rs`, mainnet): the nonce stream is
  **strictly sequential** — skipping ahead is `21104 invalid nonce` — and a **refused transaction does
  not consume its nonce** (`/nextNonce` unchanged after a `21711`). A client that increments on failure
  wedges the key: every later order is `21104` until the stream is re-read. So `Session` re-syncs before
  the next allocation after any `Rejected`/`RateLimited`/`Ambiguous`, `LighterClient::send_tx`
  invalidates its cached stream on any failure, and a refused nonce is **reused**, never skipped.
- The venue also rate-limits per key: `23000 Too Many Requests!: Not enough volume quota` after a few
  hundred transactions in a burst, recovering over minutes. `SubmitError::RateLimited` models it; HTTP
  `429` becomes `ApiError::RateLimited` with `Retry-After` (`SendGuarded`, used by every JSON call).
- **A `5xx` is never a venue refusal.** The classifier reads `Lighter error (code N)` as "the venue
  answered and refused it, safe to resubmit" and any other body-bearing failure as `Ambiguous`. A
  gateway `502`/`504` means the request may have landed and the answer was lost, so no code is ever
  derived from the status and a body `code` is ignored on 5xx — otherwise `504` + `null` becomes
  "refused, resubmit" at exactly the moment a double fill is possible. Body codes are honoured on
  2xx/4xx, as a number **or** a quoted string (`{"code":"21706"}`), because a quoted refusal read as
  success is the same bug from the other side. Locked by `tests/submit_classification.rs`;
  `venue_code_of` / `status_error_message` in `src/lib.rs` are the only places that encode it.

## 3c. Verified against live mainnet (2026-12-03)

Everything below was confirmed by placing real post-only orders on `mainnet` with a real API key, not
by reading a spec. Treat it as harder evidence than anything else in this file.

**Auth token transport — confirmed.** All nine authenticated GETs (`accountLimits`, `accountMetadata`,
`accountActiveOrders`, `pnl`, `liquidations`, `tokens`, `transferFeeInfo`, `fastBridgeInfo`,
`l1Metadata`) are accepted with the token in an `authorization` **header**, verbatim, no `Bearer`
prefix. Run `cargo run -p api-client --example auth_check` to re-verify a key.

**WS order frames — confirmed, and the traps are real.**

| | request | reply |
|---|---|---|
| single | `{"type":"jsonapi/sendtx","data":{"id","tx_type","tx_info":<object>}}` | `{"code":200,"id","tx_hash":"<hex>","remaining_send_tx","predicted_execution_time_ms"}` |
| batch | `{"type":"jsonapi/sendtxbatch","data":{"id","tx_types":"[14,14]","tx_infos":"[\"{...}\",\"{...}\"]"}}` | `{"code":200,"id","tx_hash":["<hex>","<hex>"],"volume_quota_remaining"}` |
| rejection | — | `{"error":{"code":21501,"message":"invalid tx info"},"id"}` |

* **Both batch fields are JSON strings, and the elements of `tx_infos` are JSON strings too** — the
  signed tx is double-encoded. An array gives `30007 'tx_types' field not found`; objects inside the
  string give `21501 invalid tx info`.
* **One reply per batch**, `tx_hash` an array **in input order**. Waiting for N replies makes a healthy
  batch time out after the exchange already accepted it.
* `id` is echoed in both cases, so correlation is by `id` as implemented.
* A rejection is `error{code,message}` with **no `code` and no `tx_hash`** — so a decoder that uses
  `#[serde(default)]` and does not look for `error` reads a rejection as success. That bug existed here
  and is now pinned by `WsTxAck::from_reply`, which classifies before it decodes.

**Order constraints learned the hard way.**

* **`order_expiry` must be ~10 minutes out.** 30 s gives `21711 invalid expiry`. The 10-minute default
  works. Our local validation accepts the short value, so this is a server-side rule only.
* **`min_quote_amount` ($10) and `min_base_amount` (0.00007 BTC) both bind.** A **partial fill** can
  leave a position smaller than either — and then *no order is allowed to close it*. A maker-only key
  cannot take (see below), so that dust is stuck until it is grown to a tradable size with an
  opposite-side order. This happened live: a post-only bid filled 0.00005 BTC on a 0.0003 order.
* **A maker-only API key cannot take liquidity**: a crossing/IOC order returns
  `62007 maker-only api key can only send 0ms delay transactions`. Only post-only orders work, so a
  "flatten" must be a resting order that fills.
* **An account starts at 1x, and only `UpdateLeverageTx` (tx 20) raises it.** Market 1's
  `default_initial_margin_fraction: 500` is a *ceiling*, not what a new account gets: with 5.09 USDC of
  collateral every ~$10.4 order was refused `21739 not enough margin` until tx 20 was sent, after which the
  same order was accepted. So `21739` on a small balance usually means **leverage was never set** for that
  account, not that the venue demands full notional.
* **`initial_margin_fraction` on a live position is a percentage, not a fraction**: a 20x position reports
  `"5.00"`, i.e. 5% reserved. Reading it as `10000/5` yields a nonsense 2000x. It is the only honest way to
  confirm which leverage the exchange actually applied.
* **How many resting orders a balance supports** = `collateral / (IMF × order notional)`. Measured exactly:
  at 20x with a $10.16 minimum order, 5.07 USDC funded **9** orders and refused the 10th (`21739`) —
  9 × 10.16 × 5% = $4.57 fits, 10 × 10.16 × 5% = $5.08 does not. Since `min_quote_amount` is $10 everywhere,
  a 50-order batch needs roughly $26 of collateral; you cannot reach the cap on a small account.
* **500 signed transactions on 5 USDC is routine.** `ws_churn_smoke` recycles a window of 5 over the
  WebSocket order channel (one batch frame of creates, one of cancels) and ran **50 rounds = 500 txs** with
  0 nonce errors and 0 `21739`s; cancel frames take the same batch path, so the double-encoding contract is
  proven for tx 15 as well as tx 14. Batch-frame round trip: creates p50 142 ms, cancels p50 134 ms — a
  whole frame costs about what a single order costs.
* **Reconnect is proven against a real drop**, not a mock: `ws_reconnect_smoke` bridges the client through a
  local cuttable relay to the real exchange, severs the session, and confirms the resilient loop re-dials and
  keeps signing. The case that matters is a **frame delivered and its reply lost** — the client reports
  `may_have_executed = true`, `retryable = false`, and reconciliation showed the order really had executed,
  so a retry would have double-placed it.
* **A small balance is not a limit on order *traffic*, only on concurrent orders.** Cancelling returns the
  margin immediately (verified: 20 cycles of place-4/cancel-4 on 5.07 USDC, 101 signed transactions, zero
  `21739`), so a rolling window recycles the same few dollars indefinitely. `order_churn_smoke` does this and
  is the right way to load-test order paths on a small account — not by raising the order count.
* **Every cancel is a full L2 transaction**: `CancelOrderTx` (15) and `CancelAllOrdersTx` (16) each get their
  own Poseidon hash, signature and nonce, costing the same ~144 ms round trip as a create. A create ack
  carries a tx hash, **not** an order index, so cancelling one specific order means reading the index back
  from `/accountActiveOrders` first.
* **The order-margin reservation is not exposed.** While orders rest, both `available_balance` and
  `cross_initial_margin_requirement` stay unchanged, so there is no way to read back headroom — the
  accept/`21739` outcome is the only signal, and a per-order model has to be inferred by bisecting order count.
* **The maker-only restriction is per transaction class, not per order.** `62007 maker-only api key can
  only send 0ms delay transactions` came back for `UpdateLeverageTx` (tx 20), while the same key sends
  create/modify/cancel/cancel-all fine. So on a maker-only key the leverage and margin mode are **fixed**,
  and IOC/taker entries are impossible too — both need a non-maker key. Do not build a recovery path around
  raising leverage without first checking the key type.
* **Stop-loss / take-profit are dedicated order types**: `ORDER_TYPE_STOP_LOSS` (2) /
  `ORDER_TYPE_TAKE_PROFIT` (4), each needing IOC + non-zero trigger + non-zero expiry. A pair of bare
  reduce-only triggers is refused as `GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER` (1) with
  `21701 invalid base amount` and accepted as `GROUPING_TYPE_ONE_CANCELS_THE_OTHER` (2). Verified live:
  both children rest, both reduce-only, position closes cleanly afterwards.
* **Size units differ between harnesses and produce phantom `21739`s.** `ws_live_smoke` takes a *decimal
  base amount* (`SMOKE_SIZE=0.00021` = 0.00021 BTC); `leverage_smoke` takes *exchange units* (integer
  `size_decimals` units). `SMOKE_SIZE=21` therefore means **21 BTC (~$1.08M)** and is correctly refused for
  margin at any leverage. This cost two sessions of misdiagnosis — check the unit before the venue.
* **A hard-coded price goes stale.** The partial fill above happened because the price was chosen from
  a book read minutes earlier and BTC then moved ~1.2% through it. `ws_live_smoke` now re-reads the
  book at submit time and refuses anything closer than 0.10% to the touch — keep that guard.

**Do not range-check market indexes.** Go's constants (`MinPerpsMarketIndex` 0 … `MaxPerpsMarketIndex`
254, spot 2048…4094) are stale against mainnet, which currently lists **253 markets, all
`market_type: "perp"`, ids up to 14796**: `SOXS` = 14073 and `ANT` = 10902 are `status: "active"`, and
binary-options markets sit at 1001. The SDK's validation rejected everything outside those ranges — 19
live markets, **every BO order**, and SL/TP on them. `validation::market_index` now rejects only
negatives and `is_perps_market` means "not spot, not negative". The authoritative classification is the
order book's `market_type`; never re-derive it from a hard-coded range. Regression tests:
`tests/order_validation_matrix.rs::live_perp_market_ids_outside_go_ranges_are_accepted` and friends.

**One nonce allocator per (account, api_key), demonstrated.** Driving REST and WS from two allocators
in one process produced `21104 invalid nonce` immediately, then left the allocator unseeded. If you mix
transports, cancel through the same one you submitted through.

## 4. Traps that produce silent failures

Ranked by how much debugging they cost. Every one of these has actually happened here.

1. **Wrong key scheme for the network.** Signs fine, rejected on submit. Check `Network::support_for`.
2. **Reusing nonces.** Two `send_tx` calls that each fetched their own nonce. Fixed by the allocator — use it.
3. **Wrong chain id.** Mainnet 304 vs testnet 300. Signing for the wrong one yields a valid signature the server rejects. Robinhood is 466324, but `robinhood-testnet` is **also 300**, so a chain id cannot identify a deployment on its own — see §10.
4. **Fixed-size array fields serialize differently.** In Go, `[33]byte` marshals to a JSON **number array** while `[]byte` marshals to **base64**. Tx 54's `PubKey` is the number array; every other tx's is base64. Match the array-ness, not just the bytes.
5. **EIP-191 prefix length.** Derive it from `msg.len()`. Hard-coding 40 breaks auth tokens.
6. **Auth-token suffix encoding.** Lowercase hex (ECDSA) vs base64 (tx `Sig`).
7. **L1 vs L2 signature.** L1 signatures keep the recovery id (65 bytes, `v` = 27/28); L2 signatures trim it (64 bytes). Dropping `v` from an L1 signature makes it unverifiable, not merely unconventional.
8. **Nonce and expiry are inside the L1 registration body.** Sign the L1 body *after* resolving them, or the signature covers stale values.
9. **Schnorr signatures are non-deterministic** (random nonce per signature). Never assert two Schnorr signatures are equal. ECDSA (RFC 6979) *is* deterministic — those are asserted byte-exactly against Go vectors, so a mismatch there means real wire breakage.
10. **The auth token is an `authorization` HEADER, not a query parameter.** Lighter's spec types it as a header on 43 paths and the official Python client sets `_header_params['authorization']`. This crate used to send `?auth=` everywhere, which would 401 on a live network and also wrote a credential into URLs where proxies log it. Token goes verbatim — **no `Bearer ` prefix**. Never attach a token to an endpoint whose spec does not declare one.
11. **WS vs REST `tx_info` differ, and the batch frame is double-encoded.** REST takes `tx_info` as a JSON *string*. The single-tx WS frame (`jsonapi/sendtx`) takes the parsed **object**; the batch frame (`jsonapi/sendtxbatch`) takes `tx_types` and `tx_infos` as JSON **strings**, whose `tx_infos` elements are themselves JSON **strings**. Putting `id` at the envelope top level, sending the REST string form in a single-tx frame, or using arrays in a batch frame produces frames the server rejects (`30007`, `21501`) — and a batch answers with **one** reply whose `tx_hash` array is in input order.
12. **Never resubmit a submission whose outcome is unknown.** `may_have_executed()` exists for this. A retry after a timeout can double-fill; reconcile with `get_account_active_orders` instead.
13. **`cargo test --workspace` occasionally fails to link** with `LNK1104` under parallel builds (file lock on a fresh `.exe`). Not a code defect. Re-run, or use `-j 1`. Two agents running cargo on one box also makes the localhost WS tests look flaky — they are not; run them alone to confirm.
14. **A CloudFront `403` is not an auth failure.** `currentHeight`, `blocks`, `txs`, `block`, `blockTxs`, `currentStatus`, `accountTxs` and `livePoints/total` answer `403` for **every** transport — no token, `authorization` header, `?auth=` query, even a browser User-Agent — with a CloudFront HTML body starting `<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN"` and `X-Cache: Error from cloudfront` (or an empty body with `X-Cache: FunctionGeneratedResponse from cloudfront`), while `feeTiers`, `orderBooks`, `events`, `accountMetadata` and `trades` answer `200` on the same connection. Do not "fix" it by minting a token or moving one into a header — the path is CDN-denied and nothing client-side can clear it. Evidence and harness: `docs/REST_ENDPOINTS.md`, `examples/auth_transport_probe`.
15. **A module that builds a URL itself must not be handed to an `endpoint()`-based helper.** `rest/referral.rs` did exactly that, and all eight `referral/*` calls went out as `https://hosthttps//host/api/v1/referral/get?...` — dead until rebuilt as bare paths; `referral_get` now answers `200` live. The helper prepends the base URL; the caller must not have done it too.
16. **Quotas are three buckets, not one.** A successful ack carries `remaining_send_tx` and `remaining_cancel_tx` (both `4999` observed) plus, for post-only traffic, the message `{"ratelimit": "didn't use volume quota"}`. With the volume quota exhausted, a single post-only create and a single cancel are still accepted, while `modify_order`, `cancel_all_orders` and any taker/market order are refused `23000 Too Many Requests!:  Not enough volume quota` — cancel-all (tx 16) is charged as **trading**, not as cancelling, so "cancel is cheap" holds per order only. Details: `docs/REST_ENDPOINTS.md`.

## 5. Binary options

**A BO order is an ordinary order.** Tx 14/15/16 against the market's *public* market
index. No special signing, no special tx type. Tx 49/50/52 are **operator market
management** (create / settle / update the book on a slot) and are not needed to trade —
this SDK does not implement them, deliberately.

Getting BO wrong is almost always a *discovery* mistake, not a signing mistake:

- **BO markets are not in `/api/v1/orderBooks`.** They are only reachable through
  `/api/v1/events`, in `EventDetail.order_books`. Searching the order-book list returns
  nothing and looks like "BO is unsupported".
- **`size` is a magnitude; direction is `sign`** (`1` = YES, `-1` = NO). Reading `size`
  alone reports every position as long-YES.
- **Timestamps disagree across endpoints.** Market metadata (`start_timestamp`,
  `end_timestamp`) is unix **milliseconds**; `UpDownCandle.timestamp` is unix **seconds**.
  Mixing them returns an empty range with no error.
- **`settlement_pnl: null` means "not settled yet"**, not zero. A real zero is
  `"0.000000"`. Collapsing them reports pending outcomes as settled flat.
- **There is no strike and no underlying field.** These are up/down series; the
  underlying lives in the series tag (`btc-updown-30s`) and in `UpDownCandle.symbol`.
  Do not add fields for them.
- **`/api/v1/portfolio/boPnl` returns event-grouped P&L, `/api/v1/upDownCandles` returns
  provider prices** (`chainlink`), not Lighter's own book.

See `api-client/src/binary_options.rs` and the `binary_options_trade` example.

## 6. Latency — the operating rules

Measured on this machine (`i7-10750H`, 12 logical cores). Column 2 is this SDK; the last two are
the official SDKs signing the *same-level* operation (full L2 create-order, including tx hashing and
JSON), measured on the same box by `bench-external/`:

| Full L2 create-order, 1 thread | sig/s | p50 | p99 |
|---|---:|---:|---:|
| **Rust (this SDK)** | **17,354** | **54.8 µs** | **108.6 µs** |
| Go SDK | 2,319 | 408 µs | 731 µs |
| Python SDK (Go DLL via ctypes) | 2,230 | 426 µs | 758 µs |

p99.9 of build+sign→POST body: **Rust 140.5 µs vs Go 969.4 µs vs Python 935.5 µs** (1 thread, 200k
samples; Python 60k) — 6.9×. At 6 threads (one per physical core): Rust 432 µs vs Go 1 683 µs vs Python
2 947 µs. At 12 threads on 6 physical cores **the tail converges to ~8 ms for all three**: that is
kernel preemption, not crypto. **Size signing pools to one thread per physical core.** Cold start (process → first
signature): Rust 8.7 ms, Go 8.9 ms, Python 1,237.6 ms. Full methodology and caveats:
`LATENCY.md` and `bench-external/RESULTS.md`.

Before/after the fixed-base rewrite:

| | original | 4-bit table | **6-bit table (now)** |
|---|---:|---:|---:|
| p50 sequential | 233.8 µs | 64.6 µs | **54.8 µs** |
| p99 sequential | 426 µs | 123.8 µs | **108.6 µs** |
| sequential throughput | 4,155/s | 14,752/s | **17,354/s** |

Window width is arithmetic, not taste: `add_affine` is 575 ns and a constant-time select is **2.4 ns**
(0.4 % of an addition), so the optimum is 6 bits — 54 positions × 63 entries. Wider turns back up
(7-bit: 40.5 µs, 8-bit: 47.5 µs) as the selects accumulate. A *signed* window needs `2^(w-1)` entries,
not `2^(w-2)` (odd-digit recoding only works for odd scalars), so it ties rather than wins — don't
"improve" this into Booth recoding. Pricing table and the full correction history: `LATENCY.md`.

Rules that keep it there:

- **First signature costs ~4.3 ms** — the 6-bit table is 3,402 points. `LighterClient::new()` already starts the Schnorr table build on a background thread (`signer::warmup_in_background()`, spawn-once), so the first order does not absorb it. Still call `client.warmup()` once at startup for the network half. Without it the first signature pays ~1.8 ms of table build (32x a warm sign) and the first request pays a TCP+TLS handshake. Measured break-even against the Go SDK is the **4th-5th signature**: at 1 signature Go wins 3.6x, at 1 000 Rust wins 7.1x. A process that lives for a single signature should not warm up; every real workload should.
- **Signing is CPU-bound; use `SigningPool`, not async, to parallelize it.** It keeps one thread per
  **physical** core alive, splits each batch across them, and signs a slice on the calling thread so
  a batch of `n` costs `ceil(n / (threads + 1))` signatures of latency. Measured, 8 hashes/batch:

  | strategy | p50 | p99.9 | sig/s |
  |---|---:|---:|---:|
  | sequential (1 core) | 404 µs | 980 µs | 18,722 |
  | spawn per batch (`thread::scope`) | 321 µs | 705 µs | 24,540 |
  | **`SigningPool` (6 workers = physical cores)** | **126 µs** | **337 µs** | **59,793** |

  A single signature through the pool costs the same as signing directly (`sign_batch` with one
  hash, or `sign()`, never touches a channel) — so there is no reason not to use it. The same
  benchmark with 12 workers instead of 6 is **2.3x worse at p99.9 and 17% worse in throughput**:
  SMT does not help a single dependent chain of multiplies, it only adds preemption. That is why
  `recommended_threads()` reads the SMT ratio from CPUID (`available_parallelism()` reports
  *logical* cores and is 2x too high on every SMT machine).
- **POST latency is transport, not signing.** The HTTP client keeps sockets for 300s, disables Nagle, and sends HTTP/2 keep-alive pings. Don't create clients per request.
- **For streaming trading, keep the WS connected.** `connect_resilient` replays subscriptions, refreshes auth tokens per reconnect, resets its retry budget after a healthy connection, and treats 45s of silence as a dead socket. Call `shutdown()` when done — a dropped receiver alone leaves the loop running.
- **Do not add work inside `sign_tx`.** No logging, no allocation growth, no JSON in the hot path.

## 7. Verification gates

```bash
cargo test --workspace -j 1     # everything is offline and mock-based
cargo clippy --workspace --all-targets
cargo run --release -p api-client --example bench_signer    # signing latency
cargo run --release -p api-client --example bench_startup   # cold/warm startup
```

Two suites are **conformance oracles** — a failure there means the wire format broke, not that the test is flaky:

- `signer/tests/ecdsa_conformance.rs` + `api-client/tests/ecdsa_pubkey_tx.rs` — byte-exact against vectors minted from lighter-go PR #107, stored in `testdata/ecdsa_vectors.json`. Vectors pin the upstream commit; if upstream moves, diff the file deliberately.
- `crypto/tests/fixed_base_test.rs` — the signing fast path must be bit-identical to the generic ladder.

## 8. Conventions

- Source uses **extensionless relative imports**; the ESM build step is not relevant here, but keep imports relative (no `@/` alias).
- Optional fields serialise as `null`, not omitted, where the reference SDK does that (`L2TxAttributes`).
- Never log private keys, auth tokens, or L1 signatures. `EcdsaKey`'s `Debug` already redacts.
- **Examples must not print auth tokens.** Two did — `create_auth_token` and `read-only/generate_token` — and both now print a masked form by default, revealing the value only behind an explicit opt-in (`SHOW_TOKEN=1`). An auth token is a **bearer credential equivalent to the API key** for its 600 s lifetime: whoever holds it can act as the key, so treat it exactly like the key — never in logs, URLs, or shell history.
- `.env` is gitignored. Live examples are gated behind explicit env flags (`RUN_LIVE_ORDERS=1`) and must not leave positions open.
- Examples must be **self-cleaning**: place, verify, cancel.

### REST surface: parity is measured, not assumed

The parity baseline is the newest published official client (**`lighter-sdk` 1.3.1** on PyPI), not the
vendored `lighter-python/openapi.json`, which is older (78 registered paths vs the client's 90). All 90
paths the 1.3.1 client calls are now reachable through this SDK; `docs/REST_ENDPOINTS.md` lists what was
added, the three auth shapes, and every place the **live venue disagrees with the vendored client** —
measured with GET-only probes (no credentials, no side effects):

- `/api/v1/apiKey` (singular) does not exist (403 to everything). The endpoint is `/apikeys` (plural) and
  it is **public**; `check_api_key` calls only that one now.
- `feeTiers` user tiers carry four fields the client does not model (`twap_fee_ticks`, `taker_latency_ms`,
  `send_tx_rate_limit`, `max_sub_accounts`), and `filter` accepts only `perps|spot|bo|all`.
- `pnlLeaderboard` rejects `time_window=1d`; only `7d`, `30d`, `all` are accepted, and four parameters are
  mandatory.
- `priceOracleInfo` `index` and `mark` share one shape carrying freshness flags (`stale`,
  `awaiting_sources`, `awaiting_verification`, `last_accepted_at_ms`) — model them, a stale price is not a
  quotable price.
- Auth tokens travel in the **`authorization` header**. A few paths accept `auth=` in the query string
  (the spec does for `export/historicalTrades`, `referral/points`, `referral/stats`); the SDK never puts a
  token in a URL for its own convenience, because URLs end up in logs.
- `SubmitAck::volume_quota_remaining()` / `has_quota()` surface the venue's `volume_quota_remaining` —
  the only warning before a `23000 Too Many Requests!: Not enough volume quota` refusal.

## 9. Where to look

| Need | File |
|---|---|
| Add a tx type | `api-client/src/tx/requests.rs` (+ `constants.rs`, `l1.rs` for L1 bodies) |
| Change signing | `signer/src/lib.rs`, `signer/src/ecdsa.rs` |
| Parallel signing | `signer/src/pool.rs` |
| Curve / Poseidon2 | `crypto/src/schnorr.rs`, `poseidon-hash/src/lib.rs` |
| Nonce behaviour | `api-client/src/nonce.rs` |
| WS lifecycle (market data) | `api-client/src/websocket.rs` |
| WS order transport | `api-client/src/ws_order_client.rs` |
| WS trading (nonce + sign + submit) | `api-client/src/ws_trade_client.rs` |
| REST endpoints added for parity | `api-client/src/rest/` |
| REST endpoint auth shapes + live corrections | `docs/REST_ENDPOINTS.md` |
| WS channel list, auth, and grammar quirks | `docs/WS_CHANNELS.md` |
| Binary options | `api-client/src/binary_options.rs` |
| Scheme × network policy | `signer/src/network.rs` |
| Venues (Core + Robinhood) | `api-client/src/venues.rs` |

## 10. Networks — Core, Robinhood, and both at once

Four deployments, **one client type**. Only two things differ: the base URL and the L2 signing
`chain_id`. Signing, tx bodies and the WS protocol are identical everywhere.

| `Network` | base URL | WS URL | chain id |
|---|---|---|---|
| `Mainnet` (Lighter Core) | `https://mainnet.zklighter.elliot.ai` | `wss://mainnet.zklighter.elliot.ai/stream` | 304 |
| `Testnet` | `https://testnet.zklighter.elliot.ai` | `wss://testnet.zklighter.elliot.ai/stream` | 300 |
| `Robinhood` | `https://api.rh.lighter.xyz` | `wss://api.rh.lighter.xyz/stream` | 466324 |
| `RobinhoodTestnet` | `https://api.rh-testnet.lighter.xyz` | `wss://api.rh-testnet.lighter.xyz/stream` | 300 |

- **Construct with `LighterClient::for_network(network, key, account, api_key)`**, not
  `new(url, …, chain_id)`: it takes the host *and* the chain id from the same enum, so they cannot be
  decoupled. `new` stays for custom/self-hosted endpoints.
- The table lives in `signer/src/network.rs`: `api_base_url()`, `ws_url()`, `from_name()`,
  `from_base_url()` (host-based; tolerant of scheme/slash/path/port/case), `all()`. `LighterClient::ws_url()`
  derives the stream URL with the same rule as `CombinedClient::derive_ws_url`.
- **Chain id 300 collision.** `Testnet` and `RobinhoodTestnet` share 300; only the host separates them.
  `Network::from_chain_id(300)` therefore keeps returning `Testnet` — a test locks that, and the policy
  answers (key scheme) are the safe ones. Use `from_base_url` / the `Network` you configured when the
  deployment matters; do not try to make `from_chain_id` lossless.
- **Both venues, optionally:** `VenueClients { core, robinhood }`, keyed by `Venue::Core` / `Venue::Robinhood`.
  Build with `with_core` / `with_robinhood`, or `VenueClients::from_env()`, which reads `CORE_*`
  (falling back to `API_PRIVATE_KEY` / `ACCOUNT_INDEX` / `API_KEY_INDEX` / `LIGHTER_NETWORK`, default
  `mainnet`) and `RH_*` (default `robinhood`) **independently**: an absent venue is `None`, not an error;
  a present-but-invalid value *is* an error. `client_for_network()` maps both Core deployments to `core`
  and both Robinhood deployments to `robinhood`. Signing state is per client, so the venues keep
  independent nonces; `warmup_all_best_effort().await` warms both (signing tables + TCP/TLS).
- Never log a key. `VenueClients`' `Debug` prints chain id, key *scheme* and URLs only.
- Offline demo: `cargo run -p api-client --example dual_venue` (no socket unless `DUAL_VENUE_WARMUP=1`).
