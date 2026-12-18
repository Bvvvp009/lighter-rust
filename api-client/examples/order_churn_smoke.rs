//! Sustained place/cancel churn on a small balance.
//!
//! A small account cannot rest many orders at once, but it can rest a few and recycle them forever:
//! every cancel releases the margin its order reserved, so a rolling window of `WINDOW` orders can be
//! placed and cancelled indefinitely on a few dollars.
//!
//! That makes this harness simultaneously a scale test and a correctness test:
//!
//! * **Nonce discipline at scale.** Every create, cancel-all and single cancel is a full L2
//!   transaction — own Poseidon hash, own signature, own nonce — so `CYCLES × (WINDOW + 2)`
//!   transactions march through the allocator. A single gap or reuse shows up immediately as `21104`.
//! * **Both cancel paths.** `CancelAllOrdersTx` (tx 16) clears each cycle's window; `CancelOrderTx`
//!   (tx 15) cancels one order *by exchange order index*, which must be read back because a create
//!   acknowledgement carries a tx hash, not an order index.
//! * **Immediate margin reuse.** Each cycle asks for the same window size. If a cancel did not return
//!   the margin straight away, the next cycle would start failing with `21739`, and the harness reports
//!   the cycle where that first happened.
//! * **Fill safety.** Orders rest far from the touch with post-only, and the final check refuses to
//!   report success if the account ends up holding a position.
//!
//! Run: `LIVE_SMOKE=yes CYCLES=10 WINDOW=3 cargo run -p api-client --example order_churn_smoke`

