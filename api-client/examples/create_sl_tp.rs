use api_client::tx::constants::{
    CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS, ORDER_TYPE_STOP_LOSS, ORDER_TYPE_STOP_LOSS_LIMIT,
    ORDER_TYPE_TAKE_PROFIT, ORDER_TYPE_TAKE_PROFIT_LIMIT, TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::LighterClient;
use std::env;
use std::time::{SystemTime, UNIX_EPOCH};

/// Trigger distances, as percentages of the entry price, so the relationship that makes a leg fire
/// only on the intended move holds at any price. The previous version hardcoded entry = trigger =
/// $5000 on an ETH market trading near $3000 with `is_ask 0` on all four legs: a reduce-only **buy**
/// can only shrink a *short*, and a stop-loss trigger already above the market is crossed on
/// arrival, so the venue executed the legs the moment they were created.
const TAKE_PROFIT_PCT: f64 = 5.0;
const STOP_LOSS_PCT: f64 = 2.5;

/// How far past its trigger each leg is willing to trade, as a percentage of the trigger. An exit is
/// a marketable order once it triggers, so its price is the worst price it will accept: a SELL is
/// priced below the trigger, a BUY above it.
const EXIT_SLIPPAGE_PCT: f64 = 0.1;

/// The perp market these legs are attached to (0 = ETH-USD perp), and the position size they close.
const MARKET_INDEX: i16 = 0;
const EXIT_SIZE_REAL: f64 = 0.1;

/// Which position the four exits belong to. One batch is one side: mixing a long's exits and a
/// short's exits would again submit legs whose triggers sit on the wrong side of the market.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Position {
    Long,
    Short,
}

impl Position {
    /// `SL_TP_SIDE=long|short`, default `long` — the case this example documents.
    fn from_env() -> Result<Self, String> {
        match env::var("SL_TP_SIDE") {
            Ok(value) if value.trim().eq_ignore_ascii_case("short") => Ok(Position::Short),
            Ok(value) if value.trim().is_empty() || value.trim().eq_ignore_ascii_case("long") => {
                Ok(Position::Long)
            }
            Ok(value) => Err(format!(
                "SL_TP_SIDE={value} is not a side: use `long` (default) or `short`"
            )),
            Err(_) => Ok(Position::Long),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Position::Long => "long",
            Position::Short => "short",
        }
    }

    /// The exits close the position, so they sit on the opposite side of it: SELL closes a long,
    /// BUY closes a short.
    fn exit_is_ask(self) -> bool {
        matches!(self, Position::Long)
    }

    /// The trigger distance for the take-profit and the stop-loss. Positive is above entry,
    /// negative below it — which is what decides the direction a leg can fire in.
    fn trigger_distances(self) -> (f64, f64) {
        match self {
            // Long: sell into a rally for the take-profit, sell a fall for the stop.
            Position::Long => (TAKE_PROFIT_PCT, -STOP_LOSS_PCT),
            // Short: buy back a fall for the take-profit, buy back a rally for the stop.
            Position::Short => (-TAKE_PROFIT_PCT, STOP_LOSS_PCT),
        }
    }
}

/// One trigger order, described before it is scaled into the venue's integer ticks.
struct Leg {
    order_type: u8,
    /// Trigger distance from entry, as a percentage: positive above, negative below.
    trigger_pct: f64,
}

/// The four trigger order types, in submit order, for one side. Take-profit and take-profit-limit
/// share a trigger, as do the two stop variants: with `reduce_only` set, whichever of a pair fires
/// first consumes the position and the other becomes a no-op.
fn legs(position: Position) -> [Leg; 4] {
    let (take_profit_pct, stop_loss_pct) = position.trigger_distances();
    [
        Leg {
            order_type: ORDER_TYPE_TAKE_PROFIT,
            trigger_pct: take_profit_pct,
        },
        Leg {
            order_type: ORDER_TYPE_STOP_LOSS,
            trigger_pct: stop_loss_pct,
        },
        Leg {
            order_type: ORDER_TYPE_TAKE_PROFIT_LIMIT,
            trigger_pct: take_profit_pct,
        },
        Leg {
            order_type: ORDER_TYPE_STOP_LOSS_LIMIT,
            trigger_pct: stop_loss_pct,
        },
    ]
}

