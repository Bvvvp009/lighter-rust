//! Self-cleaning live order cycle (umbrella crate).
//!
//! LIVE: places one **post-only** bid derived from the live book (a few percent under the best
//! bid, so it rests unfilled), cancels what it created, and prints the account's final
//! `active_total`. The order carries a 10-minute expiry, so even an interrupted process cannot
//! leave it resting.
//!
//! # Why the price and size are derived, never hard-coded
//!
//! This example used to submit `size 10 @ price 100 ticks`. On a perp market that is a fraction of
//! a cent of notional and the venue refuses it `[21706] invalid order base or quote amount`: the
//! market enforces both a `min_base_amount` and a **$10 minimum quote notional**. So the shape is
//! computed at submit time from `orderBookDetails` (`price_decimals`, `size_decimals`,
//! `min_base_amount`, `min_quote_amount`) and the best bid from `orderBookOrders`, and the
//! derivation is printed before anything is sent.
//!
//! The order is **post-only**, not a plain limit. A plain GTT limit is treated as a possible taker
//! and is refused `62007 maker-only api key can only send 0ms delay transactions` on a maker-only
//! API key; post-only is legal there because the venue refuses a crossing price instead of taking
//! liquidity.
//!
//! # Gate — nothing happens unless `RUN_LIVE_ORDERS` is `1` or `true`
//!
//! The gate is the first thing `main` does, before dotenv, credential reads and any client
//! construction (same idiom as the `api-client` live examples: an explanatory line, then
//! `return Ok(())`). Without it the example exits 0 having placed nothing.
//!
//! `DRY_RUN=1` prints the **same derived values** the live path would compute — from documented
//! placeholders, since it fetches nothing — and exits 0 without credentials, without dotenv and
//! without touching the network.
//!
//! ```bash
//! # Dry run (no credentials, no network): prints the derivation and the order shape
//! DRY_RUN=1 cargo run -p lighter-sdk --example mainnet_live_order_cycle
//! # The real thing (places one resting order, cancels it, prints active_total)
//! RUN_LIVE_ORDERS=true cargo run -p lighter-sdk --example mainnet_live_order_cycle
//! ```

use lighter_sdk::api_client::Order;
use lighter_sdk::prelude::*;

/// How far below the live best bid the resting bid sits. A few percent: far enough not to fill
/// during the run, close enough to be an obviously valid price on any liquid market.
const BID_DISTANCE: f64 = 0.03;
/// Headroom on the `min_quote_amount` leg of the size computation. The size is rounded up to the
/// market's size grid afterwards, and the venue enforces the quote minimum exactly (`21706`
/// otherwise).
const QUOTE_HEADROOM: f64 = 1.05;

// ── Placeholders for the dry run ─────────────────────────────────────────────
//
// The dry run fetches nothing, so these stand in for the venue data the live path reads. Each one
// names the field it replaces; the values describe mainnet market 0 (ETH perp) so the dry-run
// derivation looks like a real one. The live path never uses them.
//
/// `GET /api/v1/orderBookOrders?market_id=<n>&limit=1` → `bids[0].price`.
const DRY_BEST_BID: f64 = 1481.85;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `price_decimals`.
const DRY_PRICE_DECIMALS: u32 = 2;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `size_decimals`.
const DRY_SIZE_DECIMALS: u32 = 4;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `min_base_amount`.
const DRY_MIN_BASE: f64 = 0.0020;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `min_quote_amount`.
const DRY_MIN_QUOTE: f64 = 10.0;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// `RUN_LIVE_ORDERS` / `DRY_RUN` semantics: `1` or `true`, case-insensitive.
fn env_truthy(key: &str) -> bool {
    matches!(std::env::var(key), Ok(v) if v == "1" || v.eq_ignore_ascii_case("true"))
}

fn now_ms() -> std::result::Result<i64, std::time::SystemTimeError> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64)
}

/// The order shape, derived from market data rather than from constants.
struct Derived {
    market_index: i16,
    symbol: String,
    price_decimals: u32,
    size_decimals: u32,
    min_base: f64,
    min_quote: f64,
    best_bid: f64,
    price_real: f64,
    price_ticks: u32,
    size_units: i64,
    notional: f64,
}

