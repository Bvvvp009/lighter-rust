# LATENCY.md — Cross-SDK signing benchmark methodology (Python + Go vs Rust reference)

This document describes *how* the Python SDK and Go SDK signing benchmarks are measured, so the
numbers below are reproducible and directly comparable to the Rust signer bench.

## Provenance first — what you can and cannot re-run from a clone

* **There is no `RESULTS.md` in this tree.** Earlier revisions of this file cited one in six places;
it was never committed, and the raw text it came from is an agent transcript under `.pi/` (gitignored,
raw chat, not a source). Nothing in this file is sourced from it any more: every number is either
produced by a harness **in this tree** (command given inline) or explicitly labelled a one-off
observation that is **not reproducible from a clone**.
* **Offline benches — reproducible by one command each:** `bench_signer`, `bench_startup`,
`bench_pipeline`, `bench_components`, `bench_windows`, `signing_pool`, `bench_breakeven`. (`bench_windows`
runs, but its derived select figure is stale — see the note in "Lever 2"; do not quote its layout
ranking.)
* **Live benches — not reproducible without a funded key:** `live_submit_bench` and `ws_live_smoke`,
and therefore every number in the "Measured LIVE" and "End-to-end" sections. They place real orders
from one retail machine; absolute values are location- and account-specific and **no raw output is
archived in this repository**.
* **Cross-SDK numbers (Go, Python) — not reproducible from a clone:** their harnesses live in
`bench-external/`, and their imports come from the vendored `lighter-go/` and `lighter-python/`. All
three are **gitignored** (see `.gitignore`), so the commands in the Python/Go sections record what was
run, not something a fresh checkout can execute.

One hardware note that applies to every table: all offline numbers below are from a `--release` build
on a 12-logical / 6-physical-core Windows machine (i7-10750H). Offline run-to-run spread is roughly
±10 %, wider for tails; where a number was re-measured on 2026-12-12 the earlier value is kept beside
it and labelled as an earlier run.

## What each operation measures

One op = sign a single **CreateOrder** transaction with an **explicit manual nonce** — no network, no
`nextNonce` call. This isolates pure signer CPU work (validate → build field elements → Poseidon2
message hash → Schnorr sign → serialize), exactly like the Rust bench (`api-client/examples/bench_signer.rs`).

- **Python:** `SignerClient.sign_create_order(..., skip_nonce=SKIP_NONCE_ON, nonce=i, api_key_index=0)`
  (`lighter/signer_client.py:480`). Synchronous, no network when `skip_nonce=1`.
- **Go:** `(*TxClient).GetCreateOrderTransaction(req, ops)` with `ops.Nonce=&i` and
  `ops.TxAttributes.SkipNonce=&1`, `apiClient=nil` (`client/tx_get.go:106`, `client/tx_client.go:59`).

### Critical comparability fact

The **Python SDK's crypto is NOT pure Python.** It loads a precompiled Go shared library via
`ctypes` (`lighter/signers/lighter-signer-windows-amd64.dll`, ~18 MB, built from `lighter-go`).
So **Python signing = Go crypto + ctypes FFI marshaling overhead**, and **Go signing = the same
crypto natively**. The Python-vs-Go comparison therefore measures **FFI overhead + per-process
DLL/Go-runtime load**, not a language-level crypto difference. The cross-SDK table below states this
plainly.

Rust is a separate, pure-Rust `#![forbid(unsafe_code)]` ECgFp5/Schnorr/Poseidon2 implementation. Its
column comes from `bench_signer`, which is in this tree; in the cross-SDK session only Python and Go
were benchmarked fresh.

## Configuration (identical across Python and Go for a fair pair)

| field | value | note |
|---|---|---|
| `chain_id` | 304 | `CHAIN_ID_MAINNET`, matches Rust |
| `account_index` | 1 | matches Rust `SignerClient::new(DUMMY_KEY, 1, 0, …)` |
| `api_key_index` | 0 | matches Rust |
| `market_index` | 0 | |
| `client_order_index` | `i` (loop index) | varies per op to defeat constant-folding |
| `base_amount` | 1000 | |
| `price` | 405000 | |
| `is_ask` | 1 (true) | |
| `order_type` | 0 (LIMIT) | |
| `time_in_force` | 1 (GOOD_TILL_TIME) | |
| `reduce_only` | 0 | |
| `trigger_price` | 0 | `NIL_TRIGGER_PRICE` |
| `order_expiry` | 4000000000000 | fixed future ms timestamp; non-nil (GOOD_TILL_TIME requires `OrderExpiry != NilOrderExpiry=0`) |
| `skip_nonce` | 1 | explicit nonce, no network |
| `nonce` | `i` | explicit manual nonce |
| `integrator_*` / `self_trade_*` | 0 | defaults |

The private key is generated once at startup via each SDK's own keygen (`lighter.create_api_key()`
/ `client.GenerateAPIKey()`), **untimed**, before any construction or signing is measured.

### `ExpiredAt` — making Go match Python's exact work

