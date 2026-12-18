//! Offline tests for the cross-field create-order rules.
//!
//! Ports the `switch tx.Type` ladder from
//! `lighter-go/types/txtypes/create_order.go` `Validate()` and pins it here:
//! every rule gets a valid case and at least one invalid case, the invalid cases
//! assert the message names the offending concept, and the boundary values of
//! the expiry range are covered. No network, no credentials.
//!
//! The goal is *fail loudly and locally* on orders the sequencer would reject —
//! so the valid cases matter as much as the invalid ones: an over-strict check
//! would break ordinary trading, which is the failure mode that would hurt most.

use api_client::tx::constants::{
    CANCEL_ALL_ABORT_SCHEDULED, CANCEL_ALL_IMMEDIATE, CANCEL_ALL_SCHEDULED,
    GROUPING_TYPE_ONE_CANCELS_THE_OTHER, GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER,
    GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER, MARGIN_FRACTION_TICK, MARGIN_MODE_CROSS,
    MARGIN_MODE_ISOLATED, MAX_ORDER_EXPIRY, MAX_ORDER_INDEX, MIN_ORDER_EXPIRY, MIN_ORDER_INDEX,
    NIL_MARKET_INDEX, NIL_ORDER_EXPIRY, ORDER_TYPE_LIMIT, ORDER_TYPE_MARKET, ORDER_TYPE_STOP_LOSS,
    ORDER_TYPE_STOP_LOSS_LIMIT, ORDER_TYPE_TAKE_PROFIT, ORDER_TYPE_TAKE_PROFIT_LIMIT,
    ORDER_TYPE_TWAP, TIME_IN_FORCE_GOOD_TILL_TIME, TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
    TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{
    CancelAllOrdersTx, CancelOrderTx, CreateGroupedOrdersTx, CreateOrderTx, GroupedOrder,
    ModifyOrderTx, TxInfo, UpdateLeverageTx,
};

/// Market 0 is perps (`MinPerpsMarketIndex..=MaxPerpsMarketIndex`).
const PERPS_MARKET: i16 = 0;
/// Market 2048 is the first spot market (`MinSpotMarketIndex`).
const SPOT_MARKET: i16 = 2048;
/// A plausible "in one hour" order expiry (ms since epoch).
const FUTURE_EXPIRY: i64 = 1_700_000_000_000;

/// A valid perps limit order, so each test only has to state what it changes.
fn perps_limit(tif: u8, expiry: i64) -> CreateOrderTx {
    CreateOrderTx::new(
        PERPS_MARKET,
        1,     // client order index
        10,    // base amount
        100,   // price
        false, // buy
        ORDER_TYPE_LIMIT,
        tif,
        false, // not reduce-only
        0,     // no trigger price
        expiry,
    )
}

/// An order on an explicit market/type, otherwise minimal and valid.
fn order(
    market: i16,
    order_type: u8,
    tif: u8,
    reduce_only: bool,
    trigger: u32,
    expiry: i64,
) -> CreateOrderTx {
    CreateOrderTx::new(
        market,
        1,
        10,
        100,
        false,
        order_type,
        tif,
        reduce_only,
        trigger,
        expiry,
    )
}

// ─────────────────────────────────────────────────────────────────────────
// Valid orders must keep validating — the fix must not over-reject.
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn valid_gtt_limit_order_with_future_expiry() {
    let tx = perps_limit(TIME_IN_FORCE_GOOD_TILL_TIME, FUTURE_EXPIRY);
    assert!(
        tx.validate().is_ok(),
        "GTT limit + future expiry must be valid: {:?}",
        tx.validate()
    );
}

#[test]
fn valid_market_ioc_order_with_nil_expiry() {
    let tx = order(
        PERPS_MARKET,
        ORDER_TYPE_MARKET,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        false,
        0,
        NIL_ORDER_EXPIRY,
    );
    assert!(
        tx.validate().is_ok(),
        "market IOC + nil expiry must be valid: {:?}",
        tx.validate()
    );
}

#[test]
fn valid_ioc_limit_order_with_nil_expiry() {
    // A limit order that is IOC is required to have expiry 0, so the examples
    // that leave `order_expiry: 0` on an IOC order are correct as written.
    let tx = perps_limit(TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, NIL_ORDER_EXPIRY);
    assert!(
        tx.validate().is_ok(),
        "IOC limit + nil expiry must be valid: {:?}",
        tx.validate()
    );
}

#[test]
fn valid_post_only_limit_order_with_expiry() {
    let tx = perps_limit(TIME_IN_FORCE_POST_ONLY, FUTURE_EXPIRY);
    assert!(
        tx.validate().is_ok(),
        "post-only limit + expiry must be valid: {:?}",
        tx.validate()
    );
}

#[test]
fn valid_stop_loss_and_take_profit_and_limits_on_perps() {
    for order_type in [
        ORDER_TYPE_STOP_LOSS,
        ORDER_TYPE_TAKE_PROFIT,
        ORDER_TYPE_STOP_LOSS_LIMIT,
        ORDER_TYPE_TAKE_PROFIT_LIMIT,
    ] {
        let tx = order(
            PERPS_MARKET,
            order_type,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            true,
            500_000,
            FUTURE_EXPIRY,
        );
        assert!(
            tx.validate().is_ok(),
            "perps stop/take-profit order (type {order_type}) must be valid: {:?}",
            tx.validate()
        );
    }
}

#[test]
fn valid_twap_order() {
    let tx = order(
        PERPS_MARKET,
        ORDER_TYPE_TWAP,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        FUTURE_EXPIRY,
    );
    assert!(
        tx.validate().is_ok(),
        "TWAP GTT + expiry must be valid: {:?}",
        tx.validate()
    );
}

#[test]
fn valid_post_only_and_gtt_limits_are_not_rejected() {
    // Guard against a regression where the newest rule (non-IOC needs an
    // expiry) leaks onto market orders or vice versa.
    for tif in [
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        TIME_IN_FORCE_POST_ONLY,
    ] {
        let expiry = if tif == TIME_IN_FORCE_IMMEDIATE_OR_CANCEL {
            NIL_ORDER_EXPIRY
        } else {
            FUTURE_EXPIRY
        };
        let tx = perps_limit(tif, expiry);
        assert!(
            tx.validate().is_ok(),
            "limit tif {tif} expiry {expiry} must be valid"
        );
    }
}

#[test]
fn valid_spot_limit_orders_are_not_rejected() {
    // Spot markets only lose the perps-only shapes (reduce-only, trigger
    // orders); ordinary IOC/GTT limits must keep working there.
    let ioc = order(
        SPOT_MARKET,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        false,
        0,
        NIL_ORDER_EXPIRY,
    );
    assert!(
        ioc.validate().is_ok(),
        "spot IOC limit must be valid: {:?}",
        ioc.validate()
    );

    let gtt = perps_limit(TIME_IN_FORCE_GOOD_TILL_TIME, FUTURE_EXPIRY);
    let mut gtt = gtt;
    gtt.market_index = SPOT_MARKET;
    assert!(
        gtt.validate().is_ok(),
        "spot GTT limit must be valid: {:?}",
        gtt.validate()
    );

    let market = order(
        SPOT_MARKET,
        ORDER_TYPE_MARKET,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        false,
        0,
        NIL_ORDER_EXPIRY,
    );
    assert!(
        market.validate().is_ok(),
        "spot market IOC must be valid: {:?}",
        market.validate()
    );
}

// ─────────────────────────────────────────────────────────────────────────
// The matrix — one row per rule, each asserting the message names the concept.
// ─────────────────────────────────────────────────────────────────────────

struct Case {
    label: &'static str,
    tx: CreateOrderTx,
    expected: &'static str,
}

fn cases() -> Vec<Case> {
    let spot_limit = |tif: u8, reduce_only: bool, trigger: u32, expiry: i64| {
        order(
            SPOT_MARKET,
            ORDER_TYPE_LIMIT,
            tif,
            reduce_only,
            trigger,
            expiry,
        )
    };
    vec![
        // TimeInForce must be IOC / GTT / PostOnly.
        Case {
            label: "time in force 3 is not a known tif",
            tx: perps_limit(3, FUTURE_EXPIRY),
            expected: "time_in_force",
        },
        // ReduceOnly must be 0 or 1 ...
        Case {
            label: "reduce_only 2",
            tx: {
                // The constructor takes a bool, so poke the raw flag: the
                // wire value is a u8 and 2 must be rejected.
                let mut tx = order(
                    PERPS_MARKET,
                    ORDER_TYPE_LIMIT,
                    TIME_IN_FORCE_GOOD_TILL_TIME,
                    true,
                    0,
                    FUTURE_EXPIRY,
                );
                tx.reduce_only = 2;
                tx
            },
            expected: "reduce_only",
        },
        // ... and must be 0 on a spot market.
        Case {
            label: "reduce_only on a spot market",
            tx: spot_limit(TIME_IN_FORCE_GOOD_TILL_TIME, true, 0, FUTURE_EXPIRY),
            expected: "reduce_only",
        },
        // OrderExpiry must be within range or exactly nil.
        Case {
            label: "order expiry below MinOrderExpiry",
            tx: perps_limit(TIME_IN_FORCE_GOOD_TILL_TIME, -1),
            expected: "order expiry",
        },
        // MarketOrder: IOC, expiry 0, trigger 0.
        Case {
            label: "market order with good-till-time",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_MARKET,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "time in force",
        },
        Case {
            label: "market order with a non-zero expiry",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_MARKET,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "order expiry",
        },
        Case {
            label: "market order with a trigger price",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_MARKET,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                NIL_ORDER_EXPIRY,
            ),
            expected: "trigger price",
        },
        // LimitOrder: trigger 0; IOC ⇔ expiry 0.
        Case {
            label: "limit order with a trigger price",
            tx: perps_limit_with_trigger(500_000),
            expected: "trigger price",
        },
        Case {
            label: "IOC limit order with a non-zero expiry",
            tx: perps_limit(TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, FUTURE_EXPIRY),
            expected: "order expiry",
        },
        Case {
            label: "GTT limit order with nil expiry",
            tx: perps_limit(TIME_IN_FORCE_GOOD_TILL_TIME, NIL_ORDER_EXPIRY),
            expected: "order expiry",
        },
        Case {
            label: "post-only limit order with nil expiry",
            tx: perps_limit(TIME_IN_FORCE_POST_ONLY, NIL_ORDER_EXPIRY),
            expected: "order expiry",
        },
        // StopLoss / TakeProfit: perps only, IOC, trigger non-zero, expiry non-zero.
        Case {
            label: "stop-loss on a spot market",
            tx: order(
                SPOT_MARKET,
                ORDER_TYPE_STOP_LOSS,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                FUTURE_EXPIRY,
            ),
            expected: "order type",
        },
        Case {
            label: "take-profit on a spot market",
            tx: order(
                SPOT_MARKET,
                ORDER_TYPE_TAKE_PROFIT,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                FUTURE_EXPIRY,
            ),
            expected: "order type",
        },
        Case {
            label: "stop-loss with good-till-time",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_STOP_LOSS,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                500_000,
                FUTURE_EXPIRY,
            ),
            expected: "time in force",
        },
        Case {
            label: "stop-loss without a trigger price",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_STOP_LOSS,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "trigger price",
        },
        Case {
            label: "stop-loss with nil expiry",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_STOP_LOSS,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                NIL_ORDER_EXPIRY,
            ),
            expected: "order expiry",
        },
        // StopLossLimit / TakeProfitLimit: perps only, trigger non-zero, expiry non-zero.
        Case {
            label: "stop-loss-limit on a spot market",
            tx: order(
                SPOT_MARKET,
                ORDER_TYPE_STOP_LOSS_LIMIT,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                FUTURE_EXPIRY,
            ),
            expected: "order type",
        },
        Case {
            label: "take-profit-limit on a spot market",
            tx: order(
                SPOT_MARKET,
                ORDER_TYPE_TAKE_PROFIT_LIMIT,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                FUTURE_EXPIRY,
            ),
            expected: "order type",
        },
        Case {
            label: "stop-loss-limit without a trigger price",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_STOP_LOSS_LIMIT,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "trigger price",
        },
        Case {
            label: "take-profit-limit with nil expiry",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_TAKE_PROFIT_LIMIT,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                500_000,
                NIL_ORDER_EXPIRY,
            ),
            expected: "order expiry",
        },
        // TWAP: GTT, trigger 0, expiry non-zero.
        Case {
            label: "TWAP with immediate-or-cancel",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_TWAP,
                TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "time in force",
        },
        Case {
            label: "TWAP with a trigger price",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_TWAP,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                500_000,
                FUTURE_EXPIRY,
            ),
            expected: "trigger price",
        },
        Case {
            label: "TWAP with nil expiry",
            tx: order(
                PERPS_MARKET,
                ORDER_TYPE_TWAP,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                0,
                NIL_ORDER_EXPIRY,
            ),
            expected: "order expiry",
        },
        // Unknown types.
        Case {
            label: "order type 7 (past the last known type)",
            tx: order(
                PERPS_MARKET,
                7,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "order type",
        },
        Case {
            label: "order type 200",
            tx: order(
                PERPS_MARKET,
                200,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                0,
                FUTURE_EXPIRY,
            ),
            expected: "order type",
        },
    ]
}

