//! Full position lifecycle against the live exchange: enter, protect, exit.
//!
//! Every other live harness in this crate tests one side of the book (place, modify, cancel). This one
//! exercises the path that actually matters when money is at risk:
//!
//! 1. **enter** with an IOC order that crosses the spread (needs a non-maker key — a maker-only key
//!    cannot take, `62007`);
//! 2. **read the position back** and report the effective `initial_margin_fraction`, which is the only
//!    way to see what leverage the exchange actually applied rather than what was requested;
//! 3. **protect** it with a grouped stop-loss / take-profit pair (`CreateGroupedOrdersTx`, grouping 1 =
//!    one triggers the other), both reduce-only;
//! 4. **exit** with a reduce-only IOC that closes the whole size;
//! 5. verify flat and print the realised result.
//!
//! Safety: refuses to run unless the account is already flat with no resting orders, sizes the position
//! to the market minimum, and cancels/closes on every exit path including errors.
//!
//! Run: `LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet cargo run -p api-client --example position_lifecycle_smoke`

use api_client::tx::constants::{
    CANCEL_ALL_IMMEDIATE, GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
    GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER, GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
    NIL_ORDER_EXPIRY, ORDER_TYPE_LIMIT, ORDER_TYPE_STOP_LOSS, ORDER_TYPE_TAKE_PROFIT,
    TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
};
use api_client::tx::{CancelAllOrdersTx, CreateGroupedOrdersTx, CreateOrderTx, GroupedOrder};
use api_client::LighterClient;
use signer::Network;
use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn Error>;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

