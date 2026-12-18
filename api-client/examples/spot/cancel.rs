//! Cancel **one** resting order by `(market index, exchange order index)`.
//!
//! `cancel_order` takes the exchange `order_index`, which is **not** the `client_order_index` an
//! order is submitted with. `spot/buy.rs` submits with `client_order_index = 1001`; the exchange
//! assigns a different `order_index` and prints it. Cancelling `1001` therefore cancels nothing,
//! which is why this example resolves the real index instead of trusting the number in the key:
//!
//! * `ORDER_BOOK_INDEX` — market index the order rests on (default `1`, perps BTC, the market
//!   `spot/buy.rs` posts on).
//! * `ORDER_INDEX` — an explicit **exchange** `order_index` (`accountActiveOrders[].order_index`).
//!   When set it is used as-is (and printed as such), but it is still confirmed to be resting
//!   before the cancel is sent; it is *not* a client order index.
//! * `CANCEL_ORDER_INDEX` — a `client_order_index` to look up (default `1001`, the value
//!   `spot/buy.rs` submits with). The exchange index is read from `accountActiveOrders` on that
//!   market. If nothing matches, this example prints what it did find and exits non-zero: a cancel
//!   example that cancels nothing is a failure.
//!
//! A failed cancel, or an order still listed after the cancel, also exits non-zero — the order is
//! still resting, and exiting 0 would tell a script otherwise.
//!
//! Run: `RUN_LIVE_ORDERS=true cargo run -p api-client --example spot_cancel`
//! Or:  `RUN_LIVE_ORDERS=true ORDER_BOOK_INDEX=1 ORDER_INDEX=<exchange order_index> ...`

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;
use std::time::Duration;

/// `spot/buy.rs` submits with this `client_order_index`; it is *not* the cancel key.
const DEFAULT_CLIENT_ORDER_INDEX: i64 = 1001;

