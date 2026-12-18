use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type JsonObject = BTreeMap<String, serde_json::Value>;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Cursor {
    #[serde(default, alias = "next_cursor")]
    pub next: Option<String>,
    #[serde(default)]
    pub has_next: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountAsset {
    #[serde(default, alias = "asset_id")]
    pub asset_index: u32,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default, alias = "balance")]
    pub total_balance: Option<String>,
    #[serde(default)]
    pub available_balance: Option<String>,
    #[serde(default)]
    pub locked_balance: Option<String>,
}

/// Which outcome of a binary-options market a holding is long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoOutcome {
    /// The YES outcome (`sign == 1`).
    Yes,
    /// The NO outcome (`sign == -1`).
    No,
}

/// A binary-options holding.
///
/// `size` is a **magnitude** and carries no direction: the YES/NO side is `sign`
/// (`1` = YES, `-1` = NO). Reading `size` alone silently reports every position as
/// long the YES outcome.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BoPosition {
    /// The binary-options market, usable as `market_index` when closing.
    #[serde(default)]
    pub market_id: i64,
    /// Total quote paid to enter.
    #[serde(default)]
    pub entry_quote: String,
    /// Average price paid for the held outcome (the YES price when `sign == 1`).
    #[serde(default)]
    pub avg_entry_price: String,
    /// `1` = holds YES, `-1` = holds NO.
    ///
    /// `None` means the payload did not carry a side, so the direction is unknown; it is
    /// deliberately **not** defaulted to YES.
    #[serde(default)]
    pub sign: Option<i32>,
    /// Magnitude only; combine with `sign`.
    #[serde(default)]
    pub size: String,
}

impl BoPosition {
    /// The held outcome, or `None` when the payload carried no usable side.
    ///
    /// A value outside `{1, -1}` (including `0`) is not guessed at.
    pub fn outcome(&self) -> Option<BoOutcome> {
        match self.sign? {
            1 => Some(BoOutcome::Yes),
            -1 => Some(BoOutcome::No),
            _ => None,
        }
    }

    /// `true` when this holds the NO outcome.
    pub fn is_no(&self) -> bool {
        matches!(self.sign, Some(-1))
    }

