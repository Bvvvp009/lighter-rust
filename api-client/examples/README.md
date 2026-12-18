# API Client Examples

Example programs demonstrating the Lighter SDK. This directory holds **61** example
programs, and **every one of them is registered** as an explicit `[[example]]` entry in
`api-client/Cargo.toml` (the crate sets `autoexamples = false`). All 61 are part of the
build — they compile in `cargo check --all-targets` and each is runnable with
`cargo run -p api-client --example <name>`. The index below lists every example exactly
once; nothing here is dead or "reference only".

## Legend

| Marker | Meaning |
|---|---|
| `offline` | never opens a socket or HTTP connection — safe anywhere |
| `read-only` | talks to the network but signs nothing that changes state (auth tokens are minted locally) |
| `live` | submits real transactions — orders, cancels, transfers, admin txs |
| `RUN_LIVE_ORDERS` gate | `1`/`true` unlocks an **order** row; `LIVE_SMOKE=yes` does **not** |
| `LIVE_SMOKE` gate | exactly `yes` unlocks a **`*_smoke`** row; `RUN_LIVE_ORDERS` does **not** |

**The order gate.** Every example that submits a transaction now **refuses to run** unless you opt
in explicitly — there are no ungated rows left. Two different variables do this job, and they are
**not interchangeable**:

- `RUN_LIVE_ORDERS` (`1` or `true`) — the order examples and the non-`*_smoke` live flows.
- `LIVE_SMOKE=yes` (exactly — `1`/`true` do not count) — the `*_smoke` family only.

**This two-variable split is a known wart and should be unified**; until it is, `RUN_LIVE_ORDERS=true`
does not unlock a `*_smoke` example and `LIVE_SMOKE=yes` does not unlock an order example. Every row
below names its own gate in the "Opt-in / key env" column — trust the row, not habit (order rows say
`RUN_LIVE_ORDERS`, smoke rows say `LIVE_SMOKE`). `register_ecdsa_key` uses
`RUN_LIVE_REGISTRATION=true`. Treat every `live` row as live-fire regardless of marker.

**Which key?** `API_KEY_INDEX=5` is the **maker-only** key: any non-post-only transaction is refused
`62007 ... can only send 0ms delay transactions`. `API_KEY_INDEX_FULL=6` is the **full** key. Examples
that need taker/IOC/leverage must use the full key — on the maker-only key they fail with `62007`
before anything else can be learned.

## Setup

Copy `.env.example` to `.env` and fill in:

```env
BASE_URL=https://mainnet.zklighter.elliot.ai
ACCOUNT_INDEX=<your_account_index>
API_KEY_INDEX=<your_api_key_index>   # 5 = maker-only key; taker/IOC/leverage needs the full key
API_KEY_INDEX_FULL=6                # index of the full (non-maker-only) key
API_PRIVATE_KEY=<your_private_key_hex>
ORDER_BOOK_INDEX=0
# Optional override (default mainnet 304):
# LIGHTER_CHAIN_ID=304
# Optional read-only BO WS smoke; refresh BO_MARKET_ID from /events first:
# BO_MARKET_ID=<active_event_market_id>
# BO_SYMBOL=btc
# BO_DURATION=1h
# BO_RESOLUTION=1s
# WS_URL=wss://mainnet.zklighter.elliot.ai/stream
```