fn perps_limit_with_trigger(trigger: u32) -> CreateOrderTx {
    order(
        PERPS_MARKET,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        trigger,
        FUTURE_EXPIRY,
    )
}

#[test]
fn matrix_rejects_every_invalid_combination_with_a_named_reason() {
    let all = cases();
    assert!(
        all.len() >= 24,
        "expected the full matrix, got {} cases",
        all.len()
    );
    for case in all {
        let err = case
            .tx
            .validate()
            .expect_err(&format!("case must fail: {}", case.label));
        assert!(
            err.contains(case.expected),
            "case {:?}: message {:?} does not mention {:?}",
            case.label,
            err,
            case.expected
        );
    }
}

#[test]
fn first_failure_matches_the_go_order() {
    // Go checks TimeInForce before the type switch, so a market order that is
    // both GTT *and* carries an expiry reports the TIF problem first.
    let tx = order(
        PERPS_MARKET,
        ORDER_TYPE_MARKET,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        FUTURE_EXPIRY,
    );
    let err = tx.validate().unwrap_err();
    assert!(err.contains("time in force"), "err was: {err}");

    // Go runs the type switch before the trigger-price range check, so a limit
    // order with a non-zero trigger reports the type rule, not the range.
    let err = perps_limit_with_trigger(1).validate().unwrap_err();
    assert!(err.contains("trigger price"), "err was: {err}");
    assert!(err.contains("must not set"), "err was: {err}");
}

