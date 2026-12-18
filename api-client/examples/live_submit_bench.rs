//! Live submit-latency comparison: **WebSocket vs REST**, on a real network.
//!
//! Signs a post-only create-order and times the wait for the exchange's acknowledgement, then cancels
//! it. The clock covers signing + submission + acknowledgement — the same span for both transports, so
//! the difference is transport, not crypto.
//!
//! Safety, because this runs against whatever `LIGHTER_NETWORK` points at:
//!   * post-only, so a price that crossed could not take liquidity;
//!   * the price is re-derived from the live book **every iteration** and required to be a full 1%
//!     away from it, so a stale price cannot drift into the market;
//!   * every order is cancelled, and the run ends by asserting none of ours is still live.
//!
//! The account used during development was **maker-only**, so nothing here tries to take.
//!
//! Run: `LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet BENCH_N=5 cargo run -p api-client --example live_submit_bench`
//!
//! Knobs, all optional except the gate:
//!   * `LIVE_SMOKE=yes` — **required**. Without it the example prints a notice and exits before it
//!     touches the network, because it places real orders.
//!   * `LIGHTER_NETWORK` — `mainnet` | `testnet` | `robinhood` | `robinhood-testnet` (default
//!     `testnet`).
//!   * `BENCH_MARKET` — market index to quote (default `1`, BTC).
//!   * `BENCH_N` — timed single-submit iterations per transport (default `5`).
//!   * `BENCH_FLOOR_N` — samples for the network floor, a plain warm GET with no order processing
//!     in it; `0` disables (default `0`).
//!   * `BENCH_SIGN_N` — signing-only samples in the SDK stage (default `2000`).
//!   * `BENCH_BATCH_N` — burst iterations, `BENCH_BATCH_K` orders in one WebSocket frame each; `0`
//!     disables (default `0`).
//!   * `BENCH_BATCH_K` — orders per burst frame (default `5`).
//!
//! `API_PRIVATE_KEY`, `ACCOUNT_INDEX` and `API_KEY_INDEX` come from the environment (or `.env`).

use api_client::tx::constants::{ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY};
use api_client::tx::{CancelOrderTx, CreateOrderTx};
use api_client::{LighterClient, NonceAllocator, SignerClient, WsOrderClient, WsTradeClient};
use signer::Network;
use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn Error>;

/// How far below the live best bid the resting order must sit. Wider than the 0.10% minimum on
/// purpose: the gap has to survive the market moving while the order rests.
const MIN_DISTANCE: f64 = 0.01;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// What kind of refusal a failure was, in one word, so the summary line separates a nonce problem
/// from a quota problem from a margin problem without the reader scrolling back through the log.
fn classify(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    let mentions = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if mentions(&["nonce"]) {
        "nonce"
    } else if mentions(&["quota", "rate limit", "too many requests", "429"]) {
        "quota"
    } else if mentions(&["margin", "insufficient", "balance", "not enough"]) {
        "margin"
    } else if mentions(&["post only", "post-only", "would cross"]) {
        "post-only"
    } else if mentions(&["timeout", "timed out", "disconnected", "connection"]) {
        "transport"
    } else {
        "other"
    }
}

/// The first line of a failure, clipped to one screen width: enough to recognise the cause, not
/// enough to wrap the summary.
fn brief(error: &str) -> String {
    let first = error.lines().next().unwrap_or_default().trim();
    let mut clipped: String = first.chars().take(96).collect();
    if clipped.len() < first.len() {
        clipped.push('…');
    }
    clipped
}

/// How to report one pass in the failure summary.
fn describe(count: usize, first: &Option<String>) -> String {
    match (count, first) {
        (0, _) => "none".to_string(),
        (_, Some(error)) => format!("{} — {}", classify(error), brief(error)),
        (_, None) => "unrecorded".to_string(),
    }
}

fn percentile(samples: &[f64], q: f64) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Some(sorted[(((sorted.len() - 1) as f64) * q).round() as usize])
}

