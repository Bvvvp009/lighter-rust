//! Ask the venue to put **one explicit market** on isolated margin at a leverage the market
//! actually allows.
//!
//! The trap this example was built to stop: `50x` implies `initial_margin_fraction = 200`, but a
//! request below the market's own **minimum** initial margin fraction is refused by the venue.
//! Measured live, perps BTC (market `1`) reports `default_initial_margin_fraction: 500`
//! (= 20x, where it starts) and `min_initial_margin_fraction: 200` (= **50x, the maximum**).
//! Initial margin fractions are in **1/10_000**, so `leverage = 10_000 / imf` and a *smaller*
//! fraction is *more* leverage: `500` is the default, `200` is the ceiling-equivalent. So this
//! example:
//!
//! 1. reads `GET /api/v1/orderBookDetails?market_id=..` and prints the market's **symbol** and
//!    `market_type`, so the market is identified by the venue rather than by a comment;
//! 2. reads the market's four risk fractions from that same response —
//!    `default_initial_margin_fraction`, `min_initial_margin_fraction`,
//!    `maintenance_margin_fraction`, `closeout_margin_fraction` — and derives the maximum leverage
//!    from the **min** fraction through `api_client::types::leverage_from_imf` (the inverse of
//!    `UpdateLeverageTx::from_leverage`, so the two directions cannot drift apart);
//! 3. **clamps** its own requested leverage to that maximum with a printed warning, and
//!    prints the derivation (`default IMF 500 = 20x, min IMF 200 = 50x max`);
//! 4. only if the response omits `min_initial_margin_fraction` does it fall back to
//!    `LEVERAGE_CEILING_IMF` (that variable now stands in for the *minimum* fraction, not for the
//!    default), and it says so when it does; with neither available it refuses instead of
//!    guessing.
//!
//! Market: `MARKET_INDEX` (default `0`, ETH-USD on mainnet). `update_leverage_isolated_50x` and
//! `update_leverage_cross_20x` default to the **same** market, so whichever runs last wins; set
//! `MARKET_INDEX` to a different market to keep the two examples from undoing each other.
//!
//! Gate: `RUN_LIVE_ORDERS=true` (or `1`). `DRY_RUN=1` prints the derivation with documented
//! placeholder values and exits 0 (no credential, no client, no network).

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::tx::UpdateLeverageTx;
use api_client::types::{leverage_from_imf, OrderBookDetails};
use api_client::LighterClient;
use std::env;

/// What this example asks for when the market allows it.
const REQUESTED_LEVERAGE: u16 = 50;
/// 1 = ISOLATED_MARGIN.
const MARGIN_MODE: u8 = 1;

/// Documented `orderBookDetails` risk fractions for perps BTC (market 1), in 1/10_000:
/// `(default_imf, min_imf, maintenance_imf, closeout_imf)`.
///
/// Used **only** by the dry run, where nothing is fetched, and labelled as a placeholder there.
/// 500 = 20x default, 200 = 50x maximum, 120 = 1.2% maintenance, 80 = 0.8% closeout.
const BTC_MARKET1_PLACEHOLDER: (u32, u32, u32, u32) = (500, 200, 120, 80);

