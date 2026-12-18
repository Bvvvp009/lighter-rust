//! Sustained **binary-options market making** on one event market: quote, reprice, cancel.
//!
//! `binary_options_trade` submits a single order and cancels it. This example is the opposite
//! shape: it keeps one post-only quote resting at the top of the YES book for a bounded
//! duration, reprices it as the touch moves, and cancels it when the run ends. It exists to
//! answer questions a single submit cannot: does continuous quoting survive nonce churn,
//! cancel/replace races, and a moving book for many minutes?
//!
//! ```bash
//! # Dry run — no BO_MARKET_ID needed: prints the plan, signs nothing, submits nothing, no network:
//! cargo run -p api-client --example binary_options_mm
//!
//! # Dry run against a real market (fetches its decimals/window, logs the decisions it would take):
//! BO_MARKET_ID=15504 cargo run -p api-client --example binary_options_mm
//!
//! # Live:
//! RUN_LIVE_ORDERS=true BO_MARKET_ID=15504 MM_DURATION_SECS=900 \
//!   cargo run -p api-client --example binary_options_mm
//! ```
//!
//! # Safety model
//!
//! - **Maker-only key required.** Every order is `post-only`, and the key cannot take, so a
//!   fill is always someone else's decision to trade at our price.
//! - **At most one resting order**, always `post-only`: one tick better than the bid when the
//!   spread allows it, otherwise joining the bid. It never crosses and never sits above the ask.
//! - **Notional cap per quote** (`MM_MAX_NOTIONAL_USD`, default $3.50) and a hard **fill
//!   limit** (`MM_MAX_FILLS`, default 1): the loop stops quoting after the first fill instead
//!   of accumulating a bigger BO position in a market that settles all-or-nothing.
//! - **No ambiguous retry.** A submit that errors is reconciled by `client_order_index`
//!   (and by the market's active-order list); it is never resubmitted blind.
//! - **Bounded exit.** If a fill happens, the position is offered back with a passive ask and
//!   nothing is ever crossed. Mind the venue's rule: BO markets **reject `reduce_only`**
//!   (`[21618] invalid order type for market`), so the closing order has to be a plain sell.
//!   A position still open at the end is reported loudly.
//! - **Teardown cannot be skipped.** A failing cancel during teardown is logged and the exit is
//!   still attempted before the error is returned — no error path can leave a quote resting.
//! - The order expiry is clamped to the event window, so nothing can rest past settlement.
//!
//! Exit code is 0 only when the run ended with no resting order and no BO position.
//!
//! ```text
//! BO_MARKET_ID            market to quote (resolve via /events?tag=btc-updown-1h); optional for a
//!                         dry run, which then prints the plan with a synthetic id
//! RUN_LIVE_ORDERS         true submits; absent means dry run
//! MM_DURATION_SECS        900   how long to keep quoting
//! MM_SIZE_UNITS           50000 base units (5.0000 units at size_decimals 4)
//! MM_MAX_NOTIONAL_USD     3.50  per-quote cap; blocks quoting, never clamps size
//! MM_MAX_FILLS            1     stop after this many fills
//! MM_OFFSET_TICKS         0     +n more aggressive, -n further from the touch
//! MM_REFRESH_MS           1000  book poll interval
//! MM_EXPIRY_SECS          600   resting order expiry, clamped to the window
//! MM_MIN_REMAINING_SECS   120   refuse to quote this close to settlement
//! MM_EXIT_WAIT_SECS       20    how long a passive exit may rest before re-quoting
//! MM_EXIT_ONLY            true  skip quoting entirely; just manage an existing position
//! ```

use api_client::rest::SimpleOrder;
use api_client::tx::constants::{
    ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME, TIME_IN_FORCE_POST_ONLY,
};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::{Account, EventsQuery, LighterClient};
use signer::Network;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Largest page both order endpoints accept (`/accountInactiveOrders` rejects > 100).
const PAGE_LIMIT: u32 = 100;

/// Market id used by a dry run that was not given `BO_MARKET_ID`. It is **not** a market this run
/// touches: the plan is printed and the process exits before any client, quote or order exists.
/// A live run never falls back to it — trading a market the operator did not name is not a guess
/// worth making.
const SYNTHETIC_MARKET_ID: i16 = 0;