use api_client::tx::constants::{
    CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{CancelAllOrdersTx, CancelOrderTx, CreateOrderTx};
use api_client::LighterClient;
use signer::Network;
use std::error::Error;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("Places and cancels real orders in a loop. Set LIVE_SMOKE=yes to run.");
        return Ok(());
    }

    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let market: i16 = env_or("SMOKE_MARKET", 1);
    let cycles: usize = env_or("CYCLES", 10);
    let window: usize = env_or("WINDOW", 3).max(1);
    // How far below the best bid to sit. Wide enough that drift cannot make the order marketable.
    let depth: f64 = env_or("DEPTH_PCT", 2.0);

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

    // ── Pre-flight ───────────────────────────────────────────────────────────
    let existing = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    if !existing.items.is_empty() {
        return Err(fail(format!(
            "account already has {} resting order(s); this harness assumes it owns the book",
            existing.items.len()
        )));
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

    let placed_tx = cycles * window;
    println!(
        "churn: {cycles} cycles x {window} orders = {placed_tx} creates + {cycles} cancel-alls + 1 single cancel \
         = {} signed transactions",
        placed_tx + cycles + 1
    );

    let mut create_us: Vec<f64> = Vec::new();
    let mut cancel_us: Vec<f64> = Vec::new();
    let mut first_margin_failure: Option<usize> = None;
    let mut single_cancel_done = false;
    let mut failures = 0usize;

    for cycle in 0..cycles {
        // ── Price from the live book every cycle: a stale price is how dust happens ──
        let book = client.get_order_book_orders(market, 1).await?;
        let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
        let price = ((best_bid * (1.0 - depth / 100.0)) * pscale).floor() / pscale;
        let size_units = ((min_quote / price * sscale).ceil())
            .max((min_base * sscale).ceil())
            .max(1.0) as i64;

        let base = now_ms() + (cycle * window) as i64 * 1000;
        let mut placed_this_cycle = 0usize;
        for i in 0..window {
            let mut tx = CreateOrderTx::new(
                market,
                base + i as i64,
                size_units,
                (price * pscale).round() as u32,
                false,
                ORDER_TYPE_LIMIT,
                TIME_IN_FORCE_POST_ONLY,
                false,
                0,
                now_ms() + 600_000,
            );
            let started = Instant::now();
            match client.send_tx(&mut tx).await {
                Ok(_) => {
                    create_us.push(started.elapsed().as_secs_f64() * 1e6);
                    placed_this_cycle += 1;
                }
                Err(e) => {
                    failures += 1;
                    if e.to_string().contains("21739") && first_margin_failure.is_none() {
                        first_margin_failure = Some(cycle);
                    }
                    println!("cycle {cycle} create {i}: {e}");
                }
            }
        }

        // ── Single cancel (tx 15) on the first cycle's first order ────────────
        // A create ack carries a tx hash, not an order index, so the index has to be read back.
        if !single_cancel_done {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let page = client
                .get_account_active_orders(account, Some(market as u32), Some(100), None)
                .await?;
            if let Some(order) = page.items.first() {
                let mut cancel = CancelOrderTx::new(market, order.order_index);
                let started = Instant::now();
                match client.send_tx(&mut cancel).await {
                    Ok(_) => {
                        cancel_us.push(started.elapsed().as_secs_f64() * 1e6);
                        println!(
                            "cycle {cycle}: single cancel (tx 15) of order_index {} accepted",
                            order.order_index
                        );
                        single_cancel_done = true;
                    }
                    Err(e) => {
                        failures += 1;
                        println!("cycle {cycle}: single cancel refused: {e}");
                    }
                }
            }
        }

        // ── Clear the window with cancel-all (tx 16) ─────────────────────────
        let mut cancel_all = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
        let started = Instant::now();
        match client.send_tx(&mut cancel_all).await {
            Ok(_) => cancel_us.push(started.elapsed().as_secs_f64() * 1e6),
            Err(e) => {
                failures += 1;
                println!("cycle {cycle}: cancel-all failed: {e}");
            }
        }

        // ── Prove the margin came back: the next cycle asks for the same window ──
        tokio::time::sleep(Duration::from_millis(500)).await;
        let live = client
            .get_account_active_orders(account, None, Some(100), None)
            .await?;
        if !live.items.is_empty() {
            failures += 1;
            println!(
                "cycle {cycle}: {} order(s) survived cancel-all",
                live.items.len()
            );
        }
        println!(
            "cycle {cycle}: placed {placed_this_cycle}/{window} @ {price}, cancelled, book now empty"
        );
    }

    // ── Final state ──────────────────────────────────────────────────────────
    let orders = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    let acct = client.get_account(account).await?;
    let open: Vec<_> = acct
        .positions
        .clone()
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

    let stats = |v: &mut Vec<f64>, label: &str| {
        if v.is_empty() {
            println!("  {label:14} no samples");
            return;
        }
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
        println!(
            "  {label:14} n={:<3} p50 {:>7.1} ms  p95 {:>7.1} ms  max {:>7.1} ms",
            v.len(),
            p(0.5) / 1000.0,
            p(0.95) / 1000.0,
            v[v.len() - 1] / 1000.0
        );
    };
    println!("\nsubmit latency (sign + POST, one order per transaction):");
    stats(&mut create_us, "create");
    stats(&mut cancel_us, "cancel");

    if let Some(cycle) = first_margin_failure {
        println!(
            "\nNOTE: margin ran out at cycle {cycle} — cancelled orders did not return their margin \
             immediately, so the rolling window is not free"
        );
    } else {
        println!(
            "\nno margin refusal across {cycles} cycles: cancelling returns the margin straight away"
        );
    }

    println!(
        "available {} | open positions {} | resting orders {}",
        acct.available_balance.as_deref().unwrap_or("?"),
        open.len(),
        orders.items.len()
    );

    if open.is_empty() && orders.items.is_empty() && failures == 0 {
        println!(
            "CLEAN: {} signed transactions, account flat.",
            placed_tx + cycles + 1
        );
        Ok(())
    } else if open.is_empty() && orders.items.is_empty() {
        Err(fail(format!("DIRTY: {failures} failure(s) during the run")))
    } else {
        Err(fail("DIRTY: state left behind — clean up manually"))
    }
}
