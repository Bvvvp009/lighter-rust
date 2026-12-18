//! Quickstart — the smallest useful Lighter program.
//!
//! READ-ONLY. Reads exchange status, your account, and the first order book.
//! No funds are moved and no orders are placed.
//!
//! ```bash
//! cargo run -p api-client --example quickstart
//! ```
//!
//! Requires `.env` (or env vars) with `BASE_URL`, `API_PRIVATE_KEY`,
//! `ACCOUNT_INDEX`, `API_KEY_INDEX`. See `.env.example`.

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    // For testnet use CHAIN_ID_TESTNET instead.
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

    // 1. Exchange health/status.
    let status = client.get_status().await?;
    println!("network_id   = {:?}", status.network_id);
    println!("timestamp    = {:?}", status.timestamp);

    // 2. Your account.
    let account = client.get_my_account().await?;
    println!("account_index= {}", account.account_index);

    // 3. The first order book (market 0).
    if let Ok(book) = client.get_order_book(0).await {
        println!("market 0     = {:?}", book.market_index);
    }

    Ok(())
}
