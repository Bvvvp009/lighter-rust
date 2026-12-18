//! Shared range-check helpers — a Rust port of the per-`Validate()` bodies in
//! `lighter-go/types/txtypes/*.go`.
//!
//! Each helper returns `Result<(), String>` where the `String` is a
//! human-readable field-level error (e.g. `"market index 300 out of range"`).
//! The per-tx [`crate::tx::TxInfo::validate`] implementations compose these
//! and the umbrella [`crate::LighterClient::send_tx`] maps the `String` into
//! [`crate::ApiError::Validation`], so developers get clear pre-flight errors
//! before a transaction is ever signed or sent.

use super::constants::*;

/// `i64`-typed field is within `[lo, hi]`.
pub fn in_range_i64(field: &str, value: i64, lo: i64, hi: i64) -> Result<(), String> {
    if value < lo || value > hi {
        Err(format!("{field} {value} out of range [{lo}, {hi}]"))
    } else {
        Ok(())
    }
}

/// `u64`-typed field is within `[lo, hi]`.
pub fn in_range_u64(field: &str, value: u64, lo: u64, hi: u64) -> Result<(), String> {
    if value < lo || value > hi {
        Err(format!("{field} {value} out of range [{lo}, {hi}]"))
    } else {
        Ok(())
    }
}

/// Account index range used by most L2 txs (`[MinAccountIndex, MaxAccountIndex]`).
pub fn account_index(value: i64) -> Result<(), String> {
    in_range_i64("account index", value, MIN_ACCOUNT_INDEX, MAX_ACCOUNT_INDEX)
}

/// Master account index range (sub-account creation): `[MinAccountIndex, MaxMasterAccountIndex]`.
pub fn master_account_index(value: i64) -> Result<(), String> {
    in_range_i64(
        "account index",
        value,
        MIN_ACCOUNT_INDEX,
        MAX_MASTER_ACCOUNT_INDEX,
    )
}

/// API key index range `[MinApiKeyIndex, MaxApiKeyIndex]`.
pub fn api_key_index(value: u8) -> Result<(), String> {
    in_range_i64(
        "api key index",
        value as i64,
        MIN_API_KEY_INDEX as i64,
        MAX_API_KEY_INDEX as i64,
    )
}

/// Whether `value` is a spot market index (`[MinSpotMarketIndex, MaxSpotMarketIndex]`).
///
/// Go derives the market type this way too — in `create_order.go` `Validate()`
/// `isSpotMarket`/`isPerpsMarket` are index-range predicates over
/// `MarketIndex`, not a separate field. The market kind is therefore always
/// available from the tx itself; nothing has to be passed in addition.
pub fn is_spot_market(value: i16) -> bool {
    (MIN_SPOT_MARKET_INDEX..=MAX_SPOT_MARKET_INDEX).contains(&value)
}

/// Whether `value` is a perps market index.
///
/// **Not** Go's `[MinPerpsMarketIndex, MaxPerpsMarketIndex]` (0..=254). That range is stale: mainnet
/// currently lists **253 markets, all `market_type: "perp"`, with ids up to 14796** — `SOXS` at 14073
/// and `ANT` at 10902 are `status: "active"`. Go's own constants would reject them, and so did this
/// port until a live check found it. Binary-options markets sit at 1001 and were rejected too, which
/// would have broken every BO order.
///
/// So: perps is "not spot and not negative". The authoritative classification is the order book's
/// `market_type` field (`get_order_book_details(...).market_type`); this predicate is only the
/// index-range heuristic the order-type matrix needs, and it must not reject a live market.
pub fn is_perps_market(value: i16) -> bool {
    value >= 0 && !is_spot_market(value)
}

/// Market index is plausible: not negative.
///
/// Deliberately permissive. Market ids are the exchange's business — it rejects unknown ones with a
/// clear error — and any range asserted here is a liability the moment a new market is listed outside
/// it. See [`is_perps_market`] for the live evidence.
pub fn market_index(value: i16) -> Result<(), String> {
    if value < 0 {
        return Err(format!("market index {value} must not be negative"));
    }
    Ok(())
}

/// Perps-only market index (e.g. for leverage / margin updates): anything that is not a spot market.
pub fn perps_market_index(value: i16) -> Result<(), String> {
    if is_spot_market(value) {
        return Err(format!(
            "market index {value} is a spot market; this transaction is perps-only"
        ));
    }
    market_index(value)
}

