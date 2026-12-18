use api_client::tx::constants::{CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS};
use api_client::tx::{CreateOrderTx, ModifyOrderTx, TxInfo};
use api_client::LighterClient;
use std::env;
use std::time::{SystemTime, UNIX_EPOCH};

/// The size and price derivation in scalars only: the live path feeds it the live best ask and
/// the market minimums, the dry run feeds it documented placeholders. One copy of the
/// arithmetic, so a dry run cannot describe a different order from the one that is sent.
struct FlowParams {
    base_amount: i64,
    limit_price: i64,
    modify_price: i64,
    target_notional: f64,
    min_base_amount: i64,
}

fn derive_flow_params(
    size_scale: i64,
    price_scale: f64,
    current_ask: i64,
    min_quote_amount: f64,
    min_base_amount_real: f64,
) -> FlowParams {
    let current_ask_real = current_ask as f64 / price_scale;
    let min_base_amount = ((min_base_amount_real * size_scale as f64).ceil() as i64).max(1);
    let target_notional = (min_quote_amount * 1.05).max(min_quote_amount + 0.25);
    let required_base_real = (target_notional / current_ask_real).max(min_base_amount_real);
    let base_amount = ((required_base_real * size_scale as f64).ceil() as i64).max(min_base_amount);
    let limit_price = ((current_ask * 105) / 100).max(current_ask + 1);
    let modify_price = ((current_ask * 110) / 100).max(limit_price + 1);
    FlowParams {
        base_amount,
        limit_price,
        modify_price,
        target_notional,
        min_base_amount,
    }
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
    tx.set_expired_at(now_ms() + DEFAULT_EXPIRE_TIME_MS);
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
        .or_else(|_| raw.parse::<f64>().map(|v| v.round() as i64))
        .unwrap_or(0)
}

