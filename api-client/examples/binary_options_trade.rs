//! Discover and sign a **binary-options** order; optionally exercise a maker-only key.
//!
//! BO markets are discovered through `/api/v1/events`, not `/orderBooks`. A BO order is
//! ordinary tx 14 (`CreateOrder`) using the event's public `market_id`; maker-only is a
//! server-side API-key permission, not a separate transaction field.
//!
//! The default path reads events/account/candles and signs a tx locally, but sends no order.
//! The live path is explicitly gated, requires a maker-only key and caller-supplied raw
//! size/price, checks the limit is strictly below the ask and at least one tick below the
//! bid, caps notional at $0.25, then reconciles/cancels by `client_order_index`. It never
//! retries an ambiguous submit.
//!
//! ```bash
//! # Discover, inspect maker-key status, fetch a nonce, and sign without sending:
//! cargo run -p api-client --example binary_options_trade
//!
//! # Live maker-only test: replace these illustrative raw units with current market values.
//! RUN_LIVE_ORDERS=true BO_BASE_AMOUNT_UNITS=50000 BO_PRICE_TICKS=1 \
//!   cargo run -p api-client --example binary_options_trade
//!
//! # Target one specific event market instead of "first tradable"
//! RUN_LIVE_ORDERS=true BO_MARKET_ID=15494 BO_BASE_AMOUNT_UNITS=50000 BO_PRICE_TICKS=5 \
//!   cargo run -p api-client --example binary_options_trade
//! ```
//!
//! # Safety gates on the live path
//!
//! - the key must be listed maker-only, and the market must be an active, tradable
//!   `binary_options` market with at least `BO_MIN_REMAINING_SECS` (default 120) left;
//! - no existing position in that market and no active order in it;
//! - post-only, strictly below the current ask, and **at least one tick below the current
//!   bid** — the order can only fill if the market moves down to it, never by being the touch;
//! - the signed `order_expiry` is clamped to the event window (`end_timestamp` minus 5s), and a
//!   live run refuses a market that does not report one, so nothing can rest past settlement;
//! - notional at or below `BO_MAX_NOTIONAL_USD` (default $0.25) and above the market's
//!   `min_quote_amount`;
//! - one submit, never retried; the order is reconciled by `client_order_index` and any
//!   remainder cancelled even when the submit errored.

