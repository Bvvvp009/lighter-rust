//! Live check of the **exit-path** transactions: modify (tx 17) and cancel-all (tx 16).
//!
//! These have never been exercised against a real server. They are also the transactions you reach for
//! when something has gone wrong, which makes "implemented and unit-tested" a weak claim.
//!
//! They act on *resting* orders, so this needs no position and takes no liquidity: two post-only bids
//! are parked well below the market (2% and 2.5%), one is modified, their price is read back from the
//! exchange, and then cancel-all removes both.
//!
//! Safety:
//!   * refuses to run unless `LIVE_SMOKE=yes`;
//!   * **aborts if the account already holds any active order** — cancel-all is account-wide and must
//!     never be pointed at orders this run did not create;
//!   * prices are derived from the live book at submit time and required to be ≥2% from the touch, and
//!     `SMOKE_*` overrides are ignored on purpose: a human-supplied price can be stale, which is how a
//!     partial fill happened once already;
//!   * **every failure after the first create falls through to a guaranteed cancel-all cleanup**
//!     in the same transport, prints exactly one status line (`cleanup cancelled order X` or
//!     `CLEANUP FAILED: order X is still live — cancel manually`), and only then propagates —
//!     a refused step must never exit while an order of ours rests;
//!   * every path ends by reading the book again and asserting nothing of ours is live.
//!
//! Run: `LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet cargo run -p api-client --example exit_paths_smoke`

use api_client::tx::constants::{
    CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{CancelAllOrdersTx, CreateOrderTx, ModifyOrderTx};
use api_client::LighterClient;
use signer::Network;
use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn Error>;

/// Resting distance from the touch. Wider than the 0.10% floor: these orders must not fill while the
/// run is in progress, and 2% survives normal drift over the few seconds it takes.
const NEAR_DISTANCE: f64 = 0.02;
const FAR_DISTANCE: f64 = 0.025;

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
        println!(
            "This places real resting orders and cancels account-wide. Set LIVE_SMOKE=yes to run."
        );
        return Ok(());
    }

    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let host = network.api_base_url().to_string();
    let market: i16 = std::env::var("SMOKE_MARKET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    let key = std::env::var("API_PRIVATE_KEY")?;
    let account: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = network.chain_id();

    println!("exit-path live check — {name} ({host}), account {account}, chain {chain_id}, market {market}");

    let client = LighterClient::new(host.clone(), &key, account, api_key, chain_id)?;
    let details = client.get_order_book_details(market as u32).await?;
    let pscale = 10f64.powi(i32::from(details.price_decimals.unwrap_or(1)));
    let size_units: i64 = 30; // 0.0003 BTC: comfortably above min_base (0.00007)

    // ── Precondition: this account must be quiet ─────────────────────────────
    let page = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    if !page.items.is_empty() {
        return Err(fail(format!(
            "refusing to run: {} order(s) already active on this account. cancel-all would take them \
             too. Cancel them first, then re-run.",
            page.items.len()
        )));
    }
    println!("  pre-check: no active orders on the account\n");

    let mut owned: Vec<u64> = Vec::new();
    // Exchange indices this run has learned about, so the cleanup report can name them.
    let mut placed: Vec<i64> = Vec::new();

    // ── 1. Park a bid 2% under the touch ─────────────────────────────────────
    let book = client.get_order_book_orders(market, 1).await?;
    let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
    let price = ((best_bid * (1.0 - NEAR_DISTANCE)) * pscale).floor() / pscale;
    let new_price = ((best_bid * (1.0 - FAR_DISTANCE)) * pscale).floor() / pscale;

    // Everything from the first submit onwards can leave a resting order behind, so it runs
    // as one region: any error — a refused modify (`23000 Not enough volume quota` hit this
    // live and used to exit leaving the order on the book) — falls through to the guaranteed
    // cleanup below, which reports its status before the original error propagates.
    let flow: Result<(), BoxErr> = async {
        let coi_a = now_ms();
        owned.push(coi_a as u64);

        let mut create = CreateOrderTx::new(
            market,
            coi_a,
            size_units,
            (price * pscale).round() as u32,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + 600_000,
        );
        client.send_tx(&mut create).await?;
        println!(
            "  1. create  post-only bid @ {price}  ({:.2}% under best bid {best_bid})",
            100.0 * (best_bid - price) / best_bid
        );

        tokio::time::sleep(Duration::from_millis(800)).await;
        let order_index = find_order(&client, account, market, coi_a).await?;
        placed.push(order_index);
        println!("     resting, order_index {order_index}");

        // ── 2. Modify it further away ────────────────────────────────────────────
        let mut modify = ModifyOrderTx::new(
            market,
            order_index,
            size_units,
            (new_price * pscale).round() as u32,
            0, // trigger_price: a plain limit order carries none
        );
        client.send_tx(&mut modify).await?;
        println!("  2. modify  → {new_price}");

        // Read it back rather than trusting the ack: "accepted" is not "applied".
        tokio::time::sleep(Duration::from_millis(800)).await;
        let page = client
            .get_account_active_orders(account, Some(market as u32), Some(100), None)
            .await?;
        match page.items.iter().find(|o| o.order_index == order_index) {
            Some(o)
                if o.price.starts_with(&format!("{new_price}")) || o.price == new_price.to_string() =>
            {
                println!("     confirmed on the book at {}", o.price)
            }
            Some(o) => {
                return Err(fail(format!(
                    "modify was accepted but the order still shows price {} (expected {new_price})",
                    o.price
                )))
            }
            None => {
                return Err(fail(
                    "modify was accepted but the order vanished from the book",
                ))
            }
        }

        // ── 3. A second order, so cancel-all has more than one victim ────────────
        let coi_b = now_ms() + 1;
        owned.push(coi_b as u64);
        let mut create_b = CreateOrderTx::new(
            market,
            coi_b,
            size_units,
            (new_price * pscale).round() as u32,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + 600_000,
        );
        client.send_tx(&mut create_b).await?;
        tokio::time::sleep(Duration::from_millis(800)).await;
        let page = client
            .get_account_active_orders(account, Some(market as u32), Some(100), None)
            .await?;
        println!("  3. second order placed, {} active", page.items.len());

        // ── 4. Cancel-all ────────────────────────────────────────────────────────
        let mut cancel_all = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
        client.send_tx(&mut cancel_all).await?;
        println!("  4. cancel-all (immediate)");

        tokio::time::sleep(Duration::from_millis(1200)).await;

        // ── Verdict ──────────────────────────────────────────────────────────────
        let page = client
            .get_account_active_orders(account, None, Some(100), None)
            .await?;
        let leftover: Vec<_> = page
            .items
            .iter()
            .filter(|o| {
                o.client_order_index
                    .map(|c| owned.contains(&c))
                    .unwrap_or(false)
            })
            .collect();

        // A cancel that "worked" while the order actually filled would be a silent failure, so check
        // position and trade history too rather than trusting the empty book.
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

        if leftover.is_empty() && open.is_empty() {
            println!("\nCLEAN: modify applied, cancel-all removed everything, no position opened.");
            Ok(())
        } else {
            if !leftover.is_empty() {
                println!(
                    "\nDIRTY: {} order(s) still live: {:?}",
                    leftover.len(),
                    leftover.iter().map(|o| o.order_index).collect::<Vec<_>>()
                );
            }
            if !open.is_empty() {
                println!(
                    "DIRTY: {} position(s) open: {:?}",
                    open.len(),
                    open.iter()
                        .map(|p| (
                            p.market_index,
                            p.base_amount.as_deref().unwrap_or(""),
                            p.sign,
                        ))
                        .collect::<Vec<_>>()
                );
                println!("  A resting order filled. Close it manually — a maker-only key cannot take liquidity.");
            }
            Err(fail("exit-path check left state behind"))
        }
    }
    .await;

    // ── Guaranteed cleanup: reached from every failure path above ──────────────
    if let Err(step_err) = flow {
        println!("\nstep failed: {step_err}");
        println!("running cleanup (cancel-all) for this run's orders: {owned:?}");
        let status = match cleanup_cancel_all(&client, account, market, &owned, &placed).await {
            Ok(still) if still.is_empty() => {
                format!(
                    "cleanup cancelled order {}",
                    describe_orders(&placed, &owned)
                )
            }
            Ok(still) => format!("CLEANUP FAILED: order(s) {still:?} still live — cancel manually"),
            Err(reason) => format!("CLEANUP FAILED: {reason} — cancel manually"),
        };
        println!("{status}");
        return Err(format!("{step_err}; {status}").into());
    }

    Ok(())
}

