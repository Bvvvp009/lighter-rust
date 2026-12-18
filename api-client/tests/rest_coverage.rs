//! Coverage for the `rest` module: one deserialization test per endpoint plus
//! query-string and `/sendTxBatch` body assertions.
//!
//! IMPORTANT: every JSON fixture in this file is **derived from the schemas in
//! `lighter-python/openapi.json`** (required/optional fields, wire field names,
//! and formats), not captured from a live server — the Lighter API hosts are
//! unreachable from this machine, and no HTTP request is made anywhere here.
//! A fixture therefore proves our type matches the *spec*, not the deployment;
//! where the spec leaves something ambiguous the test says so.
//!
//! No `LighterClient` is constructed: `LighterClient::new` requires a real
//! signing key, so the request-building logic is factored into free functions
//! (`*_query`, `encode_send_tx_batch`, `send_tx_batch_form_fields`) and those
//! are what is asserted here.

use api_client::rest::{
    account_orders_query, block_query, block_txs_query, blocks_query, deposit_latest_query,
    encode_send_tx_batch, fastwithdraw_info_query, leaderboard_query, live_points_total_query,
    mark_price_candles_query, market_price_charts_query, order_book_orders_query,
    send_tx_batch_form_fields, synthetic_spot_info_query, transfer_fee_info_query, txs_query,
    Announcements, Block, Blocks, BridgeSupportedNetworks, CurrentHeight, Deposit, Layer1BasicInfo,
    Leaderboard, LivePointsTotal, MarkPriceCandles, MarketPriceCharts, OrderBookOrders,
    RespGetFastBridgeInfo, RespGetFastwithdrawalInfo, RespSendTxBatch, RespSyntheticSpotInfo,
    RespWithdrawalDelay, SystemConfig, TokenList, TransferFeeInfo, Txs,
};
use api_client::types::Orders;
use serde_json::json;

// ─────────────────────────────────────────────────────────────────────────
// 1. GET /api/v1/currentHeight
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn current_height_parses_spec_fixture() {
    // OpenAPI `CurrentHeight`: required code (int32) + height (int64).
    let body = json!({"code": 200, "message": "ok", "height": 7_654_321_i64});
    let parsed: CurrentHeight = serde_json::from_value(body).expect("parses CurrentHeight");
    assert_eq!(parsed.code, Some(200));
    assert_eq!(parsed.height, 7_654_321);
}

// ─────────────────────────────────────────────────────────────────────────
// 2. GET /api/v1/accountOrders
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn account_orders_parses_spec_fixture() {
    // OpenAPI `Orders`: required code + orders[]; `Order` requires all of its
    // long field list, so the fixture carries the ones the crate's `Order`
    // models plus several it ignores (base_price, owner_account_index, ...).
    let body = json!({
        "code": 200,
        "next_cursor": "",
        "orders": [{
            "order_index": 42_i64,
            "client_order_index": 9_000_001_i64,
            "order_id": "0xabc",
            "client_order_id": "0xdef",
            "market_index": 1,
            "owner_account_index": 361_816_i64,
            "initial_base_amount": "0.0100",
            "price": "65000.0",
            "remaining_base_amount": "0.0040",
            "filled_base_amount": "0.0060",
            "filled_quote_amount": "390.00",
            "base_size": 1000_i64,
            "base_price": 6_500_000_i32,
            "is_ask": true,
            "side": "sell",
            "type": "limit",
            "time_in_force": "good-till-time",
            "reduce_only": false,
            "trigger_price": "0",
            "order_expiry": 1_700_000_000_000_i64,
            "status": "open",
            "nonce": 12_i64,
            "transaction_time": 1_700_000_000_000_i64
        }]
    });
    let parsed: Orders = serde_json::from_value(body).expect("parses Orders");
    assert_eq!(parsed.code, Some(200));
    assert_eq!(parsed.orders.len(), 1);
    let order = &parsed.orders[0];
    assert_eq!(order.order_index, 42);
    assert_eq!(order.client_order_id.as_deref(), Some("0xdef"));
    assert_eq!(order.market_index, 1);
    assert_eq!(order.price, "65000.0");
    assert!(order.is_ask);
    assert!(!order.reduce_only);
    assert_eq!(order.status.as_deref(), Some("open"));
}

#[test]
fn account_orders_bare_array_fixture_parses_like_the_tolerant_path() {
    // `get_account_orders` accepts a bare array as well as the `{"orders": ..}`
    // envelope; this asserts the array shape the tolerant branch feeds into
    // `Vec<Order>`.
    let body = json!([{
        "order_index": 1_i64,
        "account_index": 361_816_i64,
        "market_index": 1,
        "base_amount": "0.0100",
        "price": "65000.0",
        "is_ask": false,
        "reduce_only": false
    }]);
    let orders: Vec<api_client::types::Order> =
        serde_json::from_value(body).expect("parses bare order array");
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0].order_index, 1);
}

#[test]
fn account_orders_query_is_comma_separated() {
    // Spec: `client_order_indexes` is a comma-separated string, e.g. "123,456".
    // The separator comma is percent-encoded as `%2C` (RFC 3986 sub-delim, so
    // any conformant query parser decodes it back to a comma); the indexes stay
    // in one parameter rather than being repeated.
    assert_eq!(
        account_orders_query(Some(361_816), &[123, 456]),
        "account_index=361816&client_order_indexes=123%2C456"
    );
    // account_index is optional in the spec (server default sentinel).
    assert_eq!(account_orders_query(None, &[7]), "client_order_indexes=7");
}