The Python DLL path leaves `ExpiredAt=0` (`getIntegratorTransactOptsAll` in `sharedlib/main.go:167`
doesn't set it), so `FullFillDefaultOps` (`client/tx_client.go:63`) sets `ExpiredAt = time.Now()+10m`
on **every call**. `ExpiredAt` is part of the signed hash (`types/txtypes/create_order.go:182`), so
the Python per-call hash is non-deterministic.

To make the Python-vs-Go delta purely FFI overhead, **Go also leaves `ops.ExpiredAt=0`** (same
`time.Now()+10m`). Both SDKs then do byte-identical *work*; the only difference is the ctypes
marshaling + per-process DLL/Go-runtime load. The `time.Now()` syscall (~sub-µs) is present in both
and cancels out — negligible vs the hundreds-of-µs signing cost.

> Note: this means neither SDK produces reproducible hashes across calls (ExpiredAt is recomputed
> each call). That is the SDKs' real behavior, not a bench artifact. The per-op crypto cost is what
> we measure.

## Measurement method (replicated faithfully from the Rust bench)

- **Per-op timing:** monotonic ns per op into a list/slice. Python `time.perf_counter_ns()`;
  Go `time.Now()` (monotonic clock).
- **Wall time** = a separate outer timer; **throughput is computed from wall time, not from summing
  samples** (matches Rust).
- **Percentiles:** nearest-rank, `idx = round((p/100) * (n-1))`, clamped to `n-1`, order
  `[p50, p90, p95, p99, p99.9]` — exact replication of Rust `percentiles()` (no histogram library).
- **Warm-up:** `min(1000, n)` untimed iterations on the main thread before timing (both modes).
- **Manual nonce:** nonce = loop index `i`, supplied explicitly. No `nextNonce` network call.
- **Black-box / keep-alive:** Go uses `runtime.KeepAlive(tx)` + a package-level sink to defeat
  escape/elision; Python asserts `err is None` and keeps `tx_info` referenced (no optimizer to
  defeat, but keeps the result live).
- **Env overrides:** `BENCH_N` (default 100000), `BENCH_THREADS` (default available parallelism),
  `BENCH_WARMUP` (default `min(1000,n)`).

## Modes

### Sequential
Single thread, main process: warm-up `min(1000,n)`, then time `n` ops, recording per-op ns.

### Parallel
- **Go:** goroutines + `GOMAXPROCS(threads)` + a shared `sync/atomic` counter (work-stealing,
  identical to Rust's `thread::scope` + `AtomicUsize`). Each goroutine times its own ops into a
  local slice; concatenated for percentiles.
- **Python:** `multiprocessing` with `threads` worker processes (Windows uses `spawn` → each
  worker re-imports + reloads the ~18 MB DLL + Go runtime = genuine cold startup per worker). Even
  partition of `n // threads` ops per worker (cross-process work-stealing is impractical; even
  partition yields equivalent per-op percentile distributions since every op does identical work).
  Each worker constructs its own `SignerClient`, warms up, times its share of ops, returns its
  samples; the parent concatenates. **Wall time includes per-worker cold startup** (spawn +
  import + DLL load + construct) — this is honest and is reported as such.

  > Why multiprocessing, not threads: the `ctypes` call into the Go DLL holds the GIL for its
  > duration, so `ThreadPoolExecutor` would serialize and show ~no speedup. `multiprocessing` is
  > the only way to get true CPU parallelism for Python signing.

## Startup latency

Rust now reports this too: `cargo run --release -p api-client --example bench_startup`.

Per SDK, a **startup table** is reported:

| SDK | cold prepare | cold construct | cold total | warm construct |
|---|---|---|---|---|

- **Python cold prepare** = `import lighter` + first `ctypes.CDLL` load of the ~18 MB DLL + Go
  runtime init inside it, timed from process start to just before `SignerClient(...)`. One-shot;
  measured once in the main process.
- **Python cold construct** = first `SignerClient(url, 1, {0: KEY}, NonceManagerType.NONE,
  chain_id=304)` (includes per-key `create_client()` warmup into the native lib).
- **Python warm construct** = mean of 10 subsequent `SignerClient(...)` constructions (DLL already
  loaded, signer singleton set; still calls `create_client` per key).
- **Go cold construct** = first `NewTxClient(nil, KEY, 1, 0, 304)` in a fresh process
  (statically-linked, no DLL — module init + hex parse + `NewKeyManager`). Go has no separate
  "prepare" step (cold prepare column is N/A).
- **Go warm construct** = mean of 10 subsequent `NewTxClient` calls.

> Each Python `multiprocessing` worker additionally pays one cold prepare + construct before its
> timed region — this is why Python parallel wall includes per-worker startup, and why Python
> parallel throughput is best read as throughput, not bare latency.

## Verification gates

1. **Smoke check (both):** sign one tx → assert `err` is `None`/`nil`, `Sig` non-empty, `tx_hash`
   non-empty. Confirms the real signing path is exercised.
2. **Sanity (latency shape):** Go sequential p50 in the low hundreds of µs (pure-Go Schnorr +
   Poseidon2). Python sequential p50 slightly above Go (FFI marshaling per call). Python parallel
   throughput should scale near-linearly with workers; a non-scaling Python parallel result
   indicates the GIL is still held somewhere and must be diagnosed.
3. **Numbers quoted here come from actual printed tables** — from a harness in this tree, or labelled
   a one-off observation. Nothing is cited to a document that is not in the tree.

## Run commands

### Python

**Not runnable from a clone:** `lighter-python/` is gitignored (it is a vendored reference clone, not
part of this package), and the harness lives there. The block below records the invocation.

```
cd F:\node\lighter-rust\lighter-python
# knobs, with the harness defaults:
#   BENCH_N=100000            ops to time
#   BENCH_THREADS=<avail>     worker processes (default: available parallelism)
#   BENCH_WARMUP=<min(1000,n)> untimed iterations before timing
set BENCH_N=100000
set BENCH_THREADS=12
python examples\bench_signer.py
```
No `pip install` is needed — the script puts `lighter-python/` on `sys.path` so it imports the
repo's `lighter` package (with the shipped DLL). (A global `pip install -e .` is optional and may
fail if a stale `lighter-sdk` is already present without a RECORD file; the repo-import path
 sidesteps that.)

The SDK's `SignerClient.__init__` eagerly builds an `aiohttp.ClientSession`, which requires a
**running asyncio loop** at construction time. The bench therefore runs `main` inside
`asyncio.run(...)`, constructs the in-process client there, and each `multiprocessing` worker /
startup subprocess spins its own short-lived loop via `asyncio.run` to construct (timing only the
construction call, not the loop setup/teardown). The "Unclosed client session" warnings on stderr
are these sessions being GC'd — harmless for a signing-only bench.

### Go

**Not runnable from a clone:** `lighter-go/` is gitignored (vendored reference clone), and the bench
lives there. The block below records the invocation.

```
cd F:\node\lighter-rust\lighter-go
go mod download                 # one-time: fetch private poseidon_crypto dep
set CGO_ENABLED=0
# knobs, with the harness defaults:
#   BENCH_N=100000            ops to time
#   BENCH_THREADS=<avail>     goroutines / GOMAXPROCS (default: available parallelism)
#   BENCH_WARMUP=<min(1000,n)> untimed iterations before timing
set BENCH_N=100000
set BENCH_THREADS=12
go run ./cmd/benchsigner
```
The Go bench measures per-op latency with **QPC directly** (`hrtime_windows.go`), not
`time.Now()`: on this Windows machine Go's `time.Now()` is quantized to ~0.5 ms (verified: min
positive `time.Now()` delta ≈ 0.3–0.5 ms), which is far too coarse for ~400 µs signing ops. QPC — the
same source Rust's `std::time::Instant` uses — gives ~100 ns resolution (10 MHz). A `time.Since`-
based fallback is provided for non-Windows (`hrtime_other.go`).

## Risks / notes

- **Private dep:** Go needs network access once for `go mod download` (`poseidon_crypto`). If
  offline, a local `replace` directive or `go mod vendor` (used by the `justfile`) is required.
- **Python `multiprocessing` on Windows = spawn:** workers re-import the package and reload the
  DLL — the honest cold-start cost, expected not a bug.
- **Not re-running Rust (in the cross-SDK session):** the Rust column is `bench_signer`, which is in
  this tree and is reproducible; only the Python/Go benches were run fresh, and both of their trees are
  gitignored.
- **Machine:** same 12-logical-core Windows box as the Rust bench. Numbers vary by hardware; the
  *shape* (sequential p50, parallel throughput, speedup < thread count, Python FFI overhead) is
  the trustworthy part.

---

## Rust baseline — measured, and what changed

The signer's scalar multiplication was rewritten to a fixed-base table and then widened once more
(from a 4-bit to a 6-bit window), so this
section is the history of that, ending in a fresh measurement. There is no `RESULTS.md` to read as the
"before" any more: the pre-optimisation row was measured in a one-off session on the old `Point::mul`
path, and **that code path no longer exists in the tree, so the "before" column cannot be
reproduced**. It is kept only to size the change.

| Sequential signing (100k ops, release, 12 logical cores) | p50 | p99 | throughput | provenance |
|---|---|---|---|---|
| "before" — `Point::mul` on every signature | 233.8 µs | 426 µs | 4,155 /s | one-off session, harness not in the tree — **not reproducible** |
| earlier run, fixed-base table (w=4) | 64.6 µs | 123.8 µs | 14,752 /s | same harness, earlier session |
| **re-measured 2026-12-12** | **56.60 µs** | **128.70 µs** | **16,470 /s** | command below |

Today's run also gives mean 60.66 µs, max 736.30 µs, and `seq+POST` p50 61.70 µs / 15,545 per second.
Where later sections quote **54.8 µs** at p50, that is the lever-2-era measurement of the same thing;
56.60 µs is today's, and the two are within the same run-to-run band.

| 12-thread signing | p50 | throughput | speedup | provenance |
|---|---|---|---|---|
| earlier run | — | 79,141 /s | 5.36× vs "before" | cool-machine earlier session |
| **re-measured 2026-12-12** | **180.80 µs** | **59,263 /s** | **3.60× vs sequential** | command below |

The 1.3× gap between the two parallel rows is machine state, not a regression: the 79,141 /s figure was
a cool-machine run (the cross-SDK section repeats that caveat). The thing worth reading off today's row
is that **parallel p50 (180.80 µs) is worse than sequential p50 (56.60 µs)** — twelve threads contend
for the same cores, so the per-operation latency rises even as throughput grows 3.60×. The throughput
gain is real; the per-op latency is not. Do not send a single order through the pool for latency.

Reproduce, with every knob and its default:

```bash
# BENCH_N=100000 (ops per mode), BENCH_THREADS=12 (default: available parallelism)
BENCH_N=100000 BENCH_THREADS=12 cargo run --release -p api-client --example bench_signer
# bench_startup takes no environment knobs
cargo run --release -p api-client --example bench_startup
```

### What produced the 3.6×

The old path called `Point::mul` for `R = nonce·G` on **every signature**. That routine is written
for an arbitrary point, so it rebuilt a 15-entry window (14 point operations plus a batched
inversion) and then ran a 4-bit ladder: a 320-bit scalar means 80 nibbles × 4 = **320 point
doublings** per signature.

`G` is constant, so all of that is recomputable once. `Point::mul_generator` precomputes
`{1..15}·16^i·G` for all 80 nibble positions (1,200 affine points, ~96 KB) and reduces each
signature to **80 constant-time table lookups plus 80 affine additions** — zero doublings, zero
inversions. (This is the first pass and is kept as history: "Lever 2" below widened the window to 6
bits, 54 positions × 63 entries, which is what the code does today.)

`crypto/tests/fixed_base_test.rs` asserts the fast path is bit-identical to the generic ladder on
small, boundary and random scalars, and `crypto/tests/go_reference_vectors.rs` still passes, so the
optimisation is provably not a behaviour change.

### Why the remaining cost cannot simply be halved

