use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    // `/accountTxs` is auth-gated: without a token the venue answers 403 and the
    // SDK now raises that instead of returning an empty page.
    let auth = client.create_auth_token(600)?;
    let page = client
        .get_account_transactions(account_index, 20, None, None, Some(&auth))
        .await?;

    for tx in page.items {
        println!(
            "type={} hash={} info={}",
            tx.tx_type,
            tx.tx_hash,
            tx.info.unwrap_or_default()
        );
    }

    Ok(())
}