fn env_opt(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn market_index_from_env() -> i16 {
    env_opt("MARKET_INDEX")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Fallback for the market's **minimum** initial margin fraction, used only when the response
/// omits it. It has to be supplied by the operator because it is a venue-side value: an IMF is in
/// 1/10_000 and a smaller fraction is more leverage, so this is the high-leverage bound.
fn fallback_min_imf_from_env() -> Option<u32> {
    env_opt("LEVERAGE_CEILING_IMF").and_then(|v| v.parse().ok())
}

/// `leverage` -> the `initial_margin_fraction` that would actually be signed, through the encoder
/// rather than a second copy of the division.
fn imf_for(leverage: u16) -> u16 {
    UpdateLeverageTx::from_leverage(0, leverage, MARGIN_MODE).initial_margin_fraction
}

/// One market's reported risk parameters, plus where they came from.
struct RiskParams {
    market_index: i16,
    symbol: String,
    /// `orderBookDetails` when fetched live, `PLACEHOLDER` in a dry run.
    source: &'static str,
    default_imf: Option<u32>,
    min_imf: Option<u32>,
    maintenance_imf: Option<u32>,
    closeout_imf: Option<u32>,
}

impl RiskParams {
    fn from_details(market_index: i16, details: &OrderBookDetails) -> Self {
        Self {
            market_index,
            symbol: display_symbol(details),
            source: "orderBookDetails",
            default_imf: details.default_initial_margin_fraction,
            min_imf: details.min_initial_margin_fraction,
            maintenance_imf: details.maintenance_margin_fraction,
            closeout_imf: details.closeout_margin_fraction,
        }
    }

    /// The documented market 1 (BTC perps) figures, for the dry run, labelled as placeholders.
    fn placeholder(market_index: i16) -> Self {
        let (default_imf, min_imf, maintenance_imf, closeout_imf) = BTC_MARKET1_PLACEHOLDER;
        Self {
            market_index,
            symbol: "BTC-PERP, placeholder".to_string(),
            source: "PLACEHOLDER",
            default_imf: Some(default_imf),
            min_imf: Some(min_imf),
            maintenance_imf: Some(maintenance_imf),
            closeout_imf: Some(closeout_imf),
        }
    }
}

/// `BTC` + `perps` -> `BTC-PERP`, so the printed block names the market the way a trader does.
fn display_symbol(details: &OrderBookDetails) -> String {
    let symbol = details.symbol.as_deref().unwrap_or("<no symbol>");
    match details.market_type.as_deref() {
        Some("perps") => format!("{symbol}-PERP"),
        Some(other) => format!("{symbol}-{}", other.to_uppercase()),
        None => symbol.to_string(),
    }
}

/// `500` -> `500 = 20x`; `<absent>` when the venue did not report it.
fn imf_with_leverage(imf: Option<u32>) -> String {
    match imf {
        Some(value) => match leverage_from_imf(Some(value)) {
            Some(leverage) => format!("{value} = {leverage}x"),
            None => format!("{value} = <?x>"),
        },
        None => "<absent>".to_string(),
    }
}

fn imf_raw(imf: Option<u32>) -> String {
    match imf {
        Some(value) => value.to_string(),
        None => "<absent>".to_string(),
    }
}

/// Outcome of reading the ceiling: the leverage to submit and where the ceiling came from.
struct Decision {
    /// Leverage that will be sent.
    leverage: u16,
    /// The market's maximum, when known.
    max_leverage: Option<u16>,
}

impl Decision {
    fn imf(&self) -> u16 {
        imf_for(self.leverage)
    }
}

/// Print the risk block, resolve the ceiling (min IMF, then the env fallback) and clamp the
/// example's own request to it. Returns `Err` only when the ceiling is genuinely unknown.
fn print_derivation(
    params: &RiskParams,
    fallback_min_imf: Option<u32>,
) -> Result<Decision, String> {
    let requested_imf = imf_for(REQUESTED_LEVERAGE);

    // The block, in the same shape on the live and dry paths.
    println!(
        "market {} ({}): default IMF {}, min IMF {} max, maintenance {}, closeout {}",
        params.market_index,
        params.symbol,
        imf_with_leverage(params.default_imf),
        imf_with_leverage(params.min_imf),
        imf_raw(params.maintenance_imf),
        imf_raw(params.closeout_imf),
    );

    // The ceiling is the *minimum* fraction; the env var only stands in when it is absent.
    let (min_imf, source) = match (params.min_imf, fallback_min_imf) {
        (Some(imf), _) => (Some(imf), params.source),
        (None, Some(imf)) => {
            println!(
                "  NOTE: min_initial_margin_fraction is absent from {source_name}, so \
                 LEVERAGE_CEILING_IMF={imf} is used as the stand-in (minimum) IMF.",
                source_name = params.source
            );
            (Some(imf), "LEVERAGE_CEILING_IMF")
        }
        (None, None) => (None, params.source),
    };
    let Some(min_imf) = min_imf else {
        println!("requested {REQUESTED_LEVERAGE}x -> imf {requested_imf} (UNKNOWN)");
        return Err(format!(
            "unknown maximum leverage for market {} ({}): the response carries no \
             min_initial_margin_fraction and LEVERAGE_CEILING_IMF is unset, so a \
             {REQUESTED_LEVERAGE}x (imf {requested_imf}) request cannot be checked against the \
             venue's own floor — and the venue refuses one below it. Set \
             LEVERAGE_CEILING_IMF=<minimum imf> (e.g. 200 for 50x) to supply it. Nothing was \
             signed.",
            params.market_index, params.symbol
        ));
    };
    if !(1..=10_000).contains(&min_imf) {
        return Err(format!(
            "minimum initial margin fraction {min_imf} from {source} is out of range: \
             1..=10000 (10000 = 1x). Nothing was signed."
        ));
    }

    let max_leverage = leverage_from_imf(Some(min_imf)).ok_or_else(|| {
        format!(
            "minimum initial margin fraction {min_imf} from {source} does not map onto a \
             leverage. Nothing was signed."
        )
    })?;
    let leverage = REQUESTED_LEVERAGE.min(max_leverage);
    let decision = Decision {
        leverage,
        max_leverage: Some(max_leverage),
    };

    if leverage == REQUESTED_LEVERAGE {
        println!("requested {REQUESTED_LEVERAGE}x -> imf {requested_imf} (allowed)");
    } else {
        println!(
            "requested {REQUESTED_LEVERAGE}x -> imf {requested_imf} (CLAMPED to {leverage}x -> imf {})",
            decision.imf()
        );
        println!(
            "  WARNING: {REQUESTED_LEVERAGE}x (imf {requested_imf}) is below this market's minimum \
             initial margin fraction {min_imf} (from {source}), i.e. more leverage than the market \
             allows (max {max_leverage}x); submitting {leverage}x (imf {}) instead.",
            decision.imf()
        );
    }
    Ok(decision)
}

/// `DRY_RUN=1` (or `true`) prints the derived leverage change and exits 0: no credential is read,
/// no client is built and nothing is signed.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn dry_run_report() {
    let market_index = market_index_from_env();

    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — UPDATE LEVERAGE, ISOLATED MARGIN");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  PLACEHOLDERS: a dry run does not fetch anything, so the risk values below are the");
    println!("                documented GET /api/v1/orderBookDetails figures for market 1 (BTC");
    println!("                perps), NOT a live read of market {market_index}.");
    let params = RiskParams::placeholder(market_index);
    // The env fallback is only meaningful on the live path; a dry run must succeed with no env.
    let decision = print_derivation(&params, None);
    match &decision {
        Ok(decision) => {
            println!("  source           : {} (not fetched)", params.source);
            println!(
                "  max leverage     : {}x (10_000 / min IMF)",
                decision
                    .max_leverage
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".to_string())
            );
        }
        Err(err) => println!("  ceiling          : UNKNOWN — the live path would refuse: {err}"),
    }
    println!("  margin mode      : {MARGIN_MODE} (ISOLATED)");
    println!("  transaction      : UpdateLeverage (tx 20), L2-signed");
    println!();
    println!(
        "  market collision : update_leverage_cross_20x targets market 0 too, so the two examples"
    );
    println!("                     undo each other; set MARKET_INDEX to separate them.");
    println!();
    println!("done: nothing was signed or sent.");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    println!("{}", "═".repeat(80));
    println!("UPDATE LEVERAGE — ISOLATED MARGIN");
    println!("{}", "═".repeat(80));
    println!();

    dotenv::dotenv().ok();

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example changes a market's leverage to isolated margin \
             (it mutates account configuration rather than placing an order). Set \
             RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;
    let market_index = market_index_from_env();

    println!("📋 Configuration:");
    println!("  Base URL: {}", base_url);
    println!("  Account Index: {}", account_index);
    println!("  API Key Index: {}", api_key_index);
    println!("  Market Index: {} (MARKET_INDEX)", market_index);
    println!();

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    // Identify the market, and take its risk parameters, from the venue rather than a comment.
    let details = client.get_order_book_details(market_index as u32).await?;
    println!(
        "  Market: {} (index {}) market_type={} status={}",
        details.symbol.as_deref().unwrap_or("<no symbol>"),
        details.market_index,
        details.market_type.as_deref().unwrap_or("<no market_type>"),
        details.status.as_deref().unwrap_or("<no status>")
    );
    println!();

    let params = RiskParams::from_details(market_index, &details);
    let decision = print_derivation(&params, fallback_min_imf_from_env())?;
    let leverage = decision.leverage;
    let imf = decision.imf();
    println!();
    println!(
        "  Setting market {market_index} to {leverage}x (imf {imf}), margin_mode {MARGIN_MODE} (ISOLATED)"
    );
    println!();

    let response = client
        .update_leverage(market_index, leverage, MARGIN_MODE)
        .await?;

    println!("📥 Response:");
    println!("{}", serde_json::to_string_pretty(&response)?);
    println!();

    let code = response["code"].as_i64().unwrap_or_default();
    if code != 200 {
        return Err(format!(
            "updateLeverage rejected by the venue with code {code} for market {market_index} at \
             {leverage}x (imf {imf}), against a min_initial_margin_fraction of {min_imf:?}. If the \
             message names the margin fraction, re-read GET /api/v1/orderBookDetails — the market's \
             real floor is not what the SDK just parsed.",
            min_imf = params.min_imf
        )
        .into());
    }

    println!(
        "✅ leverage updated: market {market_index} ({}) is now {leverage}x (imf {imf}), ISOLATED",
        details.symbol.as_deref().unwrap_or("<no symbol>")
    );
    if let Some(tx_hash) = response["tx_hash"].as_str() {
        println!("📜 Transaction Hash: {}", tx_hash);
    }

    Ok(())
}
