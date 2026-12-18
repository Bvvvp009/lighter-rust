//! Transfer USDC to another account, **then** change this account's leverage on one market.
//!
//! Both legs are real: the transfer is built from `TRANSFER_TO_ACCOUNT_INDEX` + `TRANSFER_AMOUNT`
//! and submitted before the leverage change, and every submit failure makes the process exit
//! non-zero. A run that prints an error and exits 0 is indistinguishable from a success to CI and
//! to an operator, so any non-`200` venue code is returned as an error here.
//!
//! Amounts are **raw USDC units** (USDC has 6 decimals), not dollars: `1000000` = 1.000000 USDC.
//!
//! Gate: `RUN_LIVE_ORDERS=true` (or `1`) is required — nothing is read, built or signed without it.
//! `DRY_RUN=1` prints the derived transfer + leverage change and exits 0 with no credentials.

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

/// Leverage this example signs. The dry run, the log line and the signed tx all read this one
/// value, so a stale `3x` comment over a `5u16` cannot come back.
const LEVERAGE: u16 = 5;
/// Market the leverage change applies to (0 = ETH-USD on mainnet — a label, not a lookup).
const MARKET_INDEX: i16 = 0;
/// 0 = CROSS_MARGIN, 1 = ISOLATED_MARGIN.
const MARGIN_MODE: u8 = 0;
/// USDC asset index on the venue.
const ASSET_INDEX_USDC: i16 = 3;
/// Perps route (0). An account-to-account transfer moves perps collateral, so both routes are 0.
const ROUTE_PERPS: u8 = 0;
const USDC_DECIMALS: u32 = 6;

/// `DRY_RUN=1` (or `true`) prints the derived transfer and leverage change and exits 0: no `.env`
/// is parsed, no credential is read, no client is built and nothing is signed.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn env_display(name: &str) -> String {
    match env_opt(name) {
        Some(value) => value,
        None => format!("<unset — set {name}>"),
    }
}

/// Environment value, treating empty/whitespace as unset.
fn env_opt(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn usdc(raw: i64) -> f64 {
    raw as f64 / 10f64.powi(USDC_DECIMALS as i32)
}

fn dry_run_report() {
    let imf = 10_000 / LEVERAGE as u32;
    let to_account = env_opt("TRANSFER_TO_ACCOUNT_INDEX");
    let amount = env_opt("TRANSFER_AMOUNT");
    let fee = env_opt("TRANSFER_FEE");

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — TRANSFER USDC, THEN UPDATE LEVERAGE");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no .env is read, no credential is used.\n");
    println!("  account index     : {}", env_display("ACCOUNT_INDEX"));
    println!("  api key index     : {}", env_display("API_KEY_INDEX"));
    println!();
    println!("  STEP 1 — TRANSFER (tx 12), L2-signed");
    println!(
        "    to account       : {} (TRANSFER_TO_ACCOUNT_INDEX, required)",
        to_account
            .as_deref()
            .unwrap_or("<unset — set TRANSFER_TO_ACCOUNT_INDEX>")
    );
    println!(
        "    amount           : {} raw USDC units (TRANSFER_AMOUNT, required)",
        amount.as_deref().unwrap_or("<unset — set TRANSFER_AMOUNT>")
    );
    println!(
        "    fee              : {}",
        match fee.as_deref() {
            Some(raw) => format!("{raw} raw USDC units (TRANSFER_FEE override)"),
            None => "quoted live from GET /api/v1/transferFeeInfo (transfer_fee_usdc)".to_string(),
        }
    );
    println!(
        "    routes           : {ROUTE_PERPS} -> {ROUTE_PERPS} (perps -> perps), asset {ASSET_INDEX_USDC} (USDC)"
    );
    println!("    memo             : 0x00..00 ([0u8; 32], all zero)");
    println!("    preflight        : GET /api/v1/account -> available_balance must cover");
    println!("                       amount + fee; otherwise the run stops before signing.");
    println!();
    println!("  STEP 2 — UPDATE LEVERAGE (tx 20), L2-signed");
    println!("    market index     : {MARKET_INDEX} (0 = ETH-USD)");
    println!(
        "    leverage         : {LEVERAGE}x -> initial_margin_fraction {imf} (10_000 / {LEVERAGE})"
    );
    println!(
        "    margin mode      : {MARGIN_MODE} ({})",
        if MARGIN_MODE == 0 {
            "CROSS"
        } else {
            "ISOLATED"
        }
    );
    println!();
    println!(
        "  exit status      : any submit failure (transport error or a venue code != 200) returns"
    );
    println!("                     an error, so the process exits non-zero and CI sees it.");
    if to_account.is_none() || amount.is_none() {
        println!();
        println!("  the transfer leg cannot run as configured: set TRANSFER_TO_ACCOUNT_INDEX and");
        println!(
            "  TRANSFER_AMOUNT (raw units, 6 decimals). The live path refuses rather than doing"
        );
        println!("  half the job.");
    }
    println!();
    println!("done: nothing was signed or sent.");
}