/// Asset index range `[MinAssetIndex, MaxAssetIndex]`.
pub fn asset_index(value: i16) -> Result<(), String> {
    in_range_i64(
        "asset index",
        value as i64,
        MIN_ASSET_INDEX as i64,
        MAX_ASSET_INDEX as i64,
    )
}

/// A **server-assigned** order index — the `Index` field of `CancelOrderTx`
/// (tx 15) and `ModifyOrderTx` (tx 17).
///
/// This is not a `client_order_index`. The two live in disjoint ranges:
///
/// | field                | range                                     | who picks it |
/// |----------------------|-------------------------------------------|--------------|
/// | `client_order_index` | `1 ..= MAX_CLIENT_ORDER_INDEX` (`2^48-1`)| the caller   |
/// | server order index   | `MIN_ORDER_INDEX ..= MAX_ORDER_INDEX`     | the venue    |
///
/// `MIN_ORDER_INDEX` is `MAX_CLIENT_ORDER_INDEX + 1`, i.e. `1 << 48` = `281_474_976_710_656`. So
/// an index offered for cancel/modify that is **non-nil but below the floor** is always a
/// `client_order_index` in the wrong field.
///
/// Go's rule (`cancel_order.go`, `modify_order.go`) is
/// `Index < MinClientOrderIndex && Index < MinOrderIndex`, and `MinClientOrderIndex`
/// is `1`, so the `&&` collapses to "reject 0 and negatives" — every value `1 ..= 2^48-1`
/// passes. That is the gap this closes: `modify_order(.., 200)` validated locally, was
/// signed, sent, and then answered "order not found" by the venue — a signature and a
/// round trip to learn something the caller could have been told for free. `200` was a
/// client order index in a server index slot.
///
/// Observed coverage: every server index seen live so far is above the floor (perp markets:
/// `562_946_117_711_814`, `844_420_678_425_029`, `844_420_424_977_102`), so the floor holds where
/// it has been measured. No spot or binary-options server index has been observed yet; if one ever
/// arrives below `1 << 48` this refusal becomes a hard block on cancelling that order, which is why
/// the message names the floor and the suspect field instead of saying "invalid".
///
/// Nil (`0`) stays refused: the pre-existing rule already rejects it (`too low`), and Go
/// rejects it too, so allowing it here would invent permissiveness the venue does not have.
pub fn order_index(value: i64) -> Result<(), String> {
    if value < MIN_CLIENT_ORDER_INDEX {
        return Err(format!("order index {value} too low"));
    }
    if value < MIN_ORDER_INDEX {
        return Err(format!(
            "order_index {value} is below the server order-index floor (1 << 48); {value} looks like a client_order_index"
        ));
    }
    if value > MAX_ORDER_INDEX {
        return Err(format!("order index {value} too high"));
    }
    Ok(())
}

/// Client order index (non-zero values must be in `[MinClientOrderIndex, MaxClientOrderIndex]`).
pub fn client_order_index(value: i64) -> Result<(), String> {
    if value == NIL_CLIENT_ORDER_INDEX {
        return Ok(());
    }
    in_range_i64(
        "client order index",
        value,
        MIN_CLIENT_ORDER_INDEX,
        MAX_CLIENT_ORDER_INDEX,
    )
}

/// Order base amount (may be nil only when reduce-only).
pub fn base_amount(value: i64, reduce_only: bool) -> Result<(), String> {
    if !reduce_only && value == NIL_ORDER_BASE_AMOUNT {
        return Err("base amount too low: 0 only allowed for reduce-only".to_string());
    }
    if value != NIL_ORDER_BASE_AMOUNT {
        in_range_i64(
            "base amount",
            value,
            MIN_ORDER_BASE_AMOUNT,
            MAX_ORDER_BASE_AMOUNT,
        )?;
    }
    Ok(())
}

/// Limit/market price.
pub fn price(value: u32) -> Result<(), String> {
    in_range_u64(
        "price",
        value as u64,
        MIN_ORDER_PRICE as u64,
        MAX_ORDER_PRICE as u64,
    )
}

/// Trigger price (may be nil).
pub fn trigger_price(value: u32) -> Result<(), String> {
    if value == NIL_ORDER_TRIGGER_PRICE {
        return Ok(());
    }
    in_range_u64(
        "trigger price",
        value as u64,
        MIN_ORDER_TRIGGER_PRICE as u64,
        MAX_ORDER_TRIGGER_PRICE as u64,
    )
}

