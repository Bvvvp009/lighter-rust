//! Broad read-only smoke test — exercises the main public GET endpoints.
//!
//! READ-ONLY. No funds moved, no orders placed. Useful as a connectivity +
//! credentials check before running live examples.
//!
//! ```bash
//! cargo run -p api-client --example read_only_smoke
//! ```

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;

    println!("== status ==");
    if let Ok(s) = client.get_status().await {
        println!("  network_id={:?}", s.network_id);
    }

    println!("== my account ==");
    if let Ok(a) = client.get_my_account().await {
        println!("  account_index={}", a.account_index);
    }

    println!("== check api key ==");
    match client.check_api_key().await {
        Ok(()) => println!("  OK: server pubkey matches local key"),
        Err(e) => println!("  WARN: {e}"),
    }

    println!("== order books ==");
    if let Ok(books) = client.get_order_books().await {
        for b in books.iter().take(3) {
            println!("  market_index={:?}", b.market_index);
        }
    }

    println!("== recent trades (market 0) ==");
    if let Ok(trades) = client.get_recent_trades(0, Some(5)).await {
        println!("  {} trades", trades.len());
    }

    println!("== nonce ==");
    if let Ok(n) = client.get_nonce().await {
        println!("  next nonce = {n}");
    }

    Ok(())
}
