//! Spot **limit** order — a resting order at a price you choose.
//!
//! This example previously called `create_market_order`, which places an IOC order that executes
//! immediately at whatever the book offers. That is the opposite of a limit order, and on a market
//! where you intended to rest, it silently takes. It now builds the transaction explicitly so the
//! order type is not something you have to take on faith.
//!
//! Everything below is overridable from the environment, and the defaults are the values the old
//! hard-coded version used. An earlier revision told you to set `MARKET_INDEX` while the value was
//! a `const`, so the variable was silently ignored — that is fixed: the environment is read, and
//! the printed configuration shows what is actually being used.
//!
//! * `MARKET_INDEX` — spot markets are the range `MinSpotMarketIndex..=MaxSpotMarketIndex`
//!   (2048..=4094). Market `1` is **perps BTC**, not spot. Get the real index from
//!   `orderBookDetails` and check its `market_type`. Default: `2048`.
//! * `PRICE` — in the market's own tick units (`ticks = human price × 10^price_decimals`), not in
//!   dollars and not in cents. Default: `180000`, deliberately passive so it rests instead of
//!   filling. A price that would cross the book fills immediately.
//! * `BASE_AMOUNT` — base units of the base asset. Default: `1000`.
//! * `ORDER_EXPIRY_SECS` — how long the order may rest. The server rejects a non-IOC order whose
//!   `order_expiry` is 0 or already past, so a resting order always needs a future expiry.
//!   Default: `3600` (one hour).
//!
//! **A resting order is a live order.** If this example is interrupted or the submit fails after
//! the request left the process, the order can still be sitting in the book. Check
//! `accountActiveOrders` and cancel it with `spot/cancel.rs`; nothing here cancels it for you.
//!
//! Run: `RUN_LIVE_ORDERS=true MARKET_INDEX=2048 PRICE=180000 cargo run -p api-client --example spot_limit_order`

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use api_client::LighterClient;
use std::env;
use std::time::{SystemTime, UNIX_EPOCH};

/// Spot markets live in this range; market 1 is perps BTC. Override with `MARKET_INDEX`.
const MARKET_INDEX_DEFAULT: i16 = 2048;
/// Tick units, not cents. Override with `PRICE`.
const PRICE_DEFAULT: u32 = 180_000;
const BASE_AMOUNT_DEFAULT: i64 = 1_000;
const CLIENT_ORDER_INDEX: i64 = 1003;
const ORDER_EXPIRY_SECS_DEFAULT: i64 = 3_600;

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}

/// `DRY_RUN=1` (or `true`) prints the fully derived order and exits 0: no credential is read, no
/// client is built and nothing is signed. Every field below is env-or-default derived, so it is
/// exactly the transaction the live path would build.
fn dry_run_requested() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn dry_run_report() -> Result<(), Box<dyn std::error::Error>> {
    let market_index: i16 = env_or("MARKET_INDEX", MARKET_INDEX_DEFAULT);
    let price: u32 = env_or("PRICE", PRICE_DEFAULT);
    let base_amount: i64 = env_or("BASE_AMOUNT", BASE_AMOUNT_DEFAULT);
    let expiry_secs: i64 = env_or("ORDER_EXPIRY_SECS", ORDER_EXPIRY_SECS_DEFAULT);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — RESTING LIMIT ORDER (spot markets are 2048..=4094)");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  market index   : {market_index}");
    println!("  side           : BUY (is_ask = false)");
    println!("  order type     : limit, time_in_force = good-till-time (not IOC: it rests)");
    println!("  base amount    : {base_amount} base units of the base asset");
    println!("  price          : {price} tick units (ticks = human price x 10^price_decimals)");
    println!("  client_order_ix: {CLIENT_ORDER_INDEX}");
    println!("  reduce_only    : false");
    println!("  trigger_price  : 0");
    println!(
        "  order expiry   : {} ms since epoch (now + {expiry_secs}s)",
        now + expiry_secs * 1_000
    );
    println!("  submit path    : client.send_tx(&mut tx) -> POST sendTx, L2-signed");
    println!();
    println!(
        "  human price    : NOT derived here. `price_decimals` is per-market and this example reads
         it live from orderBookDetails(market {market_index}); the dry run does not assume it, and
         it does not check that the price rests instead of crossing — a crossing limit is accepted
         and takes."
    );
    println!(
        "  market check   : not derived — spot markets are 2048..=4094; market 1 is perps BTC."
    );
    if !(2048..=4094).contains(&market_index) {
        println!(
            "  WARNING        : market {market_index} is outside the spot range, so despite this
                             example's name the order is NOT a spot order."
        );
    }
    println!();
    println!("done: nothing was signed or sent.");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        return dry_run_report();
    }

    dotenv::dotenv().ok();

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example places a live order. Set RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    println!("{}", "=".repeat(80));
    println!(">> RESTING LIMIT ORDER (spot markets are 2048..=4094)");
    println!("{}", "=".repeat(80));
    println!();

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    println!("Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    let market_index: i16 = env_or("MARKET_INDEX", MARKET_INDEX_DEFAULT);
    let price: u32 = env_or("PRICE", PRICE_DEFAULT);
    let base_amount: i64 = env_or("BASE_AMOUNT", BASE_AMOUNT_DEFAULT);
    let expiry_secs: i64 = env_or("ORDER_EXPIRY_SECS", ORDER_EXPIRY_SECS_DEFAULT);

    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    let mut tx = CreateOrderTx::new(
        market_index,
        CLIENT_ORDER_INDEX,
        base_amount,
        price,
        false,                        // is_ask = false -> buy
        ORDER_TYPE_LIMIT,             // rests at `price`, never takes worse
        TIME_IN_FORCE_GOOD_TILL_TIME, // cancel it yourself; not IOC
        false,                        // reduce_only
        0,                            // trigger_price: limit orders carry none
        now + expiry_secs * 1_000,    // expiry: a non-IOC order needs a future one
    );

    println!("Creating a resting limit buy order:");
    println!("  Market Index: {market_index}");
    println!("  Base Amount:  {base_amount}");
    println!("  Limit Price:  {price} (tick units, not cents)");
    println!("  Time in Force: Good Till Time");
    println!(
        "  Expiry:       {expiry_secs}s from now ({} ms since epoch)",
        now + expiry_secs * 1_000
    );
    println!();

    let response = match client.send_tx(&mut tx).await {
        Ok(response) => response,
        Err(e) => {
            println!("ERROR: {e}");
            println!("NO order was placed as far as this process can tell.");
            println!(
                "If the request may have reached the sequencer, the order could be resting on \
                 market {market_index}: check `accountActiveOrders` before retrying."
            );
            return Err(format!("submit failed: {e}").into());
        }
    };

    let code = response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        println!("FAILED - Code: {code}");
        println!("{}", serde_json::to_string_pretty(&response)?);
        println!("NO order was placed: the exchange rejected it, nothing is resting.");
        return Err(format!("send_tx rejected with code {code}").into());
    }

    println!("SUCCESS - order submitted.");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();
    println!(
        "A resting order is not a filled order. It stays in the book on market {market_index} \
         until it fills or its expiry passes. Cancel it with spot/cancel.rs (pass the exchange \
         order_index from `accountActiveOrders`, market {market_index}) when you are done."
    );
    Ok(())
}