/// A post-only bid `BID_DISTANCE` under `best_bid`, with size rounded up to clear **both** venue
/// minimums. Pure arithmetic, so the dry run and the live path cannot disagree about it.
fn derive(
    market_index: i16,
    symbol: String,
    best_bid: f64,
    price_decimals: u32,
    size_decimals: u32,
    min_base: f64,
    min_quote: f64,
) -> std::result::Result<Derived, Box<dyn std::error::Error>> {
    let price_scale = 10f64.powi(price_decimals as i32);
    let size_scale = 10f64.powi(size_decimals as i32);

    // Floor to the tick grid so the price is representable, and stay strictly below the best bid:
    // a bid at or above it would cross the book (post-only would then refuse it, correctly).
    let price_real = ((best_bid * (1.0 - BID_DISTANCE)) * price_scale).floor() / price_scale;
    if !(price_real > 0.0 && price_real < best_bid) {
        return Err(format!(
            "derived bid {price_real} is not a resting price under best bid {best_bid}"
        )
        .into());
    }
    let price_ticks = u32::try_from((price_real * price_scale).round() as i64)?;

    // Smallest size that clears BOTH venue minimums at the derived price.
    let size_units = (((min_quote * QUOTE_HEADROOM) / price_real * size_scale).ceil())
        .max((min_base * size_scale).ceil())
        .max(1.0) as i64;
    let notional = size_units as f64 / size_scale * price_real;

    Ok(Derived {
        market_index,
        symbol,
        price_decimals,
        size_decimals,
        min_base,
        min_quote,
        best_bid,
        price_real,
        price_ticks,
        size_units,
        notional,
    })
}

/// Print the derivation, both minimums, and where the numbers came from.
fn print_derivation(derived: &Derived, source: &str) {
    let size_scale = 10f64.powi(derived.size_decimals as i32);
    println!("order derivation ({source}):");
    println!(
        "  market {} ({}), price_decimals {}, size_decimals {}",
        derived.market_index, derived.symbol, derived.price_decimals, derived.size_decimals
    );
    println!("  best bid {}", derived.best_bid);
    println!(
        "  bid {} ({:.2}% under best bid, {} ticks)",
        derived.price_real,
        100.0 * (derived.best_bid - derived.price_real) / derived.best_bid,
        derived.price_ticks
    );
    println!(
        "  size {} units = {} (min_base {}), notional ${:.2} (min_quote {})",
        derived.size_units,
        derived.size_units as f64 / size_scale,
        derived.min_base,
        derived.notional,
        derived.min_quote
    );
    println!(
        "  clears both minimums: base {} >= {} and quote ${:.2} >= {}",
        derived.size_units as f64 / size_scale,
        derived.min_base,
        derived.notional,
        derived.min_quote
    );
}

