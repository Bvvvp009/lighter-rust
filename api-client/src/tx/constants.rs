//! Protocol constants — a Rust port of `lighter-go/types/txtypes/constants.go`.
//!
//! These are the canonical transaction-type codes, order/market enum values,
//! and range limits used by the Lighter sequencer. Keeping them in one place
//! lets the per-tx [`crate::tx::TxInfo`] implementations and
//! [`crate::tx::validation`] share a single source of truth, exactly as the
//! Go SDK does in `constants.go`.

// ─────────────────────────────────────────────────────────────────────────
// Transaction types (keep in sync with the sequencer)
// ─────────────────────────────────────────────────────────────────────────

pub const TX_TYPE_L2_CHANGE_PUB_KEY: u8 = 8;
/// secp256k1 (ECDSA) API-key registration. Key length discriminates this from
/// the Schnorr variant: 33-byte compressed SEC1 here, 40-byte Fp5 there.
pub const TX_TYPE_L2_CHANGE_ECDSA_PUB_KEY: u8 = 54;
pub const TX_TYPE_L2_CREATE_SUB_ACCOUNT: u8 = 9;
pub const TX_TYPE_L2_CREATE_PUBLIC_POOL: u8 = 10;
pub const TX_TYPE_L2_UPDATE_PUBLIC_POOL: u8 = 11;
pub const TX_TYPE_L2_TRANSFER: u8 = 12;
pub const TX_TYPE_L2_WITHDRAW: u8 = 13;
pub const TX_TYPE_L2_CREATE_ORDER: u8 = 14;
pub const TX_TYPE_L2_CANCEL_ORDER: u8 = 15;
pub const TX_TYPE_L2_CANCEL_ALL_ORDERS: u8 = 16;
pub const TX_TYPE_L2_MODIFY_ORDER: u8 = 17;
pub const TX_TYPE_L2_MINT_SHARES: u8 = 18;
pub const TX_TYPE_L2_BURN_SHARES: u8 = 19;
pub const TX_TYPE_L2_UPDATE_LEVERAGE: u8 = 20;
pub const TX_TYPE_L2_CREATE_GROUPED_ORDERS: u8 = 28;
pub const TX_TYPE_L2_UPDATE_MARGIN: u8 = 29;
pub const TX_TYPE_L2_UPDATE_ACCOUNT_CONFIG: u8 = 41;
pub const TX_TYPE_L2_UPDATE_ACCOUNT_ASSET_CONFIG: u8 = 42;
pub const TX_TYPE_L2_STAKE_ASSETS: u8 = 35;
pub const TX_TYPE_L2_UNSTAKE_ASSETS: u8 = 36;
pub const TX_TYPE_L2_APPROVE_INTEGRATOR: u8 = 45;

// ─────────────────────────────────────────────────────────────────────────
// Chain identifiers
// ─────────────────────────────────────────────────────────────────────────

/// Lighter mainnet chain id. Pass this to [`crate::LighterClient::new`].
pub const CHAIN_ID_MAINNET: u32 = 304;
/// Lighter testnet chain id.
pub const CHAIN_ID_TESTNET: u32 = 300;

// ─────────────────────────────────────────────────────────────────────────
// Order types
// ─────────────────────────────────────────────────────────────────────────

pub const ORDER_TYPE_LIMIT: u8 = 0;
pub const ORDER_TYPE_MARKET: u8 = 1;
pub const ORDER_TYPE_STOP_LOSS: u8 = 2;
pub const ORDER_TYPE_STOP_LOSS_LIMIT: u8 = 3;
pub const ORDER_TYPE_TAKE_PROFIT: u8 = 4;
pub const ORDER_TYPE_TAKE_PROFIT_LIMIT: u8 = 5;
pub const ORDER_TYPE_TWAP: u8 = 6;
pub const API_MAX_ORDER_TYPE: u8 = ORDER_TYPE_TWAP;

// ─────────────────────────────────────────────────────────────────────────
// Order time-in-force
// ─────────────────────────────────────────────────────────────────────────

pub const TIME_IN_FORCE_IMMEDIATE_OR_CANCEL: u8 = 0;
pub const TIME_IN_FORCE_GOOD_TILL_TIME: u8 = 1;
pub const TIME_IN_FORCE_POST_ONLY: u8 = 2;

// ─────────────────────────────────────────────────────────────────────────
// Grouping types (for `CreateGroupedOrders`)
// ─────────────────────────────────────────────────────────────────────────