/// Quote the transfer fee: explicit `TRANSFER_FEE` wins, otherwise ask the venue. A failed quote is
/// an error, never a silent 0 — the fee is part of the balance preflight.
async fn resolve_fee(
    client: &LighterClient,
    account_index: i64,
    to_account_index: i64,
) -> Result<i64, Box<dyn std::error::Error>> {
    if let Some(raw) = env_opt("TRANSFER_FEE") {
        let fee: i64 = raw
            .parse()
            .map_err(|_| format!("TRANSFER_FEE={raw:?} is not an integer (raw USDC units)"))?;
        if fee < 0 {
            return Err(format!("TRANSFER_FEE={fee} is negative").into());
        }
        println!(
            "  fee: {fee} raw USDC units (= {:.6} USDC), explicit TRANSFER_FEE override",
            usdc(fee)
        );
        return Ok(fee);
    }

    let info = client
        .get_transfer_fee_info(account_index, Some(to_account_index), None)
        .await
        .map_err(|e| {
            format!(
                "could not quote the transfer fee from GET /api/v1/transferFeeInfo ({e}); set \
                 TRANSFER_FEE (raw USDC units) explicitly — refusing to assume a fee of 0"
            )
        })?;
    let quote_code = info.code.unwrap_or(200);
    if quote_code != 200 {
        return Err(format!(
            "transferFeeInfo returned code {quote_code}: {}",
            info.message.as_deref().unwrap_or("(no message)")
        )
        .into());
    }
    println!(
        "  fee: {} raw USDC units (= {:.6} USDC) quoted by GET /api/v1/transferFeeInfo",
        info.transfer_fee_usdc,
        usdc(info.transfer_fee_usdc)
    );
    Ok(info.transfer_fee_usdc)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    // (This example parses .env itself instead of using dotenv, so the gate sits ahead of that.)
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example transfers funds and changes leverage on the live \
             account (it mutates account configuration rather than placing an order). Set \
             RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    println!("{}", "═".repeat(80));
    println!("TRANSFER USDC, THEN UPDATE LEVERAGE");
    println!("{}", "═".repeat(80));
    println!();

    // Load .env file manually
    let current_dir = std::env::current_dir().unwrap_or_default();
    let mut env_file = current_dir.join(".env");
    if !env_file.exists() {
        env_file = current_dir
            .parent()
            .map(|p| p.join(".env"))
            .unwrap_or_else(|| current_dir.join(".env"));
    }
    if !env_file.exists() {
        env_file = current_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join(".env"))
            .unwrap_or_else(|| current_dir.join(".env"));
    }

    if env_file.exists() {
        if let Ok(content) = std::fs::read_to_string(&env_file) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with("--") {
                    continue;
                }
                if let Some(equal_pos) = line.find('=') {
                    let key = line[..equal_pos].trim();
                    let mut value = line[equal_pos + 1..].trim();
                    value = value.trim_matches('"').trim_matches('\'');
                    if value.starts_with("0x") || value.starts_with("0X") {
                        value = &value[2..];
                    }
                    if !key.is_empty() && !value.is_empty() {
                        std::env::set_var(key, value);
                    }
                }
            }
        }
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let mut api_key = env::var("API_PRIVATE_KEY")?;

    // Clean private key
    api_key = api_key.trim().to_string();
    api_key = api_key
        .replace(" ", "")
        .replace("\n", "")
        .replace("\r", "")
        .replace("\t", "");
    if api_key.starts_with("0x") || api_key.starts_with("0X") {
        api_key = api_key[2..].to_string();
    }
    let hex_only: String = api_key
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(80)
        .collect();

    println!("📋 Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(
        base_url.clone(),
        &hex_only,
        account_index,
        api_key_index,
        chain_id,
    )?;

    // ── The transfer leg. The file is named `transfer_...`, so it has to exist. ──────────────
    println!("📝 STEP 1 — TRANSFER USDC");
    println!("{}", "-".repeat(80));

    let to_account_index: i64 = env_opt("TRANSFER_TO_ACCOUNT_INDEX")
        .ok_or(
            "the transfer leg has no destination: set TRANSFER_TO_ACCOUNT_INDEX (the account index \
             to transfer USDC to). Refusing to run the leverage change alone — this example is \
             named `transfer_update_leverage`.",
        )?
        .parse()?;
    let amount: i64 = env_opt("TRANSFER_AMOUNT")
        .ok_or(
            "the transfer leg has no amount: set TRANSFER_AMOUNT in raw USDC units (6 decimals; \
             1000000 = 1 USDC). Refusing to guess an amount.",
        )?
        .parse()?;

    if to_account_index <= 0 {
        return Err(format!(
            "TRANSFER_TO_ACCOUNT_INDEX={to_account_index} is not a usable destination account index"
        )
        .into());
    }
    if to_account_index == account_index {
        return Err(format!(
            "TRANSFER_TO_ACCOUNT_INDEX={to_account_index} is this same account ({account_index}); a \
             transfer to yourself is not what this example demonstrates"
        )
        .into());
    }
    if amount <= 0 {
        return Err(format!("TRANSFER_AMOUNT={amount} must be positive (raw USDC units)").into());
    }

    println!("  from account : {account_index}");
    println!("  to account   : {to_account_index}");
    println!(
        "  amount       : {amount} raw USDC units = {:.6} USDC",
        usdc(amount)
    );
    println!(
        "  routes       : {ROUTE_PERPS} -> {ROUTE_PERPS} (perps -> perps), asset {ASSET_INDEX_USDC} (USDC)"
    );

    let fee = resolve_fee(&client, account_index, to_account_index).await?;

    // Preflight: read the balance and refuse to sign a transfer the account cannot cover.
    let account_before = client.get_account(account_index).await?;
    let balance_raw = account_before.available_balance.as_deref().ok_or(
        "GET /api/v1/account returned no `available_balance`; cannot preflight the transfer",
    )?;
    let available: f64 = balance_raw.parse().map_err(|_| {
        format!("available_balance={balance_raw:?} is not a decimal; cannot preflight the transfer")
    })?;
    let needed = usdc(amount) + usdc(fee);
    println!("  available    : {available:.6} USDC (GET /api/v1/account)");
    println!("  needed       : {needed:.6} USDC (amount + fee)");
    if available + 1e-9 < needed {
        return Err(format!(
            "insufficient available balance: {available:.6} USDC available vs {needed:.6} USDC \
             needed for amount {amount} raw + fee {fee} raw. Lower TRANSFER_AMOUNT or fund the \
             account; nothing was signed."
        )
        .into());
    }
    println!("  preflight    : OK");
    println!();

    let transfer_response = client
        .transfer_with_routes(
            to_account_index,
            ASSET_INDEX_USDC,
            ROUTE_PERPS,
            ROUTE_PERPS,
            amount,
            fee,
            [0u8; 32],
        )
        .await?;
    let transfer_code = transfer_response["code"].as_i64().unwrap_or_default();
    if transfer_code != 200 {
        println!("{}", serde_json::to_string_pretty(&transfer_response)?);
        return Err(format!(
            "transfer rejected by the venue with code {transfer_code} — no USDC was moved, and the \
             leverage change was NOT attempted"
        )
        .into());
    }
    println!("✅ transfer submitted: {amount} raw USDC units -> account {to_account_index}");
    if let Some(tx_hash) = transfer_response["tx_hash"].as_str() {
        println!("  tx_hash: {tx_hash}");
    }
    println!();

    // ── The leverage leg. ───────────────────────────────────────────────────────────────────
    println!("📝 STEP 2 — UPDATE LEVERAGE");
    println!("{}", "-".repeat(80));
    let imf = 10_000 / LEVERAGE as u32;
    println!("  market index : {MARKET_INDEX} (0 = ETH-USD)");
    println!("  leverage     : {LEVERAGE}x -> initial_margin_fraction {imf}");
    println!(
        "  margin mode  : {MARGIN_MODE} ({})",
        if MARGIN_MODE == 0 {
            "CROSS"
        } else {
            "ISOLATED"
        }
    );
    println!();

    let response = client
        .update_leverage(MARKET_INDEX, LEVERAGE, MARGIN_MODE)
        .await?;
    let code = response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        println!("{}", serde_json::to_string_pretty(&response)?);
        return Err(format!(
            "updateLeverage rejected by the venue with code {code} — the transfer above DID go \
             through, the leverage did not change"
        )
        .into());
    }

    println!("✅ leverage updated: {LEVERAGE}x (imf {imf}) on market {MARKET_INDEX}");
    if let Some(tx_hash) = response["tx_hash"].as_str() {
        println!("  tx_hash: {tx_hash}");
    }

    Ok(())
}