#[test]
fn spot_market_message_mentions_the_market_kind() {
    let tx = order(
        SPOT_MARKET,
        ORDER_TYPE_STOP_LOSS,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        false,
        500_000,
        FUTURE_EXPIRY,
    );
    let err = tx.validate().unwrap_err();
    assert!(err.contains("spot market"), "err was: {err}");
    assert!(err.contains("perps-only"), "err was: {err}");
}

// ─────────────────────────────────────────────────────────────────────────
// Expiry boundaries: exactly nil, exactly Min, exactly Max, and past each end.
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn order_expiry_boundaries() {
    // Exactly nil (0) is accepted by the range check; the type matrix decides
    // whether it is legal for the order in question.
    assert!(api_client::tx::validation::order_expiry(NIL_ORDER_EXPIRY).is_ok());

    // Exactly MinOrderExpiry and exactly MaxOrderExpiry are in range.
    assert!(api_client::tx::validation::order_expiry(MIN_ORDER_EXPIRY).is_ok());
    assert!(api_client::tx::validation::order_expiry(MAX_ORDER_EXPIRY).is_ok());

    // One below the minimum (0 is nil, -1 is out of range) and the far end.
    assert!(api_client::tx::validation::order_expiry(-1).is_err());
    assert!(api_client::tx::validation::order_expiry(i64::MIN).is_err());
    // There is no representable value above MaxOrderExpiry (i64::MAX), so the
    // upper boundary is exercised by the exact-Max case above.

    // A GTT limit order accepts the exact boundaries end to end.
    for expiry in [MIN_ORDER_EXPIRY, MAX_ORDER_EXPIRY] {
        let tx = perps_limit(TIME_IN_FORCE_GOOD_TILL_TIME, expiry);
        assert!(
            tx.validate().is_ok(),
            "expiry {expiry} must be valid: {:?}",
            tx.validate()
        );
    }
    // ... and rejects one below the minimum.
    let err = perps_limit(TIME_IN_FORCE_GOOD_TILL_TIME, -1)
        .validate()
        .unwrap_err();
    assert!(err.contains("order expiry"), "err was: {err}");
}