/// Find our order by client order index, polling briefly for the sequencer.
async fn find_order(
    client: &LighterClient,
    account: i64,
    market: i16,
    coi: i64,
) -> Result<i64, BoxErr> {
    for _ in 0..10 {
        let page = client
            .get_account_active_orders(account, Some(market as u32), Some(100), None)
            .await?;
        if let Some(o) = page
            .items
            .iter()
            .find(|o| o.client_order_index == Some(coi as u64))
        {
            return Ok(o.order_index);
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    Err(fail(format!(
        "order with client_order_index {coi} never appeared on the book"
    )))
}

/// Guaranteed cleanup for a failed run: cancel everything this run created through the same
/// client, then read the account back. Returns the exchange indices still live — empty means
/// clean. Safe here (unlike in most examples): the pre-check proved the account was quiet
/// before the first create, so a cancel-all can only take orders this run made.
async fn cleanup_cancel_all(
    client: &LighterClient,
    account: i64,
    market: i16,
    owned: &[u64],
    placed: &[i64],
) -> Result<Vec<i64>, String> {
    let mut send_errors: Vec<String> = Vec::new();

    let mut cancel_all = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
    if let Err(e) = client.send_tx(&mut cancel_all).await {
        // The venue can refuse cancel-all too — the volume quota that broke this run
        // refuses transactions of every kind — so fall back to the orders known by index.
        send_errors.push(format!("cancel-all refused: {e}"));
        for &index in placed {
            if let Err(e) = client.cancel_order(market, index).await {
                send_errors.push(format!("cancel {index} refused: {e}"));
            }
        }
    }

    tokio::time::sleep(Duration::from_millis(1200)).await;
    let page = match client
        .get_account_active_orders(account, None, Some(100), None)
        .await
    {
        Ok(page) => page,
        Err(e) => {
            let mut reason = format!("could not read back active orders: {e}");
            if !send_errors.is_empty() {
                reason.push_str(&format!(" (after {})", send_errors.join("; ")));
            }
            return Err(reason);
        }
    };
    let still: Vec<i64> = page
        .items
        .iter()
        .filter(|o| {
            o.client_order_index
                .map(|c| owned.contains(&c))
                .unwrap_or(false)
        })
        .map(|o| o.order_index)
        .collect();

    if still.is_empty() || send_errors.is_empty() {
        Ok(still)
    } else {
        Err(format!(
            "{} — order(s) {still:?} still live",
            send_errors.join("; ")
        ))
    }
}

/// What the cleanup success line names: exchange indices when this run learned them, the
/// client order indices it created otherwise.
fn describe_orders(placed: &[i64], owned: &[u64]) -> String {
    if placed.is_empty() {
        owned
            .iter()
            .map(|c| format!("client_order_index {c}"))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        placed
            .iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}
