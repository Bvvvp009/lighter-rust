//! Mutating wiring matrix — which of the 46 mutating `LighterClient` methods
//! actually work end to end?
//!
//! `live_endpoint_matrix.rs` reports every mutating method as `SKIP (mutating)`:
//! 46 endpoints with zero evidence. This harness supplies the evidence
//! **without changing account state**: each method policy allows is called with
//! arguments that are well-formed but guaranteed invalid at the venue, and the
//! answer is classified.
//!
//! # Status column
//!
//! | status | meaning |
//! |---|---|
//! | `VENUE_REFUSAL(code)` | reached the venue, signed, transported, decoded, and refused with a venue code — **the win**: signature + transport + decode are proven for that endpoint |
//! | `LOCAL_REFUSAL` | the SDK refused before sending (validation). Proves the guard, proves nothing about wiring — labelled honestly |
//! | `AUTH_ERROR` | `20001`, `invalid auth`, `401`/`403` — a defect in how auth is attached for that method |
//! | `DECODE_ERROR` | the venue answered (or the transport failed) and no venue refusal code could be extracted — a real defect |
//! | `UNEXPECTED_SUCCESS` | the venue **accepted** the call: the run aborts immediately, state is re-read, and the process exits `2` if anything moved |
//! | `SKIP` | policy / coverage: never called |
//!
//! Exit code is `1` on any `DECODE_ERROR`, `AUTH_ERROR`, `UNEXPECTED_SUCCESS`
//! (when it did not already abort) or matrix-drift check failure, `2` on
//! account-state movement, else `0`.
//!
//! # Safety
//!
//! - **Ghost market.** Every venue-bound order/leverage/margin call targets a
//!   market id derived at runtime as "not present in `/orderBooks` or
//!   `/events`" — a market the venue cannot have, so no order can rest and no
//!   position can open. Candidates sit at the top of the `i16` range
//!   (`32_000`…`8_000`), outside the spot band (`2048..=4094`) and far above
//!   every listed mainnet id; the run prints which one survived the check.
//!   `cancel_order` / `modify_order` additionally use a server-order id that
//!   cannot exist (`1 << 60 - 1`, the top of the venue's own range).
//! - **Denylist.** Withdrawals, key rotation/restriction, transfers, sub-account,
//!   pool, staking, referral, RFQ, token, tier, faucet, lease, intent-address,
//!   integrator and notification methods are `SKIP (policy: …)` with a
//!   one-clause justification and are never called. `register_ecdsa_key` would
//!   rotate the API key and is skipped for that reason; `send_tx*` is covered
//!   by the signing tests, not this REST harness.
//! - **State guard.** Balances, `available_balance`, per-position leverage /
//!   margin mode, account trading mode and the active-order count are
//!   snapshotted before the first call and after the last. Movement prints
//!   `STATE CHANGED — investigate` and exits `2`; an empty diff prints
//!   `no account state change`, which is the claim being made.
//! - Secrets: the auth token and the API private key are minted/loaded but
//!   never printed.
//!
//! # Gate
//!
//! This harness is read-mostly but does transmit, so it uses the same gate as
//! the sibling live harnesses (`live_nonce_matrix.rs`, the `*_smoke` family):
//! without exactly `LIVE_SMOKE=yes` it prints one line and opens nothing.
//!
//! ```bash
//! LIVE_SMOKE=yes cargo run -p api-client --example mutating_wiring_matrix
//! ```
//!
//! The auth token, the API private key and every other secret are never printed.

