//! Offline transaction signing — sign a tx without sending it.
//!
//! Demonstrates the `SignerClient` signing surface: build a `CreateOrderTx`,
//! sign it with an explicit nonce (no network), and print the JSON payload
//! ready to submit via any transport (e.g. a different machine, a relay, or a
//! hardware-wallet-bound flow). Also shows the L1 signature body for txs that
//! require an L1 wallet signature.
//!
//! ```bash
//! cargo run -p api-client --example sign_offline
//! ```

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::{ApproveIntegratorTx, CreateOrderTx};
use api_client::SignerClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let private_key = std::env::var("API_PRIVATE_KEY")?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let signer = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;

    // 1) Sign a create-order tx offline with an explicit nonce.
    //
    // Good-till-time orders need a non-zero `order_expiry` (0 is only valid for
    // immediate-or-cancel), so give it an hour: the printed payload is then
    // directly submittable.
    let order_expiry = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64
        + 3_600_000;
    let mut order = CreateOrderTx::new(
        0,
        1,
        10,
        100,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        order_expiry,
    );
    let signed = signer.sign_tx(&mut order, 42)?;
    println!("signed create_order JSON:\n{signed}");

    // 2) For txs that need an L1 wallet signature (ChangePubKey, Transfer,
    //    ApproveIntegrator), build the body the wallet must sign:
    let approve = ApproveIntegratorTx::new(42, 10, 20, 30, 40, 1_900_000_000_000);
    println!(
        "\napprove_integrator L1 body:\n{}",
        signer.l1_signature_body(&approve)
    );

    Ok(())
}
