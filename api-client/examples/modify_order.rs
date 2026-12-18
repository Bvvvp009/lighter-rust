use api_client::tx::constants::{CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS};
use api_client::tx::{ModifyOrderTx, TxInfo};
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
    println!("{}", "=".repeat(80));
    println!(">> MODIFY EXISTING ORDER");
    println!("{}", "=".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // The modify is fully determined by these values, so the dry run and the live path derive
    // from one source instead of keeping two copies of the numbers.
    let market_index: i16 = 0;
    // A *server* order index: the venue allocates these above 2^48, so a small value like 200 is a
    // client_order_index in disguise and is now refused locally. Override with a real one from
    // accountActiveOrders, or let this placeholder stand in for the dry run.
    let order_index: i64 = std::env::var("ORDER_INDEX")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(1 << 48); // MIN_ORDER_INDEX: the smallest value the venue could have issued
    let base_amount: i64 = 1100; // 0.11 ETH at size_decimals 4
    let price_ticks: u32 = 410_000; // $4100.00 at price_decimals 2
    let trigger_price: u32 = 0;

    // Dry run: derive, print, exit 0 — before the gate and before any credential is read.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path reads these from GET /api/v1/orderBookDetails?market_id=0.
        let price_decimals: i32 = 2;
        let size_decimals: i32 = 4;
        let price_real = f64::from(price_ticks) / 10f64.powi(price_decimals);
        let size_real = base_amount as f64 / 10f64.powi(size_decimals);
        println!("DRY RUN — this is the exact transaction that would be sent, nothing more.");
        println!("  market {market_index} / order_index {order_index} (server index, not client_order_index)");
        println!("  new base_amount {base_amount} units = {size_real:.4} (size_decimals {size_decimals} placeholder)");
        println!("  new price {price_ticks} ticks = ${price_real:.2} (price_decimals {price_decimals} placeholder) / trigger_price {trigger_price}");
        println!(
            "  new notional ≈ ${:.2} vs min_quote_amount $10.00 (placeholder)",
            price_real * size_real
        );
        let mut tx = ModifyOrderTx::new(
            market_index,
            order_index,
            base_amount,
            price_ticks,
            trigger_price,
        );
        dry_preflight(&mut tx);
        println!("  would POST /api/v1/sendTx (tx 17, L2 modify order)");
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
            "refusing to run: this example modifies a live order. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints it without sending)."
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

    println!("📝 Modifying order {}...", order_index);
    println!("  New size: 1100 units (0.11 ETH)");
    println!("  New price: $4100");
    println!();

    let modify_request = api_client::tx::ModifyOrderTx::new(
        market_index,  // market_index
        order_index,   // order_index of the resting order
        base_amount,   // base_amount
        price_ticks,   // price
        trigger_price, // trigger_price
    );

    let response = client.modify_order(modify_request).await?;

    println!("✅ Modify request submitted!");
    println!("📥 Response:");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();

    let code = response["code"].as_i64().unwrap_or_default();
    if code == 200 {
        println!("✅ Order modified successfully!");
        if let Some(tx_hash) = response["tx_hash"].as_str() {
            println!("📜 Transaction Hash: {}", tx_hash);
        }
    } else {
        println!("⚠️  Modify returned code: {}", code);
        if let Some(msg) = response["message"].as_str() {
            println!("   Message: {}", msg);
        }
    }

    Ok(())
}
