//! Session quickstart — the bot-facing entry point, end to end (umbrella crate).
//!
//! `lighter-sdk` calls [`Session`] "the bot-facing entry point", and it is: one value per
//! `(account, api_key)` owns the nonce stream, the signer, the REST pool and the order socket, so
//! every submission — from any task, over either transport — draws from one nonce sequence in one
//! order. This example is the tour of what that buys you, in the order a bot author needs it:
//!
//! 1. [`SessionConfig`], every field annotated with what it controls and what breaks when it is
//!    wrong (the part the type signatures cannot tell you).
//! 2. The **dry run** (`DRY_RUN=1`): no credentials, no dotenv, no network. It signs one
//!    transaction with the exact components a session holds and prints the tx hash, the encoded
//!    size and the nonce that was consumed. Exits 0 with no `.env`.
//! 3. The **live path** (`RUN_LIVE_ORDERS=1` or `true`, case-insensitive): places one **post-only**
//!    bid derived from the live book (post-only is legal on a maker-only API key, where a plain
//!    limit order is refused `62007`), handles all three `SubmitError` outcomes with the action the
//!    caller should take, cancels through the same session, confirms the order is gone in order
//!    history, and prints the final `active_total`.
//! 4. The **measured nonce progression**: what the allocator issued vs what the venue consumed.
//!    That agreement is the property that makes `Session` worth using.
//!
//! # Gate — nothing leaves the process unless `RUN_LIVE_ORDERS` is `1` or `true`
//!
//! The gate is the first statement of `main`, before dotenv, credential reads and client
//! construction. `DRY_RUN` is checked at the same point, so the offline path also never touches a
//! credential. With neither set the example explains the two modes and exits 0.
//!
//! ```bash
//! # Offline: sign one order, print its hash/size/nonce. No credentials, no network.
//! DRY_RUN=1 cargo run -p lighter-sdk --example session_quickstart
//! # Live: one post-only bid, cancelled through the same session, nonce progression printed.
//! RUN_LIVE_ORDERS=true cargo run -p lighter-sdk --example session_quickstart
//! ```
//!
//! `WS_URL=none` submits over REST only; otherwise the order socket URL is derived from `BASE_URL`
//! (`wss://<host>/stream`), which is the recommended transport.

use lighter_sdk::api_client::Order;
use lighter_sdk::prelude::*;
use lighter_sdk::NonceAllocator;

/// How far below the live best bid the resting bid sits. A few percent: far enough not to fill
/// during the run, close enough to be an obviously valid price on any liquid market.
const BID_DISTANCE: f64 = 0.03;
/// Headroom on the `min_quote_amount` leg of the size computation. The size is rounded up to the
/// market's size grid afterwards, and the venue enforces the quote minimum exactly (`21706`
/// otherwise).
const QUOTE_HEADROOM: f64 = 1.05;

// ── Placeholders for the dry run ─────────────────────────────────────────────
//
// `DRY_RUN` fetches nothing, so these stand in for data the live path reads from the venue. Each
// one names the field it replaces, and the values describe mainnet market 0 (ETH perp) so that the
// dry run's derivation looks like a real one. The live path never uses them.
//
/// `GET /api/v1/orderBookOrders?market_id=<n>&limit=1` → `bids[0].price`.
const DRY_BEST_BID: f64 = 1481.85;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `price_decimals`.
const DRY_PRICE_DECIMALS: u32 = 2;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `size_decimals`.
const DRY_SIZE_DECIMALS: u32 = 4;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `min_base_amount`.
const DRY_MIN_BASE: f64 = 0.0020;
/// `GET /api/v1/orderBookDetails?market_id=<n>` → `min_quote_amount`.
const DRY_MIN_QUOTE: f64 = 10.0;
/// `GET /api/v1/nextNonce?account_index=<n>&api_key_index=<n>` → `nonce`. A dry run has no venue to
/// ask, so the allocator is seeded with a stand-in and the nonce it hands out is that value.
const DRY_NONCE: i64 = 0;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// `RUN_LIVE_ORDERS` / `DRY_RUN` semantics: `1` or `true`, case-insensitive.
fn env_truthy(key: &str) -> bool {
    matches!(std::env::var(key), Ok(v) if v == "1" || v.eq_ignore_ascii_case("true"))
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn now_ms() -> std::result::Result<i64, std::time::SystemTimeError> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64)
}

