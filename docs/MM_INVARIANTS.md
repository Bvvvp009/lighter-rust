# MM / bot invariants — read this before you trade

This SDK is built for automated trading. Everything below is either enforced in code or a venue
rule that was learned by getting rejected live. Violating one of these costs orders, or money.

## 1. One writer per `(account, api_key)`

Use [`Session`](../api-client/src/session.rs). It owns the signer, the nonce stream, the REST pool and
the order socket, and every clone shares them.

```rust
let session = Session::connect(SessionConfig { /* … */ }).await?;   // ready when it returns
let worker = session.clone();                                        // same nonce stream
tokio::spawn(async move { worker.submit(&mut tx).await });
```

**Never** build two clients for one key. Two `LighterClient`s, or one REST client plus a
`WsTradeClient` constructed with its own allocator, each hold a private nonce sequence and hand out the
same values. The venue answers `[21104] invalid nonce`. This was reproduced live, twice, during
development — once in a benchmark that mixed REST cancels with WS submits.

A second **process** using the same key is outside anything this SDK can coordinate. One key, one
writer process. If you must move a key between processes, stop the first one, then
`session.resync_nonce().await` in the second.

## 2. Nonces are primed, never skipped

- `Session::connect` **primes** the stream (`prime_nonce`) — it learns the venue's next nonce without
  consuming it. The first order uses exactly that value.
- Allocation happens under the dispatch lock, so N concurrent tasks get N distinct nonces.
- `release_if_last` returns a nonce **only** when it provably never left the process and nothing has
  been allocated since. This is why a locally rejected order leaves no gap.
- `resync_nonce` is for "the sequence moved for a reason I know" (operator action, another writer).
  **Do not call it while submissions are in flight** — it can hand out a nonce that is already on the
  wire.

A gap is not free: the venue may refuse everything after it, and a wedged key is an outage.

## 2b. What the venue actually does with nonces (measured, not assumed)

Four facts, measured on mainnet against account 692603 (`examples/live_nonce_matrix.rs` reproduces
them). Everything above follows from these, so they are worth stating exactly:

| question | measurement | consequence |
|---|---|---|
| Ordered burst, 32 tasks on one key | **64 / 64 accepted, zero `21104`** (depths 1, 8, 32, 64) | the dispatcher's ordering is enough; no retry layer is needed for concurrency |
| Frames written out of order | only the in-order prefix is accepted; the rest get `21104` (2/8, 2/32, 1/64 accepted) | the venue requires **strict** sequence — this is why the SDK writes in nonce order |
| Nonce skipped, `base+3` while `base` expected | **`21104 invalid nonce`** | gaps are fatal: never advance past a nonce that was not applied |
| Refusal (`21711 invalid expiry`), then read `/nextNonce` | **unchanged** (2864 → 2864) | a refused transaction **does not consume** its nonce — it must be reused |
| 250+ transactions in a burst | `23000 Too Many Requests!: Not enough volume quota` | quotas exist per key; a burst test can exhaust them for several minutes |

Because a refusal consumes nothing, a client that increments its counter on failure hands the venue a
gap and **every later order fails `21104`** until it re-reads the stream. That failure was observed live
(six cancels in a row, all `21104`). The SDK therefore:

* re-syncs automatically before the next allocation after any `Rejected` / `RateLimited` / `Ambiguous`
  outcome (`Session`), and waits for outstanding acknowledgements first so a re-read cannot rewind onto
  a nonce that is still in flight;
* reuses the nonce the venue still expects, rather than skipping it;
* invalidates the cached stream on any `LighterClient::send_tx` failure, so the next call re-reads it.

`RateLimited` covers the venue's in-body `23000`; HTTP-level `429` surfaces as `ApiError::RateLimited`
with the `Retry-After` value — nothing was applied in either case.

## 3. Outcomes are tri-state — never guess

| outcome | meaning | action |
|---|---|---|
| `SubmitError::NotSent` | never transmitted, nonce reclaimed | resubmit freely |
| `SubmitError::Rejected` | venue answered and refused | fix the cause, then resubmit |
| `SubmitError::Ambiguous` | transmitted, no usable answer | **reconcile first** — it may be live |
| `SubmitError::QueueFull` | refused locally before any nonce | back off, resubmit |
| `SubmitError::Closed` | session shut down | nothing was sent |

`may_have_executed()` is true only for `Ambiguous`. Blindly retrying that case is how a bot ends up with
two resting orders where it expected one.

## 4. Warm means exactly this, and nothing more

`Session::connect` returns only after: signer tables built · nonce stream primed · HTTP pool warm
(plus `prewarm_connections` extra sockets) · order socket connected (when a WS URL is given).

It does **not** mean allocation-free signing or that a connection is never re-established. Measured
steady state on mainnet, from a retail Windows box: signing **52 µs**, submit→ack **127 ms** over WS
(**141 ms** over REST), of which the network floor is **11.5 ms**. Signing is 0.04 % of the wait; the
venue's own sequencing path is 91 %. Optimise round trips and batching, not the signer.

## 5. Batch or you will not keep up

One order costs one acknowledgement (~127 ms) → **7.9 orders/s** per key serially. Five orders in one
WS frame cost the same single ack → **38.7 orders/s**. The signer does 17,354/s, so the venue, not the
SDK, is the ceiling. `Session::submit_many` reserves a contiguous nonce block and writes in input order.

Batch size is capped at 50 transactions per frame; `submit_many` refuses anything larger before
allocating.

**A refused batch is atomic — measured on mainnet.** `examples/batch_atomicity_probe.rs` submitted two
cancels in one `sendTxBatch`: one naming a resting order, one naming `order_index = 2^60-1` (an id no
order can hold). The venue refused the batch whole (`21501 invalid tx info`) and the *valid* cancel did
not apply — the order was still resting on three reads at ~700 ms spacing. So a batch **refusal** means
nothing changed: fix the cause and resend, with no half-applied state to reconcile.

That guarantee covers refusals only. An **ambiguous** batch (bytes written, no ack) is still unknown and
must be reconciled by reading active orders before resending — atomicity says what a refusal means, not
what silence means. A refusal body may also omit `tx_hash` / `predicted_execution_time_ms` /
`volume_quota_remaining`, so never depend on those fields being present on failure.

## 6. Venue rules learned by rejection

| rule | symptom | consequence |
|---|---|---|
| Order expiry below ~60 s is refused | `[21711] invalid expiry` | use ≥ 600 s, clamp to the market's window |
| BO markets reject `reduce_only` | `[21618] invalid order type for market` | close a BO position with a **plain** sell |
| BO is fully cash-collateralised | `[21304] not enough asset balance` | one 5-unit quote at ~0.5 consumes half of a $5 account |
| `/accountInactiveOrders` caps pages at 100 | HTTP 400 | request ≤ 100 per page |
| `client_order_index` must be unique per market | duplicate-order refusal | use a monotonic counter, not `now_ms()` |

## 7. Shutdown

`session.shutdown()` refuses new submissions and closes the socket. Submissions already in flight keep
their own outcome — treat anything unresolved at shutdown as `Ambiguous` and reconcile on restart
before resubmitting.

## 8. Secrets

The private key is never logged: `SessionConfig`'s `Debug` prints `<redacted>`, and the logger redacts
secret-looking fields. Do not `println!` the key or a signed transaction that embeds an unexpired
authorisation.