fn scale_price(price_real: f64, price_decimals: i32) -> u32 {
    let scaled = (price_real * 10f64.powi(price_decimals)).round();
    scaled.clamp(1.0, f64::from(u32::MAX)) as u32
}

fn scale_size(size_real: f64, size_decimals: i32) -> i64 {
    ((size_real * 10f64.powi(size_decimals)).ceil() as i64).max(1)
}

/// Build the four legs from a real entry price. Pure: building them needs no key, no client and no
/// network, so the dry run validates exactly what the live path sends. Both paths call this one
/// function, so the numbers cannot drift apart.
fn build_orders(
    entry_price: f64,
    price_decimals: i32,
    size_decimals: i32,
    position: Position,
    client_order_index_base: i64,
    order_expiry: i64,
) -> [CreateOrderTx; 4] {
    let is_ask = position.exit_is_ask();
    // Away from the trigger on the executable side: a SELL accepts a lower price, a BUY a higher one.
    let slippage_pct = if is_ask {
        -EXIT_SLIPPAGE_PCT
    } else {
        EXIT_SLIPPAGE_PCT
    };
    let base_amount = scale_size(EXIT_SIZE_REAL, size_decimals);
    let leg = |leg: &Leg, offset: i64| {
        let trigger_real = entry_price * (1.0 + leg.trigger_pct / 100.0);
        let price_real = trigger_real * (1.0 + slippage_pct / 100.0);
        CreateOrderTx::new(
            MARKET_INDEX,
            client_order_index_base + offset,
            base_amount,
            scale_price(price_real, price_decimals),
            is_ask,
            leg.order_type,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, // required for trigger orders
            true,                              // reduce_only: an exit, never a new position
            scale_price(trigger_real, price_decimals),
            order_expiry,
        )
    };
    let legs = legs(position);
    [
        leg(&legs[0], 1),
        leg(&legs[1], 2),
        leg(&legs[2], 3),
        leg(&legs[3], 4),
    ]
}

/// The one-line check that a leg is coherent with the entry it is attached to: which side of entry
/// the trigger sits on, and therefore which move can fire it.
fn sanity_line(order_type: u8, trigger_real: f64, entry_price: f64, is_ask: bool) -> String {
    let distance_pct = (trigger_real - entry_price) / entry_price * 100.0;
    let side_of_entry = if distance_pct >= 0.0 {
        "above"
    } else {
        "below"
    };
    // A trigger below entry can only be reached by a fall, one above it only by a rally — that is
    // true regardless of which side the leg trades.
    let move_name = if distance_pct < 0.0 { "fall" } else { "rally" };
    let reduces = if is_ask {
        "reduce-only SELL can only shrink a long"
    } else {
        "reduce-only BUY can only shrink a short"
    };
    let kind = match order_type {
        ORDER_TYPE_STOP_LOSS | ORDER_TYPE_STOP_LOSS_LIMIT => "stop-loss",
        ORDER_TYPE_TAKE_PROFIT | ORDER_TYPE_TAKE_PROFIT_LIMIT => "take-profit",
        _ => "trigger",
    };
    format!(
        "{kind} trigger {:.1}% {side_of_entry} entry {entry_price:.2} — fires only on a {move_name}; {reduces}",
        distance_pct.abs()
    )
}

/// Print one leg: side, trigger, price, reduce-only flag and the coherence check.
fn print_leg(
    index: usize,
    tx: &CreateOrderTx,
    entry_price: f64,
    price_decimals: i32,
    size_decimals: i32,
) {
    let price_scale = 10f64.powi(price_decimals);
    let size_scale = 10f64.powi(size_decimals);
    let price_real = f64::from(tx.price) / price_scale;
    let trigger_real = f64::from(tx.trigger_price) / price_scale;
    let size_real = tx.base_amount as f64 / size_scale;
    let side = if tx.is_ask != 0 { "SELL" } else { "BUY" };
    println!(
        "\n  order {index}/4: {} (type {}) — side {side} (is_ask {}), trigger {} ticks = ${trigger_real:.2}, price {} ticks = ${price_real:.2}, reduce_only {}",
        order_type_name(tx.order_type),
        tx.order_type,
        tx.is_ask,
        tx.trigger_price,
        tx.price,
        tx.reduce_only
    );
    println!(
        "    client_order_index {} / order_expiry {} / time in force IOC (required for trigger orders)",
        tx.client_order_index, tx.order_expiry
    );
    println!(
        "    base_amount {} units = {size_real:.4} / notional at the limit ≈ ${:.2} (the leg prices at the trigger ±{EXIT_SLIPPAGE_PCT}%)",
        tx.base_amount,
        price_real * size_real
    );
    println!(
        "    sanity: {}",
        sanity_line(tx.order_type, trigger_real, entry_price, tx.is_ask != 0,)
    );
}