/// Order expiry (may be nil).
pub fn order_expiry(value: i64) -> Result<(), String> {
    if value == NIL_ORDER_EXPIRY {
        return Ok(());
    }
    in_range_i64("order expiry", value, MIN_ORDER_EXPIRY, MAX_ORDER_EXPIRY)
}

/// `IsAsk` must be 0 or 1.
pub fn is_ask(value: u8) -> Result<(), String> {
    if value != 0 && value != 1 {
        Err(format!("is_ask {value} must be 0 or 1"))
    } else {
        Ok(())
    }
}

/// `ReduceOnly` must be 0 or 1.
pub fn reduce_only(value: u8) -> Result<(), String> {
    if value != 0 && value != 1 {
        Err(format!("reduce_only {value} must be 0 or 1"))
    } else {
        Ok(())
    }
}

/// Reduce-only flag for an order: `0|1`, and never set on a spot market.
///
/// Go (`create_order.go`):
/// `(ReduceOnly != 0 && ReduceOnly != 1) || (isSpotMarket && ReduceOnly == 1)`.
pub fn reduce_only_order(market_index: i16, value: u8) -> Result<(), String> {
    reduce_only(value)?;
    if is_spot_market(market_index) && value == 1 {
        return Err(format!(
            "reduce_only 1 invalid on spot market {market_index}: reduce-only orders are perps-only"
        ));
    }
    Ok(())
}

/// Time-in-force must be IOC/GTT/PostOnly.
pub fn time_in_force(value: u8) -> Result<(), String> {
    match value {
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL
        | TIME_IN_FORCE_GOOD_TILL_TIME
        | TIME_IN_FORCE_POST_ONLY => Ok(()),
        _ => Err(format!("time_in_force {value} invalid")),
    }
}

/// Cross-field order rules that depend on `Type` — the `switch tx.Type` ladder
/// in `lighter-go/types/txtypes/create_order.go` `Validate()`.
///
/// The arms (and the checks inside each arm) are in the Go order, so the first
/// error reported here is the first error the sequencer would have reported.
/// Go's `default:` arm (unknown type) is the final arm of this match.
///
/// Callers run [`time_in_force`], [`reduce_only_order`] and [`order_expiry`]
/// first and [`trigger_price`] after, which is where Go places them relative to
/// this switch.
pub fn order_type_matrix(
    market_index: i16,
    order_type: u8,
    time_in_force: u8,
    trigger_price: u32,
    order_expiry: i64,
) -> Result<(), String> {
    let ioc = time_in_force == TIME_IN_FORCE_IMMEDIATE_OR_CANCEL;
    let gtt = time_in_force == TIME_IN_FORCE_GOOD_TILL_TIME;
    match order_type {
        ORDER_TYPE_MARKET => {
            if !ioc {
                return Err(format!(
                    "time in force {time_in_force} invalid for order type {order_type}: market orders must be immediate-or-cancel"
                ));
            }
            if order_expiry != NIL_ORDER_EXPIRY {
                return Err(format!(
                    "order expiry {order_expiry} invalid for order type {order_type}: market orders must use 0"
                ));
            }
            if trigger_price != NIL_ORDER_TRIGGER_PRICE {
                return Err(format!(
                    "trigger price {trigger_price} invalid for order type {order_type}: market orders must not set a trigger price"
                ));
            }
        }
        ORDER_TYPE_LIMIT => {
            if trigger_price != NIL_ORDER_TRIGGER_PRICE {
                return Err(format!(
                    "trigger price {trigger_price} invalid for order type {order_type}: limit orders must not set a trigger price"
                ));
            }
            if ioc && order_expiry != NIL_ORDER_EXPIRY {
                return Err(format!(
                    "order expiry {order_expiry} invalid for order type {order_type}: immediate-or-cancel orders must use 0"
                ));
            }
            if !ioc && order_expiry == NIL_ORDER_EXPIRY {
                return Err(format!(
                    "order expiry {order_expiry} invalid for order type {order_type}: good-till-time and post-only orders need a non-zero expiry"
                ));
            }
        }
        ORDER_TYPE_STOP_LOSS | ORDER_TYPE_TAKE_PROFIT => {
            if !is_perps_market(market_index) {
                return Err(format!(
                    "order type {order_type} invalid on spot market {market_index}: stop-loss and take-profit orders are perps-only"
                ));
            }
            if !ioc {
                return Err(format!(
                    "time in force {time_in_force} invalid for order type {order_type}: stop-loss and take-profit orders must be immediate-or-cancel"
                ));
            }
            if trigger_price == NIL_ORDER_TRIGGER_PRICE {
                return Err(format!(
                    "trigger price {trigger_price} invalid for order type {order_type}: stop-loss and take-profit orders need a non-zero trigger price"
                ));
            }
            if order_expiry == NIL_ORDER_EXPIRY {
                return Err(format!(
                    "order expiry {order_expiry} invalid for order type {order_type}: stop-loss and take-profit orders need a non-zero expiry"
                ));
            }
        }
        ORDER_TYPE_STOP_LOSS_LIMIT | ORDER_TYPE_TAKE_PROFIT_LIMIT => {
            if !is_perps_market(market_index) {
                return Err(format!(
                    "order type {order_type} invalid on spot market {market_index}: stop-loss-limit and take-profit-limit orders are perps-only"
                ));
            }
            if trigger_price == NIL_ORDER_TRIGGER_PRICE {
                return Err(format!(
                    "trigger price {trigger_price} invalid for order type {order_type}: stop-loss-limit and take-profit-limit orders need a non-zero trigger price"
                ));
            }
            if order_expiry == NIL_ORDER_EXPIRY {
                return Err(format!(
                    "order expiry {order_expiry} invalid for order type {order_type}: stop-loss-limit and take-profit-limit orders need a non-zero expiry"
                ));
            }
        }
        ORDER_TYPE_TWAP => {
            if !gtt {
                return Err(format!(
                    "time in force {time_in_force} invalid for order type {order_type}: TWAP orders must be good-till-time"
                ));
            }
            if trigger_price != NIL_ORDER_TRIGGER_PRICE {
                return Err(format!(
                    "trigger price {trigger_price} invalid for order type {order_type}: TWAP orders must not set a trigger price"
                ));
            }
            if order_expiry == NIL_ORDER_EXPIRY {
                return Err(format!(
                    "order expiry {order_expiry} invalid for order type {order_type}: TWAP orders need a non-zero expiry"
                ));
            }
        }
        other => return Err(format!("order type {other} invalid")),
    }
    Ok(())
}