## Offline & read-only

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `quickstart` | read-only | — | smallest program: status + account + order book |
| `read_only_smoke` | read-only | — | broad smoke: status, account, api-key check, books, trades, nonce, auth token |
| `auth_check` | read-only | — | proves the auth token reaches the server as a **header** on 9 authenticated endpoints; prints per-call latency. The fastest way to validate a key |
| `websocket_stream` | read-only | `ORDER_BOOK_INDEX` | order-book WebSocket stream for ~15s |
| `check_api_key` | read-only | — | verify the API key against the server; prints the local public key plus account/key indexes |
| `read_only_check_api_key` | read-only | — | the same API-key check from the `read-only/` folder (file `read-only/check_api_key.rs`) |
| `read_only_get_nonce` | read-only | — | fetch the current nonce (transaction ordering / replay protection) |
| `read_only_generate_token` | offline | — | mint a 1-hour auth token locally; no HTTP call |
| `account_orders_check` | read-only | `ORDERS_LIMIT`, `ORDER_BOOK_INDEX` | page through **all** active and inactive orders (clamps `ORDERS_LIMIT` to the 100 cap both endpoints share) and print one label per order |
| `recent_account_txs_probe` | read-only | — | mint a 600 s token and print the last 20 `/accountTxs` entries. Note `/accountTxs` is **CDN-denied** from this network: 403 for *every* transport (no token, `authorization` header, `?auth=` query), so expect the CloudFront 403 until the venue lifts the path block |
| `live_endpoint_matrix` | read-only | `ACCOUNT_INDEX`, `API_KEY_INDEX`, `API_PRIVATE_KEY` | enumerates all **126** public SDK methods (77 read-only calls, 46 mutating skipped, 3 duplicates skipped), printing one verdict per endpoint (`OK`/`EMPTY`/`ERR`/`SKIP`); latest mainnet run 2026-12-12 after fixes: **43 OK, 18 EMPTY, 10 ERR, 55 skipped**; exits **1** when any endpoint errors |
| `auth_transport_probe` | read-only | `ACCOUNT_INDEX`, `API_KEY_INDEX`, `API_PRIVATE_KEY` | prints a transport truth table (no token / `authorization` header / `?auth=` query) for the five CDN-denied paths — `currentHeight`, `accountTxs`, `blocks`, `txs`, `livePoints/total` — proving the 403 is path-based, not an auth problem |
| `create_auth_token` | offline | — | `SignerClient::create_auth_token` (no HTTP) |
| `sign_offline` | offline | — | `SignerClient::sign_tx` + L1 signature body (no HTTP) |
| `dual_venue` | offline (warmup opt-in) | `DUAL_VENUE_WARMUP=1` | Core + Robinhood configured side by side from `CORE_*`/`RH_*`, each optional; prints endpoints, chain id, key scheme. Opens sockets only with `DUAL_VENUE_WARMUP=1` |
| `setup_api_key` | offline | — | generates a new ECDSA key pair and prints the `change_api_key` steps (L1 + L2 signature flow); submits nothing |

## Orders (live)

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `create_limit_order` | live | `RUN_LIVE_ORDERS=true` | place a limit far below mid, then cancel. Verified after a fix: it previously hard-coded `base=10, price=100¢`, i.e. an impossible order refused `21706`; it now derives price and size from the book |
| `create_market_order` | live | `RUN_LIVE_ORDERS=true` | IOC market order on market 0 with a slippage bound (`avg_execution_price`) |
| `create_market_buy` | live | `RUN_LIVE_ORDERS=true` | market BUY of 0.1 ETH capped at a max acceptable price ($4000) |
| `create_market_sell` | live | `RUN_LIVE_ORDERS=true` | market SELL of 0.1 ETH floored at a min acceptable price ($3500) |
| `create_market_with_slippage` | live | `RUN_LIVE_ORDERS=true` | market BUY with explicit slippage protection (max price = ~5% above current) |
| `create_sl_tp` | live | `RUN_LIVE_ORDERS=true` | creates take-profit, stop-loss, take-profit-limit and stop-loss-limit orders on one market |
| `create_modify_cancel_flow` | live | `RUN_LIVE_ORDERS=true` (+ `LIVE_PRECHECK_LEVERAGE_MULTIPLIER`, `FORCE_LIVE_ORDER_ATTEMPT`) | the full lifecycle on one order: create → modify → cancel; ends with a guaranteed cleanup (it previously exited leaving a resting order after a `23000` refusal) |
| `modify_order` | live | `RUN_LIVE_ORDERS=true` | modify an existing resting order by exchange `order_index` |
| `grouped_order_sl_tp` | live | `RUN_LIVE_ORDERS=true` | grouped orders: OCO brackets on an open position, OTOCO entry + SL/TP, OTO entry + child; ends with cancel-all cleanup |
| `cancel_order` | live | `RUN_LIVE_ORDERS=true`, `CANCEL_ORDER_INDEX` | cancel one order by exchange `order_index` |
| `cancel_all_orders` | live | `RUN_LIVE_ORDERS=true` | ImmediateCancelAll (tx 16) across the whole account |
| `cancel_active_orders` | live | `RUN_LIVE_ORDERS=true`, `TARGET_ORDER_IDS` | cancel a specific list of active order ids (comma/whitespace separated) |
| `close_position` | live | `RUN_LIVE_ORDERS=true` (+ `ORDER_BOOK_INDEX`, `AVG_EXECUTION_PRICE`) | read the live position size and close it with a reduce-only market order |
| `flatten` | live | `RUN_LIVE_ORDERS=true` (market via `-- [market_index]`) | close the position on one market with reduce-only post-only orders and prove it is flat. Note a maker-only key cannot take liquidity |
| `send_tx_batch` | live | `RUN_LIVE_ORDERS=true`, `ORDER_BOOK_INDEX` | submit several signed creates in one batch via `POST /api/v1/sendTxBatch` |