/// `DRY_RUN=1` prints the transactions this example would send and exits 0. The dry branch
/// reads no credential, builds no client and opens no socket.
fn dry_run_enabled() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

fn order_type_name(order_type: u8) -> &'static str {
    match order_type {
        ORDER_TYPE_TAKE_PROFIT => "TAKE_PROFIT",
        ORDER_TYPE_STOP_LOSS => "STOP_LOSS",
        ORDER_TYPE_TAKE_PROFIT_LIMIT => "TAKE_PROFIT_LIMIT",
        ORDER_TYPE_STOP_LOSS_LIMIT => "STOP_LOSS_LIMIT",
        _ => "UNKNOWN",
    }
}

/// The entry the legs hang off: the mid of the live top of the book, or the last trade when one
/// side is empty. `None` means there is nothing to anchor a trigger to, and the caller refuses
/// rather than resurrecting the hardcoded price this example used to send.
fn entry_from_book(
    best_bid: Option<f64>,
    best_ask: Option<f64>,
    last_trade_price: Option<f64>,
) -> Option<(f64, &'static str)> {
    match (best_bid, best_ask) {
        (Some(bid), Some(ask)) if bid > 0.0 && ask > 0.0 => {
            Some(((bid + ask) / 2.0, "live mid of the top of the book"))
        }
        _ => last_trade_price.filter(|price| *price > 0.0).map(|price| {
            (
                price,
                "orderBookDetails last_trade_price (a book side was empty)",
            )
        }),
    }
}