/// `DRY_RUN=1` (or `true`) prints how the cancel target would be resolved and exits 0: no
/// credential is read, no client is built and nothing is signed. The exchange `order_index` of a
/// resting order only exists on the venue, so the dry run names the lookup rather than inventing it.
fn dry_run_requested() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn env_opt(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn market_index_from_env() -> i16 {
    env_opt("ORDER_BOOK_INDEX")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

fn dry_run_report() {
    let market_index = market_index_from_env();
    let explicit = env_opt("ORDER_INDEX");
    let client_index = env_opt("CANCEL_ORDER_INDEX");
    let client_index = client_index.unwrap_or_else(|| DEFAULT_CLIENT_ORDER_INDEX.to_string());

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — CANCEL ONE RESTING ORDER");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  market index     : {market_index} (ORDER_BOOK_INDEX; 1 = perps BTC, what spot/buy.rs posts on)");
    match explicit.as_deref() {
        Some(raw) => {
            println!("  cancel target    : order_index {raw} (ORDER_INDEX, taken verbatim)");
            println!(
                "                     this is an EXCHANGE order_index, not a client_order_index;"
            );
            println!(
                "                     it is confirmed against accountActiveOrders before the cancel"
            );
            println!(
                "                     CANCEL_ORDER_INDEX={client_index} is ignored while ORDER_INDEX is set"
            );
        }
        None => {
            println!("  client_order_index: {client_index} (CANCEL_ORDER_INDEX)");
            println!("  cancel target    : resolved live from");
            println!(
                "                     GET /api/v1/accountActiveOrders?account_index=..&market_id={market_index}"
            );
            println!(
                "                     -> the order_index of the row whose client_order_index is {client_index}"
            );
            println!("                     no match -> print what is resting and exit non-zero");
        }
    }
    println!(
        "  submit path      : CancelOrderTx(market {market_index}, order_index) -> L2-signed POST sendTx"
    );
    println!(
        "  after the cancel : accountActiveOrders is re-read; an order still listed is a failure"
    );
    println!(
        "                     (non-zero exit), because a cancel example must cancel something"
    );
    println!();
    println!("done: nothing was signed or sent.");
}

/// Resolve the exchange `order_index` the cancel endpoint wants, and confirm it is resting.
///
/// `ORDER_INDEX` is taken verbatim as the exchange index; otherwise `client_order_index` is looked
/// up on the market. Either way the row must actually be in `accountActiveOrders` — a cancel of an
/// order that is not there cancels nothing, and a 200 that removes nothing is not a success.
async fn resolve_order_index(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
) -> Result<i64, Box<dyn std::error::Error>> {
    let page = client
        .get_account_active_orders(account_index, Some(market_index as u32), Some(100), None)
        .await
        .map_err(|e| {
            format!(
                "could not list active orders on market {market_index} ({e}) — the resting order \
                 this cancel would target is unconfirmed, so nothing was cancelled."
            )
        })?;

    let explicit = env_opt("ORDER_INDEX");
    let explicit_index = match explicit.as_deref() {
        Some(raw) => Some(
            raw.parse::<i64>()
                .map_err(|_| format!("ORDER_INDEX={raw:?} is not an integer"))?,
        ),
        None => None,
    };

    let found = match explicit_index {
        Some(order_index) => {
            println!(
                "Using explicit ORDER_INDEX={order_index} as the EXCHANGE order_index (not a \
                 client_order_index)."
            );
            page.items.iter().find(|o| o.order_index == order_index)
        }
        None => {
            let wanted = client_order_index as u64;
            page.items
                .iter()
                .find(|o| o.client_order_index == Some(wanted))
        }
    };

    if let Some(order) = found {
        println!(
            "Confirmed resting on market {market_index}: exchange order_index {} \
             (client_order_index {:?}, {} @ {}, is_ask={}).",
            order.order_index,
            order.client_order_index,
            order
                .remaining_base_amount
                .as_deref()
                .unwrap_or(&order.base_amount),
            order.price,
            order.is_ask
        );
        return Ok(order.order_index);
    }

    match explicit_index {
        Some(order_index) => println!(
            "NOTHING TO CANCEL: no active order on market {market_index} has exchange \
             order_index {order_index}."
        ),
        None => println!(
            "NOTHING TO CANCEL: no active order on market {market_index} has \
             client_order_index {client_order_index}."
        ),
    }
    println!(
        "  {} active order(s) are resting on market {market_index}:",
        page.items.len()
    );
    for order in page.items.iter().take(10) {
        println!(
            "    order_index {} | client_order_index {:?} | {} @ {} | is_ask={}",
            order.order_index,
            order.client_order_index,
            order
                .remaining_base_amount
                .as_deref()
                .unwrap_or(&order.base_amount),
            order.price,
            order.is_ask
        );
    }
    if page.items.len() > 10 {
        println!("    ... {} more", page.items.len() - 10);
    }
    Err(match explicit_index {
        Some(order_index) => format!(
            "no order to cancel: market {market_index} holds no resting order with exchange \
             order_index {order_index}. Nothing was sent; pick one of the order_index values \
             listed above (an order that is still pending may not be listed yet — re-check \
             accountActiveOrders)."
        ),
        None => format!(
            "no order to cancel: market {market_index} holds no order with client_order_index \
             {client_order_index}. Rest one first (spot/buy.rs), set CANCEL_ORDER_INDEX to a \
             client index that is actually resting, or pass ORDER_INDEX=<exchange order_index> \
             from the list above. Nothing was sent."
        ),
    }
    .into())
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
            "refusing to run: this example cancels a real order. Set RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    println!("{}", "=".repeat(80));
    println!(">> CANCEL ONE RESTING ORDER");
    println!("{}", "=".repeat(80));
    println!();

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;
    let market_index = market_index_from_env();
    let client_order_index: i64 = env_opt("CANCEL_ORDER_INDEX")
        .map(|raw| raw.parse())
        .transpose()?
        .unwrap_or(DEFAULT_CLIENT_ORDER_INDEX);

    println!("Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!("  Market Index: {}", market_index);
    println!("  Client order index (lookup key): {}", client_order_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    let order_index =
        resolve_order_index(&client, account_index, market_index, client_order_index).await?;

    println!();
    println!("Cancelling exchange order_index {order_index} on market {market_index}...");
    println!();

    let response = match client.cancel_order(market_index, order_index).await {
        Ok(response) => response,
        Err(e) => {
            println!("ERROR: {e}");
            println!(
                "The cancel was NOT confirmed. Check `accountActiveOrders` for market \
                 {market_index}: the order may still be resting."
            );
            return Err(format!("cancel_order failed: {e}").into());
        }
    };

    let code = response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        println!("FAILED - Code: {code}");
        println!("{}", serde_json::to_string_pretty(&response)?);
        println!(
            "The order is probably still resting. Re-check `accountActiveOrders` for market \
             {market_index} before treating it as cancelled."
        );
        return Err(format!("cancel_order rejected with code {code}").into());
    }

    println!("SUCCESS - cancel submitted for order_index {order_index} on market {market_index}.");
    println!("{}", serde_json::to_string_pretty(&response)?);

    // Confirm the order left the book: a 200 with the order still listed is not a cancelled order.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let after = client
        .get_account_active_orders(account_index, Some(market_index as u32), Some(100), None)
        .await;
    match after {
        Ok(page) if page.items.iter().any(|o| o.order_index == order_index) => {
            println!();
            println!(
                "WARNING: order_index {order_index} is STILL listed in accountActiveOrders on \
                 market {market_index} one second after the cancel was accepted. Either it was not \
                 cancelled or the read lags — re-check before treating it as cancelled."
            );
            return Err(format!(
                "order_index {order_index} on market {market_index} is still active after the \
                 cancel; re-check accountActiveOrders"
            )
            .into());
        }
        Ok(_) => println!(
            "VERIFIED: order_index {order_index} is no longer listed in accountActiveOrders on \
             market {market_index}."
        ),
        Err(e) => println!(
            "VERIFIED (weakly): the cancel was accepted with code 200, but accountActiveOrders \
             could not be re-read ({e}), so the disappearance is unconfirmed."
        ),
    }

    Ok(())
}