fn parse_fixed(value: Option<&str>, decimals: u32) -> i64 {
    let raw = value.unwrap_or("0").trim();
    let factor = 10_i64.saturating_pow(decimals);
    raw.parse::<f64>()
        .map(|v| (v * factor as f64).round() as i64)
        .unwrap_or_else(|_| parse_i64_like(Some(raw)))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", "=".repeat(80));
    println!(">> CREATE -> MODIFY -> CANCEL ORDER FLOW");
    println!("{}", "=".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // Non-secret input, read before the dry branch so both paths use the same market.
    let market_index: u32 = env::var("ORDER_BOOK_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    // Dry run: the balance, the market minimums and the best ask are the live inputs. Placeholders
    // stand in for them, the collateral precheck and the derivation run for real, and both
    // transactions are printed and validated.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        // PLACEHOLDERS: the live path reads the balance from GET /api/v1/account, the minimums from
        // GET /api/v1/orderBookDetails and the best ask from GET /api/v1/orderBook.
        let price_decimals: u32 = 2;
        let size_decimals: u32 = 4;
        let size_scale = 10_i64.saturating_pow(size_decimals);
        let price_scale = 10f64.powi(price_decimals as i32);
        let usdc_balance = 1000.0_f64;
        let min_quote_amount = 10.0_f64;
        let min_base_amount_real = 0.002_f64;
        let current_ask: i64 = 300_010; // $3000.10
        let leverage_multiplier: f64 = env::var("LIVE_PRECHECK_LEVERAGE_MULTIPLIER")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3.0);
        let params = derive_flow_params(
            size_scale,
            price_scale,
            current_ask,
            min_quote_amount,
            min_base_amount_real,
        );
        let max_notional_at_leverage = usdc_balance * leverage_multiplier;
        let client_order_index = now_ms();
        let order_expiry = now_ms() + 3_600_000;

        println!("DRY RUN — these are the exact transactions that would be sent, nothing more.");
        println!("  market {market_index} / price_decimals {price_decimals}, size_decimals {size_decimals} (placeholders)");
        println!("  placeholder balance ${usdc_balance:.2}, best ask {current_ask} ticks (${:.2}), min_quote ${min_quote_amount:.2}, min_base {min_base_amount_real} (placeholders)", current_ask as f64 / price_scale);
        println!("  collateral precheck: max notional at {leverage_multiplier}x = ${max_notional_at_leverage:.2} vs min_quote ${min_quote_amount:.2} => {}", if max_notional_at_leverage < min_quote_amount { "SKIP (the live run would stop here)" } else { "pass" });
        println!("  derived: base_amount {} units = {:.4} (min_base_amount {} units), target notional ${:.2}", params.base_amount, params.base_amount as f64 / size_scale as f64, params.min_base_amount, params.target_notional);
        println!(
            "  create limit_price {} ticks = ${:.2}; modify price {} ticks = ${:.2}",
            params.limit_price,
            params.limit_price as f64 / price_scale,
            params.modify_price,
            params.modify_price as f64 / price_scale
        );
        println!("  STEP 1 create: SELL (is_ask 1) LIMIT (0) GTT (1) client_order_index {client_order_index} order_expiry {order_expiry}");

        let mut create = CreateOrderTx::new(
            market_index as i16,
            client_order_index,
            params.base_amount,
            params.limit_price as u32,
            true,
            0,
            1,
            false,
            0,
            order_expiry,
        );
        dry_preflight(&mut create);
        println!("  would POST /api/v1/sendTx (tx 14, L2 create order)");

        println!("\n  STEP 2 modify: needs the venue order_index, read back from GET /api/v1/accountActiveOrders by client_order_index {client_order_index}");
        println!("    base_amount {} units (created size + min_base_amount), price {} ticks, trigger_price 0", params.base_amount + params.min_base_amount, params.modify_price);
        let mut modify = ModifyOrderTx::new(
            market_index as i16,
            // PLACEHOLDER for the server order_index (offline there is no order to read back);
            // a real one is always above MIN_ORDER_INDEX, so validation below is meaningful.
            844_420_424_442_085,
            params.base_amount + params.min_base_amount,
            params.modify_price.try_into().unwrap_or(u32::MAX),
            0,
        );
        dry_preflight(&mut modify);
        println!("    would POST /api/v1/sendTx (tx 17, L2 modify order)");

        println!("\n  STEP 3 cancel: CancelOrderTx (tx 15) for the same venue order_index");
        println!(
            "  any failed step would be followed by cleanup_cancel for this run's order only."
        );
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
            "refusing to run: this example creates, modifies and cancels live orders. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints them without sending)."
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
    println!("  Market Index: {}", market_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;
    client.check_api_key().await?;

    let account = client.get_my_account().await?;
    let details = client.get_order_book_details(market_index).await?;
    let book = client.get_order_book(market_index).await?;

    let size_decimals = details.size_decimals.unwrap_or(4) as u32;
    let price_decimals = details.price_decimals.unwrap_or(2) as u32;
    let size_scale = 10_i64.saturating_pow(size_decimals);
    let price_scale = 10_i64.saturating_pow(price_decimals) as f64;

    let usdc_balance = account
        .available_balance
        .as_deref()
        .unwrap_or("0")
        .parse::<f64>()
        .unwrap_or(0.0);
    let leverage_multiplier: f64 = env::var("LIVE_PRECHECK_LEVERAGE_MULTIPLIER")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3.0);
    let force_live_attempt = env::var("FORCE_LIVE_ORDER_ATTEMPT")
        .ok()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let max_notional_at_leverage = usdc_balance * leverage_multiplier;
    let min_quote_amount = details
        .min_quote_amount
        .as_deref()
        .unwrap_or("0")
        .parse::<f64>()
        .unwrap_or(0.0);
    let min_base_amount_real = details
        .min_base_amount
        .as_deref()
        .unwrap_or("0")
        .parse::<f64>()
        .unwrap_or(0.0);

    if max_notional_at_leverage < min_quote_amount {
        if force_live_attempt {
            println!(
                "⚠️  Proceeding with forced live attempt despite conservative collateral precheck (max notional at {}x = {} < minimum quote = {})",
                leverage_multiplier, max_notional_at_leverage, min_quote_amount
            );
        } else {
            println!(
                "⚠️  Skipping live create/modify/cancel: insufficient available collateral (max notional at {}x = {} < minimum quote = {})",
                leverage_multiplier, max_notional_at_leverage, min_quote_amount
            );
            return Ok(());
        }
    }

    let current_ask = book
        .asks
        .first()
        .map(|p| parse_fixed(Some(&p.price), price_decimals))
        .unwrap_or_else(|| {
            ((details.last_trade_price.unwrap_or(1.0) * 1.001) * price_scale).round() as i64
        });
    let params = derive_flow_params(
        size_scale,
        price_scale,
        current_ask,
        min_quote_amount,
        min_base_amount_real,
    );
    let base_amount = params.base_amount;
    let limit_price = params.limit_price;
    let modify_price = params.modify_price;
    let min_base_amount = params.min_base_amount;
    let client_order_index = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    // Good-till-time orders need a non-zero expiry (0 is only valid for IOC).
    let order_expiry = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64 + 3_600_000;

    println!("STEP 1 - CREATE LIMIT ORDER");
    println!("{}", "-".repeat(80));
    let order = CreateOrderTx::new(
        market_index as i16, // market_index
        client_order_index,  // client_order_index
        base_amount,         // base_amount
        limit_price as u32,  // price
        true,                // is_ask
        0,                   // order_type
        1,                   // time_in_force
        false,               // reduce_only
        0,                   // trigger_price
        order_expiry,        // order_expiry
    );

    let create_response = client.create_order(order).await?;
    println!("{}", serde_json::to_string_pretty(&create_response)?);
    println!();

    let code = create_response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        println!("❌ Failed to create order. Aborting...");
        return Ok(());
    }

    tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;

    // From here on an order is resting on the book. Every step runs as one region whose
    // errors fall through to the guaranteed cleanup below: a refused step (`23000 Not enough
    // volume quota` hit STEP 2 live) must never exit while the created order is still live.
    let mut created_index: Option<i64> = None;
    let flow: Result<(), Box<dyn std::error::Error>> = async {
        let active_orders = client
            .get_account_active_orders(account_index, Some(market_index), Some(50), None)
            .await?
            .items;
        let created_order = active_orders
            .iter()
            .find(|o| o.client_order_index == Some(client_order_index as u64))
            .ok_or("created order not found in active orders; cannot modify or cancel it")?;
        created_index = Some(created_order.order_index);

        println!("STEP 2 - MODIFY ORDER");
        println!("{}", "-".repeat(80));
        let modify_request = ModifyOrderTx::new(
            market_index as i16,                         // market_index
            created_order.order_index,                   // order_index
            base_amount + min_base_amount,               // base_amount
            modify_price.try_into().unwrap_or(u32::MAX), // price
            0,                                           // trigger_price
        );

        let modify_response = client.modify_order(modify_request).await?;
        println!("{}", serde_json::to_string_pretty(&modify_response)?);
        println!();

        tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;

        println!("STEP 3 - CANCEL ORDER");
        println!("{}", "-".repeat(80));
        let cancel_response = client
            .cancel_order(market_index as i16, created_order.order_index)
            .await?;
        println!("{}", serde_json::to_string_pretty(&cancel_response)?);
        println!();

        let code = cancel_response["code"].as_i64().unwrap_or_default();
        if code != 200 {
            // A refused final cancel means the order is still live — treat it as a
            // failure so the cleanup below gets a chance to cancel it again.
            return Err(format!("final cancel returned code {code}").into());
        }
        println!("✅ Complete flow executed successfully!");
        println!("   Created → Modified → Cancelled");
        Ok(())
    }
    .await;

    // ── Guaranteed cleanup: reached from every failure path above ──────────────
    if let Err(step_err) = flow {
        println!("step failed: {step_err}");
        let status = cleanup_cancel(
            &client,
            account_index,
            market_index,
            client_order_index,
            created_index,
        )
        .await;
        println!("{status}");
        return Err(format!("{step_err}; {status}").into());
    }

    Ok(())
}

