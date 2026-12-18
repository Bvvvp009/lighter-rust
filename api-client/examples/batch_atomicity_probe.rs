//! **Is `sendTxBatch` atomic at the venue?**
//!
//! A market maker replaces a quote by batching `cancel` + `create` into one `POST /api/v1/sendTxBatch`.
//! If the venue applies a batch transaction by transaction, one bad transaction leaves the batch
//! *half applied*: the cancel lands, the create does not, and the maker is left with no quote at all.
//! If the venue decides the batch as a unit, the same bad transaction costs the whole batch and the
//! maker keeps the order it wanted to replace. Both are survivable; only one is what a caller of
//! [`LighterClient::send_tx_batch`] assumes, and nothing in the OpenAPI document says which it is.
//!
//! This probe asks the venue directly, with a batch whose two transactions cannot both succeed:
//!
//! 1. **Establish a resting order.** A post-only bid 3 % under the best bid, sized to clear both
//!    `min_base_amount` and the $10 `min_quote_amount`. The account's volume quota refuses most
//!    creates with `23000 Too Many Requests!: Not enough volume quota`, so the create is retried up
//!    to 15 times, 3 s apart, printing every attempt. If no order ever rests the run prints
//!    `INCONCLUSIVE`, changes nothing, and exits 0.
//! 2. **One batch, two cancels** on that market, submitted exactly once:
//!    - `cancel(order_index = <the real order's server index>)` — would succeed;
//!    - `cancel(order_index = 2^60 - 1)` — `MAX_ORDER_INDEX`, the top of the venue's own
//!      server-order-id range, so no order can hold it and the venue must refuse that transaction.
//!      It is checked against the account's active orders first, so it cannot be an order of ours.
//!
//!    Cancels are the right probe: they need no margin and no volume quota, and the *only* one that
//!    can take effect is the real one, which the order list can witness.
//! 3. **Read back** `accountActiveOrders`. The order list is the only authority on what executed — a
//!    resting post-only bid stays resting unless something cancelled it, so its presence or absence
//!    is the measurement, not anything the acknowledgement claims. If it is gone, `accountInactiveOrders`
//!    is read once to confirm *how* it left (a status mentioning a cancel, not a fill): an order that
//!    filled also disappears, and that would say nothing about the batch.
//!
//! | real order after the batch | batch answer | verdict |
//! |---|---|---|
//! | still resting | error | `ATOMIC` — nothing was applied |
//! | gone | error | `NOT_ATOMIC` — the valid cancel applied while the other was refused |
//! | gone | success | `WHOLE_BATCH_APPLIED` — consistent, but see the note the run prints |
//! | still resting | quota refusal (`23000`) | `INCONCLUSIVE` — "nothing applied" is also what a quota refusal of *both* cancels looks like |
//! | still resting | success | `UNEXPECTED` — the ack claims work that did not happen |
//! | readback failed | anything | `UNEXPECTED` |
//!
//! # Safety
//!
//! - The resting bid is post-only and 3 % under the touch, so it cannot take; its expiry is 10
//!   minutes, so even a killed process leaves it resting for minutes, not forever.
//! - The batch is submitted **once**. It is never retried: a second submission would destroy the
//!   evidence. If the answer is ambiguous the run says so and reconciles from the order list.
//! - Cleanup is unconditional and uses single cancels (`cancelAllOrders` is itself refused `23000`
//!   on this account). The run ends by printing the account's active-order total and whether
//!   anything this probe created is still live.
//! - Exit status: `0` for every finding (including `NOT_ATOMIC` and `INCONCLUSIVE`), `1` when
//!   cleanup could not be confirmed, `2` for `UNEXPECTED`.
//!
//! # Gate
//!
//! This places a real order, so it uses the same gate as the sibling live harnesses
//! (`live_nonce_matrix.rs`, `mutating_wiring_matrix.rs`): without exactly `LIVE_SMOKE=yes`, and
//! before any `.env` or credential read, it prints one line and opens nothing.
//!
//! ```bash
//! LIVE_SMOKE=yes cargo run -p api-client --example batch_atomicity_probe
//! DRY_RUN=1 ./target/debug/examples/batch_atomicity_probe.exe   # offline, no credentials
//! ```
//!
//! No private key, API key or auth token is ever printed: the run prints the account index, market,
//! sizes, prices, order indices and venue response codes only.