// ─────────────────────────────────────────────────────────────────────────
// Grouped orders use the same per-order rules.
// ─────────────────────────────────────────────────────────────────────────

fn grouped(orders: Vec<GroupedOrder>) -> CreateGroupedOrdersTx {
    CreateGroupedOrdersTx::new(2 /* OCO */, orders)
}

#[test]
fn grouped_orders_enforce_the_same_matrix() {
    // A GTT limit parent with nil expiry is exactly the shape the old range-only
    // checks let through.
    let bad = grouped(vec![
        GroupedOrder::new(
            0,
            1,
            10,
            100,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            0,
        ),
        GroupedOrder::new(
            0,
            2,
            10,
            100,
            false,
            ORDER_TYPE_STOP_LOSS,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            true,
            500_000,
            FUTURE_EXPIRY,
        ),
    ]);
    let err = bad.validate().unwrap_err();
    assert!(err.contains("order expiry"), "err was: {err}");

    // A stop-loss child without a trigger price.
    let bad = grouped(vec![
        GroupedOrder::new(
            0,
            1,
            10,
            100,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            FUTURE_EXPIRY,
        ),
        GroupedOrder::new(
            0,
            2,
            10,
            100,
            false,
            ORDER_TYPE_STOP_LOSS,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            true,
            0,
            FUTURE_EXPIRY,
        ),
    ]);
    let err = bad.validate().unwrap_err();
    assert!(err.contains("trigger price"), "err was: {err}");

    // ... and a well-formed OCO pair still validates.
    let good = grouped(vec![
        GroupedOrder::new(
            0,
            1,
            10,
            100,
            false,
            ORDER_TYPE_STOP_LOSS,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            true,
            500_000,
            FUTURE_EXPIRY,
        ),
        GroupedOrder::new(
            0,
            2,
            10,
            100,
            false,
            ORDER_TYPE_TAKE_PROFIT,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            true,
            700_000,
            FUTURE_EXPIRY,
        ),
    ]);
    assert!(
        good.validate().is_ok(),
        "valid OCO group must pass: {:?}",
        good.validate()
    );
}

