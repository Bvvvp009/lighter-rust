/// Grouped Orders Live Example — OCO and OTOCO
/// Grouped Orders Live Example — OTO, OCO, and OTOCO
///
/// Protocol grouping types (from lighter-go/types/txtypes/constants.go):
///   1 = OTO   (One-Triggers-Other): entry fills → child order becomes active
///   2 = OCO   (One-Cancels-Other): 2 exit orders (SL+TP), first fill cancels the other
///   3 = OTOCO (One-Triggers-A-One-Cancels-Other): entry fills → OCO bracket activated
///
/// OTO rules:
///   - orders[0]: parent (Limit or Market, has base_amount, IoC or GTT+expiry)
///   - orders[1]: child SL/TP (base_amount=0, opposite direction, IoC, trigger+expiry set)
///
/// OCO rules (for closing an EXISTING position):
///   - 2 orders, SAME direction (e.g. both is_ask=true to close a long)
///   - Both must be reduce_only=1, same base_amount, SL+TP types, same order_expiry
///
/// OTOCO rules:
///   - orders[0]: parent entry (Limit or Market, base_amount set, GTT+expiry or IoC)
///   - orders[1]: SL child (base_amount=0, opposite direction, IoC, trigger+expiry)
///   - orders[2]: TP child (base_amount=0, opposite direction, IoC, trigger+expiry, same expiry as SL)
///
/// Flow:
///   STEP 0 — OCO: open a small long position, then submit reduce-only SL+TP exits
///   STEP 1 — OTOCO: entry BUY $2200 (resting, won't fill) + SL $2100 + TP $2600
///   STEP 2 — Fetch active orders → get server-assigned order_index for entry
///   STEP 3 — Cancel entry individually → OTOCO children auto-cancelled by server
///   STEP 4 — OTO: entry BUY limit (resting) + SL child (triggered on fill)
///   STEP 5 — cancel_all_orders cleanup
use api_client::tx::constants::{
    CHAIN_ID_MAINNET, DEFAULT_EXPIRE_TIME_MS, GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
    GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER, GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
    ORDER_TYPE_LIMIT, ORDER_TYPE_MARKET, ORDER_TYPE_STOP_LOSS, ORDER_TYPE_STOP_LOSS_LIMIT,
    ORDER_TYPE_TAKE_PROFIT, ORDER_TYPE_TAKE_PROFIT_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME,
    TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
};
use api_client::tx::{
    CancelAllOrdersTx, CreateGroupedOrdersTx, CreateOrderTx, GroupedOrder, TxInfo,
};
use api_client::LighterClient;
use std::env;
use std::time::{SystemTime, UNIX_EPOCH};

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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn order_type_name(order_type: u8) -> &'static str {
    match order_type {
        ORDER_TYPE_LIMIT => "LIMIT",
        ORDER_TYPE_MARKET => "MARKET",
        ORDER_TYPE_STOP_LOSS => "STOP_LOSS",
        ORDER_TYPE_STOP_LOSS_LIMIT => "STOP_LOSS_LIMIT",
        ORDER_TYPE_TAKE_PROFIT => "TAKE_PROFIT",
        ORDER_TYPE_TAKE_PROFIT_LIMIT => "TAKE_PROFIT_LIMIT",
        _ => "UNKNOWN",
    }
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

/// Print one grouped transaction in wire form: every leg, the hash the signature covers, and the
/// JSON body `/sendTx` carries (its `Sig` is the only field an offline run cannot fill).
fn print_grouped(
    label: &str,
    tx: &CreateGroupedOrdersTx,
    chain_id: u32,
) -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "\n  {label}: grouping_type {} / {} leg(s)",
        tx.grouping_type,
        tx.orders.len()
    );
    for (index, order) in tx.orders.iter().enumerate() {
        println!(
            "    leg {}: market {} client_order_index {} base_amount {} price {} is_ask {} type {} ({}) tif {} reduce_only {} trigger {} order_expiry {}",
            index + 1,
            order.market_index,
            order.client_order_index,
            order.base_amount,
            order.price,
            order.is_ask,
            order.order_type,
            order_type_name(order.order_type),
            order.time_in_force,
            order.reduce_only,
            order.trigger_price,
            order.order_expiry
        );
    }
    println!(
        "    message hash 0x{} / payload: {}",
        hex(&tx.message_hash(chain_id)),
        serde_json::to_string(&tx.to_tx_json("<sig: 64-byte Schnorr, needs the key>"))?
    );
    Ok(())
}