## Live smokes (`LIVE_SMOKE=yes`)

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `ws_live_smoke` | live | `LIVE_SMOKE=yes`, `SMOKE_PRICE`, `SMOKE_SIZE` (+ `SMOKE_MARKET`, `SMOKE_SIDE`, `SMOKE_BATCH`, `SMOKE_ALLOW_REFUSAL`) | **the end-to-end proof that WS order submission works.** Places one non-marketable order over `jsonapi/sendtx`, verifies it, cancels it, and exits non-zero (`DIRTY` when something is still live, `REFUSED` when the venue rejected the order — that proves transport and signing only, never acceptance) unless the account is left flat. Refuses to run without an explicit price and a >= $10 quote value. **Verified live on mainnet 2026-12-12** (no longer "never executed live"): one run refused `21739`, a second run fully accepted (`tx=1131cae9…`) → resting → cancelled (`order_index=844420424654737`) → history `status=canceled filled_base_amount=0.00000` |
| `live_submit_bench` | live | `LIVE_SMOKE=yes` (+ `BENCH_MARKET`, `BENCH_N`, `BENCH_BATCH_*`, `BENCH_FLOOR_N`, `BENCH_SIGN_N`) | WS vs REST `submit -> ack` latency, post-only and 1% from the touch, self-cleaning |
| `live_nonce_matrix` | live | `LIVE_SMOKE=yes` (+ `MATRIX_MARKET`, `MATRIX_DEPTHS`, `MATRIX_PHASES`) | nonce-stream semantics: ordered vs shuffled bursts at depth 1/8/32/64, gap and refusal behaviour, batch partial failure. Bursts use `CancelAllOrders` as a margin-free probe; self-cleaning |
| `leverage_smoke` | live | `LIVE_SMOKE=yes`, `LEVERAGE` (+ `MARGIN_MODE`, `ORDER_COUNT`, `SMOKE_MARKET`) | sets leverage (needs a **non-maker** key: tx 20 is refused `62007` on maker-only), then places `ORDER_COUNT` minimum-size post-only orders to measure how many the balance actually supports. Cleans up |
| `position_lifecycle_smoke` | live | `LIVE_SMOKE=yes` (+ `SMOKE_MARKET`) | full round trip: IOC entry, read the position back (effective leverage), attach an OCO stop-loss / take-profit pair, cancel, reduce-only exit, assert flat |
| `order_churn_smoke` | live | `LIVE_SMOKE=yes`, `CYCLES`, `WINDOW` | recycles a rolling window of post-only orders (place N, cancel all, repeat) to load-test the signed order paths on a small balance. Exercises both cancel paths (cancel-all tx 16 and single cancel tx 15) and reports submit latency. Cleans up and asserts flat |
| `ws_churn_smoke` | live | `LIVE_SMOKE=yes`, `CYCLES`, `WINDOW` | same recycling idea over the **WebSocket** order channel: one batch frame of `WINDOW` creates, one batch frame of `WINDOW` cancels, repeated. `CYCLES=50 WINDOW=5` is 500 signed transactions on ~5 USDC. Reports nonce/margin error counts |
| `ws_reconnect_smoke` | live | `LIVE_SMOKE=yes` | runs the WS client through a local cuttable relay in front of the real exchange, then severs a live session: asserts reconnect, continued signing, and that a frame delivered without a reply reports `may_have_executed() == true` (never success, never retried) |
| `batch_atomicity_probe` | live | `LIVE_SMOKE=yes` (+ `PROBE_MARKET`) | answers whether `sendTxBatch` is **atomic at the venue**: parks one post-only bid, then submits a single batch of two cancels — one naming that order, one naming `order_index = 2^60-1` (an id no order can hold). If the batch is refused whole and the real order is *still resting* on repeated reads, nothing applied and a batch error means "nothing changed". **Verified live on mainnet 2026-12-13: `OUTCOME: ATOMIC`** — refused `21501 invalid tx info`, order present on 3 reads at ~700 ms, then cancelled (`active_total=0`). Retries the create up to 15x because of the `23000` volume quota; never retries the batch; prints `INCONCLUSIVE` and changes nothing when no order can be created |
| `exit_paths_smoke` | live | `LIVE_SMOKE=yes` | live check of modify (tx 17) and cancel-all (tx 16) on two post-only bids parked ≥2% from the touch; aborts if the account already holds any active order, and ends by asserting nothing of ours is still live. Runs a guaranteed cleanup — it previously exited leaving a resting order after a `23000` refusal |