// ── Live-market regression: ids outside Go's stale ranges ────────────────────
//
// Mainnet lists 253 markets, all `market_type: "perp"`, ids up to 14796. Go's constants
// (`MinPerpsMarketIndex` 0 … `MaxPerpsMarketIndex` 254, `MinSpotMarketIndex` 2048 …
// `MaxSpotMarketIndex` 4094) would reject most of them, and this port inherited that until a live
// check caught it. `SOXS` (14073) and `ANT` (10902) are `status: active`; binary-options markets sit
// at 1001. These tests exist so the ranges can never quietly come back.

#[test]
fn live_perp_market_ids_outside_go_ranges_are_accepted() {
    for market in [1001, 4096, 10902, 14073, 14792, 14796] {
        let tx = order(
            market,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            FUTURE_EXPIRY,
        );
        assert!(
            tx.validate().is_ok(),
            "live market {market} must be orderable, got {:?}",
            tx.validate()
        );
        assert!(
            api_client::tx::validation::is_perps_market(market),
            "market {market} is a perps market on the exchange"
        );
        assert!(
            !api_client::tx::validation::is_spot_market(market),
            "market {market} must not be classified as spot"
        );
    }
}

#[test]
fn negative_market_index_is_still_rejected() {
    let tx = order(
        -1,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        FUTURE_EXPIRY,
    );
    let err = tx.validate().unwrap_err();
    assert!(err.contains("market index"), "err was: {err}");
}

#[test]
fn spot_market_still_refuses_perps_only_transactions() {
    // The spot range itself is unchanged, so the perps-only guard keeps working.
    let err = api_client::tx::validation::perps_market_index(SPOT_MARKET).unwrap_err();
    assert!(err.contains("perps-only"), "err was: {err}");
    assert!(api_client::tx::validation::perps_market_index(14073).is_ok());
}

#[test]
fn stop_loss_is_allowed_on_a_live_market_above_the_old_range() {
    // The order-type matrix gates SL/TP on "is this perps?` — with the stale ranges, a real market
    // like 14073 was classified as neither and SL/TP was rejected on it.
    let tx = order(
        14073,
        ORDER_TYPE_STOP_LOSS,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        true,
        500_000,
        FUTURE_EXPIRY,
    );
    assert!(tx.validate().is_ok(), "SL on 14073: {:?}", tx.validate());
}

// ─────────────────────────────────────────────────────────────────────────
// UpdateLeverage: leverage is rejected, never clamped
// ─────────────────────────────────────────────────────────────────────────
//
// `from_leverage` used to compute `imf = 10_000 / leverage.max(1)`, so "leverage 0" was not
// an invalid argument at all — it silently became `imf = 10_000`, i.e. 100x. That is exactly
// the failure mode the crate rejects elsewhere (fee units throw rather than clamp), so the
// zero is now a local refusal that names the range.

#[test]
fn leverage_zero_is_rejected_not_clamped_to_the_maximum() {
    let tx = UpdateLeverageTx::from_leverage(PERPS_MARKET, 0, MARGIN_MODE_CROSS);
    // The regression itself: 0 must not turn into `imf = 10_000`.
    assert_ne!(
        tx.initial_margin_fraction, MARGIN_FRACTION_TICK as u16,
        "leverage 0 must not be converted into imf {MARGIN_FRACTION_TICK} (100x)"
    );
    let err = tx.validate().unwrap_err();
    assert!(
        err.contains("leverage must be in [1, 10000]"),
        "err was: {err}"
    );

    // The checked constructor refuses it against the leverage field, before a tx exists.
    let err = UpdateLeverageTx::try_from_leverage(PERPS_MARKET, 0, MARGIN_MODE_CROSS).unwrap_err();
    assert!(
        err.contains("leverage 0 out of range [1, 10000]"),
        "err was: {err}"
    );
}

