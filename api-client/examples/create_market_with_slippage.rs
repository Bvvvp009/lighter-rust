use api_client::tx::constants::{
    CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS, ORDER_TYPE_MARKET, TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::LighterClient;
use std::env;

/// `DRY_RUN=1` prints the transaction this example would send and exits 0. The dry branch
/// reads no credential, builds no client and opens no socket.
fn dry_run_enabled() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// Fill the fields `send_tx` fills before signing, then print the offline pre-flight verdict.
/// `validate()` is pure, so this needs no key and no network.
fn dry_preflight<T: TxInfo>(tx: &mut T) {
    let account_index = env::var("ACCOUNT_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let api_key_index = env::var("API_KEY_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let nonce = env::var("DRY_RUN_NONCE")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    tx.set_identity(account_index, api_key_index);
    tx.set_nonce(nonce);
    tx.set_expired_at(now_ms() + DEFAULT_EXPIRE_TIME_MS);
    println!(
        "  account {account_index} / api key {api_key_index} / nonce {nonce} (DRY_RUN_NONCE; the live path takes it from GET /api/v1/nextNonce) / expired_at {}",
        tx.expired_at()
    );
    match tx.validate() {
        Ok(()) => println!("  local pre-flight (the checks send_tx runs before signing): OK"),
        Err(err) => println!(
            "  local pre-flight (the checks send_tx runs before signing): REJECTED — {err}"
        ),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", "═".repeat(80));
    println!("🚀 MARKET ORDER WITH SLIPPAGE PROTECTION");
    println!("{}", "═".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // The order is fully determined by these values, so the dry run and the live path derive
    // from one source instead of keeping two copies of the numbers.
    let market_index: i16 = 0; // ETH-USD
    let client_order_index: i64 = 600;
    let base_amount: i64 = 1000; // 1000 / 10^size_decimals 4 = 0.1 ETH
    let max_price_ticks: u32 = 420_000; // $4200.00 = example price $4000 + 5% slippage
    let is_ask = false; // BUY

    // Opens/adds to a position, so it must not be reduce-only.
    let reduce_only = false;

    // Dry run: derive, print, exit 0 — before the gate and before any credential is read.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path reads these from GET /api/v1/orderBookDetails?market_id=0.
        let price_decimals: i32 = 2;
        let size_decimals: i32 = 4;
        let min_quote_amount: f64 = 10.0;
        let price_real = f64::from(max_price_ticks) / 10f64.powi(price_decimals);
        let size_real = base_amount as f64 / 10f64.powi(size_decimals);
        println!("DRY RUN — this is the exact order that would be sent, nothing more.");
        println!("  market {market_index} / side BUY (is_ask 0) / order type MARKET ({ORDER_TYPE_MARKET}) / time in force IOC ({TIME_IN_FORCE_IMMEDIATE_OR_CANCEL}) / order_expiry 0");
        println!("  avg_execution_price {max_price_ticks} ticks = ${price_real:.2} (price_decimals {price_decimals} placeholder)");
        println!("  base_amount {base_amount} units = {size_real:.4} (size_decimals {size_decimals} placeholder)");
        println!(
            "  notional at the cap ≈ ${:.2} vs min_quote_amount ${min_quote_amount:.2} (placeholder)",
            price_real * size_real
        );
        println!("  client_order_index {client_order_index} / reduce_only {reduce_only} — this example opens/adds, it is not a close / trigger_price 0");
        let mut tx = CreateOrderTx::new(
            market_index,
            client_order_index,
            base_amount,
            max_price_ticks,
            is_ask,
            ORDER_TYPE_MARKET,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            reduce_only,
            0,
            0,
        );
        dry_preflight(&mut tx);
        println!("  would POST /api/v1/sendTx (tx 14, L2 create order)");
        println!("\nDRY RUN complete — nothing was signed or sent.");
        return Ok(());
    }

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example places a live market order with a slippage limit. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints it without sending)."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    println!("📋 Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    // Create a market order with slippage protection
    // This example buys 0.1 ETH but with a maximum slippage of 5%
    // If current price is $4000, max acceptable price is $4200 (5% higher)
    println!("📝 Creating market order with slippage protection...");
    println!("  Market: ETH-USD (index 0)");
    println!("  Amount: 0.1 ETH");
    println!("  Type: Market Buy");
    println!("  Current Price (example): ~$4000");
    println!("  Max Slippage: 5%");
    println!("  Max Price: $4200");
    println!();

    let response = client
        .create_market_order(
            market_index,       // market_index (0 = ETH-USD)
            client_order_index, // client_order_index
            base_amount,        // base_amount (1000 units / 10^size_decimals 4 = 0.1 ETH)
            max_price_ticks,    // avg_execution_price (max price with 5% slippage tolerance)
            is_ask,             // is_ask (false = buy order)
            reduce_only,        // reduce_only (false = may open/add; a close would pass true)
        )
        .await?;

    println!("✅ Order submitted!");
    println!("📥 Response:");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();

    let code = response["code"].as_i64().unwrap_or_default();
    if code == 200 {
        println!("✅ Market order created successfully!");
        println!("   Order will execute at best available price up to $4200");
        if let Some(tx_hash) = response["tx_hash"].as_str() {
            println!("📜 Transaction Hash: {}", tx_hash);
        }
    } else {
        println!("⚠️  Order returned code: {}", code);
        if let Some(msg) = response["message"].as_str() {
            println!("   Message: {}", msg);
        }
    }

    Ok(())
}