/// Cancel every order of ours that is currently live, through the **same** transport that submitted
/// it. Mixing transports hands the same key two independent nonce sequences and the venue answers
/// `21104` (invalid nonce) — which is exactly what happened on the first runs.
async fn cancel_owned(
    client: &LighterClient,
    trader: Option<&WsTradeClient>,
    account: i64,
    market: i16,
    owned: &[u64],
    cancel_samples: &mut Vec<f64>,
) -> Result<(), BoxErr> {
    let page = client
        .get_account_active_orders(account, Some(market as u32), Some(50), None)
        .await?;
    for order in page.items.iter().filter(|o| {
        o.client_order_index
            .map(|c| owned.contains(&c))
            .unwrap_or(false)
    }) {
        let mut cancel = CancelOrderTx::new(market, order.order_index);
        let started = Instant::now();
        let cancelled: Result<(), String> = match trader {
            Some(trader) => trader
                .send(&mut cancel)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => client
                .send_tx(&mut cancel)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string()),
        };
        match cancelled {
            Ok(()) => cancel_samples.push(started.elapsed().as_secs_f64() * 1000.0),
            Err(e) => println!("    cancel failed: {e}"),
        }
    }
    Ok(())
}

fn summarise(label: &str, samples: &[f64], unit: &str) {
    if samples.is_empty() {
        println!("  {label:<22} no samples");
        return;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |q: f64| sorted[(((sorted.len() - 1) as f64) * q).round() as usize];
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    println!(
        "  {label:<22} n={:<4} min={:8.2} p50={:8.2} p90={:8.2} p99={:8.2} max={:9.2} mean={:8.2} {unit}",
        sorted.len(),
        sorted[0],
        at(0.50),
        at(0.90),
        at(0.99),
        sorted[sorted.len() - 1],
        mean
    );
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("This places real orders. Set LIVE_SMOKE=yes to run it.");
        return Ok(());
    }

    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "testnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let host = network.api_base_url().to_string();
    let market: i16 = std::env::var("BENCH_MARKET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let n: usize = std::env::var("BENCH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let batch_n: usize = std::env::var("BENCH_BATCH_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let batch_k: usize = std::env::var("BENCH_BATCH_K")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let floor_n: usize = std::env::var("BENCH_FLOOR_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    let key = std::env::var("API_PRIVATE_KEY")?;
    let account: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = network.chain_id();

    println!("live submit bench — {name} ({host}), chain {chain_id}, market {market}, n={n} each");

    // One nonce stream for this credential, built here and handed to the REST client, so the
    // WebSocket trader can be given **the same** allocator (see the pass loop below). A client per
    // transport would mean two sequences for one key, which the venue answers with `21104`.
    let nonces = Arc::new(NonceAllocator::new());
    let client = LighterClient::new(host.clone(), &key, account, api_key, chain_id)?
        .with_nonce_allocator(nonces.clone());
    let details = client.get_order_book_details(market as u32).await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(1));
    let pscale = 10f64.powi(price_decimals as i32);
    let size_units: i64 = 30; // 0.0003 BTC; the binding constraint is the market's own minimums
    let ws_url = network.ws_url().to_string();

    let mut ws_samples = Vec::new();
    let mut rest_samples = Vec::new();
    // Counted so a table built only from successes cannot hide a flaky transport.
    let mut ws_failures = 0usize;
    let mut rest_failures = 0usize;
    // The first reason per pass, so the summary says *why* a pass failed, not only how often.
    let mut ws_first_failure: Option<String> = None;
    let mut rest_first_failure: Option<String> = None;
    let mut cancel_samples = Vec::new();
    let mut owned: Vec<u64> = Vec::new();

    // ── Stage 1: signing only ────────────────────────────────────────────────
    // `sign_tx` = validate + inject identity/nonce/expiry + hash + sign + render the submitted
    // JSON. No socket is involved, so this measures the SDK's crypto and serialisation and
    // nothing else. Nonces are supplied directly and never submitted, so the allocator is not
    // touched and no gap can be left behind.
    let sign_n: usize = std::env::var("BENCH_SIGN_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    let bench_signer = SignerClient::new(&key, account, api_key, chain_id)?;

    // Warm the signing path before the timed loop. Without this, run 1 can include a
    // cold fixed-base table build and report a millisecond-scale outlier that is not
    // the steady-state cost this stage claims to measure (seen once at 5.1 ms).
    for _ in 0..200 {
        let mut warm = CreateOrderTx::new(
            market,
            now_ms(),
            size_units,
            100,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + 600_000,
        );
        bench_signer.sign_tx(&mut warm, 1)?;
    }

    let nonce_base = now_ms();
    let mut sign_us = Vec::with_capacity(sign_n);
    for i in 0..sign_n {
        let mut tx = CreateOrderTx::new(
            market,
            now_ms() + i as i64,
            size_units,
            100,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + 600_000,
        );
        let started = Instant::now();
        bench_signer.sign_tx(&mut tx, nonce_base + i as i64)?;
        sign_us.push(started.elapsed().as_secs_f64() * 1_000_000.0);
    }
    println!("\nSDK stage — signing + serialisation, no network:");
    summarise("sign_tx (no network)", &sign_us, "us");

    // ── Stage 0: the floor ───────────────────────────────────────────────────
    // A plain authenticated GET on the warm connection. It has no order processing in it, so it is
    // what the SDK pays just to talk to the venue — the number everything else is measured against.
    if floor_n > 0 {
        let mut floor_ms = Vec::with_capacity(floor_n);
        for _ in 0..floor_n {
            let started = Instant::now();
            let book = client.get_order_book_orders(market, 1).await?;
            std::hint::black_box(book.bids.len());
            floor_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        println!("\nnetwork floor — warm GET, no order processing:");
        summarise("GET orderBookOrders", &floor_ms, "ms");
    }

    // Two passes, not interleaved, but **one** nonce stream for the key: `nonces` is the allocator
    // the REST client uses and the one the WebSocket trader is handed, so the two transports share a
    // sequence instead of each starting their own. Two independent sequences for one key hand out
    // the same nonces and the venue answers 21104 (invalid nonce).
    for over_ws in [true, false] {
        let label = if over_ws { "ws" } else { "rest" };

        // Seed the allocator the pass will submit from, **outside** the timed window. A submit that
        // seeds lazily pays a full `/nextNonce` round trip (~11.5 ms) that lands inside the first
        // sample; a transport comparison must not contain one transport's cold start. Priming does
        // not consume a value, so the first order still starts at the venue's own next nonce rather
        // than at seed + 1, which would be a gap.
        let seeded = client.prime_nonce().await?;
        println!("  {label} pass seeded, allocator at nonce {seeded}");

        let trader = if over_ws {
            let ws = WsOrderClient::connect(ws_url.as_str()).await?;
            // The seed source is not book-keeping: an ambiguous submit failure invalidates the
            // allocator, and without a source every later submit of the pass dies with "the nonce
            // allocator is unseeded and this client has no seed source" — before it touches the
            // network. That masked nine of ten WebSocket submissions behind one real failure. The
            // source only runs on such a re-seed, never per submit, so the timed path is unchanged.
            let reseed = client.clone();
            Some(
                WsTradeClient::new(
                    SignerClient::new(&key, account, api_key, chain_id)?,
                    ws,
                    nonces.clone(),
                )
                .with_seed_source(move || {
                    let client = reseed.clone();
                    async move { client.get_nonce().await }
                }),
            )
        } else {
            None
        };

        for i in 0..n {
            // Fresh price every iteration, from the live book.
            let book = client.get_order_book_orders(market, 1).await?;
            let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
            let price = ((best_bid * (1.0 - MIN_DISTANCE)) * pscale).floor() / pscale;
            let coi = now_ms() + i as i64 * 10 + i64::from(!over_ws);
            owned.push(coi as u64);

            let mut tx = CreateOrderTx::new(
                market,
                coi,
                size_units,
                (price * pscale).round() as u32,
                false, // bid
                ORDER_TYPE_LIMIT,
                TIME_IN_FORCE_POST_ONLY,
                false,
                0,
                now_ms() + 600_000, // 10 min: the server rejects short expiries with 21711
            );

            let started = Instant::now();
            let result: Result<(), String> = match &trader {
                Some(trader) => trader
                    .send(&mut tx)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                None => client
                    .send_tx(&mut tx)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
            };
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            match result {
                Ok(()) => {
                    if over_ws {
                        ws_samples.push(elapsed)
                    } else {
                        rest_samples.push(elapsed)
                    }
                    println!("  {:<4} #{i} {elapsed:7.1} ms  @ {price}", label);
                }
                Err(e) => {
                    if over_ws {
                        ws_failures += 1;
                        ws_first_failure.get_or_insert_with(|| e.clone());
                    } else {
                        rest_failures += 1;
                        rest_first_failure.get_or_insert_with(|| e.clone());
                    }
                    // Failures are counted, not dropped: a table built only from
                    // successes flatters the transport that fails more often.
                    println!("  {label:<4} #{i} FAILED: {e}");
                }
            }

            tokio::time::sleep(Duration::from_millis(600)).await;
            cancel_owned(
                &client,
                trader.as_ref(),
                account,
                market,
                &owned,
                &mut cancel_samples,
            )
            .await?;
        }

        // ── Burst: one frame, K orders ───────────────────────────────────────
        // The claim a batching SDK has to defend: K orders cost one round trip, not K. Measured on
        // the WS path only, because that is the path where a batch is a single frame.
        if over_ws && batch_n > 0 {
            let trader = trader.as_ref().expect("ws pass has a trader");
            let mut batch_ms = Vec::with_capacity(batch_n);
            for b in 0..batch_n {
                let book = client.get_order_book_orders(market, 1).await?;
                let best_bid: f64 = book.bids.first().ok_or("no bids")?.price.parse()?;
                let price_ticks = ((best_bid * (1.0 - MIN_DISTANCE)) * pscale).floor() as u32;
                let mut txs: Vec<CreateOrderTx> = (0..batch_k)
                    .map(|j| {
                        let coi = now_ms() * 100 + b as i64 * 10 + j as i64;
                        owned.push(coi as u64);
                        CreateOrderTx::new(
                            market,
                            coi,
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
                match trader.send_batch(&mut txs).await {
                    Ok(_) => batch_ms.push(started.elapsed().as_secs_f64() * 1000.0),
                    Err(e) => {
                        // A burst frame is a WebSocket submission like any other: counted and
                        // attributed here, otherwise a failing burst is invisible in the summary.
                        ws_failures += 1;
                        let message = e.to_string();
                        ws_first_failure.get_or_insert_with(|| message.clone());
                        println!("  batch #{b} FAILED: {message}");
                    }
                }
                tokio::time::sleep(Duration::from_millis(600)).await;
                cancel_owned(
                    &client,
                    Some(trader),
                    account,
                    market,
                    &owned,
                    &mut cancel_samples,
                )
                .await?;
            }
            println!("\nburst — {batch_k} orders in one WebSocket frame:");
            summarise("send_batch", &batch_ms, "ms");
        }
    }

    println!("\nsubmit -> acknowledgement (sign + socket + venue, end to end):");
    summarise("websocket", &ws_samples, "ms");
    summarise("rest", &rest_samples, "ms");
    // Failures are part of the result: a transport that fails 20% of the time must
    // not look identical to one that never does.
    if ws_failures > 0 || rest_failures > 0 {
        println!(
            "  failures                 ws={ws_failures} rest={rest_failures} \
             (excluded from the percentiles; a p99 over successes alone is optimistic)"
        );
        println!(
            "  first failure ws         {}",
            describe(ws_failures, &ws_first_failure)
        );
        println!(
            "  first failure rest       {}",
            describe(rest_failures, &rest_first_failure)
        );
    }
    println!("\ncancel -> acknowledgement:");
    summarise("cancel", &cancel_samples, "ms");

    // What the user actually pays for the SDK: the sign share of the round trip.
    if let (Some(ws_p50), Some(rest_p50)) = (
        percentile(&ws_samples, 0.50),
        percentile(&rest_samples, 0.50),
    ) {
        let sign_p50_ms = percentile(&sign_us, 0.50)
            .map(|us| us / 1000.0)
            .unwrap_or(0.0);
        println!("\nsigning share of the round trip (p50):");
        println!(
            "  ws   {:.1}% of {:.1} ms  (sign {:.3} ms, rest of the path {:.1} ms)",
            sign_p50_ms / ws_p50 * 100.0,
            ws_p50,
            sign_p50_ms,
            ws_p50 - sign_p50_ms
        );
        println!(
            "  rest {:.1}% of {:.1} ms  (sign {:.3} ms, rest of the path {:.1} ms)",
            sign_p50_ms / rest_p50 * 100.0,
            rest_p50,
            sign_p50_ms,
            rest_p50 - sign_p50_ms
        );
    }

    // Final safety check: nothing of ours may still be live.
    let page = client
        .get_account_active_orders(account, Some(market as u32), Some(100), None)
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
    if leftover.is_empty() {
        println!("\nCLEAN: no order from this run is still live.");
        Ok(())
    } else {
        Err(format!(
            "{} order(s) still live; cancel them manually (indices {:?})",
            leftover.len(),
            leftover.iter().map(|o| o.order_index).collect::<Vec<_>>()
        )
        .into())
    }
}