pub const GROUPING_TYPE_NONE: u8 = 0;
pub const GROUPING_TYPE_ONE_TRIGGERS_THE_OTHER: u8 = 1;
pub const GROUPING_TYPE_ONE_CANCELS_THE_OTHER: u8 = 2;
pub const GROUPING_TYPE_ONE_TRIGGERS_A_ONE_CANCELS_THE_OTHER: u8 = 3;

// ─────────────────────────────────────────────────────────────────────────
// Cancel-all time-in-force
// ─────────────────────────────────────────────────────────────────────────

pub const CANCEL_ALL_IMMEDIATE: u8 = 0;
pub const CANCEL_ALL_SCHEDULED: u8 = 1;
pub const CANCEL_ALL_ABORT_SCHEDULED: u8 = 2;

// ─────────────────────────────────────────────────────────────────────────
// Margin / route / direction enums
// ─────────────────────────────────────────────────────────────────────────

pub const MARGIN_MODE_CROSS: u8 = 0;
pub const MARGIN_MODE_ISOLATED: u8 = 1;

pub const ASSET_ROUTE_TYPE_PERPS: u8 = 0;
pub const ASSET_ROUTE_TYPE_SPOT: u8 = 1;

pub const MARGIN_DIRECTION_REMOVE: u8 = 0;
pub const MARGIN_DIRECTION_ADD: u8 = 1;

pub const ACCOUNT_ASSET_MARGIN_DISABLED: u8 = 0;
pub const ACCOUNT_ASSET_MARGIN_ENABLED: u8 = 1;

pub const ACCOUNT_TRADING_MODE_CLASSIC: u8 = 0;
pub const ACCOUNT_TRADING_MODE_UTA: u8 = 1;

// ─────────────────────────────────────────────────────────────────────────
// Self-trade enums (L2TxAttributes)
// ─────────────────────────────────────────────────────────────────────────

pub const SELF_TRADE_BEHAVIOR_EXPIRE_MAKER: u8 = 0;
pub const SELF_TRADE_BEHAVIOR_EXPIRE_TAKER: u8 = 1;
pub const SELF_TRADE_BEHAVIOR_CANCEL_BOTH: u8 = 2;
pub const SELF_TRADE_BEHAVIOR_REDUCE: u8 = 3;

pub const SELF_TRADE_EQUALITY_ACCOUNT_INDEX: u8 = 0;
pub const SELF_TRADE_EQUALITY_MASTER_ACCOUNT_INDEX: u8 = 1;

// ─────────────────────────────────────────────────────────────────────────
// Asset indices
// ─────────────────────────────────────────────────────────────────────────

pub const NATIVE_ASSET_INDEX: i16 = 1;
pub const USDC_ASSET_INDEX: i16 = 3;

// ─────────────────────────────────────────────────────────────────────────
// Range limits (ported from Go `constants.go`)
// ─────────────────────────────────────────────────────────────────────────

pub const MIN_ACCOUNT_INDEX: i64 = -1;
pub const MAX_ACCOUNT_INDEX: i64 = (1i64 << 48) - 2; // 281474976710654
pub const MAX_MASTER_ACCOUNT_INDEX: i64 = (1i64 << 47) - 1; // 140737488355327
pub const MIN_SUB_ACCOUNT_INDEX: i64 = 1i64 << 47; // 140737488355328

pub const MIN_API_KEY_INDEX: u8 = 0;
pub const MAX_API_KEY_INDEX: u8 = 254; // (1 << 8) - 2
pub const NIL_API_KEY_INDEX: u8 = MAX_API_KEY_INDEX + 1; // 255

pub const MIN_MARKET_INDEX: i16 = 0;
pub const MIN_PERPS_MARKET_INDEX: i16 = 0;
pub const MAX_PERPS_MARKET_INDEX: i16 = 254; // (1 << 8) - 2
pub const NIL_MARKET_INDEX: i16 = 255;
pub const MIN_SPOT_MARKET_INDEX: i16 = 2048; // (1 << 11)
pub const MAX_SPOT_MARKET_INDEX: i16 = 4094; // (1 << 12) - 2

pub const MIN_ASSET_INDEX: i16 = 1;
pub const MAX_ASSET_INDEX: i16 = (1 << 6) - 2; // 62
pub const NIL_ASSET_INDEX: i16 = 0;

pub const MIN_NONCE: i64 = 0;

