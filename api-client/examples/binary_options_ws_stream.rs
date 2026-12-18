//! Read-only binary-options WebSocket smoke: order book, public trades, BO stats,
//! and the event's underlying-price candle stream. Never signs or submits orders.
//!
//! ```bash
//! BO_MARKET_ID=<active-event-market-id> cargo run -p api-client --example binary_options_ws_stream
//! ```

use api_client::websocket::{WsMessage, WsOrderBookApply, WsOrderBookState};
use api_client::WebSocketClient;
use std::time::Duration;

/// `DRY_RUN=1` (or `true`): print every subscription it would open and exit 0. This example is
/// read-only, but it is not offline — without this it can only fail on a machine with no network.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn dry_run_report() {
    let market_id_raw = std::env::var("BO_MARKET_ID");
    let symbol = std::env::var("BO_SYMBOL").unwrap_or_else(|_| "btc".to_string());
    let duration = std::env::var("BO_DURATION").unwrap_or_else(|_| "1h".to_string());
    let resolution = std::env::var("BO_RESOLUTION").unwrap_or_else(|_| "1s".to_string());
    let base_url = std::env::var("BASE_URL")
        .unwrap_or_else(|_| "https://mainnet.zklighter.elliot.ai".to_string());
    let ws_url = std::env::var("WS_URL").unwrap_or_else(|_| ws_url_from_rest(&base_url));

    println!("DRY RUN — binary-options WS stream (read-only; no socket is opened)\n");
    println!("  rest base url    : {base_url}");
    println!("  ws url           : {ws_url}");
    println!("  auth             : none — these are public market-data channels");
    match market_id_raw {
        Ok(raw) if !raw.trim().is_empty() => {
            println!("  BO_MARKET_ID     : {raw}");
            match raw.trim().parse::<i64>() {
                Ok(id) => {
                    println!("  market index     : {id} (the same integer; must fit u32)");
                    println!("  would subscribe  : order_book/{id}");
                    println!("                     trade/{id}");
                    println!("                     bo_market_stats/{id}");
                }
                Err(_) => println!(
                    "  market index     : WOULD BE REFUSED — BO_MARKET_ID is not an integer"
                ),
            }
        }
        _ => {
            println!("  BO_MARKET_ID     : <unset — required; the live path parses it with `?`>");
            println!("  would subscribe  : order_book/<BO_MARKET_ID>, trade/<BO_MARKET_ID>,");
            println!("                     bo_market_stats/<BO_MARKET_ID>");
        }
    }
    println!("                     up_down_candle/{symbol}/{duration}/{resolution}");
    println!();
    println!(
        "  market_id source : the active event's market id from GET /api/v1/events — a settled or"
    );
    println!(
        "                     not-yet-opened id gets no frames, and the live path then fails with"
    );
    println!("                     \"missing BO stream snapshots\".");
    println!(
        "  runtime budget   : 10s to connect, 15s of frames, then a pass/fail on whether the book,"
    );
    println!("                     stats and candle streams each produced at least one frame");
    println!();
    println!("done: no socket was opened.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the first env `?` on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    dotenv::dotenv().ok();

    let market_id: i64 = std::env::var("BO_MARKET_ID")?.parse()?;
    let market_index: u32 = market_id.try_into()?;
    let symbol = std::env::var("BO_SYMBOL").unwrap_or_else(|_| "btc".to_string());
    let duration = std::env::var("BO_DURATION").unwrap_or_else(|_| "1h".to_string());
    let resolution = std::env::var("BO_RESOLUTION").unwrap_or_else(|_| "1s".to_string());
    let base_url = std::env::var("BASE_URL")
        .unwrap_or_else(|_| "https://mainnet.zklighter.elliot.ai".to_string());
    let ws_url = std::env::var("WS_URL").unwrap_or_else(|_| ws_url_from_rest(&base_url));

    // These market-data channels are public; no auth token or account credentials needed.
    let ws = WebSocketClient::new(ws_url.clone(), None);
    let mut rx = ws.connect().await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Some(WsMessage::Connected(_)) => return Ok::<(), Box<dyn std::error::Error>>(()),
                Some(WsMessage::Error(error)) => return Err(error.into()),
                Some(_) => continue,
                None => return Err("WebSocket ended before connecting".into()),
            }
        }
    })
    .await??;

    ws.subscribe_order_book(market_index).await?;
    ws.subscribe_trade(market_id).await?;
    ws.subscribe_bo_market_stats(market_id).await?;
    ws.subscribe_up_down_candle(&symbol, &duration, &resolution)
        .await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut book = WsOrderBookState::default();
    let mut book_frames = 0usize;
    let mut stats_frames = 0usize;
    let mut candle_frames = 0usize;
    let mut trades = 0usize;

    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(WsMessage::OrderBook(update))) => match book.apply(&update) {
                WsOrderBookApply::Snapshot | WsOrderBookApply::Update => {
                    book_frames += 1;
                    println!(
                        "order_book {} nonce={:?} best_bid={:?} best_ask={:?}",
                        update.msg_type,
                        book.nonce(),
                        book.best_bid(),
                        book.best_ask()
                    );
                }
                WsOrderBookApply::Gap { expected, received } => {
                    return Err(format!(
                            "order-book nonce gap for market {market_id}: expected begin_nonce={expected}, got {received}; resubscribe before using the book"
                        )
                        .into());
                }
                WsOrderBookApply::AwaitingSnapshot => {
                    return Err("order-book delta arrived before a full snapshot".into());
                }
                WsOrderBookApply::Ignored => {}
            },
            Ok(Some(WsMessage::Trade(update))) => {
                trades += update.trades.len() + update.liquidation_trades.len();
                println!(
                    "trade update: trades={} liquidations={}",
                    update.trades.len(),
                    update.liquidation_trades.len()
                );
            }
            Ok(Some(WsMessage::BoMarketStats(update))) => {
                if let Some(stats) = update.market(market_id) {
                    stats_frames += 1;
                    println!(
                        "bo_market_stats market={} status={:?} bid={:?} ask={:?} mid={:?}",
                        market_id,
                        stats.status,
                        stats.best_bid_price,
                        stats.best_ask_price,
                        stats.mid_price
                    );
                }
            }
            Ok(Some(WsMessage::UpDownCandle(update))) => {
                candle_frames += 1;
                if let Some(latest) = update.candles.last() {
                    println!(
                        "up_down_candle {}/{} {} timestamp={} close={}",
                        latest.symbol,
                        latest.duration,
                        latest.resolution,
                        latest.timestamp,
                        latest.close
                    );
                }
            }
            Ok(Some(WsMessage::Error(error))) => return Err(error.into()),
            Ok(Some(WsMessage::Unknown(value))) if value.get("error").is_some() => {
                return Err(format!("WebSocket server rejected a subscription: {value}").into());
            }
            Ok(Some(WsMessage::Shutdown { close_in_ms })) => {
                eprintln!("server is draining; close_in_ms={close_in_ms:?}");
            }
            Ok(Some(other)) => println!("ws: {other:?}"),
            Ok(None) => break,
            Err(_) => break,
        }
    }

    if book_frames == 0 || stats_frames == 0 || candle_frames == 0 {
        return Err(format!(
            "missing BO stream snapshots: order_book={book_frames}, stats={stats_frames}, candles={candle_frames}; check the active market ID and event metadata"
        )
        .into());
    }
    println!("read-only BO stream complete: trades observed={trades}");
    Ok(())
}

fn ws_url_from_rest(rest: &str) -> String {
    let base = rest.trim_end_matches('/');
    if let Some(host) = base.strip_prefix("https://") {
        format!("wss://{host}/stream")
    } else if let Some(host) = base.strip_prefix("http://") {
        format!("ws://{host}/stream")
    } else {
        format!("wss://{base}/stream")
    }
}
