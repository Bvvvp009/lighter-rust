//! L1 (Ethereum) signature bodies — a Rust port of the `Template*` constants
//! and `GetL1SignatureBody` methods in `lighter-go/types/txtypes/*.go`.
//!
//! Some Lighter transactions (`ChangePubKey`, `Transfer`, `ApproveIntegrator`)
//! additionally require an L1 signature from the user's Ethereum wallet over a
//! human-readable message. The sequencer recovers the L1 address from that
//! signature and checks it matches the account. This module builds the exact
//! byte-for-byte message string the wallet must sign, so signatures are
//! interchangeable with the Go SDK.
//!
//! The L1 body is **not** part of the L2 Poseidon hash — it is signed
//! out-of-band (e.g. with `ethers`/`web3`) and attached as `L1Sig` before
//! submission.

/// `0x`-prefixed, 16-char zero-padded hex of a `u64` (Go `getHex10FromUint64`).
pub fn hex10(value: u64) -> String {
    format!("0x{value:016x}")
}

/// Trait for transactions that need an L1 wallet signature.
pub trait L1SignatureBody {
    /// The exact message string the L1 wallet must sign.
    fn l1_signature_body(&self, chain_id: u32) -> String;
}

/// `Register Lighter Account` body (Go `TemplateChangePubKey`).
pub fn change_pub_key_body(
    pub_key: &[u8],
    nonce: i64,
    account_index: i64,
    api_key_index: u8,
) -> String {
    format!(
        "Register Lighter Account\n\npubkey: 0x{}\nnonce: {}\naccount index: {}\napi key index: {}\nOnly sign this message for a trusted client!",
        hex::encode(pub_key),
        hex10(nonce as u64),
        hex10(account_index as u64),
        hex10(api_key_index as u64),
    )
}

/// `Transfer` body (Go `TemplateTransfer`).
pub fn transfer_body(
    nonce: i64,
    from_account_index: i64,
    from_route_type: u8,
    api_key_index: u8,
    to_account_index: i64,
    to_route_type: u8,
    asset_index: i16,
    amount: i64,
    usdc_fee: i64,
    chain_id: u32,
    memo: &[u8; 32],
) -> String {
    format!(
        "Transfer\n\nnonce: {}\nfrom: {} (route {})\napi key: {}\nto: {} (route {})\nasset: {}\namount: {}\nfee: {}\nchainId: {}\nmemo: {}\nOnly sign this message for a trusted client!",
        hex10(nonce as u64),
        hex10(from_account_index as u64),
        hex10(from_route_type as u64),
        hex10(api_key_index as u64),
        hex10(to_account_index as u64),
        hex10(to_route_type as u64),
        hex10(asset_index as u64),
        hex10(amount as u64),
        hex10(usdc_fee as u64),
        hex10(chain_id as u64),
        hex::encode(memo),
    )
}

/// `Approve Integrator` body (Go `TemplateL2ApproveIntegrator`).
pub fn approve_integrator_body(
    nonce: i64,
    account_index: i64,
    api_key_index: u8,
    integrator_account_index: i64,
    max_perps_taker_fee: u32,
    max_perps_maker_fee: u32,
    max_spot_taker_fee: u32,
    max_spot_maker_fee: u32,
    approval_expiry: i64,
    chain_id: u32,
) -> String {
    format!(
        "Approve Integrator\n\nnonce: {}\naccount index: {}\napi key index: {}\nintegrator account index: {}\nmax perps taker fee: {}\nmax perps maker fee: {}\nmax spot taker fee: {}\nmax spot maker fee: {}\napproval expiry: {}\nchainId: {}\nOnly sign this message for a trusted client!",
        hex10(nonce as u64),
        hex10(account_index as u64),
        hex10(api_key_index as u64),
        hex10(integrator_account_index as u64),
        hex10(max_perps_taker_fee as u64),
        hex10(max_perps_maker_fee as u64),
        hex10(max_spot_taker_fee as u64),
        hex10(max_spot_maker_fee as u64),
        hex10(approval_expiry as u64),
        hex10(chain_id as u64),
    )
}

/// `Register Lighter Account` body for an **ECDSA** key registration
/// (Go `TemplateChangeECDSAPubKey`).
///
/// Differs from the Schnorr body in two ways that matter: it carries an
/// `expired at` and a `chainId` line, and it has **no** "Only sign this message
/// for a trusted client!" suffix. Both differences are wire-visible, so this is
/// a separate function rather than a flag on [`change_pub_key_body`].
pub fn change_ecdsa_pub_key_body(
    pub_key: &[u8],
    nonce: i64,
    account_index: i64,
    api_key_index: u8,
    expired_at: i64,
    chain_id: u32,
) -> String {
    format!(
        "Register Lighter Account\n\npubkey: 0x{}\nnonce: {}\naccount index: {}\napi key index: {}\nexpired at: {}\nchainId: {}",
        hex::encode(pub_key),
        hex10(nonce as u64),
        hex10(account_index as u64),
        hex10(api_key_index as u64),
        hex10(expired_at as u64),
        hex10(chain_id as u64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex10_matches_go_gethex10fromuint64() {
        // Go: EncodeUint64(0) => "0x0", padded to 16 => "0x0000000000000000"
        assert_eq!(hex10(0), "0x0000000000000000");
        assert_eq!(hex10(1), "0x0000000000000001");
        assert_eq!(hex10(0x1234abcd), "0x000000001234abcd");
        assert_eq!(hex10(u64::MAX), "0xffffffffffffffff");
    }

    #[test]
    fn change_pub_key_body_shape() {
        let pk = [0xaau8; 40];
        let body = change_pub_key_body(&pk, 5, 7, 1);
        assert!(body.starts_with("Register Lighter Account\n\npubkey: 0x"));
        assert!(body.contains("nonce: 0x0000000000000005"));
        assert!(body.contains("account index: 0x0000000000000007"));
        assert!(body.contains("api key index: 0x0000000000000001"));
        assert!(body.ends_with("Only sign this message for a trusted client!"));
    }

    #[test]
    fn transfer_body_includes_memo_and_chain() {
        let memo = [0x11u8; 32];
        let body = transfer_body(1, 2, 0, 3, 4, 1, 3, 1000, 0, 304, &memo);
        assert!(body.starts_with("Transfer\n\nnonce: "));
        assert!(body.contains("from: 0x0000000000000002 (route 0x0000000000000000)"));
        assert!(body.contains("to: 0x0000000000000004 (route 0x0000000000000001)"));
        assert!(body.contains("asset: 0x0000000000000003"));
        assert!(body.contains("amount: 0x00000000000003e8"));
        assert!(body.contains("chainId: 0x0000000000000130"));
        assert!(body.contains(&format!("memo: {}", hex::encode(memo))));
    }

    #[test]
    fn approve_integrator_body_shape() {
        let body = approve_integrator_body(9, 1, 2, 99, 10, 20, 30, 40, 1_900_000_000_000, 304);
        assert!(body.starts_with("Approve Integrator\n\nnonce: "));
        assert!(body.contains("integrator account index: 0x0000000000000063"));
        assert!(body.contains("max perps taker fee: 0x000000000000000a"));
        assert!(body.contains("chainId: 0x0000000000000130"));
        assert!(body.ends_with("Only sign this message for a trusted client!"));
    }
}
