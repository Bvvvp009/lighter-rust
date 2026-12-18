//! Sustained signed-order churn over the **WebSocket** order channel.
//!
//! A small account cannot rest fifty orders at once, but it can rest five — and cancelling returns the
//! margin immediately. So this harness runs rounds: one `jsonapi/sendtxbatch` frame carrying `WINDOW`
//! post-only creates, a read-back to learn each order's exchange index, then one batch frame carrying
//! `WINDOW` `CancelOrderTx` (tx 15) cancels. Repeat for `CYCLES` rounds.
//!
//! With the defaults that is 50 × (5 + 5) = **500 signed transactions over a single WebSocket**, each
//! with its own Poseidon hash, signature and nonce, on ~5 USDC of collateral.
//!
//! What it is actually testing:
//!
//! * **Frame construction at the real cap.** Both batch fields are JSON *strings* and `tx_infos` is
//!   double-encoded; `tx_hash[i]` must line up with the input order. Round-tripping 100 frames is a far
//!   stronger check of that than two.
//! * **Nonce drift.** 500 sequential submissions through one allocator over one socket. A skipped or
//!   reused nonce surfaces immediately as `21104`, and the run counts them.
//! * **Batch cancels, not just batch creates.** Cancel frames take the same path, so the double-encoding
//!   and ordering contract is exercised for tx 15 as well.
//! * **Margin recycling.** Every round asks for the full window again; a `21739` at any round means a
//!   cancel did not return its margin.
//!
//! Run: `LIVE_SMOKE=yes CYCLES=50 WINDOW=5 cargo run -p api-client --example ws_churn_smoke`

use api_client::nonce::NonceAllocator;
use api_client::tx::constants::{ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY};
use api_client::tx::{CancelOrderTx, CreateOrderTx};
use api_client::ws_order_client::WsOrderClient;
use api_client::ws_trade_client::WsTradeClient;
use api_client::{LighterClient, SignerClient};
use signer::Network;
use std::error::Error;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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

