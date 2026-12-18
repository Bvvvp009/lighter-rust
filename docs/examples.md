# Code Examples

Practical code examples for using the Lighter Rust SDK crates.

## What the example set covers

The workspace ships **71** runnable examples across four crates:

| Crate | Count | Registered | Covers |
|---|---|---|---|
| `api-client` | **59** | explicit `[[example]]` entries (`autoexamples = false`) | offline signing, read-only REST/WS probes, live order flows (limit/market, modify, grouped SL/TP, cancels, batch submit), live smokes and benchmarks, binary options, spot, BTC cycles, account/admin/funds |
| `lighter-sdk` | 4 | explicit | `sdk_quickstart`, `mainnet_readonly_smoke`, `mainnet_validation_matrix` (read-only pass/fail table; `LIGHTER_LIVE_CHECKS=1` adds a safe live round trip), `mainnet_live_order_cycle` (gated by `RUN_LIVE_ORDERS=true`) |
| `signer` | 5 | auto-discovered | key generation, ECDSA keys, auth tokens, signing pool, break-even benchmark |
| `crypto` | 3 | auto-discovered | public-key derivation and low-level benchmarks |

**[Examples README](../api-client/examples/README.md) is the full index**: every one of the
59 `api-client` examples with a one-line description, an explicit **LIVE / offline /
read-only** marker, and the env vars that gate it.

## Running them

The workspace has several crates, so always name the package:

```bash
# Perpetual futures
cargo run -p api-client --example create_limit_order   # gated: RUN_LIVE_ORDERS=true
cargo run -p api-client --example create_market_order  # no gate — submits immediately
cargo run -p api-client --example create_sl_tp         # gated: RUN_LIVE_ORDERS=true

# Spot (spot_buy/spot_sell rest on perps market 1 by default — see the index)
cargo run -p api-client --example spot_limit_order     # gated: RUN_LIVE_ORDERS=true
cargo run -p api-client --example spot_buy             # gated: RUN_LIVE_ORDERS=true

# Advanced
cargo run -p api-client --example grouped_order_sl_tp  # gated: grouped OTO/OCO/OTOCO with SL/TP
cargo run -p api-client --example send_tx_batch        # gated: batch submit
cargo run -p api-client --example ws_churn_smoke       # gated: LIVE_SMOKE=yes

cargo run -p lighter-sdk --example mainnet_validation_matrix
cargo run -p signer --example ecdsa_key
```

There is no multi-client / HFT example; the closest coverage is `ws_churn_smoke`
(throughput of signed batches) and `send_tx_batch` (one HTTP round trip for many orders).

Examples that place orders **refuse to run** without an explicit opt-in:
`RUN_LIVE_ORDERS=true` for order examples, `LIVE_SMOKE=yes` for the `*_smoke` family.
See [running-examples.md](./running-examples.md) for `.env` setup, network selection, the
order gate, and what a clean exit looks like.

**Note:** the order examples read `BASE_URL`, `ACCOUNT_INDEX`, `API_KEY_INDEX` and
`API_PRIVATE_KEY` from `.env`; without it they exit with a missing-variable error rather
than doing anything.

## See Also

- [Examples README](../api-client/examples/README.md) - full index of all 59 `api-client` examples
- [Running Examples](./running-examples.md) - how to run them: env, network, gates, exits
- [Getting Started Guide](./getting-started.md) - quick start tutorial
- [API Client Documentation](./api-client.md) - API reference
- [Signer Documentation](./signer.md) - signing internals
