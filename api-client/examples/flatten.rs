//! Close whatever position the account holds on one market, and prove it is flat.
//!
//! The WS smoke test flattens *orders*; this flattens **positions**. They are different failure
//! modes: an order can rest and be cancelled cleanly and still have left a fill behind, because the
//! market traded into a resting order before the cancel landed.
//!
//! Strategy, in order, because a maker-only API key cannot take liquidity:
//!   1. **Post-only, inside the spread** — the most aggressive price that cannot cross, so it becomes
//!      the best quote on the closing side and fills as soon as anyone trades there.
//!   2. Re-price by one tick each round, always staying strictly inside the spread. (Each round adds
//!      a new reduce-only order; the previous one is not cancelled mid-run. They cannot open or flip a
//!      position, and every one of them is cancelled by the cleanup below.)
//!   3. If it still will not fill, try **reduce-only IOC**. A maker-only key usually rejects this;
//!      if it accepts, the position closes immediately. Either way we report what happened.
//!
//! Every order is `reduce_only`, so this can never open or flip a position — the worst case is that
//! it leaves the existing position open, which the final check reports.
//!
//! Before the first order it reads the market's `min_base_amount` and `min_quote_amount` from
//! `orderBookDetails` and compares the position against both. A **dust** position is the one case
//! the reduce-only ladder cannot fix: no order the venue accepts is small enough to close it. That
//! is printed with both numbers and reported as **NOT FLAT** with a non-zero exit, because a
//! flatten example that leaves a position open and exits 0 is a trap for the next operator.
//!
//! Every resting order this run creates is tracked, and the cancel path runs on **every** exit,
//! including the ones that return early from an exchange error mid-loop. A quote that outlives the
//! process still reserves margin and can fill with nobody watching, so leftover orders are reported
//! rather than assumed gone.
//!
//! Run: `RUN_LIVE_ORDERS=true cargo run -p api-client --example flatten -- [market_index]`

use api_client::tx::constants::{
    ORDER_TYPE_LIMIT, TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::CreateOrderTx;
use api_client::LighterClient;
use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn Error>;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before 1970")
        .as_millis() as i64
}

/// The position on `market`, in base units and (when the venue reports it) USD value.
struct PositionSnapshot {
    /// Signed base units (positive = long).
    units: i64,
    /// USD value of the position as the venue reports it (`positions[].position_value`).
    notional: Option<f64>,
}

async fn position_snapshot(
    client: &LighterClient,
    account: i64,
    market: i16,
    size_scale: i64,
) -> Result<PositionSnapshot, BoxErr> {
    let acc = client.get_account(account).await?;
    for p in acc.positions.unwrap_or_default() {
        if p.market_index == market as u32 {
            // `position` is a human decimal string; the tx wants integer base units.
            let size: f64 = p
                .base_amount
                .as_deref()
                .unwrap_or("0")
                .parse()
                .unwrap_or(0.0);
            let units = (size * size_scale as f64).round() as i64;
            let long = p.sign.unwrap_or(1) >= 0;
            return Ok(PositionSnapshot {
                units: if long { units } else { -units },
                notional: p
                    .quote_amount
                    .as_deref()
                    .and_then(|value| value.parse::<f64>().ok())
                    .map(f64::abs),
            });
        }
    }
    Ok(PositionSnapshot {
        units: 0,
        notional: None,
    })
}

/// Signed position in base units (positive = long).
async fn position_units(
    client: &LighterClient,
    account: i64,
    market: i16,
    size_scale: i64,
) -> Result<i64, BoxErr> {
    Ok(position_snapshot(client, account, market, size_scale)
        .await?
        .units)
}

/// The order-size floor `orderBookDetails` reports for this market.
struct MarketLimits {
    /// Smallest base amount the venue accepts, in human units (`min_base_amount`).
    min_base: f64,
    /// Smallest notional the venue accepts (`min_quote_amount`), in quote units.
    min_quote: f64,
}

impl MarketLimits {
    /// `min_base_amount` in the integer base units the tx carries.
    fn min_base_units(&self, size_scale: i64) -> i64 {
        if self.min_base <= 0.0 {
            0
        } else {
            (self.min_base * size_scale as f64).ceil() as i64
        }
    }
}

