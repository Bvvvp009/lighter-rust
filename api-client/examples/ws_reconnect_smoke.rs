//! Reconnect + mid-flight drop against the **real** exchange, using a cuttable local relay.
//!
//! Reconnect logic is the one part of the WS order path that cannot be proved by a mock: a mock server
//! decides when to disappear, so it never exercises a drop the way a network does. This harness puts a
//! real TCP/WebSocket relay in front of the exchange and cuts it on command:
//!
//! ```text
//! WsOrderClient ──ws──> 127.0.0.1:PORT (this relay) ──wss──> mainnet .../stream
//! ```
//!
//! The client talks plain `ws://` to the relay (no TLS to fake, no certificates to disable), and the
//! relay re-originates a genuine `wss://` connection upstream. Cutting the relay therefore severs a real
//! signed session exactly as a network failure would.
//!
//! Three things are asserted:
//!
//! 1. **Reconnect.** After the cut, `connect_resilient`'s supervisor re-dials, `is_connected()` returns
//!    to true, and the next submission succeeds — signing continues across the outage.
//! 2. **A request in flight at cut time is not reported as success.** It must surface as
//!    `Disconnected`/`Timeout` with `may_have_executed() == true`, which is precisely what forbids an
//!    automatic retry. The harness then reconciles by reading the book instead of resubmitting.
//! 3. **Nothing is left behind.** All orders are cancelled and the account is checked flat.
//!
//! Run: `LIVE_SMOKE=yes cargo run -p api-client --example ws_reconnect_smoke`

