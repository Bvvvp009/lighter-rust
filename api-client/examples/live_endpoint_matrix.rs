//! Live endpoint matrix — one row per `LighterClient` method that performs an
//! HTTP request, exercised against a live deployment.
//!
//! READ-ONLY. Every mutating (POST / state-changing) method is reported as
//! `SKIP` with the detail `(mutating)` and is **never called**: no order,
//! transfer, key rotation, metadata write or account mutation is attempted.
//! Only GETs are issued.
//!
//! ```bash
//! cargo run -p api-client --example live_endpoint_matrix
//! ```
//!
//! # How the surface was enumerated
//!
//! `pub async fn` in `src/lib.rs`, `src/rest/*.rs` and `src/binary_options.rs`
//! (the three places `impl LighterClient` lives), then classified as GET (safe,
//! called) or mutating (skipped). Arguments are never hard-coded when they can
//! be looked up: `market_id` comes from `/orderBooks`, `account_index` from the
//! environment, `tx_hash` from `/accountTxs`, `height` from `/currentHeight`,
//! and so on. Each dependent row states its prerequisite in the detail column
//! and in a comment.
//!
//! # Status column
//!
//! | status | meaning |
//! |---|---|
//! | `OK` | returned `Ok` **and** the payload carried at least one item |
//! | `EMPTY` | returned `Ok` with an empty collection, a `null` body or `{}` |
//! | `ERR` | returned `Err`; the full error text (venue code included) is printed |
//! | `SKIP` | not called: mutating method, or a required argument was unavailable |
//!
//! `EMPTY` is deliberately separate from `OK`: an empty page is exactly the shape
//! a silently-broken endpoint takes, and it must not read as a healthy result.
//!
//! Exit code is `1` if any row is `ERR`, else `0`.
//!
//! Auth-dependent GETs are called with a token from the client's own
//! `create_auth_token`; the token and the API private key are never printed.

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::{ApiError, EventsQuery, LighterClient, Result};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Per-status counters, printed as the summary at the end.
#[derive(Default)]
struct Totals {
    ok: usize,
    empty: usize,
    err: usize,
    skip: usize,
}