/// Why this position cannot be closed by any order the venue will accept, if it cannot.
///
/// A position below `min_base_amount`, or worth less than `min_quote_amount`, is dust: every order
/// that would close it is rejected at submit, so the reduce-only ladder below cannot help.
async fn dust_reason(
    client: &LighterClient,
    market: i16,
    size_scale: i64,
    limits: &MarketLimits,
    snapshot: &PositionSnapshot,
) -> Result<Option<String>, BoxErr> {
    let units = snapshot.units.abs();
    if units == 0 {
        return Ok(None);
    }
    let size = units as f64 / size_scale as f64;

    let min_base_units = limits.min_base_units(size_scale);
    if min_base_units > 0 && units < min_base_units {
        return Ok(Some(format!(
            "position {size:.8} base units ({units} raw) is BELOW the market's min_base_amount \
             {} ({min_base_units} raw): every order small enough to close it is rejected",
            limits.min_base
        )));
    }

    if limits.min_quote > 0.0 {
        let notional = match snapshot.notional {
            Some(reported) => reported,
            None => {
                // The venue may omit `position_value`; the mid is the next best thing, and it is
                // read rather than assumed.
                let book = client.get_order_book_orders(market, 1).await?;
                let bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
                let ask: f64 = book.asks.first().ok_or("no asks")?.price.parse()?;
                size * (bid + ask) / 2.0
            }
        };
        if notional < limits.min_quote {
            return Ok(Some(format!(
                "position notional ${notional:.2} is BELOW the market's min_quote_amount ${:.2}: \
                 an order that small is rejected at submit",
                limits.min_quote
            )));
        }
    }

    Ok(None)
}

/// Cancel every order this run may have left resting, so no exit path can leak a live quote.
///
/// Returns the number of cancels that did not go through (including "could not list orders", which
/// means we cannot even tell what is still live).
async fn cancel_resting(
    client: &LighterClient,
    account: i64,
    market: i16,
    placed: &[i64],
) -> usize {
    if placed.is_empty() {
        return 0;
    }
    let active = match client
        .get_account_active_orders(account, Some(market as u32), Some(100), None)
        .await
    {
        Ok(page) => page.items,
        Err(e) => {
            println!(
                "  cleanup: COULD NOT LIST active orders ({e}) — orders on market {market} with \
                 client_order_index {placed:?} may still be resting; cancel them by hand"
            );
            return placed.len();
        }
    };

    let mut failures = 0;
    for client_order_index in placed {
        for order in active
            .iter()
            .filter(|order| order.client_order_index == Some(*client_order_index as u64))
        {
            match client.cancel_order(market, order.order_index).await {
                Ok(response) => {
                    let code = response["code"].as_i64().unwrap_or_default();
                    if code == 200 {
                        println!(
                            "  cleanup: cancelled resting order {} (client_order_index {client_order_index})",
                            order.order_index
                        );
                    } else {
                        println!(
                            "  cleanup: COULD NOT CANCEL order {} (code {code}) — it may still be \
                             live on market {market}",
                            order.order_index
                        );
                        failures += 1;
                    }
                }
                Err(e) => {
                    println!(
                        "  cleanup: COULD NOT CANCEL order {} ({e}) — it may still be live on \
                         market {market}",
                        order.order_index
                    );
                    failures += 1;
                }
            }
        }
    }
    failures
}

