use api_client::tx::constants::{
    CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME,
    TX_TYPE_L2_CREATE_ORDER,
};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::{LighterClient, SignerClient};
use std::env;
use std::error::Error;

/// The size/price derivation in scalars only: the live path feeds it the book and
/// `orderBookDetails` values, the dry run feeds it documented placeholders. One copy of the
/// arithmetic, so a dry run cannot describe a different order from the one that is sent.
struct BatchParams {
    order_base_amount: i64,
    ask_price: i64,
    bid_price: i64,
    /// Notional of each leg at the price that leg actually sends, in quote units.
    ask_notional: f64,
    /// The smaller of the two legs, which is what the venue compares against `min_quote_amount`.
    worst_notional: f64,
    /// The price `worst_notional` is measured at: the leg that sends it.
    worst_price: f64,
    target_notional: f64,
}

/// Raise `base_amount` until its notional at `price_real` clears `min_quote_amount`.
///
/// The analytic floor is `ceil(min_quote / price)` in size ticks; the bounded loop above it covers
/// floating point landing one tick short, so no input can spin it and no rounding can hand the
/// venue an order under its own minimum.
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

/// Size and price both legs. Sizing is against the **worst** price actually sent, not the best bid,
/// the best ask or the mid: the ask leg is priced ~1% over the best ask and the bid leg ~1% under
/// the best bid, so a size derived from the ask clears the venue's per-order $10 notional on the ask
/// and can miss it on the bid — `size * 0.99 * bid/ask` falls under $10 once the spread passes
/// roughly 3.8%. Pricing the cushion off the cheaper leg holds the floor at any spread.
fn derive_order_params(
    size_scale: i64,
    price_scale: f64,
    current_bid: i64,
    current_ask: i64,
    min_base_amount_real: f64,
    min_quote_amount: f64,
) -> BatchParams {
    let ask_price = ((current_ask * 101) / 100).max(current_ask + 1);
    let bid_price = ((current_bid * 99) / 100).max(1);
    let ask_price_real = ask_price as f64 / price_scale;
    let bid_price_real = bid_price as f64 / price_scale;
    let worst_price = bid_price_real.min(ask_price_real).max(f64::MIN_POSITIVE);
    let min_base_amount = ((min_base_amount_real * size_scale as f64).ceil() as i64).max(1);
    let target_notional = (min_quote_amount * 1.05).max(min_quote_amount + 0.25);
    let required_base_real = (target_notional / worst_price).max(min_base_amount_real);
    let order_base_amount = raise_to_quote_floor(
        ((required_base_real * size_scale as f64).ceil() as i64).max(min_base_amount),
        size_scale,
        worst_price,
        min_quote_amount,
    );
    let base_real = order_base_amount as f64 / size_scale as f64;
    let ask_notional = base_real * ask_price_real;
    BatchParams {
        order_base_amount,
        ask_price,
        bid_price,
        ask_notional,
        worst_notional: base_real * worst_price.min(ask_price_real),
        worst_price,
        target_notional,
    }
}

/// Refuse the parameters when the worst leg does not clear the venue's per-order quote minimum.
/// Shared by both branches so neither can submit past it.
fn quote_floor_verdict(params: &BatchParams, min_quote_amount: f64) -> Result<(), String> {
    if min_quote_amount > 0.0 && params.worst_notional + 1e-9 < min_quote_amount {
        return Err(format!(
            "the worst leg is {} units x ${:.2} = ${:.2}, under the venue's min_quote_amount ${:.2}",
            params.order_base_amount, params.worst_price, params.worst_notional, min_quote_amount
        ));
    }
    Ok(())
}

/// Print the size, the worst-case notional and the verdict. Both branches call this, so the dry run
/// shows the numbers the live path signs instead of a description of them.
fn print_quote_floor(params: &BatchParams, size_scale: i64, min_quote_amount: f64) {
    let base_real = params.order_base_amount as f64 / size_scale as f64;
    println!(
        "  sized against the worst price actually sent: {base_real:.5} x ${:.2} (the bid leg) = ${:.2}; the ask leg is ${:.2}",
        params.worst_price, params.worst_notional, params.ask_notional
    );
    println!(
        "  worst case ${:.2} vs min_quote_amount ${min_quote_amount:.2} (cushion target ${:.2}): {}",
        params.worst_notional,
        params.target_notional,
        match quote_floor_verdict(params, min_quote_amount) {
            Ok(()) => "both legs clear the venue minimum".to_string(),
            Err(reason) => format!("REFUSED — {reason}"),
        }
    );
}

