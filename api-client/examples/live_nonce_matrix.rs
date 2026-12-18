//! **Nonce-stream semantics, measured against the live venue.**
//!
//! Four claims the SDK's safety story rests on can only be settled by asking the exchange:
//!
//! 1. *Ordered arrival under concurrency* — if the dispatcher really writes nonces in order, a
//!    parallel burst on one key must be accepted with zero `21104`. (The offline test proves the SDK's
//!    side; this proves the venue's answer.)
//! 2. *Is the stream strictly sequential, or merely increasing?* A skipped nonce followed by an older
//!    one answers this, and it decides whether a refused submission may ever be reclaimed.
//! 3. *Does a venue rejection consume the nonce?* Submit an order the venue will refuse, then the next
//!    nonce: if it is refused too, one bad order wedges the key until a re-sync.
//! 4. *Batch partial failure* — one frame with valid and invalid transactions. Is the frame atomic, or
//!    did the valid ones execute? Only the account's own order list can answer that.
//!
//! **The probe.** Order placement is margin-bound: a $4.62 account funds about six minimum-size
//! post-only orders before the venue answers `[21739] not enough margin`. Nonce ordering has nothing to
//! do with margin, so the burst phases use `CancelAllOrders` (immediate) as the probe: always valid,
//! no margin, no state change when nothing is resting. Real orders are used for the phases that are
//! about orders — where the account can afford them — and the summary says which is which.
//!
//! Safety: orders are post-only and priced 1 % from the live book, re-derived per phase, so they cannot
//! take. Everything is cancelled through the **same** transport that submitted it, and the run ends by
//! asserting none of ours is still live.
//!
//! Run:
//! `LIVE_SMOKE=yes LIGHTER_NETWORK=mainnet cargo run -p api-client --release --example live_nonce_matrix`
//!
//! Each phase prints a `MATRIX|` line so the evidence can be captured verbatim.

use api_client::session::{Session, SessionConfig, SubmitError};
use api_client::tx::constants::{
    CANCEL_ALL_IMMEDIATE, ORDER_TYPE_LIMIT, TIME_IN_FORCE_POST_ONLY, TX_TYPE_L2_CANCEL_ALL_ORDERS,
    TX_TYPE_L2_CREATE_ORDER,
};
use api_client::tx::{CancelAllOrdersTx, CancelOrderTx, CreateOrderTx};
use api_client::{LighterClient, SignerClient, WsOrderClient, WsTxAck};
use signer::Network;
use std::error::Error;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type BoxErr = Box<dyn Error>;

/// How far below the live best bid to rest. Deliberately wider than the venue's 0.10 % band.
const MIN_DISTANCE: f64 = 0.01;
/// The venue rejects short expiries (`21711`); 10 minutes is known-good.
const ORDER_EXPIRY_MS: i64 = 600_000;
/// An expiry the venue **will** reject, used to manufacture a rejection on demand.
const INVALID_EXPIRY_MS: i64 = 1_000;
/// 0.0003 BTC: the smallest size that still clears the $10 `min_quote_amount`.
const ORDER_SIZE_UNITS: i64 = 30;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// One line of evidence, greppable.
fn row(phase: &str, key: &str, value: impl std::fmt::Display) {
    println!("MATRIX|{phase:<10}|{key:<32}|{value}");
}

struct Ctx {
    session: Session,
    client: LighterClient,
    ws: WsOrderClient,
    signer: SignerClient,
    market: i16,
    pscale: f64,
    account: i64,
}

impl Ctx {
    async fn safe_price_ticks(&self) -> Result<u32, BoxErr> {
        let book = self.client.get_order_book_orders(self.market, 1).await?;
        let bid: f64 = book
            .bids
            .first()
            .ok_or("no bids on the book")?
            .price
            .parse()?;
        Ok(((bid * (1.0 - MIN_DISTANCE)) * self.pscale).floor() as u32)
    }

    fn order(&self, coi: i64, price_ticks: u32, order_expiry_offset_ms: i64) -> CreateOrderTx {
        CreateOrderTx::new(
            self.market,
            coi,
            ORDER_SIZE_UNITS,
            price_ticks,
            false, // bid
            ORDER_TYPE_LIMIT,
            TIME_IN_FORCE_POST_ONLY,
            false,
            0,
            now_ms() + order_expiry_offset_ms,
        )
    }