// ── 1. SessionConfig, field by field ─────────────────────────────────────────

/// The three values that decide *who* a session signs for.
#[derive(Clone, Copy)]
struct Identity {
    account_index: i64,
    api_key_index: u8,
    chain_id: u32,
}

/// The one place a [`SessionConfig`] is built, with every field annotated.
///
/// Building the struct performs no I/O — `Session::connect` does. That is why the dry run can build
/// one from placeholders and print it, and why the annotations live here rather than in the live
/// path alone.
fn build_config(
    base_url: String,
    ws_url: Option<String>,
    private_key_hex: String,
    identity: Identity,
    max_in_flight: usize,
    prewarm_connections: usize,
) -> SessionConfig {
    SessionConfig {
        // REST host. Must be the host of the same venue whose `chain_id` you sign with: mainnet
        // `mainnet.zklighter.elliot.ai` / 304, testnet `testnet.zklighter.elliot.ai` / 300,
        // Robinhood `api.rh.lighter.xyz` / 466324. Wrong pairing (a leftover `BASE_URL` from
        // another instance) is not detected by `connect`; every signature simply fails to verify
        // at the venue.
        base_url,
        // `Some(url)` submits over the order socket (lower latency, pipelined acks, and the
        // transport a cancel must leave by if the order left that way); `None` submits over REST,
        // one HTTP round trip per transaction. A bad URL fails `connect` rather than silently
        // falling back, so a broken socket never degrades into "quietly slower".
        ws_url,
        // API private key, hex, registered under `api_key_index`. Never printed: `SessionConfig`'s
        // `Debug` redacts this field (the dry run prints that output). A key that is not registered
        // for this account/slot is refused at the first submit, not at `connect`.
        private_key_hex,
        // Lighter account index. Wrong account ⇒ you sign transactions for somebody else's account
        // and the venue refuses them; the failure arrives at submit time.
        account_index: identity.account_index,
        // Which registered API-key slot this key occupies. Wrong index ⇒ invalid signature
        // (`21104`-class refusal) even though the key itself is correct.
        api_key_index: identity.api_key_index,
        // L2 **signing** chain id — 304 mainnet, 300 testnet, 466324 Robinhood. This is not the L1
        // EVM chain id and cannot be derived from the URL for Robinhood. Wrong value ⇒ the venue
        // reports an invalid signature, never "wrong chain id".
        chain_id: identity.chain_id,
        // Submissions allowed to be outstanding at once. At the ceiling a submit returns
        // `SubmitError::QueueFull` *before* a nonce is allocated, so an overloaded bot sheds load
        // instead of burning nonces. Too small serialises a burst (each waits for its own ack);
        // too large only risks memory, not correctness — nonces stay unique either way.
        max_in_flight,
        // Extra loopback-warmed REST connections opened at connect so a burst does not pay TLS
        // setup per socket. Cosmetic for latency, never a correctness knob (0 is a valid choice).
        prewarm_connections,
    }
}

// ── Order derivation (shared by both modes) ──────────────────────────────────

struct DerivedOrder {
    market_index: i16,
    symbol: String,
    price_decimals: u32,
    size_decimals: u32,
    min_base: f64,
    min_quote: f64,
    best_bid: f64,
    price_real: f64,
    price_ticks: u32,
    size_units: i64,
    notional: f64,
}

