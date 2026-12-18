use api_client::tx::constants::{CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::{websocket::WsMessage, LighterClient, Order, OrderBook, WebSocketClient};
use rand::{thread_rng, RngCore};
use std::collections::HashSet;
use std::env;
use std::error::Error;
use std::fs;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const ORDER_COUNT: u32 = 10;
const DEFAULT_WATCH_SECONDS: u64 = 2;
const TARGET_CANCEL_CYCLES: [u32; 5] = [1, 3, 6, 8, 10];

/// The price/size derivation, in scalars only. The live path feeds it `orderBookDetails`, the top
/// of the book and the account balance; the dry run feeds it documented placeholders. One copy of
/// the arithmetic, so a dry run cannot describe a different order from the one that is sent.
struct Quote {
    /// Size actually sent, in size ticks: the request after the min_base and min_quote floors.
    base_amount: i64,
    /// The request in size ticks, before either floor.
    requested_base_amount: i64,
    /// Smallest size in size ticks whose notional at `limit_price` clears `min_quote_amount`.
    min_quote_floor_base: i64,
    floor_applied: bool,
    best_bid: i64,
    limit_price: i64,
    /// This example's own notional cap: 85% of the available balance.
    target_notional: f64,
    /// `base_amount * limit_price` in quote units: the notional actually sent.
    notional: f64,
    min_quote_amount: f64,
    /// `Some` when even the floored size misses the venue's minimum or breaches this example's own
    /// cap. The parameters are then unsatisfiable and nothing may be sent.
    reject: Option<String>,
}

/// Raise `base_amount` until its notional at `price_real` clears `min_quote_amount`.
///
/// The venue enforces two floors on a perps order, not one: `min_base_amount` *and* a
/// `min_quote_amount` ($10). A size cap alone leaves the second unenforced — 0.0002 BTC at $40k is
/// $8.00 and comes back `[21706] invalid order base or quote amount`. The analytic floor is
/// `ceil(min_quote / price)` in size ticks; the loop above it covers floating point landing a tick
/// short and is bounded, so no input can spin it.
fn raise_to_quote_floor(
    mut base_amount: i64,
    size_scale: i64,
    price_real: f64,
    min_quote_amount: f64,
) -> i64 {
    if min_quote_amount <= 0.0 || price_real <= 0.0 || size_scale <= 0 {
        return base_amount;
    }
    let analytic_floor = (min_quote_amount / price_real * size_scale as f64).ceil() as i64;
    base_amount = base_amount.max(analytic_floor);
    for _ in 0..4 {
        if (base_amount as f64 / size_scale as f64) * price_real >= min_quote_amount {
            break;
        }
        base_amount += 1;
    }
    base_amount
}

#[allow(clippy::too_many_arguments)]
fn derive_quote(
    requested_size: f64,
    size_decimals: u32,
    price_decimals: u32,
    min_base_amount: &str,
    min_quote_amount: &str,
    best_bid_price: Option<&str>,
    last_trade_price: Option<f64>,
    available_balance: &str,
) -> Quote {
    let size_scale = 10_i64.saturating_pow(size_decimals);
    let price_scale = 10_i64.saturating_pow(price_decimals) as f64;
    let requested_base_amount = (requested_size * size_scale as f64).ceil() as i64;
    let min_base_amount = min_base_amount.parse::<f64>().unwrap_or(0.0);
    let min_base_amount_scaled = ((min_base_amount * size_scale as f64).ceil() as i64).max(1);
    let base_before_quote_floor = requested_base_amount.max(min_base_amount_scaled);
    let best_bid = best_bid_price
        .map(|price| parse_fixed(Some(price), price_decimals))
        .unwrap_or_else(|| {
            ((last_trade_price.unwrap_or(1.0) * 0.999) * price_scale).round() as i64
        });
    let min_quote_amount = min_quote_amount.parse::<f64>().unwrap_or(0.0);
    let available_balance_real = available_balance.parse::<f64>().unwrap_or(0.0);
    let target_notional = (available_balance_real * 0.85).max(min_quote_amount * 1.05);
    // The margin cap keeps the resting bid affordable at the size asked for; the quote floor below
    // is then checked against this same cap, so a floor that would not fit is reported instead of
    // silently sized past the balance.
    let margin_price_cap =
        ((target_notional / (base_before_quote_floor as f64 / size_scale as f64)) * price_scale)
            .floor() as i64;
    let limit_price = best_bid.saturating_sub(1).min(margin_price_cap.max(1));
    let price_real = limit_price as f64 / price_scale;
    // The floor is priced off the limit price actually sent, never the best bid: a bid one tick
    // under the market is worth less per unit, and the venue compares the notional that lands.
    let min_quote_floor_base = raise_to_quote_floor(0, size_scale, price_real, min_quote_amount);
    let floor_applied = min_quote_floor_base > base_before_quote_floor;
    let base_amount = base_before_quote_floor.max(min_quote_floor_base);
    let base_real = base_amount as f64 / size_scale as f64;
    let notional = base_real * price_real;
    let mut reject = None;
    if min_quote_amount > 0.0 {
        if notional < min_quote_amount {
            reject = Some(format!(
                "{base_amount} units at ${price_real:.2} is ${notional:.2}, under min_quote_amount ${min_quote_amount:.2}"
            ));
        } else if floor_applied && notional > target_notional {
            reject = Some(format!(
                "the min_quote floor needs {base_real:.5} base = ${notional:.2} at ${price_real:.2}, over this example's ${target_notional:.2} notional cap (0.85 x available balance): the size and the balance are unsatisfiable together — raise the balance, or trade a market where min_quote_amount buys less"
            ));
        }
    }
    Quote {
        base_amount,
        requested_base_amount,
        min_quote_floor_base,
        floor_applied,
        best_bid,
        limit_price,
        target_notional,
        notional,
        min_quote_amount,
        reject,
    }
}

/// Print both floors and the notional actually sent. Both branches call this, so the dry run shows
/// the numbers the live path sends rather than a description of them.
fn print_quote_floor(quote: &Quote, size_decimals: u32, price_decimals: u32) {
    let size_scale = 10_i64.saturating_pow(size_decimals) as f64;
    let price_scale = 10_i64.saturating_pow(price_decimals) as f64;
    let price_real = quote.limit_price as f64 / price_scale;
    let base_real = quote.base_amount as f64 / size_scale;
    println!(
        "  min_quote floor: ${:.2} at ${price_real:.1} needs {:.5} base = {} units (ceil to size_decimals); requested {:.5} = {} units",
        quote.min_quote_amount,
        quote.min_quote_floor_base as f64 / size_scale,
        quote.min_quote_floor_base,
        quote.requested_base_amount as f64 / size_scale,
        quote.requested_base_amount
    );
    if quote.floor_applied {
        println!(
            "  floor binds: raising {} -> {} units ({base_real:.5}) so the order is not refused [21706]",
            quote.requested_base_amount, quote.base_amount
        );
    }
    println!(
        "  notional sent: {base_real:.5} x ${price_real:.1} = ${:.2} vs min_quote ${:.2}; this example's cap is ${:.2} (0.85 x available balance)",
        quote.notional, quote.min_quote_amount, quote.target_notional
    );
}

/// `DRY_RUN=1` prints the order this example would send and exits 0. The dry branch reads no
/// credential, builds no client and opens no socket.
fn dry_run_enabled() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// Fill the fields `send_tx` fills before signing, then print the offline pre-flight verdict.
/// `validate()` is pure, so this needs no key and no network.
fn dry_preflight<T: TxInfo>(tx: &mut T) {
    let account_index = env::var("ACCOUNT_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let api_key_index = env::var("API_KEY_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let nonce = env::var("DRY_RUN_NONCE")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    tx.set_identity(account_index, api_key_index);
    tx.set_nonce(nonce);
    tx.set_expired_at(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
            + DEFAULT_EXPIRE_TIME_MS,
    );
    println!(
        "  account {account_index} / api key {api_key_index} / nonce {nonce} (DRY_RUN_NONCE; the live path takes it from GET /api/v1/nextNonce) / expired_at {}",
        tx.expired_at()
    );
    match tx.validate() {
        Ok(()) => println!("  local pre-flight (the checks send_tx runs before signing): OK"),
        Err(err) => println!(
            "  local pre-flight (the checks send_tx runs before signing): REJECTED — {err}"
        ),
    }
}

fn parse_i64_like(value: Option<&str>) -> i64 {
    let raw = value.unwrap_or("0").trim();
    raw.parse::<i64>()
        .or_else(|_| raw.parse::<f64>().map(|parsed| parsed.round() as i64))
        .unwrap_or(0)
}

fn parse_fixed(value: Option<&str>, decimals: u32) -> i64 {
    let raw = value.unwrap_or("0").trim();
    let factor = 10_i64.saturating_pow(decimals);
    raw.parse::<f64>()
        .map(|parsed| (parsed * factor as f64).round() as i64)
        .unwrap_or_else(|_| parse_i64_like(Some(raw)))
}

fn load_env_file() {
    let current_dir = std::env::current_dir().unwrap_or_default();
    let mut candidates = vec![current_dir.join(".env")];

    if let Some(parent) = current_dir.parent() {
        candidates.push(parent.join(".env"));
        if let Some(grandparent) = parent.parent() {
            candidates.push(grandparent.join(".env"));
        }
    }

    for env_file in candidates {
        if !env_file.exists() {
            continue;
        }

        if let Ok(content) = fs::read_to_string(&env_file) {
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with("--") {
                    continue;
                }

                if let Some(equal_pos) = line.find('=') {
                    let key = line[..equal_pos].trim();
                    let mut value = line[equal_pos + 1..].trim();
                    value = value.trim_matches('"').trim_matches('\'');

                    if value.starts_with("0x") || value.starts_with("0X") {
                        value = &value[2..];
                    }

                    if !key.is_empty() && !value.is_empty() && std::env::var_os(key).is_none() {
                        std::env::set_var(key, value);
                    }
                }
            }
        }

        break;
    }
}

fn find_btc_market(order_books: &[OrderBook]) -> Option<&OrderBook> {
    order_books
        .iter()
        .find(|book| {
            book.symbol
                .as_deref()
                .map(|symbol| symbol.to_uppercase().starts_with("BTC"))
                .unwrap_or(false)
        })
        .or_else(|| {
            order_books.iter().find(|book| {
                book.symbol
                    .as_deref()
                    .map(|symbol| symbol.to_uppercase().contains("BTC"))
                    .unwrap_or(false)
            })
        })
}

fn print_order(order: &Order) {
    match serde_json::to_string_pretty(order) {
        Ok(text) => println!("{}", text),
        Err(_) => println!(
            "order_index={} status={:?}",
            order.order_index, order.status
        ),
    }
}

fn stable_order_id(order: &Order) -> String {
    order.order_index.to_string()
}

fn order_id_matches(order: &Order, target_order_id: &str) -> bool {
    stable_order_id(order) == target_order_id || order.order_index.to_string() == target_order_id
}

fn order_summary(order: &Order) -> String {
    format!(
        "order_id={} order_index={} client_order_index={:?} status={:?} market_index={} base_amount={} price={} is_ask={} reduce_only={} order_type={:?} time_in_force={:?}",
        stable_order_id(order),
        order.order_index,
        order.client_order_index,
        order.status,
        order.market_index,
        order.base_amount,
        order.price,
        order.is_ask,
        order.reduce_only,
        order.order_type,
        order.time_in_force,
    )
}

fn random_client_order_id(existing: &mut HashSet<u64>) -> (u64, String) {
    let mut rng = thread_rng();

    loop {
        let value = rng.next_u64() & ((1u64 << 40) - 1);
        if value == 0 || !existing.insert(value) {
            continue;
        }

        return (value, format!("{:010x}", value));
    }
}

fn parse_watch_seconds() -> u64 {
    env::var("WATCH_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(DEFAULT_WATCH_SECONDS)
}

async fn watch_order_updates(
    rx: &mut mpsc::UnboundedReceiver<WsMessage>,
    duration: Duration,
    label: &str,
    market_index: u32,
    tracked_client_order_index: u64,
    tracked_order_id: Option<&str>,
) -> Result<(Option<String>, Option<String>), Box<dyn Error>> {
    let deadline = Instant::now() + duration;
    let mut resolved_order_id = tracked_order_id.map(|value| value.to_string());
    let mut tracked_status: Option<String> = None;

    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
            Ok(Some(message)) => match message {
                WsMessage::Connected(data) => {
                    println!("[{label}] connected session_id={:?}", data.session_id);
                }
                WsMessage::AccountAllOrders(data) => {
                    let total_orders = data
                        .orders
                        .values()
                        .map(|orders| orders.len())
                        .sum::<usize>();
                    println!(
                        "[{label}] account_all_orders account={} groups={} total_orders={} nonce={}",
                        data.account,
                        data.orders.len(),
                        total_orders,
                        data.nonce,
                    );

                    let matched_order =
                        data.orders
                            .values()
                            .flat_map(|orders| orders.iter())
                            .find(|order| {
                                order.market_index == market_index
                                    && (resolved_order_id
                                        .as_deref()
                                        .map(|target_order_id| {
                                            order_id_matches(order, target_order_id)
                                        })
                                        .unwrap_or(false)
                                        || order.client_order_index
                                            == Some(tracked_client_order_index))
                            });

                    if let Some(order) = matched_order {
                        resolved_order_id = Some(stable_order_id(order));
                        tracked_status = order.status.clone();
                        println!("[{label}] tracked order => {}", order_summary(order));
                    } else {
                        println!("[{label}] tracked order not yet visible in websocket payload",);
                    }
                }
                WsMessage::OrderBook(data) => {
                    if data.market_id as u32 == market_index {
                        let order_book = serde_json::to_value(&data.order_book).unwrap_or_default();
                        let best_bid = order_book
                            .get("bids")
                            .and_then(|levels| levels.as_array())
                            .and_then(|levels| levels.first())
                            .and_then(|level| level.get("price"))
                            .and_then(|price| price.as_str())
                            .map(|price| price.to_string());
                        let best_ask = order_book
                            .get("asks")
                            .and_then(|levels| levels.as_array())
                            .and_then(|levels| levels.first())
                            .and_then(|level| level.get("price"))
                            .and_then(|price| price.as_str())
                            .map(|price| price.to_string());
                        let nonce = order_book
                            .get("nonce")
                            .and_then(|value| value.as_i64())
                            .unwrap_or_default();
                        let begin_nonce = order_book
                            .get("begin_nonce")
                            .and_then(|value| value.as_i64())
                            .unwrap_or_default();
                        println!(
                            "[{label}] order_book market={} best_bid={:?} best_ask={:?} nonce={} begin_nonce={}",
                            data.market_id,
                            best_bid,
                            best_ask,
                            nonce,
                            begin_nonce,
                        );
                    }
                }
                WsMessage::Account(data) => {
                    println!(
                        "[{label}] account_all account_id={} raw_keys={}",
                        data.account_id,
                        data.extra.len()
                    );
                }
                WsMessage::AccountAssets(data) => {
                    println!(
                        "[{label}] account_all_assets account_id={} asset_count={}",
                        data.account_id,
                        data.assets.len(),
                    );
                }
                WsMessage::Ping => {
                    println!("[{label}] ping");
                }
                WsMessage::Reconnecting(attempt) => {
                    println!("[{label}] reconnecting (attempt {attempt})");
                }
                WsMessage::Unknown(raw) => {
                    println!("[{label}] unknown websocket message:");
                    println!("{}", serde_json::to_string_pretty(&raw)?);
                }
                WsMessage::Error(err) => {
                    println!("[{label}] websocket error: {}", err);
                }
                other => println!("[{label}] websocket: {other:?}"),
            },
            Ok(None) => break,
            Err(_) => {}
        }
    }

    Ok((resolved_order_id, tracked_status))
}