use api_client::rest::ReqSetAccountMetadata;
use api_client::tx::constants::{
    ACCOUNT_ASSET_MARGIN_DISABLED, CHAIN_ID_MAINNET, GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
    MARGIN_DIRECTION_REMOVE, MARGIN_MODE_CROSS, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME,
};
use api_client::{
    ApiError, CreateGroupedOrdersTx, CreateOrderTx, EventsQuery, GroupedOrder, LighterClient,
    ModifyOrderTx, Result, UpdateMarginTx,
};
use serde::Serialize;
use std::collections::HashSet;
use std::io::Write;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The canonical 46 mutating methods, in the order `live_endpoint_matrix.rs`
/// lists them. Every one must appear exactly once in this run's table; the
/// drift check at the end compares what was printed against this array.
const MUTATING_METHODS: [&str; 46] = [
    "send_tx",
    "submit_signed_tx",
    "send_tx_batch",
    "send_tx_batch_raw",
    "register_ecdsa_key",
    "change_api_key",
    "create_order",
    "create_market_order",
    "create_grouped_orders",
    "cancel_order",
    "cancel_all_orders",
    "modify_order",
    "update_leverage",
    "update_margin",
    "update_account_config",
    "update_account_asset_config",
    "transfer",
    "transfer_with_routes",
    "withdraw",
    "withdraw_usdc",
    "create_sub_account",
    "create_public_pool",
    "update_public_pool",
    "mint_shares",
    "burn_shares",
    "stake_assets",
    "unstake_assets",
    "approve_integrator",
    "set_maker_only_api_keys",
    "create_token",
    "revoke_token",
    "change_account_tier",
    "lit_lease",
    "request_faucet",
    "notification_ack",
    "set_api_key_restrictions",
    "set_account_metadata",
    "fast_withdraw",
    "create_intent_address",
    "referral_create",
    "referral_update",
    "referral_use",
    "referral_kickback_update",
    "rfq_create",
    "rfq_respond",
    "rfq_update",
];

/// The eleven methods this harness actually calls, and the rest is policy.
const EXERCISED: [&str; 11] = [
    "create_order",
    "create_market_order",
    "create_grouped_orders",
    "cancel_order",
    "cancel_all_orders",
    "modify_order",
    "update_leverage",
    "update_margin",
    "update_account_config",
    "update_account_asset_config",
    "set_account_metadata",
];

/// Hard denylist: irreversible or able to disable the key. Never called.
/// `(name, one-clause justification)`.
const POLICY_DENYLIST: [(&str, &str); 30] = [
    ("withdraw", "moves L2 funds to L1"),
    ("withdraw_usdc", "moves L2 funds to L1"),
    ("fast_withdraw", "moves L2 funds to L1, fast lane"),
    ("change_api_key", "rotates the L2 signing key"),
    (
        "set_api_key_restrictions",
        "can lock this key out of its markets",
    ),
    (
        "set_maker_only_api_keys",
        "can restrict the active key to maker-only",
    ),
    (
        "create_intent_address",
        "creates a permanent L1 intent address",
    ),
    ("request_faucet", "credits funds"),
    ("lit_lease", "commits LIT to a lease"),
    ("change_account_tier", "changes the account fee tier"),
    ("create_public_pool", "creates a public pool"),
    ("update_public_pool", "mutates an existing public pool"),
    ("mint_shares", "mints pool shares"),
    ("burn_shares", "burns pool shares"),
    ("stake_assets", "locks assets in a staking pool"),
    ("unstake_assets", "unstakes assets"),
    ("create_sub_account", "creates a new sub-account"),
    ("transfer", "moves funds between accounts"),
    ("transfer_with_routes", "moves funds between accounts"),
    ("referral_create", "creates a referral relationship"),
    ("referral_update", "mutates referral settings"),
    ("referral_use", "binds the account to a referral code"),
    (
        "referral_kickback_update",
        "changes the referral kickback split",
    ),
    ("rfq_create", "publishes an RFQ others can fill"),
    ("rfq_respond", "commits to an RFQ quote"),
    ("rfq_update", "mutates a live RFQ"),
    ("notification_ack", "consumes notification state"),
    (
        "approve_integrator",
        "approves fee sharing with an integrator (L1-signed)",
    ),
    ("revoke_token", "revokes an API token"),
    ("create_token", "mints an API token (key-like credential)"),
];

