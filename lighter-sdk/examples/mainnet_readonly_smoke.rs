//! Read-only mainnet smoke test (umbrella crate).
//!
//! Runs against `https://mainnet.zklighter.elliot.ai` with **no credentials and
//! no flag gate**: the public reads (status, order books, recent trades) and the
//! sign-only auth-token build always run, and every read reports `OK`, `FAIL` or
//! `SKIP` by name. Account reads run when `ACCOUNT_INDEX` / API-key credentials
//! are configured; without them they are skipped with a note, never failed.
//!
//! The process exits 0 when every attempted read succeeded, and non-zero with
//! the list of failed reads otherwise — a failure always names which read
//! failed. There is no `READONLY_TIMEOUT_SECS` guard because none is needed: the
//! shared HTTP client already applies a 30 s request timeout (and a 10 s connect
//! timeout), so a stuck request fails instead of hanging.
//!
//! ```bash
//! cargo run -p lighter-sdk --example mainnet_readonly_smoke
//! ```

use lighter_sdk::prelude::*;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = env_or("BASE_URL", "https://mainnet.zklighter.elliot.ai");
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    // No credentials needed: the client must be constructible either way, so an
    // ephemeral throwaway key stands in when none is configured. Every read
    // below that would *use* the key's identity is gated on the credentials
    // actually being present.
    let private_key = match std::env::var("API_PRIVATE_KEY") {
        Ok(key) if !key.trim().is_empty() => key,
        _ => hex_encode(&KeyManager::generate_schnorr().private_key_bytes()),
    };
    let account_index: i64 = env_or("ACCOUNT_INDEX", "0").parse()?;
    let api_key_index: u8 = env_or("API_KEY_INDEX", "0").parse()?;
    let has_account = std::env::var("ACCOUNT_INDEX").is_ok();
    let has_creds = has_account
        && std::env::var("API_PRIVATE_KEY").is_ok()
        && std::env::var("API_KEY_INDEX").is_ok();

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;

    let mut ok = 0usize;
    let mut failed: Vec<&'static str> = Vec::new();

    println!("== status ==");
    match client.get_status().await {
        Ok(s) => {
            ok += 1;
            println!("  OK network_id={:?}", s.network_id);
        }
        Err(e) => {
            failed.push("status");
            println!("  FAIL status: {e}");
        }
    }
    println!("== order books ==");
    match client.get_order_books().await {
        Ok(b) => {
            ok += 1;
            println!("  OK {} markets", b.len());
        }
        Err(e) => {
            failed.push("order_books");
            println!("  FAIL order_books: {e}");
        }
    }
    println!("== recent trades ==");
    match client.get_recent_trades(0, Some(3)).await {
        Ok(t) => {
            ok += 1;
            println!("  OK {} trades", t.len());
        }
        Err(e) => {
            failed.push("recent_trades");
            println!("  FAIL recent_trades: {e}");
        }
    }
    println!("== auth token ==");
    match client.create_auth_token(600) {
        Ok(t) => {
            ok += 1;
            println!("  OK len={} (sign-only, never sent)", t.len());
        }
        Err(e) => {
            failed.push("auth_token");
            println!("  FAIL auth_token: {e}");
        }
    }
    println!("== my account ==");
    if has_account {
        match client.get_my_account().await {
            Ok(a) => {
                ok += 1;
                println!("  OK account_index={}", a.account_index);
            }
            Err(e) => {
                failed.push("my_account");
                println!("  FAIL my_account: {e}");
            }
        }
    } else {
        println!("  SKIP my_account (set ACCOUNT_INDEX to read an account)");
    }
    println!("== check api key ==");
    if has_creds {
        match client.check_api_key().await {
            Ok(()) => {
                ok += 1;
                println!("  OK");
            }
            Err(e) => {
                failed.push("check_api_key");
                println!("  FAIL check_api_key: {e}");
            }
        }
    } else {
        println!("  SKIP check_api_key (set API_PRIVATE_KEY, ACCOUNT_INDEX and API_KEY_INDEX)");
    }

    println!();
    if failed.is_empty() {
        println!("{ok} read(s) OK, 0 failed");
        Ok(())
    } else {
        Err(format!("{} read(s) failed: {}", failed.len(), failed.join(", ")).into())
    }
}
