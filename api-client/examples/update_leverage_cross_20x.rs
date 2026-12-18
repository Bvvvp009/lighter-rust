use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

/// `DRY_RUN=1` (or `true`) prints the derived leverage change and exits 0: no credential is read,
/// no client is built and nothing is signed.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn dry_run_report() {
    // The same three values the live path signs.
    let market_index = 0i16;
    let leverage = 20u16;
    let margin_mode = 0u8;
    let imf = 10_000 / leverage as u32;

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — UPDATE LEVERAGE, CROSS MARGIN 20X");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  market index     : {market_index} (0 = ETH-USD, as the comment claims)");
    println!(
        "  leverage         : {leverage}x -> initial_margin_fraction {imf} (10_000 / leverage)"
    );
    println!("  margin mode      : {margin_mode} (CROSS)");
    println!("  transaction      : UpdateLeverage (tx 20), L2-signed");
    println!();
    println!(
        "  what is NOT checked: that market 0 is ETH-USD (the label is a comment, not a lookup),
         and that {imf} is above the market's own `default_initial_margin_fraction` ceiling. When
         the requested fraction is below that ceiling the venue refuses the update; the ceiling is
         measured per market, so it cannot be derived offline."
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
    println!("🚀 UPDATE LEVERAGE - CROSS MARGIN 20X");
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
            "refusing to run: this example changes the market's leverage to 20x cross \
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
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    // Set ETH-USD market (index 0) to 20x leverage with cross margin mode
    println!("📝 Setting leverage configuration...");
    println!("  Market: ETH-USD (index 0)");
    println!("  Leverage: 20x");
    println!("  Margin Mode: Cross");
    println!();

    let response = client
        .update_leverage(
            0,  // market_index (0 = ETH-USD)
            20, // leverage (20x)
            0,  // margin_mode (0 = cross margin)
        )
        .await?;

    println!("✅ Leverage update submitted!");
    println!("📥 Response:");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();

    let code = response["code"].as_i64().unwrap_or_default();
    if code == 200 {
        println!("✅ Leverage updated successfully!");
        println!("   ETH-USD is now on 20x cross margin");
        if let Some(tx_hash) = response["tx_hash"].as_str() {
            println!("📜 Transaction Hash: {}", tx_hash);
        }
    } else {
        println!("⚠️  Leverage update returned code: {}", code);
        if let Some(msg) = response["message"].as_str() {
            println!("   Message: {}", msg);
        }
    }

    Ok(())
}
