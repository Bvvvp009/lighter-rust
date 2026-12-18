//! **Resting post-only BUY on perps market `1` (BTC)** — *not* a spot order, and *not* a market buy.
//!
//! Despite living in `spot/` and being called `buy`, this example posts a **post-only limit**
//! order. Post-only means it can only rest, never take: a price that would cross the book is
//! **rejected**, not filled at a worse one. It sits in the book until someone else trades into it
//! or its 1-hour expiry passes. If nothing trades into it, it stays there and keeps margin
//! reserved until it is cancelled or expires.
//!
//! * Market `1` is **perps BTC**, not a spot market. Spot markets are `2048..=4094`. Change
//!   `MARKET_INDEX` below to a real spot market if that is what you want (`orderBookDetails`
//!   reports each market's `market_type`).
//! * `PRICE_TICKS` is in the market's own tick units: the human price is
//!   `PRICE_TICKS / 10^price_decimals`, and `price_decimals` differs per market, so this example
//!   reads it from the exchange instead of assuming two decimals. A price that would cross the
//!   book is rejected (`post only`), not silently filled.
//!
//! The order is reported by its `client_order_index`; the exchange assigns a separate
//! `order_index`, which is what `spot/cancel.rs` needs. This example looks that up after a
//! successful submit and prints it.
//!
//! Run: `RUN_LIVE_ORDERS=true cargo run -p api-client --example spot_buy`

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY};
use api_client::tx::CreateOrderTx;
use api_client::LighterClient;
use std::env;

/// Perps BTC. Spot markets are 2048..=4094 — change this if you want an actual spot order.
const MARKET_INDEX: i16 = 1;
/// Tick units, not dollars: the printed price divides by `10^price_decimals` for this market.
const PRICE_TICKS: u32 = 298_249;
/// Base units of the market's base asset.
const BASE_AMOUNT: i64 = 500;
const CLIENT_ORDER_INDEX: i64 = 1001;
/// How long the resting order survives, in milliseconds.
const EXPIRY_MS: i64 = 3_600_000;

