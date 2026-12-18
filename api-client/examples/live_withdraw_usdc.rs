//! **Move real USDC out of the exchange.** This is the one example here that cannot be undone.
//!
//! A fill can be closed, a resting order can be cancelled, a leverage change can be reverted. A
//! withdrawal credits the account's L1 address and stops being the exchange's money. There is no
//! cancel transaction for it.
//!
//! Three separate things have to be true before anything is signed:
//!
//! 1. `RUN_LIVE_ORDERS=true` — the same gate every order-placing example uses.
//! 2. `WITHDRAW_USDC_AMOUNT` — **required**, in raw USDC units where `1_000_000` is one USDC
//!    (`ONE_USDC` in `tx::constants`). The old default of `1000000` quietly withdrew 1 USDC for
//!    anyone who forgot the variable.
//! 3. `WITHDRAW_RUN_LIVE` — optional, `true` by default; set it to `false` to do the read-only
//!    snapshot and stop before the signing step.
//!
//! The amount, the asset, and the L1 address the funds leave to are printed as a confirmation
//! block immediately before the submit, and the submit is refused outright if the account has no
//! `l1_address` recorded — "withdraw to somewhere unnamed" is not something to discover afterwards.
//!
//! Run: `RUN_LIVE_ORDERS=true WITHDRAW_USDC_AMOUNT=1000000 cargo run -p api-client --example live_withdraw_usdc`

use api_client::tx::constants::{CHAIN_ID_MAINNET, ONE_USDC};
use api_client::{tx, LighterClient};
use std::env;