fn percentiles(v: &mut [f64]) -> (f64, f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |q: f64| v[((v.len() as f64 - 1.0) * q).round() as usize];
    (at(0.5), at(0.95), v[v.len() - 1])
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("Places and cancels real orders over WebSocket. Set LIVE_SMOKE=yes to run.");
        return Ok(());
    }

    let network_name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&network_name)
        .ok_or_else(|| format!("unknown network {network_name}"))?;
    let market: i16 = env_or("SMOKE_MARKET", 1);
    let cycles: usize = env_or("CYCLES", 50);
    let window: usize = env_or("WINDOW", 5).clamp(1, 50);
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

    // ── Pre-flight: this harness owns the book and stops if anyone else is in it ──
    let existing = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    if !existing.items.is_empty() {
        return Err(fail(format!(
            "account already has {} resting order(s); refusing to start",
            existing.items.len()
        )));
    }
    let positions_before = client
        .get_account(account)
        .await?
        .positions
        .unwrap_or_default();
    if positions_before.iter().any(|p| {
        p.base_amount
            .as_deref()
            .and_then(|b| b.parse::<f64>().ok())
            .map(|b| b != 0.0)
            .unwrap_or(false)
    }) {
        return Err(fail("account holds a position; refusing to start"));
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

    // ── WebSocket order channel, seeded from the REST nonce ──
    let next_nonce = client.get_nonce().await?;
    let signer = SignerClient::new(&key, account, api_key, network.chain_id())?;
    let ws = WsOrderClient::connect(network.ws_url()).await?;
    let trade = WsTradeClient::new(signer, ws, Arc::new(NonceAllocator::seeded(next_nonce)));

    let total = cycles * window * 2;
    println!(
        "ws churn: {cycles} rounds x ({window} creates + {window} cancels) = {total} signed transactions \
         over one socket, nonce seeded at {next_nonce}"
    );

    let mut create_batch_us: Vec<f64> = Vec::new();
    let mut cancel_batch_us: Vec<f64> = Vec::new();
    let mut nonce_errors = 0usize;
    let mut margin_errors = 0usize;
    let mut other_errors = 0usize;
    let mut completed_rounds = 0usize;

    for round in 0..cycles {
        // Price from the live book every round — a fixed price goes stale and fills.
        let book = client.get_order_book_orders(market, 1).await?;
        let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
        let price = ((best_bid * (1.0 - depth / 100.0)) * pscale).floor() / pscale;
        let price_ticks = (price * pscale).round() as u32;
        let size_units = ((min_quote / price * sscale).ceil())
            .max((min_base * sscale).ceil())
            .max(1.0) as i64;

        // ── One frame, `window` creates ──
        let base_index = now_ms() + (round * window) as i64 * 1000;
        let mut creates: Vec<CreateOrderTx> = (0..window)
            .map(|i| {
                CreateOrderTx::new(
                    market,
                    base_index + i as i64,
                    size_units,
                    price_ticks,
                    false,
                    ORDER_TYPE_LIMIT,
                    TIME_IN_FORCE_POST_ONLY,
                    false,
                    0,
                    now_ms() + 600_000,
                )
            })
            .collect();
        let started = Instant::now();
        match trade.send_batch(&mut creates).await {
            Ok(ack) => {
                create_batch_us.push(started.elapsed().as_secs_f64() * 1e6);
                if ack.tx_hash.len() != window {
                    other_errors += 1;
                    println!(
                        "round {round}: batch ack carried {} hashes for {window} orders",
                        ack.tx_hash.len()
                    );
                }
            }
            Err(e) => {
                let text = e.to_string();
                if text.contains("21104") {
                    nonce_errors += 1;
                } else if text.contains("21739") {
                    margin_errors += 1;
                } else {
                    other_errors += 1;
                }
                println!("round {round}: create batch refused: {e}");
                // A refused frame leaves nothing resting, so cancelling would be a no-op; move on.
                continue;
            }
        }

        // ── Read the exchange order indexes back, then cancel them in one frame ──
        // A create acknowledgement carries a tx hash, never an order index.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let page = client
            .get_account_active_orders(account, Some(market as u32), Some(100), None)
            .await?;
        if page.items.is_empty() {
            other_errors += 1;
            println!("round {round}: creates accepted but no orders rest — nothing to cancel");
            continue;
        }
        let mut cancels: Vec<CancelOrderTx> = page
            .items
            .iter()
            .map(|o| CancelOrderTx::new(market, o.order_index))
            .collect();
        let cancel_count = cancels.len();
        let started = Instant::now();
        match trade.send_batch(&mut cancels).await {
            Ok(ack) => {
                cancel_batch_us.push(started.elapsed().as_secs_f64() * 1e6);
                if ack.tx_hash.len() != cancel_count {
                    other_errors += 1;
                    println!(
                        "round {round}: cancel ack carried {} hashes for {cancel_count} cancels",
                        ack.tx_hash.len()
                    );
                }
            }
            Err(e) => {
                let text = e.to_string();
                if text.contains("21104") {
                    nonce_errors += 1;
                } else {
                    other_errors += 1;
                }
                println!("round {round}: cancel batch refused: {e}");
                continue;
            }
        }

        // ── The window must be empty before asking for it again ──
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let after = client
            .get_account_active_orders(account, None, Some(100), None)
            .await?;
        if !after.items.is_empty() {
            other_errors += 1;
            println!(
                "round {round}: {} order(s) survived the cancel batch",
                after.items.len()
            );
            continue;
        }
        completed_rounds += 1;

        if round % 10 == 0 || round + 1 == cycles {
            println!(
                "round {round:>3}: {window} placed + {cancel_count} cancelled @ {price} — book empty"
            );
        }
    }

    // ── Report ──
    let (c50, c95, cmax) = percentiles(&mut create_batch_us);
    let (x50, x95, xmax) = percentiles(&mut cancel_batch_us);
    println!("\nbatch frame latency (round trip, whole frame signed and sent):");
    println!(
        "  create  n={:<4} p50 {:>7.1} ms  p95 {:>7.1} ms  max {:>7.1} ms",
        create_batch_us.len(),
        c50 / 1000.0,
        c95 / 1000.0,
        cmax / 1000.0
    );
    println!(
        "  cancel  n={:<4} p50 {:>7.1} ms  p95 {:>7.1} ms  max {:>7.1} ms",
        cancel_batch_us.len(),
        x50 / 1000.0,
        x95 / 1000.0,
        xmax / 1000.0
    );
    println!(
        "\ncompleted rounds {completed_rounds}/{cycles} | nonce errors {nonce_errors} | \
         margin errors {margin_errors} | other {other_errors}"
    );

    // ── Final state ──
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
    println!(
        "available {} | positions {} | resting orders {}",
        acct.available_balance.as_deref().unwrap_or("?"),
        open.len(),
        orders.items.len()
    );

    if !open.is_empty() || !orders.items.is_empty() {
        return Err(fail("DIRTY: state left behind — clean up manually"));
    }
    if nonce_errors > 0 || margin_errors > 0 || other_errors > 0 {
        return Err(fail(format!(
            "DIRTY: {nonce_errors} nonce, {margin_errors} margin, {other_errors} other error(s)"
        )));
    }
    println!(
        "CLEAN: {} signed transactions over one WebSocket, no nonce drift, margin recycled every round, \
         account flat.",
        completed_rounds * window * 2
    );
    Ok(())
}