use api_client::nonce::NonceAllocator;
use api_client::tx::constants::{
    CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{CancelAllOrdersTx, CreateOrderTx};
use api_client::ws_order_client::WsOrderClient;
use api_client::ws_trade_client::WsTradeClient;
use api_client::{LighterClient, SignerClient};
use futures::{SinkExt, StreamExt};
use signer::Network;
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_tungstenite::{accept_async, connect_async};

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

/// Accepts plain-WS connections and bridges each one to the real exchange.
///
/// `cut` is global on purpose: cutting it tears down whatever connection happens to be live, including
/// one the client opened seconds ago while reconnecting.
async fn run_relay(
    listener: TcpListener,
    upstream: String,
    cut: Arc<Notify>,
    swallow: Arc<AtomicBool>,
    served: Arc<Notify>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let upstream = upstream.clone();
        let cut = Arc::clone(&cut);
        let swallow = Arc::clone(&swallow);
        let served = Arc::clone(&served);
        tokio::spawn(async move {
            let Ok(mut local) = accept_async(stream).await else {
                return;
            };
            let Ok((mut remote, _)) = connect_async(upstream.as_str()).await else {
                println!("  relay: upstream dial failed");
                return;
            };
            served.notify_one();
            loop {
                tokio::select! {
                    // Drop both halves mid-flight: no close frame, no warning.
                    _ = cut.notified() => {
                        println!("  relay: connection cut");
                        return;
                    }
                    msg = local.next() => match msg {
                        Some(Ok(m)) => {
                            // The dangerous shape: deliver the frame, then die before the reply comes
                            // back. The exchange has the order; the client can never know from a reply.
                            let drop_after_forward = swallow.swap(false, Ordering::SeqCst);
                            if remote.send(m).await.is_err() { return; }
                            if drop_after_forward {
                                println!("  relay: frame forwarded, then cut (reply never returns)");
                                return;
                            }
                        }
                        _ => return,
                    },
                    msg = remote.next() => match msg {
                        Some(Ok(m)) => {
                            if local.send(m).await.is_err() { return; }
                        }
                        _ => return,
                    },
                }
            }
        });
    }
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("Cuts a real WebSocket session. Set LIVE_SMOKE=yes to run.");
        return Ok(());
    }

    let network_name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "mainnet".into());
    let network = Network::from_name(&network_name)
        .ok_or_else(|| format!("unknown network {network_name}"))?;
    let market: i16 = env_or("SMOKE_MARKET", 1);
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
    let existing = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    if !existing.items.is_empty() {
        return Err(fail(format!(
            "account already has {} resting order(s); refusing to start",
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

    // ── Relay ────────────────────────────────────────────────────────────────
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let cut = Arc::new(Notify::new());
    let swallow = Arc::new(AtomicBool::new(false));
    let served = Arc::new(Notify::new());
    let upstream = network.ws_url().to_string();
    let relay_url = format!("ws://127.0.0.1:{port}/stream");
    tokio::spawn(run_relay(
        listener,
        upstream.clone(),
        Arc::clone(&cut),
        Arc::clone(&swallow),
        Arc::clone(&served),
    ));
    println!("relay: ws://127.0.0.1:{port} -> {upstream}");

    // ── Resilient client through the relay ───────────────────────────────────
    let next_nonce = client.get_nonce().await?;
    let signer = SignerClient::new(&key, account, api_key, network.chain_id())?;
    let ws = WsOrderClient::connect_resilient(relay_url).await?;
    let trade = WsTradeClient::new(signer, ws, Arc::new(NonceAllocator::seeded(next_nonce)));
    println!("client: connected through relay (resilient), nonce {next_nonce}");

    // ── Step 1: a normal submission through the relay ────────────────────────
    let book = client.get_order_book_orders(market, 1).await?;
    let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
    let price = ((best_bid * (1.0 - depth / 100.0)) * pscale).floor() / pscale;
    let price_ticks = (price * pscale).round() as u32;
    let size_units = ((min_quote / price * sscale).ceil())
        .max((min_base * sscale).ceil())
        .max(1.0) as i64;

    let mk = |tag: i64| {
        CreateOrderTx::new(
            market,
            tag,
            size_units,
            price_ticks,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + 600_000,
        )
    };

    let mut first = mk(now_ms());
    match trade.send(&mut first).await {
        Ok(ack) => println!(
            "step 1: order accepted through relay: tx {}",
            ack.tx_hash.join(",")
        ),
        Err(e) => {
            return Err(fail(format!(
                "step 1: relay path is broken ({e}) — nothing proven"
            )))
        }
    }

    // ── Step 2: cut the connection, then demand it comes back ────────────────
    println!("step 2: cutting the relay connection");
    cut.notify_waiters();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut dropped = false;
    while Instant::now() < deadline {
        if !trade.ws().is_connected() {
            dropped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("        client noticed the drop: {dropped}");

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut recovered = false;
    while Instant::now() < deadline {
        if trade.ws().is_connected() {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if !recovered {
        return Err(fail("client did not reconnect within 30s"));
    }
    println!("        reconnected; signing continues");

    // ── Step 3: a submission after reconnect must succeed ────────────────────
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut second = mk(now_ms());
    match trade.send(&mut second).await {
        Ok(ack) => println!(
            "step 3: order accepted after reconnect: tx {}",
            ack.tx_hash.join(",")
        ),
        Err(e) => {
            return Err(fail(format!(
                "step 3: submission failed after reconnect: {e}"
            )))
        }
    }

    // ── Step 4: the frame is delivered and the reply is lost ────────────────
    // This is the case that makes automatic retries unsafe: the exchange has the transaction, the
    // client gets no reply. It must not report success, and it must mark the failure as
    // possibly-executed so the caller reconciles instead of resubmitting.
    println!("step 4: delivering a frame, then killing the socket before the reply");
    swallow.store(true, Ordering::SeqCst);
    let mut third = mk(now_ms());
    let submit = tokio::spawn(async move { trade.send(&mut third).await });
    let outcome = submit.await.expect("task");
    let mut ambiguous = false;
    match outcome {
        Ok(ack) => println!(
            "        unexpectedly reported success: tx {}",
            ack.tx_hash.join(",")
        ),
        Err(e) => {
            ambiguous = e.may_have_executed();
            println!(
                "        reported failure: {e} | may_have_executed={ambiguous} | retryable={}",
                e.is_retryable()
            );
            if e.is_retryable() && ambiguous {
                println!(
                    "        retryable AND possibly-executed: a retry here is the bug this flag exists                      to prevent"
                );
            }
        }
    }

    // ── Reconcile rather than retry: read the book, cancel whatever rests ────
    tokio::time::sleep(Duration::from_secs(1)).await;
    let resting = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    println!(
        "step 5: reconciling — {} order(s) resting (anything resting proves the swallowed frame did execute)",
        resting.items.len()
    );
    if !resting.items.is_empty() {
        // Cancel by REST: the WS link is the thing under test, so do not depend on it here.
        let mut cancel = CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, NIL_ORDER_EXPIRY);
        client
            .send_tx(&mut cancel)
            .await
            .map_err(|e| fail(format!("cancel-all failed: {e}")))?;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    let after = client
        .get_account_active_orders(account, None, Some(100), None)
        .await?;
    let acct = client.get_account(account).await?;
    let open = acct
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
        .count();
    println!(
        "        available {} | positions {open} | resting orders {}",
        acct.available_balance.as_deref().unwrap_or("?"),
        after.items.len()
    );

    if open > 0 || !after.items.is_empty() {
        return Err(fail("DIRTY: state left behind"));
    }
    if !dropped {
        return Err(fail(
            "the client never noticed the cut — reconnect was not actually exercised",
        ));
    }
    if !ambiguous {
        return Err(fail(
            "the delivered-frame/reply-lost case did not trigger, so the may_have_executed path was              not exercised",
        ));
    }
    println!("CLEAN: real drop detected, session recovered, signing continued, account flat.");
    Ok(())
}
