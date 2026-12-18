//! Live check that the **auth token goes in the `authorization` header**, on endpoints that require it.
//!
//! This exists because the SDK shipped every authenticated call as `?auth=<token>` in the query
//! string. Lighter's spec declares the token as a header on 43 paths, and the official Python client
//! sets `_header_params['authorization']`. Nothing had ever run against a live network, so the bug was
//! invisible: offline tests mock the transport and never inspect either form.
//!
//! Strictly read-only. It calls authenticated GETs and prints whether each one succeeded. If the token
//! is transported wrongly you get a 401/403 (or an error `code`) here, which is exactly the signal we
//! want, on endpoints that cannot move money or place an order.
//!
//! Failures are classified rather than lumped together. A probe the venue refuses for its own reasons
//! (`22401 invalid timestamp`, `20001 invalid param`) is reported as *request rejected by the venue*,
//! and only a 401/403 or a venue message naming the token is reported as an *auth failure*. This
//! example once sent `pnl` with `start_timestamp=0&end_timestamp=0`, which the venue answers with
//! `{"code":22401,...}`; the summary used to call that "the token is not arriving the way the server
//! expects", sending the reader after credentials for a query-string bug.
//!
//! Run: `cargo run -p api-client --example auth_check`

use api_client::{ApiError, LighterClient};
use signer::Network;
use std::error::Error;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn Error>;

fn env_var(name: &str) -> Result<String, BoxErr> {
    std::env::var(name).map_err(|_| format!("{name} is not set").into())
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Result<T, BoxErr>
where
    T::Err: std::fmt::Display,
{
    let raw = env_var(name)?;
    raw.parse::<T>()
        .map_err(|e| format!("{name} is not valid: {e}").into())
}

/// Which layer a failed probe failed at. The distinction is the point of the summary: a venue
/// rejection of the *parameters* must not read as a token problem.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FailureKind {
    /// A 401/403, or a venue message naming the token: the credential is the problem.
    Auth,
    /// The venue understood the token and refused the request itself (window, parameters, path).
    Venue,
    /// Transport, rate limit or decode failure: says nothing about the token either way.
    Other,
}

impl FailureKind {
    fn label(self) -> &'static str {
        match self {
            Self::Auth => "auth failure",
            Self::Venue => "request rejected by the venue",
            Self::Other => "other failure (not an auth signal)",
        }
    }
}

/// Words a venue message uses when the token is the problem. The code alone cannot decide it:
/// `20001 invalid param` is used both for a missing/expired token and for a bad parameter.
fn message_names_auth(message: &str) -> bool {
    let lower = message.to_lowercase();
    ["auth", "signature", "token", "deadline", "expired"]
        .iter()
        .any(|word| lower.contains(word))
}

/// Split `"Lighter error (code 22401): invalid timestamp: ..."` into `(22401, "invalid timestamp: ...")`.
fn venue_code(message: &str) -> Option<(i64, &str)> {
    let rest = message.strip_prefix("Lighter error (code ")?;
    let (code, tail) = rest.split_once(')')?;
    Some((code.parse().ok()?, tail.trim_start_matches([':', ' '])))
}