async fn find_order_state_by_client_order_index(
    client: &LighterClient,
    account_index: i64,
    market_index: u32,
    client_order_index: u64,
) -> Result<Option<Order>, Box<dyn Error>> {
    let active_orders = client
        .get_account_active_orders(account_index, Some(market_index), Some(100), None)
        .await?;
    if let Some(order) = active_orders
        .items
        .into_iter()
        .find(|order| order.client_order_index == Some(client_order_index))
    {
        return Ok(Some(order));
    }

    let inactive_orders = client
        .get_account_inactive_orders(account_index, Some(market_index), Some(100), None)
        .await?;
    if let Some(order) = inactive_orders
        .items
        .into_iter()
        .find(|order| order.client_order_index == Some(client_order_index))
    {
        return Ok(Some(order));
    }

    Ok(None)
}

async fn find_order_state_by_order_id(
    client: &LighterClient,
    account_index: i64,
    market_index: u32,
    target_order_id: &str,
) -> Result<Option<Order>, Box<dyn Error>> {
    let active_orders = client
        .get_account_active_orders(account_index, Some(market_index), Some(100), None)
        .await?;
    if let Some(order) = active_orders
        .items
        .into_iter()
        .find(|order| order_id_matches(order, target_order_id))
    {
        return Ok(Some(order));
    }

    let inactive_orders = client
        .get_account_inactive_orders(account_index, Some(market_index), Some(100), None)
        .await?;
    if let Some(order) = inactive_orders
        .items
        .into_iter()
        .find(|order| order_id_matches(order, target_order_id))
    {
        return Ok(Some(order));
    }

    Ok(None)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    println!("{}", "═".repeat(80));
    println!("BTC RAPID 10 LIMIT CYCLE");
    println!("{}", "═".repeat(80));
    println!();

    load_env_file();
    dotenv::dotenv().ok();

    // Non-secret inputs, read before the dry branch so both paths use the same values.
    let watch_seconds = parse_watch_seconds();
    let requested_size = env::var("RAPID_BTC_ORDER_SIZE")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0002_f64);
    let keep_remaining_open_orders = env::var("RAPID_KEEP_REMAINING_OPEN_ORDERS")
        .ok()
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    // Dry run: the market, the minimums and the top of the book are the only live inputs. Nothing
    // can be fetched offline, so documented placeholders stand in, the derivation runs for real and
    // the resulting order — the same one every cycle sends — is printed and validated.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path resolves the market from GET /api/v1/orderBooks (BTC symbol)
        // or BTC_MARKET_INDEX, then reads decimals/minimums from GET /api/v1/orderBookDetails, the
        // top of the book from GET /api/v1/orderBook and the balance from GET /api/v1/account.
        let market_index: u32 = env::var("BTC_MARKET_INDEX")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1);
        let size_decimals: u32 = 5;
        let price_decimals: u32 = 1;
        let quote = derive_quote(
            requested_size,
            size_decimals,
            price_decimals,
            "0.00020",
            "10.0",
            Some("60000.0"),
            None,
            "1000.0",
        );
        let price_scale = 10_i64.saturating_pow(price_decimals) as f64;
        let size_scale = 10_i64.saturating_pow(size_decimals);
        let limit_price_real = quote.limit_price as f64 / price_scale;
        let base_real = quote.base_amount as f64 / size_scale as f64;
        let order_expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as i64)
            .unwrap_or(0)
            + 3_600_000;
        println!("DRY RUN — this is the order every one of the {ORDER_COUNT} cycles would send, nothing more.");
        println!("  market {market_index} (BTC-USD placeholder; live run resolves it from GET /api/v1/orderBooks)");
        println!("  requested size {requested_size:.4} (RAPID_BTC_ORDER_SIZE) -> base_amount {} units = {base_real:.5} (size_decimals {size_decimals} placeholder, min_base 0.00020)", quote.base_amount);
        println!("  best bid {} ticks = ${:.1} (placeholder) -> limit price {} ticks = ${limit_price_real:.1} (1 tick under, margin-capped), target notional ${:.2}", quote.best_bid, quote.best_bid as f64 / price_scale, quote.limit_price, quote.target_notional);
        print_quote_floor(&quote, size_decimals, price_decimals);
        // Evidence, not a second order: the same function at the $40000 price the dry-run audit
        // used, where the requested 0.0002 BTC is only $8.00 — under the $10 floor. The floor has
        // to bite here, or it is not covering the case it was added for.
        let low = derive_quote(
            requested_size,
            size_decimals,
            price_decimals,
            "0.00020",
            "10.0",
            Some("40000.0"),
            None,
            "1000.0",
        );
        println!(
            "  floor check at $40000.0 (the audit's price, not an order): requested {} -> {} units, floor {} units, notional ${:.2}{}",
            low.requested_base_amount,
            low.base_amount,
            low.min_quote_floor_base,
            low.notional,
            match low.reject.as_deref() {
                Some(reason) => format!(" — REFUSED: {reason}"),
                None => String::new(),
            }
        );
        if let Some(reason) = quote.reject.as_deref() {
            println!("  REFUSED: {reason}");
            println!("\nDRY RUN aborted — the parameters are unsatisfiable, so nothing was signed or sent.");
            return Err(reason.to_string().into());
        }
        println!("  side BUY (is_ask 0) / order type LIMIT (0) / time in force GTT (1) / reduce_only 0 / trigger_price 0 / order_expiry {order_expiry}");
        println!("  client_order_index: a fresh random value per cycle (random_client_order_id), not the timestamp");
        println!("  cycles cancelled after fill-watch: {TARGET_CANCEL_CYCLES:?} of {ORDER_COUNT}; watch window {watch_seconds}s per order; keep remaining open: {keep_remaining_open_orders}");
        let mut order = CreateOrderTx::new(
            market_index as i16,
            1, // PLACEHOLDER client_order_index: the live path draws a random id per cycle
            quote.base_amount,
            quote.limit_price as u32,
            false,
            0,
            1,
            false,
            0,
            order_expiry,
        );
        dry_preflight(&mut order);
        println!("  would POST /api/v1/sendTx (tx 14, L2 create order), {ORDER_COUNT} times, watching the websocket between submits");
        println!("  then cancel the cycles in {TARGET_CANCEL_CYCLES:?} and sweep any remaining order by order_id");
        println!("\nDRY RUN complete — nothing was signed or sent.");
        return Ok(());
    }

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example places and cancels live BTC limit orders. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints it without sending)."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    println!("Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!("  Order Count: {}", ORDER_COUNT);
    println!("  Watch Seconds per Order: {}", watch_seconds);
    println!(
        "  Keep Remaining Open Orders: {}",
        keep_remaining_open_orders
    );
    println!("  Requested Side: long / buy");
    println!("  Requested Size: {:.4}", requested_size);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(
        base_url.clone(),
        &api_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    client.check_api_key().await?;
    let account = client.get_my_account().await?;

    let order_books = client.get_order_books().await?;
    let market_override = env::var("BTC_MARKET_INDEX")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());

    let selected_book = if let Some(market_index) = market_override {
        order_books
            .iter()
            .find(|book| book.market_index == market_index)
            .ok_or_else(|| format!("market {} not found in order book list", market_index))?
    } else {
        find_btc_market(&order_books).ok_or_else(|| {
            let preview = order_books
                .iter()
                .take(15)
                .map(|book| format!("{}:{:?}", book.market_index, book.symbol))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "could not find a BTC market in the order book list; preview: {}",
                preview
            )
        })?
    };

    let market_index = selected_book.market_index;
    let details = client.get_order_book_details(market_index).await?;
    let book = client.get_order_book(market_index).await?;
    let size_decimals = details.size_decimals.unwrap_or(4) as u32;
    let price_decimals = details.price_decimals.unwrap_or(2) as u32;
    let quote = derive_quote(
        requested_size,
        size_decimals,
        price_decimals,
        details.min_base_amount.as_deref().unwrap_or("0"),
        details.min_quote_amount.as_deref().unwrap_or("0"),
        book.bids.first().map(|level| level.price.as_str()),
        details.last_trade_price,
        account.available_balance.as_deref().unwrap_or("0"),
    );
    let base_amount = quote.base_amount;
    let best_bid = quote.best_bid;
    let limit_price = quote.limit_price;
    let target_notional = quote.target_notional;

    println!("Selected market:");
    println!("  Symbol: {:?}", selected_book.symbol);
    println!("  Market Index: {}", market_index);
    println!("  Details Symbol: {:?}", details.symbol);
    println!("  Size Decimals: {}", size_decimals);
    println!("  Price Decimals: {}", price_decimals);
    println!("  Min Base Amount: {:?}", details.min_base_amount);
    println!("  Min Quote Amount: {:?}", details.min_quote_amount);
    println!("  Available Balance: {:?}", account.available_balance);
    println!("  Best Bid: {}", best_bid);
    println!("  Margin-Capped Limit Price: {}", limit_price);
    println!("  Base Amount (smallest units): {}", base_amount);
    println!("  Target Notional: {:.8}", target_notional);
    print_quote_floor(&quote, size_decimals, price_decimals);
    if let Some(reason) = quote.reject.as_deref() {
        eprintln!("refusing to submit: {reason}");
        return Err(reason.to_string().into());
    }
    println!();

    let startup_delay = if watch_seconds <= 2 {
        Duration::from_millis(250)
    } else {
        Duration::from_millis(500)
    };
    println!(
        "Tracking cadence: websocket watch window={} seconds",
        watch_seconds
    );
    println!();

    let auth_token = client.create_auth_token(3600)?;
    let ws_url = base_url
        .replace("http://", "ws://")
        .replace("https://", "wss://")
        + "/stream";
    let ws_client = WebSocketClient::new(ws_url, Some(auth_token));
    let mut ws_rx = ws_client.connect().await?;
    ws_client
        .subscribe_account_all_orders(account_index)
        .await?;

    let mut generated_client_order_ids = HashSet::new();
    let mut canceled_order_ids: HashSet<String> = HashSet::new();

    for cycle in 0..ORDER_COUNT {
        let (client_order_index, client_order_hex) =
            random_client_order_id(&mut generated_client_order_ids);
        let should_cancel = TARGET_CANCEL_CYCLES.contains(&(cycle + 1));
        println!("{}", "-".repeat(80));
        println!("ORDER {}/{}", cycle + 1, ORDER_COUNT);
        println!("  Client Order ID: 0x{}", client_order_hex);
        println!("  Base Amount: {}", base_amount);
        println!("  Limit Price: {}", limit_price);
        println!("  Hold Time: {} seconds", watch_seconds);
        println!();

        // Good-till-time orders need a non-zero `order_expiry` (0 is only valid
        // for immediate-or-cancel).
        let order_expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as i64
            + 3_600_000;

        let order = CreateOrderTx::new(
            market_index as i16,       // market_index
            client_order_index as i64, // client_order_index
            base_amount,               // base_amount
            limit_price as u32,        // price
            false,                     // is_ask
            0,                         // order_type
            1,                         // time_in_force
            false,                     // reduce_only
            0,                         // trigger_price
            order_expiry,              // order_expiry
        );

        let create_response = client.create_order(order).await?;
        println!("Create response:");
        println!("{}", serde_json::to_string_pretty(&create_response)?);

        let create_code = create_response["code"].as_i64().unwrap_or_default();
        if create_code != 200 {
            println!("Order {} was not accepted; moving on.", cycle + 1);
            println!();
            continue;
        }

        tokio::time::sleep(startup_delay).await;

        let (mut tracked_order_id, mut tracked_status) = watch_order_updates(
            &mut ws_rx,
            Duration::from_secs(watch_seconds),
            "pre-cancel",
            market_index,
            client_order_index,
            None,
        )
        .await?;

        if tracked_order_id.is_none() {
            let fallback_state = find_order_state_by_client_order_index(
                &client,
                account_index,
                market_index,
                client_order_index,
            )
            .await?;
            if let Some(ref order) = fallback_state {
                tracked_order_id = Some(stable_order_id(order));
                tracked_status = order.status.clone();
                println!("[pre-cancel] REST fallback => {}", order_summary(order));
            }
        }

        let resolved_order_id = match tracked_order_id {
            Some(order_id) => order_id,
            None => {
                println!(
                    "Could not resolve order_id for client order 0x{}; skipping this cycle.",
                    client_order_hex
                );
                println!();
                continue;
            }
        };

        if let Some(status) = tracked_status.clone() {
            println!("Tracked websocket status: {}", status);
        }

        if should_cancel {
            let order_index_to_cancel = resolved_order_id.parse::<i64>().map_err(|err| {
                format!(
                    "failed to parse order_id {} into order_index: {}",
                    resolved_order_id, err
                )
            })?;

            println!(
                "Canceling selected order by order_id {}...",
                resolved_order_id
            );
            let cancel_response = client
                .cancel_order(market_index as i16, order_index_to_cancel)
                .await?;
            println!("Cancel response:");
            println!("{}", serde_json::to_string_pretty(&cancel_response)?);

            let (post_cancel_order_id, post_cancel_status) = watch_order_updates(
                &mut ws_rx,
                Duration::from_secs(watch_seconds),
                "post-cancel",
                market_index,
                client_order_index,
                Some(resolved_order_id.as_str()),
            )
            .await?;

            if post_cancel_order_id.is_none() {
                let after_cancel = find_order_state_by_order_id(
                    &client,
                    account_index,
                    market_index,
                    &resolved_order_id,
                )
                .await?;
                println!("Post-cancel status:");
                match after_cancel {
                    Some(ref order) => {
                        println!(
                            "  status={:?} order_id={}",
                            order.status,
                            stable_order_id(order)
                        );
                        print_order(order);
                    }
                    None => {
                        println!("  status=not-found");
                    }
                }
            } else if let Some(status) = post_cancel_status {
                println!("Post-cancel websocket status: {}", status);
            }

            canceled_order_ids.insert(resolved_order_id);
        } else {
            println!(
                "Leaving order {} open for websocket-only status tracking.",
                cycle + 1
            );
        }

        println!();
    }

    if keep_remaining_open_orders {
        println!("Leaving remaining open orders on the book for inspection.");
    } else {
        println!("Cleaning up any remaining open orders by order_id...");
        let active_orders = client
            .get_account_active_orders(account_index, Some(market_index), Some(100), None)
            .await?;
        for order in active_orders.items {
            let order_id = stable_order_id(&order);
            if canceled_order_ids.contains(&order_id) {
                continue;
            }

            let order_index = match order_id.parse::<i64>() {
                Ok(value) => value,
                Err(_) => order.order_index,
            };
            let cancel_response = client
                .cancel_order(market_index as i16, order_index)
                .await?;
            println!(
                "Cleanup canceled order_id={}: {}",
                order_id, cancel_response
            );
            canceled_order_ids.insert(order_id);
        }
    }

    println!("{}", "═".repeat(80));
    println!(
        "Completed rapid BTC cycle. Final live order count for market {}:",
        market_index
    );
    let final_active_orders = client
        .get_account_active_orders(account_index, Some(market_index), Some(100), None)
        .await?;
    println!("  active_orders={}", final_active_orders.items.len());
    for order in &final_active_orders.items {
        println!("  stayed order => {}", order_summary(order));
    }
    println!("  available_balance={:?}", account.available_balance);
    println!("{}", "═".repeat(80));

    Ok(())
}
