use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

/// `DRY_RUN=1` (or `true`) prints what would be derived and exits 0: no credential is read, no
/// client is built and nothing is signed. Only the parent account is derived locally — the new
/// sub-account index is assigned by the venue and cannot be known before the submit.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn env_display(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => format!("<unset — set {name}>"),
    }
}

fn dry_run_report() {
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — CREATE SUB-ACCOUNT");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  parent account   : {}", env_display("ACCOUNT_INDEX"));
    println!("  api key index    : {}", env_display("API_KEY_INDEX"));
    println!("  L2 chain id      : {chain_id}");
    println!("  transaction      : CreateSubAccount, L2-signed by the parent master account");
    println!(
        "  sub-account index: NOT derived here — the venue assigns it and returns it in the
                      response; nothing local can predict it"
    );
    println!();
    println!(
        "  what is NOT checked: whether this master account has a free sub-account slot
         (`accountLimits.max_sub_accounts`), and whether a sub-account already exists. There is
         no preflight and no idempotency key, so every run that passes the gate asks for another
         permanent sub-account."
    );
    println!();
    println!("done: nothing was signed or sent.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    println!("{}", "═".repeat(80));
    println!("🚀 CREATE SUB-ACCOUNT");
    println!("{}", "═".repeat(80));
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
            "refusing to run: this example creates a permanent sub-account on the live exchange \
             (it mutates account configuration rather than placing an order). Set \
             RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    println!("📋 Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Parent Account: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    println!("📝 Creating sub-account...");
    println!("  Parent: Account {}", account_index);
    println!();

    let response = client.create_sub_account().await?;

    println!("✅ Sub-account creation submitted!");
    println!("📥 Response:");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();

    let code = response["code"].as_i64().unwrap_or_default();
    if code == 200 {
        println!("✅ Sub-account created successfully!");

        if let Some(data) = response.get("data") {
            if let Some(new_account_idx) = data.get("account_index") {
                println!("   New Sub-Account Index: {}", new_account_idx);
            }
        }

        if let Some(tx_hash) = response["tx_hash"].as_str() {
            println!("📜 Transaction Hash: {}", tx_hash);
        }
    } else {
        println!("⚠️  Sub-account creation returned code: {}", code);
        if let Some(msg) = response["message"].as_str() {
            println!("   Message: {}", msg);
        }
    }

    Ok(())
}