#[test]
fn legitimate_leverage_still_converts_and_validates() {
    for (leverage, imf) in [(1u16, 10_000u16), (20, 500), (50, 200), (100, 100)] {
        let tx = UpdateLeverageTx::try_from_leverage(PERPS_MARKET, leverage, MARGIN_MODE_CROSS)
            .unwrap_or_else(|e| panic!("leverage {leverage} must be accepted: {e}"));
        assert_eq!(tx.initial_margin_fraction, imf, "leverage {leverage}");
        assert!(
            tx.validate().is_ok(),
            "leverage {leverage} must validate: {:?}",
            tx.validate()
        );
    }
    // Above the representable tick the IMF would truncate to 0, so it is refused for the same
    // reason as 0 — with the same leverage-named range.
    let err =
        UpdateLeverageTx::try_from_leverage(PERPS_MARKET, 10_001, MARGIN_MODE_CROSS).unwrap_err();
    assert!(
        err.contains("leverage 10001 out of range [1, 10000]"),
        "err was: {err}"
    );
    // An explicit IMF is untouched: `new` is the raw-tick path.
    assert!(
        UpdateLeverageTx::new(PERPS_MARKET, 200, MARGIN_MODE_ISOLATED)
            .validate()
            .is_ok()
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Negative indices must fail validation, not panic in the hash
// ─────────────────────────────────────────────────────────────────────────
//
// Market indices are `i16` and hashed with `from_canonical_u64(index as u64)`. `-1` becomes
// `u64::MAX`, which trips the field's `debug_assert` (a panic while signing) and, in release,
// silently reduces to a different field element. `UpdateLeverageTx` only rejected
// `market_index == 255`, so `-1` passed every check up to the hash.

#[test]
fn negative_market_index_is_rejected_by_update_leverage() {
    let err = UpdateLeverageTx::new(-1, 200, MARGIN_MODE_CROSS)
        .validate()
        .unwrap_err();
    assert!(
        err.contains("market index -1 must not be negative"),
        "err was: {err}"
    );
    // The nil sentinel still gets its own message.
    let err = UpdateLeverageTx::new(NIL_MARKET_INDEX, 200, MARGIN_MODE_CROSS)
        .validate()
        .unwrap_err();
    assert!(err.contains("market index is nil"), "err was: {err}");
    // Spot markets stay out: leverage is perps-only.
    let err = UpdateLeverageTx::new(SPOT_MARKET, 200, MARGIN_MODE_CROSS)
        .validate()
        .unwrap_err();
    assert!(err.contains("perps-only"), "err was: {err}");
    // ... and a normal perps market is untouched.
    assert!(UpdateLeverageTx::new(PERPS_MARKET, 200, MARGIN_MODE_CROSS)
        .validate()
        .is_ok());
}

// ─────────────────────────────────────────────────────────────────────────
// Grouped orders: grouping type + the child count it requires
// ─────────────────────────────────────────────────────────────────────────
//
// Go (`create_grouped_orders.go`) dispatches on `GroupingType`; `ValidateOTO`/`ValidateOCO`
// assert `len(Orders) == 2`, `ValidateOTOCO` asserts `== 3`, and the `default` arm returns
// `ErrGroupingTypeInvalid` (so the zero value 0 is refused as well). None of that existed
// here: type 0 or 9 with any count up to 3 passed local validation.

/// A stop-loss child: perps, reduce-only, nil base amount, trigger + expiry set.
fn child(market: i16, client_order_index: i64, ask: bool) -> GroupedOrder {
    GroupedOrder::new(
        market,
        client_order_index,
        0, // nil base amount: sized from the parent
        100,
        ask,
        ORDER_TYPE_STOP_LOSS,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        true,
        500_000,
        FUTURE_EXPIRY,
    )
}

/// A limit parent: GTT needs an expiry, so give it one.
fn parent(market: i16, client_order_index: i64) -> GroupedOrder {
    GroupedOrder::new(
        market,
        client_order_index,
        10,
        100,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        FUTURE_EXPIRY,
    )
}

#[test]
fn unknown_grouping_type_is_rejected() {
    for grouping_type in [0u8, 4, 9, u8::MAX] {
        let tx = CreateGroupedOrdersTx::new(
            grouping_type,
            vec![parent(PERPS_MARKET, 1), child(PERPS_MARKET, 2, true)],
        );
        let err = tx.validate().unwrap_err();
        assert!(
            err.contains(&format!("grouping type {grouping_type} invalid")),
            "type {grouping_type}: err was: {err}"
        );
    }
}

#[test]
fn child_count_must_match_the_grouping_type() {
    // OTO (1) and OCO (2) take exactly two orders.
    for grouping_type in [
        GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
        GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
    ] {
        let one = CreateGroupedOrdersTx::new(grouping_type, vec![parent(PERPS_MARKET, 1)]);
        let err = one.validate().unwrap_err();
        assert!(
            err.contains(&format!(
                "grouped order count 1 invalid for grouping type {grouping_type}"
            )),
            "type {grouping_type} with 1 order: err was: {err}"
        );

        let three = CreateGroupedOrdersTx::new(
            grouping_type,
            vec![
                parent(PERPS_MARKET, 1),
                child(PERPS_MARKET, 2, true),
                child(PERPS_MARKET, 3, true),
            ],
        );
        let err = three.validate().unwrap_err();
        assert!(
            err.contains(&format!(
                "grouped order count 3 invalid for grouping type {grouping_type}"
            )),
            "type {grouping_type} with 3 orders: err was: {err}"
        );
    }

    // OTOCO (3) takes exactly three — two is the shape that would otherwise be read as an
    // OCO-style pair.
    let two = CreateGroupedOrdersTx::new(
        GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER,
        vec![parent(PERPS_MARKET, 1), child(PERPS_MARKET, 2, true)],
    );
    let err = two.validate().unwrap_err();
    assert!(
        err.contains("grouped order count 2 invalid for grouping type 3"),
        "err was: {err}"
    );
}

#[test]
fn well_formed_groups_of_every_type_still_validate() {
    let oco = CreateGroupedOrdersTx::new(
        GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
        vec![child(PERPS_MARKET, 1, true), child(PERPS_MARKET, 2, true)],
    );
    assert!(oco.validate().is_ok(), "OCO: {:?}", oco.validate());

    let oto = CreateGroupedOrdersTx::new(
        GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
        vec![parent(PERPS_MARKET, 1), child(PERPS_MARKET, 2, true)],
    );
    assert!(oto.validate().is_ok(), "OTO: {:?}", oto.validate());

    let otoco = CreateGroupedOrdersTx::new(
        GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER,
        vec![
            parent(PERPS_MARKET, 1),
            child(PERPS_MARKET, 2, true),
            child(PERPS_MARKET, 3, true),
        ],
    );
    assert!(otoco.validate().is_ok(), "OTOCO: {:?}", otoco.validate());
}

// ─────────────────────────────────────────────────────────────────────────
// cancel_all: scheduled needs a real timestamp
// ─────────────────────────────────────────────────────────────────────────
//
// `CANCEL_ALL_SCHEDULED` delegated to `order_expiry`, which treats 0 as nil and returns Ok, so
// a scheduled cancel-all at time 0 was signed and transmitted. Go
// (`cancel_all_orders.go`) requires `MinOrderExpiry <= Time <= MaxOrderExpiry` for the
// scheduled variant — a real future timestamp.

#[test]
fn scheduled_cancel_all_with_zero_time_is_rejected() {
    let err = CancelAllOrdersTx::new(CANCEL_ALL_SCHEDULED, 0)
        .validate()
        .unwrap_err();
    assert!(
        err.contains("cancel-all time must be non-zero for scheduled"),
        "err was: {err}"
    );
    // Negative timestamps are still caught by the range check.
    let err = CancelAllOrdersTx::new(CANCEL_ALL_SCHEDULED, -1)
        .validate()
        .unwrap_err();
    assert!(err.contains("cancel-all time"), "err was: {err}");
}

#[test]
fn cancel_all_variants_keep_their_time_rules() {
    // Scheduled with a real timestamp is the whole point of the variant.
    assert!(CancelAllOrdersTx::new(CANCEL_ALL_SCHEDULED, FUTURE_EXPIRY)
        .validate()
        .is_ok());
    assert!(
        CancelAllOrdersTx::new(CANCEL_ALL_SCHEDULED, MIN_ORDER_EXPIRY)
            .validate()
            .is_ok()
    );
    // Immediate and abort-scheduled require the nil time, unchanged.
    assert!(
        CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY)
            .validate()
            .is_ok()
    );
    assert!(CancelAllOrdersTx::new(CANCEL_ALL_ABORT_SCHEDULED, 0)
        .validate()
        .is_ok());
    // An immediate cancel-all must not carry a time — it stays nil-only.
    let err = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, FUTURE_EXPIRY)
        .validate()
        .unwrap_err();
    assert!(err.contains("must be nil for immediate"), "err was: {err}");
}