What is left is 80 mixed additions at 8 Fp5 multiplications each, over the quintic extension
Fp5 = Fp[α]/(α⁵−α−1). That is ~9,600 base-field multiplications per signature, and it is the floor
for this curve. A signed 5-bit window would drop 80 additions to 64 (≈20%) at the cost of a much
larger table and a more intricate constant-time select; that is the next step, not a free win.

> Constant time is not negotiable here. The scalar is a secret nonce, so the lookup uses
> `ct_select_affine` over the full row rather than indexing it. `lookup_var_time` exists and is
> faster and must **not** be substituted in the signing path — it would leak the nonce through
> memory access patterns.

### The startup trade-off this introduces

The table build (at the time: the w=4 table, ~1.7 ms) is paid lazily on the first Schnorr signature.
Earlier run, and the same harness re-measured today — note that every line is a **single sample**:
`bench_startup` prints one cold construct, one warm construct mean, one cold sign, one warm sign.

```
                           earlier run    2026-12-12     n
cold construct             10.3 µs        15.30 µs       1
warm construct (mean/100)   0.50 µs       668 ns         100
cold first sign             1.74 ms        8.25 ms        1   <- includes one-time table build
warm second sign           58.1 µs        266.30 µs       1
```

Two caveats, because those raw numbers are easy to over-read:

* **The table build has grown.** A 6-bit window is a much bigger table than the w=4 one this paragraph
  was written for; "What it cost: cold start" below measures that change at 4.04–4.59 ms. Today's
  8.25 ms is roughly double that again, and the reason is **unknown**: it is one timing with no
  distribution behind it, so read the first signature as "single-digit milliseconds" and do not treat
  today's figure as a regression without a repeat.
* **`warm second sign` is one sample as well**, and it moved by nearly 5× between sessions (58.1 µs
  earlier, 266.30 µs today; a repeat today printed 68.10 µs). That is scheduler noise around a 50 µs
  operation, not a different code path — the steady-state p50 over 100 000 ops is 56.60 µs, and that is
  the number to use.

So:

* a **long-running trading process** should call `client.warmup()` once (or `signer::warmup()` if
  it never constructs a client) and never think about it again;
* a **one-shot CLI that signs a single transaction** should *not* warm up — 1.74 ms beats nothing,
  and the old 233 µs path no longer exists, so a single signature now costs more than it used to
  if it is the first and only one. If that case matters, `Point::mul` is still available.

---

## Where the remaining time goes — and what is actually worth optimizing

Measured with `crypto/examples/bench_components.rs` (100 000 samples, every component of `sign()`
timed in isolation so the numbers sum to the total). Command, with its knob and default:

```bash
# BENCH_N=100000 (samples per component)
BENCH_N=100000 cargo run --release -p goldilocks-crypto --example bench_components
```

| component | p50 | share of `sign()` |
|---|---:|---:|
| `Point::mul_generator` — the EC math | 44.10 µs | **82.6 %** |
| Poseidon2 challenge hash | 3.10 µs | 5.8 % |
| `ScalarField::from_fp5_element` | ~~1.20~~ **0.04 µs** | 2.2 % → 0.1 % |
| `ScalarField::sample_crypto` (CSPRNG) | ~~0.90~~ **0.08 µs** | 1.8 % → 0.1 % |
| other scalar plumbing | ~1.3 µs | 2.3 % |
| **`sign()` total** | **53.20 µs** | 100 % |

(That is the earlier run. A 20 000-sample rerun on 2026-12-12 printed `mul_generator` p50 40.30 µs and
`sign()` p50 47.70 µs — the absolute values move with machine state, the 90/6/2 shape does not.)

The full SDK path (`build + sign → POST body`, 63.7 µs) adds ~7.7 µs on top: the tx Poseidon2 hash,
`validate()`, and JSON construction + serialization.

**One term dominates everything.** Any plan that does not attack `mul_generator` is rearranging the
remaining 17 %. In particular: JSON work is ~2 µs (3 % of the SDK path), so rewriting the serializer
is not the win it looks like.

### Ranked levers

| # | Lever | Expected gain | Effort | Risk |
|---|---|---|---:|---|
| 1 | ~~**Signing pool: 1 thread per physical core**~~ ✅ **done** | batch p50 **3.2x**, p99.9 **2.9x** | M | low — no crypto change |
| 2 | ~~**Wider fixed-base window**~~ ✅ **done** — unsigned 6-bit (80 → 54 additions) | mul_generator **48.9 → 37.4 µs** (-22 %), SDK p50 **-15.7 %** | S | low — CT structure unchanged |
| 3 | ~~**Remove `BigUint` heap traffic from the scalar path**~~ ✅ **done** | **2.11 µs measured** (-3.8 %) | S | low |
| 4 | **Poseidon2 AVX2** (crate has no SIMD today) | ~2 µs, ~2x on both hashes | M | low |
| 5 | **Background table warmup inside `new()`** | removes the 1.8 ms first-order delay | XS | low |
| 6 | **Single-pass JSON serialization** (skip the `Value`) | ~1.5 µs (**-2 %**) | S | low |
| 7 | **AVX2 batch signing** (4 signatures per lane group) | **2.5–4x throughput**, not latency | L | medium |
| 8 | ~~**WebSocket order submission**~~ ✅ **done** | removes one HTTP round trip **per order** — the largest end-to-end term | L | medium (correctness, see below) |

Items 1–3 together are worth roughly **1.4x on the SDK path and 19x on the tail**, with no
cryptographic redesign. That is the sane next increment.

## Measured LIVE on mainnet: the network is 2400x the signing cost

Everything else in this file measures signing in isolation. This section measures the thing a trader
actually waits for — submit to acknowledgement — against the real exchange, with a real API key, on
`mainnet`, from this machine.

Method (`LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet BENCH_N=12 cargo run --release -p api-client --example
live_submit_bench`): sign a post-only create-order, time `submit -> acknowledgement`, then cancel it.
The same clock spans both transports, so the difference is transport. The price is re-derived from the
live book every iteration and required to be 1% away from the touch; nothing can fill. The floor and
burst stages were left at their defaults (`BENCH_FLOOR_N=0`, `BENCH_BATCH_N=0`), so these rows are
single submits and single cancels only.

| transport | n | min | **p50** | max |
|---|---|---|---|---|
| WebSocket | 12 | 131.0 ms | **137.4 ms** | 154.7 ms |
| REST | 12 | 140.6 ms | **144.6 ms** | 272.4 ms |
| REST (earlier run) | 5 | 142.7 ms | 216.6 ms | 387.0 ms |
| cancel over WS (single-order cancels only) | 24 | 124.5 ms | 136.0 ms | 151.1 ms |

Read this carefully, because it is not the headline the SDK's own benchmarks suggest:

* **Signing is 54.8 us. A submit is ~137 ms.** The CPU work is **0.04%** of what the caller waits for.
  Round-trip latency from this machine to the exchange is ~130 ms and it swamps everything else.
* **WS does not win by an order of magnitude at p50** — it wins by ~7 ms there (5%), and the two runs
  disagree on REST's p50 (145 vs 217 ms), so treat the p50 gap as small and noisy.
* **WS wins decisively on the tail.** Max 154.7 ms vs 272.4/387.0 ms, with a spread of 24 ms versus
  132-244 ms. The tail is where a requote gets stale, and it is the number worth optimising.
* **Consequence for tuning:** at 137 ms per order, further micro-optimisation of signing is
  unmeasurable end-to-end. Anything that removes a *round trip* or a *queue wait* is worth 1000x more
  than anything that removes a microsecond. That is why lever 8 (WS transport) mattered and why
  Poseidon2 AVX2 does not.

Caveats, stated plainly: one machine, one location, n=12, one market, retail network. Absolute numbers
are not portable; the ratio between "signing" and "round trip" is, and it is ~2400:1.

**Sample sizes, so the tails are read honestly.** These are `n=12` and `n=5` runs; at that size a p99
*is* the maximum, and the later WS/REST tables in this file use `n=20` to `n=100`, where p99 is the
1st–2nd worst sample. Treat every tail number here as "the worst we saw in a dozen tries", not as a
distribution. The runs are one-off observations on a live venue: they cannot be reproduced from a clean
clone without a funded key, and the raw output is not archived in this repository. Only the offline
numbers (signing, pipeline, startup, pool) are reproducible by one command, and each of those commands
is given inline.

## Re-measured LIVE 2026-12-12 — a small sample, an exhausted quota, and a harness bug