// ─────────────────────────────────────────────────────────────────────────
// 3. GET /api/v1/orderBookOrders
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn order_book_orders_parses_spec_fixture() {
    // OpenAPI `OrderBookOrders` / `SimpleOrder` (owner_account_index, not
    // account_index; all sizes are decimal strings).
    let body = json!({
        "code": 200,
        "total_asks": 1_i64,
        "total_bids": 1_i64,
        "asks": [{
            "order_index": 11_i64,
            "order_id": "0xask",
            "owner_account_index": 42_i64,
            "initial_base_amount": "0.5000",
            "remaining_base_amount": "0.2500",
            "price": "65100.0",
            "order_expiry": 1_700_000_000_000_i64,
            "transaction_time": 1_699_999_999_000_i64
        }],
        "bids": [{
            "order_index": 12_i64,
            "order_id": "0xbid",
            "owner_account_index": 43_i64,
            "initial_base_amount": "0.5000",
            "remaining_base_amount": "0.5000",
            "price": "64900.0",
            "order_expiry": 1_700_000_000_000_i64,
            "transaction_time": 1_699_999_999_000_i64
        }]
    });
    let parsed: OrderBookOrders = serde_json::from_value(body).expect("parses OrderBookOrders");
    assert_eq!(parsed.total_asks, 1);
    assert_eq!(parsed.total_bids, 1);
    assert_eq!(parsed.asks[0].price, "65100.0");
    assert_eq!(parsed.asks[0].owner_account_index, 42);
    assert_eq!(parsed.asks[0].remaining_base_amount, "0.2500");
    assert_eq!(parsed.bids[0].owner_account_index, 43);
}

#[test]
fn order_book_orders_query_matches_openapi_params() {
    // Required: market_id (int16) and limit (int64, 1..=250).
    assert_eq!(order_book_orders_query(1, 50), "market_id=1&limit=50");
}

// ─────────────────────────────────────────────────────────────────────────
// 4. GET /api/v1/txs
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn txs_parses_spec_fixture() {
    // OpenAPI `Txs` / `Tx`: `hash` and `type` are aliased to the crate's
    // `EnrichedTx::tx_hash` / `tx_type`; `queued_at` -> `created_at`.
    let body = json!({
        "code": 200,
        "txs": [{
            "hash": "0xfeed",
            "type": 14,
            "info": "{\"MarketIndex\":1}",
            "event_info": "{\"a\":1}",
            "status": 3_i64,
            "transaction_index": 9_i64,
            "l1_address": "0x0000000000000000000000000000000000000000",
            "account_index": 361_816_i64,
            "nonce": 77_i64,
            "expire_at": 1_700_000_100_000_i64,
            "block_height": 5_555_i64,
            "queued_at": 1_700_000_000_000_i64,
            "executed_at": 1_700_000_001_000_i64,
            "sequence_index": 2_i64,
            "parent_hash": "0xparent",
            "api_key_index": 0,
            "transaction_time": 1_700_000_000_500_i64
        }]
    });
    let parsed: Txs = serde_json::from_value(body).expect("parses Txs");
    assert_eq!(parsed.code, Some(200));
    assert_eq!(parsed.txs.len(), 1);
    assert_eq!(parsed.txs[0].tx_hash, "0xfeed");
    assert_eq!(parsed.txs[0].tx_type, 14);
    assert_eq!(parsed.txs[0].account_index, Some(361_816));
    assert_eq!(parsed.txs[0].status, Some(3));
    assert_eq!(parsed.txs[0].created_at, Some(1_700_000_000_000));
    assert_eq!(parsed.txs[0].info.as_deref(), Some("{\"MarketIndex\":1}"));
}

#[test]
fn txs_query_omits_absent_index() {
    // index is optional (cursor), limit is required 1..=100.
    assert_eq!(txs_query(Some(42), 100), "index=42&limit=100");
    assert_eq!(txs_query(None, 25), "limit=25");
}

// ─────────────────────────────────────────────────────────────────────────
// 5. GET /api/v1/funding-rates — already on `LighterClient`
// (`get_funding_rates`, api-client/src/lib.rs); not re-implemented here.
// ─────────────────────────────────────────────────────────────────────────

// ─────────────────────────────────────────────────────────────────────────
// 6. GET /api/v1/markPriceCandles
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn mark_price_candles_parses_spec_fixture() {
    // OpenAPI `MarkPriceCandles` is `{"r": <resolution>, "c": [candle...]}` and
    // `MarkPriceCandle` uses the short keys t/o/h/l/c/sc as JSON numbers.
    let body = json!({
        "code": 200,
        "r": "1h",
        "c": [{
            "t": 1_700_000_000_000_i64,
            "o": 65_000.5,
            "h": 65_100.25,
            "l": 64_900.75,
            "c": 65_050.125,
            "sc": 60_i64
        }]
    });
    let parsed: MarkPriceCandles = serde_json::from_value(body).expect("parses MarkPriceCandles");
    assert_eq!(parsed.resolution, "1h");
    assert_eq!(parsed.candles.len(), 1);
    let candle = &parsed.candles[0];
    assert_eq!(candle.timestamp, 1_700_000_000_000);
    assert_eq!(candle.open, 65_000.5);
    assert_eq!(candle.high, 65_100.25);
    assert_eq!(candle.low, 64_900.75);
    assert_eq!(candle.close, 65_050.125);
    assert_eq!(candle.sample_count, 60);
}