/// Close the position. Returns early on exchange errors; `placed` records every
/// `client_order_index` this run submitted so the caller can cancel leftovers on any exit path.
async fn close_position(
    client: &LighterClient,
    account: i64,
    market: i16,
    size_scale: i64,
    price_scale: f64,
    placed: &mut Vec<i64>,
) -> Result<(), BoxErr> {
    let tick = 1.0 / price_scale;

    let mut pos = position_units(client, account, market, size_scale).await?;
    if pos == 0 {
        println!("market {market}: already flat");
        return Ok(());
    }
    println!(
        "market {market}: position {:.5} base units ({}) — closing",
        pos as f64 / size_scale as f64,
        if pos > 0 { "long" } else { "short" }
    );

    // Closing side: sell to close a long, buy to close a short. Always reduce_only.
    let is_ask = pos > 0;
    let mut remaining = pos.abs();
    let mut coi = now_ms();

    for round in 1..=8 {
        let book = client.get_order_book_orders(market, 5).await?;
        let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
        let best_ask: f64 = book.asks.first().ok_or("no asks")?.price.parse()?;

        // Most aggressive price that cannot cross, nudged one tick INTO the spread each round.
        let price = if is_ask {
            (best_bid + tick * round as f64).min(best_ask)
        } else {
            (best_ask - tick * round as f64).max(best_bid)
        };
        let price_ticks = (price * price_scale).round() as u32;

        println!(
            "  round {round}: bid {best_bid} ask {best_ask} -> reduce-only {} {} @ {price} (post-only)",
            if is_ask { "SELL" } else { "BUY" },
            remaining as f64 / size_scale as f64
        );

        let mut tx = CreateOrderTx::new(
            market,
            coi,
            remaining,
            price_ticks,
            is_ask,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            true, // reduce_only: this can only shrink the position
            0,
            // Expiry in MILLISECONDS: now + 600_000 ms = 10 minutes from submission. That is how
            // long the order keeps working if this process dies right after the submit.
            now_ms() + 600_000,
        );
        placed.push(coi);
        coi += 1;
        match client.send_tx(&mut tx).await {
            Ok(_) => println!("    submitted"),
            Err(e) => println!("    submit rejected: {e}"),
        }

        // Wait for the position to shrink.
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(700)).await;
            pos = position_units(client, account, market, size_scale).await?;
            if pos == 0 {
                println!("  FLAT after round {round}");
                return Ok(());
            }
            if pos.abs() < remaining {
                remaining = pos.abs();
            }
        }
        println!("    still {} — repricing", remaining);
    }

    // Last resort: a reduce-only IOC. A maker-only key normally refuses to take liquidity.
    println!("  falling back to reduce-only IOC");
    let book = client.get_order_book_orders(market, 5).await?;
    let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
    let best_ask: f64 = book.asks.first().ok_or("no asks")?.price.parse()?;
    // Cross by a few ticks so it executes immediately if it is allowed at all.
    let price = if is_ask {
        best_bid - tick * 5.0
    } else {
        best_ask + tick * 5.0
    };
    let mut tx = CreateOrderTx::new(
        market,
        coi,
        remaining,
        (price * price_scale).round() as u32,
        is_ask,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
        true,
        0,
        0, // IOC requires order_expiry == 0
    );
    placed.push(coi);
    match client.send_tx(&mut tx).await {
        Ok(_) => println!("    IOC accepted"),
        Err(e) => println!("    IOC rejected (expected for a maker-only key): {e}"),
    }
    tokio::time::sleep(Duration::from_secs(2)).await;

    let final_pos = position_units(client, account, market, size_scale).await?;
    if final_pos == 0 {
        println!("FLAT");
        Ok(())
    } else {
        Err(format!(
            "NOT FLAT: market {market} still holds {} base units. A maker-only key may be unable to \
             take liquidity, so this position has to be closed by a taker-capable key or a resting \
             order that fills.",
            final_pos as f64 / size_scale as f64
        )
        .into())
    }
}

fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// `DRY_RUN=1` (or `true`) prints what this run would close and exit 0: no credential is read, no
/// client is built, no order is signed. The position itself can only come from `GET /account`, so
/// the dry run names that source — and accepts `DRY_RUN_POSITION` (a human decimal, e.g. `-0.015`)
/// as a stub so the per-round close plan can be proven offline instead of asserted.
fn dry_run_report(market: i16) -> Result<(), BoxErr> {
    let account =
        std::env::var("ACCOUNT_INDEX").unwrap_or_else(|_| "<unset — set ACCOUNT_INDEX>".into());
    let stub = std::env::var("DRY_RUN_POSITION").ok();

    println!("{} DRY RUN — flatten {}", "=".repeat(20), "=".repeat(20));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  market           : {market} (argv[1], default 1)");
    println!("  account          : {account} (ACCOUNT_INDEX)");
    println!(
        "  position source  : GET /api/v1/account -> positions[] where market_index == {market},"
    );
    println!("                     sign + base_amount, scaled by 10^size_decimals");
    println!(
        "  scale source     : GET /api/v1/orderBookDetails?market_id={market} -> size_decimals,"
    );
    println!("                     price_decimals (the tick size for the reprice steps)");
    println!();
    match stub.as_deref().map(str::trim) {
        Some(raw) if !raw.is_empty() => match raw.parse::<f64>() {
            Ok(0.0) => {
                println!("  stubbed position : {raw} -> 0 base units, so the live path prints");
                println!("                     \"market {market}: already flat\", submits nothing, and the");
                println!("                     cleanup has an empty order list — a clean exit 0");
            }
            Ok(size) => {
                let is_ask = size > 0.0;
                println!(
                    "  stubbed position : {raw} base units -> {} ({})",
                    if is_ask { "long" } else { "short" },
                    if is_ask {
                        "close with a reduce-only SELL"
                    } else {
                        "close with a reduce-only BUY"
                    }
                );
                let side = if is_ask { "SELL" } else { "BUY" };
                let price_rule = if is_ask {
                    "best_bid + tick*round, capped at best_ask"
                } else {
                    "best_ask - tick*round, floored at best_bid"
                };
                let fallback_rule = if is_ask {
                    "best_bid - 5*tick"
                } else {
                    "best_ask + 5*tick"
                };
                println!(
                    "  close plan (every order reduce_only + post-only, one tick further into"
                );
                println!("  the spread each round, up to 8 rounds):");
                println!("    rounds 1..8  : {side} {} @ {price_rule}", size.abs());
                println!(
                    "    fallback     : {side} {} @ {fallback_rule}, reduce-only IOC — a",
                    size.abs()
                );
                println!("                   maker-only key refuses it (`62007`), which is why it is last");
                println!("  expiry per order : now + 600_000 ms (10 minutes after the submit)");
                println!("  cleanup          : every client_order_index this run submits is cancelled via");
                println!(
                    "                     accountActiveOrders + cancel_order on every exit path"
                );
            }
            Err(_) => {
                println!("  stubbed position : DRY_RUN_POSITION={raw:?} is not a decimal — ignored")
            }
        },
        _ => {
            println!(
                "  stubbed position : none supplied (DRY_RUN_POSITION unset), so the size, side"
            );
            println!("                     and price are all unknown here. Two venue reads decide them and");
            println!("                     both are named above; the live path performs them before it signs.");
        }
    }
    println!();
    println!("  dust preflight   : before the first order, GET");
    println!("                     /api/v1/orderBookDetails?market_id={market} -> min_base_amount");
    println!(
        "                     and min_quote_amount, compared against the position size and its"
    );
    println!(
        "                     notional (positions[].position_value, or the book mid when absent)."
    );
    println!(
        "                     Below either, no acceptable order can close it: the numbers are"
    );
    println!(
        "                     printed, the account is reported NOT FLAT, and the exit is non-zero."
    );

    let stub_size = match stub.as_deref().map(str::trim).map(str::parse::<f64>) {
        Some(Ok(size)) => Some(size.abs()),
        _ => None,
    };
    let min_base = std::env::var("DRY_RUN_MIN_BASE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok());
    let min_quote = std::env::var("DRY_RUN_MIN_QUOTE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok());
    let price = std::env::var("DRY_RUN_PRICE")
        .ok()
        .and_then(|v| v.parse::<f64>().ok());
    match (stub_size, min_base, min_quote, price) {
        (Some(size), Some(min_base), Some(min_quote), Some(price)) => {
            let notional = size * price;
            let base_ok = min_base <= 0.0 || size >= min_base;
            let quote_ok = min_quote <= 0.0 || notional >= min_quote;
            println!(
                "  offline check    : size {size} vs min_base {min_base}; notional ${notional:.2} vs \
                 min_quote ${min_quote:.2} -> {}",
                if base_ok && quote_ok {
                    "tradable, the close ladder may run"
                } else {
                    "DUST -> NOT FLAT, exit non-zero"
                }
            );
        }
        _ => {
            println!();
            println!(
                "  offline check    : set DRY_RUN_MIN_BASE, DRY_RUN_MIN_QUOTE and DRY_RUN_PRICE"
            );
            println!(
                "                     (together with DRY_RUN_POSITION) to evaluate the dust check"
            );
            println!(
                "                     without the venue; they are venue values, so they are not"
            );
            println!("                     invented here.");
        }
    }
    println!();
    println!("done: nothing was signed or sent.");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        let market: i16 = std::env::args()
            .nth(1)
            .map(|a| a.parse())
            .transpose()
            .unwrap_or(None)
            .unwrap_or(1);
        return dry_run_report(market);
    }

    dotenv::dotenv().ok();
    env_logger::init();

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example places live reduce-only orders to close a real \
             position. Set RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    let market: i16 = std::env::args()
        .nth(1)
        .map(|a| a.parse())
        .transpose()?
        .unwrap_or(1);

    let host = std::env::var("BASE_URL")?;
    let key = std::env::var("API_PRIVATE_KEY")?;
    let account: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id: u32 = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(304);

    let client = LighterClient::new(host.clone(), &key, account, api_key, chain_id)?;
    let details = client.get_order_book_details(market as u32).await?;
    let size_decimals = u32::from(details.size_decimals.unwrap_or(5));
    let price_decimals = u32::from(details.price_decimals.unwrap_or(1));
    let size_scale = 10i64.pow(size_decimals);
    let price_scale = 10f64.powi(price_decimals as i32);
    let limits = MarketLimits {
        min_base: details
            .min_base_amount
            .as_deref()
            .unwrap_or("0")
            .parse()
            .unwrap_or(0.0),
        min_quote: details
            .min_quote_amount
            .as_deref()
            .unwrap_or("0")
            .parse()
            .unwrap_or(0.0),
    };

    println!(
        "market {market}: {} ({}) min_base_amount {} / min_quote_amount {} (orderBookDetails)",
        details.symbol.as_deref().unwrap_or("<no symbol>"),
        details.market_type.as_deref().unwrap_or("<no market_type>"),
        limits.min_base,
        limits.min_quote
    );

    // Every order this run submits, so the cleanup below can cancel whatever is still resting.
    let mut placed: Vec<i64> = Vec::new();

    // Dust is the one case the reduce-only ladder cannot fix, so it is checked before it starts.
    let snapshot = position_snapshot(&client, account, market, size_scale).await?;
    let dust = dust_reason(&client, market, size_scale, &limits, &snapshot).await?;
    let outcome = match dust {
        Some(reason) => {
            println!("  NOT FLAT: {reason}");
            println!(
                "  nothing was submitted: no order this venue accepts is small enough to close \
                 {:.8} base units, so the position stays open until it is cleared by someone \
                 else's fill or by the venue.",
                snapshot.units.abs() as f64 / size_scale as f64
            );
            Err(
                format!("NOT FLAT: market {market} holds dust that no order can close — {reason}")
                    .into(),
            )
        }
        None => {
            close_position(
                &client,
                account,
                market,
                size_scale,
                price_scale,
                &mut placed,
            )
            .await
        }
    };

    // The cancel path runs on every exit path, including the `?` returns inside `close_position`.
    let cancel_failures = cancel_resting(&client, account, market, &placed).await;

    match outcome {
        Ok(()) if cancel_failures == 0 => Ok(()),
        Ok(()) => Err(format!(
            "the position is closed, but {cancel_failures} resting order(s) on market {market} \
             could not be cancelled and may still be live — check accountActiveOrders"
        )
        .into()),
        Err(error) => {
            if cancel_failures > 0 {
                println!(
                    "cleanup: {cancel_failures} resting order(s) on market {market} could not be \
                     cancelled and may still be live — check accountActiveOrders"
                );
            }
            Err(error)
        }
    }
}
