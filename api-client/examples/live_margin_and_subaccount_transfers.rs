//! Move USDC through every route it can take: perp -> spot, spot -> perp, parent -> sub-account,
//! sub-account -> parent, and back to the starting place each time.
//!
//! Two things this example used to get wrong, both of which hid a failure behind exit code 0:
//!
//! * **A missing sub-account is a failure, not a note.** Sub-account discovery reads
//!   `GET /api/v1/account?by=l1_address` for the parent's `l1_address` and takes the first index
//!   that is not the parent's. If there is no `l1_address`, or nothing is discovered, this example
//!   exits **non-zero** with the reason — "the sub-account legs never ran" must not look like
//!   success.
//! * **The `usdc_fee` is quoted, not assumed.** It is read from
//!   `GET /api/v1/transferFeeInfo -> transfer_fee_usdc` and printed in raw USDC units. A failed
//!   quote is an error unless `LIVE_TRANSFER_TEST_FEE` says what the fee is explicitly.
//!
//! Amounts are **raw USDC units** (6 decimals): `1000000` = 1.000000 USDC. Route codes: `0` = perp,
//! `1` = spot. Set `SKIP_SUBACCOUNT_TRANSFER=true` to run only the two self-transfer legs.
//!
//! Gate: `RUN_LIVE_ORDERS=true` (or `1`). `DRY_RUN=1` prints all four legs with their derived
//! amounts, routes, memos and fee source, then exits 0 without reading a credential.

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;
use tokio::time::{sleep, Duration};

const DEFAULT_AMOUNT_RAW: i64 = 100_000;
/// USDC has 6 decimals; `usdc_fee` and `amount` are both raw units on the wire.
const USDC_DECIMALS: u32 = 6;

type BoxErr = Box<dyn std::error::Error>;