    /// A transaction that is always valid, costs no margin and changes nothing: the nonce probe.
    fn probe(&self) -> CancelAllOrdersTx {
        CancelAllOrdersTx::new(CANCEL_ALL_IMMEDIATE, 0)
    }

    fn probe_payload(&self, nonce: i64) -> Result<serde_json::Value, BoxErr> {
        let mut probe = self.probe();
        Ok(self.signer.sign_tx(&mut probe, nonce)?)
    }

    async fn cancel_owned(&self, owned: &[u64]) -> usize {
        let Ok(page) = self
            .client
            .get_account_active_orders(self.account, Some(self.market as u32), Some(100), None)
            .await
        else {
            return 0;
        };
        let mut cancelled = 0;
        for order in page.items.iter() {
            let Some(coi) = order.client_order_index else {
                continue;
            };
            if !owned.contains(&coi) {
                continue;
            }
            let mut cancel = CancelOrderTx::new(self.market, order.order_index);
            match self.session.submit(&mut cancel).await {
                Ok(_) => cancelled += 1,
                Err(error) => println!("    cancel {coi} failed: {}", brief(&error.to_string())),
            }
        }
        cancelled
    }

    async fn still_live(&self, owned: &[u64]) -> usize {
        let Ok(page) = self
            .client
            .get_account_active_orders(self.account, Some(self.market as u32), Some(100), None)
            .await
        else {
            return usize::MAX;
        };
        page.items
            .iter()
            .filter(|order| {
                order
                    .client_order_index
                    .map(|coi| owned.contains(&coi))
                    .unwrap_or(false)
            })
            .count()
    }

    /// Cancel, wait for the venue's order list to agree, and re-sync the nonce stream whenever our
    /// view is wrong.
    ///
    /// The recovery loop is the point: if a submission is refused, our allocator has advanced past a
    /// value the venue may never have consumed, and every later transaction can be refused too (live
    /// evidence: six cancels in a row, all `21104`). Re-reading `/nextNonce` is the way back.
    async fn settle(&self, owned: &[u64], label: &str) -> Result<(), BoxErr> {
        if owned.is_empty() {
            return Ok(());
        }
        for round in 0..4 {
            self.cancel_owned(owned).await;
            if self.still_live(owned).await == 0 {
                return Ok(());
            }
            let nonce = self.session.resync_nonce().await?;
            row(label, &format!("round {round}: venue nonce"), nonce);
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        Err(format!(
            "{label}: {} order(s) of this phase are still live",
            self.still_live(owned).await
        )
        .into())
    }
}

fn kind(error: &SubmitError) -> &'static str {
    match error {
        SubmitError::NotSent(_) => "not_sent",
        SubmitError::Rejected(_) => "rejected",
        SubmitError::Ambiguous(_) => "ambiguous",
        SubmitError::QueueFull { .. } => "queue_full",
        SubmitError::RateLimited { .. } => "rate_limited",
        SubmitError::Closed => "closed",
    }
}

fn brief(error: &str) -> String {
    error
        .chars()
        .take(200)
        .collect::<String>()
        .replace('\n', " ")
}

/// Phase 1 — a full parallel burst on one key must be accepted, in nonce order.
async fn phase_ordered(ctx: &Ctx, depth: usize) -> Result<(), BoxErr> {
    let mut handles = Vec::with_capacity(depth);
    for _ in 0..depth {
        let mut probe = ctx.probe();
        let session = ctx.session.clone();
        handles.push(tokio::spawn(async move {
            let started = Instant::now();
            let outcome = session.submit(&mut probe).await;
            (started.elapsed().as_secs_f64() * 1000.0, outcome)
        }));
    }

    let (mut accepted, mut failures, mut first, mut slowest) =
        (0usize, 0usize, String::new(), 0.0f64);
    for handle in handles {
        let (ms, outcome) = handle.await?;
        slowest = slowest.max(ms);
        match outcome {
            Ok(_) => accepted += 1,
            Err(error) => {
                failures += 1;
                if first.is_empty() {
                    first = format!("{}: {}", kind(&error), brief(&error.to_string()));
                }
            }
        }
    }
    row("ordered", &format!("depth {depth}: accepted"), accepted);
    row("ordered", &format!("depth {depth}: failures"), failures);
    row(
        "ordered",
        &format!("depth {depth}: slowest submit_ms"),
        format!("{slowest:.1}"),
    );
    if failures > 0 {
        row("ordered", &format!("depth {depth}: first failure"), &first);
        // A refusal here means the stream is out of step; show the venue's view.
        row(
            "ordered",
            &format!("depth {depth}: venue nonce"),
            ctx.session.resync_nonce().await?,
        );
    }
    Ok(())
}