/// Every resting order on the account (all markets), following the cursor to the end. Used both to
/// find our own order when the submit reply carried no index and to report the final
/// `active_total`.
async fn read_active(
    client: &LighterClient,
    account_index: i64,
) -> std::result::Result<Vec<Order>, Box<dyn std::error::Error>> {
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = client
            .get_account_active_orders(account_index, None, Some(100), cursor.as_deref())
            .await?;
        all.extend(page.items);
        cursor = page.cursor.and_then(|c| c.next).filter(|s| !s.is_empty());
        if cursor.is_none() {
            break;
        }
    }
    Ok(all)
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // GATE — first statements of `main`, before dotenv, credential reads and client construction:
    // RUN_LIVE_ORDERS=1|true (case-insensitive) is what makes a real order possible.
    let run_live = env_truthy("RUN_LIVE_ORDERS");
    let dry_run = env_truthy("DRY_RUN");

    if dry_run {
        // Derived from placeholders: no dotenv, no credentials, no client, no socket.
        let market_index: i16 = env_or("ORDER_BOOK_INDEX", "0").parse()?;
        let coi = now_ms()?;
        let expiry = coi + 10 * 60 * 1000;
        let derived = derive(
            market_index,
            "ETH".to_string(),
            DRY_BEST_BID,
            DRY_PRICE_DECIMALS,
            DRY_SIZE_DECIMALS,
            DRY_MIN_BASE,
            DRY_MIN_QUOTE,
        )?;
        println!("DRY_RUN: no credentials read, nothing fetched, nothing sent.");
        print_derivation(
            &derived,
            "documented placeholders — the live path reads these fields from the venue",
        );
        println!(
            "  would submit: market={market_index} client_order_index={coi} post-only buy {} \
             units @ {} ticks, GTT, order_expiry={expiry}",
            derived.size_units, derived.price_ticks
        );
        return Ok(());
    }
    if !run_live {
        println!(
            "Places a real derived post-only bid, cancels it, then prints the final active_total. \
             Set RUN_LIVE_ORDERS=true to run, or DRY_RUN=1 to see the derivation offline."
        );
        return Ok(());
    }

    dotenv::dotenv().ok();

    let base_url = env_or("BASE_URL", "https://mainnet.zklighter.elliot.ai");
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let market_index: i16 = env_or("ORDER_BOOK_INDEX", "0").parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;

    // The venue drops the order at this timestamp even if this process dies — the last line of
    // defence against a stranded resting order.
    let coi = now_ms()?;
    let expiry = coi + 10 * 60 * 1000;

    // ── Derive price and size from live data ─────────────────────────────────
    let details = client.get_order_book_details(market_index as u32).await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(2));
    let size_decimals = u32::from(details.size_decimals.unwrap_or(4));
    let min_base: f64 = details
        .min_base_amount
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    let min_quote: f64 = details
        .min_quote_amount
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10.0);
    let book = client.get_order_book_orders(market_index, 1).await?;
    let best_bid: f64 = book
        .bids
        .first()
        .ok_or("no bids on this market")?
        .price
        .parse()?;
    let derived = derive(
        market_index,
        details.symbol.clone().unwrap_or_else(|| "?".to_string()),
        best_bid,
        price_decimals,
        size_decimals,
        min_base,
        min_quote,
    )?;
    print_derivation(&derived, "live orderBookDetails + orderBookOrders");

    let order = CreateOrderTx::new(
        market_index,
        coi,
        derived.size_units,
        derived.price_ticks,
        false,                   // is_ask: false = buy
        ORDER_TYPE_LIMIT,        // limit
        TIME_IN_FORCE_POST_ONLY, // maker-only-safe: refused if it would cross, never allowed to take
        false,                   // not reduce-only
        0,                       // no trigger price
        expiry,
    );
    println!(
        "create: market={market_index} client_order_index={coi} post-only buy {} units @ {} ticks \
         GTT, order_expiry={expiry}",
        derived.size_units, derived.price_ticks
    );

    let resp = client.create_order(order).await?;
    println!("create_order: code={}", resp["code"]);

    // Cancel exactly what this run created. Every path after a successful create goes through this
    // block and then through the final read below.
    let mut cancel_error: Option<String> = None;
    let mut target = resp["order_index"].as_i64().or(resp["index"].as_i64());
    if target.is_none() {
        // Reply carried no index: locate our order by client_order_index.
        let active = read_active(&client, account_index).await?;
        target = active
            .iter()
            .find(|o| o.client_order_index == Some(coi as u64))
            .map(|o| o.order_index);
    }
    match target {
        Some(idx) => match client.cancel_order(market_index, idx).await {
            Ok(c) => println!("cancel_order: code={}", c["code"]),
            Err(e) => cancel_error = Some(e.to_string()),
        },
        None => {
            cancel_error = Some(format!(
                "no active order with client_order_index={coi} found to cancel"
            ));
        }
    }

    // Final state, printed on every path: how many orders rest now, and whether ours is among them.
    let active = read_active(&client, account_index).await?;
    let ours_live = active
        .iter()
        .any(|o| o.client_order_index == Some(coi as u64));

    if let Some(err) = cancel_error {
        println!("active_total={}", active.len());
        return Err(format!(
            "cancel failed: {err} — order client_order_index={coi} may still be live; cancel it \
             by hand (the venue drops it at order_expiry={expiry})"
        )
        .into());
    }
    if ours_live {
        println!("active_total={}", active.len());
        return Err(format!(
            "order client_order_index={coi} is still active after cancel — cancel it by hand \
             (the venue drops it at order_expiry={expiry})"
        )
        .into());
    }
    println!("clean: order client_order_index={coi} cancelled");
    println!("active_total={}", active.len());
    Ok(())
}
