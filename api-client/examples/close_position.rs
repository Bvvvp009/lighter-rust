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
    println!("🚀 CLOSE PERPETUAL POSITION");
    println!("{}", "═".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // Non-secret inputs, read before the dry branch so both paths use the same values.
    let market_index: u8 = env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let avg_execution_price: i64 = env::var("AVG_EXECUTION_PRICE")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(350_000);

    // Dry run: the position size is the one input this example cannot know offline — it lives in
    // GET /api/v1/account?by=index, positions[] -> base_amount for the market. Everything after
    // that is arithmetic, so a placeholder size stands in and the rest is derived for real.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path reads these from GET /api/v1/orderBookDetails?market_id=0.
        let price_decimals: i32 = 2;
        let size_decimals: i32 = 4;
        let min_quote_amount: f64 = 10.0;
        let position_size: i64 = 1000; // 0.1 (size_decimals 4) long — a placeholder position
        println!("DRY RUN — this is the exact order that would be sent, nothing more.");
        println!(
            "  would GET /api/v1/account (account index from ACCOUNT_INDEX) and read positions[market_index={market_index}].base_amount"
        );
        println!("  placeholder position size {position_size} units = {:.4} (size_decimals {size_decimals} placeholder)", position_size as f64 / 10f64.powi(size_decimals));
        let close_side_is_ask = position_size > 0;
        let close_amount = position_size.abs();
        let price_real = avg_execution_price as f64 / 10f64.powi(price_decimals);
        let size_real = close_amount as f64 / 10f64.powi(size_decimals);
        println!(
            "  derived side {} (is_ask {}) from the sign of the position, base_amount {close_amount} units = {size_real:.4}",
            if close_side_is_ask { "SELL" } else { "BUY" },
            u8::from(close_side_is_ask)
        );
        println!("  avg_execution_price {avg_execution_price} ticks = ${price_real:.2} (price_decimals {price_decimals} placeholder) / order type MARKET ({ORDER_TYPE_MARKET}) / time in force IOC ({TIME_IN_FORCE_IMMEDIATE_OR_CANCEL}) / order_expiry 0");
        println!(
            "  notional ≈ ${:.2} vs min_quote_amount ${min_quote_amount:.2} (placeholder)",
            price_real * size_real
        );
        // A close is only a close if it covers the whole position. Anything smaller leaves a
        // remainder open, which is the case a caller most often believes it has handled.
        let close_remainder = position_size.abs().saturating_sub(close_amount);
        if close_remainder == 0 {
            println!("  close size {close_amount} units = |position| {} units — a full close, nothing is left behind", position_size.abs());
        } else {
            println!("  ⚠️  PARTIAL CLOSE: close size {close_amount} units is smaller than the position {} units — {close_remainder} units would stay open", position_size.abs());
        }
        println!("  reduce_only true — this order can only reduce, it cannot flip the position");
        println!("  client_order_index 400 / trigger_price 0");
        let mut tx = CreateOrderTx::new(
            market_index as i16,
            400,
            close_amount,
            avg_execution_price as u32,
            close_side_is_ask,
            ORDER_TYPE_MARKET,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            true, // reduce_only: a close must never be able to open the opposite position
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
            "refusing to run: this example closes a live position with a real order. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints it without sending)."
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

    // Close a position by creating a market order with reduce_only flag
    // This example closes a position on the configured market index.
    println!("📝 Closing ETH position...");
    println!("  Market index: {}", market_index);
    println!("  Type: Market order");
    println!("  Effect: Closes the current live position size");
    println!();
    println!(
        "⚠️  Note: Use with caution - this will close your position immediately at market price"
    );
    println!();

    let account = client.get_my_account().await?;
    let position_size = account
        .positions
        .unwrap_or_default()
        .into_iter()
        .find(|position| position.market_index == market_index as u32)
        .and_then(|position| {
            position
                .base_amount
                .as_deref()
                .and_then(|value| value.trim().parse::<f64>().ok())
                .map(|value| value.round() as i64)
        })
        .unwrap_or(0);

    if position_size == 0 {
        println!("ℹ No open position found on market {}", market_index);
        return Ok(());
    }

    let close_side_is_ask = position_size > 0;
    let close_amount = position_size.abs();

    // The close is sized from the live position, so the two agree by construction — this check is
    // here so a future edit that rounds or caps the size is loud instead of quiet. `reduce_only`
    // is the backstop: even a stale size can only shrink the position, never flip it.
    let close_remainder = position_size.abs().saturating_sub(close_amount);
    if close_remainder == 0 {
        println!(
            "  close size {close_amount} units = |position| {} units — a full close",
            position_size.abs()
        );
    } else {
        println!("  ⚠️  PARTIAL CLOSE: close size {close_amount} units is smaller than the position {} units — {close_remainder} units would stay open", position_size.abs());
    }

    // Create a market close order on the exact live position size, reduce-only: an order that can
    // only shrink the position cannot open the opposite one if the size above is ever stale.
    let response = client
        .create_market_order(
            market_index as i16,        // market_index
            400,                        // client_order_index
            close_amount,               // base_amount
            avg_execution_price as u32, // avg_execution_price (acceptable slippage)
            close_side_is_ask,          // is_ask (true = sell, closes long position)
            true,                       // reduce_only: close/reduce, never open
        )
        .await?;

    println!("✅ Close order submitted!");
    println!("📥 Response:");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();

    let code = response["code"].as_i64().unwrap_or_default();
    if code == 200 {
        println!("✅ Position closed successfully!");
        if let Some(tx_hash) = response["tx_hash"].as_str() {
            println!("📜 Transaction Hash: {}", tx_hash);
        }
    } else {
        println!("⚠️  Close order returned code: {}", code);
        if let Some(msg) = response["message"].as_str() {
            println!("   Message: {}", msg);
        }
    }

    Ok(())
}
