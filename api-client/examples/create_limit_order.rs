//! Create a limit order, then cancel it — a self-cleaning live cycle.
//!
//! LIVE: this places a real order on Lighter and cancels it. It only runs when
//! `RUN_LIVE_ORDERS=true` is set; otherwise it fetches the market data, signs
//! the tx offline and prints the payload without sending.
//!
//! The order is sent **post-only** — `ORDER_TYPE_LIMIT` with
//! `TIME_IN_FORCE_POST_ONLY`, the same pairing `ws_live_smoke` and
//! `exit_paths_smoke` use for their resting bids. The point of this example is a
//! bid that rests below the best bid, so it can never cross; post-only makes the
//! venue enforce that instead of trusting the arithmetic — a post-only order that
//! would cross is rejected rather than allowed to take.
//!
//! ## Which API key
//!
//! Post-only transactions work with a **maker-only** API key. Anything that can
//! take liquidity — market or IOC orders, modify-order, leverage updates — needs
//! the account's **full** key and is refused `62007 maker-only api key can only
//! send 0ms delay transactions` on a maker-only one. A plain GTT limit order is
//! treated as a possible taker and hits that refusal even when its price could
//! never cross, which is why this example sends post-only.
//!
//! `23000 Too Many Requests!: Not enough volume quota` is a venue quota refusal,
//! not a bug in the derivation: the account has no remaining volume allowance for
//! that key. The run still cleans up and leaves nothing resting.
//!
//! The price and size are **derived at submit time** — never hard-coded. The
//! bid rests `BID_DISTANCE` below the live best bid (strictly under it, so it
//! cannot cross) and the size clears the market's `min_base_amount` and
//! `min_quote_amount` from `orderBookDetails`, with headroom so tick rounding
//! cannot land under either. The old constants (`base 10 @ price 100`) were
//! $0.001 of notional on market 1, and the venue refused every attempt:
//! `[21706] invalid order base or quote amount`.
//!
//! Whatever the submit does, the run reads the exchange `order_index` back and
//! cancels whatever is resting before returning; when cancellation cannot be
//! confirmed it says `CLEANUP FAILED` explicitly instead of exiting quietly.
//!
//! ```bash
//! RUN_LIVE_ORDERS=true cargo run -p api-client --example create_limit_order
//! ```

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::{ApiError, LighterClient};
use std::time::Duration;

/// How far below the live best bid the resting bid sits. A few percent: far
/// enough not to fill during the run, close enough to be an obviously valid
/// price on any liquid market.
const BID_DISTANCE: f64 = 0.03;
/// Headroom on the `min_quote_amount` leg of the size computation. The size is
/// rounded up to the market's tick grid afterwards, and the venue enforces the
/// quote minimum exactly (`21706` otherwise).
const QUOTE_HEADROOM: f64 = 1.05;

