//! Generate a Lighter auth token — fully offline (no network).
//!
//! An auth token is `"<deadline>:<account_index>:<api_key_index>:<signature>"`
//! signed by your API key. Use it to authenticate read endpoints that require
//! it (e.g. `accountLimits`, `pnl`). No HTTP transport is needed.
//!
//! The token is a **credential**: a bearer token, so anyone holding it can sign
//! reads for this account until it expires. It is therefore printed masked by
//! default — prefix and total length only, enough to tell two tokens apart.
//! `SHOW_TOKEN=1` prints the full value; do not do that in CI, a shared terminal
//! or a screenshot.
//!
//! ```bash
//! cargo run -p api-client --example create_auth_token
//! SHOW_TOKEN=1 cargo run -p api-client --example create_auth_token   # full token — a credential
//! ```

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::SignerClient;

/// Length of the visible prefix: `deadline:account_index`, enough to tell two
/// tokens apart without revealing any of the signature.
const TOKEN_PREFIX_CHARS: usize = 17;

fn show_full_token() -> bool {
    std::env::var("SHOW_TOKEN")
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

fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// `DRY_RUN=1` (or `true`): print what would be signed and exit 0. The private key is the one
/// thing not read — a token cannot exist without it, so the signature stays a placeholder and the
/// token's own bytes are never produced.
fn dry_run_report() -> Result<(), Box<dyn std::error::Error>> {
    const LIFETIME_SECS: i64 = 600;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs() as i64;
    let deadline = now + LIFETIME_SECS;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let account_index = std::env::var("ACCOUNT_INDEX").unwrap_or_else(|_| "<unset>".into());
    let api_key_index = std::env::var("API_KEY_INDEX").unwrap_or_else(|_| "<unset>".into());

    println!("DRY RUN — auth token (offline signing; no client, no credential, no network)");
    println!();
    println!("  token lifetime   : {LIFETIME_SECS}s from now");
    println!("  deadline         : {deadline} (Unix seconds; now + {LIFETIME_SECS})");
    println!("  bound to account : {account_index} (ACCOUNT_INDEX)");
    println!("  bound to key     : {api_key_index} (API_KEY_INDEX)");
    println!("  L2 signing chain : {chain_id}");
    println!("  shape            : <deadline>:<account_index>:<api_key_index>:<signature>");
    println!("  would print      : the live mask — first {TOKEN_PREFIX_CHARS} chars, then \"… (N chars, masked)\"");
    println!("                     i.e. deadline:account_number … never the signature");
    println!("  to print it whole: SHOW_TOKEN=1 (opt-in; the value is a credential)");
    println!();
    println!(
        "  A TOKEN IS A BEARER CREDENTIAL: anyone holding it can authenticate reads for account"
    );
    println!("  {account_index} until {deadline} — no signature, no further secret, nothing else needed.");
    println!("  That is why it is printed with the signature replaced by a mask: a real token belongs in");
    println!(
        "  a variable that is passed to the request, not in a terminal scrollback or a log line."
    );
    println!();
    println!("done: nothing was signed.");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the key read on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        return dry_run_report();
    }

    dotenv::dotenv().ok();

    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    // SignerClient has no HTTP pool — ideal for offline signing.
    let signer = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;

    // Token valid for 10 minutes from now.
    let token = signer.create_auth_token(600)?;
    if show_full_token() {
        println!("auth token (valid 600s):\n{token}");
        println!(
            "SHOW_TOKEN=1: the value above is a credential — it authenticates reads for account \
             {account_index} until it expires. Do not paste it into logs, tickets or screenshots."
        );
    } else {
        println!("auth token (valid 600s): {}", mask_token(&token));
        println!(
            "masked by default: a bearer token is a credential. Re-run with SHOW_TOKEN=1 to print \
             the full value."
        );
    }
    Ok(())
}