/// Margin mode must be cross/isolated.
pub fn margin_mode(value: u8) -> Result<(), String> {
    match value {
        MARGIN_MODE_CROSS | MARGIN_MODE_ISOLATED => Ok(()),
        _ => Err(format!("margin mode {value} invalid")),
    }
}

/// Leverage multiple must survive the conversion to an initial margin fraction.
///
/// `imf = MARGIN_FRACTION_TICK / leverage` is an integer division, so `0` has no
/// image at all and anything above [`MAX_LEVERAGE`] truncates to `imf = 0` — a
/// transaction with no margin requirement. Both are rejected instead of clamped,
/// so a units mistake is loud: the old `from_leverage` mapped `leverage = 0` onto
/// `imf = 10_000` and signed it as 100x.
///
/// Deliberately **not** the venue's cap. Maximum leverage is per market (50x
/// observed live on BTC, different elsewhere) and the SDK does not fetch it, so a
/// hard ceiling here would reject markets that legitimately allow more.
pub fn leverage(value: u16) -> Result<(), String> {
    in_range_i64(
        "leverage",
        value as i64,
        MIN_LEVERAGE as i64,
        MAX_LEVERAGE as i64,
    )
}

/// Asset margin mode must be disabled/enabled.
pub fn asset_margin_mode(value: u8) -> Result<(), String> {
    match value {
        ACCOUNT_ASSET_MARGIN_DISABLED | ACCOUNT_ASSET_MARGIN_ENABLED => Ok(()),
        _ => Err(format!("asset margin mode {value} invalid")),
    }
}

/// Account trading mode must be classic/UTA.
pub fn account_trading_mode(value: u8) -> Result<(), String> {
    match value {
        ACCOUNT_TRADING_MODE_CLASSIC | ACCOUNT_TRADING_MODE_UTA => Ok(()),
        _ => Err(format!("account trading mode {value} invalid")),
    }
}

/// Route type must be perps/spot.
pub fn route_type(value: u8) -> Result<(), String> {
    match value {
        ASSET_ROUTE_TYPE_PERPS | ASSET_ROUTE_TYPE_SPOT => Ok(()),
        _ => Err(format!("route type {value} invalid")),
    }
}