/// OCO: two reduce-only exits on the same side (grouping_type 2).
fn oco_legs(client_order_index_base: i64, expiry_24h: i64) -> Vec<GroupedOrder> {
    vec![
        GroupedOrder::new(
            0,
            client_order_index_base + 1,
            1000,
            205_000,
            true,
            ORDER_TYPE_STOP_LOSS_LIMIT,        // StopLossLimit
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, // IoC
            true,
            210_000,
            expiry_24h,
        ),
        GroupedOrder::new(
            0,
            client_order_index_base + 2,
            1000,
            275_000,
            true,
            ORDER_TYPE_TAKE_PROFIT_LIMIT,      // TakeProfitLimit
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, // IoC
            true,
            270_000,
            expiry_24h,
        ),
    ]
}

/// OTOCO: entry BUY + SL child + TP child, children auto-sized (grouping_type 3).
fn otoco_legs(base_ts: i64, expiry_24h: i64) -> Vec<GroupedOrder> {
    vec![
        GroupedOrder::new(
            0, // ETH-USD perp
            base_ts,
            10000,                        // 1.0 ETH
            220_000,                      // $2200 — below market, rests without filling
            false,                        // BUY
            ORDER_TYPE_LIMIT,             // LimitOrder
            TIME_IN_FORCE_GOOD_TILL_TIME, // GoodTillTime — requires order_expiry to be set
            false,
            0,          // no trigger (limit order)
            expiry_24h, // required for GTT parent
        ),
        GroupedOrder::new(
            0,
            base_ts + 1,
            0,                    // 0 = auto-size to match entry (required for OTOCO children)
            205_000,              // $2050 limit price on SL execution
            true,                 // SELL (opposite direction from BUY entry)
            ORDER_TYPE_STOP_LOSS, // StopLossOrder
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, // IoC (required for SL/TP children)
            true,                 // only reduce position
            210_000,              // trigger when price ≤ $2100
            expiry_24h,           // required (must equal TP expiry)
        ),
        GroupedOrder::new(
            0,
            base_ts + 2,
            0,                                 // 0 = auto-size (required for OTOCO children)
            275_000,                           // $2750 limit price on TP execution
            true,                              // SELL (opposite direction from BUY entry)
            ORDER_TYPE_TAKE_PROFIT,            // TakeProfitOrder
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, // IoC (required for SL/TP children)
            true,
            270_000,    // trigger when price ≥ $2700
            expiry_24h, // required (must equal SL expiry)
        ),
    ]
}