fn parse_bool_env(name: &str) -> bool {
    env::var(name)
        .ok()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// `DRY_RUN=1` (or `true`) prints all four transfer legs with their derived amounts, routes and
/// memos, then exits 0: no credential is read, no client is built and nothing is signed.
fn dry_run_requested() -> bool {
    env::var("DRY_RUN")
        .map(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn env_display(name: &str) -> String {
    match env_opt(name) {
        Some(v) => v,
        None => format!("<unset — set {name}>"),
    }
}

fn env_opt(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn usdc(raw: i64) -> f64 {
    raw as f64 / 10f64.powi(USDC_DECIMALS as i32)
}

fn dry_run_report() {
    // Exactly the derivations the live path performs, before any credential is touched.
    let market_index: u8 = env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let usdc_amount: i64 = env::var("LIVE_TRANSFER_TEST_AMOUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_AMOUNT_RAW);
    let fee_override: Option<i64> = env::var("LIVE_TRANSFER_TEST_FEE")
        .ok()
        .and_then(|v| v.parse().ok());
    let skip_sub_transfer = parse_bool_env("SKIP_SUBACCOUNT_TRANSFER");

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — LIVE MARGIN + SUBACCOUNT TRANSFERS");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  parent account   : {}", env_display("ACCOUNT_INDEX"));
    println!("  api key index    : {}", env_display("API_KEY_INDEX"));
    println!(
        "  market index     : {market_index} (ORDER_BOOK_INDEX; unused by the transfer tx itself)"
    );
    println!(
        "  amount           : {usdc_amount} raw USDC units = {:.6} USDC (asset_index 3)",
        usdc(usdc_amount)
    );
    match fee_override {
        Some(fee) => println!(
            "  usdc_fee         : {fee} raw USDC units (= {:.6} USDC), explicit LIVE_TRANSFER_TEST_FEE override for every leg",
            usdc(fee)
        ),
        None => {
            println!(
                "  usdc_fee         : quoted live from GET /api/v1/transferFeeInfo -> transfer_fee_usdc"
            );
            println!(
                "                     (one quote for the parent account, applied to all four legs; a failed"
            );
            println!(
                "                     quote stops the run — it is never silently assumed to be 0)"
            );
        }
    }
    println!("  route codes      : 0 = perp, 1 = spot");
    println!();
    println!(
        "  STEP 1 perp -> spot   : self-transfer, routes 0 -> 1, amount {usdc_amount}, memo 0x3131..31"
    );
    println!(
        "  STEP 2 spot -> perp   : self-transfer, routes 1 -> 0, amount {usdc_amount}, memo 0x3232..32"
    );
    if skip_sub_transfer {
        println!("  STEP 3/4              : skipped, SKIP_SUBACCOUNT_TRANSFER is set");
    } else {
        println!(
            "  STEP 3 move to sub    : parent perp 0 -> sub-account spot 1, amount {usdc_amount}, memo 0x1111..11"
        );
        println!(
            "  STEP 4 move back      : sub-account spot 1 -> parent perp 0, amount {usdc_amount}, memo 0x2222..22"
        );
        println!("                          (step 4 is signed with the SUB-account index)");
        println!(
            "  sub-account index     : discovered live from GET /api/v1/account?by=l1_address for the"
        );
        println!(
            "                          parent's `l1_address`, first index != the parent's. No l1_address"
        );
        println!(
            "                          or no other account -> NON-ZERO exit naming the reason: a"
        );
        println!("                          missing sub-account is a failure, not a note.");
    }
    println!();
    println!("done: nothing was signed or sent.");
}

/// `LIVE_TRANSFER_TEST_FEE` wins; otherwise quote the venue. A failed quote is an error, never 0.
async fn resolve_fee(
    client: &LighterClient,
    account_index: i64,
    to_account_index: i64,
) -> Result<i64, BoxErr> {
    if let Some(fee) = env::var("LIVE_TRANSFER_TEST_FEE")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
    {
        if fee < 0 {
            return Err(format!("LIVE_TRANSFER_TEST_FEE={fee} is negative").into());
        }
        println!(
            "usdc_fee: {fee} raw USDC units (= {:.6} USDC), explicit LIVE_TRANSFER_TEST_FEE override",
            usdc(fee)
        );
        return Ok(fee);
    }

    let info = client
        .get_transfer_fee_info(account_index, Some(to_account_index), None)
        .await
        .map_err(|e| {
            format!(
                "could not quote the transfer fee from GET /api/v1/transferFeeInfo ({e}). Set \
                 LIVE_TRANSFER_TEST_FEE (raw USDC units) if you know it — this example will not \
                 assume a fee of 0 and move funds on a guess."
            )
        })?;
    let code = info.code.unwrap_or(200);
    if code != 200 {
        return Err(format!(
            "transferFeeInfo returned code {code}: {}",
            info.message.as_deref().unwrap_or("(no message)")
        )
        .into());
    }
    if info.transfer_fee_usdc < 0 {
        return Err(format!(
            "transferFeeInfo quoted a negative fee ({})",
            info.transfer_fee_usdc
        )
        .into());
    }
    println!(
        "usdc_fee: {} raw USDC units (= {:.6} USDC) quoted by GET /api/v1/transferFeeInfo for \
         account {account_index} -> {to_account_index}",
        info.transfer_fee_usdc,
        usdc(info.transfer_fee_usdc)
    );
    Ok(info.transfer_fee_usdc)
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    println!("{}", "=".repeat(80));
    println!(">> LIVE MARGIN + SUBACCOUNT TRANSFERS");
    println!("{}", "=".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example moves real USDC between accounts. Set RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let parent_account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;
    let market_index: u8 = env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let usdc_amount: i64 = env::var("LIVE_TRANSFER_TEST_AMOUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_AMOUNT_RAW);
    let skip_sub_transfer = parse_bool_env("SKIP_SUBACCOUNT_TRANSFER");

    if usdc_amount <= 0 {
        return Err(format!(
            "LIVE_TRANSFER_TEST_AMOUNT={usdc_amount} must be positive (raw USDC units)"
        )
        .into());
    }

    println!("Base URL: {}", base_url);
    println!("Parent account: {}", parent_account_index);
    println!("API key index: {}", api_key_index);
    println!("Market index: {}", market_index);
    println!(
        "Test amount (raw USDC units): {} = {:.6} USDC",
        usdc_amount,
        usdc(usdc_amount)
    );
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let parent = LighterClient::new(
        base_url.clone(),
        &api_key,
        parent_account_index,
        api_key_index,
        chain_id,
    )?;
    parent.check_api_key().await?;

    // One quote for the parent account, printed before anything moves. `?` is deliberate: a fee
    // that cannot be read stops the run before the first transfer rather than after it.
    let fee = resolve_fee(&parent, parent_account_index, parent_account_index).await?;
    println!();

    println!("STEP 1 - PERP -> SPOT");
    println!("{}", "-".repeat(80));
    let perp_to_spot = parent
        .transfer_with_routes(
            parent_account_index,
            3, // USDC
            0, // perp
            1, // spot
            usdc_amount,
            fee,
            [0x31; 32],
        )
        .await?;
    println!("{}", serde_json::to_string_pretty(&perp_to_spot)?);
    println!();

    sleep(Duration::from_secs(2)).await;

    println!("STEP 2 - SPOT -> PERP");
    println!("{}", "-".repeat(80));
    let spot_to_perp = parent
        .transfer_with_routes(
            parent_account_index,
            3, // USDC
            1, // spot
            0, // perp
            usdc_amount,
            fee,
            [0x32; 32],
        )
        .await?;
    println!("{}", serde_json::to_string_pretty(&spot_to_perp)?);
    println!();

    if skip_sub_transfer {
        println!("Skipping sub-account transfer steps because SKIP_SUBACCOUNT_TRANSFER=true");
        return Ok(());
    }

    let me = parent.get_my_account().await?;
    let l1_address = match me.l1_address {
        Some(addr) if !addr.trim().is_empty() => addr,
        _ => {
            return Err(
                "GET /api/v1/account returned no `l1_address`, so sub-accounts cannot be \
                 discovered. The two self-transfer legs above DID run; the move-to/move-out legs \
                 did not. Fund or register the L1 address, or set \
                 SKIP_SUBACCOUNT_TRANSFER=true to say you only wanted the first two legs."
                    .into(),
            )
        }
    };

    let accounts = parent.get_accounts_by_l1_address(&l1_address).await?;
    let sub_accounts: Vec<i64> = accounts
        .into_iter()
        .map(|a| a.account_index)
        .filter(|idx| *idx != parent_account_index)
        .collect();

    if sub_accounts.is_empty() {
        return Err(format!(
            "no sub-account discovered under l1_address {l1_address} for parent account \
             {parent_account_index}, so the move-to/move-out legs cannot run. Create one first \
             (create_sub_account example) or set SKIP_SUBACCOUNT_TRANSFER=true to run only the \
             two self-transfer legs. The two self-transfer legs above DID run."
        )
        .into());
    }

    let sub_account_index = sub_accounts[0];
    println!("Discovered sub-account: {}", sub_account_index);
    println!();

    println!("STEP 3 - MOVE TO SUB-ACCOUNT");
    println!("{}", "-".repeat(80));
    let to_sub = parent
        .transfer_with_routes(
            sub_account_index,
            3, // USDC
            0, // parent perp
            1, // sub-account spot
            usdc_amount,
            fee,
            [0x11; 32],
        )
        .await?;
    println!("{}", serde_json::to_string_pretty(&to_sub)?);
    println!();

    sleep(Duration::from_secs(2)).await;

    println!("STEP 4 - MOVE OUT OF SUB-ACCOUNT");
    println!("{}", "-".repeat(80));
    let sub_client = LighterClient::new(
        base_url,
        &api_key,
        sub_account_index,
        api_key_index,
        chain_id,
    )?;
    let _ = sub_client.get_nonce().await?;
    let from_sub = sub_client
        .transfer_with_routes(
            parent_account_index,
            3, // USDC
            1, // sub-account spot
            0, // parent perp
            usdc_amount,
            fee,
            [0x22; 32],
        )
        .await?;
    println!("{}", serde_json::to_string_pretty(&from_sub)?);
    println!();

    Ok(())
}