/// Margin update direction must be remove/add.
pub fn margin_direction(value: u8) -> Result<(), String> {
    match value {
        MARGIN_DIRECTION_REMOVE | MARGIN_DIRECTION_ADD => Ok(()),
        _ => Err(format!("margin direction {value} invalid")),
    }
}

/// Grouped-order grouping type is known and the group has the child count that
/// type requires.
///
/// Go (`create_grouped_orders.go` `Validate()`) switches on `GroupingType` and
/// each arm starts with a size assertion — `ValidateOTO` and `ValidateOCO`
/// require exactly 2 orders, `ValidateOTOCO` requires exactly 3 — while the
/// `default` arm returns `ErrGroupingTypeInvalid`. So `GroupingType = 0` (the
/// zero value of an unset field) is refused too, and a wrong count is never
/// interpreted as a different grouping than the caller asked for.
pub fn grouping_type(grouping_type: u8, order_count: usize) -> Result<(), String> {
    let required = match grouping_type {
        GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER | GROUPING_TYPE_ONE_CANCELS_THE_OTHER => 2,
        GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER => 3,
        other => {
            return Err(format!(
                "grouping type {other} invalid: must be one-triggers-the-other ({GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER}), one-cancels-the-other ({GROUPING_TYPE_ONE_CANCELS_THE_OTHER}) or one-triggers-a-one-cancels-the-other ({GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER})"
            ))
        }
    };
    if order_count != required {
        return Err(format!(
            "grouped order count {order_count} invalid for grouping type {grouping_type}: must be exactly {required}"
        ));
    }
    Ok(())
}

/// Nonce must be `>= MinNonce`.
pub fn nonce(value: i64) -> Result<(), String> {
    in_range_i64("nonce", value, MIN_NONCE, i64::MAX)
}

/// `ExpiredAt` must be in `[0, MaxTimestamp]`.
pub fn expired_at(value: i64) -> Result<(), String> {
    in_range_i64("expired_at", value, 0, MAX_TIMESTAMP)
}

/// Fee tick bounded operator fee `[0, FeeTick]`.
pub fn operator_fee(value: i64) -> Result<(), String> {
    in_range_i64("operator fee", value, 0, FEE_TICK)
}

/// Min operator share rate `[0, ShareTick]`.
pub fn min_operator_share_rate(value: u16) -> Result<(), String> {
    in_range_i64("min operator share rate", value as i64, 0, SHARE_TICK)
}

/// Pool index must be a sub-account range.
pub fn pool_index(value: i64) -> Result<(), String> {
    in_range_i64(
        "pool index",
        value,
        MIN_SUB_ACCOUNT_INDEX,
        MAX_ACCOUNT_INDEX,
    )
}

/// Initial total shares range.
pub fn initial_total_shares(value: i64) -> Result<(), String> {
    if value <= 0 {
        return Err("initial total shares too low".to_string());
    }
    in_range_i64("initial total shares", value, 1, MAX_INITIAL_TOTAL_SHARES)
}

/// Share amount for mint/burn/stake/unstake.
pub fn share_amount(value: i64, lo: i64, hi: i64) -> Result<(), String> {
    in_range_i64("share amount", value, lo, hi)
}

/// Transfer amount `> 0` and `<= MaxTransferAmount`.
pub fn transfer_amount(value: i64) -> Result<(), String> {
    in_range_i64("amount", value, MIN_TRANSFER_AMOUNT, MAX_TRANSFER_AMOUNT)
}

/// Withdrawal amount `> 0`.
pub fn withdrawal_amount(value: u64) -> Result<(), String> {
    in_range_u64(
        "amount",
        value,
        MIN_WITHDRAWAL_AMOUNT,
        MAX_WITHDRAWAL_AMOUNT,
    )
}

/// USDC amount (non-zero, <= MaxTransferAmount) used by margin updates.
pub fn usdc_amount(value: i64) -> Result<(), String> {
    if value == 0 {
        return Err("usdc amount too low: must be non-zero".to_string());
    }
    in_range_i64("usdc amount", value, i64::MIN, MAX_TRANSFER_AMOUNT)
}

/// Public-key bytes must be the canonical 40-byte ECgFp5 encoding.
pub fn pub_key_len(len: usize) -> Result<(), String> {
    if len != 40 {
        Err(format!(
            "public key length {len} invalid: expected 40 bytes"
        ))
    } else {
        Ok(())
    }
}