// ─────────────────────────────────────────────────────────────────────────
// server order index: the floor `1 << 48` is not a range to be permissive about
// ─────────────────────────────────────────────────────────────────────────
//
// `Index` on `CancelOrderTx` (tx 15) and `ModifyOrderTx` (tx 17) is the id the **venue** assigned.
// It is not the caller's `client_order_index`, and the two ranges are disjoint:
// `client_order_index` is `1 ..= MAX_CLIENT_ORDER_INDEX` (`2^48 - 1`) and `MIN_ORDER_INDEX` is
// `MAX_CLIENT_ORDER_INDEX + 1`, i.e. `1 << 48`. Go's rule is
// `Index < MinClientOrderIndex && Index < MinOrderIndex` with `MinClientOrderIndex == 1`, so it
// only rejects 0 and negatives and lets every client-index value through — live, that meant
// `modify_order(.., 200)` passed local validation, was signed, sent, and answered "not found" by
// the venue. 200 was a client order index in a server index slot.

/// The placeholder an example used, and the value a bot naturally reaches for: the id it chose
/// itself. It must be refused locally, and the message has to say *why*, or the author will
/// "fix" it by trying 201.
#[test]
fn a_client_order_index_in_a_server_index_slot_is_refused_locally() {
    let err = CancelOrderTx::new(PERPS_MARKET, 200)
        .validate()
        .unwrap_err();
    assert!(
        err.contains("below the server order-index floor (1 << 48)"),
        "the floor must be named: {err}"
    );
    assert!(
        err.contains("200 looks like a client_order_index"),
        "the confusion must be named: {err}"
    );
    assert!(
        err.contains("order_index 200"),
        "the offending value must be named: {err}"
    );

    // `ModifyOrderTx` takes the same field and had the same hole.
    let err = ModifyOrderTx::new(PERPS_MARKET, 200, 10, 100, 0)
        .validate()
        .unwrap_err();
    assert!(
        err.contains("below the server order-index floor (1 << 48)"),
        "modify must refuse it too: {err}"
    );

    // One below the floor also looks like a client index: the top of that range.
    let err = CancelOrderTx::new(PERPS_MARKET, MIN_ORDER_INDEX - 1)
        .validate()
        .unwrap_err();
    assert!(
        err.contains("looks like a client_order_index"),
        "the boundary must be refused: {err}"
    );
}

