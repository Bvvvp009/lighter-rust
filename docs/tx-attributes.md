# Per-Transaction Attributes (`L2TxAttributes`)

Lighter lets a transaction carry up to **4** optional attributes that are bound
into the signature. When present, their hash is folded into the signed message
via `AggregateTxHash` (a port of `lighter-go`'s
`types/txtypes/tx_attributes.go`), so a tx with attributes produces a different
signature than the same tx without.

The Rust SDK matches Go exactly: an **empty** attribute set leaves the
transaction hash unchanged (the common case); a **non-empty** set appends
`HashToQuinticExtension([txHash..., attributesHash...])`.

## Attribute types

| Code | Constant | Range | Nil | Meaning |
|------|----------|-------|-----|---------|
| 1 | `INTEGRATOR_ACCOUNT_INDEX` | `0..=MaxAccountIndex` | 0 | integrator to credit fees to |
| 2 | `INTEGRATOR_TAKER_FEE`       | `0..=FeeTick` (1_000_000) | 0 | max taker fee routed to integrator |
| 3 | `INTEGRATOR_MAKER_FEE`       | `0..=FeeTick` | 0 | max maker fee routed to integrator |
| 4 | `SKIP_TX_NONCE`              | `1..=1` | 0 | skip nonce increment (nonceless tx) |
| 5 | `CANCEL_ALL_MARKET_INDEX`    | `0..=NilMarketIndex` (255) | 255 | cancel all in one market |
| 6 | `SELF_TRADE_BEHAVIOR_MODE`   | `0..=3` | 0 | expire-maker / expire-taker / cancel-both / reduce |
| 7 | `SELF_TRADE_EQUALITY_MODE`  | `0..=1` | 0 | account-index / master-account-index equality |

(See `api_client::tx::attributes::attribute_type` for the constants.)

## Cross-field rules (validated)

- Fees (`taker`/`maker`) require a non-nil `INTEGRATOR_ACCOUNT_INDEX`.
- Self-trade specification is not allowed together with non-zero fees.
- `SELF_TRADE_BEHAVIOR_REDUCE` is not allowed with
  `SELF_TRADE_EQUALITY_MASTER_ACCOUNT_INDEX`.
- At most `NB_ATTRIBUTES_PER_TX` (4) attributes per tx.

## Builder API

Use [`L2TxAttributesBuilder`] for ergonomic construction:

```rust
use api_client::tx::attributes::{L2TxAttributesBuilder, attribute_type};
use api_client::tx::{CreateOrderTx, TxInfo};

let attrs = L2TxAttributesBuilder::new()
    .integrator(42, 1000, 2000)   // account 42, taker 1000, maker 2000
    .build()
    .unwrap();

let mut order = CreateOrderTx::new(0, 1, 10, 100, false, 0, 0, false, 0, 0);
order.common.attributes = attrs;
// order.message_hash(chain_id) now includes the attributes hash.
```

## Direct API

For advanced cases, build the set field-by-field with `L2TxAttributes::set`
(range-checked) and call `validate()` for the cross-field rules:

```rust
use api_client::tx::attributes::{L2TxAttributes, attribute_type};

let attrs = L2TxAttributes::new()
    .set(attribute_type::SKIP_TX_NONCE, 1)?
    .set(attribute_type::CANCEL_ALL_MARKET_INDEX, 0)?;
attrs.validate()?; // cross-field rules
```

## Effect on signatures

- **Empty** attributes ⇒ the signed hash is exactly the tx hash (identical to
  a tx built without attributes). This is why most users never touch attributes.
- **Non-empty** ⇒ `AggregateTxHash` combines the tx hash with the attributes
  hash, so the signature is unique to the chosen attributes. The server
  re-computes the same combination, so the signature binds the attributes.

The Go-parity test `parity_create_order_with_attributes` proves the Rust
`AggregateTxHash` matches `lighter-go` byte-for-byte for a non-empty set.

## See also

- [tx-types.md](./tx-types.md) — every transaction type.
- `api_client::tx::attributes` — the module reference.