use api_client::session::classify_rest;
use api_client::tx::constants::{
    CHAIN_ID_MAINNET, MAX_ORDER_INDEX, MIN_ORDER_INDEX, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY,
    TX_TYPE_L2_CANCEL_ORDER, TX_TYPE_L2_CREATE_ORDER,
};
use api_client::tx::{CancelOrderTx, CreateOrderTx, TxInfo};
use api_client::{ApiError, LighterClient, Order, RespSendTxBatch, SignerClient, SubmitError};
use std::env;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn std::error::Error>;

/// How far under the live best bid the resting bid sits. A few percent: far enough that it cannot
/// cross (and post-only would refuse it if it could), close enough to be a plain valid price.
const BID_DISTANCE: f64 = 0.03;
/// Headroom on the `min_quote_amount` leg of the size. The size is rounded up afterwards and the
/// venue enforces the quote minimum exactly (`21706` otherwise).
const QUOTE_HEADROOM: f64 = 1.05;
/// The venue refuses short expiries (`21711`); 10 minutes is known-good, and bounds how long a
/// forgotten order can rest.
const ORDER_EXPIRY_MS: i64 = 600_000;
/// The create is retried only because of the volume quota; 15 tries at 3 s is the whole budget.
const CREATE_ATTEMPTS: u32 = 15;
const CREATE_SPACING: Duration = Duration::from_secs(3);
/// The cancel that cannot succeed: the top of the venue's own server-order-id range, `(1 << 60) - 1`.
/// Order ids are allocated by the venue and nowhere near it, so no order can hold this value.
const GHOST_ORDER_INDEX: i64 = MAX_ORDER_INDEX;
/// Mainnet perp market 1 (BTC) — a liquid book, so a 3 % resting bid is unremarkable.
const DEFAULT_MARKET: i16 = 1;

// ─────────────────────────────────────────────────────────────────────────
// Order sizing: one copy of the arithmetic, shared by the dry run and the live path
// ─────────────────────────────────────────────────────────────────────────

struct BidPlan {
    price_ticks: i64,
    price_real: f64,
    base_amount: i64,
    notional: f64,
}

/// Derive a resting post-only bid from a best bid: floor to the tick grid, strictly under the
/// touch, and sized to clear both `min_base_amount` and `min_quote_amount`.
fn derive_bid(
    best_bid: f64,
    price_decimals: u32,
    size_decimals: u32,
    min_base: f64,
    min_quote: f64,
) -> Option<BidPlan> {
    let price_scale = 10f64.powi(price_decimals as i32);
    let size_scale = 10f64.powi(size_decimals as i32);
    if !best_bid.is_finite() || best_bid <= 0.0 {
        return None;
    }
    let price_real = ((best_bid * (1.0 - BID_DISTANCE)) * price_scale).floor() / price_scale;
    if price_real <= 0.0 || price_real >= best_bid {
        return None;
    }
    let base_amount = (((min_quote * QUOTE_HEADROOM) / price_real * size_scale).ceil())
        .max((min_base * size_scale).ceil())
        .max(1.0) as i64;
    Some(BidPlan {
        price_ticks: (price_real * price_scale).round() as i64,
        price_real,
        base_amount,
        notional: base_amount as f64 / size_scale * price_real,
    })
}

// ─────────────────────────────────────────────────────────────────────────
// Account reads — the only authority on what executed
// ─────────────────────────────────────────────────────────────────────────

async fn active_orders(
    client: &LighterClient,
    account_index: i64,
    market: Option<i16>,
) -> Result<Vec<Order>, ApiError> {
    let page = client
        .get_account_active_orders(
            account_index,
            market.map(|index| index as u32),
            Some(100),
            None,
        )
        .await?;
    Ok(page.items)
}

fn ours(orders: &[Order], client_order_index: i64) -> Option<&Order> {
    orders
        .iter()
        .find(|order| order.client_order_index == Some(client_order_index as u64))
}