/// Phase 2 — the same burst with the frames written **out of nonce order**. Deliberately wrong: it
/// measures how much the venue's ordering guarantee is worth, and whether the stream recovers.
async fn phase_shuffled(ctx: &Ctx, depth: usize) -> Result<(), BoxErr> {
    let mut nonces = Vec::with_capacity(depth);
    for _ in 0..depth {
        nonces.push(ctx.client.next_nonce().await?);
    }
    let mut payloads = Vec::with_capacity(depth);
    for nonce in &nonces {
        payloads.push(ctx.probe_payload(*nonce)?);
    }

    // Deterministic pseudo-shuffle: no rng dependency, same order every run.
    let mut order: Vec<usize> = (0..depth).collect();
    order.sort_by_key(|index| index.wrapping_mul(2_654_435_761) % 1009);

    let (mut accepted, mut rejected, mut first) = (0usize, 0usize, String::new());
    for index in order {
        match ctx
            .ws
            .send_tx(TX_TYPE_L2_CANCEL_ALL_ORDERS, payloads[index].clone())
            .await
        {
            Ok(_) => accepted += 1,
            Err(error) => {
                rejected += 1;
                if first.is_empty() {
                    first = brief(&error.to_string());
                }
            }
        }
    }
    row("shuffled", &format!("depth {depth}: accepted"), accepted);
    row("shuffled", &format!("depth {depth}: rejected"), rejected);
    if !first.is_empty() {
        row(
            "shuffled",
            &format!("depth {depth}: first rejection"),
            &first,
        );
    }
    let resynced = ctx.session.resync_nonce().await?;
    row(
        "shuffled",
        &format!("depth {depth}: nonce after resync"),
        resynced,
    );
    Ok(())
}

/// Phase 3 — is the stream strictly sequential, or only increasing?
async fn phase_gap(ctx: &Ctx) -> Result<(), BoxErr> {
    let base = ctx.client.next_nonce().await?;
    row("gap", "allocated nonce", base);

    // Skip three: submit base + 3 while the venue expects `base`.
    let ahead = ctx.probe_payload(base + 3)?;
    let ahead_outcome = ctx.ws.send_tx(TX_TYPE_L2_CANCEL_ALL_ORDERS, ahead).await;
    row(
        "gap",
        "base+3 (skipped 3)",
        match &ahead_outcome {
            Ok(_) => "ACCEPTED".to_string(),
            Err(error) => format!("rejected: {}", brief(&error.to_string())),
        },
    );

    // Then an older nonce. Accepted would mean nonces may repeat — which would break every reclaim
    // rule in the SDK. Refused means the stream is monotonic and never reused.
    let behind = ctx.probe_payload(base + 1)?;
    let behind_outcome = ctx.ws.send_tx(TX_TYPE_L2_CANCEL_ALL_ORDERS, behind).await;
    row(
        "gap",
        "base+1 (older, after base+3)",
        match &behind_outcome {
            Ok(_) => "ACCEPTED".to_string(),
            Err(error) => format!("rejected: {}", brief(&error.to_string())),
        },
    );

    let resynced = ctx.session.resync_nonce().await?;
    row("gap", "nonce after resync", resynced);
    Ok(())
}