/// A post-only bid a few percent under `best_bid`, with size rounded up to clear **both** venue
/// minimums. Hard-coded `size 10 @ price 100 ticks` is how the older examples ended up offering
/// $0.001 of notional and being refused `21706 invalid order base or quote amount` on every run.
fn derive_bid(
    market_index: i16,
    symbol: String,
    best_bid: f64,
    price_decimals: u32,
    size_decimals: u32,
    min_base: f64,
    min_quote: f64,
) -> std::result::Result<DerivedOrder, Box<dyn std::error::Error>> {
    let price_scale = 10f64.powi(price_decimals as i32);
    let size_scale = 10f64.powi(size_decimals as i32);

    // Floor to the tick grid so the price is representable, and stay strictly under the best bid:
    // a bid at or above it would cross the book (post-only would then be rejected, correctly).
    let price_real = ((best_bid * (1.0 - BID_DISTANCE)) * price_scale).floor() / price_scale;
    if !(price_real > 0.0 && price_real < best_bid) {
        return Err(format!(
            "derived bid {price_real} is not a resting price under best bid {best_bid}"
        )
        .into());
    }
    let price_ticks = u32::try_from((price_real * price_scale).round() as i64)?;

    // Smallest size that clears BOTH venue minimums at the derived price.
    let size_units = (((min_quote * QUOTE_HEADROOM) / price_real * size_scale).ceil())
        .max((min_base * size_scale).ceil())
        .max(1.0) as i64;
    let notional = size_units as f64 / size_scale * price_real;

    Ok(DerivedOrder {
        market_index,
        symbol,
        price_decimals,
        size_decimals,
        min_base,
        min_quote,
        best_bid,
        price_real,
        price_ticks,
        size_units,
        notional,
    })
}

fn print_derivation(derived: &DerivedOrder, source: &str) {
    let size_scale = 10f64.powi(derived.size_decimals as i32);
    println!("order derivation ({source}):");
    println!(
        "  market {} ({}), price_decimals {}, size_decimals {}",
        derived.market_index, derived.symbol, derived.price_decimals, derived.size_decimals
    );
    println!("  best bid {}", derived.best_bid);
    println!(
        "  bid {} ({:.2}% under best bid, {} ticks)",
        derived.price_real,
        100.0 * (derived.best_bid - derived.price_real) / derived.best_bid,
        derived.price_ticks
    );
    println!(
        "  size {} units = {} (min_base {}), notional ${:.2} (min_quote {})",
        derived.size_units,
        derived.size_units as f64 / size_scale,
        derived.min_base,
        derived.notional,
        derived.min_quote
    );
}

// ── 3. SubmitError: the tri-state rule, one arm per variant ──────────────────

/// What the caller should do next. Derived from the error variant, printed on every path, and used
/// by the dry run to show the decision table without inventing a network.
enum NextStep {
    /// Nothing reached the wire; the nonce was handed back. Resubmit the same transaction.
    ResubmitNow,
    /// The venue refused it. Resending the identical bytes cannot double-fill, but it cannot
    /// succeed either — fix the cause, then resubmit.
    FixCauseThenResubmit,
    /// A quota refusal (`23000`). Nothing was applied; wait for quota before the next submit.
    WaitOutQuota,
    /// `may_have_executed()` — reconcile before anything else, never blindly retry.
    ReconcileBeforeAnything,
    /// The session is shut down; build a new one.
    Stop,
}