/// Sample "is our order still resting" several times, so a read that catches the venue mid-settle
/// cannot pass for the verdict. Failed reads are skipped rather than fatal; at least one must land.
async fn sample_presence(
    client: &LighterClient,
    account_index: i64,
    market: i16,
    client_order_index: i64,
    reads: usize,
    gap: Duration,
) -> Result<Vec<bool>, ApiError> {
    let mut pattern = Vec::with_capacity(reads);
    let mut last_error = None;
    for read in 0..reads {
        if read > 0 {
            tokio::time::sleep(gap).await;
        }
        match active_orders(client, account_index, Some(market)).await {
            Ok(orders) => pattern.push(ours(&orders, client_order_index).is_some()),
            Err(error) => last_error = Some(error),
        }
    }
    match pattern.is_empty() {
        true => Err(last_error
            .unwrap_or_else(|| ApiError::Api("no active-order read was attempted".to_string()))),
        false => Ok(pattern),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Formatting helpers — every printed field is non-secret
// ─────────────────────────────────────────────────────────────────────────

/// `true` when an inactive order's status says it filled rather than cancelled. A filled order also
/// leaves the active list, and that disappearance would prove nothing about the batch.
fn looks_filled(status: Option<&str>) -> bool {
    status
        .map(|status| {
            let lower = status.to_ascii_lowercase();
            lower.contains("fill") && !lower.contains("cancel")
        })
        .unwrap_or(false)
}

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

fn env_i64(name: &str, fallback: i64) -> i64 {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(fallback)
}

/// The fields of a `sendTx` acknowledgement this probe reads, pulled by name so a response can never
/// be dumped wholesale into the log.
fn ack_brief(value: &serde_json::Value) -> String {
    let code = value["code"]
        .as_i64()
        .map(|code| code.to_string())
        .unwrap_or_else(|| "<absent>".to_string());
    let message = value["message"].as_str().unwrap_or("<absent>");
    let tx_hash = value["tx_hash"].as_str().unwrap_or("<absent>");
    let quota = value["volume_quota_remaining"]
        .as_i64()
        .map(|quota| quota.to_string())
        .unwrap_or_else(|| "<absent>".to_string());
    format!("code={code} message={message:?} tx_hash={tx_hash} volume_quota_remaining={quota}")
}

fn print_error_classification(error: &ApiError) {
    match classify_rest(error) {
        SubmitError::RateLimited { code, message } => {
            println!("  SDK classification: RATE_LIMITED code={code} message={message}");
        }
        SubmitError::Rejected(reason) => {
            println!("  SDK classification: REJECTED (the venue answered and refused) {reason}");
        }
        SubmitError::NotSent(reason) => {
            println!("  SDK classification: NOT_SENT {reason}");
        }
        SubmitError::Ambiguous(reason) => {
            println!("  SDK classification: AMBIGUOUS (may have executed) {reason}");
        }
        other => println!("  SDK classification: {other}"),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// The verdict
// ─────────────────────────────────────────────────────────────────────────

enum Verdict {
    Atomic,
    NotAtomic,
    WholeBatchApplied,
    Inconclusive(String),
    Unexpected(String),
}

impl Verdict {
    fn tag(&self) -> &'static str {
        match self {
            Self::Atomic => "ATOMIC",
            Self::NotAtomic => "NOT_ATOMIC",
            Self::WholeBatchApplied => "WHOLE_BATCH_APPLIED",
            Self::Inconclusive(_) => "INCONCLUSIVE",
            Self::Unexpected(_) => "UNEXPECTED",
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Atomic => "the venue applied none of the batch: a batch holding one impossible transaction is refused as a unit, so a cancel+create batch is all-or-nothing and a caller may treat a batch error as 'nothing changed'.".to_string(),
            Self::NotAtomic => "the venue applied the valid cancel and refused the other transaction: a batch is applied transaction by transaction, so a caller that batches a cancel with a create can end up half-applied and MUST reconcile by reading its active orders, never by trusting the batch verdict.".to_string(),
            Self::WholeBatchApplied => "the venue acknowledged the whole batch, including the cancel of an order index that cannot exist: cancelling a non-existent order is not an error inside a batch, so the ack carries one verdict for the frame and proves nothing about rollback on a refusal.".to_string(),
            Self::Inconclusive(reason) => reason.clone(),
            Self::Unexpected(reason) => reason.clone(),
        }
    }
}

fn verdict(
    batch: &Result<RespSendTxBatch, ApiError>,
    presence: &Result<Vec<bool>, ApiError>,
) -> Verdict {
    let pattern = match presence {
        Ok(pattern) => pattern,
        Err(error) => {
            return Verdict::Unexpected(format!(
                "the batch answer is unreadable against the account: get_account_active_orders failed after the submission ({error}), so nothing is known about whether the valid cancel applied"
            ))
        }
    };
    let still_resting = pattern.last().copied().unwrap_or(false);
    match batch {
        // A non-200 body code never reaches here as `Ok` (the SDK maps it to `Err`), so an `Ok`
        // with a refusal code would itself be an SDK defect worth reporting as unexpected.
        Ok(ack) if ack.code == 200 => {
            if still_resting {
                Verdict::Unexpected(format!(
                    "the venue acknowledged the batch with code 200 and the real order is still resting (presence {pattern:?}): the acknowledgement claims work that did not happen"
                ))
            } else {
                Verdict::WholeBatchApplied
            }
        }
        Ok(ack) => Verdict::Unexpected(format!(
            "send_tx_batch returned Ok with code {} (not a refusal) while the real order's presence was {pattern:?}",
            ack.code
        )),
        Err(_) if still_resting => Verdict::Atomic,
        Err(_) => Verdict::NotAtomic,
    }
}

// ─────────────────────────────────────────────────────────────────────────
// DRY_RUN: the exact batch, offline, with no credential and no socket
// ─────────────────────────────────────────────────────────────────────────

fn print_dry_run() -> Result<(), BoxErr> {
    let market: i16 = env_i64("ORDER_BOOK_INDEX", i64::from(DEFAULT_MARKET)) as i16;
    let chain_id: u32 = env_i64("LIGHTER_CHAIN_ID", i64::from(CHAIN_ID_MAINNET)) as u32;
    let account_index = env_i64("ACCOUNT_INDEX", 0);
    let api_key_index = env_i64("API_KEY_INDEX", 0);
    let base_nonce = env_i64("DRY_RUN_NONCE", 0);
    // PLACEHOLDERS: the live path reads these from orderBookDetails and orderBooks.
    let price_decimals = 2u32;
    let size_decimals = 4u32;
    let best_bid = 3_000.00_f64;
    let min_base = 0.002_f64;
    let min_quote = 10.0_f64;
    let plan = derive_bid(best_bid, price_decimals, size_decimals, min_base, min_quote)
        .ok_or("the placeholder book produced no resting bid")?;
    // PLACEHOLDER: the live path substitutes the server order_index read back from accountActiveOrders.
    let real_index_placeholder = MIN_ORDER_INDEX;
    let ghost_index = GHOST_ORDER_INDEX;

    println!("DRY RUN — nothing is read, signed, sent or cancelled.");
    println!();
    println!("step 1, the resting order the batch needs (retried on the venue's volume quota):");
    println!(
        "  tx type {TX_TYPE_L2_CREATE_ORDER} (L2_CREATE_ORDER) / market {market} / client_order_index <now_ms>"
    );
    println!(
        "  BUY post-only (time in force {TIME_IN_FORCE_POST_ONLY}) at {} ticks (${:.2}), {:.2}% under a ${best_bid:.2} best bid (placeholders)",
        plan.price_ticks,
        plan.price_real,
        100.0 * BID_DISTANCE
    );
    println!(
        "  base_amount {} units = {:.4}, notional ~${:.2} (min_base {min_base}, min_quote {min_quote} placeholders)",
        plan.base_amount,
        plan.base_amount as f64 / 10f64.powi(size_decimals as i32),
        plan.notional
    );
    println!("  nonce {base_nonce} — drawn from the client's single nonce allocator");
    println!();
    println!("step 2, the batch (submitted once, never retried):");
    let order_expiry = now_ms() + ORDER_EXPIRY_MS;
    let cancels = [
        (
            "tx 1/2 (must succeed)",
            real_index_placeholder,
            base_nonce + 1,
        ),
        ("tx 2/2 (must be refused)", ghost_index, base_nonce + 2),
    ];
    for (label, index, nonce) in cancels {
        println!(
            "  {label}: tx type {TX_TYPE_L2_CANCEL_ORDER} (L2_CANCEL_ORDER) / market {market} / index {index}"
        );
        let mut tx = CancelOrderTx::new(market, index);
        tx.set_identity(account_index, api_key_index as u8);
        tx.set_nonce(nonce);
        tx.set_expired_at(order_expiry);
        println!(
            "    payload: {}",
            serde_json::to_string(&tx.to_tx_json("<sig: 64-byte Schnorr, needs the API key>"))?
        );
    }
    println!(
        "  nonces {} and {} — one contiguous block from reserve_batch(2), because a batch is signed offline",
        base_nonce + 1,
        base_nonce + 2
    );
    println!();
    println!(
        "  would POST /api/v1/sendTxBatch with 2 txs, tx types [{TX_TYPE_L2_CANCEL_ORDER}, {TX_TYPE_L2_CANCEL_ORDER}], market {market}, order indices [{real_index_placeholder}, {ghost_index}]"
    );
    println!(
        "  index {real_index_placeholder} is a PLACEHOLDER (= MIN_ORDER_INDEX = 1 << 48); the live run substitutes the server order_index of the order it just created"
    );
    println!(
        "  index {ghost_index} = MAX_ORDER_INDEX = (1 << 60) - 1, the top of the venue's server-order-id range: no order can hold it, so this cancel must be refused, and it is checked against the account's active orders first"
    );
    println!("  chain_id {chain_id}, account {account_index}, api_key_index {api_key_index}");
    println!();
    println!("  verdict read afterwards: does the order at {real_index_placeholder} still rest?");
    println!("  cleanup: single cancels of anything this probe created, then accountActiveOrders re-read");
    println!();
    println!("DRY RUN complete — nothing was signed or sent.");
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────
// Main
// ─────────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    // LIVE_SMOKE gate — the first statement: this probe places a real order, so the dotenv load,
    // the credential read and every network call sit behind it.
    let live_smoke = env::var("LIVE_SMOKE").as_deref() == Ok("yes");

    // DRY_RUN is not a live action, so it answers before the gate and needs no .env and no socket.
    if dry_run_enabled() {
        print_dry_run()?;
        return Ok(());
    }

    if !live_smoke {
        println!(
            "This places a real order and submits a real batch. Set LIVE_SMOKE=yes to run it (DRY_RUN=1 prints the batch without sending)."
        );
        return Ok(());
    }

    dotenv::dotenv().ok();

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let market: i16 = env_i64("ORDER_BOOK_INDEX", i64::from(DEFAULT_MARKET)) as i16;
    let chain_id = env_i64("LIGHTER_CHAIN_ID", i64::from(CHAIN_ID_MAINNET)) as u32;
    // The key is normalised so a paste with quotes/0x/whitespace still works; it is never printed.
    let raw_key: String = env::var("API_PRIVATE_KEY")?
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let private_key = raw_key
        .strip_prefix("0x")
        .or_else(|| raw_key.strip_prefix("0X"))
        .unwrap_or(raw_key.as_str())
        .to_string();

    // One client: one nonce allocator, shared by the create and the batch.
    let client = LighterClient::new(
        base_url.clone(),
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    let signer = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;

    println!("BATCH ATOMICITY PROBE — is sendTxBatch atomic at the venue?");
    println!("  base_url={base_url} account_index={account_index} api_key_index={api_key_index} market={market} chain_id={chain_id}");
    println!();

    // ── Derive the resting order from the live book (no hard-coded price or size) ──────────────
    let details = client.get_order_book_details(market as u32).await?;
    let book = client.get_order_book(market as u32).await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(2));
    let size_decimals = u32::from(details.size_decimals.unwrap_or(4));
    let min_base: f64 = details
        .min_base_amount
        .as_deref()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0.0);
    let min_quote: f64 = details
        .min_quote_amount
        .as_deref()
        .and_then(|value| value.parse().ok())
        .unwrap_or(10.0);
    let best_bid = book
        .bids
        .first()
        .and_then(|level| level.price.parse::<f64>().ok())
        .or_else(|| details.last_trade_price.filter(|price| *price > 0.0))
        .ok_or("no bid and no last trade price on this market")?;
    let plan = derive_bid(best_bid, price_decimals, size_decimals, min_base, min_quote)
        .ok_or("could not derive a resting bid from the live book")?;
    println!(
        "  market {market} ({}): best bid ${best_bid:.2} -> post-only bid {} ticks (${:.2}, {:.2}% under), base_amount {} units, notional ~${:.2} (min_base {min_base}, min_quote {min_quote})",
        details.symbol.as_deref().unwrap_or("?"),
        plan.price_ticks,
        plan.price_real,
        100.0 * (best_bid - plan.price_real) / best_bid,
        plan.base_amount,
        plan.notional
    );

    let seeded_nonce = client.prime_nonce().await?;
    let client_order_index = now_ms();
    println!("  nonce stream seeded at {seeded_nonce} (nothing consumed); client_order_index {client_order_index}");
    println!();

    // ── 1. Establish a resting order (retried only for the volume quota) ──────────────────────
    println!("[1/4] ESTABLISH A RESTING ORDER (post-only bid; the quota refuses most creates)");
    let mut real_index: Option<i64> = None;
    for attempt in 1..=CREATE_ATTEMPTS {
        if attempt > 1 {
            tokio::time::sleep(CREATE_SPACING).await;
        }
        let order = CreateOrderTx::new(
            market,
            client_order_index,
            plan.base_amount,
            plan.price_ticks as u32,
            false, // buy
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false, // not reduce-only
            0,     // no trigger
            now_ms() + ORDER_EXPIRY_MS,
        );
        match client.create_order(order).await {
            Ok(ack) => println!(
                "  attempt {attempt}/{CREATE_ATTEMPTS}: create -> ok {}",
                ack_brief(&ack)
            ),
            Err(error) => {
                println!("  attempt {attempt}/{CREATE_ATTEMPTS}: create -> err {error}")
            }
        }
        // The ack is not the evidence: an order can be acknowledged and not rest, and a refused
        // create can still leave one resting. Only the order list settles it.
        match active_orders(&client, account_index, Some(market)).await {
            Ok(orders) => match ours(&orders, client_order_index) {
                Some(order) => {
                    println!(
                        "  resting: server order_index={} client_order_index={client_order_index}",
                        order.order_index
                    );
                    real_index = Some(order.order_index);
                    break;
                }
                None => println!(
                    "  not resting yet: no order with client_order_index={client_order_index}"
                ),
            },
            Err(error) => println!("  readback failed: {error}"),
        }
    }

    let Some(real_index) = real_index else {
        // Nothing was created: nothing to clean, and the batch would prove nothing.
        let active_total = active_orders(&client, account_index, None)
            .await
            .map(|orders| orders.len())
            .unwrap_or(0);
        println!();
        println!(
            "  no order ever rested, so the batch was never submitted. accountActiveOrders (all markets) = {active_total}"
        );
        println!();
        println!("OUTCOME: INCONCLUSIVE (no resting order could be created — quota)");
        println!(
            "  what this means for a caller: nothing was learned about sendTxBatch, and nothing on the account was changed by this probe. The create retry budget is {CREATE_ATTEMPTS} attempts at {} s; rerun when the account's volume quota or margin allows an order to rest.",
            CREATE_SPACING.as_secs()
        );
        return Ok(());
    };
    println!();

    // ── 2. Build the decisive batch ────────────────────────────────────────────────────────────
    println!("[2/4] BUILD THE BATCH: one cancel that can succeed, one that cannot");
    let ghost_index = GHOST_ORDER_INDEX;
    // Control: the impossible id must not be an order of ours, or "refused" would be a guess.
    let all_before = active_orders(&client, account_index, None).await?;
    if all_before
        .iter()
        .any(|order| order.order_index == ghost_index)
    {
        return Err(format!(
            "order_index {ghost_index} is live on this account — refusing to use it as the impossible cancel"
        )
        .into());
    }
    println!(
        "  real cancel:   order_index={real_index} (client_order_index={client_order_index}) on market {market} — this order is resting, so the cancel would succeed"
    );
    println!(
        "  ghost cancel:  order_index={ghost_index} on market {market} — MAX_ORDER_INDEX = (1 << 60) - 1, the top of the venue's server-order-id range; ids are allocated by the venue and nowhere near it, so no order can hold it, and it is not in this account's active orders (checked on all markets)"
    );

    // One contiguous block for the two cancels: the create already consumed the nonce before it.
    let nonces = client
        .nonce_allocator()
        .reserve_batch(2, async { client.get_nonce().await })
        .await?;
    println!(
        "  nonces {nonces:?} — one block from reserve_batch(2), so no other task can interleave"
    );
    let mut cancel_real = CancelOrderTx::new(market, real_index);
    let real_signed = signer.sign_tx(&mut cancel_real, nonces[0])?;
    let mut cancel_ghost = CancelOrderTx::new(market, ghost_index);
    let ghost_signed = signer.sign_tx(&mut cancel_ghost, nonces[1])?;
    println!(
        "  tx 1/2: tx type {TX_TYPE_L2_CANCEL_ORDER} (L2_CANCEL_ORDER) market {market} index {real_index}"
    );
    println!(
        "  tx 2/2: tx type {TX_TYPE_L2_CANCEL_ORDER} (L2_CANCEL_ORDER) market {market} index {ghost_index}"
    );
    println!();

    // ── 3. Submit once. Never retried: a second submission would destroy the evidence. ────────
    println!("[3/4] SUBMIT THE BATCH ONCE (never retried)");
    let batch = client
        .send_tx_batch(vec![
            (TX_TYPE_L2_CANCEL_ORDER, real_signed),
            (TX_TYPE_L2_CANCEL_ORDER, ghost_signed),
        ])
        .await;
    match &batch {
        Ok(ack) => {
            println!("  ack: code={}", ack.code);
            println!(
                "  ack: message={:?}",
                ack.message.as_deref().unwrap_or("<absent>")
            );
            println!(
                "  ack: tx_hash count={} (submission order: [0] real cancel, [1] ghost cancel)",
                ack.tx_hash.len()
            );
            for (position, hash) in ack.tx_hash.iter().enumerate() {
                println!("  ack: tx_hash[{position}]={hash}");
            }
            println!(
                "  ack: predicted_execution_time_ms={}",
                ack.predicted_execution_time_ms
            );
            println!(
                "  ack: volume_quota_remaining={}",
                ack.volume_quota_remaining
            );
            if ack.tx_hash.len() != 2 {
                println!(
                    "  ack: NOTE the ack carries {} tx_hash for 2 submitted txs — the venue acknowledged a different number of transactions than it was given",
                    ack.tx_hash.len()
                );
            }
        }
        Err(error) => {
            println!("  ack: none — send_tx_batch returned Err");
            println!("  ack: err_display={error}");
            print_error_classification(error);
            println!(
                "  ack: tx_hash / predicted_execution_time_ms / volume_quota_remaining are <not surfaced>: the SDK folds a non-200 body code into ApiError::Api, and a refusal body may not carry them at all"
            );
        }
    }
    // The venue owns the nonce stream: a refused frame consumes none of the block, an applied one
    // consumes some. Re-read /nextNonce before the cleanup cancels instead of guessing.
    client.nonce_allocator().invalidate();
    println!();

    // ── 4. Read back the order list: the verdict ──────────────────────────────────────────────
    println!("[4/4] READ BACK accountActiveOrders — the only authority on what executed");
    let presence = sample_presence(
        &client,
        account_index,
        market,
        client_order_index,
        3,
        Duration::from_millis(700),
    )
    .await;
    match &presence {
        Ok(pattern) => println!(
            "  client_order_index={client_order_index} present in {} read(s) at ~700 ms spacing: {pattern:?}",
            pattern.len()
        ),
        Err(error) => println!("  readback failed: {error}"),
    }
    let mut verdict = verdict(&batch, &presence);
    // A quota refusal of the whole frame leaves the same trace as an atomic refusal: the order list
    // cannot tell "refused because one transaction was invalid" from "refused because cancels cost
    // quota too". Claiming ATOMIC on that evidence would overstate the finding, so it is labelled
    // INCONCLUSIVE instead.
    let quota_refusal = match &batch {
        Err(error) => matches!(classify_rest(error), SubmitError::RateLimited { .. }),
        Ok(_) => false,
    };
    if quota_refusal {
        if let Verdict::Atomic = verdict {
            verdict = Verdict::Inconclusive(
                "the batch was refused with the venue's rate-limit / volume-quota code, so 'nothing applied' cannot be told apart from 'both cancels were refused for lack of quota'. The atomicity question is unanswered; rerun when the quota allows a frame to be judged on its transactions rather than on the account's budget".to_string(),
            );
        }
    }
    // Control on "gone": a filled order leaves the active list too, so the disappearance has to be
    // attributed before it is read as evidence about the batch.
    if matches!(
        presence.as_ref().ok().and_then(|pattern| pattern.last()),
        Some(false)
    ) {
        match client
            .get_account_inactive_orders(account_index, Some(market as u32), Some(20), None)
            .await
        {
            Ok(page) => {
                match page
                    .items
                    .iter()
                    .find(|order| order.client_order_index == Some(client_order_index as u64))
                {
                    Some(order) => {
                        let status = order.status.as_deref().unwrap_or("<absent>");
                        println!(
                            "  control: order {real_index} is inactive as of this read with status=\"{status}\" — this is how it left the active list"
                        );
                        if looks_filled(order.status.as_deref()) {
                            verdict = Verdict::Inconclusive(format!(
                                "the resting order left the active list by being FILLED (status \"{status}\"), so its absence says nothing about the batch. A post-only bid 3 % under the touch filling means the book moved through it during the run; rerun. Nothing about sendTxBatch is concluded."
                            ));
                        }
                    }
                    None => println!(
                        "  control: order {real_index} is in neither list yet — a cancel can lag the active list, so the presence pattern above is the evidence"
                    ),
                }
            }
            Err(error) => println!("  control: inactive-order read failed: {error}"),
        }
    }
    println!(
        "  server order_index={real_index}: {}",
        match presence.as_ref().ok().and_then(|pattern| pattern.last()) {
            Some(true) => "STILL RESTING (the real cancel did not apply)",
            Some(false) => "GONE (the real cancel did apply)",
            None => "<unknown — no read landed>",
        }
    );
    println!();
    println!("VERDICT: {}", verdict.tag());
    println!("  {}", verdict.detail());
    if let Err(error) = &batch {
        if matches!(classify_rest(error), SubmitError::Ambiguous(_)) {
            println!(
                "  note: no usable answer came back from the batch (AMBIGUOUS), so the verdict rests on the order list alone — which is why the readback decides and the acknowledgement does not"
            );
        }
    }
    println!();

    // ── 5. Cleanup, unconditionally ───────────────────────────────────────────────────────────
    println!("[cleanup] cancel anything this probe created, with single cancels (cancelAllOrders is refused 23000 here)");
    for round in 1..=3 {
        let orders = match active_orders(&client, account_index, Some(market)).await {
            Ok(orders) => orders,
            Err(error) => {
                println!("  round {round}: active-order read failed: {error}");
                tokio::time::sleep(Duration::from_millis(800)).await;
                continue;
            }
        };
        match ours(&orders, client_order_index) {
            Some(order) => {
                match client.cancel_order(market, order.order_index).await {
                    Ok(ack) => println!(
                        "  round {round}: cancel_order(order_index={}) -> ok {}",
                        order.order_index,
                        ack_brief(&ack)
                    ),
                    Err(error) => println!(
                        "  round {round}: cancel_order(order_index={}) -> err {error}",
                        order.order_index
                    ),
                }
                tokio::time::sleep(Duration::from_millis(800)).await;
            }
            None => {
                println!(
                    "  round {round}: nothing of ours is resting with client_order_index={client_order_index}"
                );
                break;
            }
        }
    }

    let all_after = client
        .get_account_active_orders(account_index, None, Some(100), None)
        .await?;
    let probe_owned = ours(&all_after.items, client_order_index).is_some();
    println!();
    println!(
        "  active_total (accountActiveOrders, all markets) = {}",
        all_after.items.len()
    );
    if !all_after.items.is_empty() {
        println!(
            "  note: orders not created by this probe are left alone; only probe_owned_still_active below is this run's claim"
        );
    }
    println!("  probe_owned_still_active = {probe_owned}");
    println!();

    // ── Final one-line verdict, the caller-facing meaning, and the audit trail ───────────────
    println!("OUTCOME: {}", verdict.tag());
    println!("  what this means for a caller: {}", verdict.detail());
    println!(
        "  audit: market={market} real_server_index={real_index} ghost_index={ghost_index} nonces={nonces:?} tx_types=[{TX_TYPE_L2_CANCEL_ORDER},{TX_TYPE_L2_CANCEL_ORDER}] client_order_index={client_order_index}"
    );
    match &batch {
        Ok(ack) => println!(
            "  audit: ack code={} message={:?} tx_hash_count={} predicted_execution_time_ms={} volume_quota_remaining={}",
            ack.code,
            ack.message.as_deref().unwrap_or("<absent>"),
            ack.tx_hash.len(),
            ack.predicted_execution_time_ms,
            ack.volume_quota_remaining
        ),
        Err(error) => println!(
            "  audit: ack=<Err> err_display={error} (fields not surfaced by the SDK on a refusal)"
        ),
    }
    println!(
        "  audit: real_order_presence_after_batch={:?}",
        presence.as_ref().ok()
    );

    if probe_owned {
        println!("CLEANUP FAILED: an order this probe created is still live — cancel it manually");
        std::process::exit(1);
    }
    if matches!(verdict, Verdict::Unexpected(_)) {
        std::process::exit(2);
    }
    Ok(())
}
