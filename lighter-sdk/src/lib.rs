#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

/// Re-export the underlying crates so advanced users can reach the full
/// primitive surface when needed. The recommended, stable public API is the
/// [`prelude`] and the re-exported transaction structs below — prefer those
/// over reaching into the sub-crates directly.
pub use api_client;
pub use goldilocks_crypto;
pub use poseidon_hash;
pub use signer;

// ─────────────────────────────────────────────────────────────────────────
// Curated public surface (the stable, supported API)
// ─────────────────────────────────────────────────────────────────────────

pub use api_client::{
    // Clients + error
    ApiError,
    // Transaction request structs (build these, then call `client.send_tx`)
    ApproveIntegratorTx,
    BurnSharesTx,
    CancelAllOrdersTx,
    CancelOrderTx,
    ChangeEcdsaPubKeyTx,
    ChangePubKeyTx,
    CombinedClient,
    CreateGroupedOrdersTx,
    CreateOrderTx,
    CreatePublicPoolTx,
    CreateSubAccountTx,
    GroupedOrder,
    // Signing layer
    L1SignatureBody,
    L2TxAttributes,
    L2TxAttributesBuilder,
    LighterClient,
    // WebSocket order submission + batched trading
    LighterWsTransaction,
    MintSharesTx,
    ModifyOrderTx,
    NonceAllocator,
    // WebSocket resilience
    ReconnectPolicy,
    Result,
    // The bot-facing entry point. `lighter-sdk` used to omit this, which left the
    // one type a market maker actually needs unreachable from the umbrella crate.
    Session,
    SessionConfig,
    SignerClient,
    StakeAssetsTx,
    SubmitAck,
    SubmitError,
    TokenSource,
    TransferTx,
    TxCommon,
    TxInfo,
    UnstakeAssetsTx,
    UpdateAccountAssetConfigTx,
    UpdateAccountConfigTx,
    UpdateLeverageTx,
    UpdateMarginTx,
    UpdatePublicPoolTx,
    WebSocketClient,
    WithdrawTx,
    WsOrderClient,
    WsOrderError,
    WsOrderPolicy,
    WsOrderSettings,
    WsTradeClient,
    WsTradeError,
};

/// Protocol constants (tx-type codes, chain ids, order/margin/limit enums).
pub mod constants {
    pub use api_client::tx::constants::*;
}

/// WebSocket message types.
///
/// The channel payloads are re-exported alongside the envelope because a caller
/// that matches on `WsMessage::Candle`/`MarketStats` needs their structs to read
/// the fields; see `docs/WS_CHANNELS.md` for the channel list and grammar.
pub mod websocket {
    pub use api_client::websocket::{
        is_candle_resolution, WsCandleUpdate, WsHeight, WsMarketCandle, WsMarketStats,
        WsMarketStatsInner, WsMessage,
    };
}

/// Cryptographic primitives for advanced/custom flows (verification, custom
/// signing, L1 signature recovery). Re-exports the stable surface of
/// `goldilocks-crypto` and `poseidon-hash`.
pub mod crypto {
    #[allow(deprecated)]
    pub use goldilocks_crypto::batch_verify;
    pub use goldilocks_crypto::{
        sign, sign_hashed_message, sign_with_nonce, validate_public_key, verify_all,
        verify_signature, KeyPair, Point, ScalarField, Signature,
    };
    pub use poseidon_hash::{
        hash_n_to_one, hash_no_pad, hash_to_quintic_extension, Fp5Element, Goldilocks,
    };
}

/// Offline / key-management signing surface.
pub mod signing {
    pub use signer::{physical_cores, recommended_threads, KeyManager, SignerError, SigningPool};
}

/// Convenience prelude — import with `use lighter_sdk::prelude::*;`.
///
/// Covers everything needed for the common read + sign + send workflows:
/// the clients, the error type, the `TxInfo` trait, the `L2TxAttributes`
/// builder, every transaction request struct, and the chain-id constants.
pub mod prelude {
    pub use crate::crypto::{verify_all, verify_signature};
    pub use crate::websocket::WsMessage;
    pub use crate::{
        constants::*, // CHAIN_ID_MAINNET/TESTNET, tx-type codes, order enums, limits
        // Key management
        signing::KeyManager,
        signing::SigningPool,
        // Clients + error
        ApiError,
        // Transaction request structs
        ApproveIntegratorTx,
        BurnSharesTx,
        CancelAllOrdersTx,
        CancelOrderTx,
        ChangePubKeyTx,
        CombinedClient,
        CreateGroupedOrdersTx,
        CreateOrderTx,
        CreatePublicPoolTx,
        CreateSubAccountTx,
        GroupedOrder,
        // Signing layer
        L1SignatureBody,
        L2TxAttributes,
        L2TxAttributesBuilder,
        LighterClient,
        // WebSocket order submission + batched trading
        LighterWsTransaction,
        MintSharesTx,
        ModifyOrderTx,
        // WebSocket resilience
        ReconnectPolicy,
        Result,
        // Bot-facing session: warm connect, one nonce allocator, tri-state submit errors
        Session,
        SessionConfig,
        SignerClient,
        StakeAssetsTx,
        SubmitAck,
        SubmitError,
        TokenSource,
        TransferTx,
        TxCommon,
        TxInfo,
        UnstakeAssetsTx,
        UpdateAccountAssetConfigTx,
        UpdateAccountConfigTx,
        UpdateLeverageTx,
        UpdateMarginTx,
        UpdatePublicPoolTx,
        WebSocketClient,
        WithdrawTx,
        WsOrderClient,
        WsOrderError,
        WsOrderPolicy,
        WsOrderSettings,
        WsTradeClient,
        WsTradeError,
    };
}

/// Crate version string (from `Cargo.toml`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reexports_core_types() {
        let _ = std::any::type_name::<LighterClient>();
        let _ = std::any::type_name::<signing::KeyManager>();
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn prelude_compiles() {
        use prelude::*;
        let _ = std::any::type_name::<LighterClient>();
        let _ = std::any::type_name::<SignerClient>();
        let _ = std::any::type_name::<CombinedClient>();
        let _ = std::any::type_name::<WebSocketClient>();
        let _ = std::any::type_name::<ApiError>();
        let _ = std::any::type_name::<WsMessage>();
        let _ = std::any::type_name::<WsOrderClient>();
        let _ = std::any::type_name::<WsOrderError>();
        let _ = std::any::type_name::<WsTradeClient>();
        let _ = std::any::type_name::<WsTradeError>();
        let _ = std::any::type_name::<LighterWsTransaction>();
        let _ = std::any::type_name::<CreateOrderTx>();
        let _: u32 = CHAIN_ID_MAINNET;
        let _: u32 = CHAIN_ID_TESTNET;
    }
}
