# Transaction Types Reference

Every Lighter L2 transaction in the Rust SDK is a struct implementing
[`api_client::tx::TxInfo`]. Build the struct, then submit it with
[`LighterClient::send_tx`] (or sign it offline with [`SignerClient::sign_tx`]).

This page lists every supported tx type: its code, its request struct, the
fields it carries, and whether it needs an L1 (Ethereum) wallet signature. Field
types and hash element ordering are byte-for-byte ports of `lighter-go`'s
`types/txtypes/*TxInfo` — verified by the Go-parity tests in
`api-client/src/tx/requests.rs` (`parity_tests`).

## How signing works (recap)

For each tx the SDK:

1. builds the Goldilocks element vector in the exact Go order,
2. hashes it with Poseidon2 (`hash_to_quintic_extension`),
3. folds in [`L2TxAttributes`](./tx-attributes.md) via `AggregateTxHash`
   (no-op when empty),
4. Schnorr-signs the 40-byte hash with your API private key.

`send_tx` also validates the fields (range checks from Go's `Validate()`),
resolves the nonce (fresh `GET /nextNonce` unless you set one), and fills
`expired_at` with `now + 10min - 1s` if unset. A non-200 server response is
returned as `Err(ApiError::Api(...))`.

## Tx types

| Code | Constant | Request struct | L1 sig? | Notes |
|------|----------|----------------|---------|-------|
| 8  | `TX_TYPE_L2_CHANGE_PUB_KEY`         | `ChangePubKeyTx`            | yes | register a new L2 public key |
| 9  | `TX_TYPE_L2_CREATE_SUB_ACCOUNT`     | `CreateSubAccountTx`        | no  | creates a sub-account |
| 10 | `TX_TYPE_L2_CREATE_PUBLIC_POOL`     | `CreatePublicPoolTx`        | no  | |
| 11 | `TX_TYPE_L2_UPDATE_PUBLIC_POOL`     | `UpdatePublicPoolTx`        | no  | |
| 12 | `TX_TYPE_L2_TRANSFER`               | `TransferTx`                | yes | moves an asset between routes |
| 13 | `TX_TYPE_L2_WITHDRAW`               | `WithdrawTx`                | no  | **hashes `AssetIndex`+`RouteType`** (10 elems) |
| 14 | `TX_TYPE_L2_CREATE_ORDER`           | `CreateOrderTx`             | no  | limit/market/stop/take-profit/twap |
| 15 | `TX_TYPE_L2_CANCEL_ORDER`           | `CancelOrderTx`             | no  | by market + order index |
| 16 | `TX_TYPE_L2_CANCEL_ALL_ORDERS`      | `CancelAllOrdersTx`         | no  | immediate / scheduled / abort |
| 17 | `TX_TYPE_L2_MODIFY_ORDER`           | `ModifyOrderTx`             | no  | |
| 18 | `TX_TYPE_L2_MINT_SHARES`             | `MintSharesTx`              | no  | |
| 19 | `TX_TYPE_L2_BURN_SHARES`             | `BurnSharesTx`              | no  | |
| 20 | `TX_TYPE_L2_UPDATE_LEVERAGE`         | `UpdateLeverageTx`          | no  | `from_leverage` helper: IMF = 10_000/lev |
| 28 | `TX_TYPE_L2_CREATE_GROUPED_ORDERS`  | `CreateGroupedOrdersTx`     | no  | OCO / OTO / OTOCO; `GroupedOrder` items |
| 29 | `TX_TYPE_L2_UPDATE_MARGIN`           | `UpdateMarginTx`            | no  | isolated margin add/remove |
| 35 | `TX_TYPE_L2_STAKE_ASSETS`            | `StakeAssetsTx`             | no  | |
| 36 | `TX_TYPE_L2_UNSTAKE_ASSETS`          | `UnstakeAssetsTx`            | no  | |
| 41 | `TX_TYPE_L2_UPDATE_ACCOUNT_CONFIG`  | `UpdateAccountConfigTx`     | no  | classic / UTA trading mode |
| 42 | `TX_TYPE_L2_UPDATE_ACCOUNT_ASSET_CONFIG` | `UpdateAccountAssetConfigTx` | no | **new in 0.2** (Go parity) |
| 45 | `TX_TYPE_L2_APPROVE_INTEGRATOR`      | `ApproveIntegratorTx`       | yes | fee sharing / delegated trading |

## Common fields

Every tx struct embeds a `common: TxCommon` with:

- `account_index: i64` — filled from the client by `send_tx`/`sign_tx`.
- `api_key_index: u8` — filled from the client.
- `nonce: Option<i64>` — `None`/`Some(-1)` ⇒ fetch fresh (Go `nil`/`-1`);
  `Some(n)` ⇒ use `n` (no API call). Default `None`.
- `expired_at: i64` — `0` ⇒ `now + DEFAULT_EXPIRE_TIME_MS` (10 min − 1 s).
- `attributes: L2TxAttributes` — see [tx-attributes](./tx-attributes.md).

## Field types (Go-faithful)

- `market_index: i16` — perps markets are `0..=254`, spot markets `2048..=4094`.
  (The old `u8` could not represent spot markets.)
- `price: u32`, `trigger_price: u32` — full 32-bit range.
- `is_ask: u8`, `reduce_only: u8`, `time_in_force: u8`, `order_type: u8`,
  `margin_mode: u8`, `direction: u8`, `asset_margin_mode: u8`,
  `route_type: u8`, `account_trading_mode: u8` — `0`/`1` flags/enums.
- `base_amount`, `client_order_index`, `amount`, `usdc_fee`, `expired_at`,
  `nonce`, pool/share indices: `i64`.

## L1 signatures

`ChangePubKeyTx`, `TransferTx`, and `ApproveIntegratorTx` require an L1
(Ethereum) wallet signature in addition to the L2 Schnorr signature. The flow:

1. Build the tx (with `nonce` set, since the L1 body includes the nonce).
2. Get the L1 message string: `signer.l1_signature_body(&tx)` (uses the exact
   Go templates — see `api_client::tx::l1`).
3. Sign that string with the user's Ethereum wallet (e.g. `ethers`/`web3`).
4. Set `tx.l1_sig = Some("<hex sig>")`.
5. Submit with `client.send_tx(&mut tx)` (or via `LighterClient::change_api_key`
   / `transfer` / `approve_integrator`).

## Example

```no_run
use api_client::tx::{CreateOrderTx, constants::*, TxInfo};
use api_client::LighterClient;

# async fn docs() -> Result<(), Box<dyn std::error::Error>> {
let client = LighterClient::new(
    "https://mainnet.zklighter.elliot.ai".into(),
    "0x...",
    361816, 0, CHAIN_ID_MAINNET,
)?;

let mut order = CreateOrderTx::new(
    0,            // market index
    1234,         // client order index
    10,           // base amount
    20_000,       // price (cents)
    false,        // buy
    ORDER_TYPE_LIMIT,
    TIME_IN_FORCE_GOOD_TILL_TIME,
    false,        // not reduce-only
    0,            // no trigger
    0,            // nil order expiry → default
);
let resp = client.send_tx(&mut order).await?;
println!("{resp:?}");
# Ok(())
# }
```

## Not implemented — binary-options operator types 49, 50, 52

The binary-options market has three operator-signed transaction types (`49`, `50`, `52`) that this
crate does **not** encode. They are venue-operator transactions, not user transactions: nothing a
trading bot submits, which is why the SDK covers the user-facing BO path (ordinary `CreateOrder` /
`CancelOrder`, tx types 14/15, against the event's `market_id`) and stops there.

There is no partial implementation to get wrong — `API_TX_TYPES` has no entry and no `TxInfo` impl
exists, so a caller cannot construct one accidentally; the type has to be implemented from scratch.

Closing the gap needs **authoritative test vectors** first: field order, hash layout and signature
domain for these three are not derivable from the REST/WS schema, and guessing them produces
signatures that fail in a way that looks like a key problem. The reference material checked so far
(`docs/bo-spec.md`, `lighter-go/`, `lighter-python/`) does not pin them. Until then the honest
statement is: unsupported, and unsupported silently is worse than unsupported loudly.

## Untested against the venue

These paths exist and are unit-tested, but have **never been executed against mainnet**, so treat
them as unproven in production:

- `approve_integrator` (tx type 45) and the `L2TxAttributes` integrator-fee fields. Verifying them
  live needs a second account registered as an integrator; the encoding is covered by tests, the
  end-to-end fee split is not.
- Withdrawals (`withdraw`, `withdraw_usdc`, `fast_withdraw`) — they move funds to L1 and have never
  been run.
- `change_api_key`, API-key restriction changes, and token revocation — deliberately skipped by every
  harness because a mistake locks the operator out of their own account.
- Spot order types against a funded spot balance (the account used for verification holds USDC only).

## See also

- [tx-attributes.md](./tx-attributes.md) — `L2TxAttributes` (integrator fees,
  skip-nonce, self-trade modes).
- [signer.md](./signer.md) — key management and offline signing.
- [api-client.md](./api-client.md) — REST + WebSocket client overview.