/// Turn a failed probe into a kind plus the text that identifies *what* refused it.
///
/// Authenticated GETs surface a non-200 as [`ApiError::Http`], which does not carry the response
/// body, so a venue rejection made over GET is identifiable by its status only
/// (`send_tx` requests, which do parse the body, arrive as [`ApiError::Api`] with code + message).
fn classify(error: &ApiError) -> (FailureKind, String) {
    match error {
        ApiError::Http(inner) => match inner.status().map(|status| status.as_u16()) {
            Some(status @ (401 | 403)) => (FailureKind::Auth, format!("HTTP {status}")),
            Some(status) if (400..500).contains(&status) => (
                FailureKind::Venue,
                format!("HTTP {status} (GET drops the response body, so no venue code here)"),
            ),
            Some(status) => (FailureKind::Other, format!("HTTP {status}")),
            None => (FailureKind::Other, format!("transport: {inner}")),
        },
        ApiError::Api(message) => match venue_code(message) {
            Some((code, text)) if message_names_auth(text) => {
                (FailureKind::Auth, format!("code {code} {text}"))
            }
            Some((code, text)) => (FailureKind::Venue, format!("code {code} {text}")),
            None if message_names_auth(message) => (FailureKind::Auth, message.clone()),
            None => (FailureKind::Venue, message.clone()),
        },
        ApiError::RateLimited {
            status,
            retry_after_secs,
        } => (
            FailureKind::Other,
            format!(
                "rate limited ({status}), retry after {}s",
                retry_after_secs.map_or("unknown".to_string(), |s| s.to_string())
            ),
        ),
        ApiError::Validation(message) => {
            (FailureKind::Other, format!("local validation: {message}"))
        }
        other => (FailureKind::Other, other.to_string()),
    }
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    let host = env_var("BASE_URL")?;
    let key_hex = env_var("API_PRIVATE_KEY")?;
    let account_index: i64 = env_parse("ACCOUNT_INDEX")?;
    let api_key_index: u8 = env_parse("API_KEY_INDEX")?;
    let chain_id: u32 = match std::env::var("LIGHTER_CHAIN_ID") {
        Ok(v) => v
            .parse()
            .map_err(|_| "LIGHTER_CHAIN_ID must be an integer")?,
        Err(_) => Network::from_base_url(&host)
            .map(|n| n.chain_id())
            .unwrap_or(304),
    };

    println!("auth check — read only, nothing is signed into a transaction");
    println!("  host           {host}");
    println!("  chain id       {chain_id}");
    println!("  account        {account_index}");
    println!("  api key index  {api_key_index}");

    let client = LighterClient::new(
        host.clone(),
        &key_hex,
        account_index,
        api_key_index,
        chain_id,
    )
    .map_err(|e| format!("building the client (check the key hex length vs its scheme): {e}"))?;

    // The pubkey the server holds for this api key slot must be ours. This call is unauthenticated,
    // so a failure here says nothing about the auth header.
    match client.check_api_key().await {
        Ok(()) => println!("\n  api key        server pubkey matches the local key"),
        Err(e) => println!("\n  api key        MISMATCH: {e}"),
    }
    println!("  key scheme     {:?}", client.key_kind());

    // The L1-metadata probe needs the account's L1 address (unauthenticated call).
    let l1_address = client
        .get_account(account_index)
        .await
        .ok()
        .and_then(|a| a.l1_address);

    println!("\nauthenticated endpoints (token transport):");
    let mut failures: Vec<(&'static str, FailureKind, String)> = Vec::new();

    macro_rules! probe {
        ($label:expr, $call:expr) => {{
            let started = Instant::now();
            let result = $call.await;
            let micros = started.elapsed().as_micros();
            match result {
                Ok(_) => println!("  OK    {:<22} {:>7} us", $label, micros),
                Err(error) => {
                    let (kind, detail) = classify(&error);
                    println!(
                        "  FAIL  {:<22} {:>7} us  {}: {}",
                        $label,
                        micros,
                        kind.label(),
                        detail
                    );
                    failures.push(($label, kind, detail));
                }
            }
        }};
    }

    probe!("accountLimits", client.get_account_limits(account_index));
    probe!(
        "accountMetadata",
        client.get_account_metadata(account_index)
    );
    probe!(
        "accountActiveOrders",
        client.get_account_active_orders(account_index, None, Some(10), None)
    );
    // A real window: the venue refuses `start_timestamp=0&end_timestamp=0` with
    // `{"code":22401,"message":"invalid timestamp: ..."}` (and `20001 invalid param` for other
    // shapes). Unix seconds, last 24 h at the resolution `live_endpoint_matrix` calls successfully.
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let day_ago = now - 86_400;
    probe!(
        "pnl",
        client.get_pnl(account_index, "1h", day_ago, now, 10, Some(false))
    );
    probe!(
        "liquidations",
        client.get_liquidations(account_index, Some(10), None, None, None)
    );
    probe!("tokens", client.get_tokens(account_index, None));
    probe!(
        "transferFeeInfo",
        client.get_transfer_fee_info(account_index, None, None)
    );
    probe!("fastBridgeInfo", client.get_fast_bridge_info());
    match l1_address.as_deref() {
        Some(l1) => probe!("l1Metadata", client.get_l1_metadata(l1, None)),
        None => println!(
            "  skip  {:<22} (account reports no l1_address)",
            "l1Metadata"
        ),
    }

    println!();
    if failures.is_empty() {
        println!("ALL AUTHENTICATED CALLS ACCEPTED — the token reaches the server correctly.");
        return Ok(());
    }

    let of_kind = |kind: FailureKind| failures.iter().filter(|(_, k, _)| *k == kind).count();
    let auth = of_kind(FailureKind::Auth);
    let venue = of_kind(FailureKind::Venue);
    let other = of_kind(FailureKind::Other);
    println!(
        "{} of the authenticated calls failed: {auth} auth, {venue} request(s) rejected by the \
         venue, {other} other.",
        failures.len()
    );

    let mut diagnosis: Vec<String> = Vec::new();
    if auth > 0 {
        diagnosis.push(format!(
            "{auth} auth failure(s): a 401/403 or an auth error code means the token is not \
             arriving the way the server expects"
        ));
    }
    if venue > 0 {
        let listed = failures
            .iter()
            .filter(|(_, kind, _)| *kind == FailureKind::Venue)
            .map(|(label, _, detail)| format!("{label} ({detail})"))
            .collect::<Vec<_>>()
            .join(", ");
        diagnosis.push(format!(
            "{venue} request(s) rejected by the venue: {listed} — the token was accepted, so fix \
             the parameters or the endpoint, not the credentials"
        ));
    }
    if other > 0 {
        diagnosis.push(format!(
            "{other} other failure(s) (transport, rate limit or decode); they say nothing about \
             the token"
        ));
    }
    Err(format!(
        "{} authenticated call(s) failed. {}.",
        failures.len(),
        diagnosis.join("; ")
    )
    .into())
}