/// Phase 4 — does a venue rejection consume the nonce, or wedge the key?
///
/// Live evidence from the first run: a refused transaction leaves the venue's expected nonce exactly
/// where it was, so submitting the *next* nonce is a gap and is refused `21104` — every later order
/// with it. With the session's healing rule in place, the order after a refusal must be accepted
/// **without the caller doing anything**.
async fn phase_rejection(ctx: &Ctx) -> Result<(), BoxErr> {
    let price = ctx.safe_price_ticks().await?;

    let before = ctx.client.prime_nonce().await?;
    let coi_bad = now_ms() * 100 + 1;
    let mut bad = ctx.order(coi_bad, price, INVALID_EXPIRY_MS);
    row(
        "reject",
        &format!("invalid order, nonce {before}"),
        match ctx.session.submit(&mut bad).await {
            Ok(_) => "ACCEPTED (unexpected)".to_string(),
            Err(error) => format!("{}: {}", kind(&error), brief(&error.to_string())),
        },
    );

    // No manual resync: the session has to notice and heal on its own.
    let mut probe = ctx.probe();
    let outcome = ctx.session.submit(&mut probe).await;
    row(
        "reject",
        "probe, no manual resync",
        match &outcome {
            Ok(_) => "ACCEPTED (recovered automatically)".to_string(),
            Err(error) => format!("{}: {}", kind(error), brief(&error.to_string())),
        },
    );
    row(
        "reject",
        "venue nonce (after recovery)",
        ctx.client.prime_nonce().await?,
    );
    ctx.settle(&[coi_bad as u64], "reject").await?;
    Ok(())
}

/// Phase 6 — does a **refusal** consume the venue's nonce?
///
/// Answered with two reads and one transaction: peek `/nextNonce`, get refused, peek again. If the
/// venue's value is unchanged, the refusal did not consume it — which means the client must reuse that
/// nonce (a gap is refused, see the `gap` phase), and is exactly why `Session` re-syncs after any
/// refusal instead of assuming its own counter.
async fn phase_consume(ctx: &Ctx) -> Result<(), BoxErr> {
    let price = ctx.safe_price_ticks().await?;

    let before = ctx.client.prime_nonce().await?;
    row("consume", "venue nonce before", before);

    // Raw send with the explicit nonce, so the session's healing cannot mask the answer.
    let mut bad = ctx.order(now_ms() * 100 + 7, price, INVALID_EXPIRY_MS);
    let payload = ctx.signer.sign_tx(&mut bad, before)?;
    let outcome = ctx.ws.send_tx(TX_TYPE_L2_CREATE_ORDER, payload).await;
    row(
        "consume",
        "invalid order (short expiry)",
        match &outcome {
            Ok(_) => "ACCEPTED (unexpected)".to_string(),
            Err(error) => brief(&error.to_string()),
        },
    );

    let after = ctx.client.prime_nonce().await?;
    row("consume", "venue nonce after", after);
    row(
        "consume",
        "refusal consumed the nonce?",
        if after == before {
            "NO - the same nonce must be reused"
        } else {
            "yes - the venue advanced on refusal"
        },
    );
    Ok(())
}