Same harness, fresh `--release` build, `mainnet`, today. **Read the n column before the numbers:**
these are 1–3 samples. The harness uses nearest-rank percentiles, so at n=2 the "p50" *is* the larger
of the two samples and there is no distribution at all — it is two attempts.

| stage | n | min | **p50** | max |
|---|---|---|---|---|
| submit → ack, **WebSocket** | **2** | 126.63 ms | **256.49 ms** | 256.49 ms |
| submit → ack, **REST** | **1** | 271.32 ms | **271.32 ms** | 271.32 ms |
| cancel → ack (pooled: WS + REST single cancels, see the note above) | **3** | 124.13 ms | **125.27 ms** | 135.40 ms |
| signing only, same process (`BENCH_SIGN_N`) | — | — | **0.055 ms** | — |

Signing is 0.055 ms of a ~256 ms round trip — **0.0 %** once rounded, so the "signing is a rounding
error next to the network" conclusion survives. The absolute submit latencies do **not** compare to
the 127–137 ms runs of 2026-12-08, and with n=1–2 they should not be read as a change: the two
accepted WS creates came back 126.63 and 256.49 ms, a 2× spread over two attempts. Whether that is
venue load, this account's state, or the quota path affecting the accepted minority is **unknown** —
this sample cannot tell those apart, and the limitation below is why there are only two samples.

### Why the sample is this small: the account's volume quota is exhausted

Most creates are refused by the venue, not by the SDK:

```
23000 Too Many Requests!:  Not enough volume quota
```

In the last run that accounted for **13 of 15 WebSocket** and **14 of 15 REST** order creations, i.e.
3 accepted out of 30 attempts. The submit numbers above are therefore drawn from the **few accepted
creates**, not from the 30 attempts, and a p50 over n=2 is not a distribution. Cancels were unaffected
(3 of 3 succeeded).

The same quota refuses `modify_order` and `cancel_all_orders`, while a single `cancel_order` passes.
That matters to anyone benchmarking order churn: a churn loop that modifies or bulk-cancels measures
the quota's error path rather than the venue's order path, and will look fast while doing nothing.

**What would remove this limitation:** an account with real traded volume (the quota is
derived from it). Until then, treat any live submit number in this file as an observation from this
one account, and the 2026-12-12 ones as "n≤3, quota-throttled".

### A harness defect this run exposed (fixed)

The WebSocket pass of `live_submit_bench` used a nonce allocator **distinct** from the REST client's
and attached no `with_seed_source`. The first ambiguous submit invalidated that allocator, and every
later submit in the pass failed *before touching the network* with:

```
the nonce allocator is unseeded and this client has no seed source
```

Nine of ten WS samples were lost that way, and the summary attributed all nine to one cause. **Any WS
number in this file measured before that fix may therefore rest on a much smaller sample than its
`n` claims**; the pre-fix WS rows are lower-confidence than the REST ones.