use api_client::tx::constants::{ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::{EventsQuery, LighterClient, SignerClient};
use signer::Network;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOOKUP_ATTEMPTS: usize = 12;
const LOOKUP_DELAY: Duration = Duration::from_millis(250);
/// Default cap on the notional a live test may put at risk. Overridable with
/// `BO_MAX_NOTIONAL_USD`, and always printed before submitting.
const DEFAULT_MAX_TEST_NOTIONAL_USD: f64 = 0.25;
/// Refuse to start a live test with less than this much event time left: the order has to
/// be submitted, reconciled, and cancelled, and an expiry mid-run would strand it.
const DEFAULT_MIN_REMAINING_SECS: i64 = 120;

fn best_price(levels: &[api_client::rest::SimpleOrder], highest: bool) -> Option<f64> {
    levels
        .iter()
        .filter_map(|order| order.price.parse::<f64>().ok())
        .filter(|price| price.is_finite() && *price >= 0.0)
        .reduce(|best, price| {
            if (highest && price > best) || (!highest && price < best) {
                price
            } else {
                best
            }
        })
}

/// Best price in integer ticks, not dollars: `0.06 - 0.01` is `0.0499999...` in f64, which
/// would reject a legitimately passive bid one tick below the touch.
fn best_price_ticks(
    levels: &[api_client::rest::SimpleOrder],
    price_scale: f64,
    highest: bool,
) -> Option<i64> {
    let ticks = || {
        levels
            .iter()
            .filter_map(|order| order.price.parse::<f64>().ok())
            .filter(|price| price.is_finite() && *price >= 0.0)
            .map(|price| (price * price_scale).round() as i64)
    };
    if highest {
        ticks().max()
    } else {
        ticks().min()
    }
}

fn decimal_scale(decimals: i32) -> Result<f64, Box<dyn std::error::Error>> {
    if !(0..=12).contains(&decimals) {
        return Err(format!("unsupported market decimal precision {decimals}").into());
    }
    Ok(10_f64.powi(decimals))
}

fn nonzero_decimal(value: Option<&str>) -> bool {
    value
        .unwrap_or_default()
        .bytes()
        .any(|byte| byte.is_ascii_digit() && byte != b'0')
}

fn order_has_remainder(order: &api_client::Order) -> bool {
    if let Some(remaining) = order.remaining_base_amount.as_deref() {
        return nonzero_decimal(Some(remaining));
    }
    matches!(
        order
            .status
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("open" | "pending" | "partially-filled" | "partially_filled")
    )
}

async fn find_order_by_client_index(
    client: &LighterClient,
    account_index: i64,
    client_order_index: i64,
) -> Result<Option<api_client::Order>, Box<dyn std::error::Error>> {
    for attempt in 0..LOOKUP_ATTEMPTS {
        let response = client
            .get_account_orders(Some(account_index), &[client_order_index], None)
            .await?;
        if let Some(order) = response
            .orders
            .into_iter()
            .find(|order| order.client_order_index == Some(client_order_index as u64))
        {
            return Ok(Some(order));
        }
        if attempt + 1 < LOOKUP_ATTEMPTS {
            tokio::time::sleep(LOOKUP_DELAY).await;
        }
    }
    Ok(None)
}

/// Live orders in one market. The limit stays at 100: larger page sizes are rejected with
/// HTTP 400 by the venue's paginated endpoints.
async fn active_orders_in_market(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
) -> Result<Vec<api_client::Order>, Box<dyn std::error::Error>> {
    Ok(client
        .get_account_active_orders(account_index, Some(market_index as u32), Some(100), None)
        .await?
        .items)
}

async fn active_order_by_client_index(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
) -> Result<Option<api_client::Order>, Box<dyn std::error::Error>> {
    Ok(active_orders_in_market(client, account_index, market_index)
        .await?
        .into_iter()
        .find(|order| order.client_order_index == Some(client_order_index as u64)))
}

/// Order state for `client_order_index`: `accountOrders` first, then the market's active-order
/// list, which is the view that a just-accepted order shows up in before the indexer catches up.
async fn current_order(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
) -> Result<Option<api_client::Order>, Box<dyn std::error::Error>> {
    if let Some(order) =
        find_order_by_client_index(client, account_index, client_order_index).await?
    {
        return Ok(Some(order));
    }
    active_order_by_client_index(client, account_index, market_index, client_order_index).await
}

/// Explain a failed reconcile instead of telling the operator to hunt for an order that may
/// never have existed: the submit error is always reported, and the market's active orders say
/// whether anything is actually resting.
async fn reconcile_failure_report(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
    submit_error: Option<&str>,
    reconcile_error: impl std::fmt::Display,
) -> String {
    let submit_note = match submit_error {
        Some(error) => format!("submission failed ({error})"),
        None => format!("order {client_order_index} was submitted but could not be reconciled"),
    };
    match active_orders_in_market(client, account_index, market_index).await {
        Ok(orders) => match (submit_error.is_some(), orders.len()) {
            (true, 0) => format!(
                "refusing live smoke: {submit_note} and nothing is resting in market {market_index} (no order for client index {client_order_index}, 0 active orders); reconcile error: {reconcile_error}"
            ),
            (true, active) => format!(
                "refusing live smoke: {submit_note} and {active} order(s) are still active in market {market_index}; reconcile client index {client_order_index} manually before resubmitting (reconcile error: {reconcile_error})"
            ),
            (false, active) => format!(
                "refusing live smoke: {submit_note} (reconcile error: {reconcile_error}); it may be resting, and market {market_index} reports {active} active order(s); reconcile manually before resubmitting"
            ),
        },
        Err(count_error) => format!(
            "refusing live smoke: {submit_note}; reconcile error: {reconcile_error}; the active-order check for market {market_index} also failed: {count_error}; reconcile manually via accountActiveOrders/transactions"
        ),
    }
}

async fn cancel_if_resting(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
) -> Result<api_client::Order, Box<dyn std::error::Error>> {
    let Some(order) =
        current_order(client, account_index, market_index, client_order_index).await?
    else {
        return Err(format!(
            "could not reconcile client order {client_order_index}; do not resubmit—check accountOrders/transactions manually"
        )
        .into());
    };

    if order_has_remainder(&order) {
        if order.order_index <= 0 {
            return Err(format!(
                "order {client_order_index} is still open but has no server order_index; reconcile manually"
            )
            .into());
        }
        let cancel = client.cancel_order(market_index, order.order_index).await;
        if let Err(error) = cancel {
            return Err(format!(
                "cancel failed for server order {}; reconcile before doing anything else: {error}",
                order.order_index
            )
            .into());
        }
    }

    // Read back after cancellation; an ACK alone is not proof that the remainder is gone.
    // The active-order list is consulted too, because an order that only ever appeared there
    // will not show up in `accountOrders` either.
    let final_order = current_order(client, account_index, market_index, client_order_index)
        .await?
        .ok_or_else(|| {
            format!(
                "order {client_order_index} is gone from accountOrders and from the active-order list of market {market_index} after the cancel; the remainder is gone but fills cannot be verified from REST, so inspect the BO position manually"
            )
        })?;
    if order_has_remainder(&final_order) {
        return Err(format!(
            "order {client_order_index} still has a remainder after cancel; reconcile manually"
        )
        .into());
    }
    if nonzero_decimal(final_order.filled_base_amount.as_deref()) {
        return Err(format!(
            "maker order {client_order_index} partially/fully filled ({}); remainder was cancelled. A BO position is closed with a plain post-only sell — the venue rejects `reduce_only` on these markets ([21618] invalid order type for market), and a maker-only key cannot cross, so the exit has to be offered passively. See example binary_options_mm",
            final_order.filled_base_amount.as_deref().unwrap_or("unknown")
        )
        .into());
    }
    Ok(final_order)
}

fn required_live_amount(name: &str) -> Result<i64, Box<dyn std::error::Error>> {
    let raw = std::env::var(name).map_err(|_| {
        format!("{name} is required with RUN_LIVE_ORDERS=true; use the event's market units")
    })?;
    Ok(raw.parse()?)
}

fn required_live_price(name: &str) -> Result<u32, Box<dyn std::error::Error>> {
    let raw = std::env::var(name).map_err(|_| {
        format!("{name} is required with RUN_LIVE_ORDERS=true; use the event's price ticks")
    })?;
    Ok(raw.parse()?)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = std::env::var("BASE_URL")?;
    let private_key = std::env::var("API_PRIVATE_KEY").map_err(|_| {
        "missing env: set API_PRIVATE_KEY, ACCOUNT_INDEX, API_KEY_INDEX, and BASE_URL"
    })?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = match std::env::var("LIGHTER_CHAIN_ID") {
        Ok(value) => value.parse()?,
        Err(_) => Network::from_base_url(&base_url)
            .map(Network::chain_id)
            .ok_or("unknown BASE_URL host; set LIGHTER_CHAIN_ID explicitly")?,
    };
    // Optional series filter, e.g. `btc-updown-30s`.
    let tag = std::env::var("BO_TAG").ok();
    // Optional exact market, e.g. the market_id behind an app.lighter.xyz event URL.
    // Without it the example takes the first tradable BO market, which is only fine for
    // discovery: two windows of the same series are priced completely differently.
    let wanted_market: Option<i64> = std::env::var("BO_MARKET_ID")
        .ok()
        .map(|raw| raw.trim().parse::<i64>())
        .transpose()?;
    let max_notional_usd: f64 = std::env::var("BO_MAX_NOTIONAL_USD")
        .ok()
        .map(|raw| raw.parse::<f64>())
        .transpose()?
        .unwrap_or(DEFAULT_MAX_TEST_NOTIONAL_USD);
    let min_remaining_secs: i64 = std::env::var("BO_MIN_REMAINING_SECS")
        .ok()
        .map(|raw| raw.parse::<i64>())
        .transpose()?
        .unwrap_or(DEFAULT_MIN_REMAINING_SECS);
    // `f64` parses "nan", "inf" and "1e400" happily, and every comparison against NaN is
    // false, so an unusable cap would silently disable the notional bound it advertises.
    if !(max_notional_usd.is_finite() && max_notional_usd > 0.0) {
        return Err(format!(
            "refusing live smoke: BO_MAX_NOTIONAL_USD must be a finite amount above zero, but parsed to {max_notional_usd}"
        )
        .into());
    }
    if min_remaining_secs <= 0 {
        return Err(format!(
            "refusing live smoke: BO_MIN_REMAINING_SECS must be a positive number of seconds, but parsed to {min_remaining_secs}"
        )
        .into());
    }
    let run_live = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    if run_live {
        println!("warming signer and pooled HTTP connection");
        client.warmup().await?;
    }
    let signer = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;

    // ── 1. Discover active BO markets through /events ────────────────────────
    // An explicit market is looked up by `market_ids` rather than by paging the active
    // list: the list is newest-first, so a market that opened an hour ago is far down it
    // and would fall outside any sensible `limit`.
    let query = EventsQuery {
        tag: tag.clone(),
        active: Some(true),
        limit: Some(if wanted_market.is_some() { 50 } else { 10 }),
        market_ids: wanted_market.map(|id| id.to_string()),
        ..Default::default()
    };
    let response = client.get_events(&query).await?;
    println!(
        "found {} active event(s){}",
        response.events.len(),
        tag.as_deref()
            .map(|value| format!(" for tag {value}"))
            .unwrap_or_default()
    );

    let mut chosen = None;
    for event in &response.events {
        println!(
            "\nevent {} — {}\n  tag: {}  kind: {:?}\n  window: {:?} .. {:?} (unix ms)",
            event.event_id, event.title, event.tag, event.event_kind, event.start_at, event.end_at
        );
        for book in &event.order_books {
            let market_id = book.market_index().unwrap_or_default();
            println!(
                "  market {:>5}  {:<24} type={:?} status={:?} tradable={} expiry={:?}",
                market_id,
                book.symbol.as_deref().unwrap_or("?"),
                book.market_type.as_deref().unwrap_or("?"),
                book.status.as_deref().unwrap_or("?"),
                book.is_tradable(),
                book.end_timestamp
            );
            let wanted = wanted_market.is_none_or(|id| market_id == id);
            if wanted && book.market_type.as_deref() == Some("binary_options") && chosen.is_none() {
                if book.is_tradable() {
                    chosen = Some(book.clone());
                } else if wanted_market.is_some() {
                    println!(
                        "  ! requested market {market_id} is not tradable (status {:?}); not selecting it",
                        book.status.as_deref().unwrap_or("?")
                    );
                }
            }
        }
    }

    let Some(book) = chosen else {
        match wanted_market {
            Some(id) => {
                return Err(format!(
                "BO_MARKET_ID={id} was not found among the active, tradable binary-options markets"
            )
                .into())
            }
            None => {
                println!("\nNo tradable binary-options market found. Nothing to do.");
                return Ok(());
            }
        }
    };

    let market_index = book
        .market_index()
        .ok_or("selected BO market has no market_id")?;
    let market_index_i16 = i16::try_from(market_index)?;
    println!(
        "\nselected BO market {market_index} ({}):",
        book.symbol.as_deref().unwrap_or("?")
    );
    println!("  min_base_amount : {:?}", book.min_base_amount);
    println!("  min_quote_amount: {:?}", book.min_quote_amount);
    println!("  size decimals   : {:?}", book.supported_size_decimals);
    println!("  price decimals  : {:?}", book.supported_price_decimals);
    println!("  default price   : {:?}", book.default_price);

    let market_depth = match client.get_order_book_orders(market_index_i16, 250).await {
        Ok(depth) => {
            println!(
                "  live best bid/ask: {:?} / {:?}",
                best_price(&depth.bids, true),
                best_price(&depth.asks, false)
            );
            Some(depth)
        }
        Err(error) if run_live => return Err(error.into()),
        Err(error) => {
            println!("  live order book unavailable ({error})");
            None
        }
    };

    // ── 2. Read account and maker-key status ─────────────────────────────────
    let account = client.get_account(account_index).await?;
    match account.bo_positions.as_deref() {
        Some(positions) if !positions.is_empty() => {
            println!("\nbinary-options positions:");
            for position in positions {
                // `size` is a magnitude with no direction: the side comes from `sign` alone, and
                // a payload without it is reported as unknown rather than assumed long YES.
                let side = match position.outcome() {
                    Some(api_client::BoOutcome::Yes) => "YES",
                    Some(api_client::BoOutcome::No) => "NO",
                    None => "unknown(sign absent)",
                };
                println!(
                    "  market {:>5}  side={side}  size={}  avg_entry={}  entry_quote={}",
                    position.market_id,
                    position.size,
                    position.avg_entry_price,
                    position.entry_quote
                );
            }
        }
        _ => println!("\nno binary-options positions"),
    }

    let auth = client.create_auth_token(600)?;
    let maker_keys = client
        .get_maker_only_api_keys(account_index, Some(&auth))
        .await?;
    let is_maker_only = maker_keys.api_key_indexes.contains(&(api_key_index as u16));
    println!("configured API key index {api_key_index}: maker_only={is_maker_only}");

    // ── 3. Price context (optional) ──────────────────────────────────────────
    // Candle timestamps are seconds; event timestamps above are milliseconds.
    let now_secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    match client
        .get_updown_candles("btc", "30s", now_secs - 300, now_secs, Some("1s"), Some(10))
        .await
    {
        Ok(candles) => println!(
            "\nBTC/30s candles: {} row(s), latest close={:?}",
            candles.candles.len(),
            candles.candles.last().map(|candle| candle.close.as_str())
        ),
        Err(error) => println!("\ncandles unavailable ({error}); continuing"),
    }

    // ── 4. Build the ordinary tx-14 BO order ─────────────────────────────────
    let (base_amount, price) = if run_live {
        (
            required_live_amount("BO_BASE_AMOUNT_UNITS")?,
            required_live_price("BO_PRICE_TICKS")?,
        )
    } else {
        // A local-validity example only; venue minimums are printed above and
        // the dry-run never submits. Live mode requires explicit raw units.
        (10, 1)
    };
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    // A unique client index lets REST reconcile the order; sendTx ACKs contain
    // transaction hashes, not server order indexes.
    let client_order_index = now_ms;

    // The expiry must not outlive the event window: a still-valid order rests through
    // settlement if this process dies mid-run. Only the live path submits, so a market
    // without `end_timestamp` stays usable for the sign-only path.
    let market_end_ms = book.end_timestamp;
    let expiry_cap_ms = now_ms + 600_000;
    let order_expiry =
        market_end_ms.map_or(expiry_cap_ms, |end_ms| expiry_cap_ms.min(end_ms - 5_000));
    let remaining_secs = market_end_ms.map(|end_ms| (end_ms - now_ms) / 1000);
    if run_live {
        let remaining = remaining_secs.ok_or(
            "refusing live smoke: market has no end_timestamp, so the order expiry cannot be bounded by the event window",
        )?;
        if remaining < min_remaining_secs {
            return Err(format!(
                "refusing live smoke: market {market_index} expires in {remaining}s, below the {min_remaining_secs}s minimum (BO_MIN_REMAINING_SECS)"
            )
            .into());
        }
        if order_expiry <= now_ms {
            return Err(format!(
                "refusing live smoke: order expiry {order_expiry} would not be after now {now_ms}; market {market_index} ends too soon to bound it"
            )
            .into());
        }
        println!("  event time remaining: {remaining}s");
    }
    let order = CreateOrderTx::new(
        market_index_i16,
        client_order_index,
        base_amount,
        price,
        false, // buy YES
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_POST_ONLY,
        false, // not reduce-only
        0,
        order_expiry,
    );
    order
        .validate()
        .map_err(|error| format!("invalid BO order: {error}"))?;

    if !run_live {
        // Sign with the configured account + API-key identity and an exchange
        // nonce, but do not submit. The remote maker-only check above is read-only.
        let nonce = client.get_nonce().await?;
        let mut unsigned = order;
        let signed = signer.sign_tx(&mut unsigned, nonce)?;
        let signature_len = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            signed["Sig"].as_str().ok_or("signed tx has no Sig")?,
        )?
        .len();
        println!(
            "\nsigned (not sent) tx14: market={market_index} api_key={api_key_index} nonce={nonce} signature_bytes={signature_len}"
        );
        println!("The API key is maker-only: {is_maker_only}; no transaction was submitted.");
        println!("For a live maker test, set RUN_LIVE_ORDERS=true and explicit BO_BASE_AMOUNT_UNITS / BO_PRICE_TICKS.");
        return Ok(());
    }

    if !is_maker_only {
        return Err(format!(
            "refusing live order: API key index {api_key_index} is not listed as maker-only"
        )
        .into());
    }
    if account
        .bo_positions
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|position| position.market_id == market_index)
    {
        return Err(format!(
            "refusing live smoke: account already has a BO position in market {market_index}; this example does not flatten maker-only positions"
        )
        .into());
    }
    let active = client
        .get_account_active_orders(account_index, Some(market_index as u32), Some(100), None)
        .await?;
    if !active.items.is_empty() {
        return Err(format!(
            "refusing live smoke: {} existing active order(s) in BO market {market_index}; inspect them first",
            active.items.len()
        )
        .into());
    }

    let depth = market_depth
        .as_ref()
        .ok_or("refusing live smoke: current BO order book is unavailable")?;
    let price_scale = decimal_scale(
        book.supported_price_decimals
            .ok_or("selected market has no supported_price_decimals")?,
    )?;
    let size_scale = decimal_scale(
        book.supported_size_decimals
            .ok_or("selected market has no supported_size_decimals")?,
    )?;
    let price_ticks = i64::from(price);
    let best_bid_ticks = best_price_ticks(&depth.bids, price_scale, true)
        .ok_or("refusing live smoke: no valid current BO bid to verify the price context")?;
    let best_ask_ticks = best_price_ticks(&depth.asks, price_scale, false)
        .ok_or("refusing live smoke: no valid current BO ask to verify post-only passivity")?;
    let best_bid = best_bid_ticks as f64 / price_scale;
    let best_ask = best_ask_ticks as f64 / price_scale;
    let order_price = price_ticks as f64 / price_scale;
    let order_base = base_amount as f64 / size_scale;
    let order_notional = order_price * order_base;
    let min_base = book
        .min_base_amount
        .as_deref()
        .ok_or("selected market has no min_base_amount")?
        .parse::<f64>()?;

    if order_price <= 0.0 || order_price >= 1.0 {
        return Err(format!(
            "refusing live smoke: bid price ${order_price:.4} must be inside (0, 1)"
        )
        .into());
    }
    // Passive-price gates, compared in integer ticks: an f64 tick subtraction is wrong at the
    // boundary (`0.06 - 0.01` is `0.0499999...`), which would reject a legitimately passive
    // one-tick-below bid. The order must be a maker on *both* sides of the book: strictly below
    // the ask (never crossing) and at least one tick below the bid (never the touch, at any
    // price). The second rule is what bounds the risk: the price has to fall to ours before
    // anything can fill.
    let tick = 1.0 / price_scale;
    if price_ticks >= best_ask_ticks {
        return Err(format!(
            "refusing live smoke: bid ${order_price:.4} ({price_ticks} ticks) would cross current ask ${best_ask:.4} ({best_ask_ticks} ticks)"
        )
        .into());
    }
    if price_ticks > best_bid_ticks - 1 {
        return Err(format!(
            "refusing live smoke: current bid ${best_bid:.4} ({best_bid_ticks} ticks) means the test bid ${order_price:.4} ({price_ticks} ticks) must be at least one tick (${tick}) below it"
        )
        .into());
    }
    if order_base < min_base {
        return Err(format!(
            "refusing live smoke: base amount {order_base} is below market minimum {min_base}"
        )
        .into());
    }
    if let Some(min_quote) = book.min_quote_amount.as_deref() {
        let min_quote = min_quote.parse::<f64>()?;
        if order_notional < min_quote {
            return Err(format!(
                "refusing live smoke: notional ${order_notional:.6} is below market minimum ${min_quote:.6}"
            )
            .into());
        }
    }
    if order_notional > max_notional_usd {
        return Err(format!(
            "refusing live smoke: notional ${order_notional:.4} exceeds the ${max_notional_usd:.4} test cap (BO_MAX_NOTIONAL_USD)"
        )
        .into());
    }

    println!(
        "\nsubmitting one maker-only limit order: market={market_index}, base={order_base}, price=${order_price:.4} ({price_ticks} ticks, at least one tick below the bid and strictly below the ask), notional<=${order_notional:.4} (cap ${max_notional_usd:.4}), current bid/ask=${best_bid:.4}/{best_ask:.4} ({best_bid_ticks}/{best_ask_ticks} ticks), client_order_index={client_order_index}"
    );
    println!("The order can fill at its limit. Use only an amount/price you accept; no auto-flatten is attempted.");
    let submission = client.create_order(order).await;
    match &submission {
        Ok(response) => println!(
            "sendTx acknowledgement: {}",
            serde_json::to_string(response)
                .unwrap_or_else(|error| format!("<unserializable ack: {error}>"))
        ),
        Err(error) => eprintln!("sendTx returned an error; reconciling before exit: {error}"),
    }
    // The venue error is captured here and never swallowed: it is the only record of why a
    // submit was refused, and it is what the reconcile report below has to spell out.
    let submit_error = submission.as_ref().err().map(ToString::to_string);

    let final_order =
        match cancel_if_resting(&client, account_index, market_index_i16, client_order_index).await
        {
            Ok(order) => order,
            Err(reconcile_error) => {
                return Err(reconcile_failure_report(
                    &client,
                    account_index,
                    market_index_i16,
                    client_order_index,
                    submit_error.as_deref(),
                    reconcile_error,
                )
                .await
                .into())
            }
        };
    println!(
        "reconciled order {}: status={:?}, filled_base_amount={:?}, remaining_base_amount={:?}",
        final_order.order_index,
        final_order.status,
        final_order.filled_base_amount,
        final_order.remaining_base_amount
    );
    if let Some(error) = submit_error {
        return Err(format!(
            "submission reported {error}; order was reconciled and any remainder cancelled"
        )
        .into());
    }

    Ok(())
}