All smokes honour `LIGHTER_NETWORK` (`mainnet` / `testnet` / `robinhood` /
`robinhood-testnet`); set it explicitly — the per-smoke default is not always mainnet.

## Binary options

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `binary_options_ws_stream` | read-only | `BO_MARKET_ID` (refresh from `/events` first; optional `BO_SYMBOL`, `BO_DURATION`, `BO_RESOLUTION`) | BO order book, trades, BO market stats, and underlying candles; no credentials or order submission |
| `binary_options_mm` | live | `RUN_LIVE_ORDERS=true` (+ `MM_*`; `BO_MARKET_ID` only for a live run — the dry run no longer requires it) | keeps a single post-only quote at the touch on ONE BO market for a bounded duration, reprices on book movement, reconciles every submit by client index, stops at a fill limit, then cancels and exits passively (proven live 2026-12-07: 28 quotes / 21 reprices / 21 cancels in 98 s before a fill; BO rejects `reduce_only` on the closing order) |
| `binary_options_trade` | read/sign by default; live with opt-in | `RUN_LIVE_ORDERS=true`, `BO_BASE_AMOUNT_UNITS`, `BO_PRICE_TICKS` (+ `BO_TAG`, `BO_MARKET_ID`, `BO_MAX_NOTIONAL_USD`) | discover active BO markets via `/events` (`BO_TAG` series filter; `BO_MARKET_ID` is the trailing number of the app.lighter.xyz event URL and `/events?market_ids=` resolves it), inspect `bo_positions` and maker-key status, sign tx 14; live mode enforces maker-only key + post-only strictly below the ask, caps notional at `BO_MAX_NOTIONAL_USD` (default $0.25), then reconciles and cancels (verified live 2026-12-07 on markets 15494/15504, account left flat) |

## Account / admin / funds (live)

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `create_sub_account` | live | `RUN_LIVE_ORDERS=true` | create a sub-account under `ACCOUNT_INDEX` |
| `register_ecdsa_key` | dry-run, or live | `RUN_LIVE_REGISTRATION=true` (+ `L1_PRIVATE_KEY`, `NEW_ECDSA_PRIVATE_KEY`/`NEW_ECDSA_KEY_FILE`, `CONFIRM_MAINNET=yes` on mainnet) | migrate an account from a Schnorr API key to ECDSA (tx 54); prints the exact L1 body that must be signed |
| `live_change_tier_roundtrip` | live | `RUN_LIVE_ORDERS=true` | read the account tier, change it, verify the change, then restore the original tier |
| `live_margin_and_subaccount_transfers` | live | `RUN_LIVE_ORDERS=true` (+ `LIVE_TRANSFER_TEST_AMOUNT`, `LIVE_TRANSFER_TEST_FEE`, `SKIP_SUBACCOUNT_TRANSFER`) | move USDC margin between the parent account and a sub-account and back |
| `live_withdraw_usdc` | live | `RUN_LIVE_ORDERS=true`, `WITHDRAW_USDC_AMOUNT` (required; `WITHDRAW_RUN_LIVE=false` stops before signing) | move real USDC out to the account's recorded L1 address — the one example that cannot be undone; prints a confirmation block and refuses if the account has no `l1_address` |
| `transfer_update_leverage` | live | `RUN_LIVE_ORDERS=true` | walkthrough of the L2 transfer requirements (fee info, 32-byte memo, destination index) plus a live leverage update on market 0 |
| `update_leverage_cross_20x` | live | `RUN_LIVE_ORDERS=true` | set ETH-USD (market 0) to 20x cross margin |
| `update_leverage_isolated_50x` | live | `RUN_LIVE_ORDERS=true` | set ETH-USD (market 0) to 50x isolated margin |