/// `DRY_RUN=1` (or `true`) prints every derived value and exits 0: no credential is read, no
/// client is built, no socket is opened and nothing is signed. The order this example *would*
/// submit is fully determined by the constants below, so the dry run can show all of it.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn dry_run_report() {
    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — RESTING POST-ONLY BUY (perps market {MARKET_INDEX} by default)");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  market index     : {MARKET_INDEX} (perps; spot markets are 2048..=4094)");
    println!("  side             : BUY (is_ask = false)");
    println!("  order type       : limit, time_in_force = post-only (rests, never takes)");
    println!("  client_order_ix  : {CLIENT_ORDER_INDEX} (the order is reported by this, not by the cancel key)");
    println!("  base amount      : {BASE_AMOUNT} base units (human size needs size_decimals)");
    println!("  price            : {PRICE_TICKS} ticks (human price needs price_decimals)");
    println!("  reduce_only      : false");
    println!("  trigger_price    : 0 (plain limit orders carry none)");
    println!("  order expiry     : now + {EXPIRY_MS} ms ({EXPIRY_MS} / 1000 s from submission)");
    println!();
    println!(
        "  human price/size : NOT derived here. `price_decimals` and `size_decimals` are per-market
                      and this example reads them live from orderBookDetails(market {MARKET_INDEX}).
                      That call is the one step a dry run cannot do without the venue, and the
                      values are deliberately not guessed — a hard-coded /100 was 10x off on
                      this market before."
    );
    println!("  after a submit   : the example reads accountActiveOrders(market {MARKET_INDEX}) and prints
                      the exchange order_index, which is the key spot_cancel needs. A post-only
                      order that would cross is REJECTED by the venue, not filled.");
    println!();
    println!("done: nothing was signed or sent.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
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
    println!(">> RESTING POST-ONLY BUY (perps market {MARKET_INDEX} by default)");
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

    // The tick size is per market, so the human price can only be printed after asking which
    // market this is. Hard-coding /100 here was wrong for every market without two decimals.
    let details = client.get_order_book_details(MARKET_INDEX as u32).await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(2));
    let price_scale = 10f64.powi(price_decimals as i32);
    let size_decimals = u32::from(details.size_decimals.unwrap_or(4));
    let human_price = PRICE_TICKS as f64 / price_scale;
    let human_size = BASE_AMOUNT as f64 / 10f64.powi(size_decimals as i32);

    // Post-only is a resting order, so it needs a non-zero expiry
    // (0 is only valid for immediate-or-cancel market orders).
    let order_expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64
        + EXPIRY_MS;

    println!("Creating a resting post-only buy order:");
    println!(
        "  Market Index: {MARKET_INDEX} ({} / {:?})",
        details.symbol.as_deref().unwrap_or("?"),
        details
            .market_type
            .as_deref()
            .unwrap_or("unknown market type")
    );
    println!("  Base Amount: {BASE_AMOUNT} units = {human_size} @ size_decimals {size_decimals}");
    println!("  Price: {PRICE_TICKS} ticks = ${human_price} @ price_decimals {price_decimals}");
    println!("  Order Type: post-only limit (rests only, never takes)");
    println!("  Expiry: {} ms from now, i.e. 1 hour", EXPIRY_MS);
    println!();

    let order = CreateOrderTx::new(
        MARKET_INDEX,
        CLIENT_ORDER_INDEX,
        BASE_AMOUNT,
        PRICE_TICKS,
        false, // is_ask = false -> buy
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_POST_ONLY,
        false, // reduce_only
        0,     // trigger_price: plain limit orders carry none
        order_expiry,
    );

    let response = match client.create_order(order).await {
        Ok(response) => response,
        Err(e) => {
            println!("ERROR: {e}");
            println!("NO order was placed.");
            println!(
                "If the request may have reached the sequencer (timeout, dropped connection), \
                 check `accountActiveOrders` for market {MARKET_INDEX} before retrying — a \
                 rejected submit leaves nothing behind, an unanswered one might not."
            );
            return Err(format!("submit failed: {e}").into());
        }
    };

    let code = response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        println!("FAILED - Code: {code}");
        println!("{}", serde_json::to_string_pretty(&response)?);
        println!("NO order was placed: the exchange rejected the order, nothing is resting.");
        return Err(format!("create_order rejected with code {code}").into());
    }

    println!("SUCCESS - resting post-only buy submitted.");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();
    println!("  client_order_index: {CLIENT_ORDER_INDEX} (set in this file, not the cancel key)");

    // The cancel endpoint takes the exchange order index, so look it up rather than guessing.
    match client
        .get_account_active_orders(account_index, Some(MARKET_INDEX as u32), Some(100), None)
        .await
    {
        Ok(page) => match page
            .items
            .iter()
            .find(|o| o.client_order_index == Some(CLIENT_ORDER_INDEX as u64))
        {
            Some(order) => {
                println!(
                    "  exchange order_index: {} -> THIS IS THE CANCEL KEY",
                    order.order_index
                );
                println!();
                println!(
                    "This order rests until it is filled or expires, and nothing here cancels it \
                     for you. Cancel it with spot/cancel.rs:\n  RUN_LIVE_ORDERS=true \
                     ORDER_BOOK_INDEX={MARKET_INDEX} CANCEL_ORDER_INDEX={} \\\n    cargo run -p \
                     api-client --example spot_cancel",
                    order.order_index
                );
            }
            None => {
                println!();
                println!(
                    "WARNING: the submit was accepted but no active order with \
                     client_order_index {CLIENT_ORDER_INDEX} is visible on market {MARKET_INDEX} \
                     yet. It may have filled immediately or not be indexed yet. Check \
                     `accountActiveOrders` before placing another order."
                );
            }
        },
        Err(e) => {
            println!();
            println!(
                "WARNING: could not list active orders ({e}), so the exchange order_index is \
                 unknown. Look it up in `accountActiveOrders` (market {MARKET_INDEX}, \
                 client_order_index {CLIENT_ORDER_INDEX}) and cancel it with spot/cancel.rs."
            );
        }
    }

    Ok(())
}