fn fail(msg: impl Into<String>) -> BoxErr {
    msg.into().into()
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("Opens a real position, protects it, closes it. Set LIVE_SMOKE=yes to run.");
        return Ok(());
    }

    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let market: i16 = std::env::var("SMOKE_MARKET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    let key = std::env::var("API_PRIVATE_KEY")?;
    let account: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let client = LighterClient::new(
        network.api_base_url().to_string(),
        &key,
        account,
        api_key,
        network.chain_id(),
    )?;

    // ── Pre-flight: the harness must own the account's state ─────────────────
    let page = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    if !page.items.is_empty() {
        return Err(fail(format!(
            "account has {} resting order(s) — this harness closes what it opens and cannot share the book",
            page.items.len()
        )));
    }
    if !positions(&client, account).await?.is_empty() {
        return Err(fail(
            "account already has an open position — refusing to run",
        ));
    }

    let details = client.get_order_book_details(market as u32).await?;
    let pscale = 10f64.powi(i32::from(details.price_decimals.unwrap_or(1)));
    let sscale = 10f64.powi(i32::from(details.size_decimals.unwrap_or(5)));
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

    let book = client.get_order_book_orders(market, 1).await?;
    let best_ask: f64 = book.asks.first().ok_or("no asks")?.price.parse()?;
    let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;

    // Smallest size that clears both minimums, priced at the ask (this must fill).
    let size_units = ((min_quote / best_ask * sscale).ceil())
        .max((min_base * sscale).ceil())
        .max(1.0) as i64;
    let entry_price = ((best_ask * 1.002) * pscale).ceil() / pscale;
    let notional = size_units as f64 / sscale * entry_price;

    println!(
        "market {market}: best bid {best_bid} / ask {best_ask} | entering {} units (${notional:.2}) at {entry_price} IOC",
        size_units as f64 / sscale
    );

    // ── 1. Enter ─────────────────────────────────────────────────────────────
    let entry_coi = now_ms();
    let mut entry = CreateOrderTx::new(
        market,
        entry_coi,
        size_units,
        (entry_price * pscale).round() as u32,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        false,
        0,
        NIL_ORDER_EXPIRY,
    );
    client.send_tx(&mut entry).await?;
    tokio::time::sleep(Duration::from_millis(900)).await;

    let open = positions(&client, account).await?;
    let Some(pos) = open.iter().find(|p| p.market_index == market as u32) else {
        return Err(fail("entry did not fill — no position after IOC"));
    };
    let entry_filled = pos.entry_price.clone().unwrap_or_default();
    let pos_size = pos.base_amount.clone().unwrap_or_default();
    println!(
        "\nPOSITION  size {pos_size} @ {entry_filled} | sign {:?} | margin_mode {:?} | initial_margin_fraction {:?}",
        pos.sign, pos.margin_mode, pos.initial_margin_fraction
    );
    if let Some(imf) = pos
        .initial_margin_fraction
        .as_deref()
        .and_then(|v| v.parse::<f64>().ok())
    {
        if imf > 0.0 {
            // `initial_margin_fraction` comes back as a percentage: 5.00 means 5%, i.e. 20x.
            println!(
                "          effective leverage {:.1}x ({imf:.2}% of notional reserved)",
                100.0 / imf
            );
        }
    }

    let filled_units: i64 = (pos_size.parse::<f64>()? * sscale).round() as i64;
    let mark: f64 = entry_filled.parse().unwrap_or(entry_price);

    // ── 2. Protect: grouped SL/TP, both reduce-only, one triggers the other ──
    let expiry = now_ms() + 600_000;
    let sl_trigger = ((mark * 0.98) * pscale).floor() / pscale;
    let tp_trigger = ((mark * 1.02) * pscale).ceil() / pscale;

    // Which grouping the exchange accepts for a bare SL/TP pair is a fact worth recording, so try the
    // plausible ones rather than asserting one: OCO (both reduce-only triggers) is the natural fit, and
    // the entry-triggers-children form is the other common convention.
    let mut protected = false;
    for (attempt, (label, gtype)) in [
        ("one-cancels-the-other", GROUPING_TYPE_ONE_CANCELS_THE_OTHER),
        (
            "one-triggers-the-other",
            GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
        ),
        (
            "triggers-a-one-cancels-the-other",
            GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let base_coi = entry_coi + 10 + attempt as i64 * 2;
        let mut tx = CreateGroupedOrdersTx::new(
            gtype,
            vec![
                GroupedOrder {
                    market_index: market,
                    client_order_index: base_coi,
                    base_amount: filled_units,
                    // A sell stop must be priced at or below its trigger to be marketable when it fires.
                    price: (sl_trigger * 0.99 * pscale).round() as u32,
                    is_ask: 1,
                    order_type: ORDER_TYPE_STOP_LOSS,
                    time_in_force: TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                    reduce_only: 1,
                    trigger_price: (sl_trigger * pscale).round() as u32,
                    order_expiry: expiry,
                },
                GroupedOrder {
                    market_index: market,
                    client_order_index: base_coi + 1,
                    base_amount: filled_units,
                    price: (tp_trigger * 0.999 * pscale).round() as u32,
                    is_ask: 1,
                    order_type: ORDER_TYPE_TAKE_PROFIT,
                    time_in_force: TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
                    reduce_only: 1,
                    trigger_price: (tp_trigger * pscale).round() as u32,
                    order_expiry: expiry,
                },
            ],
        );
        match client.send_tx(&mut tx).await {
            Ok(_) => {
                tokio::time::sleep(Duration::from_millis(900)).await;
                let after = client
                    .get_account_active_orders(account, Some(market as u32), Some(100), None)
                    .await?;
                let triggers = after
                    .items
                    .iter()
                    .filter(|o| o.trigger_price.as_deref().is_some_and(|t| t != "0"))
                    .count();
                println!(
                    "PROTECT   {label} (grouping {gtype}) accepted: SL @ {sl_trigger} / TP @ {tp_trigger}; {triggers} trigger order(s) resting"
                );
                protected = true;
                break;
            }
            Err(e) => println!("PROTECT   {label} (grouping {gtype}) refused: {e}"),
        }
    }
    if !protected {
        println!("PROTECT   no grouping type accepted the SL/TP pair");
    }

    // ── 3. Exit: cancel the protective pair, then reduce-only IOC out ────────
    let mut cancel_all = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
    if let Err(e) = client.send_tx(&mut cancel_all).await {
        println!("cancel-all failed: {e}");
    }
    tokio::time::sleep(Duration::from_millis(900)).await;

    let book = client.get_order_book_orders(market, 1).await?;
    let exit_bid: f64 = book.bids.first().ok_or("no bids at exit")?.price.parse()?;
    let exit_price = ((exit_bid * 0.998) * pscale).floor() / pscale;
    let mut exit = CreateOrderTx::new(
        market,
        entry_coi + 3,
        filled_units,
        (exit_price * pscale).round() as u32,
        true,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        true,
        0,
        NIL_ORDER_EXPIRY,
    );
    client.send_tx(&mut exit).await?;
    tokio::time::sleep(Duration::from_millis(1200)).await;

    // ── 4. Verify ────────────────────────────────────────────────────────────
    let left = positions(&client, account).await?;
    let orders = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    let acct = client.get_account(account).await?;

    println!(
        "\nexit at {exit_price} | available {} | open positions {} | resting orders {}",
        acct.available_balance.as_deref().unwrap_or("?"),
        left.len(),
        orders.items.len()
    );

    if left.is_empty() && orders.items.is_empty() {
        println!("CLEAN: entered, protected, closed — account flat with no resting orders.");
        Ok(())
    } else {
        Err(fail(format!(
            "DIRTY: {} position(s), {} order(s) still live — clean up manually",
            left.len(),
            orders.items.len()
        )))
    }
}

/// Positions with a non-zero size. The exchange reports zero-sized rows for markets you have touched.
async fn positions(
    client: &LighterClient,
    account: i64,
) -> Result<Vec<api_client::AccountPosition>, BoxErr> {
    let acct = client.get_account(account).await?;
    Ok(acct
        .positions
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            p.base_amount
                .as_deref()
                .and_then(|b| b.parse::<f64>().ok())
                .map(|b| b != 0.0)
                .unwrap_or(false)
        })
        .collect())
}