/// Guaranteed cleanup after a failed step: locate the order this run created by its client
/// order index and cancel exactly that one — never cancel-all, because this example does
/// not prove the account was quiet first. Returns the single status line to print.
async fn cleanup_cancel(
    client: &LighterClient,
    account_index: i64,
    market_index: u32,
    client_order_index: i64,
    known_index: Option<i64>,
) -> String {
    // Read the book back first: an order that is already gone needs no cancel.
    match client
        .get_account_active_orders(account_index, Some(market_index), Some(50), None)
        .await
    {
        Ok(page) => match page
            .items
            .iter()
            .find(|o| o.client_order_index == Some(client_order_index as u64))
        {
            Some(order) => cancel_line(client, market_index, order.order_index).await,
            None => match known_index {
                // Not on the book and we know its index: it already left. Say so rather
                // than claiming a cancel that never happened.
                Some(index) => {
                    format!("cleanup: order {index} is no longer live — nothing to cancel")
                }
                None => format!(
                    "CLEANUP FAILED: order (client_order_index {client_order_index}) could not be \
                     found — check accountActiveOrders and cancel manually"
                ),
            },
        },
        Err(e) => match known_index {
            // Could not read the book, but the index is known: try the cancel directly.
            Some(index) => cancel_line(client, market_index, index).await,
            None => format!(
                "CLEANUP FAILED: could not read active orders ({e}) — order (client_order_index \
                 {client_order_index}) may still be live — cancel manually"
            ),
        },
    }
}

/// One cancel attempt, reported as the status line for it.
async fn cancel_line(client: &LighterClient, market_index: u32, order_index: i64) -> String {
    match client.cancel_order(market_index as i16, order_index).await {
        Ok(response) if response["code"].as_i64().unwrap_or_default() == 200 => {
            format!("cleanup cancelled order {order_index}")
        }
        Ok(response) => format!(
            "CLEANUP FAILED: order {order_index} is still live — cancel manually (cancel returned \
             code {})",
            response["code"].as_i64().unwrap_or_default()
        ),
        Err(e) => {
            format!("CLEANUP FAILED: order {order_index} is still live — cancel manually ({e})")
        }
    }
}