/// Phase 5 — one frame, valid and invalid transactions together. Is the frame atomic?
async fn phase_batch(ctx: &Ctx) -> Result<(), BoxErr> {
    let price = ctx.safe_price_ticks().await?;
    let count = 5usize;
    let poisoned = 2usize;

    let mut owned: Vec<u64> = Vec::with_capacity(count);
    let mut frame = Vec::with_capacity(count);
    for index in 0..count {
        let nonce = ctx.client.next_nonce().await?;
        let coi = now_ms() * 100 + index as i64;
        owned.push(coi as u64);
        let offset = if index == poisoned {
            INVALID_EXPIRY_MS
        } else {
            ORDER_EXPIRY_MS
        };
        let mut tx = ctx.order(coi, price, offset);
        frame.push((TX_TYPE_L2_CREATE_ORDER, ctx.signer.sign_tx(&mut tx, nonce)?));
    }

    let outcome: Result<WsTxAck, _> = ctx.ws.send_batch(frame).await;
    row(
        "batch",
        "frame of 5 (1 invalid order)",
        match &outcome {
            Ok(_) => "ACCEPTED, one ack".to_string(),
            Err(_) => "REJECTED as a frame".to_string(),
        },
    );
    match &outcome {
        Ok(ack) => row("batch", "tx hashes in ack", ack.tx_hash.len()),
        Err(error) => row("batch", "frame error", brief(&error.to_string())),
    }

    // The only authority on what executed is the account's own order list: every accepted order is
    // resting (post-only, far from the touch), so "live" == "the venue applied it".
    let live = ctx.still_live(&owned).await;
    row("batch", &format!("of {count} in frame, resting"), live);
    row(
        "batch",
        "frame atomic?",
        if live == 0 {
            "yes (nothing applied)"
        } else {
            "NO (partial apply)"
        },
    );

    // Stream health after the frame, whichever way the venue answered.
    let follow_nonce = ctx.client.next_nonce().await?;
    let mut follow = ctx.probe();
    let follow_outcome = ctx.session.submit(&mut follow).await;
    row(
        "batch",
        &format!("probe, nonce {follow_nonce}"),
        match &follow_outcome {
            Ok(_) => "ACCEPTED".to_string(),
            Err(error) => format!("{}: {}", kind(error), brief(&error.to_string())),
        },
    );

    ctx.settle(&owned, "batch").await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), BoxErr> {
    dotenv::dotenv().ok();
    env_logger::init();

    if std::env::var("LIVE_SMOKE").as_deref() != Ok("yes") {
        println!("This places real orders on a live network. Set LIVE_SMOKE=yes to run it.");
        return Ok(());
    }

    let name = std::env::var("LIGHTER_NETWORK").unwrap_or_else(|_| "testnet".into());
    let network = Network::from_name(&name).ok_or_else(|| format!("unknown network {name}"))?;
    let host = network.api_base_url().to_string();
    let chain_id = network.chain_id();
    let market: i16 = std::env::var("MATRIX_MARKET")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let depths: Vec<usize> = std::env::var("MATRIX_DEPTHS")
        .unwrap_or_else(|_| "1,8,32,64".into())
        .split(',')
        .filter_map(|value| value.trim().parse().ok())
        .collect();
    let phases: Vec<String> = std::env::var("MATRIX_PHASES")
        .unwrap_or_else(|_| "ordered,shuffled,gap,reject,batch".into())
        .split(',')
        .map(|value| value.trim().to_string())
        .collect();

    let key = std::env::var("API_PRIVATE_KEY")?;
    let account: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key: u8 = std::env::var("API_KEY_INDEX")?.parse()?;

    let pscale = {
        let probe_client = LighterClient::new(host.clone(), &key, account, api_key, chain_id)?;
        let details = probe_client.get_order_book_details(market as u32).await?;
        10f64.powi(i32::from(details.price_decimals.unwrap_or(1)))
    };
    let ws_url = network.ws_url().to_string();

    println!("nonce matrix — {name} ({host}), chain {chain_id}, market {market}");
    println!("phases: {phases:?}, depths: {depths:?}");
    println!(
        "ordered/shuffled bursts use CancelAllOrders as the probe (no margin); the batch phase places \
         real post-only orders\n"
    );

    let session = Session::connect(SessionConfig {
        base_url: host.clone(),
        ws_url: Some(ws_url.clone()),
        private_key_hex: key.clone(),
        account_index: account,
        api_key_index: api_key,
        chain_id,
        max_in_flight: 256,
        prewarm_connections: 2,
    })
    .await?;
    // A second signer is only used to sign with caller-chosen nonces; signing is stateless.
    let signer = SignerClient::new(&key, account, api_key, chain_id)?;
    let ctx = Ctx {
        client: session.client().clone(),
        ws: WsOrderClient::connect(ws_url.as_str()).await?,
        signer,
        session,
        market,
        pscale,
        account,
    };

    for phase in &phases {
        match phase.as_str() {
            "ordered" => {
                for depth in &depths {
                    phase_ordered(&ctx, *depth).await?;
                }
            }
            "shuffled" => {
                for depth in &depths {
                    phase_shuffled(&ctx, *depth).await?;
                }
            }
            "gap" => phase_gap(&ctx).await?,
            "reject" => phase_rejection(&ctx).await?,
            "batch" => phase_batch(&ctx).await?,
            "consume" => phase_consume(&ctx).await?,
            other => println!("unknown phase {other}"),
        }
    }

    // Final safety net: the run must not leave anything live on this market.
    let live = ctx
        .client
        .get_account_active_orders(account, Some(market as u32), Some(100), None)
        .await?;
    if live.items.is_empty() {
        row("final", "active orders on market", 0);
        println!("\nCLEAN: no order from this run is still live.");
        Ok(())
    } else {
        Err(format!(
            "{} order(s) still live on market {market}: {:?}",
            live.items.len(),
            live.items
                .iter()
                .map(|order| order.order_index)
                .collect::<Vec<_>>()
        )
        .into())
    }
}
