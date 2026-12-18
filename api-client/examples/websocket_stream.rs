//! Subscribe to a market order-book stream over WebSocket.
//!
//! READ-ONLY (only reads market data). Prints order-book updates for ~15s.
//!
//! ```bash
//! cargo run -p api-client --example websocket_stream
//! ```

use api_client::websocket::WsMessage;
use api_client::WebSocketClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = std::env::var("BASE_URL")?;
    let market_index: u32 = std::env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    // Market order books are public; do not send an unnecessary account auth frame.
    let ws_url = ws_url_from_rest(&base_url);
    let ws = WebSocketClient::new(ws_url, None);

    let mut rx = ws.connect().await?;
    // `connect()` starts the socket task; wait for its connected frame before subscribing,
    // otherwise the subscription can race ahead of command-channel initialization.
    tokio::time::timeout(tokio::time::Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Some(WsMessage::Connected(_)) => return Ok::<(), Box<dyn std::error::Error>>(()),
                Some(WsMessage::Error(error)) => return Err(error.into()),
                Some(_) => continue,
                None => return Err("WebSocket stream ended before connecting".into()),
            }
        }
    })
    .await??;
    ws.subscribe_order_book(market_index).await?;

    // Drain updates for 15 seconds. Treat protocol errors and an empty stream as failures;
    // otherwise a server-side subscription rejection would look like a successful smoke test.
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(15);
    let mut updates = 0usize;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(WsMessage::OrderBook(u))) => {
                updates += 1;
                println!(
                    "order_book update: market={} asks={} bids={}",
                    u.market_id,
                    u.order_book.asks.len(),
                    u.order_book.bids.len()
                );
            }
            Ok(Some(WsMessage::Error(error))) => return Err(error.into()),
            Ok(Some(WsMessage::Unknown(value))) if value.get("error").is_some() => {
                return Err(format!("WebSocket server rejected subscription: {value}").into());
            }
            Ok(Some(other)) => println!("ws: {other:?}"),
            Ok(None) => break,
            Err(_) => break, // 15s elapsed
        }
    }
    if updates == 0 {
        return Err(format!("no order-book updates received for market {market_index}").into());
    }
    Ok(())
}

fn ws_url_from_rest(rest: &str) -> String {
    let base = rest.trim_end_matches('/');
    if let Some(host) = base.strip_prefix("https://") {
        return format!("wss://{host}/stream");
    }
    if let Some(host) = base.strip_prefix("http://") {
        return format!("ws://{host}/stream");
    }
    format!("wss://{base}/stream")
}