/// `DRY_RUN=1` prints the encoded transactions this example would send and exits 0. The dry
/// branch reads no credential, builds no client and opens no socket.
fn dry_run_enabled() -> bool {
    env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Fill the fields `send_tx` fills before signing, then print the offline pre-flight verdict.
/// `validate()` is pure, so this needs no key and no network. The nonce is the caller's when it
/// set one (a batch needs consecutive nonces) and `DRY_RUN_NONCE` otherwise.
fn dry_preflight<T: TxInfo>(tx: &mut T) -> i64 {
    let account_index = env::var("ACCOUNT_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let api_key_index = env::var("API_KEY_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let nonce = tx
        .nonce()
        .or_else(|| {
            env::var("DRY_RUN_NONCE")
                .ok()
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0);
    tx.set_identity(account_index, api_key_index);
    tx.set_nonce(nonce);
    tx.set_expired_at(now_ms() + DEFAULT_EXPIRE_TIME_MS);
    println!(
        "    account {account_index} / api key {api_key_index} / nonce {nonce} / expired_at {}",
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

/// Print the wire form of one transaction: the hash the signature covers and the exact JSON body
/// `sendTxBatch` carries (its `Sig` is the only field an offline run cannot fill).
fn print_encoded_tx<T: TxInfo>(label: &str, tx: &T, chain_id: u32) -> Result<(), Box<dyn Error>> {
    println!("  {label}");
    println!(
        "    tx type {} (L2_CREATE_ORDER) / message hash 0x{}",
        tx.tx_type(),
        hex(&tx.message_hash(chain_id))
    );
    println!(
        "    payload: {}",
        serde_json::to_string(&tx.to_tx_json("<sig: 64-byte Schnorr, needs the key>"))?
    );
    Ok(())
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    println!("{}", "═".repeat(80));
    println!("🚀 BATCH ORDER SUBMISSION (POST /api/v1/sendTxBatch)");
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
                    if !key.is_empty() && !value.is_empty() && std::env::var_os(key).is_none() {
                        std::env::set_var(key, value);
                    }
                }
            }
        }
    }

    // Non-secret input, read before the dry branch so both paths use the same market.
    let market_index: u8 = env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);

    // Dry run: the book and the market minimums are the only live inputs. Placeholders stand in
    // for them, the derivation runs for real, and the encoded transactions are printed.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path reads these from GET /api/v1/orderBookDetails and
        // GET /api/v1/orderBook (best bid/ask).
        let price_decimals: u32 = 2;
        let size_decimals: u32 = 4;
        let size_scale = 10_i64.saturating_pow(size_decimals);
        let price_scale = 10f64.powi(price_decimals as i32);
        let current_bid: i64 = 300_000; // $3000.00
        let current_ask: i64 = 300_010; // $3000.10
        let min_base_amount_real = 0.002_f64;
        let min_quote_amount = 10.0_f64;
        let params = derive_order_params(
            size_scale,
            price_scale,
            current_bid,
            current_ask,
            min_base_amount_real,
            min_quote_amount,
        );
        let chain_id = env::var("LIGHTER_CHAIN_ID")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(CHAIN_ID_MAINNET);
        let base_nonce: i64 = env::var("DRY_RUN_NONCE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        let order_expiry = now_ms() + 3_600_000;

        println!(
            "DRY RUN — these are the exact two transactions that would be batched, nothing more."
        );
        println!(
            "  market {market_index} / price_decimals {price_decimals}, size_decimals {size_decimals}, min_base_amount {min_base_amount_real}, min_quote_amount {min_quote_amount} (placeholders)"
        );
        println!(
            "  placeholder book: best bid {current_bid} ticks (${:.2}), best ask {current_ask} ticks (${:.2})",
            current_bid as f64 / price_scale,
            current_ask as f64 / price_scale
        );
        println!(
            "  derived: base_amount {} units = {:.4}, target notional ${:.2}, ask {} ticks (${:.2}), bid {} ticks (${:.2})",
            params.order_base_amount,
            params.order_base_amount as f64 / size_scale as f64,
            params.target_notional,
            params.ask_price,
            params.ask_price as f64 / price_scale,
            params.bid_price,
            params.bid_price as f64 / price_scale
        );
        print_quote_floor(&params, size_scale, min_quote_amount);
        // Evidence, not a second order: the same function at a 4% spread, past the ~3.8% where
        // sizing off the ask left the bid leg under the $10 floor.
        let wide_bid = (current_ask * 96) / 100;
        let wide = derive_order_params(
            size_scale,
            price_scale,
            wide_bid,
            current_ask,
            min_base_amount_real,
            min_quote_amount,
        );
        println!(
            "  verdict at a 4% spread (bid ${:.2}, ask ${:.2}; not an order): {} units, worst-case notional ${:.2}{}",
            wide_bid as f64 / price_scale,
            current_ask as f64 / price_scale,
            wide.order_base_amount,
            wide.worst_notional,
            match quote_floor_verdict(&wide, min_quote_amount) {
                Ok(()) => String::new(),
                Err(reason) => format!(" — {reason}"),
            }
        );
        if let Err(reason) = quote_floor_verdict(&params, min_quote_amount) {
            println!("  REFUSED: {reason}");
            println!("\nDRY RUN aborted — nothing was signed or sent.");
            return Err(reason.into());
        }
        println!("  both orders: order type LIMIT ({ORDER_TYPE_LIMIT}) / time in force GTT ({TIME_IN_FORCE_GOOD_TILL_TIME}) / reduce_only 0 / trigger_price 0 / order_expiry {order_expiry}");
        println!("  nonces {base_nonce} and {} — a batch is signed offline, so the caller owns nonce assignment", base_nonce + 1);

        let mut ask_order = CreateOrderTx::new(
            market_index as i16,
            1001,
            params.order_base_amount,
            params.ask_price as u32,
            true, // is_ask (sell)
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            order_expiry,
        );
        ask_order.set_nonce(base_nonce);
        let mut bid_order = CreateOrderTx::new(
            market_index as i16,
            1002,
            params.order_base_amount,
            params.bid_price as u32,
            false, // is_ask (buy)
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_GOOD_TILL_TIME,
            false,
            0,
            order_expiry,
        );
        bid_order.set_nonce(base_nonce + 1);

        println!(
            "\n  tx 1/2 — SELL (is_ask 1) client_order_index 1001 price {} ticks:",
            params.ask_price
        );
        dry_preflight(&mut ask_order);
        print_encoded_tx("encoded:", &ask_order, chain_id)?;
        println!(
            "\n  tx 2/2 — BUY (is_ask 0) client_order_index 1002 price {} ticks:",
            params.bid_price
        );
        dry_preflight(&mut bid_order);
        print_encoded_tx("encoded:", &bid_order, chain_id)?;

        println!("\n  would POST /api/v1/sendTxBatch with 2 txs, tx_types [{TX_TYPE_L2_CREATE_ORDER}, {TX_TYPE_L2_CREATE_ORDER}], signed with nonces {base_nonce} and {}", base_nonce + 1);
        println!("  afterwards both client_order_index values are looked up in accountActiveOrders and cancelled");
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
            "refusing to run: this example submits a live batch of signed orders. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints them without sending)."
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
    let api_key = api_key
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X")
        .to_string();
    let hex_only: String = api_key
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(80)
        .collect();

    println!("📋 Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!("  Market Index: {}", market_index);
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

    let details = client.get_order_book_details(market_index as u32).await?;
    let book = client.get_order_book(market_index as u32).await?;
    let size_decimals = details.size_decimals.unwrap_or(4) as u32;
    let price_decimals = details.price_decimals.unwrap_or(2) as u32;
    let size_scale = 10_i64.saturating_pow(size_decimals);
    let price_scale = 10_i64.saturating_pow(price_decimals) as f64;

    let current_bid = book
        .bids
        .first()
        .map(|level| parse_fixed(Some(&level.price), price_decimals))
        .unwrap_or_else(|| {
            ((details.last_trade_price.unwrap_or(1.0) * 0.999) * price_scale).round() as i64
        });
    let current_ask = book
        .asks
        .first()
        .map(|level| parse_fixed(Some(&level.price), price_decimals))
        .unwrap_or_else(|| {
            ((details.last_trade_price.unwrap_or(1.0) * 1.001) * price_scale).round() as i64
        });
    let min_base_amount_real = details
        .min_base_amount
        .as_deref()
        .unwrap_or("0")
        .parse::<f64>()
        .unwrap_or(0.0);
    let min_quote_amount = details
        .min_quote_amount
        .as_deref()
        .unwrap_or("0")
        .parse::<f64>()
        .unwrap_or(0.0);
    let params = derive_order_params(
        size_scale,
        price_scale,
        current_bid,
        current_ask,
        min_base_amount_real,
        min_quote_amount,
    );
    let order_base_amount = params.order_base_amount;
    let ask_price = params.ask_price;
    let bid_price = params.bid_price;

    println!("Sizing:");
    print_quote_floor(&params, size_scale, min_quote_amount);
    if let Err(reason) = quote_floor_verdict(&params, min_quote_amount) {
        eprintln!("refusing to submit: {reason}");
        return Err(reason.into());
    }
    println!();

    // Both orders are good-till-time, so they need a non-zero expiry
    // (0 is only valid for immediate-or-cancel).
    let order_expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64
        + 3_600_000;

    // Two consecutive nonces are required: the batch is signed offline, so the
    // caller owns nonce assignment.
    let initial_nonce = client.get_nonce().await?;

    println!(
        "📝 Signing two orders offline (nonce {} and {})...",
        initial_nonce,
        initial_nonce + 1
    );
    let signer = SignerClient::new(&hex_only, account_index, api_key_index, chain_id)?;

    let mut ask_order = CreateOrderTx::new(
        market_index as i16, // market_index
        1001,                // client_order_index
        order_base_amount,   // base_amount
        ask_price as u32,    // price
        true,                // is_ask (sell)
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false, // reduce_only
        0,     // trigger_price
        order_expiry,
    );
    let ask_signed = signer.sign_tx(&mut ask_order, initial_nonce)?;

    let mut bid_order = CreateOrderTx::new(
        market_index as i16,
        1002,              // client_order_index
        order_base_amount, // base_amount
        bid_price as u32,  // price
        false,             // is_ask (buy)
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false, // reduce_only
        0,     // trigger_price
        order_expiry,
    );
    let bid_signed = signer.sign_tx(&mut bid_order, initial_nonce + 1)?;

    println!("📤 Submitting both signed orders in one sendTxBatch call...");
    let batch_response = client
        .send_tx_batch(vec![
            (TX_TYPE_L2_CREATE_ORDER, ask_signed),
            (TX_TYPE_L2_CREATE_ORDER, bid_signed),
        ])
        .await?;

    println!("  code={}", batch_response.code);
    if let Some(message) = batch_response.message.as_deref() {
        println!("  message={}", message);
    }
    println!("  tx_hashes={:?}", batch_response.tx_hash);
    println!(
        "  predicted_execution_time_ms={}",
        batch_response.predicted_execution_time_ms
    );
    println!(
        "  volume_quota_remaining={}",
        batch_response.volume_quota_remaining
    );

    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    println!("\n🧹 Cancelling both orders...");
    for client_order_index in [1001u64, 1002u64] {
        let active = client
            .get_account_active_orders(account_index, Some(market_index as u32), Some(50), None)
            .await?;
        match active
            .items
            .into_iter()
            .find(|order| order.client_order_index == Some(client_order_index))
        {
            Some(order) => {
                let cancel_response = client
                    .cancel_order(market_index as i16, order.order_index)
                    .await?;
                println!(
                    "  canceled client_order_index={}: {}",
                    client_order_index, cancel_response
                );
            }
            None => println!(
                "  client_order_index={} is not resting (filled or rejected)",
                client_order_index
            ),
        }
    }
    println!();

    println!("\n📊 Summary:");
    println!("  Both orders were signed offline with consecutive nonces");
    println!("  and submitted together via POST /api/v1/sendTxBatch.");

    Ok(())
}