## BTC order/position cycles (live)

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `btc_limit_watch_close` | live | `RUN_LIVE_ORDERS=true` (+ `BTC_MARKET_INDEX`) | place a BTC limit order, watch it over the WebSocket account channel, then close |
| `btc_rapid_10_limit_cycle` | live | `RUN_LIVE_ORDERS=true` (+ `RAPID_BTC_ORDER_SIZE`, `WATCH_SECONDS`, `BTC_MARKET_INDEX`, `RAPID_KEEP_REMAINING_OPEN_ORDERS`) | place 10 BTC limit orders in a cycle, cancel at target cycles 1/3/6/8/10, watching each order over WS with a REST fallback |
| `btc_ws_order_position_cycle` | live | `RUN_LIVE_ORDERS=true` (+ `BTC_ORDER_SIZE`, `ORDER_WATCH_SECONDS`, `POSITION_WATCH_SECONDS`) | open a BTC long with a market order, watch the order and then the position over WS, and close near the bid; can leave a position open if interrupted |

## Spot

Despite the directory name, note that `spot_buy`/`spot_sell` rest on **perps** market 1 by
default — the file headers say so; genuine spot markets are `2048..=4094`.

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `spot_buy` | live | `RUN_LIVE_ORDERS=true` | despite the name: a **post-only BUY** resting on perps market 1 (BTC), 1 h expiry; prints the exchange `order_index` it leaves behind |
| `spot_sell` | live | `RUN_LIVE_ORDERS=true` | the mirror image: post-only SELL on market 1 |
| `spot_limit_order` | live | `RUN_LIVE_ORDERS=true` (+ `MARKET_INDEX`, `PRICE`, `BASE_AMOUNT`, `ORDER_EXPIRY_SECS`) | a genuine resting **spot** limit order (default market 2048, deliberately passive price); does not cancel it for you |
| `spot_cancel` | live | `RUN_LIVE_ORDERS=true`, `CANCEL_ORDER_INDEX` (+ `ORDER_BOOK_INDEX`) | cancel one resting order by exchange `order_index` (not `client_order_index`); exits non-zero if the cancel fails |

## Benchmarks (offline, release build)

| Example | Mode | Opt-in / key env | What it shows |
|---|---|---|---|
| `bench_pipeline` | offline | `BENCH_N` | stage-by-stage latency of one submit: validate → hash → Schnorr sign → JSON → WebSocket frame, with a share table. Release build only (`cargo run --release -p api-client --example bench_pipeline`) |
| `bench_signer` | offline | `BENCH_N`, `BENCH_THREADS` | 100k offline `sign_tx` operations, sequential and across native OS threads, with a p50/p90/p95/p99/p99.9 table. Release build only |
| `bench_startup` | offline | — | cold + warm `SignerClient::new` construction latency and the first-signature fixed-base cost. Release build only |

Run any of them with:

```bash
cargo run -p api-client --example <name>
# e.g.
cargo run -p api-client --example quickstart
# Set BO_MARKET_ID/BO_SYMBOL/BO_DURATION in .env, then:
cargo run -p api-client --example binary_options_ws_stream
RUN_LIVE_ORDERS=true cargo run -p api-client --example create_limit_order
# Binary-options live maker smoke (illustrative only; choose current market-valid raw units/prices).
# Target one exact event market — the trailing number in the app.lighter.xyz event URL:
RUN_LIVE_ORDERS=true BO_MARKET_ID=15494 BO_BASE_AMOUNT_UNITS=50000 BO_PRICE_TICKS=5 \
  cargo run -p api-client --example binary_options_trade
```

The other crates ship examples too: **lighter-sdk** (`sdk_quickstart`,
`mainnet_readonly_smoke`, `mainnet_validation_matrix`, `mainnet_live_order_cycle`),
**signer** (`generate_api_key`, `ecdsa_key`, `signing_pool`, `bench_breakeven`,
`create_auth_token_signer`) and **crypto** (`compute_public_key`, `bench_components`,
`bench_windows`) — run those with `cargo run -p lighter-sdk|signer|crypto --example <name>`.

## The two client shapes

- `LighterClient` — REST + signing. `send_tx(&mut tx)` validates, fetches a
  fresh nonce (unless you set one), signs, and sends; returns `Err` on non-200.
- `SignerClient` — signing only, no HTTP pool. Use `sign_tx(&mut tx, nonce)` and
  `l1_signature_body(&tx)` for offline / relayed flows.

## Building a transaction

See [tx-types.md](../../docs/tx-types.md) for every tx type and
[tx-attributes.md](../../docs/tx-attributes.md) for `L2TxAttributes`.