#[test]
fn mark_price_candles_query_matches_openapi_params() {
    assert_eq!(
        mark_price_candles_query(1, "1h", 1_700_000_000_000, 1_700_003_600_000, 24),
        "market_id=1&resolution=1h&start_timestamp=1700000000000&end_timestamp=1700003600000&count_back=24"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 7. GET /api/v1/marketPriceCharts
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn market_price_charts_parses_spec_fixture() {
    // OpenAPI `MarketPriceCharts` / `MarketPriceChart` (prices are strings).
    let body = json!({
        "code": 200,
        "resolution": "1m",
        "price_charts": [
            {"market_id": 1, "prices": ["65000.0", "65010.5", "64990.25"]},
            {"market_id": 2, "prices": ["3200.0"]}
        ]
    });
    let parsed: MarketPriceCharts = serde_json::from_value(body).expect("parses MarketPriceCharts");
    assert_eq!(parsed.resolution, "1m");
    assert_eq!(parsed.price_charts.len(), 2);
    assert_eq!(parsed.price_charts[0].market_id, 1);
    assert_eq!(parsed.price_charts[0].prices[1], "65010.5");
    assert_eq!(parsed.price_charts[1].market_id, 2);
}

#[test]
fn market_price_charts_query_repeats_market_ids() {
    // AMBIGUOUS IN SPEC: `market_ids` is declared `type: array, items: integer`
    // with no `style`/`explode`, so the encoder is inferred from the Python
    // generator (FastAPI/httpx emit repeated keys for List[int]). If the server
    // actually wants `market_ids=1,2`, only this function changes.
    assert_eq!(
        market_price_charts_query(&[1, 2, 3]),
        "market_ids=1&market_ids=2&market_ids=3"
    );
    assert_eq!(market_price_charts_query(&[]), "");
}

// ─────────────────────────────────────────────────────────────────────────
// 8. GET /api/v1/syntheticSpotInfo
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn synthetic_spot_info_parses_spec_fixture() {
    // OpenAPI `RespSyntheticSpotInfo`: all fields required; bps_per_day is a
    // double, the rest are string/int64.
    let body = json!({
        "code": 200,
        "symbol": "TSLA",
        "expiry_time_ms": 1_700_000_000_000_i64,
        "spot_close_ms": 1_699_999_000_000_i64,
        "source": "nasdaq",
        "bps_per_day": 12.5
    });
    let parsed: RespSyntheticSpotInfo =
        serde_json::from_value(body).expect("parses RespSyntheticSpotInfo");
    assert_eq!(parsed.symbol, "TSLA");
    assert_eq!(parsed.expiry_time_ms, 1_700_000_000_000);
    assert_eq!(parsed.spot_close_ms, 1_699_999_000_000);
    assert_eq!(parsed.source, "nasdaq");
    assert_eq!(parsed.bps_per_day, 12.5);
}

#[test]
fn synthetic_spot_info_query_encodes_symbol() {
    assert_eq!(synthetic_spot_info_query("TSLA"), "symbol=TSLA");
    // Slashes and spaces must be percent-encoded, not passed through.
    assert_eq!(synthetic_spot_info_query("BTC/USD"), "symbol=BTC%2FUSD");
}

// ─────────────────────────────────────────────────────────────────────────
// 9. GET /api/v1/systemConfig
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn system_config_parses_spec_fixture() {
    // OpenAPI `SystemConfig`: 10 required numeric fields plus code.
    let body = json!({
        "code": 200,
        "liquidity_pool_index": 1_i64,
        "staking_pool_index": 2_i64,
        "funding_fee_rebate_account_index": 3_i64,
        "liquidity_pool_cooldown_period": 86400_i64,
        "staking_pool_lockup_period": 1_209_600_i64,
        "max_integrator_perps_maker_fee": 200_i32,
        "max_integrator_perps_taker_fee": 1000_i32,
        "max_integrator_spot_maker_fee": 200_i32,
        "max_integrator_spot_taker_fee": 1000_i32,
        "market_maker_incentive_account_index": 4_i64
    });
    let parsed: SystemConfig = serde_json::from_value(body).expect("parses SystemConfig");
    assert_eq!(parsed.liquidity_pool_index, 1);
    assert_eq!(parsed.staking_pool_index, 2);
    assert_eq!(parsed.funding_fee_rebate_account_index, 3);
    assert_eq!(parsed.liquidity_pool_cooldown_period, 86_400);
    assert_eq!(parsed.staking_pool_lockup_period, 1_209_600);
    // Fee caps are millionths (50 = 0.5 bps), matching signer.approve_integrator.
    assert_eq!(parsed.max_integrator_perps_maker_fee, 200);
    assert_eq!(parsed.max_integrator_perps_taker_fee, 1000);
    assert_eq!(parsed.max_integrator_spot_maker_fee, 200);
    assert_eq!(parsed.max_integrator_spot_taker_fee, 1000);
    assert_eq!(parsed.market_maker_incentive_account_index, 4);
}

// ─────────────────────────────────────────────────────────────────────────
// 10. GET /api/v1/layer1BasicInfo
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn layer1_basic_info_parses_spec_fixture() {
    // OpenAPI `Layer1BasicInfo`; note `L1ProviderInfo` keys are camelCase.
    let body = json!({
        "code": 200,
        "l1_providers": [
            {"chainId": 1_i64, "networkId": 1_i64, "latestBlockNumber": 21_000_000_i64}
        ],
        "l1_providers_health": true,
        "validator_info": [
            {"address": "0xvalidator", "is_active": true}
        ],
        "contract_addresses": [
            {"name": "desert", "address": "0xcontract"}
        ],
        "latest_l1_generic_block": 21_000_000_i64,
        "latest_l1_governance_block": 20_999_000_i64,
        "latest_l1_desert_block": 9_999_i64
    });
    let parsed: Layer1BasicInfo = serde_json::from_value(body).expect("parses Layer1BasicInfo");
    assert_eq!(parsed.l1_providers.len(), 1);
    assert_eq!(parsed.l1_providers[0].chain_id, 1);
    assert_eq!(parsed.l1_providers[0].network_id, 1);
    assert_eq!(parsed.l1_providers[0].latest_block_number, 21_000_000);
    assert!(parsed.l1_providers_health);
    assert_eq!(parsed.validator_info[0].address, "0xvalidator");
    assert!(parsed.validator_info[0].is_active);
    assert_eq!(parsed.contract_addresses[0].name, "desert");
    assert_eq!(parsed.latest_l1_generic_block, 21_000_000);
    assert_eq!(parsed.latest_l1_governance_block, 20_999_000);
    assert_eq!(parsed.latest_l1_desert_block, 9_999);
}

// ─────────────────────────────────────────────────────────────────────────
// 11. GET /api/v1/tokenlist
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn token_list_parses_spec_fixture() {
    // OpenAPI `TokenList` / `Token`: enums (market, asset_type,
    // logo_extension) are modelled as strings so a new enum value cannot fail
    // the parse.
    let body = json!({
        "code": 200,
        "tokens": [{
            "symbol": "ETH",
            "name": "Ethereum",
            "logo": "https://assets.lighter.xyz/eth.png",
            "logo_extension": "png",
            "description_key": "eth",
            "gecko_id": "ethereum",
            "paprika_id": "eth-ethereum",
            "market": "PERPS",
            "asset_type": "CRYPTO",
            "categories": ["layer-1"],
            "is_allowed_mainnet": true,
            "is_asset_allowed_mainnet": true
        }]
    });
    let parsed: TokenList = serde_json::from_value(body).expect("parses TokenList");
    assert_eq!(parsed.tokens.len(), 1);
    let token = &parsed.tokens[0];
    assert_eq!(token.symbol, "ETH");
    assert_eq!(token.market, "PERPS");
    assert_eq!(token.asset_type, "CRYPTO");
    assert_eq!(token.logo_extension, "png");
    assert_eq!(token.categories, vec!["layer-1".to_string()]);
    assert!(token.is_allowed_mainnet);
}

// ─────────────────────────────────────────────────────────────────────────
// 12. GET /api/v1/withdrawalDelay
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn withdrawal_delay_parses_spec_fixture() {
    // OpenAPI `RespWithdrawalDelay` has exactly one field: `seconds` (int64).
    // It has no code/message envelope, unlike almost every other response.
    let body = json!({"seconds": 86_400_i64});
    let parsed: RespWithdrawalDelay = serde_json::from_value(body).expect("parses delay");
    assert_eq!(parsed.seconds, 86_400);
}

// ─────────────────────────────────────────────────────────────────────────
// 13. GET /api/v1/transferFeeInfo
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn transfer_fee_info_parses_spec_fixture() {
    // OpenAPI `TransferFeeInfo`: transfer_fee_usdc is int64 (USDC base units).
    let body = json!({"code": 200, "transfer_fee_usdc": 1_000_i64});
    let parsed: TransferFeeInfo = serde_json::from_value(body).expect("parses TransferFeeInfo");
    assert_eq!(parsed.code, Some(200));
    assert_eq!(parsed.transfer_fee_usdc, 1_000);
}

#[test]
fn transfer_fee_info_query_omits_optional_target() {
    // to_account_index is optional with spec default -1; omitted when None.
    assert_eq!(
        transfer_fee_info_query(361_816, None),
        "account_index=361816"
    );
    assert_eq!(
        transfer_fee_info_query(361_816, Some(42)),
        "account_index=361816&to_account_index=42"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 14. GET /api/v1/deposit/networks
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn deposit_networks_parses_spec_fixture() {
    // OpenAPI `BridgeSupportedNetworks` / `BridgeSupportedNetwork`: chain_id is
    // a STRING here (not an integer like everywhere else).
    let body = json!({
        "code": 200,
        "networks": [
            {"name": "Ethereum", "chain_id": "1", "explorer": "https://etherscan.io"},
            {"name": "Arbitrum", "chain_id": "42161", "explorer": "https://arbiscan.io"}
        ]
    });
    let parsed: BridgeSupportedNetworks =
        serde_json::from_value(body).expect("parses BridgeSupportedNetworks");
    assert_eq!(parsed.networks.len(), 2);
    assert_eq!(parsed.networks[0].name, "Ethereum");
    assert_eq!(parsed.networks[0].chain_id, "1");
    assert_eq!(parsed.networks[1].chain_id, "42161");
    assert_eq!(parsed.networks[1].explorer, "https://arbiscan.io");
}

// ─────────────────────────────────────────────────────────────────────────
// 15. GET /api/v1/deposit/latest
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn latest_deposit_parses_spec_fixture() {
    // OpenAPI `Deposit`: every field required; empty strings are legal for the
    // hash fields.
    let body = json!({
        "code": 200,
        "source": "ethereum",
        "source_chain_id": "1",
        "fast_bridge_tx_hash": "",
        "batch_claim_tx_hash": "0xbatch",
        "cctp_burn_tx_hash": "",
        "amount": "125.000000",
        "intent_address": "0xintent",
        "status": "completed",
        "step": "2",
        "description": "",
        "created_at": 1_700_000_000_i64,
        "updated_at": 1_700_000_100_i64,
        "is_external_deposit": false,
        "is_next_bridge_fast": true
    });
    let parsed: Deposit = serde_json::from_value(body).expect("parses Deposit");
    assert_eq!(parsed.source, "ethereum");
    assert_eq!(parsed.source_chain_id, "1");
    assert_eq!(parsed.amount, "125.000000");
    assert_eq!(parsed.status, "completed");
    assert_eq!(parsed.step, "2");
    assert_eq!(parsed.batch_claim_tx_hash, "0xbatch");
    assert_eq!(parsed.created_at, 1_700_000_000);
    assert!(!parsed.is_external_deposit);
    assert!(parsed.is_next_bridge_fast);
}

#[test]
fn latest_deposit_query_encodes_address() {
    assert_eq!(
        deposit_latest_query("0xABCDEF0123456789"),
        "l1_address=0xABCDEF0123456789"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 16. GET /api/v1/fastbridge/info
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn fast_bridge_info_parses_spec_fixture() {
    // OpenAPI `RespGetFastBridgeInfo`: fast_bridge_limit is a decimal string.
    let body = json!({"code": 200, "fast_bridge_limit": "10000.00"});
    let parsed: RespGetFastBridgeInfo =
        serde_json::from_value(body).expect("parses RespGetFastBridgeInfo");
    assert_eq!(parsed.code, Some(200));
    assert_eq!(parsed.fast_bridge_limit, "10000.00");
}

// ─────────────────────────────────────────────────────────────────────────
// 17. GET /api/v1/fastwithdraw/info
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn fast_withdraw_info_parses_spec_fixture() {
    // OpenAPI `RespGetFastwithdrawalInfo`: both limits are decimal strings.
    let body = json!({
        "code": 200,
        "to_account_index": 361_816_i64,
        "withdraw_limit": "50000.00",
        "max_withdrawal_amount": "49999.50"
    });
    let parsed: RespGetFastwithdrawalInfo =
        serde_json::from_value(body).expect("parses RespGetFastwithdrawalInfo");
    assert_eq!(parsed.to_account_index, 361_816);
    assert_eq!(parsed.withdraw_limit, "50000.00");
    assert_eq!(parsed.max_withdrawal_amount, "49999.50");
}

#[test]
fn fast_withdraw_info_query_matches_openapi_params() {
    assert_eq!(fastwithdraw_info_query(361_816), "account_index=361816");
}

// ─────────────────────────────────────────────────────────────────────────
// 18 / 19. GET /api/v1/blocks and GET /api/v1/block (both `Blocks`)
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn blocks_parses_spec_fixture() {
    // OpenAPI `Blocks` / `Block`. `size` is declared format "uin16" (spec typo)
    // and modelled as u32.
    let body = json!({
        "code": 200,
        "total": 4_200_000_i64,
        "blocks": [{
            "commitment": "0xcommit",
            "height": 4_200_000_i64,
            "state_root": "0xroot",
            "priority_operations": 3_i32,
            "on_chain_l2_operations": 17_i32,
            "pending_on_chain_operations_pub_data": "0xpub",
            "committed_tx_hash": "0xcth",
            "committed_at": 1_700_000_000_i64,
            "verified_tx_hash": "",
            "verified_at": 0_i64,
            "status": 1_i64,
            "size": 1024,
            "txs": [{
                "hash": "0xfeed",
                "type": 14,
                "status": 3_i64,
                "queued_at": 1_700_000_000_000_i64
            }]
        }]
    });
    let parsed: Blocks = serde_json::from_value(body).expect("parses Blocks");
    assert_eq!(parsed.total, 4_200_000);
    assert_eq!(parsed.blocks.len(), 1);
    let block = &parsed.blocks[0];
    assert_eq!(block.height, 4_200_000);
    assert_eq!(block.commitment, "0xcommit");
    assert_eq!(block.priority_operations, 3);
    assert_eq!(block.on_chain_l2_operations, 17);
    assert_eq!(block.status, 1);
    assert_eq!(block.size, 1024);
    assert_eq!(block.txs.len(), 1);
    assert_eq!(block.txs[0].tx_hash, "0xfeed");
}

#[test]
fn single_block_response_uses_the_blocks_envelope() {
    // The spec models `GET /api/v1/block` with the `Blocks` schema, so a
    // single-block lookup yields a one-element `blocks` array.
    let body = json!({
        "code": 200,
        "total": 1_i64,
        "blocks": [{"commitment": "0xone", "height": 42_i64, "status": 1_i64, "size": 0}]
    });
    let parsed: Blocks = serde_json::from_value(body).expect("parses Blocks");
    assert_eq!(parsed.total, 1);
    assert_eq!(parsed.blocks[0].height, 42);
    assert_eq!(parsed.blocks[0].commitment, "0xone");
}

#[test]
fn block_parses_when_all_required_fields_are_present() {
    // Full required-field set of OpenAPI `Block`, to prove no field is required
    // as anything stricter than the spec says.
    let body = json!({
        "commitment": "0xc",
        "committed_at": 1_i64,
        "committed_tx_hash": "0xh",
        "height": 2_i64,
        "on_chain_l2_operations": 0_i32,
        "pending_on_chain_operations_pub_data": "",
        "priority_operations": 0_i32,
        "size": 65_535,
        "state_root": "0xs",
        "status": 0_i64,
        "txs": [],
        "verified_at": 0_i64,
        "verified_tx_hash": ""
    });
    let block: Block = serde_json::from_value(body).expect("parses Block");
    assert_eq!(block.height, 2);
    assert_eq!(block.size, 65_535);
    assert!(block.txs.is_empty());
}

#[test]
fn blocks_query_matches_openapi_params() {
    assert_eq!(
        blocks_query(Some(4_200_000), 10, Some("desc")),
        "index=4200000&limit=10&sort=desc"
    );
    assert_eq!(blocks_query(None, 5, None), "limit=5");
}

#[test]
fn block_query_matches_openapi_params() {
    assert_eq!(block_query("height", "4200000"), "by=height&value=4200000");
    assert_eq!(
        block_query("commitment", "0xabcdef"),
        "by=commitment&value=0xabcdef"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 20. GET /api/v1/blockTxs
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn block_txs_parses_spec_fixture() {
    // OpenAPI `Txs` (same schema as /api/v1/txs).
    let body = json!({
        "code": 200,
        "txs": [{
            "hash": "0xblocktx",
            "type": 8,
            "status": 3_i64,
            "block_height": 4_200_000_i64,
            "queued_at": 1_700_000_000_000_i64
        }]
    });
    let parsed: Txs = serde_json::from_value(body).expect("parses block Txs");
    assert_eq!(parsed.txs.len(), 1);
    assert_eq!(parsed.txs[0].tx_hash, "0xblocktx");
    assert_eq!(parsed.txs[0].tx_type, 8);
}

#[test]
fn block_txs_query_matches_openapi_params() {
    assert_eq!(
        block_txs_query("block_height", "4200000"),
        "by=block_height&value=4200000"
    );
    assert_eq!(
        block_txs_query("block_commitment", "0xcommit"),
        "by=block_commitment&value=0xcommit"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 21. GET /api/v1/announcement
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn announcements_parses_spec_fixture() {
    // OpenAPI `Announcements` / `Announcement` (all four fields required).
    let body = json!({
        "code": 200,
        "announcements": [{
            "title": "Maintenance",
            "content": "Scheduled downtime",
            "created_at": 1_700_000_000_i64,
            "expired_at": 1_700_100_000_i64
        }]
    });
    let parsed: Announcements = serde_json::from_value(body).expect("parses Announcements");
    assert_eq!(parsed.announcements.len(), 1);
    assert_eq!(parsed.announcements[0].title, "Maintenance");
    assert_eq!(parsed.announcements[0].content, "Scheduled downtime");
    assert_eq!(parsed.announcements[0].created_at, 1_700_000_000);
    assert_eq!(parsed.announcements[0].expired_at, 1_700_100_000);
}

// ─────────────────────────────────────────────────────────────────────────
// 22. GET /api/v1/leaderboard
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn leaderboard_parses_spec_fixture() {
    // OpenAPI `Leaderboard` (only `entries` is declared) / `LeaderboardEntry`
    // with the camelCase `entryId` key.
    let body = json!({
        "code": 200,
        "entries": [
            {
                "l1_address": "0x0000000000000000000000000000000000000001",
                "points": 1234.5,
                "entry": 1,
                "entryId": 17,
                "metadata": ""
            }
        ]
    });
    let parsed: Leaderboard = serde_json::from_value(body).expect("parses Leaderboard");
    assert_eq!(parsed.entries.len(), 1);
    let entry = &parsed.entries[0];
    assert_eq!(entry.entry, 1);
    assert_eq!(entry.entry_id, 17);
    assert_eq!(entry.points, 1234.5);
    assert!(entry.l1_address.ends_with('1'));
}

#[test]
fn leaderboard_query_matches_openapi_params() {
    // `type` is required; l1_address/competition_id are optional.
    assert_eq!(leaderboard_query("weekly", None, None), "type=weekly");
    assert_eq!(
        leaderboard_query("competition", Some("0xabc"), Some("42")),
        "type=competition&l1_address=0xabc&competition_id=42"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 23. GET /api/v1/livePoints/total
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn live_points_total_parses_spec_fixture() {
    // OpenAPI `LivePointsTotal`: total_live_points is a double.
    let body = json!({"code": 200, "total_live_points": 9876.25});
    let parsed: LivePointsTotal = serde_json::from_value(body).expect("parses LivePointsTotal");
    assert_eq!(parsed.code, Some(200));
    assert_eq!(parsed.total_live_points, 9876.25);
}

#[test]
fn live_points_total_query_matches_openapi_params() {
    assert_eq!(live_points_total_query(361_816), "account_index=361816");
}

// ─────────────────────────────────────────────────────────────────────────
// 24. POST /api/v1/sendTxBatch
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn send_tx_batch_encodes_the_two_json_string_fields() {
    // OpenAPI `ReqSendTxBatch`: exactly two required STRING fields, `tx_types`
    // (JSON-encoded array of ints) and `tx_infos` (JSON-encoded array of signed
    // tx objects). There is no `price_protection`, unlike `sendTx`.
    let txs = vec![
        (
            14_u8,
            json!({"MarketIndex": 1, "ClientOrderIndex": 9_000_001_i64, "Sig": "c2ln"}),
        ),
        (
            14_u8,
            json!({"MarketIndex": 2, "ClientOrderIndex": 9_000_002_i64, "Sig": "c2ln"}),
        ),
    ];
    let (tx_types, tx_infos) = encode_send_tx_batch(&txs).expect("encodes batch");
    assert_eq!(tx_types, "[14,14]");
    assert_eq!(
        tx_infos,
        "[{\"ClientOrderIndex\":9000001,\"MarketIndex\":1,\"Sig\":\"c2ln\"},\
         {\"ClientOrderIndex\":9000002,\"MarketIndex\":2,\"Sig\":\"c2ln\"}]"
    );
    // Both must be JSON-encoded *arrays*, because the server re-parses them.
    assert!(serde_json::from_str::<Vec<u8>>(&tx_types).is_ok());
    assert!(serde_json::from_str::<Vec<serde_json::Value>>(&tx_infos).is_ok());
}

#[test]
fn send_tx_batch_form_body_has_exactly_two_fields() {
    // The exact `application/x-www-form-urlencoded` fields sent by
    // `send_tx_batch` — asserted as pairs because reqwest's `.form()` performs
    // the percent-encoding (same code path as the existing `sendTx`).
    let fields = send_tx_batch_form_fields("[14,15]", "[{\"Sig\":\"a\"},{\"Sig\":\"b\"}]")
        .expect("form fields");
    assert_eq!(
        fields,
        vec![
            ("tx_types", "[14,15]".to_string()),
            ("tx_infos", "[{\"Sig\":\"a\"},{\"Sig\":\"b\"}]".to_string()),
        ]
    );
    let names: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, vec!["tx_types", "tx_infos"]);
    assert!(
        !names.contains(&"price_protection"),
        "sendTxBatch must not send price_protection"
    );
}

#[test]
fn send_tx_batch_rejects_empty_input() {
    let err = encode_send_tx_batch(&[]).expect_err("empty batch must be rejected");
    assert!(
        err.to_string().contains("at least one tx"),
        "unexpected error: {err}"
    );
}

#[test]
fn send_tx_batch_rejects_non_array_payloads() {
    // A single object instead of an array is the easy mistake (that is what
    // `sendTx` sends), so it is rejected locally with a field name.
    let err = send_tx_batch_form_fields("14", "[{}]").expect_err("non-array tx_types");
    assert!(err.to_string().contains("tx_types"), "unexpected: {err}");

    let err = send_tx_batch_form_fields("[14]", "{}").expect_err("non-array tx_infos");
    assert!(err.to_string().contains("tx_infos"), "unexpected: {err}");

    let err = send_tx_batch_form_fields("[14]", "not json").expect_err("invalid JSON");
    assert!(err.to_string().contains("tx_infos"), "unexpected: {err}");
}

#[test]
fn send_tx_batch_response_parses_spec_fixture() {
    // OpenAPI `RespSendTxBatch`: code, tx_hash[] (array of strings),
    // predicted_execution_time_ms, volume_quota_remaining are all required.
    let body = json!({
        "code": 200,
        "tx_hash": ["0xaaa", "0xbbb"],
        "predicted_execution_time_ms": 250_i64,
        "volume_quota_remaining": 10_000_000_i64
    });
    let parsed: RespSendTxBatch = serde_json::from_value(body).expect("parses RespSendTxBatch");
    assert_eq!(parsed.code, 200);
    assert_eq!(
        parsed.tx_hash,
        vec!["0xaaa".to_string(), "0xbbb".to_string()]
    );
    assert_eq!(parsed.predicted_execution_time_ms, 250);
    assert_eq!(parsed.volume_quota_remaining, 10_000_000);
    assert_eq!(parsed.message, None);
}

#[test]
fn send_tx_batch_response_tolerates_error_envelope() {
    // The non-200 path in `send_tx_batch_raw` reads code/message off the raw
    // JSON before giving up; that envelope still deserializes.
    let body = json!({"code": 2001, "message": "invalid signature"});
    let parsed: RespSendTxBatch = serde_json::from_value(body).expect("parses error envelope");
    assert_eq!(parsed.code, 2001);
    assert_eq!(parsed.message.as_deref(), Some("invalid signature"));
    assert!(parsed.tx_hash.is_empty());
}

// ─────────────────────────────────────────────────────────────────────────
// 25. GET /api/v1/orderBookDetails — market risk parameters
// ─────────────────────────────────────────────────────────────────────────

/// The four risk fractions of `OrderBookDetails`, taken from a live response for
/// perps BTC (market 1). Units are 1/10_000, so `leverage = 10_000 / imf`: 500 is
/// the **default** (20x) and 200 the **minimum** fraction, i.e. the **maximum**
/// leverage (50x). A smaller fraction is more leverage — the direction an earlier
/// note in this repo got backwards.
#[test]
fn order_book_details_parses_market_risk_parameters() {
    let body = json!({
        "code": 200,
        "order_book_details": [{
            "symbol": "BTC",
            "market_id": 1,
            "market_type": "perps",
            "min_base_amount": "0.00020",
            "min_quote_amount": "10.000000",
            "status": "active",
            "size_decimals": 5,
            "price_decimals": 1,
            "supported_size_decimals": 5,
            "supported_price_decimals": 1,
            "last_trade_price": 67_500.5_f64,
            "default_initial_margin_fraction": 500,
            "min_initial_margin_fraction": 200,
            "maintenance_margin_fraction": 120,
            "closeout_margin_fraction": 80
        }]
    });
    let parsed: api_client::types::OrderBookDetailsResponse =
        serde_json::from_value(body).expect("parses OrderBookDetailsResponse");
    let details = parsed
        .order_book_details
        .first()
        .expect("one market in the fixture");
    assert_eq!(details.market_index, 1);
    assert_eq!(details.default_initial_margin_fraction, Some(500));
    assert_eq!(details.min_initial_margin_fraction, Some(200));
    assert_eq!(details.maintenance_margin_fraction, Some(120));
    assert_eq!(details.closeout_margin_fraction, Some(80));
}

/// Compatibility guarantee: markets/older responses that omit the risk fields
/// must still deserialise the whole envelope, with the four fields `None`. If
/// they were required, `get_order_book_details` would fail for every such market
/// and take the examples that read `min_base_amount` / `size_decimals` with it.
#[test]
fn order_book_details_without_risk_parameters_still_parses() {
    let body = json!({
        "code": 200,
        "order_book_details": [{
            "symbol": "ETH",
            "market_id": 0,
            "market_type": "perps",
            "size_decimals": 4,
            "price_decimals": 2
        }]
    });
    let parsed: api_client::types::OrderBookDetailsResponse =
        serde_json::from_value(body).expect("parses without the risk fields");
    let details = parsed.order_book_details.first().expect("one market");
    assert_eq!(details.default_initial_margin_fraction, None);
    assert_eq!(details.min_initial_margin_fraction, None);
    assert_eq!(details.maintenance_margin_fraction, None);
    assert_eq!(details.closeout_margin_fraction, None);
    // And the derived views stay `None` rather than inventing a leverage.
    assert_eq!(details.default_leverage(), None);
    assert_eq!(details.max_leverage(), None);
}

/// The leverage mapping, asserted through the crate's own conversion rather than
/// against two literals: `leverage_from_imf` is the inverse of
/// `UpdateLeverageTx::from_leverage`, so the mapping is checked in both
/// directions and a units mistake in either place fails this test.
#[test]
fn order_book_details_leverage_mapping_is_10000_over_imf() {
    use api_client::tx::constants::MARGIN_FRACTION_TICK;
    use api_client::tx::UpdateLeverageTx;
    use api_client::types::leverage_from_imf;

    let body = json!({
        "code": 200,
        "order_book_details": [{
            "market_id": 1,
            "default_initial_margin_fraction": 500,
            "min_initial_margin_fraction": 200
        }]
    });
    let parsed: api_client::types::OrderBookDetailsResponse =
        serde_json::from_value(body).expect("parses");
    let details = parsed.order_book_details.first().expect("one market");

    // min IMF 200 -> the *maximum* leverage is 50x; default IMF 500 -> 20x.
    assert_eq!(details.max_leverage(), Some(50));
    assert_eq!(details.default_leverage(), Some(20));
    // Smaller fraction must mean more leverage: the direction check.
    assert!(details.max_leverage() > details.default_leverage());

    // Round-trip through the tx encoder: leverage 50 signs imf 200, leverage 20
    // signs imf 500, and re-deriving the leverage returns the same numbers.
    for (imf, leverage) in [(200_u32, 50_u16), (500_u32, 20_u16)] {
        let tx = UpdateLeverageTx::from_leverage(1, leverage, 1);
        assert_eq!(
            tx.initial_margin_fraction as u32, imf,
            "leverage {leverage} must encode imf {imf}"
        );
        assert_eq!(
            leverage_from_imf(Some(tx.initial_margin_fraction as u32)),
            Some(leverage)
        );
        assert_eq!(
            leverage_from_imf(Some(imf)),
            Some((MARGIN_FRACTION_TICK / imf as i64) as u16)
        );
    }

    // No fraction has leverage 0, and no leverage has imf 0: both are `None`.
    assert_eq!(leverage_from_imf(None), None);
    assert_eq!(leverage_from_imf(Some(0)), None);
    // 1x is imf 10_000 and the encoder's ceiling round-trips.
    assert_eq!(
        leverage_from_imf(Some(MARGIN_FRACTION_TICK as u32)),
        Some(1)
    );
    assert_eq!(
        leverage_from_imf(Some(1)),
        Some(MARGIN_FRACTION_TICK as u16)
    );
}