/// Print what a failure means and what to do about it. One arm per variant, no catch-all: adding a
/// `SubmitError` variant must break this match rather than fall into "probably fine".
fn explain(err: &SubmitError) -> NextStep {
    match err {
        SubmitError::Rejected(message) => {
            println!("Rejected: {message}");
            println!(
                "  the venue answered and refused it: nothing executed. Safe to resubmit once the \
                 cause is fixed — size must clear min_base_amount and price*size must clear \
                 min_quote_amount, a post-only price must not cross, and order_expiry must be \
                 non-zero. The nonce was not consumed venue-side."
            );
            NextStep::FixCauseThenResubmit
        }
        SubmitError::RateLimited { code, message } => {
            println!("RateLimited {{ code: {code}, message: {message} }}");
            if *code == 23000 {
                println!(
                    "  `23000 Too Many Requests` is the venue's volume-quota refusal: nothing was \
                     applied. Wait — do not spin. `SubmitAck::volume_quota_remaining()` tells you \
                     the budget a previous ack reported, and `has_quota()` is the check to make \
                     before the next submit rather than after this one."
                );
            } else {
                println!(
                    "  a quota refusal (`{code}`): nothing was applied and the nonce was not \
                     consumed venue-side. Wait before the next submit."
                );
            }
            NextStep::WaitOutQuota
        }
        SubmitError::Ambiguous(message) => {
            println!(
                "Ambiguous: {message} (may_have_executed = {})",
                err.may_have_executed()
            );
            println!(
                "  the transaction was transmitted and no usable answer came back, so it may be \
                 live. Reconcile first: look for this client_order_index in accountActiveOrders \
                 (resting ⇒ cancel it) and then in order history (filled/cancelled ⇒ it executed \
                 and is gone). Resubmitting now is how a bot double-fills."
            );
            NextStep::ReconcileBeforeAnything
        }
        SubmitError::NotSent(message) => {
            println!("NotSent: {message}");
            println!(
                "  provably never transmitted — no frame was written or the write was refused — so \
                 the nonce was handed back. Safe to resubmit immediately."
            );
            NextStep::ResubmitNow
        }
        SubmitError::QueueFull { max } => {
            println!("QueueFull {{ max: {max} }}");
            println!(
                "  refused locally before a nonce was allocated: `max_in_flight` submissions were \
                 already outstanding. Nothing to clean up; retry when the in-flight burst drains."
            );
            NextStep::ResubmitNow
        }
        SubmitError::Closed => {
            println!("Closed");
            println!(
                "  `Session::shutdown()` ran, so nothing was sent and nothing more will be. Build a \
                 new session; do not retry on this one."
            );
            NextStep::Stop
        }
    }
}

// ── Ordinary order reads ─────────────────────────────────────────────────────

/// Every resting order on the account (all markets), following the cursor to the end.
async fn read_active(
    client: &LighterClient,
    account_index: i64,
) -> std::result::Result<Vec<Order>, Box<dyn std::error::Error>> {
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = client
            .get_account_active_orders(account_index, None, Some(100), cursor.as_deref())
            .await?;
        all.extend(page.items);
        cursor = page.cursor.and_then(|c| c.next).filter(|s| !s.is_empty());
        if cursor.is_none() {
            break;
        }
    }
    Ok(all)
}

