//! Live WebSocket order smoke test: place one post-only order, cancel it, prove it is gone.
//!
//! This is the end-to-end proof of the **signed WebSocket order path** — [`SignerClient`] →
//! [`WsTradeClient`] (nonce block, inline signing) → [`WsOrderClient`] (one `jsonapi/sendtx` frame)
//! → reconciliation over REST. The rest of `examples/` either stops at signing or uses the REST
//! submit path; this is the only place the WS trading path is exercised against a sequencer.
//!
//! **Never executed against a live host by its author.** It was written on a machine where Lighter's
//! API hosts are unreachable (mainnet 403, testnet 502 through CloudFront), so it is compiled,
//! clippy-clean and dry-run verified only. Treat the live path as unverified until a human has run
//! it once against testnet and seen `CLEAN`.
//!
//! # Gated: nothing happens unless `LIVE_SMOKE=yes`
//!
//! Without `LIVE_SMOKE=yes` (exactly, lower case) the example prints the plan it *would* execute
//! and exits 0. No socket is opened, no REST call is made and nothing is transmitted; the only work
//! it does is local signing (when a key is present), so the key and the transaction builder get
//! exercised without a network. It therefore runs green with no credentials:
//!
//! ```text
//! cargo run -p api-client --example ws_live_smoke
//! ```
//!
//! # What a live run does
//!
//! 1. reads the market's `price_decimals` / `size_decimals` / minimums over REST;
//! 2. converts the human-supplied `SMOKE_PRICE` / `SMOKE_SIZE` into protocol integers;
//! 3. seeds the nonce allocator from `/nextNonce`, connects the WebSocket, submits **one**
//!    `CreateOrder` (type 14) as a **post-only limit** order;
//! 4. optionally (`SMOKE_BATCH=<n>`) submits n more as one `jsonapi/sendtxbatch` frame;
//! 5. reads `accountActiveOrders`, cancels every order **this run created** (matched by
//!    `client_order_index`, never by parsing a submit reply), and re-reads until they are gone;
//! 6. prints `CLEAN`, `REFUSED` or `DIRTY` from the **recorded submission outcomes** and exits
//!    non-zero unless the run is clean (or, for a refusal only, unless `SMOKE_ALLOW_REFUSAL=1`).
//!
//! `CLEAN` claims exactly one thing: **no order attributable to this run is live now.** It is not a
//! claim that nothing filled, and it cannot launder an unknown submit outcome — a frame that was
//! transmitted without a reply can become visible *after* the final read, so that case is reported
//! as unverified and exits non-zero. A fill (visible in the order-history lines) is likewise dirty:
//! a human has to look at the position. `CLEAN` is only printed when a submission was **accepted**
//! with a tx hash: "nothing is live" is also true of an order the venue never accepted.
//!
//! `REFUSED` is the other half of that claim. When the venue answers with a rejection code
//! ([`WsOrderError::Server`] — `[21739]` not enough margin, `[21706]` below the minimum, `[62007]`,
//! `[23000]`, …) the frame *was* signed and transported, then refused. Transport and signing are
//! proven; **acceptance is not** — nothing rested, so nothing can be cancelled and the end-to-end
//! order path is unproven. That is reported as its own verdict, with the code and the no-live-order
//! evidence, and it exits non-zero unless the operator sets `SMOKE_ALLOW_REFUSAL=1` to say that a
//! transported-but-refused run may pass (which still prints that acceptance is unproven).
//!
//! # Environment
//!
//! | variable | default | meaning |
//! |---|---|---|
//! | `LIVE_SMOKE` | unset | must be exactly `yes` to do anything but print the plan |
//! | `LIGHTER_NETWORK` | `testnet` | `mainnet` / `testnet` / `robinhood` / `robinhood-testnet`. Supplies the host **and** the L2 signing chain id from one source ([`signer::Network`]) |
//! | `SMOKE_MARKET` | `0` | market index |
//! | `SMOKE_SIDE` | `buy` | `buy` (bid below the market) or `sell` (ask above it) |
//! | `SMOKE_PRICE` | — | **required live.** Human decimal price, e.g. `1500.25`. Never derived from market data |
//! | `SMOKE_SIZE` | — | **required live.** Human decimal base size, e.g. `0.01` |
//! | `SMOKE_ALLOW_REFUSAL` | unset | must be exactly `1` to let a venue **refusal** exit 0. The run still prints that acceptance is unproven; without it a refusal exits non-zero |
//! | `SMOKE_BATCH` | unset | `yes` (=2) or a count up to 50: fire that many orders in one batch frame (still needs `LIVE_SMOKE=yes`) |
//! | `API_PRIVATE_KEY` | — | **required live.** Never printed |
//! | `ACCOUNT_INDEX` | — | **required live** |
//! | `API_KEY_INDEX` | — | **required live** |
//!
//! `.env` in the working directory is loaded first, exactly like the other examples. Set the three
//! credentials together or not at all.
//!
//! # Why it is shaped this way
//!
//! * **Fail closed.** The gate is a positive, exact match on `yes`; anything else — unset, `1`,
//!   `true` — only prints.
//! * **No auto-pricing.** The price comes from `SMOKE_PRICE`, never from the book. A human picking a
//!   deliberately non-marketable price is far safer than a heuristic, and the order is sent
//!   **post-only**, so if the price *does* cross the exchange rejects it instead of filling it. The
//!   only failure mode of a bad price is a rejection.
//! * **`price × size ≥ $10`.** Lighter rejects smaller orders (`[21706]`), and a rejected order
//!   teaches us nothing about the submit path. Checked here before anything connects, so a typo
//!   costs a second, not a round trip.
//! * **`order_expiry` = now + 10 minutes.** The exchange drops the order on its own, so even
//!   `kill -9` (or a dead network, or a crashed cleanup) cannot leave an order resting.
//! * **Self-cleaning.** The submit reply is only ever used for printing. The client order index is
//!   generated locally and stored before submission, which is what makes the order findable after a
//!   timeout.
//! * **No resubmit on an unknown outcome.** If a submit fails with
//!   [`WsTradeError::may_have_executed`], the example says so and goes straight to verification — a
//!   resend is a *new* order and can double-fill.
//! * **One instance at a time.** The client order index is derived from the clock, which is unique
//!   per run but not across concurrent processes; do not run this alongside another process trading
//!   the same `(account, api key)` pair.
//! * **Never prints secrets.** Account index, API key index, network, host, tx hashes only. Not the
//!   key, not an auth token, not a signature.
//!
//! ```text
//! LIVE_SMOKE=yes LIGHTER_NETWORK=testnet SMOKE_MARKET=0 SMOKE_PRICE=1500 SMOKE_SIZE=0.01 \
//!   cargo run -p api-client --example ws_live_smoke
//! ```