/// Read the exchange `order_index` back for our `client_order_index` from
/// `accountActiveOrders`, polling briefly — the create ack often carries only a
/// tx hash, and the cancel endpoint needs the exchange index.
async fn find_order_index(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
    attempts: u32,
) -> Option<i64> {
    for _ in 0..attempts {
        if let Ok(page) = client
            .get_account_active_orders(account_index, Some(market_index as u32), Some(100), None)
            .await
        {
            if let Some(order) = page
                .items
                .iter()
                .find(|o| o.client_order_index == Some(client_order_index as u64))
            {
                return Some(order.order_index);
            }
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    None
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let market_index: i16 = std::env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let run_live = std::env::var("RUN_LIVE_ORDERS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;

    // ── Derive price and size from live data ─────────────────────────────────
    // Hard-coded numbers here were how this example ended up offering $0.001 of
    // notional and being refused `21706` on every run.
    let details = client.get_order_book_details(market_index as u32).await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(2));
    let size_decimals = u32::from(details.size_decimals.unwrap_or(4));
    let price_scale = 10f64.powi(price_decimals as i32);
    let size_scale = 10f64.powi(size_decimals as i32);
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
    // Floor to the tick grid so the price is representable, and stay strictly
    // below the best bid: a bid at or above it would cross the book.
    let limit_price_real = ((best_bid * (1.0 - BID_DISTANCE)) * price_scale).floor() / price_scale;
    if !(limit_price_real > 0.0 && limit_price_real < best_bid) {
        return Err(format!(
            "derived bid {limit_price_real} is not a resting price under best bid {best_bid}"
        )
        .into());
    }
    let limit_price = u32::try_from((limit_price_real * price_scale).round() as i64)?;

    // Smallest size that clears BOTH venue minimums at the derived price.
    let base_amount = (((min_quote * QUOTE_HEADROOM) / limit_price_real * size_scale).ceil())
        .max((min_base * size_scale).ceil())
        .max(1.0) as i64;
    let notional = base_amount as f64 / size_scale * limit_price_real;

    // A client-chosen id for this order (must be unique within the account).
    let client_order_index = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;

    // Good-till-time and post-only orders require a non-zero `order_expiry`
    // (0 is only legal for immediate-or-cancel): the exchange drops the order at
    // this time, so even a forgotten cancel cannot leave it resting for ever.
    let order_expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64
        + 3_600_000;

    println!("Derived from the live book (no hard-coded price or size):");
    println!(
        "  market {market_index} ({}), price_decimals {price_decimals}, size_decimals {size_decimals}",
        details.symbol.as_deref().unwrap_or("?")
    );
    println!(
        "  best bid {best_bid} -> bid {limit_price_real} ({:.2}% below, {limit_price} ticks)",
        100.0 * (best_bid - limit_price_real) / best_bid
    );
    println!(
        "  size {base_amount} units = {} (min_base {min_base}), notional ~${notional:.2} (min_quote {min_quote})",
        base_amount as f64 / size_scale
    );
    println!();

    let order = CreateOrderTx::new(
        market_index,
        client_order_index,
        base_amount,
        limit_price,
        false, // buy
        ORDER_TYPE_LIMIT,
        // Post-only: the exchange rejects the order rather than taking liquidity, so the bid
        // cannot fill here — and a maker-only API key may send it.
        TIME_IN_FORCE_POST_ONLY,
        false, // not reduce-only
        0,     // no trigger
        order_expiry,
    );

    if !run_live {
        // Sign offline without sending (dummy nonce), with the derived values.
        let signed = client.key_manager().sign(&order.message_hash(chain_id))?;
        println!("signed (not sent), sig bytes = {}", signed.len());
        println!("Re-run with RUN_LIVE_ORDERS=true to submit and cancel.");
        return Ok(());
    }

    // ── Create, then cancel whatever is resting — never exit without trying ──
    let create_result = client.create_order(order).await;
    match &create_result {
        Ok(resp) => println!("create_order: {}", serde_json::to_string_pretty(resp)?),
        Err(e) => println!("create_order failed: {e}"),
    }
    let created = matches!(
        &create_result,
        Ok(resp) if resp["code"].as_i64().unwrap_or_default() == 200
    );

    // Resolve the exchange order index: from the ack when it carries one,
    // otherwise read it back. A local validation failure means nothing was ever
    // sent; anything else (acceptance, venue refusal, timeout) may have left an
    // order resting, so it is polled for before this run returns.
    let attempts = match &create_result {
        Ok(_) => 10,
        Err(ApiError::Validation(_)) => 0,
        Err(_) => 4,
    };
    let from_ack = create_result
        .as_ref()
        .ok()
        .and_then(|r| r["order_index"].as_i64().or(r["index"].as_i64()));
    let resting = match from_ack {
        Some(index) => Some(index),
        None => {
            find_order_index(
                &client,
                account_index,
                market_index,
                client_order_index,
                attempts,
            )
            .await
        }
    };

    match resting {
        Some(order_index) => match client.cancel_order(market_index, order_index).await {
            Ok(cancel) if cancel["code"].as_i64().unwrap_or_default() == 200 => {
                if created {
                    println!("cancel_order: {}", serde_json::to_string_pretty(&cancel)?);
                } else {
                    println!("cleanup cancelled order {order_index}");
                }
            }
            Ok(cancel) => {
                println!(
                    "CLEANUP FAILED: order {order_index} is still live — cancel manually (cancel answered code {})",
                    cancel["code"].as_i64().unwrap_or_default()
                );
            }
            Err(e) => {
                println!(
                    "CLEANUP FAILED: order {order_index} is still live — cancel manually ({e})"
                );
            }
        },
        None if created => {
            eprintln!(
                "could not find order index for client_order_index {client_order_index}; cancel manually"
            );
        }
        None => {
            println!("no resting order found — nothing to cancel.");
        }
    }

    if !created {
        let reason = match &create_result {
            Ok(resp) => format!(
                "create_order rejected with code {}",
                resp["code"].as_i64().unwrap_or_default()
            ),
            Err(e) => format!("submit failed: {e}"),
        };
        return Err(reason.into());
    }

    Ok(())
}
