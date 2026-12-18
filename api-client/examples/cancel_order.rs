//! Cancel a single order by market + order index.
//!
//! LIVE. Set `RUN_LIVE_ORDERS=true` and provide `CANCEL_ORDER_INDEX`.
//!
//! `DRY_RUN=1` prints the exact cancel transaction — market index, order index, nonce,
//! expiry and the local pre-flight verdict — and exits 0 without reading a key, building a
//! client or opening a socket.
//!
//! ```bash
//! DRY_RUN=1 cargo run -p api-client --example cancel_order   # print, send nothing
//! RUN_LIVE_ORDERS=true CANCEL_ORDER_INDEX=12345 \
//!   cargo run -p api-client --example cancel_order
//! ```

use api_client::tx::constants::{CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS};
use api_client::tx::{CancelOrderTx, TxInfo};
use api_client::LighterClient;

/// `DRY_RUN=1` prints the transaction this example would send and exits 0. The dry branch
/// reads no credential, builds no client and opens no socket.
fn dry_run_enabled() -> bool {
    std::env::var("DRY_RUN")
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
    let account_index = std::env::var("ACCOUNT_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let api_key_index = std::env::var("API_KEY_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let nonce = std::env::var("DRY_RUN_NONCE")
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
    dotenv::dotenv().ok();

    // Everything the cancel needs except the credentials, read before the dry branch so the
    // printed transaction is the one the live path would build.
    let market_index: i16 = std::env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let cancel_order_index_env: Option<i64> = std::env::var("CANCEL_ORDER_INDEX")
        .ok()
        .and_then(|v| v.parse().ok());

    // Dry run: print and exit 0 — before the gate and before any credential is read.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // The live path requires CANCEL_ORDER_INDEX. Offline there is nothing to cancel, so a
        // placeholder stands in for it and the output says which. It sits above MIN_ORDER_INDEX:
        // a cancel addresses a *venue* order index, which is far larger than any client order index.
        let order_index = cancel_order_index_env.unwrap_or(844_420_424_442_085);
        println!("DRY RUN — this is the exact transaction that would be sent, nothing more.");
        match cancel_order_index_env {
            Some(index) => println!("  order index {index} (CANCEL_ORDER_INDEX)"),
            None => println!(
                "  order index {order_index} PLACEHOLDER — CANCEL_ORDER_INDEX is unset; the live path refuses to run without it"
            ),
        }
        println!("  market index {market_index} (ORDER_BOOK_INDEX, default 0)");
        println!("  target: one resting order, found by its venue order index — not a client_order_index");
        let mut tx = CancelOrderTx::new(market_index, order_index);
        dry_preflight(&mut tx);
        println!("  would POST /api/v1/sendTx (tx 15, L2 cancel order)");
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
            "refusing to run: this example cancels a real order. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints it without sending)."
        );
        std::process::exit(1);
    }

    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let order_index: i64 = std::env::var("CANCEL_ORDER_INDEX")?.parse()?;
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

    let resp = client.cancel_order(market_index, order_index).await?;
    println!("cancel_order: {}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}