use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use api_client::constants::{
    MAX_CLIENT_ORDER_INDEX, MIN_CLIENT_ORDER_INDEX, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{CancelOrderTx, CreateOrderTx};
use api_client::{
    LighterClient, NonceAllocator, Order, SignerClient, TxInfo, WsOrderClient, WsOrderError,
    WsTradeClient, WsTradeError,
};
use signer::Network;

/// Lighter's minimum order value, `$10` of quote currency.
const MIN_QUOTE_MICRO: i128 = 10 * MICRO;
/// Fixed-point resolution used for every notional / minimum comparison. USDC is 6-decimal, and no
/// market metadata carries more, so 6 is exact rather than approximate.
const MICRO: i128 = 1_000_000;
/// Deployment used when `LIGHTER_NETWORK` is unset. Testnet on purpose: the default must never be
/// the deployment that holds real money.
const DEFAULT_NETWORK: &str = "testnet";
/// How far ahead the resting order's expiry is set. The exchange drops the order at that timestamp
/// even if this process dies, which is the last line of defence against a stranded order. Ten
/// minutes matches the SDK's default transaction expiry.
const ORDER_EXPIRY_MS: i64 = 10 * 60 * 1000;
/// Rounds of (wait → read → cancel) before the run is declared dirty.
/// The exchange's cap on one `jsonapi/sendtxbatch` frame.
const BATCH_LIMIT: u8 = 50;

const CANCEL_ROUNDS: u32 = 4;
/// Wait between a cancel and the re-read. A submission that was just rejected/queued needs a moment
/// before `accountActiveOrders` reflects it; reading too eagerly would call a live order clean.
const CANCEL_SETTLE: Duration = Duration::from_millis(750);

// ─────────────────────────────────────────────────────────────────────────
// Configuration
// ─────────────────────────────────────────────────────────────────────────

/// Trading credentials. Deliberately not `Debug`/`Display`: nothing in this file may print them.
struct Credentials {
    private_key: String,
    account_index: i64,
    api_key_index: u8,
}

impl Credentials {
    /// All three variables or none of them. A half-configured environment is an error rather than a
    /// silent fallback, because the fallback would be "use the wrong account".
    fn from_env() -> Result<Option<Self>, String> {
        let key = env_var("API_PRIVATE_KEY");
        let account = env_var("ACCOUNT_INDEX");
        let key_index = env_var("API_KEY_INDEX");
        match (key, account, key_index) {
            (None, None, None) => Ok(None),
            (Some(private_key), Some(account), Some(key_index)) => Ok(Some(Self {
                private_key,
                account_index: account
                    .parse()
                    .map_err(|_| "ACCOUNT_INDEX must be an integer".to_string())?,
                api_key_index: key_index
                    .parse()
                    .map_err(|_| "API_KEY_INDEX must be an integer 0..=254".to_string())?,
            })),
            _ => Err(
                "set API_PRIVATE_KEY, ACCOUNT_INDEX and API_KEY_INDEX together, or none of them"
                    .to_string(),
            ),
        }
    }
}

/// Everything read from the environment, resolved once so nothing is re-read mid-run.
struct Config {
    live: bool,
    network: Network,
    /// Protocol market index, validated up front so no later conversion can silently become 0.
    market: i16,
    /// The same index as the REST calls need it. Derived once, from the validated `market`.
    market_id: u32,
    is_ask: bool,
    price: Option<String>,
    size: Option<String>,
    /// Set by `SMOKE_ALLOW_REFUSAL=1`: a venue **refusal** exits 0. It changes the exit code only;
    /// acceptance stays unproven and the output says so either way.
    allow_refusal: bool,
    batch: usize,
    credentials: Option<Credentials>,
    client_order_index: i64,
}

impl Config {
    fn from_env() -> Result<Self, String> {
        // Exact match on purpose: `LIVE_SMOKE=1` / `LIVE_SMOKE=true` must not trade.
        let live = env_var("LIVE_SMOKE").as_deref() == Some("yes");

        let name = env_var("LIGHTER_NETWORK").unwrap_or_else(|| DEFAULT_NETWORK.to_string());
        let network = Network::from_name(&name).ok_or_else(|| {
            format!(
                "LIGHTER_NETWORK={name} is not a known deployment (expected one of: {})",
                Network::all()
                    .iter()
                    .map(|n| n.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;

        let market = match env_var("SMOKE_MARKET") {
            Some(raw) => raw
                .parse::<i16>()
                .map_err(|_| format!("SMOKE_MARKET={raw} is not a market index"))?,
            None => 0,
        };
        // Checked here rather than at the first REST call: an invalid index must fail before
        // anything connects, and a later narrowing conversion must never fall back to market 0.
        api_client::validation::market_index(market)
            .map_err(|error| format!("SMOKE_MARKET: {error}"))?;
        let market_id =
            u32::try_from(market).map_err(|_| format!("SMOKE_MARKET={market} is negative"))?;

        let is_ask = match env_var("SMOKE_SIDE").as_deref() {
            None | Some("buy") => false,
            Some("sell") => true,
            Some(other) => return Err(format!("SMOKE_SIDE={other} must be `buy` or `sell`")),
        };

        Ok(Self {
            live,
            network,
            market,
            market_id,
            is_ask,
            price: env_var("SMOKE_PRICE"),
            size: env_var("SMOKE_SIZE"),
            // Exact match, like `LIVE_SMOKE`: a typo must not silently decide whether a refusal
            // fails the run, so anything that is not `1` is an error rather than "off".
            allow_refusal: match env_var("SMOKE_ALLOW_REFUSAL").as_deref() {
                None => false,
                Some("1") => true,
                Some(other) => {
                    return Err(format!(
                        "SMOKE_ALLOW_REFUSAL={other} must be exactly `1` (or unset); it decides \
                         whether a venue refusal fails the run"
                    ))
                }
            },
            batch: match env_var("SMOKE_BATCH").as_deref() {
                None | Some("no") => 0,
                Some("yes") => 2,
                Some(n) => n
                    .parse::<usize>()
                    .map_err(|_| format!("SMOKE_BATCH={n} must be `yes` or a count 0..=50"))?,
            },
            credentials: Credentials::from_env()?,
            client_order_index: next_client_order_index()?,
        })
    }
}

fn env_var(name: &str) -> Option<String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        _ => None,
    }
}

/// A client order index this run owns, so the order can be found again without trusting — or
/// parsing — the submit reply. Milliseconds since the epoch: unique per run, well inside the
/// protocol's `1..=2^48-1` range.
///
/// One value per order sent (the single order plus each batch order) is reserved, so the caller can
/// derive the others by adding an offset.
fn next_client_order_index() -> Result<i64, String> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("system clock is before the epoch: {error}"))?
        .as_millis();
    let index =
        i64::try_from(millis).map_err(|_| "system clock is too far in the future".to_string())?;
    if !(MIN_CLIENT_ORDER_INDEX..=MAX_CLIENT_ORDER_INDEX - BATCH_LIMIT as i64).contains(&index) {
        return Err(format!(
            "generated client_order_index {index} is outside {MIN_CLIENT_ORDER_INDEX}..={MAX_CLIENT_ORDER_INDEX}"
        ));
    }
    Ok(index)
}

// ─────────────────────────────────────────────────────────────────────────
// Small numeric helpers — all integer, no floats anywhere near a price
// ─────────────────────────────────────────────────────────────────────────

/// Parse a non-negative human decimal (`"1500.25"`) into a fixed-point integer with `decimals`
/// places. Pure integer arithmetic so `0.1 + 0.2` style error cannot reach a signed transaction.
fn parse_scaled(raw: &str, decimals: u32) -> Result<i64, String> {
    let text = raw.trim();
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (text, ""),
    };
    let whole = if whole.is_empty() { "0" } else { whole };
    if !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(format!("`{raw}` is not a non-negative decimal number"));
    }
    let width = decimals as usize;
    if fraction.len() > width {
        return Err(format!(
            "`{raw}` has more than {decimals} decimal places, which this field cannot represent"
        ));
    }

    let mut padded = String::with_capacity(whole.len() + width);
    padded.push_str(whole);
    padded.push_str(fraction);
    for _ in 0..width - fraction.len() {
        padded.push('0');
    }

    let digits = padded.trim_start_matches('0');
    if digits.is_empty() {
        return Ok(0);
    }
    digits
        .parse::<i64>()
        .map_err(|_| format!("`{raw}` is too large for a signed 64-bit integer"))
}