fn env_var(name: &str) -> String {
    env::var(name)
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

fn parse_bool_env(name: &str, default: bool) -> bool {
    match env::var(name) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

/// The amount validation, shared by the live path and the dry run so a dry run cannot promise a
/// withdrawal that the live path would refuse a few lines later.
fn parse_withdraw_amount(amount_raw: &str) -> Result<u64, String> {
    if amount_raw.is_empty() {
        return Err(
            "WITHDRAW_USDC_AMOUNT is required: the amount in raw USDC units, where 1_000_000 is \
             one USDC (e.g. WITHDRAW_USDC_AMOUNT=1000000 withdraws 1.00 USDC). There is no \
             default on purpose."
                .into(),
        );
    }
    let amount: u64 = amount_raw.parse().map_err(|_| {
        format!("WITHDRAW_USDC_AMOUNT must be a whole number of raw USDC units, got {amount_raw:?}")
    })?;
    if amount == 0 {
        return Err("WITHDRAW_USDC_AMOUNT is 0; refusing to sign a no-op withdrawal".into());
    }
    Ok(amount)
}

/// `0x1234…abcd` — enough to tell two destinations apart, never enough to be the address itself.
fn mask_address(address: &str) -> String {
    let address = address.trim();
    if address.len() <= 10 {
        let head: String = address.chars().take(2).collect();
        return format!("{head}… ({} chars, masked)", address.chars().count());
    }
    let head: String = address.chars().take(6).collect();
    let tail: String = address.chars().skip(address.chars().count() - 4).collect();
    format!("{head}…{tail} ({} chars, masked)", address.chars().count())
}

fn dry_run_requested() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// `DRY_RUN=1` (or `true`): print the full confirmation block and exit 0. No `.env` is read, no
/// credential is touched, no `LighterClient` (and no bridge client) is constructed and no socket
/// is opened — the submit is the one thing this example must never reach without a human having
/// seen the numbers.
fn dry_run_report() {
    let amount_raw = env_var("WITHDRAW_USDC_AMOUNT");
    let run_live = parse_bool_env("WITHDRAW_RUN_LIVE", true);
    // Dry-run-only stub standing in for the venue's answer, so the mask can be demonstrated
    // without a network call. The live path never reads this variable.
    let stub_l1 = env_var("WITHDRAW_DRY_L1_ADDRESS");

    println!("================================================================================");
    println!(">> DRY RUN — WITHDRAW USDC (there is no dry-run version of the withdrawal itself)");
    println!("================================================================================\n");
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");

    match parse_withdraw_amount(&amount_raw) {
        Ok(amount) => {
            println!(
                "  amount            : {amount} raw units = {:.6} USDC",
                amount as f64 / ONE_USDC as f64
            );
            println!(
                "  asset             : USDC (asset_index 3, perps route — WithdrawTx::new_usdc)"
            );
        }
        Err(reason) => {
            println!("  amount            : <unset> — the live path would refuse before signing:");
            println!("                      {reason}");
            println!(
                "  asset             : USDC (asset_index 3, perps route — WithdrawTx::new_usdc)"
            );
        }
    }
    println!(
        "  from account      : {}",
        match env::var("ACCOUNT_INDEX") {
            Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
            _ => "<unset — set ACCOUNT_INDEX>".to_string(),
        }
    );
    println!("  signed submit     : {run_live} (WITHDRAW_RUN_LIVE; false stops the live run before the submit)");
    println!();
    println!("  destination       : the account's own L1 address, read live from GET /account[].l1_address");
    println!(
        "                      class: EVM-style 0x + 40 hex chars, on the L1 the venue bridges to"
    );
    if stub_l1.is_empty() {
        println!(
            "                      masked: 0x????…???? — this is the mask format, not a value the"
        );
        println!("                              dry run has; nothing is read from the venue here");
    } else {
        println!(
            "                      masked: {} (stubbed from WITHDRAW_DRY_L1_ADDRESS)",
            mask_address(&stub_l1)
        );
        println!("                      NOTE: a dry run cannot confirm this is your address; the live path");
        println!(
            "                              takes it from the account record and refuses when empty"
        );
    }
    println!(
        "  L1 fee estimate   : NOT computed. This example never asks for a withdrawal fee, and the"
    );
    println!("                      transaction carries only the amount, so the amount above is what leaves");
    println!(
        "                      the exchange — not necessarily what arrives at the destination"
    );
    println!(
        "  history it reads  : GET /withdrawHistory?account_index=..&limit=5, before and after"
    );
    println!();
    println!("  THIS MOVES FUNDS IRREVERSIBLY: a withdrawal credits the L1 destination and stops being the");
    println!(
        "  exchange's money. There is no cancel transaction for it, no compensating order, and"
    );
    println!("  re-sending an ambiguous request can withdraw twice.");
    println!();
    println!("done: nothing was signed or sent.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: the dry run must succeed with no environment at all, and
    // the irreversibility warning has to be reachable before anything is constructed.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    dotenv::dotenv().ok();

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example withdraws real USDC. Set RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    println!("================================================================================");
    println!(">> LIVE WITHDRAW USDC (irreversible)");
    println!("================================================================================\n");

    // Required, with no default: the amount must be stated on purpose, every time.
    let withdraw_amount_raw = parse_withdraw_amount(&env_var("WITHDRAW_USDC_AMOUNT"))?;

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;
    let run_live = parse_bool_env("WITHDRAW_RUN_LIVE", true);

    println!("Base URL: {}", base_url);
    println!("Account index: {}", account_index);
    println!("API key index: {}", api_key_index);
    println!(
        "Withdraw amount: {} raw units = {:.6} USDC",
        withdraw_amount_raw,
        withdraw_amount_raw as f64 / ONE_USDC as f64
    );
    println!("Signed submit enabled (WITHDRAW_RUN_LIVE): {}", run_live);

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    println!("\nSTEP 1 - ACCOUNT SNAPSHOT");
    println!("--------------------------------------------------------------------------------");
    let account = client.get_account(account_index).await?;
    println!("l1_address={:?}", account.l1_address);
    println!("available_balance={:?}", account.available_balance);
    println!("collateral={:?}", account.collateral);

    // The destination is the account's own L1 address; if it is not there, nothing can confirm
    // where the money is going, so stop rather than find out from the history endpoint.
    let l1_address = match account.l1_address.as_deref() {
        Some(address) if !address.trim().is_empty() => address.to_string(),
        _ => {
            return Err(format!(
                "account {account_index} reports no l1_address; refusing to withdraw to an \
                 unconfirmed destination"
            )
            .into())
        }
    };

    println!("\nSTEP 2 - WITHDRAW HISTORY (BEFORE)");
    println!("--------------------------------------------------------------------------------");
    let before = client
        .get_withdraw_history(account_index, Some(5), None)
        .await?;
    println!("withdraw history items (before): {}", before.items.len());
    if let Some(first) = before.items.first() {
        println!(
            "latest_before id={:?} amount={} status={:?} tx_hash={:?}",
            first.id, first.usdc_amount, first.status, first.tx_hash
        );
    }

    if !run_live {
        println!("\nSkipping the withdraw itself because WITHDRAW_RUN_LIVE=false");
        return Ok(());
    }

    println!("\nSTEP 3 - CONFIRM, THEN SUBMIT");
    println!("--------------------------------------------------------------------------------");
    println!(
        "  about to withdraw : {withdraw_amount_raw} raw units = {:.6} USDC",
        withdraw_amount_raw as f64 / ONE_USDC as f64
    );
    println!("  asset             : USDC (asset_index 3, perps route)");
    println!("  from account      : {account_index}");
    println!("  destination (L1)  : {l1_address}");
    println!("  reversible        : NO — a withdrawal cannot be cancelled once accepted");

    let response = client
        .withdraw(tx::WithdrawTx::new_usdc(withdraw_amount_raw))
        .await?;
    println!("{}", serde_json::to_string_pretty(&response)?);

    let code = response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        println!("\nWithdraw returned non-success code={}", code);
        if let Some(msg) = response["message"].as_str() {
            println!("message={}", msg);
        }
        println!(
            "The withdrawal was NOT accepted. Confirm with the history section below before \
             retrying — re-sending an ambiguous request can withdraw twice."
        );
        return Err(format!("withdraw rejected with code {code}").into());
    }

    if let Some(tx_hash) = response["tx_hash"].as_str() {
        println!("withdraw_tx_hash={}", tx_hash);

        println!("\nSTEP 4 - TX LOOKUP");
        println!(
            "--------------------------------------------------------------------------------"
        );
        match client.get_transaction(tx_hash).await {
            Ok(tx) => {
                println!(
                    "tx_lookup type={} hash={} status={:?} created_at={:?}",
                    tx.tx_type, tx.tx_hash, tx.status, tx.created_at
                );
            }
            Err(e) => {
                println!("tx lookup not ready yet: {}", e);
            }
        }
    }

    println!("\nSTEP 5 - WITHDRAW HISTORY (AFTER)");
    println!("--------------------------------------------------------------------------------");
    let after = client
        .get_withdraw_history(account_index, Some(5), None)
        .await?;
    println!("withdraw history items (after): {}", after.items.len());
    if let Some(first) = after.items.first() {
        println!(
            "latest_after id={:?} amount={} status={:?} tx_hash={:?}",
            first.id, first.usdc_amount, first.status, first.tx_hash
        );
    }

    println!("\nDone.");
    Ok(())
}
