//! Generate a Lighter auth token for read-only endpoints.
//!
//! The token is a **credential** (a bearer token, valid for the TTL requested
//! below), so it is printed masked by default: a visible prefix plus the total
//! length, enough to tell two tokens apart. `SHOW_TOKEN=1` prints the full value
//! — do not do that in CI, a shared terminal or a screenshot.
use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

/// Length of the visible prefix: `deadline:account_index`, enough to identify a
/// token without revealing any of the signature.
const TOKEN_PREFIX_CHARS: usize = 17;

fn show_full_token() -> bool {
    env::var("SHOW_TOKEN")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// `prefix… (41 chars, masked)` — never the whole credential.
fn mask_token(token: &str) -> String {
    let prefix: String = token.chars().take(TOKEN_PREFIX_CHARS).collect();
    let ellipsis = if token.chars().count() > TOKEN_PREFIX_CHARS {
        "…"
    } else {
        ""
    };
    format!("{prefix}{ellipsis} ({} chars, masked)", token.len())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", "=".repeat(80));
    println!(">> GENERATE AUTH TOKEN (READ-ONLY)");
    println!("{}", "=".repeat(80));
    println!();

    dotenv::dotenv().ok();

    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    println!("Configuration:");
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    // Create a client (note: BASE_URL can be any valid URL for token generation)
    let base_url = "https://mainnet.zklighter.elliot.ai".to_string();
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    // Generate token that expires in 1 hour (3600 seconds)
    println!("Generating authentication token (expiring in 1 hour)...");
    match client.create_auth_token(3600) {
        Ok(token) => {
            println!("SUCCESS - Auth token generated!");
            if show_full_token() {
                println!("  Token (SHOW_TOKEN=1, full value): {}", token);
                println!("  Header: Authorization: Bearer {}", token);
                println!("  Full length: {} characters", token.len());
                println!(
                    "  Both values above are credentials: they authenticate reads for account {} \
                     until the token expires. Do not paste them into logs or screenshots.",
                    account_index
                );
            } else {
                let masked = mask_token(&token);
                println!("  Token: {}", masked);
                println!("  Header: Authorization: Bearer {}", masked);
                println!(
                    "  Masked by default: a bearer token is a credential. Re-run with SHOW_TOKEN=1 \
                     to print the full value."
                );
            }
            println!();
            println!("Usage: Include this token in Authorization header for API requests");
        }
        Err(e) => {
            println!("FAILED - Error generating token: {}", e);
        }
    }

    Ok(())
}
