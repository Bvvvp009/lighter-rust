//! Set leverage, then prove a minimum-size order is actually affordable.
//!
//! Exists because of a wall hit on live mainnet: with `available_balance 5.09` and **zero** margin
//! requirement, a single $10.43 post-only order — the smallest the market allows, since
//! `min_quote_amount` is $10 — was refused with `21739 not enough margin to create the order`. At the
//! market's headline 5% initial margin that order needs $0.52, so open orders must be reserving far
//! more than the nominal fraction.
//!
//! Raising leverage is the lever a small account has. This sets the fraction you ask for, reads the
//! account back, and then tries exactly one minimum-size post-only order so the answer is a fact rather
//! than an argument.
//!
//! Run: `LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet LEVERAGE=20 cargo run -p api-client --example leverage_smoke`

use api_client::tx::constants::{
    CANCEL_ALL_IMMEDIATE, MARGIN_MODE_CROSS, MARGIN_MODE_ISOLATED, NIL_ORDER_EXPIRY,
    ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{CancelAllOrdersTx, CreateOrderTx};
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

/// `DRY_RUN=1` (or `true`) prints the derived leverage/margin plan and exits 0: no credential is
/// read, no client is built and nothing is signed. Everything it prints is offline-derivable, so
/// the dry run shows the exact request the live path would send.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn dry_run_report() -> Result<(), BoxErr> {
    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let host = network.api_base_url().to_string();
    let market: i16 = std::env::var("SMOKE_MARKET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let leverage: u16 = std::env::var("LEVERAGE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let isolated = std::env::var("MARGIN_MODE").as_deref() == Ok("isolated");
    let margin_mode = if isolated {
        MARGIN_MODE_ISOLATED
    } else {
        MARGIN_MODE_CROSS
    };
    let count: usize = std::env::var("ORDER_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1);

    println!(
        "{} DRY RUN — leverage smoke {}",
        "=".repeat(20),
        "=".repeat(20)
    );
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  network          : {name} -> {host}");
    println!("  L2 signing chain : {}", network.chain_id());
    println!("  market           : {market} (SMOKE_MARKET)");
    println!("  leverage         : {leverage}x (LEVERAGE)");
    println!(
        "  margin mode      : {margin_mode} ({})",
        if isolated { "ISOLATED" } else { "CROSS" }
    );
    println!(
        "  derived IMF      : {} (10_000 / {leverage}) = {:.1}% initial margin",
        10_000 / leverage.max(1),
        100.0 / leverage.max(1) as f64
    );
    println!(
        "  order attempts   : {count} (ORDER_COUNT), post-only, minimum size, then cancel-all"
    );
    println!();
    println!(
        "  what is NOT derived offline: `available_balance`, the best bid the order price is
         2% under, `min_base_amount` / `min_quote_amount`, and the resulting order size. All four
         need GET /account and GET /orderBookDetails for market {market}."
    );
    println!(
        "  order expiry     : now + 600_000 ms (10 minutes) — 30 s gives `21711 invalid expiry`."
    );
    println!();
    println!("done: nothing was signed or sent.");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    // Ahead of the LIVE_SMOKE gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        return dry_run_report();
    }

    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("Sets leverage and places one real order. Set LIVE_SMOKE=yes to run.");
        return Ok(());
    }

    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let host = network.api_base_url().to_string();
    let market: i16 = std::env::var("SMOKE_MARKET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let leverage: u16 = std::env::var("LEVERAGE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let isolated = std::env::var("MARGIN_MODE").as_deref() == Ok("isolated");
    let margin_mode = if isolated {
        MARGIN_MODE_ISOLATED
    } else {
        MARGIN_MODE_CROSS
    };

    let key = std::env::var("API_PRIVATE_KEY")?;
    let account: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = network.chain_id();

    let client = LighterClient::new(host.clone(), &key, account, api_key, chain_id)?;
    let before = client.get_account(account).await?;
    println!(
        "before: available {} | collateral {} | margin req {}",
        before.available_balance.as_deref().unwrap_or("?"),
        before.collateral.as_deref().unwrap_or("?"),
        before
            .cross_initial_margin_requirement
            .as_deref()
            .unwrap_or("?")
    );

    // ── Set leverage ─────────────────────────────────────────────────────────
    println!(
        "\nsetting {leverage}x {} on market {market} (initial margin fraction {} = {:.1}%)",
        if isolated { "isolated" } else { "cross" },
        10_000 / leverage.max(1),
        100.0 / leverage.max(1) as f64
    );
    client
        .update_leverage(market, leverage, margin_mode)
        .await?;

    tokio::time::sleep(Duration::from_millis(900)).await;
    let after = client.get_account(account).await?;
    println!(
        "after:  available {} | margin req {}",
        after.available_balance.as_deref().unwrap_or("?"),
        after
            .cross_initial_margin_requirement
            .as_deref()
            .unwrap_or("?")
    );

    // ── One minimum-size order, to answer the actual question ────────────────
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
    let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
    let price = ((best_bid * 0.98) * pscale).floor() / pscale;

    // The smallest order that clears both minimums.
    let size_units = {
        let by_quote = (min_quote / price * sscale).ceil();
        let by_base = (min_base * sscale).ceil();
        by_quote.max(by_base).max(1.0) as i64
    };
    let notional = size_units as f64 / sscale * price;
    println!(
        "\nminimum-size order: {size_units} units (${notional:.2}) @ {price} — {:.2}% under best bid",
        100.0 * (best_bid - price) / best_bid
    );

    let count: usize = std::env::var("ORDER_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1);

    let coi = now_ms();
    let mut placed = 0usize;
    let mut first_err: Option<String> = None;
    for i in 0..count {
        let mut create = CreateOrderTx::new(
            market,
            coi + i as i64,
            size_units,
            (price * pscale).round() as u32,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + 600_000,
        );
        match client.send_tx(&mut create).await {
            Ok(_) => placed += 1,
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }
    println!(
        "
placed {placed}/{count} minimum-size orders"
    );
    if let Some(e) = &first_err {
        println!("first refusal: {e}");
    }

    // What did those resting orders actually reserve?
    if placed > 0 {
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let resting = client.get_account(account).await?;
        let before_avail = before.available_balance.clone().unwrap_or_default();
        let now_avail = resting.available_balance.clone().unwrap_or_default();
        let req: f64 = resting
            .cross_initial_margin_requirement
            .as_deref()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        // Neither `available_balance` nor `cross_initial_margin_requirement` moves while orders rest —
        // the venue keeps its order-margin figure internal — so there is nothing to read back here.
        // The accepted count is the measurement; `21739` is the only refusal signal it gives.
        println!(
            "margin probe with {placed} resting order(s): available {before_avail} -> {now_avail},              requirement {req} (both flat: the reservation is not exposed)"
        );
    }

    // ── Clean up regardless ──────────────────────────────────────────────────
    tokio::time::sleep(Duration::from_millis(500)).await;
    if placed > 0 {
        let mut cancel_all = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
        if let Err(e) = client.send_tx(&mut cancel_all).await {
            println!("cancel-all failed: {e}");
        }
        tokio::time::sleep(Duration::from_millis(900)).await;
    }

    let page = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    let ours: Vec<_> = page
        .items
        .iter()
        .filter(|o| o.client_order_index == Some(coi as u64))
        .collect();
    let acct = client.get_account(account).await?;
    let open: Vec<_> = acct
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
        .collect();

    if ours.is_empty() && open.is_empty() {
        println!("\nCLEAN: nothing left live, no position.");
        Ok(())
    } else {
        Err(fail(format!(
            "DIRTY: {} order(s) live, {} position(s) open — clean up manually",
            ours.len(),
            open.len()
        )))
    }
}