/// OTO: entry BUY + one SL child (grouping_type 1).
fn oto_legs(base_ts: i64, expiry_24h: i64) -> Vec<GroupedOrder> {
    vec![
        GroupedOrder::new(
            0,
            base_ts,
            10000,                        // 1.0 ETH — parent must have specific base_amount
            220_000,                      // $2200 — resting below market, won't fill
            false,                        // BUY
            ORDER_TYPE_LIMIT,             // LimitOrder
            TIME_IN_FORCE_GOOD_TILL_TIME, // GoodTillTime — requires order_expiry
            false,
            0,
            expiry_24h, // required for GTT parent
        ),
        GroupedOrder::new(
            0,
            base_ts + 1,
            0,                                 // 0 = auto-size (required for OTO child)
            205_000,                           // $2050 limit price on SL execution
            true,                              // SELL — OPPOSITE direction from BUY entry
            ORDER_TYPE_STOP_LOSS,              // StopLossOrder
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL, // IoC (required for child SL/TP)
            true,
            210_000,    // trigger when price ≤ $2100
            expiry_24h, // required for SL/TP child
        ),
    ]
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("{}", "═".repeat(80));
    println!("🔗 GROUPED ORDERS — OTO / OCO / OTOCO LIVE EXAMPLE");
    println!("{}", "═".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // Dry run: every leg is fixed, so all three grouped transactions plus the two plain orders are
    // built, validated and printed here — before the gate and before any credential is read.
    if dry_run_enabled() {
        if std::env::var("RUN_LIVE_ORDERS").is_ok() {
            println!("DRY_RUN=1 takes precedence over RUN_LIVE_ORDERS: nothing is sent.\n");
        }
        let chain_id = env::var("LIGHTER_CHAIN_ID")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(CHAIN_ID_MAINNET);
        let expiry_24h = now_ms() + 24 * 3600 * 1000;
        let oco_base = now_ms() + 10;
        let otoco_base = now_ms();
        let oto_base = now_ms() + 100;
        println!("DRY RUN — these are the exact transactions that would be sent, nothing more.");
        println!("  would first call POST /api/v1/checkApiKey with the configured key (refuses a key the venue rejects)");
        println!("  all legs sit on market 0; expiry_24h {expiry_24h}");

        println!(
            "\n  STEP 0 entry — market BUY (create_market_order maps to type MARKET/IOC/expiry 0):"
        );
        let mut open_long = CreateOrderTx::new(
            0,
            oco_base,
            1000,
            260_000,
            false,
            ORDER_TYPE_MARKET,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            false,
            0,
            0,
        );
        dry_preflight(&mut open_long);
        println!("  would POST /api/v1/sendTx (tx 14, L2 create order)");

        let mut oco = CreateGroupedOrdersTx::new(
            GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
            oco_legs(oco_base, expiry_24h),
        );
        dry_preflight(&mut oco);
        print_grouped(
            "STEP 0 OCO (grouping_type 2, reduce-only exit pair)",
            &oco,
            chain_id,
        )?;

        println!("\n  STEP 0 close — position size comes from GET /api/v1/account (positions[]); placeholder +1000 units, so the derived side is SELL:");
        let mut close = CreateOrderTx::new(
            0,
            oco_base + 3,
            1000,
            200_000,
            true,
            ORDER_TYPE_MARKET,
            TIME_IN_FORCE_IMMEDIATE_OR_CANCEL,
            false,
            0,
            0,
        );
        dry_preflight(&mut close);
        println!("  would POST /api/v1/sendTx (tx 14, L2 create order)");

        let mut otoco = CreateGroupedOrdersTx::new(
            GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER,
            otoco_legs(otoco_base, expiry_24h),
        );
        dry_preflight(&mut otoco);
        print_grouped(
            "STEP 1 OTOCO (grouping_type 3, entry + SL + TP bracket)",
            &otoco,
            chain_id,
        )?;
        println!("\n  STEP 2/3 — the entry order_index is read back from GET /api/v1/accountActiveOrders by client_order_index {otoco_base}");
        println!("            then cancelled with tx 15 (CancelOrderTx, market 0) so the server drops the pending children");

        let mut oto = CreateGroupedOrdersTx::new(
            GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
            oto_legs(oto_base, expiry_24h),
        );
        dry_preflight(&mut oto);
        print_grouped(
            "STEP 4 OTO (grouping_type 1, entry + SL child)",
            &oto,
            chain_id,
        )?;

        println!("\n  STEP 5 cleanup — cancel_all_orders(0, 0):");
        let mut cancel_all = CancelAllOrdersTx::new(0, 0);
        dry_preflight(&mut cancel_all);
        println!("  would POST /api/v1/sendTx (tx 16, L2 cancel all orders)");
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
            "refusing to run: this example places live grouped OTO/OCO orders. Set RUN_LIVE_ORDERS=true to proceed (DRY_RUN=1 prints them without sending)."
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
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;
    client.check_api_key().await?;

    // Common expiry: 24 hours from now (required for GTT orders and SL/TP children)
    let expiry_24h = now_ms() + 24 * 3600 * 1000;

    // ─────────────────────────────────────────────────────────────────────────
    // STEP 0 — OCO: One-Cancels-Other  (grouping_type = 2)
    //
    // Open a small long position first, then place two reduce-only exit orders
    // on the same side. This is the cleanest deterministic live OCO test.
    //   - Market BUY opens the position
    //   - OCO SELL exits: stop loss + take profit
    //   - Both legs must be reduce_only=true and use the same base_amount
    // ─────────────────────────────────────────────────────────────────────────
    println!("{}", "─".repeat(80));
    println!("STEP 0 — OCO (grouping_type=2): open 0.1 ETH long, then place SL + TP exits");
    println!("{}", "─".repeat(80));

    let oco_entry_client_order_index = now_ms() + 10;
    println!("📝 Opening a small long position with a market BUY...");
    let open_long = client
        .create_market_order(0, oco_entry_client_order_index, 1000, 260_000, false, false)
        .await?;
    println!("📥 Open-long response:");
    println!("{}", serde_json::to_string_pretty(&open_long)?);

    let open_long_code = open_long["code"].as_i64().unwrap_or_default();
    if open_long_code != 200 {
        return Err(format!(
            "opening long for OCO test failed with code {}: {}",
            open_long_code,
            open_long["message"].as_str().unwrap_or("unknown error")
        )
        .into());
    }

    let oco_orders = oco_legs(oco_entry_client_order_index, expiry_24h);

    println!("📝 Submitting OCO grouped order (grouping_type=2)...");
    println!(
        "  SL: client_order_index={}, SELL reduce-only stop-loss",
        oco_entry_client_order_index + 1
    );
    println!(
        "  TP: client_order_index={}, SELL reduce-only take-profit",
        oco_entry_client_order_index + 2
    );

    let oco_result = client
        .create_grouped_orders(CreateGroupedOrdersTx::new(
            GROUPING_TYPE_ONE_CANCELS_THE_OTHER,
            oco_orders,
        ))
        .await;

    match oco_result {
        Ok(resp) => {
            let code = resp["code"].as_i64().unwrap_or(0);
            println!("\n📥 OCO Response:");
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if code == 200 {
                println!("✅ OCO grouped order placed!");
                if let Some(tx) = resp["tx_hash"].as_str() {
                    println!("📜 Tx Hash (OCO create): {}", tx);
                }
            } else {
                println!(
                    "⚠️  OCO returned code={} — {}",
                    code,
                    resp["message"].as_str().unwrap_or("")
                );
            }
        }
        Err(e) => println!("❌ OCO error: {}", e),
    }

    println!("🧹 Closing the position opened for the OCO test...");
    let account = client.get_my_account().await?;
    let position = account
        .positions
        .as_ref()
        .and_then(|positions| positions.iter().find(|position| position.market_index == 0));

    if let Some(position) = position {
        let pos_str = position.base_amount.as_deref().unwrap_or("0");
        let pos_f: f64 = pos_str.parse().unwrap_or(0.0);
        if pos_f.abs() >= 0.001 {
            let close_units = (pos_f.abs() * 10000.0).round() as i64;
            let close_is_ask = pos_f > 0.0;
            let close_order = client
                .create_market_order(
                    0,
                    oco_entry_client_order_index + 3,
                    close_units,
                    200_000,
                    close_is_ask,
                    // true: this leg closes the position, so it must not be able to flip it.
                    true,
                )
                .await?;
            println!("📥 Close-position response:");
            println!("{}", serde_json::to_string_pretty(&close_order)?);
        }
    }

    println!();

    // ─────────────────────────────────────────────────────────────────────────
    // STEP 1 — OTOCO: One-Triggers-A-One-Cancels-Other  (grouping_type = 3)
    //
    // Entry: LimitOrder BUY at $2200 (below market ~$2326, rests in book, won't fill)
    //   → This demonstrates OTOCO creation; if entry filled, SL+TP bracket activates
    // SL:  StopLossOrder SELL, trigger @ $2100, limit @ $2050, base_amount=0 (auto-size)
    // TP:  TakeProfitOrder SELL, trigger @ $2700, limit @ $2750, base_amount=0 (auto-size)
    //
    // Rules enforced:
    //   - Parent: LimitOrder, GTT, order_expiry set, trigger_price=0
    //   - Children: opposite is_ask from parent, base_amount=0, IoC, trigger+expiry set
    //   - Children: same order_expiry value
    // ─────────────────────────────────────────────────────────────────────────
    println!("{}", "─".repeat(80));
    println!("STEP 1 — OTOCO (grouping_type=3): Entry BUY $2200 + SL $2100 + TP $2700");
    println!("  (Entry at $2200 rests below market ~$2326; cancelling it kills SL+TP)");
    println!("{}", "─".repeat(80));

    let base_ts = now_ms();

    let otoco_orders = otoco_legs(base_ts, expiry_24h);
    println!("📝 Submitting OTOCO grouped order (grouping_type=3)...");
    println!(
        "  Entry: client_order_index={}, BUY LimitOrder $2200 GTT",
        base_ts
    );
    println!(
        "  SL:    client_order_index={}, SELL StopLoss trigger=$2100, base=0",
        base_ts + 1
    );
    println!(
        "  TP:    client_order_index={}, SELL TakeProfit trigger=$2700, base=0",
        base_ts + 2
    );

    let otoco_result = client
        .create_grouped_orders(CreateGroupedOrdersTx::new(
            GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER,
            otoco_orders,
        ))
        .await;

    let mut otoco_entry_order_index: Option<i64> = None;

    match otoco_result {
        Ok(resp) => {
            let code = resp["code"].as_i64().unwrap_or(0);
            println!("\n📥 OTOCO Response:");
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if code == 200 {
                println!("✅ OTOCO grouped order placed!");
                if let Some(tx) = resp["tx_hash"].as_str() {
                    println!("📜 Tx Hash (OTOCO create): {}", tx);
                }
            } else {
                println!(
                    "⚠️  OTOCO returned code={} — {}",
                    code,
                    resp["message"].as_str().unwrap_or("")
                );
            }
        }
        Err(e) => println!("❌ OTOCO error: {}", e),
    }
    println!();

    // ─────────────────────────────────────────────────────────────────────────
    // STEP 2 — Fetch active orders → get server-assigned order_index for entry
    // ─────────────────────────────────────────────────────────────────────────
    println!("{}", "─".repeat(80));
    println!("STEP 2 — Fetch active orders (get server order_index for entry)");
    println!("{}", "─".repeat(80));

    let active = client
        .get_account_active_orders(account_index, Some(0), Some(50), None)
        .await?;

    println!("  Active orders on market 0: {}", active.items.len());
    for o in &active.items {
        println!(
            "    order_index={}  client_order_index={:?}  price={:?}  is_ask={:?}  type={:?}",
            o.order_index, o.client_order_index, o.price, o.is_ask, o.order_type
        );
        // Identify the OTOCO entry order by client_order_index
        if o.client_order_index == Some(base_ts as u64) {
            otoco_entry_order_index = Some(o.order_index);
        }
    }
    println!();

    // ─────────────────────────────────────────────────────────────────────────
    // STEP 3 — Cancel OTOCO entry by server order_index
    // When the entry (parent) is cancelled, the server auto-cancels the pending
    // SL+TP child orders that were not yet activated.
    // ─────────────────────────────────────────────────────────────────────────
    println!("{}", "─".repeat(80));
    println!("STEP 3 — Cancel OTOCO entry (server auto-cancels pending SL+TP children)");
    println!("{}", "─".repeat(80));

    if let Some(idx) = otoco_entry_order_index {
        println!(
            "📝 Cancelling OTOCO entry order_index={} (market=0)...",
            idx
        );
        match client.cancel_order(0, idx).await {
            Ok(resp) => {
                let code = resp["code"].as_i64().unwrap_or(0);
                println!("{}", serde_json::to_string_pretty(&resp)?);
                if code == 200 {
                    println!("✅ Entry cancelled — server auto-cancels SL+TP children");
                    println!("   Tx Hash: {}", resp["tx_hash"].as_str().unwrap_or("n/a"));
                } else {
                    println!(
                        "⚠️  code={} — {}",
                        code,
                        resp["message"].as_str().unwrap_or("")
                    );
                }
            }
            Err(e) => println!("❌ Cancel error: {}", e),
        }
    } else {
        println!("  ℹ OTOCO entry not found in active orders — using cancel_all as fallback");
    }
    println!();

    // ─────────────────────────────────────────────────────────────────────────
    // STEP 4 — OTO: One-Triggers-Other  (grouping_type = 1)
    //
    // Entry: LimitOrder BUY at $2200 (resting, won't fill immediately)
    // Child: StopLossOrder SELL, base_amount=0, IoC, opposite direction
    //   → If entry fills, SL child becomes active
    //   → Cancelling entry before fill removes the group
    //
    // OTO rules:
    //   - orders[0]: parent (Limit or Market, specific base_amount, GTT+expiry or IoC)
    //   - orders[1]: child (SL/TP type, base_amount=0, OPPOSITE is_ask, IoC, trigger+expiry)
    // ─────────────────────────────────────────────────────────────────────────
    println!("{}", "─".repeat(80));
    println!("STEP 4 — OTO (grouping_type=1): Entry BUY $2200 + SL child trigger $2100");
    println!("{}", "─".repeat(80));

    let base_ts2 = now_ms() + 100;

    let oto_orders = oto_legs(base_ts2, expiry_24h);
    println!("📝 Submitting OTO grouped order (grouping_type=1)...");
    println!(
        "  Entry: client_order_index={}, BUY LimitOrder $2200 GTT",
        base_ts2
    );
    println!(
        "  Child SL: client_order_index={}, SELL StopLoss trigger=$2100, base=0",
        base_ts2 + 1
    );

    match client
        .create_grouped_orders(CreateGroupedOrdersTx::new(
            GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER,
            oto_orders,
        ))
        .await
    {
        Ok(resp) => {
            let code = resp["code"].as_i64().unwrap_or(0);
            println!("\n📥 OTO Response:");
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if code == 200 {
                println!("✅ OTO grouped order placed!");
                if let Some(tx) = resp["tx_hash"].as_str() {
                    println!("📜 Tx Hash (OTO create): {}", tx);
                }
            } else {
                println!(
                    "⚠️  OTO returned code={} — {}",
                    code,
                    resp["message"].as_str().unwrap_or("")
                );
            }
        }
        Err(e) => println!("❌ OTO error: {}", e),
    }
    println!();

    // ─────────────────────────────────────────────────────────────────────────
    // STEP 5 — Final cleanup: cancel_all_orders
    // ─────────────────────────────────────────────────────────────────────────
    println!("{}", "─".repeat(80));
    println!("STEP 5 — cleanup: cancel_all_orders");
    println!("{}", "─".repeat(80));
    // Refresh nonce first since prior txs may have shifted the server nonce
    let _ = client.get_nonce().await;
    match client.cancel_all_orders(0, 0).await {
        Ok(resp) => {
            let code = resp["code"].as_i64().unwrap_or(0);
            if code == 200 {
                println!(
                    "✅ cancel_all_orders — tx_hash: {}",
                    resp["tx_hash"].as_str().unwrap_or("n/a")
                );
            } else {
                println!(
                    "ℹ cancel_all code={} — {}",
                    code,
                    resp["message"].as_str().unwrap_or("")
                );
            }
        }
        Err(e) => println!("❌ {}", e),
    }

    println!();
    println!("{}", "═".repeat(80));
    println!("✅ Grouped orders example complete.");
    println!();
    println!("  Protocol grouping types (lighter-go/types/txtypes/constants.go):");
    println!("    1 = OTO   — One-Triggers-Other (entry + one SL or TP)");
    println!("    2 = OCO   — One-Cancels-Other  (2 exit orders, same dir, reduce_only=1)");
    println!("    3 = OTOCO — One-Triggers-A-One-Cancels-Other (entry + SL + TP bracket)");
    println!();
    println!("  Key rules:");
    println!("    OTO child  : base_amount=0, opposite direction, IoC, trigger+expiry set");
    println!("    OTOCO child: base_amount=0, opposite direction, IoC, trigger+expiry set");
    println!("    OCO        : both reduce_only=1, same direction, same base_amount+expiry");
    println!();
    println!("  Cancel grouped orders:");
    println!("    cancel_order(market, server_order_index) — cancel parent → children cancelled");
    println!("    cancel_all_orders()                       — remove all open orders at once");
    println!("{}", "═".repeat(80));

    Ok(())
}
