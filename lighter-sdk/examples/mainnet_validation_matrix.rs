//! One-command validation matrix (umbrella crate).
//!
//! Prints a pass/fail/skip table covering signing, read-only REST endpoints,
//! and — when `LIGHTER_LIVE_CHECKS=1` is set — a safe live trading round-trip
//! (places a limit order far below mid, then immediately cancels it).
//!
//! No credentials are required for the read-only rows: an ephemeral throwaway
//! key stands in for signing, and the account/API-key rows are skipped (not
//! failed) when the matching environment is not configured. The live rows are
//! gated on `LIGHTER_LIVE_CHECKS` **and** on credentials being present — placing
//! an order without `RUN_LIVE_ORDERS`-style intent is never the default.
//!
//! ```bash
//! # Read-only (safe)
//! cargo run -p lighter-sdk --example mainnet_validation_matrix
//! # Live trading checks (still needs credentials; never set implicitly)
//! LIGHTER_LIVE_CHECKS=1 cargo run -p lighter-sdk --example mainnet_validation_matrix
//! ```

use lighter_sdk::prelude::*;

struct Check {
    name: &'static str,
    verdict: &'static str,
    detail: String,
}

impl Check {
    fn pass(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            verdict: "PASS",
            detail: detail.into(),
        }
    }
    fn fail(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            verdict: "FAIL",
            detail: detail.into(),
        }
    }
    fn skip(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            verdict: "SKIP",
            detail: detail.into(),
        }
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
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
    let market_index: i16 = env_or("ORDER_BOOK_INDEX", "0").parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let live = std::env::var("LIGHTER_LIVE_CHECKS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    // Signing works without a configured credential: an ephemeral throwaway key
    // keeps the sign-only rows runnable on a bare checkout.
    let (private_key, key_source) = match std::env::var("API_PRIVATE_KEY") {
        Ok(key) if !key.trim().is_empty() => (key, "API_PRIVATE_KEY"),
        _ => (
            hex_encode(&KeyManager::generate_schnorr().private_key_bytes()),
            "ephemeral",
        ),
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
    let mut checks: Vec<Check> = Vec::new();

    // Sign-only: build an auth token offline.
    let signer = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;
    match signer.create_auth_token(60) {
        Ok(t) => checks.push(Check::pass(
            "auth_token",
            format!("len={} ({key_source})", t.len()),
        )),
        Err(e) => checks.push(Check::fail("auth_token", e.to_string())),
    }

    // Sign-only: sign a create-order tx offline with an explicit nonce.
    // GTT needs a non-zero expiry — validate() rejects `0` for this order type.
    let sign_expiry = now_ms()? + 10 * 60 * 1000;
    let mut order = CreateOrderTx::new(
        market_index,
        1,
        10,
        100,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        sign_expiry,
    );
    match signer.sign_tx(&mut order, 7) {
        Ok(v) => checks.push(Check::pass(
            "sign_tx",
            format!(
                "sig_len>0={}",
                v["Sig"].as_str().map(|s| s.len() > 20).unwrap_or(false)
            ),
        )),
        Err(e) => checks.push(Check::fail("sign_tx", e.to_string())),
    }

    // Read-only: status.
    match client.get_status().await {
        Ok(s) => checks.push(Check::pass(
            "status",
            format!("network_id={:?}", s.network_id),
        )),
        Err(e) => checks.push(Check::fail("status", e.to_string())),
    }
    // Read-only: account (needs an account index to read; public endpoint).
    if has_account {
        match client.get_my_account().await {
            Ok(a) => checks.push(Check::pass("account", format!("idx={}", a.account_index))),
            Err(e) => checks.push(Check::fail("account", e.to_string())),
        }
    } else {
        checks.push(Check::skip(
            "account",
            "set ACCOUNT_INDEX to read an account",
        ));
    }
    // Read-only: API key verification against server (needs real credentials —
    // the check compares the local public key with the registered one).
    if has_creds {
        match client.check_api_key().await {
            Ok(()) => checks.push(Check::pass("check_api_key", "ok")),
            Err(e) => checks.push(Check::fail("check_api_key", e.to_string())),
        }
    } else {
        checks.push(Check::skip(
            "check_api_key",
            "set API_PRIVATE_KEY, ACCOUNT_INDEX and API_KEY_INDEX",
        ));
    }

    // Live: place + cancel a limit order (far below mid), gated on
    // LIGHTER_LIVE_CHECKS and on credentials being present.
    if live && !has_creds {
        checks.push(Check::fail(
            "create_order",
            "LIGHTER_LIVE_CHECKS is set but credentials are not",
        ));
    } else if live {
        let coi = now_ms()?;
        // The venue drops the order at this timestamp even if this process dies,
        // so an interrupted run cannot leave a resting order behind.
        let expiry = coi + 10 * 60 * 1000;
        let order = CreateOrderTx::new(
            market_index,
            coi,
            10,
            100,
            false,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            expiry,
        );
        match client.create_order(order).await {
            Ok(resp) => {
                let idx = resp["order_index"].as_i64().or(resp["index"].as_i64());
                checks.push(Check::pass("create_order", format!("idx={:?}", idx)));
                if let Some(i) = idx {
                    match client.cancel_order(market_index, i).await {
                        Ok(_) => checks.push(Check::pass("cancel_order", "ok")),
                        Err(e) => checks.push(Check::fail("cancel_order", e.to_string())),
                    }
                } else {
                    checks.push(Check::fail(
                        "cancel_order",
                        "create reply carried no order index — nothing to cancel by index",
                    ));
                }
            }
            Err(e) => checks.push(Check::fail("create_order", e.to_string())),
        }
    }

    // Report.
    println!("\n{:<22} {:<6} DETAIL", "CHECK", "OK?");
    println!("{}", "-".repeat(60));
    let mut passed = 0;
    let mut skipped = 0;
    for c in &checks {
        match c.verdict {
            "PASS" => passed += 1,
            "SKIP" => skipped += 1,
            _ => {}
        }
        println!("{:<22} {:<6} {}", c.name, c.verdict, c.detail);
    }
    println!(
        "{} {} / {} passed{}",
        "-".repeat(60),
        passed,
        checks.len(),
        if skipped > 0 {
            format!(" ({skipped} skipped)")
        } else {
            String::new()
        }
    );
    Ok(())
}