/// Fixed-width matrix row.
fn row(status: &str, name: &str, elapsed_ms: f64, detail: &str) {
    println!(
        "{:<5} {:<40} {:>7.1}ms {}",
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

/// Item count + human detail for a successful payload.
///
/// Generic over `Serialize` so a new endpoint needs no bespoke summariser:
/// an array counts its elements, an object sums its array-valued fields (which
/// is exactly what the `items` / `orders` / `txs` / `events` envelopes look
/// like), and anything else is a single record.
fn summarise<T: serde::Serialize>(value: &T) -> (usize, String) {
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

/// Full error text, including any venue error code and the whole source chain.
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

/// `YYYY-MM-DD` for a unix timestamp, in UTC (no chrono dependency here).
fn utc_date(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

/// Call one endpoint, print its row, and hand back the value when it succeeded
/// so a dependent row can derive its argument from real data.
///
/// The `Instant` wraps only the awaited SDK call — argument derivation and
/// setup happen outside the measured region.
async fn probe_ctx<T, Fut, S>(
    totals: &mut Totals,
    name: &'static str,
    note: &str,
    call: Fut,
    summarise_items: S,
) -> Option<T>
where
    Fut: std::future::Future<Output = Result<T>>,
    S: FnOnce(&T) -> (usize, String),
{
    let started = Instant::now();
    let outcome = call.await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
    match outcome {
        Ok(value) => {
            let (items, detail) = summarise_items(&value);
            let detail = if note.is_empty() {
                detail
            } else {
                format!("{detail} [{note}]")
            };
            if items == 0 {
                totals.empty += 1;
                row("EMPTY", name, elapsed_ms, &detail);
            } else {
                totals.ok += 1;
                row("OK", name, elapsed_ms, &detail);
            }
            Some(value)
        }
        Err(err) => {
            totals.err += 1;
            row("ERR", name, elapsed_ms, &error_text(&err));
            None
        }
    }
}

fn skip(totals: &mut Totals, name: &'static str, reason: &str) {
    totals.skip += 1;
    row("SKIP", name, 0.0, reason);
}

/// Probe a no-argument GET (or one whose arguments are already in hand).
macro_rules! probe {
    ($totals:expr, $name:literal, $call:expr) => {
        probe_ctx($totals, $name, "", $call, summarise).await
    };
}

/// Probe a GET whose arguments are derived from another call; the note names
/// the prerequisite and is echoed in the row.
macro_rules! probe_note {
    ($totals:expr, $name:literal, $note:literal, $call:expr) => {
        probe_ctx($totals, $name, $note, $call, summarise).await
    };
}

/// Probe a GET that needs a derived argument. When the prerequisite produced
/// nothing the row is reported as `SKIP` instead of guessing a value.
///
/// `$param` is bound from the derived value and `$call` is expanded inside that
/// arm, so an endpoint that borrows its argument (a hash, an address) is called
/// with a reference that outlives the awaited request.
macro_rules! probe_if {
    ($totals:expr, $name:literal, $arg:expr, $note:literal, $param:ident => $call:expr) => {{
        match $arg {
            Some($param) => probe_ctx($totals, $name, $note, $call, summarise).await,
            None => {
                skip($totals, $name, concat!("skipped: no ", $note));
                None
            }
        }
    }};
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    // Same env handling as `examples/read_only_smoke.rs` (including the
    // `LIGHTER_CHAIN_ID` fallback) so this runs against the same deployment.
    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;

    let wall_start = Instant::now();
    let mut totals = Totals::default();

    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let day_ago = now - 86_400;

    // One auth token, sent as the `authorization` header by every auth-taking
    // GET. Minted, never printed.
    let auth = client.create_auth_token(600)?;
    let auth_arg = Some(auth.as_str());

    println!("{:<5} {:<40} {:>9}  detail", "status", "method", "elapsed");

    // ── connection, deployment and identity ──────────────────────────────
    let _ = probe_ctx(&mut totals, "warmup", "", client.warmup(), |_: &()| {
        (1, "GET / (connection prewarm)".to_string())
    })
    .await;
    let _ = probe!(&mut totals, "get_status", client.get_status());
    let _ = probe!(&mut totals, "get_info", client.get_info());
    let _ = probe!(&mut totals, "get_nonce", client.get_nonce());
    let _ = probe_ctx(
        &mut totals,
        "check_api_key",
        "",
        client.check_api_key(),
        |_: &()| (1, "server pubkey matches local key".to_string()),
    )
    .await;
    let _ = probe!(&mut totals, "get_my_account", client.get_my_account());

    // `account_index` comes from the environment; the account row is what makes
    // every account-scoped and L1-scoped read below derivable.
    let account = probe_note!(
        &mut totals,
        "get_account",
        "account_index from ACCOUNT_INDEX",
        client.get_account(account_index)
    );
    let l1_address = account.as_ref().and_then(|a| a.l1_address.clone());
    let asset_index = account
        .as_ref()
        .and_then(|a| a.assets.as_ref())
        .and_then(|assets| assets.first())
        .map(|asset| asset.asset_index);

    let _ = probe_note!(
        &mut totals,
        "get_account_metadata",
        "account_index from ACCOUNT_INDEX",
        client.get_account_metadata(account_index)
    );
    let _ = probe_note!(
        &mut totals,
        "get_account_limits",
        "account_index from ACCOUNT_INDEX",
        client.get_account_limits(account_index)
    );
    let _ = probe_note!(
        &mut totals,
        "get_api_keys",
        "account_index from ACCOUNT_INDEX, api_key_index from API_KEY_INDEX",
        client.get_api_keys(account_index, Some(api_key_index))
    );
    let _ = probe_note!(
        &mut totals,
        "get_maker_only_api_keys",
        "account_index from ACCOUNT_INDEX",
        client.get_maker_only_api_keys(account_index, auth_arg)
    );

    // `l1_address` comes from /account: every l1-keyed endpoint depends on that
    // call having succeeded.
    let accounts_by_l1 = probe_if!(
        &mut totals,
        "get_accounts_by_l1_address",
        l1_address.as_deref(),
        "l1_address from /account",
        l1 => client.get_accounts_by_l1_address(l1)
    );
    // A sibling account is the only source for a `to_account_index`.
    let sibling_account_index = accounts_by_l1.as_ref().and_then(|accounts| {
        accounts
            .iter()
            .map(|meta| meta.account_index)
            .find(|idx| *idx != account_index)
    });
    let _ = probe_if!(
        &mut totals,
        "get_l1_metadata",
        l1_address.as_deref(),
        "l1_address from /account",
        l1 => client.get_l1_metadata(l1, auth_arg)
    );
    let _ = probe_if!(
        &mut totals,
        "get_asset_details",
        asset_index,
        "asset_index from /account assets[0]",
        asset => client.get_asset_details(asset)
    );
    let _ = probe_note!(
        &mut totals,
        "get_public_pools_metadata",
        "no operator filter",
        client.get_public_pools_metadata(None)
    );
    let _ = probe!(&mut totals, "get_lease_options", client.get_lease_options());

    // ── markets (market_id derived from /orderBooks, never hard-coded) ────
    let books = probe!(&mut totals, "get_order_books", client.get_order_books());
    let primary_market: Option<u32> = books
        .as_ref()
        .and_then(|books| books.first())
        .map(|book| book.market_index);
    let primary_market_i16: Option<i16> = primary_market.and_then(|m| i16::try_from(m).ok());
    let chart_markets: Option<[i16; 1]> = primary_market_i16.map(|m| [m]);

    let _ = probe_if!(
        &mut totals,
        "get_order_book",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_order_book(market)
    );
    let _ = probe_if!(
        &mut totals,
        "get_order_book_details",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_order_book_details(market)
    );
    let _ = probe_if!(
        &mut totals,
        "get_order_book_orders",
        primary_market_i16,
        "market_id from /orderBooks",
        market => client.get_order_book_orders(market, 10)
    );
    let _ = probe_if!(
        &mut totals,
        "get_market_price_charts",
        chart_markets.as_ref(),
        "market_id from /orderBooks",
        ids => client.get_market_price_charts(&ids[..])
    );
    let _ = probe_if!(
        &mut totals,
        "get_recent_trades",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_recent_trades(market, Some(5))
    );
    let _ = probe_if!(
        &mut totals,
        "get_trades",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_trades(market, Some(5), None)
    );
    // resolution 60 == 1h; the window defaults to the last 24h.
    let _ = probe_if!(
        &mut totals,
        "get_candles",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_candles(market, 60, None, None, Some(10), None)
    );
    let _ = probe_if!(
        &mut totals,
        "get_mark_price_candles",
        primary_market_i16,
        "market_id from /orderBooks",
        market => client.get_mark_price_candles(market, "1h", day_ago, now, 10)
    );
    let _ = probe_if!(
        &mut totals,
        "get_fundings",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_fundings(account_index, Some(market), Some(10), None)
    );
    let _ = probe_if!(
        &mut totals,
        "get_funding_rates",
        primary_market,
        "market_id from /orderBooks",
        market => client.get_funding_rates(market, Some(10), None)
    );

    // ── chain height, catalogue, exchange-wide stats ─────────────────────
    let height = probe!(
        &mut totals,
        "get_current_height",
        client.get_current_height()
    )
    .map(|current| current.height);
    let height_value = height.map(|h| h.to_string());

    let token_list = probe!(&mut totals, "get_token_list", client.get_token_list());
    // /syntheticSpotInfo is keyed by an RWA index symbol; take the first RWA
    // token from /tokenlist rather than hard-coding one.
    let synthetic_symbol = token_list.as_ref().and_then(|list| {
        list.tokens
            .iter()
            .find(|token| token.asset_type == "RWA")
            .or_else(|| list.tokens.first())
            .map(|token| token.symbol.clone())
    });
    let _ = probe_if!(
        &mut totals,
        "get_synthetic_spot_info",
        synthetic_symbol.as_deref(),
        "symbol from /tokenlist",
        symbol => client.get_synthetic_spot_info(symbol)
    );

    let _ = probe!(
        &mut totals,
        "get_exchange_stats",
        client.get_exchange_stats()
    );
    let _ = probe_note!(
        &mut totals,
        "get_exchange_metrics",
        "period=d kind=volume",
        client.get_exchange_metrics("d", "volume", None, None)
    );
    let _ = probe_note!(
        &mut totals,
        "get_execute_stats",
        "period=d",
        client.get_execute_stats("d")
    );
    let _ = probe_note!(
        &mut totals,
        "get_fee_tiers",
        "filter=perps",
        client.get_fee_tiers(Some("perps"))
    );
    let _ = probe_note!(
        &mut totals,
        "get_pnl_leaderboard",
        "7d sort_by=pnl desc limit=10",
        client.get_pnl_leaderboard("7d", "pnl", "desc", 10, None, None)
    );
    let _ = probe!(
        &mut totals,
        "get_price_oracle_info",
        client.get_price_oracle_info(None)
    );

    // ── binary options (their own market family, absent from /orderBooks) ─
    let events_query = EventsQuery {
        active: Some(true),
        limit: Some(5),
        ..Default::default()
    };
    let events = probe_note!(
        &mut totals,
        "get_events",
        "active=true limit=5",
        client.get_events(&events_query)
    );
    // symbol + duration for /upDownCandles live only in the event metadata.
    let updown_pair = events.as_ref().and_then(|response| {
        response.events.iter().find_map(|event| {
            let meta = event.metadata.as_ref()?;
            match (meta.symbol.as_deref(), meta.duration.as_deref()) {
                (Some(symbol), Some(duration)) => Some((symbol.to_string(), duration.to_string())),
                _ => None,
            }
        })
    });
    let updown_args = updown_pair
        .as_ref()
        .map(|(symbol, duration)| (symbol.as_str(), duration.as_str()));
    let _ = probe_ctx(
        &mut totals,
        "get_bo_pnl",
        "account_index from ACCOUNT_INDEX",
        client.get_bo_pnl(None, None, Some(10)),
        summarise,
    )
    .await;
    let _ = probe_if!(
        &mut totals,
        "get_updown_candles",
        updown_args,
        "symbol+duration from /events",
        pair => client.get_updown_candles(
            pair.0,
            pair.1,
            day_ago,
            now,
            None,
            Some(100)
        )
    );

    // ── exports (auth-gated; the historical file is built daily) ──────────
    let export_date = utc_date(day_ago);
    let _ = probe_if!(
        &mut totals,
        "export_historical_trades",
        l1_address.as_deref(),
        "l1_address from /account, date=yesterday UTC",
        l1 => client.export_historical_trades(l1, &export_date, None, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "export_data",
        "type=trade last 24h market_id from /orderBooks",
        client.export_data(
            "trade",
            Some(account_index),
            primary_market,
            Some(day_ago),
            Some(now),
            None,
            None,
            None,
            auth_arg
        )
    );

    // ── account reads and history (auth token in `authorization`) ─────────
    let active_orders = probe_note!(
        &mut totals,
        "get_account_active_orders",
        "account_index from ACCOUNT_INDEX",
        client.get_account_active_orders(account_index, None, Some(20), None)
    );
    // /accountOrders needs at least one client order index, so it is derived
    // from a resting order returned by /accountActiveOrders.
    let client_order_index = active_orders
        .as_ref()
        .and_then(|page| page.items.first())
        .and_then(|order| order.client_order_index)
        .and_then(|idx| i64::try_from(idx).ok());
    let order_indexes: Option<[i64; 1]> = client_order_index.map(|idx| [idx]);
    let _ = probe_if!(
        &mut totals,
        "get_account_orders",
        order_indexes.as_ref(),
        "client_order_index from /accountActiveOrders",
        indexes => {
            client.get_account_orders(Some(account_index), &indexes[..], auth_arg)
        }
    );
    let _ = probe_note!(
        &mut totals,
        "get_account_inactive_orders",
        "account_index from ACCOUNT_INDEX",
        client.get_account_inactive_orders(account_index, None, Some(20), None)
    );

    let account_txs = probe_note!(
        &mut totals,
        "get_account_transactions",
        "account_index from ACCOUNT_INDEX, auth token",
        client.get_account_transactions(account_index, 20, None, None, auth_arg)
    );
    // The only source for a real L2 tx hash: this account's own history.
    let tx_hash = account_txs
        .as_ref()
        .and_then(|page| page.items.first())
        .map(|tx| tx.tx_hash.clone())
        .filter(|hash| !hash.is_empty());

    let _ = probe_note!(
        &mut totals,
        "get_pnl",
        "account_index from ACCOUNT_INDEX, resolution=1h, last 24h",
        client.get_pnl(account_index, "1h", day_ago, now, 10, Some(false))
    );
    let _ = probe_note!(
        &mut totals,
        "get_deposit_history",
        "account_index from ACCOUNT_INDEX",
        client.get_deposit_history(account_index, Some(20), None)
    );
    let _ = probe_note!(
        &mut totals,
        "get_withdraw_history",
        "account_index from ACCOUNT_INDEX",
        client.get_withdraw_history(account_index, Some(20), None)
    );
    let _ = probe_note!(
        &mut totals,
        "get_transfer_history",
        "account_index from ACCOUNT_INDEX",
        client.get_transfer_history(account_index, Some(20), None)
    );
    let _ = probe_note!(
        &mut totals,
        "get_leases",
        "account_index from ACCOUNT_INDEX",
        client.get_leases(account_index, Some(20), None, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "get_liquidations",
        "account_index from ACCOUNT_INDEX",
        client.get_liquidations(account_index, Some(20), None, None, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "get_position_funding",
        "account_index from ACCOUNT_INDEX",
        client.get_position_funding(account_index, Some(20), None, None, None, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "get_tokens",
        "account_index from ACCOUNT_INDEX (API tokens, not /tokenlist)",
        client.get_tokens(account_index, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "get_transfer_fee_info",
        "to_account_index from /accountsByL1Address when a sibling exists",
        client.get_transfer_fee_info(account_index, sibling_account_index, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "get_live_points_total",
        "account_index from ACCOUNT_INDEX",
        client.get_live_points_total(account_index, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "partner_stats",
        "account_index from ACCOUNT_INDEX, no window",
        client.partner_stats(account_index, None, None, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "get_leaderboard",
        "type=weekly",
        client.get_leaderboard("weekly", None, None, auth_arg)
    );

    // ── bridge ───────────────────────────────────────────────────────────
    let _ = probe!(
        &mut totals,
        "get_withdrawal_delay",
        client.get_withdrawal_delay()
    );
    let _ = probe!(
        &mut totals,
        "get_deposit_networks",
        client.get_deposit_networks()
    );
    let deposit = probe_if!(
        &mut totals,
        "get_latest_deposit",
        l1_address.as_deref(),
        "l1_address from /account",
        l1 => client.get_latest_deposit(l1)
    );
    // An L1 tx hash only exists on the deposit record, so the L1-hash lookup
    // below depends on /deposit/latest having returned one.
    let deposit_l1_tx_hash = deposit.as_ref().and_then(|deposit| {
        [
            deposit.batch_claim_tx_hash.as_str(),
            deposit.fast_bridge_tx_hash.as_str(),
            deposit.cctp_burn_tx_hash.as_str(),
        ]
        .into_iter()
        .find(|hash| !hash.is_empty())
        .map(str::to_string)
    });
    let _ = probe!(
        &mut totals,
        "get_fast_bridge_info",
        client.get_fast_bridge_info()
    );
    let _ = probe_note!(
        &mut totals,
        "get_fast_withdraw_info",
        "account_index from ACCOUNT_INDEX",
        client.get_fast_withdraw_info(account_index, auth_arg)
    );

    // ── single-transaction lookups (hashes derived, never hard-coded) ──────
    let _ = probe_if!(
        &mut totals,
        "get_transaction",
        tx_hash.as_deref(),
        "tx_hash from /accountTxs",
        hash => client.get_transaction(hash)
    );
    let _ = probe_if!(
        &mut totals,
        "get_transaction_by_l1_hash",
        deposit_l1_tx_hash.as_deref(),
        "L1 tx hash from /deposit/latest",
        hash => client.get_transaction_by_l1_hash(hash)
    );

    // ── chain reads ──────────────────────────────────────────────────────
    let _ = probe!(
        &mut totals,
        "get_blocks",
        client.get_blocks(None, 10, Some("desc"))
    );
    // `by=height` uses the height reported by /currentHeight.
    let _ = probe_if!(
        &mut totals,
        "get_block",
        height_value.as_deref(),
        "height from /currentHeight",
        value => client.get_block("height", value)
    );
    let _ = probe_if!(
        &mut totals,
        "get_block_txs",
        height_value.as_deref(),
        "height from /currentHeight",
        value => client.get_block_txs("block_height", value)
    );
    let _ = probe!(&mut totals, "get_txs", client.get_txs(None, 10));
    let _ = probe!(&mut totals, "get_announcements", client.get_announcements());
    let _ = probe!(&mut totals, "get_system_config", client.get_system_config());
    let _ = probe!(
        &mut totals,
        "get_layer1_basic_info",
        client.get_layer1_basic_info()
    );

    // ── referral ─────────────────────────────────────────────────────────
    let _ = probe_note!(
        &mut totals,
        "referral_get",
        "account_index from ACCOUNT_INDEX",
        client.referral_get(account_index, auth_arg)
    );
    let _ = probe_note!(
        &mut totals,
        "referral_points",
        "account_index from ACCOUNT_INDEX",
        client.referral_points(account_index, auth_arg)
    );
    let _ = probe_if!(
        &mut totals,
        "referral_stats",
        l1_address.as_deref(),
        "l1_address from /account",
        l1 => client.referral_stats(l1, None, None, auth_arg)
    );
    let _ = probe_if!(
        &mut totals,
        "referral_user_referrals",
        l1_address.as_deref(),
        "l1_address from /account",
        l1 => client.referral_user_referrals(l1, None, None, None, Some(10), None, auth_arg)
    );

    // ── RFQ ──────────────────────────────────────────────────────────────
    let rfq_page = probe_note!(
        &mut totals,
        "rfq_list",
        "account_index from ACCOUNT_INDEX, limit=10",
        client.rfq_list(Some(account_index), None, None, Some(10), auth_arg)
    );
    // /rfq/get needs an id: taken from the first row of /rfq/list.
    let rfq_id = rfq_page
        .as_ref()
        .and_then(|page| page.rfqs.first())
        .map(|entry| entry.rfq.id);
    let _ = probe_if!(
        &mut totals,
        "rfq_get",
        rfq_id,
        "rfq_id from /rfq/list",
        id => client.rfq_get(id, auth_arg)
    );

    // ── never called: every mutating (POST / state-changing) method ───────
    // A POST probe can create state that then has to be reconciled by hand, so
    // these are reported and skipped. `request_faucet` is a GET on the wire but
    // is listed here because it credits funds.
    for name in [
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
    ] {
        skip(&mut totals, name, "(mutating)");
    }

    // Public methods that issue a request but add no endpoint coverage of their
    // own, or that mutate local state only.
    skip(
        &mut totals,
        "warmup_best_effort",
        "wrapper over warmup (swallows errors)",
    );
    skip(
        &mut totals,
        "next_nonce",
        "nonce allocator; same GET /nextNonce as get_nonce",
    );
    skip(
        &mut totals,
        "prime_nonce",
        "nonce allocator; same GET /nextNonce as get_nonce",
    );

    let exercised = totals.ok + totals.empty + totals.err;
    let wall_secs = wall_start.elapsed().as_secs_f64();
    println!();
    println!("-- summary --------------------------------------------------------");
    println!("  ok        = {}", totals.ok);
    println!("  empty     = {}", totals.empty);
    println!("  err       = {}", totals.err);
    println!("  skipped   = {}", totals.skip);
    println!(
        "  exercised = {exercised} endpoints called, {} not called",
        totals.skip
    );
    println!("  wall clock= {wall_secs:.2}s");
    println!(
        "MATRIX: {} ok, {} empty, {} err, {} skipped",
        totals.ok, totals.empty, totals.err, totals.skip
    );

    if totals.err > 0 {
        std::process::exit(1);
    }
    Ok(())
}