```rust
use api_client::tx::{CreateOrderTx, constants::*, TxInfo};
use api_client::LighterClient;

// build -> submit
let mut order = CreateOrderTx::new(
    0, 1234, 10, 20_000, false, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME, false, 0, 0,
);
client.send_tx(&mut order).await?;
```

## Environment variables

| Variable | Default | Description |
|----------|---------|-------------|
| `BASE_URL` | `https://mainnet.zklighter.elliot.ai` | API endpoint |
| `ACCOUNT_INDEX` | — | your account index (required) |
| `API_KEY_INDEX` | — | your API key index (required). **`5` is the maker-only key** — any non-post-only tx is refused `62007 ... can only send 0ms delay transactions` |
| `API_KEY_INDEX_FULL` | — | index of the **full** key (observed `6`); examples that need taker/IOC/leverage must select it instead of the maker-only key |
| `API_PRIVATE_KEY` | — | private key, hex (required). **40 bytes / 80 hex chars** for a Schnorr key, **32 bytes / 64 hex chars** for an ECDSA key — the length is how the scheme is detected |
| `ORDER_BOOK_INDEX` | `0` | market index |
| `BO_MARKET_ID` | — | active binary-options market ID for `binary_options_ws_stream`; refresh from `/events` before use |
| `BO_SYMBOL` / `BO_DURATION` | `btc` / `1h` | values from the selected event's `metadata`, used for `up_down_candle` |
| `BO_RESOLUTION` | `1s` | up/down candle resolution (`1s` or `30s`) |
| `WS_URL` | derived from `BASE_URL` | optional direct WebSocket endpoint override |
| `LIGHTER_CHAIN_ID` | `304` | L2 **signing** chain id (mainnet 304 / testnet 300 / robinhood 466324). This is not the L1 EVM chain id |
| `LIGHTER_NETWORK` | varies per example | named deployment the smokes target (`mainnet` / `testnet` / `robinhood` / `robinhood-testnet`); set it explicitly rather than trusting the per-smoke default |
| `L1_PRIVATE_KEY` | — | Ethereum key owning the account; only `register_ecdsa_key` needs it |
| `RUN_LIVE_ORDERS` | `false` | **the order gate.** Examples that place orders refuse to run unless this is `true` (or `1`). Order rows only — `LIVE_SMOKE=yes` does **not** substitute for it |
| `LIVE_SMOKE` | — | must be exactly `yes` for the `*_smoke` family to transmit anything. Anything else = dry run that opens no socket. `RUN_LIVE_ORDERS` does **not** substitute for it — the split is a known wart to unify |
| `RUN_LIVE_REGISTRATION` | `false` | opt-in for the live step of `register_ecdsa_key` |
| `SMOKE_PRICE` / `SMOKE_SIZE` | — | required for a live `ws_live_smoke` run. Pick a price that cannot trade; `price x size` must be >= 10 USDC or it refuses |
| `SMOKE_ALLOW_REFUSAL` | — | `1` lets a venue **refusal** in `ws_live_smoke` exit 0 instead of non-zero. It changes the exit code only: the run still prints that acceptance is unproven. Anything other than `1` is an error |
| `SMOKE_MARKET` / `SMOKE_SIDE` | `0` / `buy` | market index and side for the smoke |
| `SMOKE_BATCH` | — | also exercise the two-order batch path (still requires `LIVE_SMOKE=yes`) |
| `CANCEL_ORDER_INDEX` | — | exchange `order_index` to cancel in `cancel_order` / `spot_cancel` |
| `TARGET_ORDER_IDS` | — | order ids to cancel in `cancel_active_orders` |
| `ORDERS_LIMIT` | `100` | page size for `account_orders_check` (clamped to 100) |
| `WITHDRAW_USDC_AMOUNT` | — | raw USDC units for `live_withdraw_usdc` (required; `1_000_000` = 1 USDC) |

## Troubleshooting

- **`Lighter error (code 21120): …`** — invalid signature. Ensure the
  `chain_id` matches the network you're hitting (mainnet 304 / testnet 300).
- **`Validation error: …`** — a tx field failed a range check before sending
  (e.g. market index out of range, price 0). Fix the field.
- **`refusing to run: … Set RUN_LIVE_ORDERS=true to proceed.`** — the order gate working
  as intended; re-run with the opt-in if you really mean to submit.
- **Connection errors** — check `BASE_URL` and that the server is reachable.