/// Fill the fields `send_tx` fills before signing, then print the offline pre-flight verdict.
/// `validate()` is pure, so this needs no key and no network. Returns the nonce it printed.
fn dry_preflight<T: TxInfo>(tx: &mut T) -> i64 {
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
    tx.set_expired_at(now_ms() + DEFAULT_EXPIRE_TIME_MS);
    println!(
        "    account {account_index} / api key {api_key_index} / nonce {nonce} (DRY_RUN_NONCE; the live path takes it from GET /api/v1/nextNonce) / expired_at {}",
        tx.expired_at()
    );
    match tx.validate() {
        Ok(()) => println!("    local pre-flight (the checks send_tx runs before signing): OK"),
        Err(err) => println!(
            "    local pre-flight (the checks send_tx runs before signing): REJECTED — {err}"
        ),
    }
    nonce
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", "═".repeat(80));
    println!("🚀 CREATE STOP LOSS & TAKE PROFIT ORDERS EXAMPLE");
    println!("{}", "═".repeat(80));
    println!();

    // Load .env file manually
    let current_dir = std::env::current_dir().unwrap_or_default();
    let mut env_file = current_dir.join(".env");
    if !env_file.exists() {
        env_file = current_dir
            .parent()
            .map(|p| p.join(".env"))
            .unwrap_or_else(|| current_dir.join(".env"));
    }
    if !env_file.exists() {
        env_file = current_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join(".env"))
            .unwrap_or_else(|| current_dir.join(".env"));
    }

    if env_file.exists() {
        if let Ok(content) = std::fs::read_to_string(&env_file) {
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
                    if !key.is_empty() && !value.is_empty() {
                        std::env::set_var(key, value);
                    }
                }
            }
        }
    }

    // Non-secret input, read before the dry branch so both paths build the same side.
    let position = Position::from_env()?;
    println!(
        "Exits for a {} position of {EXIT_SIZE_REAL} units on market {MARKET_INDEX} (SL_TP_SIDE={}, default long)",
        position.name(),
        position.name()
    );

    // Dry run: build, validate and print all four transactions, then exit 0 — before the gate
    // and before any credential is read. The txs come from the same `build_orders` the live path
    // uses, so this validates the real order set, not a description of it.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path reads the entry from the mid of GET /api/v1/orderBook (the
        // top of the book) and the decimals from GET /api/v1/orderBookDetails?market_id=0.
        let price_decimals: i32 = 2;
        let size_decimals: i32 = 4;
        let entry_price = 3000.0_f64;
        let base = now_ms();
        let expiry = base + 3_600_000;
        println!(
            "DRY RUN — these are the exact four transactions that would be sent, nothing more."
        );
        println!(
            "  entry ${entry_price:.2} (placeholder: the live run takes the mid of the live book, so the triggers move with the market)"
        );
        println!(
            "  every leg is reduce-only (reduce_only 1), IOC, order_expiry now+1h; take-profit triggers sit {TAKE_PROFIT_PCT}% above entry and stop-loss triggers {STOP_LOSS_PCT}% below it for a long (mirrored for a short)"
        );
        println!("  price_decimals {price_decimals}, size_decimals {size_decimals} (placeholders)");
        for (index, mut tx) in build_orders(
            entry_price,
            price_decimals,
            size_decimals,
            position,
            base,
            expiry,
        )
        .into_iter()
        .enumerate()
        {
            print_leg(index + 1, &tx, entry_price, price_decimals, size_decimals);
            dry_preflight(&mut tx);
            println!("    would POST /api/v1/sendTx (tx 14, L2 create order)");
        }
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
            "refusing to run: this example places live stop-loss and take-profit orders. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints them without sending)."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let mut api_key = env::var("API_PRIVATE_KEY")?;

    // Clean private key
    api_key = api_key.trim().to_string();
    api_key = api_key
        .replace(" ", "")
        .replace("\n", "")
        .replace("\r", "")
        .replace("\t", "");
    if api_key.starts_with("0x") || api_key.starts_with("0X") {
        api_key = api_key[2..].to_string();
    }
    let hex_only: String = api_key
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(80)
        .collect();

    println!("📋 Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(
        base_url.clone(),
        &hex_only,
        account_index,
        api_key_index,
        chain_id,
    )?;

    // The entry the triggers are percentages of, and the decimals the venue wants its ticks in.
    let details = client.get_order_book_details(MARKET_INDEX as u32).await?;
    let book = client.get_order_book(MARKET_INDEX as u32).await?;
    let price_decimals = details.price_decimals.unwrap_or(2) as i32;
    let size_decimals = details.size_decimals.unwrap_or(4) as i32;
    let best_bid = book
        .bids
        .first()
        .and_then(|level| level.price.trim().parse::<f64>().ok());
    let best_ask = book
        .asks
        .first()
        .and_then(|level| level.price.trim().parse::<f64>().ok());
    let (entry_price, entry_source) =
        entry_from_book(best_bid, best_ask, details.last_trade_price).ok_or(
            "no entry price: the book had no usable bid/ask and orderBookDetails carried no last trade",
        )?;

    println!("📈 Entry:");
    println!("  Source: {entry_source}");
    println!("  Entry Price: {entry_price:.4}");
    println!("  Size Decimals: {size_decimals}, Price Decimals: {price_decimals}");
    println!(
        "  The four legs below are reduce-only exits for a {} position: they can only shrink it, never open one.",
        position.name()
    );

    let client_order_index_base = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    // Trigger orders (stop-loss / take-profit, with or without a limit price)
    // require a non-zero `order_expiry` as well as a trigger price.
    let order_expiry = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64 + 3_600_000;

    let orders = build_orders(
        entry_price,
        price_decimals,
        size_decimals,
        position,
        client_order_index_base,
        order_expiry,
    );
    // The same function the dry run printed, printed again here: what is sent is what was shown.
    for (index, tx) in orders.iter().enumerate() {
        print_leg(index + 1, tx, entry_price, price_decimals, size_decimals);
    }
    println!();

    for (index, tx) in orders.into_iter().enumerate() {
        let label = format!("{} ({} of 4)", order_type_name(tx.order_type), index + 1);
        println!("📝 Creating {label} order...");
        match client.create_order(tx).await {
            Ok(response) => {
                let code = response["code"].as_i64().unwrap_or_default();
                if code == 200 {
                    println!("✅ {label} order created successfully!");
                } else {
                    println!("⚠️  {label} order returned code: {}", code);
                    if let Some(msg) = response["message"].as_str() {
                        println!("  Message: {}", msg);
                    }
                }
            }
            Err(e) => println!("❌ Error creating {label} order: {}", e),
        }
        println!();
    }

    Ok(())
}