/// Market ids tried in order until one is absent from every live market list.
/// All sit outside the spot band (`2048..=4094`), are not the nil index `255`,
/// and are far above every listed mainnet id (topping out around 15k).
const GHOST_MARKET_CANDIDATES: [i16; 5] = [32_000, 31_000, 30_000, 16_000, 8_000];

/// Top of the venue's server-order-id range: an id no order can hold yet.
const NO_SUCH_ORDER_INDEX: i64 = (1 << 60) - 1;

/// Per-bucket counters, printed as the summary at the end.
#[derive(Default)]
struct Totals {
    venue_refused: usize,
    local_refusal: usize,
    auth_error: usize,
    decode_error: usize,
    skipped: usize,
    /// A canonical method with no assigned bucket — always a defect in this
    /// file, counted so the run cannot pass by silently skipping one.
    unclassified: usize,
}

/// How one call was classified.
enum Outcome {
    /// Refused by the venue with a code (or an explicit `success=false`).
    VenueRefusal(String, String),
    /// The SDK refused before sending.
    LocalRefusal(String),
    /// Auth never attached (or was rejected) for this method.
    AuthError(String),
    /// The venue answered but no venue refusal code could be extracted.
    DecodeError(String),
    /// The venue accepted the call. The run aborts.
    UnexpectedSuccess(String),
}

/// Fixed-width matrix row, same shape as `live_endpoint_matrix.rs`.
fn row(status: &str, name: &str, elapsed_ms: f64, detail: &str) {
    println!(
        "{:<21} {:<40} {:>7.1}ms {}",
        status,
        name,
        elapsed_ms,
        clip(detail, 160)
    );
}

fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}...")
}

fn with_note(detail: &str, note: &str) -> String {
    if note.is_empty() {
        detail.to_string()
    } else {
        format!("{detail} [{note}]")
    }
}

/// Item count + human detail for a payload (same summariser as the sibling).
fn summarise<T: Serialize>(value: &T) -> (usize, String) {
    let json = match serde_json::to_value(value) {
        Ok(json) => json,
        Err(err) => return (1, format!("unserialisable payload: {err}")),
    };
    match json {
        serde_json::Value::Array(items) => (items.len(), format!("n={}", items.len())),
        serde_json::Value::Null => (0, "null body".to_string()),
        serde_json::Value::Object(map) => {
            let mut counts = Vec::new();
            let mut total = 0usize;
            for (key, field) in &map {
                if let serde_json::Value::Array(items) = field {
                    total += items.len();
                    counts.push(format!("{key}={}", items.len()));
                }
            }
            if !counts.is_empty() {
                (total, counts.join(" "))
            } else if map.is_empty() {
                (0, "{}".to_string())
            } else {
                let keys: Vec<&str> = map.keys().map(String::as_str).take(8).collect();
                (1, format!("fields={}", keys.join(",")))
            }
        }
        other => (1, format!("value={other}")),
    }
}

