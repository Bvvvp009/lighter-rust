use api_client::tx::constants::{CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS};
use api_client::tx::{CancelOrderTx, TxInfo};
use api_client::LighterClient;
use std::collections::HashSet;
use std::env;
use std::error::Error;
use tokio::time::{sleep, Duration};

type DynError = Box<dyn Error>;

/// `DRY_RUN=1` prints the transactions this example would send and exits 0. The dry branch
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
    let nonce = tx
        .nonce()
        .or_else(|| {
            env::var("DRY_RUN_NONCE")
                .ok()
                .and_then(|value| value.parse().ok())
        })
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

fn env_var(name: &str) -> Result<String, DynError> {
    env::var(name).map_err(|_| format!("Missing required environment variable: {name}").into())
}

fn parse_target_order_indexes() -> HashSet<i64> {
    env::var("TARGET_ORDER_IDS")
        .ok()
        .map(|value| {
            value
                .split(|ch: char| ch == ',' || ch.is_whitespace())
                .filter_map(|entry| entry.trim().parse::<i64>().ok())
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default()
}

#[tokio::main]
async fn main() -> Result<(), DynError> {
    dotenv::dotenv().ok();

    // Non-secret inputs, read before the dry branch so both paths use the same values.
    let market_index: u32 = env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let target_order_indexes = parse_target_order_indexes();
    let targeted_mode = !target_order_indexes.is_empty();

    // Dry run: which orders exist is only knowable from accountActiveOrders, so two placeholder
    // indexes stand in for the real list and the target filter is applied for real.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        println!("DRY RUN — these are the exact cancels that would be sent, nothing more.");
        println!("  would GET /api/v1/accountActiveOrders?account_index={0}&market_id={market_index}&limit=200 (account_index from ACCOUNT_INDEX)", env::var("ACCOUNT_INDEX").unwrap_or_else(|_| "<ACCOUNT_INDEX>".to_string()));
        // Above MIN_ORDER_INDEX: order_index from accountActiveOrders is a venue index, far larger
        // than any client order index.
        let placeholder_orders = [844_420_424_442_085_i64, 844_420_424_442_186_i64];
        println!(
            "  placeholder resting orders on market {market_index}: {placeholder_orders:?} (the live list comes from that endpoint)"
        );
        if targeted_mode {
            println!(
                "  TARGET_ORDER_IDS {target_order_indexes:?} — only those indexes are cancelled"
            );
        } else {
            println!("  TARGET_ORDER_IDS unset — every resting order on the market is cancelled");
        }
        let mut cancelled = 0;
        let base_nonce: i64 = env::var("DRY_RUN_NONCE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        for order_index in placeholder_orders {
            if targeted_mode && !target_order_indexes.contains(&order_index) {
                println!("  skip order_index {order_index} (not targeted)");
                continue;
            }
            cancelled += 1;
            println!("\n  cancel order_index {order_index} on market {market_index}:");
            let mut tx = CancelOrderTx::new(market_index as i16, order_index);
            // One nonce each, handed out in sequence as the allocator does.
            tx.set_nonce(base_nonce + cancelled - 1);
            dry_preflight(&mut tx);
            println!("  would POST /api/v1/sendTx (tx 15, L2 cancel order)");
        }
        println!(
            "\n  {cancelled} cancel(s) would be sent, then the same active-orders endpoint is re-read to confirm the market is clean."
        );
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
            "refusing to run: this example cancels real orders on the account. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints them without sending)."
        );
        std::process::exit(1);
    }

    let base_url = env_var("BASE_URL")?;
    let account_index: i64 = env_var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env_var("API_KEY_INDEX")?.parse()?;
    let api_key = env_var("API_PRIVATE_KEY")?;

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    let active = client
        .get_account_active_orders(account_index, Some(market_index), Some(200), None)
        .await?
        .items;

    println!(
        "Active orders on market {} before cleanup: {}",
        market_index,
        active.len()
    );
    if targeted_mode {
        println!("Targeted order indexes: {:?}", target_order_indexes);
    }
    for order in &active {
        println!(
            "  order_index={} client_order_index={:?} is_ask={:?} price={:?} base_amount={:?}",
            order.order_index,
            order.client_order_index,
            order.is_ask,
            order.price,
            order.base_amount
        );
    }

    for order in active {
        if targeted_mode && !target_order_indexes.contains(&order.order_index) {
            continue;
        }

        let response = client
            .cancel_order(market_index as i16, order.order_index)
            .await?;
        println!("cancel {} => {}", order.order_index, response);
        sleep(Duration::from_millis(400)).await;
    }

    let remaining = client
        .get_account_active_orders(account_index, Some(market_index), Some(200), None)
        .await?
        .items;
    println!(
        "Active orders on market {} after cleanup: {}",
        market_index,
        remaining.len()
    );

    if targeted_mode {
        for order in remaining
            .iter()
            .filter(|order| target_order_indexes.contains(&order.order_index))
        {
            println!(
                "  remaining targeted order => order_index={} client_order_index={:?} status={:?} price={:?} base_amount={:?}",
                order.order_index,
                order.client_order_index,
                order.status,
                order.price,
                order.base_amount,
            );
        }
    }

    Ok(())
}