struct Config {
    market_id: i16,
    duration: Duration,
    size_units: i64,
    max_notional_usd: f64,
    max_fills: u32,
    offset_ticks: i64,
    refresh: Duration,
    /// How far ahead the order expires. Must stay comfortably above the sequencer's minimum:
    /// a 60 s expiry is rejected with `[21711] invalid expiry`, and 600 s is accepted.
    expiry: Duration,
    /// Skip quoting entirely and only run the teardown/exit path (for managing a position
    /// left by an earlier run).
    exit_only: bool,
    /// How long a passive exit may rest before it is cancelled and quoting resumes.
    exit_wait: Duration,
    min_remaining_secs: i64,
    live: bool,
}

struct Book {
    bid_ticks: i64,
    ask_ticks: i64,
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok()?.trim().parse().ok()
}

fn decimal_scale(decimals: i32) -> Result<f64, Box<dyn std::error::Error>> {
    if !(0..=12).contains(&decimals) {
        return Err(format!("unsupported market decimal precision {decimals}").into());
    }
    Ok(10_f64.powi(decimals))
}

fn best_ticks(levels: &[SimpleOrder], price_scale: f64, highest: bool) -> Option<i64> {
    let ticks = || {
        levels
            .iter()
            .filter_map(|order| order.price.trim().parse::<f64>().ok())
            .filter(|price| price.is_finite() && *price >= 0.0)
            .map(|price| (price * price_scale).round() as i64)
    };
    if highest {
        ticks().max()
    } else {
        ticks().min()
    }
}

fn parse_book(
    depth: &api_client::rest::OrderBookOrders,
    price_scale: f64,
) -> Result<Book, Box<dyn std::error::Error>> {
    Ok(Book {
        bid_ticks: best_ticks(&depth.bids, price_scale, true)
            .ok_or("order book has no valid bid to quote against")?,
        ask_ticks: best_ticks(&depth.asks, price_scale, false)
            .ok_or("order book has no valid ask to quote against")?,
    })
}

fn nonzero_decimal(value: Option<&str>) -> bool {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .is_some_and(|value| value != 0.0)
}

fn has_remainder(order: &api_client::Order) -> bool {
    nonzero_decimal(order.remaining_base_amount.as_deref())
}

/// BO size held in this market, as a positive magnitude (sign handled by the caller).
fn position_units(account: &Account, market_id: i64) -> f64 {
    account
        .bo_positions
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|position| position.market_id == market_id)
        .filter_map(|position| position.size.trim().parse::<f64>().ok())
        .sum()
}

fn position_side(account: &Account, market_id: i64) -> Option<api_client::BoOutcome> {
    account
        .bo_positions
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|position| position.market_id == market_id)
        .and_then(api_client::BoPosition::outcome)
}

async fn active_in_market(
    client: &LighterClient,
    account_index: i64,
    market_id: i16,
) -> Result<Vec<api_client::Order>, Box<dyn std::error::Error>> {
    Ok(client
        .get_account_active_orders(
            account_index,
            Some(market_id as u32),
            Some(PAGE_LIMIT),
            None,
        )
        .await?
        .items)
}

fn find_by_client_index(
    orders: &[api_client::Order],
    client_order_index: i64,
) -> Option<&api_client::Order> {
    orders
        .iter()
        .find(|order| order.client_order_index == Some(client_order_index as u64))
}

struct Mm {
    client: LighterClient,
    account_index: i64,
    config: Config,
    price_scale: f64,
    size_scale: f64,
    /// Monotonic client order index. Milliseconds alone can repeat inside one reprice
    /// (cancel + submit in the same ms), and reusing a client index makes reconciliation
    /// ambiguous, so the counter is authoritative and only seeded from the clock.
    next_index: i64,
    /// Price of the last accepted quote, used by the dry run to hold a quote the way the live
    /// path holds a real one (there is no server order to look up in a dry run).
    last_quote_ticks: Option<i64>,
    quotes: u32,
    reprices: u32,
    cancels: u32,
    fills: u32,
    errors: u32,
}

impl Mm {
    fn take_index(&mut self) -> i64 {
        let index = self.next_index;
        self.next_index += 1;
        index
    }