/// Render micro-units as a decimal string (`12345678` -> `"12.345678"`).
fn fmt_micro(value: i128) -> String {
    format!("{}.{:06}", value / MICRO, (value % MICRO).abs())
}

fn now_ms() -> Result<i64, std::time::SystemTimeError> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64)
}

/// `price × size` in micro-USDC, refusing anything below Lighter's `$10` floor.
///
/// Runs offline. That is the point: a bad price must be caught before anything connects, and the
/// check must not depend on the market data it is meant to be independent of.
fn notional_micro(price: &str, size: &str) -> Result<i128, String> {
    let price_micro = parse_scaled(price, 6).map_err(|error| format!("SMOKE_PRICE: {error}"))?;
    let size_micro = parse_scaled(size, 6).map_err(|error| format!("SMOKE_SIZE: {error}"))?;
    if price_micro <= 0 {
        return Err(format!("SMOKE_PRICE={price} must be greater than zero"));
    }
    if size_micro <= 0 {
        return Err(format!("SMOKE_SIZE={size} must be greater than zero"));
    }

    let quote = i128::from(price_micro) * i128::from(size_micro) / MICRO;
    if quote < MIN_QUOTE_MICRO {
        return Err(format!(
            "price {price} × size {size} = {} USDC, below Lighter's {} USDC minimum order value; \
             raise SMOKE_SIZE or SMOKE_PRICE (the order would be rejected [21706] with nothing \
             learned about the submit path)",
            fmt_micro(quote),
            fmt_micro(MIN_QUOTE_MICRO)
        ));
    }
    Ok(quote)
}