/// The exchange `order_index` for our `client_order_index`, polled briefly: a create ack often
/// carries only a tx hash, and the cancel endpoint needs the exchange index.
async fn find_order_index(
    client: &LighterClient,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
    attempts: u32,
) -> Option<i64> {
    for _ in 0..attempts {
        if let Ok(page) = client
            .get_account_active_orders(account_index, Some(market_index as u32), Some(100), None)
            .await
        {
            if let Some(order) = page
                .items
                .iter()
                .find(|o| o.client_order_index == Some(client_order_index as u64))
            {
                return Some(order.order_index);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    None
}

// ── 4. Nonce progression, measured ───────────────────────────────────────────

/// One allocation, measured: what the shared allocator held before and after the submission, and
/// what the venue says its next nonce is. When `after == before + 1` exactly one value was issued;
/// when the venue's counter sits at `before + 1` the venue consumed exactly that value.
struct NonceTrace {
    step: &'static str,
    before: Option<i64>,
    after: Option<i64>,
    venue_next: Option<i64>,
}

impl NonceTrace {
    fn report(&self) {
        match (self.before, self.after) {
            (Some(before), Some(after)) if after == before + 1 => {
                println!(
                    "  {}: allocator issued {before} (stream now at {after})",
                    self.step
                );
                match self.venue_next {
                    Some(next) if next == before + 1 => println!(
                        "       venue next nonce {next} -> the venue consumed {before}: in step"
                    ),
                    Some(next) => println!(
                        "       venue next nonce {next}, expected {}: OUT OF STEP — the venue did \
                         not consume the issued nonce (refusal, or another writer on this key; \
                         call resync_nonce before the next order)",
                        before + 1
                    ),
                    None => println!("       venue nonce unreadable — cannot confirm consumption"),
                }
            }
            _ => println!(
                "  {}: allocator {:?} -> {:?} — not a single allocation (the stream was re-read)",
                self.step, self.before, self.after
            ),
        }
    }
}

fn print_nonce_progression(traces: &[NonceTrace]) {
    println!("measured nonce progression (allocator issued vs venue consumed):");
    if traces.is_empty() {
        println!("  (no submission was made)");
    }
    for trace in traces {
        trace.report();
    }
    println!(
        "  one stream shared by every task and both transports is what makes this comparison \
         meaningful: the allocator line and the venue line above should always agree, and an OUT \
         OF STEP line is a real finding (refusal, or a second writer on this key), not noise."
    );
}

// ── 2. Dry run ──────────────────────────────────────────────────────────────

/// No credentials, no dotenv, no network.
///
/// `Session::connect` is not offline-capable by design: it builds the signer tables, warms the HTTP
/// pool, seeds the nonce stream from `GET /nextNonce` and (with a `ws_url`) opens the order socket,
/// so a real `Session` cannot exist without a venue. The dry run therefore signs with the exact
/// components a session holds — a [`SignerClient`] and a [`NonceAllocator`] — which is the same
/// sign-and-number path `Session::submit` takes.
async fn dry_run_demo() -> std::result::Result<(), Box<dyn std::error::Error>> {
    println!("DRY_RUN: no credentials read, no dotenv, no network.");

    // A throwaway key stands in for the API key so nothing has to be configured.
    let private_key = hex_encode(&KeyManager::generate_schnorr().private_key_bytes());
    let identity = Identity {
        account_index: 0,
        api_key_index: 0,
        chain_id: CHAIN_ID_MAINNET,
    };

    let config = build_config(
        "https://mainnet.zklighter.elliot.ai".to_string(),
        None,
        private_key.clone(),
        identity,
        32,
        2,
    );
    println!("SessionConfig built from placeholders (note the redacted key):");
    println!("  {config:?}");

    let derived = derive_bid(
        0,
        "ETH".to_string(),
        DRY_BEST_BID,
        DRY_PRICE_DECIMALS,
        DRY_SIZE_DECIMALS,
        DRY_MIN_BASE,
        DRY_MIN_QUOTE,
    )?;
    print_derivation(
        &derived,
        "documented placeholders — the live path reads the same fields from the venue",
    );

    // The session's nonce stream, seeded as `Session::connect` would seed it.
    let allocator = NonceAllocator::seeded(DRY_NONCE);
    let nonce_before = allocator.peek();
    let nonce = allocator.reserve(async { Ok(DRY_NONCE) }).await?;

    let client_order_index = now_ms()?;
    let order_expiry = client_order_index + 10 * 60 * 1000;
    let mut order = CreateOrderTx::new(
        derived.market_index,
        client_order_index,
        derived.size_units,
        derived.price_ticks,
        false,                   // is_ask: false = buy
        ORDER_TYPE_LIMIT,        // limit
        TIME_IN_FORCE_POST_ONLY, // maker-only-safe: the venue refuses a crossing price, never takes
        false,                   // reduce_only
        0,                       // trigger price (limit orders must not set one)
        order_expiry,
    );

    let signer = SignerClient::new(
        &private_key,
        identity.account_index,
        identity.api_key_index,
        identity.chain_id,
    )?;
    let payload = signer.sign_tx(&mut order, nonce)?;
    println!("signed exactly as Session::submit signs (same SignerClient, same nonce):");
    println!(
        "  tx_hash  = {}",
        hex_encode(&order.message_hash(identity.chain_id))
    );
    println!(
        "  encoded  = {} bytes (signed JSON payload, the `tx_info` field of sendTx)",
        payload.to_string().len()
    );
    println!(
        "  nonce    = {nonce} consumed (allocator was at {nonce_before:?}, now at {:?})",
        allocator.peek()
    );
    println!(
        "  order    = post-only buy {} units @ {} ticks, client_order_index={client_order_index}, \
         order_expiry={order_expiry}",
        derived.size_units, derived.price_ticks
    );
    println!();
    println!("live path next: session.submit(&mut order).await, then the three failure outcomes:");
    let samples = [
        SubmitError::Rejected("order would cross the book".to_string()),
        SubmitError::RateLimited {
            code: 23000,
            message: "Too Many Requests!:  Not enough volume quota".to_string(),
        },
        SubmitError::Ambiguous("socket closed after the frame was written".to_string()),
    ];
    for sample in &samples {
        let _ = explain(sample);
    }
    println!("(the sample errors above are constructed for the table; nothing was sent)");
    Ok(())
}

// ── 3. Live cycle, through one session ──────────────────────────────────────

/// Where an ambiguous submission ended up, after reconciling.
enum Reconciled {
    /// Still resting as this exchange order index — the submit did execute.
    Resting(i64),
    /// Present in order history: it executed and then filled or was cancelled.
    LeftTheBook,
    /// No trace in active orders or history after polling.
    Unknown,
}

/// Reconcile an `Ambiguous` submission by its `client_order_index`, which the caller chose and can
/// therefore look for. A tx hash is not available on this path (that is exactly what was lost), so
/// identity is the client order index.
async fn reconcile(
    session: &Session,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
) -> std::result::Result<Reconciled, Box<dyn std::error::Error>> {
    let client = session.client();
    for _ in 0..8 {
        if let Ok(active) = read_active(client, account_index).await {
            if let Some(order) = active
                .iter()
                .find(|o| o.client_order_index == Some(client_order_index as u64))
            {
                return Ok(Reconciled::Resting(order.order_index));
            }
        }
        // History is where a filled or cancelled order shows up; activity on the venue can lag the
        // submit by a few hundred milliseconds, hence the polling.
        if let Ok(page) = client
            .get_account_inactive_orders(account_index, Some(market_index as u32), Some(50), None)
            .await
        {
            if page
                .items
                .iter()
                .any(|o| o.client_order_index == Some(client_order_index as u64))
            {
                return Ok(Reconciled::LeftTheBook);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    }
    Ok(Reconciled::Unknown)
}

/// Cancel our order through the same session (same nonce stream, same transport) and confirm it is
/// gone: absent from active orders, present in history.
async fn cancel_and_confirm(
    session: &Session,
    account_index: i64,
    market_index: i16,
    client_order_index: i64,
    known_index: Option<i64>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let target = match known_index {
        Some(index) => Some(index),
        None => {
            find_order_index(
                session.client(),
                account_index,
                market_index,
                client_order_index,
                10,
            )
            .await
        }
    };
    let Some(order_index) = target else {
        return Err(format!(
            "no active order with client_order_index={client_order_index} found to cancel"
        )
        .into());
    };

    // The cancel leaves through `session.client()`, which shares the session's nonce allocator, so
    // it cannot collide with anything else this session (or any clone of it) is submitting.
    let cancel = session
        .client()
        .cancel_order(market_index, order_index)
        .await?;
    let code = cancel["code"].as_i64().unwrap_or_default();
    if code != 200 {
        return Err(format!("cancel of order_index={order_index} answered code {code}").into());
    }
    println!("cancel: order_index={order_index} cancelled (code {code})");

    // Confirm: gone from active orders, present in history.
    let active = read_active(session.client(), account_index).await?;
    let still_live = active
        .iter()
        .any(|o| o.client_order_index == Some(client_order_index as u64));
    if still_live {
        return Err(format!(
            "order client_order_index={client_order_index} is still active after cancel — cancel \
             it by hand (the venue drops it at its order_expiry)"
        )
        .into());
    }
    let history = session
        .client()
        .get_account_inactive_orders(account_index, Some(market_index as u32), Some(50), None)
        .await?;
    match history
        .items
        .iter()
        .find(|o| o.client_order_index == Some(client_order_index as u64))
    {
        Some(order) => println!(
            "history: client_order_index={client_order_index} present as order_index={}, status={:?} \
             — the order is gone from the book",
            order.order_index, order.status
        ),
        None => println!(
            "history: client_order_index={client_order_index} not in the last 50 inactive orders yet \
             (it is absent from active orders, which is what matters)"
        ),
    }
    Ok(())
}

async fn live_cycle(
    session: &Session,
    account_index: i64,
    market_index: i16,
    traces: &mut Vec<NonceTrace>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    // ── Derive the order from the live market, never from constants ──────────
    let details = session
        .client()
        .get_order_book_details(market_index as u32)
        .await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(2));
    let size_decimals = u32::from(details.size_decimals.unwrap_or(4));
    let min_base: f64 = details
        .min_base_amount
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0);
    let min_quote: f64 = details
        .min_quote_amount
        .as_deref()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10.0);
    let book = session
        .client()
        .get_order_book_orders(market_index, 1)
        .await?;
    let best_bid: f64 = book
        .bids
        .first()
        .ok_or("no bids on this market")?
        .price
        .parse()?;
    let derived = derive_bid(
        market_index,
        details.symbol.clone().unwrap_or_else(|| "?".to_string()),
        best_bid,
        price_decimals,
        size_decimals,
        min_base,
        min_quote,
    )?;
    print_derivation(&derived, "live orderBookDetails + orderBookOrders");

    let client_order_index = now_ms()?;
    // The venue drops the order at this timestamp even if this process dies — the last line of
    // defence against a stranded resting order.
    let order_expiry = client_order_index + 10 * 60 * 1000;
    let mut order = CreateOrderTx::new(
        derived.market_index,
        client_order_index,
        derived.size_units,
        derived.price_ticks,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_POST_ONLY,
        false,
        0,
        order_expiry,
    );
    println!(
        "submit: post-only buy {} units @ {} ticks, client_order_index={client_order_index}, \
         order_expiry={order_expiry}",
        derived.size_units, derived.price_ticks
    );

    // ── Submit through the session, measuring the nonce it consumes ──────────
    let before = session.nonces().peek();
    let outcome = session.submit(&mut order).await;
    let after = session.nonces().peek();
    let venue_next = session.client().get_nonce().await.ok();
    traces.push(NonceTrace {
        step: "submit",
        before,
        after,
        venue_next,
    });

    match outcome {
        Ok(ack) => {
            println!(
                "ack: transport={} tx_hash={}",
                ack.transport,
                if ack.tx_hash.is_empty() {
                    "<not reported>"
                } else {
                    ack.tx_hash.as_str()
                }
            );
            println!(
                "     volume_quota_remaining={:?} has_quota={} predicted_execution_time_ms={:?}",
                ack.volume_quota_remaining(),
                ack.has_quota(),
                ack.predicted_execution_time_ms()
            );
            let from_ack = ack.raw["order_index"]
                .as_i64()
                .or(ack.raw["index"].as_i64());

            // ── Cancel through the same session ─────────────────────────────
            let before = session.nonces().peek();
            let cancelled = cancel_and_confirm(
                session,
                account_index,
                market_index,
                client_order_index,
                from_ack,
            )
            .await;
            let after = session.nonces().peek();
            let venue_next = session.client().get_nonce().await.ok();
            traces.push(NonceTrace {
                step: "cancel",
                before,
                after,
                venue_next,
            });
            cancelled?;
            Ok(())
        }
        Err(err) => match explain(&err) {
            NextStep::ReconcileBeforeAnything => {
                println!(
                    "reconcile: looking for client_order_index={client_order_index} in active \
                         orders, then history…"
                );
                match reconcile(session, account_index, market_index, client_order_index).await? {
                    Reconciled::Resting(order_index) => {
                        println!(
                            "reconcile: order is resting as order_index={order_index} — the \
                                 ambiguous submit did execute. Cancelling it."
                        );
                        cancel_and_confirm(
                            session,
                            account_index,
                            market_index,
                            client_order_index,
                            Some(order_index),
                        )
                        .await?;
                        Ok(())
                    }
                    Reconciled::LeftTheBook => {
                        println!(
                            "reconcile: the order is in history (filled or cancelled) — it \
                                 executed and is not resting. Nothing to cancel."
                        );
                        Ok(())
                    }
                    Reconciled::Unknown => Err(format!(
                        "ambiguous submit for client_order_index={client_order_index} left no \
                             trace in active orders or history: state unknown. Do not resubmit. \
                             Check order history and GetTransaction for this account before the \
                             next order"
                    )
                    .into()),
                }
            }
            NextStep::FixCauseThenResubmit
            | NextStep::WaitOutQuota
            | NextStep::ResubmitNow
            | NextStep::Stop => {
                println!(
                    "outcome: nothing was applied to the account, so this run placed no order. \
                     Follow the guidance above, then resubmit."
                );
                Err(format!("submit did not place an order: {err}").into())
            }
        },
    }
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // GATE — first statements of `main`, before dotenv, credential reads and client construction:
    // RUN_LIVE_ORDERS=1|true (case-insensitive) is what makes a real order possible, and DRY_RUN is
    // what keeps the offline path offline.
    let run_live = env_truthy("RUN_LIVE_ORDERS");
    let dry_run = env_truthy("DRY_RUN");

    if dry_run {
        return dry_run_demo().await;
    }
    if !run_live {
        println!(
            "Session quickstart: DRY_RUN=1 signs one order offline and prints its hash, size and \
             nonce (no credentials needed). RUN_LIVE_ORDERS=true places one derived post-only bid, \
             cancels it through the same session and prints the measured nonce progression."
        );
        return Ok(());
    }

    dotenv::dotenv().ok();

    let base_url = env_or("BASE_URL", "https://mainnet.zklighter.elliot.ai");
    let identity = Identity {
        account_index: std::env::var("ACCOUNT_INDEX")?.parse()?,
        api_key_index: std::env::var("API_KEY_INDEX")?.parse()?,
        chain_id: std::env::var("LIGHTER_CHAIN_ID")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(CHAIN_ID_MAINNET),
    };
    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let market_index: i16 = env_or("ORDER_BOOK_INDEX", "0").parse()?;
    // `WS_URL=none` submits over REST only; otherwise the order socket URL is derived from the REST
    // host, which is what a latency-sensitive bot wants.
    let ws_env = std::env::var("WS_URL").ok();
    let ws_url = match ws_env.as_deref() {
        Some(value) if value.is_empty() || value.eq_ignore_ascii_case("none") => None,
        Some(url) => Some(url.to_string()),
        None => Some(CombinedClient::derive_ws_url(&base_url)),
    };

    let config = build_config(base_url, ws_url, private_key, identity, 32, 2);
    println!(
        "connecting a session (signer warmup, HTTP warmup, nonce seed, {}):",
        if config.ws_url.is_some() {
            "order socket"
        } else {
            "REST-only submissions"
        }
    );
    let session = Session::connect(config).await?;
    println!("session ready: {session:?}");

    let mut traces = Vec::new();
    let outcome = live_cycle(&session, identity.account_index, market_index, &mut traces).await;

    // Printed on every path: how many orders rest now, then what the nonce stream did.
    match read_active(session.client(), identity.account_index).await {
        Ok(active) => println!("active_total={}", active.len()),
        Err(error) => println!("active_total=unknown ({error})"),
    }
    print_nonce_progression(&traces);
    session.shutdown();
    outcome
}