    /// Cancel the resting quote, if there is one, and wait for it to leave the book.
    ///
    /// Waiting matters: submitting the replacement while the old order still rests can leave
    /// two quotes live, and the second one is invisible to the `resting` bookkeeping.
    async fn cancel_resting(
        &mut self,
        resting: &mut Option<i64>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let Some(client_order_index) = *resting else {
            return Ok(());
        };
        let orders =
            active_in_market(&self.client, self.account_index, self.config.market_id).await?;
        let Some(order) = find_by_client_index(&orders, client_order_index).cloned() else {
            *resting = None;
            return Ok(()); // already gone (cancelled or filled)
        };
        if !self.config.live {
            println!("  [dry] would cancel {}", order.order_index);
            *resting = None;
            return Ok(());
        }
        self.cancels += 1;
        if let Err(error) = self
            .client
            .cancel_order(self.config.market_id, order.order_index)
            .await
        {
            // A failed cancel may still have been applied; the caller re-reads next tick.
            println!("  cancel error for {}: {error}", order.order_index);
            self.errors += 1;
            return Ok(());
        }
        for _ in 0..10 {
            let active =
                active_in_market(&self.client, self.account_index, self.config.market_id).await?;
            if find_by_client_index(&active, client_order_index).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        *resting = None;
        Ok(())
    }

    /// One quote: cancel the old one (if any), submit the new one, verify it rested.
    ///
    /// Returns `Ok(true)` when a quote is resting at `target_ticks`.
    async fn quote_at(
        &mut self,
        resting: &mut Option<i64>,
        target_ticks: i64,
        end_ms: i64,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        if let Some(client_order_index) = *resting {
            if !self.config.live {
                // No server order exists in a dry run, so the chosen price is the state.
                if self.last_quote_ticks == Some(target_ticks) {
                    return Ok(true);
                }
                println!(
                    "  [dry] reprice {:?} -> {target_ticks} ticks",
                    self.last_quote_ticks
                );
                self.reprices += 1;
                self.cancel_resting(resting).await?;
            } else {
                let orders =
                    active_in_market(&self.client, self.account_index, self.config.market_id)
                        .await?;
                if let Some(order) = find_by_client_index(&orders, client_order_index) {
                    let order_price_ticks = order
                        .price
                        .trim()
                        .parse::<f64>()
                        .map(|price| (price * self.price_scale).round() as i64)
                        .unwrap_or(-1);
                    if order_price_ticks == target_ticks {
                        return Ok(true); // already correct, leave it alone
                    }
                    println!("  reprice {order_price_ticks} -> {target_ticks} ticks");
                    self.reprices += 1;
                    self.cancel_resting(resting).await?;
                } else {
                    *resting = None;
                }
            }
        }

        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
        let client_order_index = self.take_index();
        let expiry = (now_ms + self.config.expiry.as_millis() as i64).min(end_ms - 5_000);
        if expiry <= now_ms + 60_000 {
            return Err(format!(
                "order expiry {expiry} is too close to now {now_ms} (the venue rejects short expiries); stop quoting"
            )
            .into());
        }
        let order = CreateOrderTx::new(
            self.config.market_id,
            client_order_index,
            self.config.size_units,
            target_ticks as u32,
            false, // buy YES
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            expiry,
        );
        order.validate()?;
        if !self.config.live {
            println!(
                "  [dry] would quote {client_order_index}: buy {} @ {target_ticks} ticks",
                self.config.size_units
            );
            self.quotes += 1;
            *resting = Some(client_order_index);
            self.last_quote_ticks = Some(target_ticks);
            return Ok(true);
        }

        self.quotes += 1;
        match self.client.create_order(order).await {
            Ok(_) => {}
            Err(error) => {
                // Never retried blind: reconcile, then let the next tick decide.
                self.errors += 1;
                let active =
                    active_in_market(&self.client, self.account_index, self.config.market_id)
                        .await
                        .unwrap_or_default();
                let live = find_by_client_index(&active, client_order_index).is_some();
                println!(
                    "  submit error ({error}); reconciled: active_in_market={live} (client index {client_order_index})"
                );
                if live {
                    *resting = Some(client_order_index);
                }
                return Ok(false);
            }
        }
        // Track it as resting even before it shows up: the acknowledged client index is the
        // only handle reconciliation has, and forgetting it here is how a duplicate gets sent.
        *resting = Some(client_order_index);
        self.last_quote_ticks = Some(target_ticks);
        let active =
            active_in_market(&self.client, self.account_index, self.config.market_id).await?;
        let visible = find_by_client_index(&active, client_order_index).is_some();
        println!(
            "  quote {client_order_index}: buy {} @ {target_ticks} ticks (${:.4}){}",
            self.config.size_units,
            target_ticks as f64 / self.price_scale * self.config.size_units as f64
                / self.size_scale,
            if visible { "" } else { " [not visible yet]" }
        );
        Ok(visible)
    }

    /// Cancel whatever we have resting and print the resulting position.
    async fn finish(
        &mut self,
        resting: &mut Option<i64>,
    ) -> Result<f64, Box<dyn std::error::Error>> {
        if let Some(client_order_index) = *resting {
            let orders =
                active_in_market(&self.client, self.account_index, self.config.market_id).await?;
            if let Some(order) = find_by_client_index(&orders, client_order_index) {
                if self.config.live {
                    self.client
                        .cancel_order(self.config.market_id, order.order_index)
                        .await?;
                    self.cancels += 1;
                    println!("  final cancel {}", order.order_index);
                } else {
                    println!("  [dry] would cancel {}", order.order_index);
                }
            }
            *resting = None;
        }
        let account = self.client.get_account(self.account_index).await?;
        Ok(position_units(&account, i64::from(self.config.market_id)))
    }

    /// Offer a filled position back at the ask, passively. Never crosses.
    async fn exit_position(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let account = self.client.get_account(self.account_index).await?;
        let held = position_units(&account, i64::from(self.config.market_id));
        if held <= 0.0 {
            return Ok(());
        }
        if !self.config.live {
            println!("  [dry] would exit {held} units passively");
            return Ok(());
        }
        // Closing a BO position: the venue **rejects `reduce_only`** on these markets with
        // `[21618] invalid order type for market`, and a plain sell works. Verified live: the
        // reduce-only sell was refused, the identical order without the flag filled at once.
        // The second shape is kept only as a fallback probe; neither ever crosses.
        let attempts = [
            ("post-only", TIME_IN_FORCE_POST_ONLY, false),
            ("good-till-time", TIME_IN_FORCE_GOOD_TILL_TIME, false),
        ];
        for (label, time_in_force, reduce_only) in attempts {
            let depth = self
                .client
                .get_order_book_orders(self.config.market_id, 50)
                .await?;
            let book = parse_book(&depth, self.price_scale)?;
            // One tick inside the ask, but never through the bid: passive, yet the best
            // price a buyer can hit without crossing.
            let price_ticks = (book.ask_ticks - 1).max(book.bid_ticks + 1);
            let base_amount = (held * self.size_scale).round() as i64;
            let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
            let client_order_index = self.take_index();
            let order = CreateOrderTx::new(
                self.config.market_id,
                client_order_index,
                base_amount,
                price_ticks as u32,
                true, // sell YES
                ORDER_TYPE_LIMIT,
                time_in_force,
                reduce_only,
                0,
                now_ms + 300_000,
            );
            order.validate()?;
            match self.client.create_order(order).await {
                Ok(_) => println!(
                    "  exit accepted as [{label}]: sell {base_amount} @ {price_ticks} ticks"
                ),
                Err(error) => {
                    println!("  exit rejected as [{label}]: {error}");
                    continue;
                }
            }
            let wait_secs = self.config.exit_wait.as_secs().max(1);
            for _ in 0..wait_secs {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let account = self.client.get_account(self.account_index).await?;
                if position_units(&account, i64::from(self.config.market_id)) <= 0.0 {
                    println!("  exit filled; position is flat");
                    return Ok(());
                }
            }
            let orders =
                active_in_market(&self.client, self.account_index, self.config.market_id).await?;
            for order in orders.iter().filter(|order| {
                order.client_order_index == Some(client_order_index as u64) && has_remainder(order)
            }) {
                let _ = self
                    .client
                    .cancel_order(self.config.market_id, order.order_index)
                    .await;
                println!("  exit did not fill; cancelled {}", order.order_index);
            }
            return Ok(());
        }
        eprintln!("  no accepted exit shape; the position stays until settlement");
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let live = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    // The documented default mode is a dry plan print, so a missing `BO_MARKET_ID` must not be the
    // thing that stops it: fall back to a clearly-labelled synthetic id. A live run gets no such
    // fallback — it would be quoting a market nobody named.
    let (market_id, synthetic_market): (i16, bool) = match env_parse("BO_MARKET_ID") {
        Some(id) => (id, false),
        None if live => {
            return Err(
                "BO_MARKET_ID is required: pass the event market id (see binary_options_trade for discovery)"
                    .into(),
            );
        }
        None => (SYNTHETIC_MARKET_ID, true),
    };
    let config = Config {
        market_id,
        duration: Duration::from_secs(env_parse("MM_DURATION_SECS").unwrap_or(900)),
        size_units: env_parse("MM_SIZE_UNITS").unwrap_or(50_000),
        max_notional_usd: env_parse("MM_MAX_NOTIONAL_USD").unwrap_or(3.50),
        max_fills: env_parse("MM_MAX_FILLS").unwrap_or(1),
        offset_ticks: env_parse("MM_OFFSET_TICKS").unwrap_or(0),
        refresh: Duration::from_millis(env_parse("MM_REFRESH_MS").unwrap_or(1_000)),
        expiry: Duration::from_secs(env_parse("MM_EXPIRY_SECS").unwrap_or(600)),
        exit_only: std::env::var("MM_EXIT_ONLY")
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
        exit_wait: Duration::from_secs(env_parse("MM_EXIT_WAIT_SECS").unwrap_or(20)),
        min_remaining_secs: env_parse("MM_MIN_REMAINING_SECS").unwrap_or(120),
        live,
    };
    if !config.max_notional_usd.is_finite() || config.max_notional_usd <= 0.0 {
        return Err(format!(
            "MM_MAX_NOTIONAL_USD must be a positive finite amount, got {}",
            config.max_notional_usd
        )
        .into());
    }
    if config.size_units <= 0 {
        return Err("MM_SIZE_UNITS must be positive".into());
    }

    // ── Dry plan: no market id, so nothing is fetched, signed or submitted ────
    if synthetic_market {
        println!("BO MM: dry plan — books, orders and signing are all skipped");
        println!(
            "  MARKET {market_id} IS A SYNTHETIC PLACEHOLDER (BO_MARKET_ID is not set), so no \
             market metadata was fetched"
        );
        println!(
            "  a live run requires the real event market id in BO_MARKET_ID (RUN_LIVE_ORDERS=true \
             without it refuses to start)"
        );
        println!("  discover one via examples/binary_options_trade.rs (/events?tag=btc-updown-1h)");
        println!(
            "  size           {} base units (scaled by the real market's supported_size_decimals)",
            config.size_units
        );
        println!("  duration       {}s", config.duration.as_secs());
        println!(
            "  refresh        {}ms book poll",
            config.refresh.as_millis()
        );
        println!(
            "  notional cap   ${:.2} per quote (blocks quoting, never clamps size)",
            config.max_notional_usd
        );
        println!(
            "  fill limit     {} fill(s), then stop quoting",
            config.max_fills
        );
        println!("  offset ticks   {:+}", config.offset_ticks);
        println!(
            "  order expiry   {}s, clamped to the event window",
            config.expiry.as_secs()
        );
        println!(
            "  min remaining  {}s before settlement",
            config.min_remaining_secs
        );
        println!(
            "  exit           exit_only={} passive exit may rest {}s",
            config.exit_only,
            config.exit_wait.as_secs()
        );
        println!(
            "  shape          one post-only quote at the top of the YES book, repriced as the touch \
             moves, cancelled at the end"
        );
        return Ok(());
    }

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

    let client = LighterClient::new(
        base_url,
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    if live {
        client.warmup().await?;
    }

    // ── Market metadata: decimals, minimums, window ───────────────────────────
    let events = client
        .get_events(&EventsQuery {
            active: Some(true),
            limit: Some(50),
            market_ids: Some(market_id.to_string()),
            ..Default::default()
        })
        .await?;
    let book = events
        .events
        .iter()
        .flat_map(|event| event.order_books.iter())
        .find(|book| book.market_id == Some(i64::from(market_id)))
        .ok_or_else(|| format!("market {market_id} not found among active events"))?
        .clone();
    if book.market_type.as_deref() != Some("binary_options") {
        return Err(format!("market {market_id} is not a binary-options market").into());
    }
    let price_scale = decimal_scale(
        book.supported_price_decimals
            .ok_or("market has no supported_price_decimals")?,
    )?;
    let size_scale = decimal_scale(
        book.supported_size_decimals
            .ok_or("market has no supported_size_decimals")?,
    )?;
    let end_ms = book
        .end_timestamp
        .ok_or("market has no end_timestamp; cannot bound order expiry")?;
    let min_base: f64 = book.min_base_amount.as_deref().unwrap_or("0").parse()?;
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    let remaining = (end_ms - now_ms) / 1000;
    let order_base = config.size_units as f64 / size_scale;

    println!(
        "BO MM: market {market_id} size {order_base} ({} units) duration {}s refresh {}ms live={}",
        config.size_units,
        config.duration.as_secs(),
        config.refresh.as_millis(),
        config.live
    );
    println!(
        "  window remaining {remaining}s, min_base {min_base}, price_decimals {:?}, notional cap ${:.2}",
        book.supported_price_decimals, config.max_notional_usd
    );
    if order_base < min_base {
        return Err(format!("size {order_base} below market minimum {min_base}").into());
    }
    if remaining < config.duration.as_secs() as i64 + config.min_remaining_secs {
        return Err(format!(
            "refusing to start: {remaining}s of window left but the run needs {}s plus {}s of margin",
            config.duration.as_secs(),
            config.min_remaining_secs
        )
        .into());
    }

    let account = client.get_account(account_index).await?;
    let held = position_units(&account, i64::from(market_id));
    println!(
        "  collateral {:?}, BO position {} units, side {:?}",
        account.collateral,
        held,
        position_side(&account, i64::from(market_id))
    );

    if live {
        let auth = client.create_auth_token(600)?;
        let maker_keys = client
            .get_maker_only_api_keys(account_index, Some(&auth))
            .await?;
        if !maker_keys.api_key_indexes.contains(&(api_key_index as u16)) {
            return Err(format!(
                "refusing live run: API key index {api_key_index} is not listed as maker-only"
            )
            .into());
        }
        println!("  key {api_key_index} is maker-only: post-only quotes will rest, never take");
    }

    let mut mm = Mm {
        client,
        account_index,
        config,
        price_scale,
        size_scale,
        next_index: now_ms,
        last_quote_ticks: None,
        quotes: 0,
        reprices: 0,
        cancels: 0,
        fills: 0,
        errors: 0,
    };

    // ── The loop ─────────────────────────────────────────────────────────────
    let started = Instant::now();
    let mut resting: Option<i64> = None;
    let mut last_book: Option<Book> = None;
    let mut consecutive_errors = 0u32;

    if mm.config.exit_only {
        println!("  MM_EXIT_ONLY: skipping quoting, going straight to teardown");
    }
    while !mm.config.exit_only && started.elapsed() < mm.config.duration {
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
        if (end_ms - now_ms) / 1000 < mm.config.min_remaining_secs {
            println!("stopping: window is closing");
            break;
        }
        if mm.fills >= mm.config.max_fills {
            println!("stopping: fill limit reached");
            break;
        }

        let depth = match mm
            .client
            .get_order_book_orders(mm.config.market_id, 50)
            .await
        {
            Ok(depth) => depth,
            Err(error) => {
                consecutive_errors += 1;
                println!("  book error: {error}");
                tokio::time::sleep(mm.config.refresh).await;
                continue;
            }
        };
        let book_state = match parse_book(&depth, mm.price_scale) {
            Ok(state) => state,
            Err(error) => {
                println!("  {error}");
                tokio::time::sleep(mm.config.refresh).await;
                continue;
            }
        };
        // Improve the bid by one tick when there is room; with a one-tick spread there is
        // nothing to improve into, so join the bid instead. Either way the quote is post-only
        // and strictly below the ask — it never crosses.
        let join_only = book_state.ask_ticks - book_state.bid_ticks < 2;
        let target = if join_only {
            book_state.bid_ticks.max(1)
        } else {
            (book_state.bid_ticks + 1 + mm.config.offset_ticks)
                .min(book_state.ask_ticks - 1)
                .max(1)
        };
        let notional = target as f64 / mm.price_scale * order_base;
        if notional > mm.config.max_notional_usd {
            if last_book.as_ref().map(|b| b.bid_ticks) != Some(book_state.bid_ticks) {
                println!(
                    "  price {target} ticks -> ${notional:.4} notional exceeds the ${:.2} cap; not quoting",
                    mm.config.max_notional_usd
                );
            }
            // Drop any stale quote so we never hold a price we would not own now.
            mm.cancel_resting(&mut resting).await.ok();
            last_book = Some(book_state);
            tokio::time::sleep(mm.config.refresh).await;
            continue;
        }

        match mm.quote_at(&mut resting, target, end_ms).await {
            Ok(true) => consecutive_errors = 0,
            Ok(false) => {
                // A submit that produced no resting quote is a failure tick: back off instead
                // of hammering the sequencer once per refresh.
                consecutive_errors += 1;
                tokio::time::sleep(mm.config.refresh * 2).await;
                if consecutive_errors >= 10 {
                    println!("stopping: {consecutive_errors} consecutive quote failures");
                    break;
                }
            }
            Err(error) => {
                consecutive_errors += 1;
                println!("  quote error: {error}");
                if consecutive_errors >= 5 {
                    println!("stopping: {consecutive_errors} consecutive errors");
                    break;
                }
            }
        }

        // Fill detection: the quote disappeared without us cancelling it.
        if mm.config.live {
            if let Ok(account) = mm.client.get_account(mm.account_index).await {
                let now_held = position_units(&account, i64::from(mm.config.market_id));
                if now_held > 0.0 {
                    mm.fills += 1;
                    resting = None;
                    println!(
                        "  FILL #{}: BO position {now_held} units, side {:?}",
                        mm.fills,
                        position_side(&account, i64::from(mm.config.market_id))
                    );
                    if mm.fills >= mm.config.max_fills {
                        println!("  fill limit reached; stopping");
                    } else {
                        // Offer it back, then resume quoting: an MM that stops on the first
                        // fill is not a market maker, it is a one-shot order.
                        mm.exit_position().await.ok();
                    }
                }
            }
        }

        last_book = Some(book_state);
        tokio::time::sleep(mm.config.refresh).await;
    }

    // ── Teardown ─────────────────────────────────────────────────────────────
    // A teardown error must not be able to skip the exit. Cancelling the quote and closing the
    // position are both "stop being at risk" actions, and returning on the first failure is
    // exactly how a live quote or a filled position outlives this process. So: log what failed,
    // always attempt the exit, then return the first error.
    println!("\nrun finished after {}s", started.elapsed().as_secs());
    let mut teardown_error: Option<Box<dyn std::error::Error>> = None;
    let held = match mm.finish(&mut resting).await {
        Ok(held) => Some(held),
        Err(error) => {
            eprintln!("  teardown: final cancel/read failed: {error}; attempting the exit anyway");
            teardown_error = Some(error);
            None
        }
    };
    // `None` means the position could not be read back, which is the case where the exit must
    // still be attempted rather than assumed unnecessary.
    if held.is_none_or(|held| held > 0.0) {
        match held {
            Some(held) => println!(
                "position of {held} units left from the run; offering it back passively"
            ),
            None => println!(
                "position unknown after the failed teardown read; offering any position back passively"
            ),
        }
        if let Err(error) = mm.exit_position().await {
            eprintln!("  teardown: exit failed: {error}");
            if teardown_error.is_none() {
                teardown_error = Some(error);
            }
        }
    }
    if let Some(error) = teardown_error {
        println!(
            "teardown incomplete: the exit was attempted, but cancelling or reading the account \
             failed; skipping the final summary"
        );
        return Err(error);
    }
    let account = mm.client.get_account(mm.account_index).await?;
    let held = position_units(&account, i64::from(mm.config.market_id));
    let active = active_in_market(&mm.client, mm.account_index, mm.config.market_id).await?;
    println!(
        "summary: quotes={} reprices={} cancels={} fills={} errors={} | active_orders={} BO_position={} collateral={:?}",
        mm.quotes,
        mm.reprices,
        mm.cancels,
        mm.fills,
        mm.errors,
        active.len(),
        held,
        account.collateral
    );
    if held != 0.0 || !active.is_empty() {
        return Err(format!(
            "run ended with {} active order(s) and a BO position of {held}; reconcile manually",
            active.len()
        )
        .into());
    }
    Ok(())
}