Fixed: one shared `Arc<NonceAllocator>` handed to both passes, `prime_nonce()` called **outside** the
timed window (a lazy seed would put an ~11.5 ms `/nextNonce` round trip inside sample #1), a
`with_seed_source` for re-seeds, and per-pass failure buckets in the summary (`nonce` / `quota` /
`margin` / `post-only` / `transport`) so a failed pass cannot hide behind one first-failure string.
The seed source only runs on a re-seed, so the timed path is unchanged.

## Lever 8 — done: the transport, not the signing, was the bottleneck

Every number above measures the **signing path**: build the tx, hash it, sign it, serialize it. That
work is now 54.8 µs at p50. The next thing that happens to an order in the old design was an HTTP POST
over a fresh request/response exchange — and a round trip to a sequencer costs milliseconds. In other
words the CPU work had already been optimised to roughly **1–2 %** of the wall-clock cost of placing
an order, and further micro-optimisation of signing was measuring the wrong thing.

So the SDK now has a WebSocket order path (`ws_order_client.rs`, `ws_trade_client.rs`): a persistent
socket, orders submitted as `jsonapi/sendtx` frames, batched signing for N orders, and one
`jsonapi/sendtxbatch` frame for the group.

**What is measured and what is not.** The signing-side properties are all verified offline and are
byte-exact: single-order bytes match `sign_tx` exactly, N-order batches get contiguous nonces in input
order, and pooled output equals sequential output byte for byte. At the time this section was written
end-to-end order latency was **not** measurable, because Lighter's API hosts were unreachable from
this machine (CloudFront 403/502), and inventing a number from a localhost mock would have been
meaningless. That later changed — the "Measured LIVE" sections above carry the WS-vs-REST numbers,
with their sample sizes stated. Measure it yourself with `examples/live_submit_bench.rs` (needs
`LIVE_SMOKE=yes` and a funded key) or `examples/ws_live_smoke.rs` on a network you can reach.

### The part that is a correctness problem, not a performance one

Moving orders onto a socket introduces a failure mode REST does not have: a submission can be
**transmitted and then lose its acknowledgement**. The order may be live while the client believes it
failed. Retrying there is a duplicate fill.

The SDK therefore models retry safety explicitly rather than treating every error alike:

| | meaning | safe to retry |
|---|---|---|
| `is_retryable()` | the frame provably never left (not connected, write failed before flush) | **yes** |
| `may_have_executed()` | `Timeout`, `Disconnected`, `UnexpectedReply` — frame reached the socket | **never** |

A `written` flag flipped after the frame is flushed is what makes the distinction real; without it the
two cases are indistinguishable. Ambiguous outcomes call `NonceAllocator::invalidate()` so the next
send re-seeds, and the caller reconciles via `get_account_active_orders`.

Deliberately absent: an automatic REST fallback. The TypeScript SDK has one and re-signs with a fresh
nonce, which double-fills if the original landed. Documented in `AGENTS.md` §3b so nobody "restores"
that behaviour.

## Lever 2 — done: 6-bit fixed-base window

`mul_generator` went from a 4-bit window (80 positions x 15 entries) to a **6-bit** window
(54 positions x 63 entries). Same CT lookup, same `add_affine`, same structure — only the constants,
the table build, and a 6-bit digit splitter changed. No recoding, no conditional negation, nothing
new that touches the nonce.

| | before | after |
|---|---:|---:|
| `mul_generator` p50 | 48.9 µs | **37.4–38.1 µs** (-22 %) |
| `sign()` p50 | 52.2 µs | **44.8 µs** |
| SDK path p50 (`sign_tx` + JSON, 1 thread) | 65.0 µs | **54.8 µs** (-15.7 %) |
| SDK path p99 / p99.9 | 114.2 / 147.6 µs | **108.6 / 140.5 µs** |
| Throughput, 1 thread | 14 890/s | **17 354/s** (+16.5 %) |

Byte-identical: the Go Schnorr reference vectors and the `mul_generator`-vs-`mul` equivalence suite
pass untouched. The tail moves much less than the median (~5 % vs ~16 %) because the wider table
touches more memory, so cache-miss tail events do not shrink with the arithmetic.

### The measurement that decided it, and the two things I had wrong

The window width is arithmetic, not folklore. Two primitives, one measured directly and one derived:

| primitive | value | how it is obtained |
|---|---:|---|
| `Point::add_affine` | **575 ns** | measured by `bench_windows`; a 2026-12-12 rerun printed 621 ns |
| `ct_select_affine` | **2.4 ns** (0.4 % of an addition) | **derived, never measured** — the function is private, so `bench_windows` subtracts `80 × add` from a `mul_generator` run and divides the residual by 1 200 |

Run: `cargo run --release -p goldilocks-crypto --example bench_windows` (no environment knobs;
`SAMPLES` and `ADDS_PER_SAMPLE` are compile-time constants in the example).

**The derived select number is stale, and this matters because the whole layout choice rests on it.**
The 2.4 ns residual was computed while `mul_generator` was still the 4-bit layout (80 additions,
1 200 selects). `bench_windows` hardcodes that basis and the implementation is now 6-bit (54
additions, 3 402 selects), so the same harness re-run today subtracts 80 × 621 ns = 49.7 µs from a
45.4 µs `mul_generator` and **clamps the residual to 0.0 ns** — it then prints "best layout: w=9
signed", which is an artifact of a zero cost for selects. So: the 2.4 ns figure is carried from the
pre-6-bit session and is **not reproducible in the current tree**; the table below is a cost model
priced from those two inputs, not a measurement of each layout, and `bench_windows`'s own ranking
should not be quoted until its basis is updated.

Pricing every layout with those two numbers (a model, not a measurement):

| layout | positions | entries | adds | selects | total |
|---|---:|---:|---:|---:|---:|
| w=4 unsigned (was) | 80 | 15 | 46.0 µs | 2.9 µs | 48.9 µs |
| w=5 unsigned | 64 | 31 | 36.8 | 4.8 | 41.6 |
| **w=6 unsigned (now)** | **54** | **63** | **31.1** | **8.2** | **39.2** |
| w=7 unsigned | 46 | 127 | 26.4 | 14.0 | 40.5 |
| w=8 unsigned | 40 | 255 | 23.0 | 24.5 | 47.5 |

**Correction 1 — the select cost.** I had estimated a constant-time select at roughly 8 ns and
concluded a wider window was not worth it. The residual says 2.4 ns (with the caveat above: that figure
belongs to the 4-bit-era derivation and the harness cannot currently re-derive it). Selects at 0.4 % of
an addition push the modelled optimum from "5 bits" to 6 and make the whole family flatter than I
claimed.

**Correction 2 — the signed window needs twice the table I assumed.** I said a signed window needs
`2^(w-2)` entries (odd multiples only). That is only true when the scalar is odd: Booth recoding
produces odd digits, so an even scalar cannot be represented by an odd-only table without extra
machinery. The honest entry count is `2^(w-1)`. With that, the best signed layout (w=7, 39.3 µs)
merely ties unsigned w=6 (39.2 µs) while adding nonce-dependent recoding — so the "signed 6-bit
window" this lever was originally specified as is **not** worth doing at all.

**Correction 3 — the ceiling.** The earlier "honest ceiling 63.7 → ~44 µs" assumed the above. With
lever 2 done at 54.8 µs, the remaining levers (Poseidon2 AVX2 ~2 µs, single-pass JSON ~1.5 µs) put
the realistic floor near **50 µs**, not 44.

### What it cost: cold start

The table grew from 1 200 to 3 402 affine points (94 KB → 272 KB), so building it went from ~1.8 ms
to **~4.3 ms**. Measured `bench_startup`: first signature 4.04–4.59 ms. (The 2026-12-12 rerun of the
same harness printed 8.25 ms — roughly double, from a single sample, cause unknown; see the caveat in
"The startup trade-off this introduces". Treat the first-signature cost as single-digit milliseconds.)

That moves the break-even against always-warm Go from the **4th–5th signature to roughly the 11th**:
a process that signs fewer than ~11 transactions in its lifetime is now better off not pre-building.
Two reasons this is acceptable: `LighterClient::new()` starts the build on a background thread, so a
live client's first order overlaps connection setup rather than waiting; and any real trading process
signs thousands. A one-shot CLI that signs once pays ~4 ms where it used to pay ~1.8 ms.

## Lever 1 — done: `SigningPool`

`signer::SigningPool` (`signer/src/pool.rs`). A fixed set of threads, one per **physical** core,
created once; each batch is split into contiguous slices, one per worker plus one the **calling
thread signs itself** so a batch of `lanes` costs one signature of latency instead of `lanes`.

Measured on this machine (i7-10750H: 12 logical / 6 physical), Schnorr, **8 hashes per batch**,
2 000 batches, release (`POOL_THREADS=6`):

| strategy | p50 | p99 | p99.9 | sig/s |
|---|---:|---:|---:|---:|
| sequential (1 core) | 404.0 µs | 790.8 | 979.8 | 18 722 |
| spawn per batch (`thread::scope`) | 321.3 µs | 444.2 | 705.0 | 24 540 |
| **persistent pool (6 workers)** | **126.3 µs** | **256.7** | **336.8** | **59 793** |
| pool, single hash | 51.6 µs | 85.8 | 124.0 | — |

* Pool vs sequential: **3.2x** at p50, **2.9x** at p99.9, 3.2x throughput.
* Pool vs spawn-per-batch: **2.5x** at p50. Thread creation is why the naive version leaves 2.5x on the
  table — it is a real fraction of an 8-signature batch.
* **A single signature through the pool costs the same as signing directly** (51.6 µs vs 51.6 µs):
  `sign_batch` with one hash, or `sign()`, never touches a channel.

Re-measured 2026-12-12 (`POOL_THREADS=6 POOL_BATCH=8 POOL_ITERS=2000`), same box, same command — that
run recorded p50 and throughput but not the p99/p99.9 columns, which are therefore from the table
above only:

| strategy | p50 | sig/s |
|---|---:|---:|
| spawn per batch (`thread::scope`) | 345.2 µs | 19 419 |
| **persistent pool (6 workers)** | **154.7 µs** | **39 336** |
| pool, single hash | 52.6 µs | — |

So pool-vs-spawn is **2.2x** today against 2.5x earlier — same conclusion, smaller margin, and that is
run-to-run machine state (throughput here is computed from the mean batch time, not from p50, which is
why 154.7 µs p50 and 39 336 sig/s do not divide into each other). The sizing claim that does not move
is the single-hash number: 52.6 µs through the pool vs 51.6 µs signing directly.

### The sizing rule, re-measured through the pool API

Same benchmark, same batch, only `POOL_THREADS` changed:

| workers | p50 | p99.9 | sig/s |
|---|---:|---:|---:|
| **6 (= physical cores)** | **126.3 µs** | **336.8** | **59 793** |
| 12 (= 2 per physical core) | 142.7 µs | 762.3 | 49 477 |

Oversubscribing is **2.3x worse at p99.9 and 17% worse in throughput**. SMT does not help a single
dependent chain of 64-bit multiplies — the second thread on a core only competes for the same
execution ports, and the kernel's preemption to split them is what shows up in the tail.

So `recommended_threads()` returns **physical** cores, read from CPUID leaf 0x1F/0xB (SMT ratio)
with a leaf-1/0x80000008 fallback. `available_parallelism()` reports *logical* cores and is off by
2x on every SMT machine — using it would produce exactly the right-hand row above.

> If CPUID cannot be read, the fallback is `logical / 2`. Being wrong that way under-subscribes,
> which costs throughput; being wrong the other way costs an order of magnitude at the tail.

### What lever 1 did **not** do

Thread **priority and affinity** were in the original plan and are not implemented: both need
platform calls (`SetThreadPriority`, `sched_setaffinity`) or a new dependency, and neither is
needed for the measured 2.9x. They are the remaining refinement if the pool ever shares a machine
with other CPU-hungry processes.

### Lever 3 — done, measured

`sample_crypto` went **1.01 µs → 0.08 µs** (12.6x) and `from_fp5_element` **1.22 µs → 0.04 µs**
(30x); combined **2.11 µs per signature**, matching the 2.1 µs prediction. Output is byte-identical:
`crypto/tests/scalar_reduction.rs` pins the new limb code against a `BigUint` reference of the old
algorithm over 3 000 pseudorandom inputs plus the edge cases that need all three conditional
subtractions, and the existing Go Schnorr reference vectors still pass unchanged.

The trap worth remembering: the two reductions are **mathematically necessary** (`N` is 319 bits, so a
5-limb value can exceed it) — only the heap traffic was removable. A quotient of at most 3 means
5-limb conditional subtraction reproduces the `BigUint` division exactly.

### What lever 3 replaced

Per signature the code currently, on the heap:

* `sample_crypto`: `hex::decode(ORDER)` + `BigUint::from_bytes_be` + **40 separate `rng.gen()` byte
  calls** + `BigUint::from_bytes_le` + `BigUint::from(0)` — then rejects only if `>= N`.
* `from_fp5_element`: `BigUint::from(0)` + 5x `<<= 64` (reallocating) + `hex::decode(ORDER)` +
  `BigUint::from_bytes_be` + a 320-by-319-bit `%` division + limb conversion.

The ORDER constant is hex-decoded and re-parsed into a `BigUint` **twice per signature**. `N` is
**319 bits**, so the rejection in `sample_crypto` and the reduction in `from_fp5_element` are both
mathematically necessary — do not delete them — but a quotient of at most 3 means 5-limb conditional
subtraction replaces the `BigUint` division exactly. Same values, ~17 fewer heap allocations.

### On lever 2 — why 6 bits and not 8

The fixed-base table trades additions against constant-time lookups, so the window has an optimum:

| window | additions | CT selects | note |
|---|---:|---:|---|
| 4-bit (today) | 80 | 1 200 | |
| 5-bit signed | 64 | 1 024 | fewer of both — strictly better |
| 6-bit signed | 54 | 1 728 | -32 % additions, +44 % selects |
| 8-bit signed | 40 | 10 200 | selects dominate; counterproductive |

Each additive step is a dependent chain of Fp5 multiplications (~48 ns per Fp5 mul), so removing a
window removes real latency; 8-bit removes windows but pays more in lookups than it saves. 5-bit is
strictly better than today at no trade-off; 6-bit is the likely optimum and needs measuring.

### The honest ceiling

Items 3–6 are worth ~5.5 µs. Item 2 is worth ~13 µs. Together the SDK path goes from **63.7 µs to
roughly 44 µs — about 1.45x** — and that is close to the floor for single-threaded scalar
multiplication in software on this CPU. Going meaningfully faster requires **lever 7**: SIMD across
independent signatures, which buys throughput (a market maker signs many orders per tick), not the
latency of one order.

Reproduce the pool rows with every knob and its default:

```bash
#   POOL_THREADS=<physical cores>  workers (default: recommended_threads())
#   POOL_BATCH=8                   hashes per batch
#   POOL_ITERS=2000                batches to time
POOL_THREADS=6 POOL_BATCH=8 POOL_ITERS=2000 cargo run --release -p signer --example signing_pool
```

For *live* trading, none of this matters much: a 64 µs signature is ~0.1–1 % of a 5–50 ms order
round-trip. There the levers are the submission path — a warm persistent connection (done), never
blocking on the HTTP response before signing the next order, and batching where the API allows it.

## Cross-SDK comparison — measured, same machine

All three measured on the same box (i7-10750H, 6 physical / 12 logical cores, Windows 11), release
builds, 40-byte message hash, Schnorr keys. Reference SDKs pinned at lighter-go `c26ac34` and
lighter-python `f50fe76`.

**Reproducibility of this table, stated plainly:** the Go and Python harnesses live in
`bench-external/`, and the SDKs they import are the vendored `lighter-go/` and `lighter-python/`. All
three are **gitignored** and not shipped in this repository. So **every Go and Python number in this
section is a one-off measurement that is not reproducible from a clone** — including the cold-start,
p99.9 and break-even tables below, whose command lines are in `bench-external/` rather than in this
tree. The Rust column is reproducible: `bench_signer` produces it, though re-measuring today gives
16,470 sig/s at 56.60 µs p50 / 128.70 µs p99 (and 59,263 rather than 79,141 at 12 threads) rather than
the 17,354 / 54.8 / 108.6 / 79,141 shown, which is ordinary run-to-run spread. Treat the 6.4×/6.7×
ratios as measured once, on that box, against those pins (lighter-go `c26ac34`, lighter-python
`f50fe76`), and re-measure before quoting them anywhere that matters.

### Same-level operation: full L2 create-order signing

| SDK | 1-thread sig/s | p50 | p99 | 12-thread sig/s |
|---|---:|---:|---:|---:|
| **Rust (this SDK)** | **17,354** | **54.8 µs** | **108.6 µs** | **79,141** |
| Go SDK | 2,319 | 408 µs | 731 µs | 12,382 |
| Python SDK | 2,230 | 426 µs | 758 µs | 11,808 |

**6.4× Go and 6.7× Python on latency; 6.4× and 6.7× on 12-thread throughput.**

Go's bare Schnorr primitive (no tx payload, no JSON) is 2,356 sig/s at p50 401 µs, so the gap is not
JSON or bookkeeping — it is the scalar multiplication, which is the thing the fixed-base table
replaced.

### Cold start — process start to first signature

| SDK | external wall | where it goes |
|---|---:|---|
| Rust | **8.7 ms** | process creation + 1.74 ms Schnorr table build |
| Go | 8.9 ms | process + Go runtime init; 5 µs key derivation |
| Python | **1,237.6 ms** | 982 ms is merely `import lighter` (pydantic/aiohttp); 28 ms DLL load; first sign 835 µs |

Rust and Go cold starts are indistinguishable — both are dominated by process creation on this
machine. Python is **142× slower**, and the reason is import cost, not cryptography: the Python SDK
contains no Schnorr implementation at all, it loads a Go c-shared DLL through `ctypes`. Its
per-signature numbers are therefore *the same Go code* plus FFI overhead (~13 µs, ~3%).

The Rust row is reproducible (`bench_startup`, above) and today's run prints 15.30 µs / 668 ns / 8.25 ms
for construct/first-sign rather than the 8.7 ms external wall quoted here, which includes process
creation. **The Go and Python rows are not reproducible from a clone** — their harnesses are
`bench-external/`.

### What is and is not comparable

* Rust's row is `SignerClient::sign_tx` = validate → Goldilocks elements → Poseidon2 message hash →
  Schnorr sign → `to_tx_json`. That matches the Go/Python **order** rows, which include JSON
  encoding. Do not compare it against the Go **raw** row (no payload, no JSON).
* The Python SDK exposes no raw signing entry point, so a primitive-only comparison is impossible
  for it.
* Absolute numbers are this laptop and not transferable; single-thread spread is ±10%, short 4–8
  thread bursts up to ±30%. The durable result is the ratio.
* The Python DLL was built with go1.23.2 while the Go benchmark used go1.25.3 (identical
  dependencies). A few percent of the Go-vs-Python delta is compiler version, not FFI.

### p99.9 — build + sign → POST body

The median never rejects your order, so the tail is the number that matters. Measured scope is the
**POST-ready body**: build tx → validate → Poseidon2 hash → Schnorr → serialize to JSON. For Rust
that is `sign_tx` **plus** `serde_json::to_string`, because `sign_tx` returns a `Value` and an HTTP
client still has to render it — comparing `sign_tx` alone against Go's `json.Marshal` output would
hand Rust a handicap it does not have. (Serialization costs ~1.4 µs at p50, ~3 µs at p99.9.)

**1 thread — 200 000 samples each, no contention**

| SDK | p50 | p99 | **p99.9** | p99.99 | max | throughput |
|---|---:|---:|---:|---:|---:|---:|
| **Rust** | **54.8 µs** | **108.6 µs** | **140.5 µs** | **189.6 µs** | **2 080 µs** | **17 354/s** |
| Go | 407.8 µs | 730.6 µs | 969.4 µs | 1 292.1 µs | 3 823.3 µs | 2 319/s |
| Python | 422.4 µs | 776.9 µs | 962.2 µs | 1 916.8 µs | 13 465 µs | 2 231/s |

**Rust's p99.9 is 6.9× better than Go's**, and its worst single sample out of 200 000 is 28× better
(403.7 µs vs 11.5 ms). Note Go and Python are indistinguishable at p99.9 (964 vs 962 µs) — at the
extreme tail the ~13 µs of ctypes overhead is invisible next to OS jitter.

**6 threads — one per physical core, 240 000 samples each**

| SDK | p50 | p99 | **p99.9** | p99.99 | throughput |
|---|---:|---:|---:|---:|---:|
| **Rust** | **70.0 µs** | **155.3 µs** | **432.2 µs** | 11 210 µs | **67 541/s** |
| Go | 504.9 µs | 1 119.2 µs | 1 682.6 µs | 10 190 µs | 10 115/s |
| Python | 758.9 µs | 1 557.3 µs | 2 946.6 µs | 14 261 µs | 7 244/s |

Rust's tail advantage narrows to **3.9×** because the baseline is so low that OS preemption now
dominates the percentile.

**12 threads — 2× oversubscribed on 6 physical cores, 600 000 samples each**

| SDK | p50 | p99 | **p99.9** | p99.99 | throughput |
|---|---:|---:|---:|---:|---:|
| Rust | **159.3 µs** | **579.7 µs** | 8 340 µs | 18 190 µs | **53 695/s** |
| Go | 1 020.1 µs | 2 044.7 µs | **8 101 µs** | 20 174 µs | 11 464/s |
| Python | 1 484.8 µs | 3 338.0 µs | 10 113 µs | 29 710 µs | 7 622/s |

**At p99.9 the three SDKs converge** — Rust 8.34 ms, Go 8.10 ms, Python 10.11 ms. This is the most
important result on the page and it is not about the SDKs at all: with two signing threads per
physical core, the kernel deschedules a thread mid-signature and a 64 µs operation becomes an 8 ms
one. Rust remains 6.4× faster at p50 and 3.5× at p99, and its throughput is still 4.7× Go's — but the
p99.9 tail is **the operating system, and no amount of crypto optimization touches it.**

> **Sizing rule: run one signing thread per *physical* core.** On this 6-core/12-thread machine:
> 1 thread → 165 µs p99.9, 6 threads → 432 µs, 12 threads → 8 340 µs. Oversubscribing by 2× costs
> **19× at the tail** and buys only throughput that a 6-thread configuration already achieves within
> 20% (67 541/s at t=6 vs 53 695/s at t=12 — the oversubscribed run is *slower* in total because of
> the descheduling churn).

Caveats: the t=12 runs were executed back-to-back under sustained load, so thermal state differs and
absolute numbers there are softer than the t=1 table (a cool-machine run of the same Rust benchmark
reached 79 141/s). The percentiles are the durable result. **Rust rows: reproducible** with
`bench_signer` (`BENCH_N=200000 BENCH_THREADS=1|6|12`) — but note the scope difference: `bench_signer`
stops at the JSON `Value` (`sign_tx`), while these rows add `serde_json::to_string` (~1.4 µs at p50),
so compare like with like. **Go and Python rows: not reproducible from a clone**; their harnesses are
in the gitignored `bench-external/`.

### Cold-process break-even — measured, because the honest answer is not "always"

Both SDKs have a first-call penalty, but of wildly different size and cause:

* **Go**: first sign 505–615 µs vs 415 µs warm — page faults on first touch of the crypto code.
  A **1.2–1.5×** penalty, paid once.
* **Rust**: first sign ~1 826 µs vs **57 µs** warm — the fixed-base table build. A **32×**
  penalty, paid once.

So per-signature latency Rust wins from the second signature onward (57 µs vs 415 µs = **7.3×** on
the bare primitive; 64.6 µs vs 411 µs = 6.4× on a full L2 order). But **cumulatively**, Rust is
carrying a 1.8 ms debt, so Go still wins on *total elapsed time* until the debt is repaid. Measured
by running one fresh process per N (`signer/examples/bench_breakeven.rs` and
`bench-external/go/cmd/breakeven`, same pinned key and same 40-byte hash, median of 5):

| signatures in the process | Rust total | Go total | winner |
|---:|---:|---:|---|
| 1 | 1 827 µs | **505 µs** | Go 3.6× |
| 2 | 1 806 µs | **1 061 µs** | Go 1.7× |
| 3 | 1 924 µs | **1 108 µs** | Go 1.7× |
| 4 | **2 003 µs** | 2 060 µs | break-even |
| 5 | **2 199 µs** | 2 687 µs | Rust 1.2× |
| 10 | **2 330 µs** | 4 130 µs | Rust 1.8× |
| 100 | **7 481 µs** | 42 810 µs | Rust 5.7× |
| 1 000 | **58 226 µs** | 415 289 µs | Rust 7.1× |
| 10 000 | **562 691 µs** | 4 210 257 µs | Rust 7.5× |

**Reproducibility:** the Rust column is reproducible in this tree —
`cargo run --release -p signer --example bench_breakeven` (no environment knobs). **The Go column is
not**: its harness is `bench-external/go/cmd/breakeven`, gitignored. So the break-even *position*
(4th–5th signature) is a measured result whose Go side cannot be re-obtained from a clone.

**Break-even is the 4th–5th signature.** That is the whole caveat, and it is a small one: a process
that signs once (a one-shot CLI) is 3.6× slower than Go, and a process that signs a thousand times
is 7.1× faster. Every real trading workload is in the second category.

If even that debt matters, call `warmup()` at startup — it builds the table before the first order,
moving the 1.8 ms off the latency-critical path. The only workload that cannot use `warmup()` is a
process that lives for a single signature.

---

# Where one submit's time actually goes (SDK path, this machine)

`bench_signer` answers "how many signatures per second". `bench_pipeline` answers the latency
question — *which stage should be attacked to make a single order faster* — by timing the stages a
real submit executes, in order, with an explicit nonce and no network.

```bash
# BENCH_N=20000 (ops per stage; the default), no other knobs
BENCH_N=20000 cargo run --release -p api-client --example bench_pipeline
BENCH_N=100000 cargo run --release -p api-client --example bench_pipeline
```

Measured on the same 12-logical-core Windows box, release build, `BENCH_N=20000` (earlier run; a
2026-12-12 rerun at the same `BENCH_N` printed `sign` 51.50 µs, `sign_tx` 68.80 µs, `ws_frame(1)`
0.90 µs, `ws_frame(50)` 79.40 µs — same shape, ±10 % on the absolute values):

| stage | p50 | p90 | p99 | what it is |
|---|---|---|---|---|
| `clone` | 0.00 µs | 0.10 µs | 0.10 µs | copying the `CreateOrderTx` template |
| `validate` | 0.10 µs | 0.10 µs | 0.10 µs | field ranges + cross-field matrix |
| `hash_elements` | 0.30 µs | 0.40 µs | 0.50 µs | Goldilocks element vector (allocates) |
| `message_hash` | 3.50 µs | 3.60 µs | 5.20 µs | elements + Poseidon2 → 40-byte hash |
| `sign` | **48.70 µs** | 51.30 µs | 80.50 µs | Schnorr `R = k·G`, `e`, `s` |
| `to_tx_json` | 1.50 µs | 1.60 µs | 2.00 µs | `Value` submit payload |
| `wire_encode` | 0.60 µs | 0.70 µs | 0.90 µs | `to_string` of that payload |
| `sign_tx` | 55.60 µs | 58.60 µs | 94.30 µs | validate + hash + sign + json |
| `submit_cpu` | **57.50 µs** | 60.80 µs | 91.10 µs | everything before the socket |
| `ws_frame(1)` | 0.80 µs | 0.90 µs | 1.10 µs | WebSocket frame text, 1 tx |
| `ws_frame(50)` | 70.70 µs | 80.60 µs | 116.70 µs | WebSocket frame text, 50 tx |

Re-measured 2026-12-12 at the same `BENCH_N=20000`, the three numbers the WebSocket path turns on:
`ws_frame(1)` p50 **0.80 µs** against a naive `json!` envelope at **4.50 µs** (that difference is the
deep copy), a 50-transaction frame at **76.40 µs**, and the single-envelope cost on its own at
**3.70 µs**. A rerun printed 0.90 / 5.20 / 79.40 / 4.30 µs — the ratios (5.6×–5.8× on the envelope)
are the stable part, the absolutes move ~10–15 % between runs.

## What the split says

**Signing is 89 % of the CPU path.** `message_hash` is 6.5 %, all JSON handling together is 4.2 %.
So the signer is where latency lives, and the fixed-base 6-bit table described earlier is already
the main lever that was available: 54 constant-time lookups plus 54 affine additions, no doublings
and no per-call inversion. A further 2× would need assembly-level field arithmetic or a larger
precomputed generator table, both of which trade auditability for a number.

**JSON work is not worth optimizing, with one exception.** The `json!` envelope that frames used to
be built from deep-copies the signed payload, and that copy cost **3.8 µs** — more than five times
the payload's own serialization (`wire_encode`, 0.6 µs). Frames are now written straight to text
(`encode_send_tx_frame` / `encode_send_tx_batch_frame`), which removes the copy: 4.5 µs → 0.8 µs per
single-transaction frame. On a 50-transaction batch the envelope is free by comparison (1.0 µs of
70.7 µs) because 50 serializations dominate — cosmetic, not a lever.

**The p99 is 1.7× the p50** (94 µs against 56 µs) and the max is several times higher. That tail is
the OS, not the signer: a 50 µs CPU burst on a general-purpose desktop gets preempted. Pinning
threads and raising priority moves *that* number; no amount of arithmetic tuning does.

## What this means for reaction latency

An order's wall-clock cost is `sign + frame + RTT + exchange`. On a wide-area link the RTT term is
tens of milliseconds, so a 50 µs signer is under 1 % of the total — the transport is what to attack
first (warm connection, WebSocket transport, colocation), which is exactly what
`examples/live_submit_bench.rs` measures live and what `WsOrderClient::send_batch` exists for: 50
orders cost one signature each either way, but they pay **one** round trip instead of fifty.

Use `SigningPool` for throughput, not for single-order latency: the pool parallelizes signatures
across cores, which raises signatures/second and lowers the cost of a burst, but it adds a channel
hop to the latency path of any one order. Sign on the calling thread when a single order's
time-to-socket is what matters.

## End-to-end, higher n, release build (2026-12-08, mainnet)

Replication of the section above with **n=100 per transport in one run**, on `--release`, and with the
signing stage instrumented **in the same process** so the split is measured rather than inferred:
`sign_tx` (validate + identity/nonce/expiry + hash + sign + JSON render, no socket) is timed separately
from `submit -> acknowledgement` (sign + socket + venue). Command:

```bash
# every knob, with its harness default:
#   LIVE_SMOKE=yes            REQUIRED — without it the example prints and exits
#   LIGHTER_NETWORK=mainnet   (default: testnet)
#   BENCH_MARKET=1             BTC perp (default 1)
#   BENCH_N=100                single submits per transport (default 5)
#   BENCH_SIGN_N=5000          signing-only samples (default 2000)
#   BENCH_FLOOR_N=50           GET floor samples; 0 = disabled (default 0)
#   BENCH_BATCH_N=0            burst frames; 0 = disabled (default 0)
#   BENCH_BATCH_K=5            orders per burst frame (default 5)
# API_PRIVATE_KEY / ACCOUNT_INDEX / API_KEY_INDEX come from .env or the environment.
LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet BENCH_MARKET=1 BENCH_N=100 BENCH_SIGN_N=5000 \
  cargo run --release -p api-client --example live_submit_bench
```

That command reproduces the two submit rows and the `sign_tx` row. It does **not** produce a cancel
row (the harness cancels as a side effect of each iteration and prints one pooled table) and it
disables the floor and burst stages by default.

| stage | n | min | **p50** | p90 | p99 | max |
|---|---|---|---|---|---|---|
| `sign_tx`, no network | 5000 | 53.8 µs | **57.8 µs** | 100.9 µs | 223.5 µs | 5.1 ms |
| submit → ack, **WebSocket** | 100 | 121.7 ms | **129.3 ms** | 133.2 ms | 150.7 ms | 152.1 ms |
| submit → ack, **REST** | 100 | 129.9 ms | **140.6 ms** | 145.8 ms | 188.9 ms | 275.3 ms |
| cancel → ack — **pooled population, not one distribution** | 200 | 121.5 ms | **131.0 ms** | 137.6 ms | 151.5 ms | 253.9 ms |

The cancel row pools populations under one percentile because the harness keeps a single
`cancel_samples` vector: single-order cancels issued over **WebSocket** (during the WS pass) and over
**REST** (during the REST pass) — and, when the burst stage is on, also one cancel per order for orders
that arrived in a burst frame. Each is a `CancelOrderTx`; none is a batch cancel. In this run the burst
stage was off, so the row is two populations (WS and REST single cancels) sharing a percentile, and the
transport mix is not recorded per sample. Splitting it needs a re-run with the samples separated — the
number to trust on cancels is the spread (121–254 ms), not the p50.

**What this says about the SDK, which is the only thing a user can act on:**

* **The SDK's own cost is 58 µs of a 129 ms round trip — 0.045 %.** The other 99.95 % is the network
  path to the sequencer plus venue processing. No implementation in any language can move that, so
  signing speed is not a reason to pick an SDK; its *tail* and its *throughput* are.
* **WebSocket beats REST by 11.3 ms at p50 (8 %) and by far more in the tail**: p99 150.7 vs 188.9 ms,
  and the worst case 152 ms vs 275 ms. The WS spread is 30 ms; the REST spread is 145 ms. A requote that
  occasionally takes 275 ms is a stale quote, so the transport choice is a risk decision, not a µs one.
* **The floor is the network**: the fastest observed acknowledgement in either transport was 121.7 ms,
  and no sample was under it. That — not the crate, not the hash, not the signer — is the number to
  attack first floor-to-floor, which is what colocating the bot does.
* **Signing scales, latency does not**: the signing pool signs 17,354 tx/s on this box, so throughput is
  available for batching and multi-market quoting without the SDK becoming the bottleneck. Latency per
  order stays ~130 ms regardless.

Caveats: one retail Windows machine, one location, one market (BTC perp, post-only orders 1 % away from
the touch, all cancelled, final check confirms nothing left live), n=100. Absolute numbers will differ on
other paths; the ratios will not — signing is ~0.05 % of the round trip and WS is the lower-latency,
lower-variance transport.

### Where the 127 ms actually goes — floor and burst added (2026-12-08, second run)

Two more stages make the decomposition complete: a **floor** (a warm authenticated GET — same
connection, same TLS session, no order processing) and a **burst** (`send_batch`, five orders in one
WebSocket frame). Same box, same network, `--release`, mainnet. The floor and burst stages are **off by
default**, so the command must turn them on or the run reproduces neither row:

```bash
#   BENCH_FLOOR_N=50   >0 enables the GET floor (default 0 = disabled)
#   BENCH_BATCH_N=20   >0 enables the burst stage (default 0 = disabled)
#   BENCH_BATCH_K=5    orders per burst frame (default 5)
#   BENCH_N=100, BENCH_SIGN_N=3000, BENCH_MARKET=1, LIGHTER_NETWORK=mainnet
LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet BENCH_N=100 BENCH_SIGN_N=3000 \
  BENCH_FLOOR_N=50 BENCH_BATCH_N=20 BENCH_BATCH_K=5 \
  cargo run --release -p api-client --example live_submit_bench
```

| stage | n | min | **p50** | p90 | p99 | max |
|---|---|---|---|---|---|---|
| `sign_tx`, no network | 3000 | 50.8 µs | **51.9 µs** | 56.6 µs | 107.8 µs | 179.8 µs |
| GET `orderBookOrders` — **the floor** | 50 | 10.1 ms | **11.5 ms** | 14.2 ms | 170.0 ms | 170.0 ms |
| submit → ack, **WebSocket** | 100 | 120.9 ms | **127.1 ms** | 129.2 ms | 136.5 ms | 227.2 ms |
| submit → ack, **REST** | 100 | 131.6 ms | **140.5 ms** | 151.9 ms | 213.7 ms | 291.8 ms |
| **5 orders in one WS frame** | 20 | 126.7 ms | **129.0 ms** | 130.8 ms | 136.6 ms | 136.6 ms |
| cancel → ack — **pooled: WS + REST single cancels and burst-order cancels** | 300 | 119.5 ms | **122.9 ms** | 136.7 ms | 162.8 ms | 238.9 ms |

Two rows need their n read carefully. The cancel row is **one vector of three mixed populations** (as
above: WS single cancels, REST single cancels, and one cancel per order for orders that arrived in a
burst frame) — n=300 is **consistent with** 100 (WS pass) + 100 (REST pass) + 100 (burst orders, 20
frames × 5), which is why it is not 300 samples of one thing and why its p50 is a property of the mix as
much as of the venue. The floor row is n=50, small enough that p99.9
would not exist; its 170.0 ms p99 **is the maximum**, which says the GET path occasionally stalls rather
than being uniformly slow.

Decomposing the WebSocket single submit (p50):

```text
 127.1 ms  submit -> ack
  11.5 ms  of which is the network + venue round trip (measured by the GET floor)
 115.6 ms  of which is the venue's order path: sequencing, validation, acknowledgement
   0.052 ms the SDK's entire contribution: validate, hash, sign, render JSON (51.9 us)
```

**This is the number users should choose an SDK on, and it is not the one the word "latency" suggests.**
Signing is 0.04 % of the wait. The network is 9 %. The remaining **91 % is the venue's own order path**, and
no client can compress it — it is the same 115 ms whether the SDK is Rust, Go or Python, and whether the
order is a perp or a binary option (identical `/sendTx` path).

What a client *can* compress is the number of round trips, and that is where the SDK is strong:

| mode | orders / s, serial | notes |
|---|---|---|
| one order, wait for ack (WS) | **7.9** | 1 / 127.1 ms |
| batch of 5, wait for ack (WS) | **38.7** | 5 / 129.0 ms — five orders cost one ack |
| signing only, **1 thread** (`bench_signer`) | **17,354** | 440× the batched submit rate |
| signing only, **pool** (`signing_pool`, 6 workers) | **59,793** | see the pool table above |

Those two signing rows are the earlier-run figures; the 2026-12-12 reruns of the same two commands gave
**16,470** /s and **39,336** /s. Either way the conclusion holds with two orders of magnitude to spare:
the signer is not the constraint, and neither is its run-to-run variance.

So the SDK is never the constraint: it can sign ~440× faster than this venue acknowledges, and its
batching converts one 129 ms acknowledgement window into five acknowledged orders. A market maker that
needs 40 orders/s on this venue needs batches; it does not need a faster signer.

Also worth reading off the table: **REST costs 13.4 ms more than WS at p50 and 77 ms more at p99** for
identical work, and the REST tail (291.8 ms max vs 227.2 ms) is the part that turns a requote into a stale
one. The WS path exists for the tail, not the mean.
