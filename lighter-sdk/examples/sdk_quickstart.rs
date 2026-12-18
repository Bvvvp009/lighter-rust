//! Quickstart — the smallest useful Lighter program (umbrella crate).
//!
//! The offline part runs unconditionally with **no credentials and no
//! network**: it constructs a client (using `API_PRIVATE_KEY` when set, an
//! ephemeral throwaway key otherwise), signs one transaction locally, and
//! prints the transaction hash plus the encoded payload size.
//!
//! The live reads — exchange status and your account — sit behind a gate: they
//! run only when `API_PRIVATE_KEY`, `ACCOUNT_INDEX` and `API_KEY_INDEX` are all
//! set **and** `DRY_RUN` is not `1`/`true`.
//!
//! ```bash
//! cargo run -p lighter-sdk --example sdk_quickstart
//! # force offline even when credentials are configured:
//! DRY_RUN=1 cargo run -p lighter-sdk --example sdk_quickstart
//! ```

use lighter_sdk::prelude::*;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_truthy(key: &str) -> bool {
    matches!(std::env::var(key), Ok(v) if v == "1" || v.eq_ignore_ascii_case("true"))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now_ms() -> std::result::Result<i64, std::time::SystemTimeError> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64)
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = env_or("BASE_URL", "https://mainnet.zklighter.elliot.ai");
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    // Offline signing needs a key, not a *credential*: fall back to an
    // ephemeral throwaway key when the operator has not configured one.
    let (private_key, key_source) = match std::env::var("API_PRIVATE_KEY") {
        Ok(key) if !key.trim().is_empty() => (key, "API_PRIVATE_KEY"),
        _ => (
            hex_encode(&KeyManager::generate_schnorr().private_key_bytes()),
            "ephemeral throwaway key",
        ),
    };
    let account_index: i64 = env_or("ACCOUNT_INDEX", "0").parse()?;
    let api_key_index: u8 = env_or("API_KEY_INDEX", "0").parse()?;

    // Constructing a client performs no network I/O.
    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    let signer = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;

    // Sign one transaction, fully offline. Good-till-time needs a non-zero
    // expiry: validate() rejects `0` for this order type.
    let expiry = now_ms()? + 10 * 60 * 1000;
    let mut order = CreateOrderTx::new(
        0,     // market index
        1,     // client order index
        10,    // base amount
        100,   // price, in ticks
        false, // is_ask: false = buy
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false, // reduce_only
        0,     // trigger price
        expiry,
    );
    let payload = signer.sign_tx(&mut order, 7)?;
    let tx_hash = hex_encode(&order.message_hash(chain_id));
    let encoded_size = payload.to_string().len();

    println!("key source = {key_source}");
    println!("tx_hash    = {tx_hash}");
    println!("encoded    = {encoded_size} bytes (signed JSON payload)");

    // Gated live reads: only with a configured account, and never under DRY_RUN.
    if env_truthy("DRY_RUN") {
        println!("live reads skipped: DRY_RUN=1 (offline only).");
    } else if std::env::var("API_PRIVATE_KEY").is_ok()
        && std::env::var("ACCOUNT_INDEX").is_ok()
        && std::env::var("API_KEY_INDEX").is_ok()
    {
        let status = client.get_status().await?;
        println!("network_id    = {:?}", status.network_id);

        let account = client.get_my_account().await?;
        println!("account_index = {}", account.account_index);
    } else {
        println!(
            "live reads skipped: set API_PRIVATE_KEY, ACCOUNT_INDEX and API_KEY_INDEX to run them."
        );
    }

    Ok(())
}