    /// Size with its direction applied.
    ///
    /// Returns `None` when the side is unknown (`outcome()` is `None`): no direction, no
    /// signed size. Also returns `None` when `size` is not a parseable decimal, rather
    /// than inventing a number.
    pub fn signed_size(&self) -> Option<f64> {
        let magnitude: f64 = self.size.trim().parse().ok()?;
        match self.outcome()? {
            BoOutcome::Yes => Some(magnitude),
            BoOutcome::No => Some(-magnitude),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountPosition {
    #[serde(default, alias = "market_id")]
    pub market_index: u32,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub initial_margin_fraction: Option<String>,
    #[serde(default)]
    pub open_order_count: Option<u32>,
    #[serde(default)]
    pub pending_order_count: Option<u32>,
    #[serde(default)]
    pub position_tied_order_count: Option<u32>,
    #[serde(default, alias = "position")]
    pub base_amount: Option<String>,
    #[serde(default, alias = "position_value")]
    pub quote_amount: Option<String>,
    /// Direction: `1` long, `-1` short.
    ///
    /// The exchange reports `position` as an unsigned magnitude, so without this a long and a short
    /// of the same size are indistinguishable. Verified against live mainnet responses, which carry
    /// `{"position":"0.00005","sign":1}`.
    #[serde(default)]
    pub sign: Option<i8>,
    #[serde(default, alias = "avg_entry_price")]
    pub entry_price: Option<String>,
    #[serde(default)]
    pub liquidation_price: Option<String>,
    #[serde(default)]
    pub unrealized_pnl: Option<String>,
    #[serde(default)]
    pub realized_pnl: Option<String>,
    #[serde(default)]
    pub total_funding_paid_out: Option<String>,
    #[serde(default)]
    pub margin_mode: Option<u8>,
    #[serde(default)]
    pub margin_set_flag: Option<u32>,
    #[serde(default)]
    pub allocated_margin: Option<String>,
    #[serde(default)]
    pub total_discount: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountLimits {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub account_index: i64,
    #[serde(default)]
    pub max_llp_percentage: Option<i32>,
    #[serde(default)]
    pub max_llp_amount: Option<String>,
    #[serde(default)]
    pub user_tier: Option<String>,
    #[serde(default)]
    pub can_create_public_pool: Option<bool>,
    /// Maker fee for this account's current tier, in **millionths** (100 = 1 bps).
    #[serde(default)]
    pub current_maker_fee_tick: Option<i64>,
    /// Taker fee for this account's current tier, in **millionths**.
    #[serde(default)]
    pub current_taker_fee_tick: Option<i64>,
    /// Effective staked LIT, including active leases.
    #[serde(default)]
    pub effective_lit_stakes: Option<String>,
    /// LIT currently leased out.
    #[serde(default)]
    pub leased_lit: Option<String>,
    #[serde(default)]
    pub user_tier_name: Option<String>,
    #[serde(default)]
    pub user_tier_last_update: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Account {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    #[serde(alias = "account_id")]
    pub account_index: i64,
    #[serde(default)]
    pub index: Option<i64>,
    #[serde(default)]
    pub l1_address: Option<String>,
    #[serde(default)]
    pub available_balance: Option<String>,
    #[serde(default)]
    pub collateral: Option<String>,
    #[serde(default)]
    pub total_asset_value: Option<String>,
    #[serde(default)]
    pub cross_asset_value: Option<String>,
    /// Margin currently reserved across all cross positions and resting orders.
    ///
    /// Worth reading before assuming why an order was refused: `21739 not enough margin` arrives
    /// even when `available_balance` looks sufficient, so the requirement — not the balance — is the
    /// number that explains it.
    #[serde(default)]
    pub cross_initial_margin_requirement: Option<String>,
    #[serde(default)]
    pub cross_maintenance_margin_requirement: Option<String>,
    #[serde(default)]
    pub account_trading_mode: Option<u8>,
    #[serde(default)]
    pub assets: Option<Vec<AccountAsset>>,
    #[serde(default)]
    pub positions: Option<Vec<AccountPosition>>,
    /// Binary-options holdings. Absent (not empty) on accounts with no BO activity.
    #[serde(default)]
    pub bo_positions: Option<Vec<BoPosition>>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DetailedAccounts {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub total: Option<i64>,
    #[serde(default)]
    pub accounts: Vec<Account>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Status {
    #[serde(default)]
    pub status: Option<i32>,
    #[serde(default)]
    pub network_id: Option<i32>,
    #[serde(default)]
    pub timestamp: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ZkLighterInfo {
    #[serde(default)]
    pub contract_address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApiKeyInfo {
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default)]
    pub api_key_index: Option<u8>,
    #[serde(default)]
    pub nonce: Option<i64>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub transaction_time: Option<i64>,
    /// Signing scheme the sequencer registered for this key: `0` = Schnorr,
    /// `1` = ECDSA.
    ///
    /// **Optional on purpose.** Deployments that predate the ECDSA migration do
    /// not send this field, so requiring it would fail to parse a valid response.
    /// [`ApiKeyInfo::scheme`] returns `None` rather than inventing a default,
    /// because guessing wrong here means signing with the wrong scheme.
    #[serde(default, alias = "KeyType")]
    pub key_type: Option<u8>,
}

impl ApiKeyInfo {
    /// The signing scheme the sequencer reports, or `None` when the deployment
    /// does not report one. An unrecognised code also yields `None`: a future
    /// scheme must not be silently mapped onto Schnorr or ECDSA.
    pub fn scheme(&self) -> Option<signer::KeyKind> {
        self.key_type.and_then(signer::KeyKind::from_u8)
    }

    /// `true` when the sequencer says this key is ECDSA.
    pub fn is_ecdsa(&self) -> bool {
        self.scheme() == Some(signer::KeyKind::Ecdsa)
    }

    /// Compare the locally-held key against what the server reports.
    ///
    /// Returns a mismatch message, or `None` when they agree or the server
    /// reported nothing. A mismatch is unrecoverable at signing time (every
    /// signature is rejected), so it is worth checking once at startup instead of
    /// discovering it on the first order.
    pub fn check_local_key(&self, local: &signer::KeyManager) -> Option<String> {
        let reported = self.scheme()?;
        if reported == local.kind() {
            return None;
        }
        Some(format!(
            "api key {} is registered on-chain as {reported:?} but the local key is {:?}; every              signature will be rejected. Use the key whose scheme matches the registration, or              register a new key.",
            self.api_key_index.unwrap_or_default(),
            local.kind()
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountApiKeys {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, alias = "api_keys")]
    pub api_keys: Vec<ApiKeyInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespGetMakerOnlyApiKeys {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub api_key_indexes: Vec<u16>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RespSetMakerOnlyApiKeys {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PnLEntry {
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub trade_pnl: Option<f64>,
    #[serde(default)]
    pub trade_spot_pnl: Option<f64>,
    #[serde(default)]
    pub inflow: Option<f64>,
    #[serde(default)]
    pub outflow: Option<f64>,
    #[serde(default)]
    pub spot_outflow: Option<f64>,
    #[serde(default)]
    pub spot_inflow: Option<f64>,
    #[serde(default)]
    pub pool_pnl: Option<f64>,
    #[serde(default)]
    pub pool_inflow: Option<f64>,
    #[serde(default)]
    pub pool_outflow: Option<f64>,
    #[serde(default)]
    pub staking_pnl: Option<f64>,
    #[serde(default)]
    pub staking_inflow: Option<f64>,
    #[serde(default)]
    pub staking_outflow: Option<f64>,
    #[serde(default)]
    pub pool_total_shares: Option<f64>,
    #[serde(default)]
    pub staked_lit: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountPnL {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub pnl: Vec<PnLEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountMetadata {
    #[serde(default)]
    pub account_index: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub can_invite: Option<bool>,
    #[serde(default)]
    pub referral_points_percentage: Option<String>,
    #[serde(default)]
    pub created_at: Option<i64>,
    /// Whether this account may use RFQ.
    #[serde(default)]
    pub can_rfq: Option<bool>,
    /// Markets this account may RFQ on; empty means all.
    #[serde(default)]
    pub can_rfq_market_ids: Vec<String>,
    /// Present on live payloads; absent from older SDK builds.
    #[serde(default)]
    pub agent_enabled: Option<bool>,
    /// Free-form per-account metadata (`{"color": ""}` on a live empty account).
    #[serde(default)]
    pub metadata: Option<JsonObject>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountMetadatas {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub account_metadatas: Vec<AccountMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PriceLevel {
    pub price: String,
    #[serde(alias = "size")]
    pub quantity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrderBook {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default, alias = "market_id")]
    pub market_index: u32,
    #[serde(default)]
    pub market_type: Option<String>,
    #[serde(default)]
    pub asks: Vec<PriceLevel>,
    #[serde(default)]
    pub bids: Vec<PriceLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrderBooks {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub order_books: Vec<OrderBook>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrderBookDepthWithBeginNonce {
    #[serde(default)]
    pub asks: Vec<PriceLevel>,
    #[serde(default)]
    pub bids: Vec<PriceLevel>,
    #[serde(default)]
    pub offset: i64,
    #[serde(default)]
    pub nonce: i64,
    #[serde(default)]
    pub begin_nonce: i64,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrderBookDetails {
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default, alias = "market_id")]
    pub market_index: u32,
    #[serde(default)]
    pub market_type: Option<String>,
    #[serde(default)]
    pub min_base_amount: Option<String>,
    #[serde(default)]
    pub min_quote_amount: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub size_decimals: Option<u8>,
    #[serde(default)]
    pub price_decimals: Option<u8>,
    #[serde(default)]
    pub supported_size_decimals: Option<u8>,
    #[serde(default)]
    pub supported_price_decimals: Option<u8>,
    #[serde(default)]
    pub last_trade_price: Option<f64>,
    /// Initial margin fraction the market starts at, in **1/10_000** of notional:
    /// `leverage = 10_000 / imf`, so `500` is 5% = **20x**, the default leverage.
    /// A *larger* fraction is *less* leverage; this is not a ceiling.
    #[serde(default)]
    pub default_initial_margin_fraction: Option<u32>,
    /// Smallest initial margin fraction the venue accepts, in **1/10_000**:
    /// `leverage = 10_000 / imf`, so `200` = **50x**, the market's maximum
    /// leverage. The *minimum* fraction is what bounds leverage from above.
    #[serde(default)]
    pub min_initial_margin_fraction: Option<u32>,
    /// Maintenance margin fraction, in **1/10_000** (`120` = 1.2%): below this
    /// equity/notional the position can no longer be increased.
    #[serde(default)]
    pub maintenance_margin_fraction: Option<u32>,
    /// Closeout margin fraction, in **1/10_000** (`80` = 0.8%): below this the
    /// position is closed out by the venue.
    #[serde(default)]
    pub closeout_margin_fraction: Option<u32>,
}

/// `leverage = 10_000 / initial_margin_fraction`, for a fraction in 1/10_000.
///
/// The exact inverse of [`crate::tx::UpdateLeverageTx::from_leverage`] (both use
/// [`MARGIN_FRACTION_TICK`](crate::tx::constants::MARGIN_FRACTION_TICK)), written
/// once here so a caller never divides the wrong way round: a **smaller** fraction
/// is **more** leverage, so a market's highest leverage comes from its *minimum*
/// initial margin fraction, never its default.
///
/// `None` means the venue did not report the fraction. `0` has no leverage image
/// (`imf = 10_000` is the 1x end), so it is reported as `None` rather than as an
/// unbounded multiple; the result is clamped to
/// [`MIN_LEVERAGE`](crate::tx::constants::MIN_LEVERAGE)..=[`MAX_LEVERAGE`](crate::tx::constants::MAX_LEVERAGE),
/// the range the encoder can represent.
pub fn leverage_from_imf(imf: Option<u32>) -> Option<u16> {
    let imf = imf? as i64;
    if imf == 0 {
        return None;
    }
    let leverage = crate::tx::constants::MARGIN_FRACTION_TICK / imf;
    Some(leverage.clamp(
        crate::tx::constants::MIN_LEVERAGE as i64,
        crate::tx::constants::MAX_LEVERAGE as i64,
    ) as u16)
}

impl OrderBookDetails {
    /// Leverage this market starts at: `10_000 / default_initial_margin_fraction`
    /// (`500` -> 20x). `None` when the response omits the field.
    pub fn default_leverage(&self) -> Option<u16> {
        leverage_from_imf(self.default_initial_margin_fraction)
    }

    /// Highest leverage this market allows: `10_000 / min_initial_margin_fraction`
    /// (`200` -> 50x). `None` when the response omits the field.
    pub fn max_leverage(&self) -> Option<u16> {
        leverage_from_imf(self.min_initial_margin_fraction)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OrderBookDetailsResponse {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub order_book_details: Vec<OrderBookDetails>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Order {
    #[serde(default)]
    pub order_index: i64,
    #[serde(default)]
    pub client_order_index: Option<u64>,
    #[serde(default)]
    pub order_id: Option<String>,
    #[serde(default)]
    pub client_order_id: Option<String>,
    #[serde(default, alias = "owner_account_index")]
    pub account_index: i64,
    #[serde(default)]
    pub market_index: u32,
    #[serde(default, alias = "initial_base_amount")]
    pub base_amount: String,
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub remaining_base_amount: Option<String>,
    #[serde(default)]
    pub filled_base_amount: Option<String>,
    #[serde(default)]
    pub filled_quote_amount: Option<String>,
    #[serde(default)]
    pub is_ask: bool,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default, alias = "type")]
    pub order_type: Option<String>,
    #[serde(default)]
    pub time_in_force: Option<String>,
    #[serde(default)]
    pub reduce_only: bool,
    #[serde(default)]
    pub trigger_price: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Orders {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub orders: Vec<Order>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Trade {
    #[serde(default)]
    pub trade_id: Option<i64>,
    #[serde(default)]
    pub trade_id_str: Option<String>,
    #[serde(default)]
    pub tx_hash: Option<String>,
    #[serde(default, rename = "type")]
    pub trade_type: Option<String>,
    #[serde(default, alias = "market_id")]
    pub market_index: u32,
    #[serde(default)]
    pub market_symbol: Option<String>,
    #[serde(default)]
    pub market_kind: Option<String>,
    #[serde(default, alias = "ask_id")]
    pub ask_order_id: Option<i64>,
    #[serde(default)]
    pub ask_id_str: Option<String>,
    #[serde(default, alias = "bid_id")]
    pub bid_order_id: Option<i64>,
    #[serde(default)]
    pub bid_id_str: Option<String>,
    #[serde(default)]
    pub ask_client_id: Option<i64>,
    #[serde(default)]
    pub ask_client_id_str: Option<String>,
    #[serde(default)]
    pub bid_client_id: Option<i64>,
    #[serde(default)]
    pub bid_client_id_str: Option<String>,
    #[serde(default)]
    pub ask_account_id: Option<i64>,
    #[serde(default)]
    pub bid_account_id: Option<i64>,
    #[serde(default, alias = "size")]
    pub base_amount: String,
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub usd_amount: Option<String>,
    #[serde(default)]
    pub is_maker_ask: Option<bool>,
    #[serde(default, alias = "timestamp")]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub transaction_time: Option<i64>,
    #[serde(default)]
    pub block_height: Option<i64>,
    #[serde(default)]
    pub taker_position_size_before: Option<String>,
    #[serde(default)]
    pub taker_entry_quote_before: Option<String>,
    #[serde(default)]
    pub taker_initial_margin_fraction_before: Option<i64>,
    #[serde(default)]
    pub taker_fee: Option<i64>,
    #[serde(default)]
    pub maker_fee: Option<i64>,
    #[serde(default)]
    pub maker_position_size_before: Option<String>,
    #[serde(default)]
    pub maker_entry_quote_before: Option<String>,
    #[serde(default)]
    pub maker_initial_margin_fraction_before: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Trades {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub trades: Vec<Trade>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DepositHistoryItem {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub asset_id: Option<u16>,
    #[serde(default, alias = "amount")]
    pub usdc_amount: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, alias = "timestamp")]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub l1_tx_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WithdrawHistoryItem {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub asset_id: Option<u16>,
    #[serde(default, alias = "amount")]
    pub usdc_amount: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, alias = "timestamp")]
    pub created_at: Option<i64>,
    #[serde(default, alias = "l1_tx_hash")]
    pub tx_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TransferHistoryItem {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub asset_id: Option<u16>,
    #[serde(default, alias = "amount")]
    pub usdc_amount: String,
    #[serde(default)]
    pub fee: Option<String>,
    #[serde(default, alias = "timestamp")]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub tx_hash: Option<String>,
    #[serde(default)]
    pub from_account_index: Option<i64>,
    #[serde(default)]
    pub to_account_index: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EnrichedTx {
    #[serde(default, alias = "hash")]
    pub tx_hash: String,
    #[serde(default, alias = "type")]
    pub tx_type: u32,
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default)]
    pub status: Option<i64>,
    #[serde(default, alias = "queued_at")]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub info: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Candle {
    pub timestamp: i64,
    pub open: String,
    pub open_raw: Option<String>,
    pub high: String,
    pub high_raw: Option<String>,
    pub low: String,
    pub low_raw: Option<String>,
    pub close: String,
    pub close_raw: Option<String>,
    pub volume: String,
    pub volume_raw: Option<String>,
    pub last_trade_id: Option<i64>,
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FundingEntry {
    #[serde(default)]
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub rate: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FundingRate {
    #[serde(default, alias = "market_id")]
    pub market_index: u32,
    #[serde(default)]
    pub exchange: Option<String>,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExchangeStats {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub order_book_stats: Vec<serde_json::Value>,
    #[serde(default)]
    pub daily_usd_volume: Option<f64>,
    #[serde(default)]
    pub daily_trades_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsConnected {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsOrderBookUpdate {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub market_id: i64,
    #[serde(default)]
    pub order_book: OrderBookDepthWithBeginNonce,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountMessage {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub account_id: i64,
    #[serde(default)]
    pub available_balance: Option<String>,
    #[serde(default)]
    pub account_trading_mode: Option<u8>,
    #[serde(default)]
    pub account: Option<serde_json::Value>,
    #[serde(default)]
    pub positions: Option<serde_json::Value>,
    /// Binary-options positions keyed by market ID on the account-all channel.
    #[serde(default)]
    pub bo_positions: Option<BTreeMap<String, BoPosition>>,
    #[serde(default)]
    pub orders: Option<serde_json::Value>,
    #[serde(default)]
    pub open_orders: Option<serde_json::Value>,
    #[serde(default)]
    pub assets: Option<serde_json::Value>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountAssets {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub assets: BTreeMap<String, AccountAsset>,
    #[serde(default)]
    pub account_id: i64,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WsAccountAllOrders {
    #[serde(rename = "type")]
    pub msg_type: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub account: i64,
    #[serde(default)]
    pub nonce: i64,
    #[serde(default)]
    pub orders: BTreeMap<String, Vec<Order>>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PartnerStats {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub total_fees_earned: Option<String>,
    #[serde(default)]
    pub total_taker_fees_earned: Option<String>,
    #[serde(default)]
    pub total_maker_fees_earned: Option<String>,
    #[serde(default)]
    pub total_volume: Option<String>,
    #[serde(default)]
    pub total_taker_volume: Option<String>,
    #[serde(default)]
    pub total_maker_volume: Option<String>,
    #[serde(default)]
    pub total_trades: Option<i64>,
    #[serde(default)]
    pub total_taker_trades: Option<i64>,
    #[serde(default)]
    pub total_maker_trades: Option<i64>,
    #[serde(default)]
    pub unique_clients: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Asset {
    #[serde(default, alias = "asset_id")]
    pub asset_index: u32,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub decimals: Option<u8>,
    #[serde(default)]
    pub l1_address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AssetDetails {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub asset_details: Vec<Asset>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PublicPoolMetadata {
    #[serde(default)]
    pub account_index: i64,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub master_account_index: Option<i64>,
    #[serde(default)]
    pub account_type: Option<u8>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub l1_address: Option<String>,
    #[serde(default)]
    pub operator_fee: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PublicPoolsMetadataResponse {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default, alias = "public_pools_metadata")]
    pub items: Vec<PublicPoolMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ResultCode {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub success: Option<bool>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TxHashResponse {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, alias = "hash", alias = "tx_hash")]
    pub tx_hash: Option<String>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct L1Metadata {
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default)]
    pub l1_address: Option<String>,
    #[serde(default, alias = "chain_id", alias = "l1_chain_id")]
    pub chain_id: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LeaseOption {
    #[serde(default)]
    pub duration_days: Option<u32>,
    #[serde(default)]
    pub apr: Option<serde_json::Value>,
    #[serde(default)]
    pub amount: Option<serde_json::Value>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LeaseOptionsResponse {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default, alias = "lease_options", alias = "leaseOptions")]
    pub lease_options: Vec<LeaseOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LeaseInfo {
    #[serde(default, alias = "lease_id")]
    pub lease_id: Option<i64>,
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub duration_days: Option<u32>,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LiquidationInfo {
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default, alias = "market_id")]
    pub market_index: Option<u32>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub price: Option<serde_json::Value>,
    #[serde(default)]
    pub amount: Option<serde_json::Value>,
    #[serde(default, alias = "timestamp")]
    pub created_at: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PositionFundingInfo {
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default, alias = "market_id")]
    pub market_index: Option<u32>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub amount: Option<serde_json::Value>,
    #[serde(default)]
    pub funding_rate: Option<serde_json::Value>,
    #[serde(default, alias = "timestamp")]
    pub created_at: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApiTokenInfo {
    #[serde(default)]
    pub id: Option<serde_json::Value>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub account_index: Option<i64>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub scopes: Option<serde_json::Value>,
    #[serde(default)]
    pub expiry: Option<i64>,
    #[serde(default)]
    pub sub_account_access: Option<bool>,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(flatten)]
    pub extra: JsonObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApiTokensResponse {
    #[serde(default)]
    pub code: Option<i32>,
    #[serde(default, alias = "tokens", alias = "api_tokens")]
    pub tokens: Vec<ApiTokenInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsOrderUpdate {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub order: Option<Order>,
    pub account_index: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsMarketData {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub market_index: Option<u32>,
    pub best_ask: Option<String>,
    pub best_bid: Option<String>,
    pub last_price: Option<String>,
    pub volume_24h: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsPositionUpdate {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub position: Option<AccountPosition>,
    pub account_index: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsTradeNotification {
    #[serde(rename = "type")]
    pub msg_type: String,
    pub trade: Option<Trade>,
}