/// The permissive direction matters more than the rejection: a real venue order id — a number
/// around `2^48` — has to keep working, or every cancel and modify in production fails locally.
#[test]
fn real_server_order_indexes_still_validate() {
    for index in [MIN_ORDER_INDEX, MIN_ORDER_INDEX + 1, 844_420_424_442_085] {
        assert!(
            CancelOrderTx::new(PERPS_MARKET, index).validate().is_ok(),
            "cancel must accept the venue's own id {index}: {:?}",
            CancelOrderTx::new(PERPS_MARKET, index).validate()
        );
        assert!(
            ModifyOrderTx::new(PERPS_MARKET, index, 10, 100, 0)
                .validate()
                .is_ok(),
            "modify must accept the venue's own id {index}: {:?}",
            ModifyOrderTx::new(PERPS_MARKET, index, 10, 100, 0).validate()
        );
    }
    // The top of the server range is still valid; one past it is not.
    assert!(CancelOrderTx::new(PERPS_MARKET, MAX_ORDER_INDEX)
        .validate()
        .is_ok());
    let err = CancelOrderTx::new(PERPS_MARKET, MAX_ORDER_INDEX + 1)
        .validate()
        .unwrap_err();
    assert!(err.contains("too high"), "err was: {err}");
}

/// Nil stays refused, as it already was — the pre-existing rule rejects 0 (`too low`) and Go
/// rejects it too. Accepting it here would invent permissiveness the venue does not have: `Index`
/// is a field the caller must fill from the venue's reply, and 0 means they did not.
#[test]
fn a_nil_server_order_index_is_still_refused() {
    for tx in [
        CancelOrderTx::new(PERPS_MARKET, 0),
        CancelOrderTx::new(PERPS_MARKET, -1),
    ] {
        let err = tx.validate().unwrap_err();
        assert!(err.contains("too low"), "err was: {err}");
    }
    let err = ModifyOrderTx::new(PERPS_MARKET, 0, 10, 100, 0)
        .validate()
        .unwrap_err();
    assert!(err.contains("too low"), "err was: {err}");
}