fn describe(value: Option<&str>, variable: &str) -> String {
    match value {
        Some(value) => format!("{value}  (from {variable})"),
        None => format!("(unset — {variable} is required for a live run)"),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Reporting
// ─────────────────────────────────────────────────────────────────────────

fn print_banner(config: &Config, quote: Option<i128>) {
    println!("──────────────────────────────────────────────────────────────────────────");
    if config.live {
        println!(" Lighter WebSocket order smoke test — LIVE (real order, self-cleaning)");
    } else {
        println!(" Lighter WebSocket order smoke test — DRY RUN (nothing will be sent)");
    }
    println!("──────────────────────────────────────────────────────────────────────────");
    println!("  network          {}", config.network.name());
    println!("  L2 chain id      {}", config.network.chain_id());
    println!("  api host         {}", config.network.api_base_url());
    println!("  ws url           {}", config.network.ws_url());
    println!(
        "  account          {}",
        match &config.credentials {
            Some(credentials) => format!(
                "account_index={} api_key_index={} key=present (never printed)",
                credentials.account_index, credentials.api_key_index
            ),
            None => "(no credentials — API_PRIVATE_KEY / ACCOUNT_INDEX / API_KEY_INDEX are unset)"
                .to_string(),
        }
    );
    println!("  market           {}", config.market);
    println!(
        "  side             {}",
        if config.is_ask {
            "SELL (ask, post-only)"
        } else {
            "BUY (bid, post-only)"
        }
    );
    println!(
        "  price            {}",
        describe(config.price.as_deref(), "SMOKE_PRICE")
    );
    println!(
        "  size             {}",
        describe(config.size.as_deref(), "SMOKE_SIZE")
    );
    match quote {
        Some(quote) => println!(
            "  notional         {} USDC (clears the {} minimum)",
            fmt_micro(quote),
            fmt_micro(MIN_QUOTE_MICRO)
        ),
        None => println!(
            "  notional         unknown until SMOKE_PRICE and SMOKE_SIZE are both set (live needs both)"
        ),
    }
    println!("  order type       limit / post-only / order expiry now+10min");
    println!(
        "  client order idx {}  (generated: the order is found again by this, never by the reply)",
        config.client_order_index
    );
    if config.allow_refusal {
        println!(
            "  refusal policy   SMOKE_ALLOW_REFUSAL=1: a venue refusal exits 0 (acceptance stays unproven)"
        );
    }
    println!(
        "  batch            {}",
        if config.batch > 0 {
            format!(
                "{} more orders in one jsonapi/sendtxbatch frame",
                config.batch
            )
        } else {
            "off (SMOKE_BATCH=<n> adds it, still behind LIVE_SMOKE)".to_string()
        }
    );
}

/// The dry-run body: what a live run would do, in order, with no side effect of any kind.
fn report_plan(config: &Config) {
    println!("  would do         1) GET /nextNonce and seed the nonce allocator");
    println!("                   2) connect {}", config.network.ws_url());
    println!(
        "                   3) sign one CreateOrder (tx type {}) and send one jsonapi/sendtx frame",
        api_client::constants::TX_TYPE_L2_CREATE_ORDER
    );
    if config.batch > 0 {
        println!(
            "                   4) sign {} more CreateOrder txs and send one jsonapi/sendtxbatch frame",
            config.batch
        );
    }
    println!(
        "                   {}) GET /accountActiveOrders, cancel every order with client_order_index {}..={}",
        if config.batch > 0 { 5 } else { 4 },
        config.client_order_index,
        config.client_order_index + config.batch as i64
    );
    println!(
        "                   {}) re-read, print CLEAN or DIRTY, exit non-zero unless clean",
        if config.batch > 0 { 6 } else { 5 }
    );
    println!();
    report_offline_signing(config);
    println!();
    println!(
        "LIVE_SMOKE is not exactly `yes`: no socket was opened and no order was transmitted (the \
         offline signing above is local only)."
    );
    println!("To run it for real, pick a price that cannot trade and a size worth at least $10:");
    println!(
        "  LIVE_SMOKE=yes SMOKE_PRICE=<non-marketable price> SMOKE_SIZE=<size> \\\n    cargo run -p api-client --example ws_live_smoke"
    );
}

/// Prove the key loads and the two batch orders can be built and signed **offline** — the only
/// demonstration of the batch path that is safe without a sequencer.
fn report_offline_signing(config: &Config) {
    let Some(credentials) = &config.credentials else {
        println!("  offline sign     skipped (no API_PRIVATE_KEY)");
        return;
    };
    let signer = match SignerClient::new(
        &credentials.private_key,
        credentials.account_index,
        credentials.api_key_index,
        config.network.chain_id(),
    ) {
        Ok(signer) => signer,
        Err(error) => {
            println!("  offline sign     FAILED to load the key: {error}");
            return;
        }
    };

    // Dummy price/size: these transactions are signed and thrown away, so they never have to be
    // marketable — only valid enough to pass `validate()`.
    for offset in 1..=2 {
        let mut demo = CreateOrderTx::new(
            config.market,
            config.client_order_index + offset,
            1,
            1,
            config.is_ask,
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            config.client_order_index.max(1) + ORDER_EXPIRY_MS,
        );
        match signer.sign_tx(&mut demo, 0) {
            Ok(json) => println!(
                "  offline sign     batch[{}] tx_type={} fields={} sig_b64_len={} (never sent)",
                offset - 1,
                demo.tx_type(),
                json.as_object().map_or(0, serde_json::Map::len),
                json.get("Sig")
                    .and_then(serde_json::Value::as_str)
                    .map_or(0, str::len)
            ),
            Err(error) => println!("  offline sign     batch[{}] FAILED: {error}", offset - 1),
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Live path
// ─────────────────────────────────────────────────────────────────────────

/// What is known about one submission. Decided once, at the only moment the information exists.
#[derive(Clone)]
enum Outcome {
    /// The exchange acknowledged the submission with a hash: the order is live, or already gone.
    Accepted { hash: String },
    /// The reply never arrived. The exchange may be holding the order.
    Unknown { detail: String },
    /// The exchange answered and **refused** the transaction with a code. The frame was signed and
    /// transported, so transport works — but nothing rested, so acceptance is unproven. Kept
    /// separate from [`Outcome::Rejected`] because it is the one outcome that proves half the path
    /// and, if it slips through as "no order is live", reads exactly like a success.
    Refused { code: String, message: String },
    /// Provably not accepted: the frame was never transmitted. Nothing reached the venue and
    /// nothing was learned about submission.
    Rejected { detail: String },
}

impl Outcome {
    /// Classify a submission error. [`WsTradeError::may_have_executed`] decides between "reconcile"
    /// and "nothing to reconcile"; a [`WsOrderError::Server`] refusal is pulled out first because it
    /// is the exchange's own answer, not a transport failure.
    fn from_error(error: &WsTradeError) -> Self {
        match error {
            WsTradeError::Transport(WsOrderError::Server { code, message }) => Self::Refused {
                code: code.clone(),
                message: message.clone(),
            },
            other if other.may_have_executed() => Self::Unknown {
                detail: other.to_string(),
            },
            other => Self::Rejected {
                detail: other.to_string(),
            },
        }
    }

    fn report(&self, label: &str, client_order_index: i64) {
        match self {
            Self::Accepted { hash } => {
                println!("  {label:<9} coi={client_order_index} accepted: tx={hash}")
            }
            Self::Unknown { detail } => {
                println!("  {label:<9} coi={client_order_index} OUTCOME UNKNOWN: {detail}");
                println!(
                    "            not resubmitted — a resend is a new order and can double-fill. \
                     Verifying what the exchange actually holds."
                );
            }
            Self::Refused { code, message } => println!(
                "  {label:<9} coi={client_order_index} TRANSPORTED THEN REFUSED [{code}]: {message} \
                 — nothing rested, so acceptance is unproven"
            ),
            Self::Rejected { detail } => {
                println!("  {label:<9} coi={client_order_index} not accepted: {detail}");
            }
        }
    }
}

/// One venue refusal, kept with the exchange's own words so the verdict can name the code.
struct Refusal {
    client_order_index: i64,
    code: String,
    message: String,
}

/// What the exchange said about this run's submissions, tallied as each one is reported.
///
/// The verdict reads this tally instead of inferring the outcome from what happens to be live
/// afterwards: an order the venue refused leaves nothing live, and "nothing is live" is precisely
/// the shape that used to be reported as a clean success.
#[derive(Default)]
struct Submissions {
    /// Orders acknowledged with a tx hash: acceptance is proven, whatever happened next.
    accepted: usize,
    /// Orders the venue refused with a code: transported, refused, acceptance unproven.
    refused: Vec<Refusal>,
    /// Submissions whose reply never arrived: the venue may be holding the order.
    unknown: usize,
    /// Submissions that provably never reached the wire, and were not refusals.
    unreachable: usize,
}

impl Submissions {
    /// Print one submission outcome and record it, so a printed line can never disagree with the
    /// verdict that ends the run.
    fn record(&mut self, outcome: Outcome, label: &'static str, client_order_index: i64) {
        outcome.report(label, client_order_index);
        match outcome {
            Outcome::Accepted { .. } => self.accepted += 1,
            Outcome::Unknown { .. } => self.unknown += 1,
            Outcome::Rejected { .. } => self.unreachable += 1,
            Outcome::Refused { code, message } => self.refused.push(Refusal {
                client_order_index,
                code,
                message,
            }),
        }
    }
}

/// The run's verdict, which alone decides the exit code. Derived from the recorded submission
/// outcomes as well as from what is still live — "nothing is live" is not the same claim as "it was
/// accepted, rested and was cancelled".
enum Verdict {
    /// Accepted with a tx hash, verified gone from `accountActiveOrders`, and the history shows it
    /// cancelled with zero fill. The signed WebSocket order path is proven end to end.
    Proven,
    /// Signed and transported, then refused by the venue with `code`. Transport and signing are
    /// proven; **acceptance is not**. Fails the run unless `SMOKE_ALLOW_REFUSAL=1` says otherwise.
    Refused { code: String },
    /// Every submission provably never reached the wire, so the run proves nothing about the path.
    NotSubmitted { count: usize },
    /// Still live, unreadable, filled, unknown, or unattributable: a human must look.
    Dirty,
}

/// Owns everything a re-seed needs, so the allocator can fetch a fresh nonce after an ambiguous
/// failure without borrowing the `LighterClient` (which is not `Clone`).
///
/// Holding the key here is unavoidable: a seed source is `'static` and the transport has no HTTP
/// client. It is never printed.
struct ReseedSource {
    base_url: String,
    private_key: String,
    account_index: i64,
    api_key_index: u8,
    chain_id: u32,
}

/// Build the REST client and the WS trading client, seeded with the exchange's current nonce.
async fn connect_trade(
    config: &Config,
    credentials: &Credentials,
) -> Result<(LighterClient, WsTradeClient), Box<dyn Error>> {
    let network = config.network;
    let client = LighterClient::for_network(
        network,
        &credentials.private_key,
        credentials.account_index,
        credentials.api_key_index,
    )?;
    let next_nonce = client.get_nonce().await?;
    println!("  nonce            seeded from /nextNonce: next={next_nonce}");

    let signer = SignerClient::new(
        &credentials.private_key,
        credentials.account_index,
        credentials.api_key_index,
        network.chain_id(),
    )?;
    let ws = WsOrderClient::connect(network.ws_url()).await?;
    println!(
        "  websocket        connected ({} pending)",
        ws.pending_requests()
    );

    let reseed = Arc::new(ReseedSource {
        base_url: network.api_base_url().to_string(),
        private_key: credentials.private_key.clone(),
        account_index: credentials.account_index,
        api_key_index: credentials.api_key_index,
        chain_id: network.chain_id(),
    });
    // The seed source matters: an ambiguous submit failure invalidates the allocator, and the next
    // send is the *cancel*, which must not reuse a nonce or skip one.
    let trade = WsTradeClient::new(signer, ws, Arc::new(NonceAllocator::seeded(next_nonce)))
        .with_seed_source(move || {
            let reseed = Arc::clone(&reseed);
            async move {
                let client = LighterClient::new(
                    reseed.base_url.clone(),
                    &reseed.private_key,
                    reseed.account_index,
                    reseed.api_key_index,
                    reseed.chain_id,
                )?;
                client.get_nonce().await
            }
        });

    Ok((client, trade))
}

/// Convert the human decimal price/size into a post-only `CreateOrderTx`, using the market's own
/// decimals, and re-check the exchange's per-market minimums on the way.
async fn prepare_order(
    client: &LighterClient,
    config: &Config,
    price: &str,
    size: &str,
    client_order_index: i64,
    order_expiry: i64,
) -> Result<CreateOrderTx, Box<dyn Error>> {
    let details = client.get_order_book_details(config.market_id).await?;
    let price_decimals = u32::from(details.price_decimals.unwrap_or(2));
    let size_decimals = u32::from(details.size_decimals.unwrap_or(4));
    println!(
        "  market           {} ({}) price_decimals={price_decimals} size_decimals={size_decimals}",
        config.market,
        details.symbol.as_deref().unwrap_or("unnamed market")
    );

    // Per-market minimums, compared at 6 decimals so they never depend on this market's own scale.
    if let Some(minimum) = details.min_quote_amount.as_deref() {
        let minimum = parse_scaled(minimum, 6)
            .map_err(|error| format!("market min_quote_amount: {error}"))?;
        let notional = notional_micro(price, size)?;
        if notional < i128::from(minimum) {
            return Err(format!(
                "notional {} USDC is below this market's min_quote_amount {} USDC",
                fmt_micro(notional),
                fmt_micro(i128::from(minimum))
            )
            .into());
        }
    }
    if let Some(raw_minimum) = details.min_base_amount.as_deref() {
        let minimum = parse_scaled(raw_minimum, 6)
            .map_err(|error| format!("market min_base_amount: {error}"))?;
        let amount = parse_scaled(size, 6).map_err(|error| format!("SMOKE_SIZE: {error}"))?;
        if amount < minimum {
            return Err(format!(
                "size {size} is below this market's min_base_amount {raw_minimum}"
            )
            .into());
        }
    }

    let price =
        parse_scaled(price, price_decimals).map_err(|error| format!("SMOKE_PRICE: {error}"))?;
    let price = u32::try_from(price).map_err(|_| {
        format!("price does not fit Lighter's 32-bit price field at {price_decimals} decimals")
    })?;
    let base_amount =
        parse_scaled(size, size_decimals).map_err(|error| format!("SMOKE_SIZE: {error}"))?;

    // Re-check the price against the LIVE book at submit time, not at the time the operator typed
    // it. A hard-coded price goes stale: during the first mainnet run BTC fell ~1.2% while the
    // order rested and a "non-marketable" post-only bid filled partially, leaving a position below
    // both `min_base_amount` and `min_quote_amount` — i.e. dust that no order is allowed to close.
    // `MIN_DISTANCE` is the margin the operator asked for (0.10%); being further away is fine.
    const MIN_DISTANCE: f64 = 0.001;
    let book = client.get_order_book_orders(config.market, 1).await?;
    let price_units = price as f64 / 10f64.powi(price_decimals as i32);
    if config.is_ask {
        let best_ask: f64 = book
            .asks
            .first()
            .ok_or("no asks on this market")?
            .price
            .parse()?;
        if price_units < best_ask * (1.0 + MIN_DISTANCE) {
            return Err(format!(
                "SMOKE_PRICE {price_units} is not at least {:.2}% above the live best ask {best_ask};                  refusing to place an order that could take liquidity",
                MIN_DISTANCE * 100.0
            )
            .into());
        }
        println!(
            "  distance         {:.3}% above the live best ask {best_ask}",
            (price_units / best_ask - 1.0) * 100.0
        );
    } else {
        let best_bid: f64 = book
            .bids
            .first()
            .ok_or("no bids on this market")?
            .price
            .parse()?;
        if price_units > best_bid * (1.0 - MIN_DISTANCE) {
            return Err(format!(
                "SMOKE_PRICE {price_units} is not at least {:.2}% below the live best bid {best_bid};                  refusing to place an order that could take liquidity",
                MIN_DISTANCE * 100.0
            )
            .into());
        }
        println!(
            "  distance         {:.3}% below the live best bid {best_bid}",
            (1.0 - price_units / best_bid) * 100.0
        );
    }

    Ok(CreateOrderTx::new(
        config.market,
        client_order_index,
        base_amount,
        price,
        config.is_ask,
        ORDER_TYPE_LIMIT,
        // Post-only: the exchange rejects the order rather than taking liquidity, so a price that
        // accidentally crosses the book cannot fill.
        TIME_IN_FORCE_POST_ONLY,
        false,
        0,
        order_expiry,
    ))
}

fn is_ours(order: &Order, owned: &[i64]) -> bool {
    match order.client_order_index {
        Some(index) => owned
            .iter()
            .any(|ours| u64::try_from(*ours).ok() == Some(index)),
        None => false,
    }
}

/// Every live order on this market, as the exchange reports it. The caller filters, so that orders
/// which cannot be attributed to this run can be surfaced instead of silently ignored.
async fn read_active_orders(
    client: &LighterClient,
    account_index: i64,
    market_id: u32,
) -> Result<Vec<Order>, String> {
    let page = client
        .get_account_active_orders(account_index, Some(market_id), Some(100), None)
        .await
        .map_err(|error| format!("accountActiveOrders failed: {error}"))?;
    Ok(page.items)
}

/// Cancel every order this run owns, then prove none is left.
///
/// Returns the orders still open (`Ok(vec![])` == nothing attributable is live) or the reason the
/// state could not be established. The caller treats a non-empty vector and an error alike as not
/// clean: an unverifiable cleanup is not a clean one.
///
/// `unattributed` collects live order indices in this market that carry **no** `client_order_index`.
/// Those cannot be matched against this run, so they are reported for a human to check rather than
/// being filtered away into a false `CLEAN`.
async fn cancel_owned(
    trade: &WsTradeClient,
    client: &LighterClient,
    account_index: i64,
    config: &Config,
    owned: &[i64],
    unattributed: &mut Vec<i64>,
) -> Result<Vec<Order>, String> {
    let mut open = Vec::new();
    for round in 1..=CANCEL_ROUNDS {
        tokio::time::sleep(CANCEL_SETTLE).await;
        let page = read_active_orders(client, account_index, config.market_id).await?;
        for order in &page {
            if order.client_order_index.is_none() && !unattributed.contains(&order.order_index) {
                unattributed.push(order.order_index);
            }
        }
        open = page
            .into_iter()
            .filter(|order| is_ours(order, owned))
            .collect();
        if open.is_empty() {
            break;
        }
        println!(
            "  cleanup          round {round}: {} order(s) from this run are live",
            open.len()
        );
        for order in &open {
            let mut cancel = CancelOrderTx::new(config.market, order.order_index);
            match trade.send(&mut cancel).await {
                Ok(ack) => println!(
                    "  cancel           order_index={} -> tx={}",
                    order.order_index,
                    ack.tx_hash.join(",")
                ),
                // A cancel is not a create: repeating it cannot add exposure, so unlike a submit an
                // unknown outcome is retried on the next round instead of being left to a human.
                Err(error) => println!(
                    "  cancel           order_index={} failed ({}): {error}",
                    order.order_index,
                    if error.may_have_executed() {
                        "outcome unknown, retrying"
                    } else {
                        "not sent"
                    }
                ),
            }
        }
    }

    if !open.is_empty() {
        // The verdict must come from the exchange's own view, never from a reply or an assumption.
        tokio::time::sleep(CANCEL_SETTLE).await;
        open = read_active_orders(client, account_index, config.market_id)
            .await?
            .into_iter()
            .filter(|order| is_ours(order, owned))
            .collect();
    }
    Ok(open)
}

/// Best-effort "what happened to it". Returns `true` when the history shows any of this run's
/// orders actually **filled** — which, for a deliberately non-marketable post-only order, is an
/// outcome a human must look at even though nothing is left resting.
async fn report_history(
    client: &LighterClient,
    account_index: i64,
    config: &Config,
    owned: &[i64],
) -> bool {
    let history = client
        .get_account_inactive_orders(account_index, Some(config.market_id), Some(50), None)
        .await;
    let items = match history {
        Ok(page) => page.items,
        Err(error) => {
            println!("  history          could not read inactive orders: {error}");
            return false;
        }
    };

    let mut filled = false;
    for index in owned {
        let found = items
            .iter()
            .find(|order| u64::try_from(*index).ok() == order.client_order_index);
        match found {
            Some(order) => {
                let amount = order.filled_base_amount.as_deref().unwrap_or("0");
                if parse_scaled(amount, 6).unwrap_or(1) > 0 {
                    filled = true;
                }
                println!(
                    "  history          coi={index} status={} filled_base_amount={amount}",
                    order.status.as_deref().unwrap_or("unknown")
                );
            }
            None => println!("  history          coi={index} not in the last 50 inactive orders"),
        }
    }
    filled
}

/// The live run. After the first submission no path returns early: every exit goes through
/// reconciliation, because an error is not a reason to leave an order behind.
async fn run_live(
    config: &Config,
    credentials: &Credentials,
    price: &str,
    size: &str,
) -> Result<Verdict, Box<dyn Error>> {
    let (client, trade) = connect_trade(config, credentials).await?;
    let order_expiry = now_ms()? + ORDER_EXPIRY_MS;
    println!(
        "  order expiry     {order_expiry} ms (the exchange drops the order then, even if this process dies)"
    );

    // Everything is built and validated *before* the first submission, so no failure below can
    // happen with an order already live and half the run unfinished.
    let single_index = config.client_order_index;
    let mut single =
        prepare_order(&client, config, price, size, single_index, order_expiry).await?;
    let mut batch = Vec::new();
    for offset in 1..=config.batch as i64 {
        {
            batch.push(
                prepare_order(
                    &client,
                    config,
                    price,
                    size,
                    single_index + offset,
                    order_expiry,
                )
                .await?,
            );
        }
    }

    let mut owned = vec![single_index];
    for offset in 1..=batch.len() as i64 {
        owned.push(single_index + offset);
    }
    println!("  owned            client_order_index {owned:?} — cancel these if this run dies");

    // 1. The single order. Sent exactly once: there is no retry path anywhere below.
    println!(
        "  submit           market={} coi={single_index} post-only",
        config.market
    );
    let mut submissions = Submissions::default();
    let outcome = match trade.send(&mut single).await {
        // `send` guarantees exactly one hash, so there is always one to report.
        Ok(ack) => Outcome::Accepted {
            hash: ack.tx_hash.first().cloned().unwrap_or_default(),
        },
        Err(error) => Outcome::from_error(&error),
    };
    submissions.record(outcome, "order", single_index);

    // 2. The optional batch, same single attempt rule.
    if !batch.is_empty() {
        println!(
            "  submit           batch of {} as one jsonapi/sendtxbatch frame",
            batch.len()
        );
        match trade.send_batch(&mut batch).await {
            Ok(ack) => {
                // One reply for the whole batch; `tx_hash[i]` belongs to `batch[i]`.
                for (offset, hash) in ack.tx_hash.iter().enumerate() {
                    let index = single_index + 1 + offset as i64;
                    submissions.record(Outcome::Accepted { hash: hash.clone() }, "batch", index);
                }
                for offset in ack.tx_hash.len()..batch.len() {
                    submissions.record(
                        Outcome::Unknown {
                            detail:
                                "the exchange acknowledged the batch without a hash for this order"
                                    .to_string(),
                        },
                        "batch",
                        single_index + 1 + offset as i64,
                    );
                }
            }
            Err(error) => {
                // One reply covers the whole frame, so the outcome is counted once however many
                // orders it carried — but every order still gets its own line.
                let outcome = Outcome::from_error(&error);
                for offset in 0..batch.len() as i64 {
                    let index = single_index + 1 + offset;
                    if offset == 0 {
                        submissions.record(outcome.clone(), "batch", index);
                    } else {
                        outcome.report("batch", index);
                    }
                }
            }
        }
    }

    // 3. Cleanup. Reached on every path above, including the unknown-outcome one.
    println!(
        "  cleanup          reading accountActiveOrders for account {}",
        credentials.account_index
    );
    let mut unattributed = Vec::new();
    let remaining = cancel_owned(
        &trade,
        &client,
        credentials.account_index,
        config,
        &owned,
        &mut unattributed,
    )
    .await;
    let filled = report_history(&client, credentials.account_index, config, &owned).await;

    // Stop the socket before deciding: a sticky shutdown means nothing can transmit afterwards.
    trade.ws().shutdown();

    // `CLEAN` means one narrow thing: **no attributable order from this run is live now**. It does
    // not mean "nothing filled" and it cannot rescue an unknown submit outcome — an order that was
    // transmitted without a reply may still become visible after this read, so that case is never
    // reported clean. Nor does it mean "accepted": an order the venue *refused* is not live either,
    // so the recorded submission outcomes decide the verdict, and the dirty arms keep priority over
    // a refusal so a refusal can never mask a stranded order.
    println!();
    match remaining {
        Ok(open) if !open.is_empty() => {
            println!(
                "DIRTY: {} order(s) from this run are still live.",
                open.len()
            );
            println!("Cancel these by hand before doing anything else:");
            for order in &open {
                println!(
                    "  market={} order_index={} client_order_index={} side={} price={} remaining={}",
                    order.market_index,
                    order.order_index,
                    order.client_order_index.unwrap_or_default(),
                    order.side.as_deref().unwrap_or(if order.is_ask { "sell" } else { "buy" }),
                    order.price,
                    order.remaining_base_amount.as_deref().unwrap_or("?")
                );
            }
            Ok(Verdict::Dirty)
        }
        Err(detail) => {
            println!("DIRTY: cleanup could not be verified ({detail}).");
            println!(
                "Check account {} on {} and cancel any order with client_order_index in {owned:?} \
                 by hand (they expire {} ms after the submit regardless).",
                credentials.account_index,
                config.network.name(),
                ORDER_EXPIRY_MS
            );
            Ok(Verdict::Dirty)
        }
        Ok(_) if filled => {
            println!("DIRTY: an order from this run FILLED (see the history lines above).");
            println!(
                "The price was meant to be non-marketable and the order was post-only, so this is \
                 exactly the case a human must inspect: check the position on account {} for market \
                 {} before continuing.",
                credentials.account_index, config.market
            );
            Ok(Verdict::Dirty)
        }
        Ok(_) if submissions.unknown > 0 => {
            println!(
                "DIRTY (unverified): the submit outcome was unknown and no order is attributable to \
                 this run yet."
            );
            println!(
                "An order that was transmitted without a reply can become visible *after* this read, \
                 so this is not a clean result. Re-check account {} market {} for client_order_index \
                 in {owned:?} until the order expiry (about {} minutes from the submit) has passed \
                 and the exchange has dropped anything that landed.",
                credentials.account_index,
                config.market,
                ORDER_EXPIRY_MS / 60_000
            );
            Ok(Verdict::Dirty)
        }
        Ok(_) if !unattributed.is_empty() => {
            println!(
                "DIRTY (unverified): no attributable order from this run is live, but the exchange \
                 reports live order(s) in this market with no client_order_index: {unattributed:?}."
            );
            println!(
                "Those cannot be matched against this run. Check them by hand on account {} market \
                 {} before assuming the account is clean.",
                credentials.account_index, config.market
            );
            Ok(Verdict::Dirty)
        }
        // A venue refusal: transported and refused, so nothing rested and nothing can be cancelled.
        // Reported as its own verdict, never as `CLEAN` — "no order is live" is true here for a
        // reason that proves nothing about acceptance.
        Ok(_) if !submissions.refused.is_empty() => {
            let refusal = &submissions.refused[0];
            println!(
                "REFUSED [{}] coi={}: the frame was signed and transported, and the venue refused \
                 it ({}). Transported but refused, so acceptance is UNPROVEN.",
                refusal.code, refusal.client_order_index, refusal.message
            );
            if submissions.refused.len() > 1 {
                println!(
                    "  {:<16} {} of this run's submissions were refused; the first is quoted above",
                    "refusals",
                    submissions.refused.len()
                );
            }
            println!(
                "This run proves signing and transport. It does NOT prove that a signed WebSocket \
                 order is accepted, rests and is cancelled."
            );
            println!(
                "No-live-order evidence: no order from this run is live (client_order_index \
                 {owned:?}), and the history lines above show none of them resting, cancelling or \
                 filling."
            );
            if submissions.accepted > 0 {
                println!(
                    "Note: {} submission(s) in this run were accepted, so the run mixes acceptance \
                     with refusal — read the lines above before trusting any part of it.",
                    submissions.accepted
                );
            }
            Ok(Verdict::Refused {
                code: refusal.code.clone(),
            })
        }
        // Nothing was accepted and nothing is ambiguous: every frame died before the wire. Not
        // dirty (nothing can be live) but not a pass either — the submit path was never exercised.
        Ok(_) if submissions.accepted == 0 && submissions.unknown == 0 => {
            println!(
                "NOT SUBMITTED: none of this run's {} submission(s) reached the wire, so nothing \
                 about the submit path was proven.",
                submissions.unreachable
            );
            Ok(Verdict::NotSubmitted {
                count: submissions.unreachable,
            })
        }
        Ok(_) => {
            println!("CLEAN: no order from this run is live (client_order_index {owned:?}).");
            println!(
                "This proves the resting order is gone; the history lines above are what rule out a \
                 fill. If they show a non-zero filled_base_amount, treat it as dirty."
            );
            Ok(Verdict::Proven)
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Entry point
// ─────────────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    dotenv::dotenv().ok();
    env_logger::try_init().ok();

    let config = Config::from_env()?;

    // Validated whenever both are supplied — including in a dry run, so a typo is caught before the
    // human believes the plan is sound.
    let quote = match (config.price.as_deref(), config.size.as_deref()) {
        (Some(price), Some(size)) => Some(notional_micro(price, size)?),
        _ => None,
    };

    print_banner(&config, quote);

    if !config.live {
        report_plan(&config);
        return Ok(());
    }

    let credentials = config
        .credentials
        .as_ref()
        .ok_or("LIVE_SMOKE=yes needs API_PRIVATE_KEY, ACCOUNT_INDEX and API_KEY_INDEX")?;
    let price = config.price.as_deref().ok_or(
        "LIVE_SMOKE=yes needs SMOKE_PRICE: a deliberate, non-marketable price is required",
    )?;
    let size = config
        .size
        .as_deref()
        .ok_or("LIVE_SMOKE=yes needs SMOKE_SIZE (price × size must be at least 10 USDC)")?;

    println!();
    let verdict = run_live(&config, credentials, price, size).await?;
    println!();
    match verdict {
        Verdict::Proven => {
            println!(
                "Smoke test passed: the signed WebSocket order path submitted and cleaned up."
            );
            Ok(())
        }
        Verdict::Refused { code } if config.allow_refusal => {
            println!(
                "Smoke test passed for TRANSPORT ONLY (SMOKE_ALLOW_REFUSAL=1): signing and delivery \
                 are proven, ACCEPTANCE IS UNPROVEN — the venue refused the order [{code}]."
            );
            Ok(())
        }
        Verdict::Refused { code } => {
            println!(
                "Smoke test FAILED: the venue refused the order [{code}] — signing and transport are \
                 proven, ACCEPTANCE IS UNPROVEN."
            );
            println!(
                "Nothing is live, so no manual cleanup is needed. Re-run with a price/size the venue \
                 accepts, or set SMOKE_ALLOW_REFUSAL=1 to exit 0 with the acceptance still unproven."
            );
            // Non-zero exit: a refusal must not be reportable as a proven order path.
            std::process::exit(1);
        }
        Verdict::NotSubmitted { count } => {
            println!(
                "Smoke test FAILED: all {count} submission(s) never reached the wire, so the signed \
                 WebSocket order path was not exercised (see the lines above)."
            );
            std::process::exit(1);
        }
        Verdict::Dirty => {
            println!("Smoke test FAILED: manual cleanup required (see above).");
            // Non-zero exit so a scripted run cannot treat a dirty account as a success.
            std::process::exit(1);
        }
    }
}