/// Full error text, including any venue code and the whole source chain.
fn error_text(err: &ApiError) -> String {
    let mut text = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        text.push_str(" <- ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// The venue code out of `Lighter error (code <N>): …`, if the text carries one.
fn venue_code(text: &str) -> Option<i64> {
    let rest = text.split("(code ").nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Signals that auth was never attached or was rejected.
fn is_auth_signal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "auth query param and authorization header are both empty",
        "invalid auth",
        "code 20001",
        "http 401",
        "http 403",
        "unauthorized",
        "forbidden",
        "invalid api key",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Classify a returned `Err`: local guard vs venue refusal vs auth vs decode.
fn classify_err(err: &ApiError) -> Outcome {
    let text = error_text(err);
    match err {
        ApiError::Validation(_) | ApiError::Signer(_) | ApiError::SystemTime(_) => {
            Outcome::LocalRefusal(text)
        }
        ApiError::RateLimited { status, .. } => {
            Outcome::DecodeError(format!("rate limited ({status}), no venue code: {text}"))
        }
        ApiError::Json(_) => Outcome::DecodeError(text),
        ApiError::Http(_) => Outcome::DecodeError(format!("transport, no venue answer: {text}")),
        ApiError::Api(_) => {
            if is_auth_signal(&text) {
                Outcome::AuthError(text)
            } else if let Some(code) = venue_code(&text) {
                // Venue codes are five digits (20001, 21706, 23000 …); a
                // sub-1000 "code" is an HTTP status the send path dressed up
                // as a venue code, i.e. the endpoint did not answer at all.
                if code < 1000 {
                    Outcome::DecodeError(format!("HTTP {code} without a venue envelope: {text}"))
                } else {
                    Outcome::VenueRefusal(code.to_string(), text)
                }
            } else {
                Outcome::DecodeError(text)
            }
        }
    }
}

/// Classify a returned `Ok`: the SDK considers it success, so anything short of
/// an explicit venue refusal is `UNEXPECTED_SUCCESS` — except an error envelope
/// the SDK did not surface (a `code != 200` body), which is a venue refusal.
fn classify_ok<T: Serialize>(value: &T) -> Outcome {
    let json = match serde_json::to_value(value) {
        Ok(json) => json,
        Err(err) => return Outcome::DecodeError(format!("payload not serialisable: {err}")),
    };
    let (_, detail) = summarise(value);
    let code = json.get("code").and_then(|code| code.as_i64()).or_else(|| {
        // Some endpoints quote their integers; the send path's own parser
        // misses those, this one must not.
        json.get("code")
            .and_then(|code| code.as_str())
            .and_then(|code| code.trim().parse().ok())
    });
    match code {
        Some(200) => Outcome::UnexpectedSuccess(detail),
        Some(code) if code >= 1000 => Outcome::VenueRefusal(code.to_string(), detail),
        Some(code) => Outcome::DecodeError(format!(
            "code {code} is an HTTP status, not a venue code: {detail}"
        )),
        None => match json.get("success").and_then(|value| value.as_bool()) {
            Some(true) => Outcome::UnexpectedSuccess(detail),
            Some(false) => Outcome::VenueRefusal("-".to_string(), detail),
            // No `code`, no `success`: a 2xx body the SDK accepted as success.
            None => Outcome::UnexpectedSuccess(detail),
        },
    }
}

/// One row of the matrix: time the SDK call alone, classify, print, count.
///
/// An `UNEXPECTED_SUCCESS` row is printed, then the run aborts via
/// [`abort_run`] — never returns to the caller.
// Eight parameters, and the alternative — bundling the three reporting sinks into a struct that
// exists only to satisfy a lint — reads worse at the nineteen call sites. Same allowance as the
// crate's own multi-argument REST wrappers.
#[allow(clippy::too_many_arguments)]
async fn exercise<T, Fut>(
    client: &LighterClient,
    account_index: i64,
    before: &[(String, String)],
    totals: &mut Totals,
    printed: &mut Vec<&'static str>,
    name: &'static str,
    note: &str,
    call: Fut,
) where
    T: Serialize,
    Fut: std::future::Future<Output = Result<T>>,
{
    let started = Instant::now();
    let outcome = call.await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
    printed.push(name);
    let classified = match outcome {
        Ok(value) => classify_ok(&value),
        Err(err) => classify_err(&err),
    };
    match classified {
        Outcome::VenueRefusal(code, detail) => {
            totals.venue_refused += 1;
            row(
                &format!("VENUE_REFUSAL({code})"),
                name,
                elapsed_ms,
                &with_note(&detail, note),
            );
        }
        Outcome::LocalRefusal(detail) => {
            totals.local_refusal += 1;
            row("LOCAL_REFUSAL", name, elapsed_ms, &with_note(&detail, note));
        }
        Outcome::AuthError(detail) => {
            totals.auth_error += 1;
            row("AUTH_ERROR", name, elapsed_ms, &with_note(&detail, note));
        }
        Outcome::DecodeError(detail) => {
            totals.decode_error += 1;
            row("DECODE_ERROR", name, elapsed_ms, &with_note(&detail, note));
        }
        Outcome::UnexpectedSuccess(detail) => {
            row(
                "UNEXPECTED_SUCCESS",
                name,
                elapsed_ms,
                &with_note(&detail, note),
            );
            abort_run(client, account_index, before, name).await;
        }
    }
}

fn skip(totals: &mut Totals, printed: &mut Vec<&'static str>, name: &'static str, reason: &str) {
    totals.skipped += 1;
    printed.push(name);
    row("SKIP", name, 0.0, reason);
}

/// Balance / margin / position / order-count snapshot as sorted key→value
/// pairs. Any movement between the before and after snapshots is a state change.
async fn snapshot(client: &LighterClient, account_index: i64) -> Result<Vec<(String, String)>> {
    let account = client.get_my_account().await?;
    let active = client
        .get_account_active_orders(account_index, None, Some(100), None)
        .await?;

    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "absent".into());
    let mut pairs: Vec<(String, String)> = vec![
        (
            "account.available_balance".to_string(),
            text(&account.available_balance),
        ),
        ("account.collateral".to_string(), text(&account.collateral)),
        (
            "account.total_asset_value".to_string(),
            text(&account.total_asset_value),
        ),
        (
            "account.account_trading_mode".to_string(),
            account
                .account_trading_mode
                .map(|mode| mode.to_string())
                .unwrap_or_else(|| "absent".into()),
        ),
        ("account.name".to_string(), text(&account.name)),
        (
            "active_orders(first 100)".to_string(),
            active.items.len().to_string(),
        ),
    ];

    let mut assets = account.assets.clone().unwrap_or_default();
    assets.sort_by_key(|asset| asset.asset_index);
    for asset in assets {
        pairs.push((
            format!("asset[{}]", asset.asset_index),
            format!(
                "symbol={} total={} available={} locked={}",
                asset.symbol.clone().unwrap_or_default(),
                text(&asset.total_balance),
                text(&asset.available_balance),
                text(&asset.locked_balance),
            ),
        ));
    }

    let mut positions = account.positions.clone().unwrap_or_default();
    positions.sort_by_key(|position| position.market_index);
    for position in positions {
        pairs.push((
            format!("position[{}]", position.market_index),
            format!(
                "base={} sign={} margin_mode={} imf={} allocated={}",
                text(&position.base_amount),
                position
                    .sign
                    .map(|sign| sign.to_string())
                    .unwrap_or_else(|| "absent".into()),
                position
                    .margin_mode
                    .map(|mode| mode.to_string())
                    .unwrap_or_else(|| "absent".into()),
                text(&position.initial_margin_fraction),
                text(&position.allocated_margin),
            ),
        ));
    }

    let mut bo_positions = account.bo_positions.clone().unwrap_or_default();
    bo_positions.sort_by_key(|position| position.market_id);
    for position in bo_positions {
        pairs.push((
            format!("bo_position[{}]", position.market_id),
            format!(
                "size={} sign={}",
                position.size,
                position
                    .sign
                    .map(|sign| sign.to_string())
                    .unwrap_or_else(|| "absent".into())
            ),
        ));
    }

    pairs.sort();
    Ok(pairs)
}

/// Entries added, removed or changed between two sorted snapshots.
fn diff(before: &[(String, String)], after: &[(String, String)]) -> Vec<String> {
    let mut changes = Vec::new();
    for (key, value) in before {
        match after.binary_search_by(|(candidate, _)| candidate.cmp(key)) {
            Ok(index) => {
                if &after[index].1 != value {
                    changes.push(format!("{key}: {value} -> {}", after[index].1));
                }
            }
            Err(_) => changes.push(format!("{key}: {value} -> <absent>")),
        }
    }
    for (key, value) in after {
        if before
            .binary_search_by(|(candidate, _)| candidate.cmp(key))
            .is_err()
        {
            changes.push(format!("{key}: <absent> -> {value}"));
        }
    }
    changes
}

/// Print the diff (or `no account state change`); returns whether anything moved.
fn report_state(before: &[(String, String)], after: &[(String, String)]) -> bool {
    let changes = diff(before, after);
    if changes.is_empty() {
        println!("no account state change");
        return false;
    }
    println!("STATE CHANGED — investigate");
    for change in &changes {
        println!("  {change}");
    }
    true
}

/// Loud abort after `UNEXPECTED_SUCCESS`: re-read state, print the diff, exit
/// `2` if anything moved, else `1`. Never returns.
async fn abort_run(
    client: &LighterClient,
    account_index: i64,
    before: &[(String, String)],
    name: &str,
) {
    println!();
    println!("======================================================================");
    println!("UNEXPECTED_SUCCESS: {name} was accepted by the venue — aborting the run");
    println!("======================================================================");
    let code = match snapshot(client, account_index).await {
        Ok(after) => {
            if report_state(before, &after) {
                2
            } else {
                1
            }
        }
        Err(error) => {
            println!("state re-read failed: {}", error_text(&error));
            1
        }
    };
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    // Same gate as the sibling transmitting harness (`live_nonce_matrix.rs`):
    // without exactly `LIVE_SMOKE=yes` nothing is signed and nothing is sent.
    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!(
            "This transmits signed transactions to a live network. Set LIVE_SMOKE=yes to run it."
        );
        return Ok(());
    }

    // Same env handling as `live_endpoint_matrix.rs`. The private key stays in
    // the client; it is never printed.
    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    // One token for the `set_account_metadata` authorization header. Minted,
    // never printed.
    let auth = client.create_auth_token(600)?;

    let wall_start = Instant::now();

    // ── derive a market id the venue cannot have ──────────────────────────
    // The guarantee every venue-bound row rests on: this id appears in no
    // live market list, so no order can rest and no position can open.
    let books = client.get_order_books().await.map_err(|error| {
        format!(
            "cannot list order books to derive a non-existent market: {}",
            error_text(&error)
        )
    })?;
    let mut listed: HashSet<u32> = books.iter().map(|book| book.market_index).collect();
    // Binary-options markets are absent from /orderBooks; fold them in too.
    let events = EventsQuery {
        active: Some(true),
        limit: Some(50),
        ..Default::default()
    };
    match client.get_events(&events).await {
        Ok(response) => {
            for event in &response.events {
                for book in &event.order_books {
                    if let Some(id) = book.market_index() {
                        listed.insert(id as u32);
                    }
                }
            }
        }
        Err(error) => println!(
            "note: /events unavailable ({}); relying on /orderBooks alone",
            error_text(&error)
        ),
    }
    let ghost_market = GHOST_MARKET_CANDIDATES
        .into_iter()
        .find(|candidate| !listed.contains(&(*candidate as u32)))
        // Absurd fallback: every candidate listed would mean the venue lists
        // ids at the top of the i16 range, which nothing does.
        .unwrap_or(32_767);

    // ── state guard: snapshot before the first mutating call ──────────────
    let before = snapshot(&client, account_index)
        .await
        .map_err(|error| format!("state snapshot failed: {}", error_text(&error)))?;

    let mut totals = Totals::default();
    let mut printed: Vec<&'static str> = Vec::new();

    println!("{:<21} {:<40} {:>9}  detail", "status", "method", "elapsed");
    println!(
        "-- setup: {} listed markets; ghost market for invalid rows = {ghost_market} --",
        listed.len()
    );

    // ── called with well-formed but guaranteed-invalid arguments ──────────
    println!();
    println!("-- called (invalid arguments, venue must refuse) ---------------------");
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    let gtt_expiry = now_ms + 86_400_000;

    // create_order: limit buy on the ghost market; every field inside the
    // local ranges so validation passes and the venue must answer.
    let order = CreateOrderTx::new(
        ghost_market,
        900_000_001,
        1,
        1,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        gtt_expiry,
    );
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "create_order",
        &format!("ghost market {ghost_market}: limit buy base=1 price=1 GTT+1d"),
        client.create_order(order),
    )
    .await;

    // create_market_order: IOC on the ghost market, slippage cap price 1.
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "create_market_order",
        &format!("ghost market {ghost_market}: IOC buy base=1 avg price cap 1"),
        client.create_market_order(ghost_market, 900_000_002, 1, 1, false, false),
    )
    .await;

    // create_grouped_orders: OCO pair, both legs on the ghost market.
    let group = CreateGroupedOrdersTx::new(
        GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
        vec![
            GroupedOrder::new(
                ghost_market,
                900_000_003,
                1,
                1,
                false,
                ORDER_TYPE_LIMIT,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                0,
                gtt_expiry,
            ),
            GroupedOrder::new(
                ghost_market,
                900_000_004,
                1,
                1,
                true,
                ORDER_TYPE_LIMIT,
                TIME_IN_FORCE_GOOD_TILL_TIME,
                false,
                0,
                gtt_expiry,
            ),
        ],
    );
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "create_grouped_orders",
        &format!("ghost market {ghost_market}: OCO pair, base=1 price=1"),
        client.create_grouped_orders(group),
    )
    .await;

    // modify_order: ghost market plus a server-order id at the top of the
    // venue's own range — an id no order can hold.
    let modify = ModifyOrderTx::new(ghost_market, NO_SUCH_ORDER_INDEX, 1, 1, 0);
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "modify_order",
        &format!("ghost market {ghost_market}: order_index {NO_SUCH_ORDER_INDEX} cannot exist"),
        client.modify_order(modify),
    )
    .await;

    // cancel_order: same pair — no such market, no such order.
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "cancel_order",
        &format!("ghost market {ghost_market}: order_index {NO_SUCH_ORDER_INDEX} cannot exist"),
        client.cancel_order(ghost_market, NO_SUCH_ORDER_INDEX),
    )
    .await;

    // cancel_all_orders: `time_in_force=9` fails local validation. No
    // venue-reaching shape is safe: a valid immediate cancel-all would cancel
    // the operator's own resting orders, and a scheduled one would arm one.
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "cancel_all_orders",
        "time_in_force=9 outside {0,1,2}; a valid shape would cancel real orders",
        client.cancel_all_orders(9, 0),
    )
    .await;

    // update_leverage: `leverage=0` is legal here (the SDK maps it to
    // IMF 10000 = 1x); the ghost market is what the venue must refuse.
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "update_leverage",
        &format!("ghost market {ghost_market}: leverage=0 (SDK maps it to IMF 10000 = 1x)"),
        client.update_leverage(ghost_market, 0, MARGIN_MODE_CROSS),
    )
    .await;

    // update_margin: ghost market, direction remove, amount 1 (0 would be
    // refused locally and prove only the guard).
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "update_margin",
        &format!("ghost market {ghost_market}: usdc_amount=1 direction=remove (0 fails locally)"),
        client.update_margin(UpdateMarginTx::new(
            ghost_market,
            1,
            MARGIN_DIRECTION_REMOVE,
        )),
    )
    .await;

    // update_account_config: the only in-enum values (classic=0, uta=1) are
    // legal and could flip the account's trading mode, so the guaranteed-
    // invalid shape is out-of-enum: local refusal, wiring unproven.
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "update_account_config",
        "mode 9 outside {classic=0, uta=1}; legal values could flip the account",
        client.update_account_config(9),
    )
    .await;

    // update_account_asset_config: asset_index 0 is below MIN_ASSET_INDEX=1;
    // every in-range index may name a live asset whose margin mode would flip.
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "update_account_asset_config",
        "asset_index 0 below MIN_ASSET_INDEX=1; in-range ids may be live assets",
        client.update_account_asset_config(0, ACCOUNT_ASSET_MARGIN_DISABLED),
    )
    .await;

    // set_account_metadata: empty metadata is refused pre-send on purpose —
    // the venue would accept it and clear the record — so the guard fires
    // before the POST/auth path is exercised. Labelled honestly.
    let metadata_request = ReqSetAccountMetadata {
        master_account_index: account_index,
        target_account_index: account_index,
        api_key_index,
        metadata: String::new(),
    };
    exercise(
        &client,
        account_index,
        &before,
        &mut totals,
        &mut printed,
        "set_account_metadata",
        "metadata=\"\" would clear the venue record; SDK refuses pre-send (transport unproven)",
        client.set_account_metadata(&metadata_request, Some(auth.as_str())),
    )
    .await;

    // ── never called: policy denylist, key rotation, tx pipeline ──────────
    println!();
    println!("-- never called (policy / coverage) ----------------------------------");
    for name in MUTATING_METHODS {
        if EXERCISED.contains(&name) {
            continue;
        }
        match name {
            "send_tx" | "submit_signed_tx" | "send_tx_batch" | "send_tx_batch_raw" => {
                skip(
                    &mut totals,
                    &mut printed,
                    name,
                    "(covered by the signing tests)",
                );
            }
            "register_ecdsa_key" => {
                skip(
                    &mut totals,
                    &mut printed,
                    name,
                    "(policy: would rotate the API key)",
                );
            }
            other => match POLICY_DENYLIST.iter().find(|(entry, _)| *entry == other) {
                Some((_, clause)) => skip(
                    &mut totals,
                    &mut printed,
                    other,
                    &format!("(policy: irreversible or can disable the key) {clause}"),
                ),
                None => {
                    totals.unclassified += 1;
                    skip(
                        &mut totals,
                        &mut printed,
                        other,
                        "(unclassified — assign a bucket before trusting this row)",
                    );
                }
            },
        }
    }

    // ── drift check: all 46 canonical methods, exactly once ───────────────
    let mut expected = MUTATING_METHODS;
    expected.sort_unstable();
    printed.sort_unstable();
    if printed.as_slice() != expected.as_slice() {
        let missing: Vec<&str> = expected
            .iter()
            .filter(|name| !printed.contains(name))
            .copied()
            .collect();
        println!(
            "matrix drift: printed {} of {} canonical rows; missing {missing:?}",
            printed.len(),
            MUTATING_METHODS.len()
        );
        std::process::exit(1);
    }

    // ── state guard: snapshot after the last call, print the diff ─────────
    let after = snapshot(&client, account_index)
        .await
        .map_err(|error| format!("state snapshot failed: {}", error_text(&error)))?;
    println!();
    println!("-- state guard -------------------------------------------------------");
    let changed = report_state(&before, &after);

    let wall_secs = wall_start.elapsed().as_secs_f64();
    println!();
    println!("-- summary -----------------------------------------------------------");
    println!("  venue_refused = {}", totals.venue_refused);
    println!("  local_refusal = {}", totals.local_refusal);
    println!("  auth_error    = {}", totals.auth_error);
    println!("  decode_error  = {}", totals.decode_error);
    println!("  skipped       = {}", totals.skipped);
    println!("  wall clock    = {wall_secs:.2}s");
    if totals.unclassified > 0 {
        println!(
            "  {} canonical row(s) were unclassified",
            totals.unclassified
        );
    }
    println!(
        "MUTATING MATRIX: {} venue_refused, {} local_refusal, {} auth_error, {} decode_error, {} skipped",
        totals.venue_refused,
        totals.local_refusal,
        totals.auth_error,
        totals.decode_error,
        totals.skipped
    );

    let _ = std::io::stdout().flush();
    if changed {
        std::process::exit(2);
    }
    if totals.auth_error > 0 || totals.decode_error > 0 || totals.unclassified > 0 {
        std::process::exit(1);
    }
    Ok(())
}