pub const NIL_CLIENT_ORDER_INDEX: i64 = 0;
pub const MIN_CLIENT_ORDER_INDEX: i64 = 1;
pub const MAX_CLIENT_ORDER_INDEX: i64 = (1i64 << 48) - 1;

pub const MIN_ORDER_INDEX: i64 = MAX_CLIENT_ORDER_INDEX + 1;
pub const MAX_ORDER_INDEX: i64 = (1i64 << 60) - 1;

pub const MIN_ORDER_BASE_AMOUNT: i64 = 1;
pub const MAX_ORDER_BASE_AMOUNT: i64 = (1i64 << 48) - 1;
pub const NIL_ORDER_BASE_AMOUNT: i64 = 0;

pub const NIL_ORDER_PRICE: u32 = 0;
pub const MIN_ORDER_PRICE: u32 = 1;
pub const MAX_ORDER_PRICE: u32 = u32::MAX;

pub const NIL_ORDER_EXPIRY: i64 = 0;
pub const MIN_ORDER_EXPIRY: i64 = 1;
pub const MAX_ORDER_EXPIRY: i64 = i64::MAX;

pub const MIN_ORDER_EXPIRY_PERIOD: i64 = 1000 * 60 * 5; // 5 minutes
pub const MAX_ORDER_EXPIRY_PERIOD: i64 = 1000 * 60 * 60 * 24 * 30; // 30 days

pub const NIL_ORDER_TRIGGER_PRICE: u32 = 0;
pub const MIN_ORDER_TRIGGER_PRICE: u32 = 1;
pub const MAX_ORDER_TRIGGER_PRICE: u32 = u32::MAX;

pub const MAX_GROUPED_ORDER_COUNT: usize = 3;

pub const MAX_TIMESTAMP: i64 = (1i64 << 48) - 1;

pub const ONE_USDC: i64 = 1_000_000;
pub const FEE_TICK: i64 = 1_000_000;
pub const MARGIN_FRACTION_TICK: i64 = 10_000;
pub const SHARE_TICK: i64 = 10_000;

/// Leverage multiples that survive the integer conversion to an initial margin
/// fraction (`imf = MARGIN_FRACTION_TICK / leverage`).
///
/// These are *representation* bounds, not the venue's leverage cap: 1x maps to
/// `imf = 10_000` and `MAX_LEVERAGE` maps to `imf = 1`. Outside the range the
/// integer division would truncate to `imf = 0`, i.e. a transaction with no
/// margin requirement at all. The real maximum leverage is **per market** (50x
/// observed live on BTC) and is not known to the SDK, so it is not asserted here.
pub const MIN_LEVERAGE: u16 = 1;
pub const MAX_LEVERAGE: u16 = MARGIN_FRACTION_TICK as u16;

pub const MAX_TRANSFER_AMOUNT: i64 = (1i64 << 60) - 1;
pub const MIN_TRANSFER_AMOUNT: i64 = 1;

pub const MIN_WITHDRAWAL_AMOUNT: u64 = 1;
pub const MAX_WITHDRAWAL_AMOUNT: u64 = (1u64 << 60) - 1;

pub const MAX_EXCHANGE_USDC: i64 = (1i64 << 60) - 1;

pub const MAX_BURNT_SHARE_USDC_VALUE: i64 = (1i64 << 60) - 1;

pub const MIN_POOL_SHARES_TO_MINT_OR_BURN: i64 = 1;
pub const MAX_POOL_SHARES_TO_MINT_OR_BURN: i64 = (1i64 << 60) - 1;

pub const MIN_INITIAL_TOTAL_SHARES: i64 = 1_000 * (ONE_USDC / 1_000); // 1,000 USDC worth
pub const MAX_INITIAL_TOTAL_SHARES: i64 = 1_000_000_000 * (ONE_USDC / 1_000);
pub const MAX_POOL_SHARES: i64 = (1i64 << 60) - 1;
pub const MAX_POOL_ENTRY_USDC: i64 = (1i64 << 56) - 1;

pub const MIN_STAKING_SHARES_TO_MINT_OR_BURN: i64 = 1;
pub const MAX_STAKING_SHARES_TO_MINT_OR_BURN: i64 = (1i64 << 60) - 1;

pub const NB_ATTRIBUTES_PER_TX: usize = 4;

/// Default L2 transaction expiry: 10 minutes minus 1 second (milliseconds).
/// Matches `lighter-go` `DefaultExpireTime`.
pub const DEFAULT_EXPIRE_TIME_MS: i64 = 10 * 60 * 1000 - 1000; // 599_000
