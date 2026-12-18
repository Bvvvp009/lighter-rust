# Running Examples

This guide shows you how to run the included examples to learn how to use the Lighter Rust SDK.

## Prerequisites

1. **Rust installed** (version 1.70 or higher)
   ```bash
   rustc --version
   ```

2. **Environment file** — create a `.env` file in the `lighter-rust` directory:
   ```bash
   BASE_URL=https://mainnet.zklighter.elliot.ai
   LIGHTER_CHAIN_ID=304
   API_PRIVATE_KEY=<your_private_key_hex>
   ACCOUNT_INDEX=<your_account_index>
   API_KEY_INDEX=<your_api_key_index>
   ```
   `API_PRIVATE_KEY` is hex: 80 chars (40 bytes) for a Schnorr key, 64 chars (32 bytes)
   for an ECDSA key — the length is how the scheme is detected.

3. **Build dependencies** (runs automatically on first run):
   ```bash
   cargo build
   ```

## Network selection

The L2 **signing chain id** and the API host must come from the same deployment — a
mismatch fails at submit time with `21120 invalid signature`, not at startup.

| Variable | Default | Meaning |
|---|---|---|
| `BASE_URL` | `https://mainnet.zklighter.elliot.ai` | REST endpoint |
| `LIGHTER_CHAIN_ID` | `304` (mainnet) | L2 signing chain id: mainnet `304`, testnet `300`, robinhood `466324` |
| `LIGHTER_NETWORK` | varies per example | named deployment used by the `*_smoke` examples (`mainnet` / `testnet` / `robinhood` / `robinhood-testnet`); set it explicitly rather than trusting a per-smoke default |

The authoritative host/chain-id registry is `signer::Network` (`api_base_url()`,
`chain_id()`) — take both from there rather than hard-coding one next to the other.

## The order gate

Examples that place orders **refuse to run** without an explicit opt-in:

| Flag | Applies to | Effect when missing |
|---|---|---|
| `RUN_LIVE_ORDERS=true` | order examples (`create_limit_order`, `create_sl_tp`, `flatten`, …) | prints `refusing to run: … Set RUN_LIVE_ORDERS=true to proceed.` and exits non-zero; nothing is signed or sent |
| `LIVE_SMOKE=yes` | the `*_smoke` family | prints the plan it *would* execute and opens no socket. The value must be exactly `yes` — `1`/`true` do not count |
| `RUN_LIVE_REGISTRATION=true` | `register_ecdsa_key` | stays in dry-run, printing the L1 body instead of submitting |
| `LIGHTER_LIVE_CHECKS=1` | `lighter-sdk`'s `mainnet_validation_matrix` | read-only pass/fail table only; the live round trip is skipped |

A few legacy examples have **no gate yet** (their row in the
[example index](../api-client/examples/README.md) says `no gate yet`) — they submit the
moment you run them, e.g. `create_market_order` and `cancel_all_orders`. Treat every live
example as live-fire.

## Available examples

All examples are registered per crate — always name the package with `-p`:

| Example | Command | What it does |
|---|---|---|
| `quickstart` | `cargo run -p api-client --example quickstart` | smallest program: status + account + order book. Read-only — a good first run |
| `read_only_smoke` | `cargo run -p api-client --example read_only_smoke` | broad read-only smoke: status, account, api-key check, books, trades, nonce, auth token |
| `create_auth_token` | `cargo run -p api-client --example create_auth_token` | offline: generate an auth token with a 10-minute expiry and show its format |
| `setup_api_key` | `cargo run -p api-client --example setup_api_key` | offline: generate a new ECDSA key pair and print the `change_api_key` registration steps (submits nothing) |
| `create_limit_order` | `RUN_LIVE_ORDERS=true cargo run -p api-client --example create_limit_order` | gated: place a limit far below mid, then cancel it |
| `create_market_order` | `cargo run -p api-client --example create_market_order` | **no gate** — submits a real IOC market order immediately. Know your `BASE_URL` before running this |
| `cancel_order` | `RUN_LIVE_ORDERS=true CANCEL_ORDER_INDEX=<order_index> cargo run -p api-client --example cancel_order` | gated: cancel one resting order by exchange `order_index` |
| `cancel_all_orders` | `cargo run -p api-client --example cancel_all_orders` | **no gate** — cancels **every** open order on the account immediately |
| `mainnet_validation_matrix` | `cargo run -p lighter-sdk --example mainnet_validation_matrix` | comprehensive validation: pass/fail table over signing and the read-only endpoints; add `LIGHTER_LIVE_CHECKS=1` for a safe live round trip (place a limit far below mid, cancel it) |

The full index of all 59 `api-client` examples — with LIVE/offline markers and the env
vars each one needs — is [api-client/examples/README.md](../api-client/examples/README.md).

## Running Examples

The workspace contains several crates, so a bare `--example <name>` (without `-p`) is ambiguous;
always pass `-p`:

```bash
# From the lighter-rust directory
cd lighter-rust

# Run an example
cargo run -p api-client --example <example_name>

# Example
cargo run -p api-client --example quickstart
```

The `--release` flag optimizes performance. Use it for trading and benchmarks; omit it for
faster compilation during development:

```bash
cargo run --release -p api-client --example create_limit_order
```

## Environment Variables

All examples read from the `.env` file. Required variables:

| Variable | Description | Example |
|----------|-------------|---------|
| `BASE_URL` | API endpoint URL | `https://mainnet.zklighter.elliot.ai` |
| `API_PRIVATE_KEY` | Your API private key (hex; 80 chars Schnorr / 64 chars ECDSA) | `0x0123…` |
| `ACCOUNT_INDEX` | Your account number | `1` |
| `API_KEY_INDEX` | Your API key slot | `0` |

Optional variables (some examples use these):

| Variable | Description | Example |
|----------|-------------|---------|
| `LIGHTER_CHAIN_ID` | L2 signing chain id when not on mainnet | `304` |
| `ORDER_BOOK_INDEX` | Market index | `0` |
| `CANCEL_ORDER_INDEX` | Exchange `order_index` for `cancel_order` | `12345` |
| `MARKET_INDEX` / `PRICE` / `BASE_AMOUNT` | Overrides read by the spot examples | `2048` / `180000` / `1000` |
| `CYCLES` / `WINDOW` | Churn sizing for `order_churn_smoke` / `ws_churn_smoke` | `10` / `3` |

## What a clean exit looks like

- **Read-only examples** (`quickstart`, `read_only_smoke`, …) print their results and exit
  `0`. Nothing was mutated.
- **Gated examples without their flag** print `refusing to run: …` and exit non-zero,
  having sent nothing. That is the expected outcome of a first run.
- **Live order examples with the flag** exit `0` after printing the server response; the
  order examples that claim to clean up (e.g. `create_limit_order`, `flatten`) assert the
  account is left flat.
- **The `*_smoke` family** only transmits with `LIVE_SMOKE=yes` and reports a summary
  (cycles, error counts, latency). `ws_live_smoke` deliberately exits **non-zero (`DIRTY`)**
  unless the account is left flat — a non-zero exit from a smoke means "not clean", not
  necessarily "did not run".

## Creating Your Own Example

1. Create a new file in `api-client/examples/`, e.g. `<your_example>.rs`:
   ```rust
   use api_client::LighterClient;
   use std::env;

   #[tokio::main]
   async fn main() -> Result<(), Box<dyn std::error::Error>> {
       dotenv::dotenv().ok();

       let chain_id = std::env::var("LIGHTER_CHAIN_ID")
           .ok()
           .and_then(|v| v.parse().ok())
           .unwrap_or(api_client::tx::constants::CHAIN_ID_MAINNET);
       let client = LighterClient::new(
           env::var("BASE_URL")?,
           &env::var("API_PRIVATE_KEY")?,
           env::var("ACCOUNT_INDEX")?.parse()?,
           env::var("API_KEY_INDEX")?.parse()?,
           chain_id,
       )?;

       // Your code here

       Ok(())
   }
   ```

2. Register it in `api-client/Cargo.toml` — the crate sets `autoexamples = false`, so a
   new file is **not** picked up until you add:
   ```toml
   [[example]]
   name = "<your_example>"
   path = "examples/<your_example>.rs"
   ```

3. Run it:
   ```bash
   cargo run -p api-client --example <your_example>
   ```

## Troubleshooting

### Example Not Found

**Error:** `error: no example target named '<example_name>'`

**Solution:** check the name against the [example index](../api-client/examples/README.md)
or the `[[example]]` entries in `api-client/Cargo.toml`, and make sure you passed `-p <crate>`:
```bash
cargo run -p api-client --example quickstart
```

### Gate refusal

**Error:** `refusing to run: … Set RUN_LIVE_ORDERS=true to proceed.` (or `Set LIVE_SMOKE=yes …`)

**Solution:** that is the opt-in working. Re-run with the flag only if you intend to place
or cancel real orders:
```bash
RUN_LIVE_ORDERS=true cargo run -p api-client --example create_limit_order
```

### Environment Variable Not Set

**Error:** `BASE_URL must be set in .env file` or `Missing required environment variable: …`

**Solution:**
- Ensure `.env` exists in the `lighter-rust` directory
- Check variable names are correct (case-sensitive)
- Verify no extra spaces around `=`

### Invalid Signature Error

**Error:** API returns "invalid signature" (code 21120)

**Solution:**
- The signing chain id must match the host: set `LIGHTER_CHAIN_ID` to `304` for mainnet
  (the default), `300` for testnet, `466324` for robinhood
- Check `API_PRIVATE_KEY` is the right length (80 hex chars Schnorr / 64 hex chars ECDSA)
- Ensure `ACCOUNT_INDEX` and `API_KEY_INDEX` are correct

### Connection Errors

**Error:** `Failed to fetch nonce` or network errors

**Solution:**
- Verify `BASE_URL` is correct and reachable — mainnet is `https://mainnet.zklighter.elliot.ai`
- Check your internet connection and firewall
- The host and chain id must come from the same deployment (see Network selection above)

### Compilation Errors

**Error:** Various Rust compilation errors

**Solution:**
- Update Rust: `rustup update`
- Clean build: `cargo clean && cargo build`
- Check you're in the `lighter-rust` directory

## Best Practices

1. **Start read-only** — run `quickstart` and `read_only_smoke` before anything live
2. **Respect the gate** — leave `RUN_LIVE_ORDERS`/`LIVE_SMOKE` unset until you mean it
3. **Small amounts** — use small order amounts for testing
4. **Check responses** — always verify API responses
5. **Release mode** — use `--release` for actual trading

## Next Steps

- Explore the [API Methods Reference](./api-methods.md) for all available functions
- Read [Getting Started](./getting-started.md) for integration guide
- Check [Architecture](./architecture.md) for system overview
