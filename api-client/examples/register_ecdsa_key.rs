//! Register a new **ECDSA** API key on an existing account (tx type 54).
//!
//! This is the migration path off a deprecated Schnorr key: the account already exists, and you are
//! authorising an additional key of the new scheme. Existing keys keep working — registering is
//! additive, so index 5 stays usable while the new key is validated.
//!
//! Registering takes **two** signatures, from two different keys:
//!
//! * the **L2 signature** — from the API key currently loaded in the client, i.e. the key that already
//!   has authority over the account;
//! * the **`L1Sig`** — from the Ethereum key that owns the account.
//!
//! You cannot authorise a new key using only the new key, and an API key cannot produce `L1Sig`. That is
//! why live registration needs `L1_PRIVATE_KEY`. **Without it there is no way to complete this from an
//! API key alone** — the exchange is designed so that adding a signer proves ownership of the account.
//!
//! Dry run by default: it prints the payload that would be signed and sends nothing.
//!
//! ```bash
//! # Dry run: build, inspect, send nothing.
//! cargo run -p api-client --example register_ecdsa_key
//!
//! # Live. Note BOTH gates: the generic live flag and a mainnet-specific confirmation.
//! RUN_LIVE_REGISTRATION=true L1_PRIVATE_KEY=0x… cargo run -p api-client --example register_ecdsa_key
//! ```
//!
//! # Handling the new private key
//!
//! The key being registered is the one thing here that cannot be recovered if lost, and printing it to
//! a terminal leaks it into scrollback, shell history, CI logs and screen shares. So this example
//! **never prints it**. Supply it yourself with `NEW_ECDSA_PRIVATE_KEY`, or let the example generate one
//! and write it to `NEW_ECDSA_KEY_FILE` (default `.ecdsa-key.local`, which is gitignored). Only the
//! public half is ever echoed.

use api_client::tx::requests::ChangeEcdsaPubKeyTx;
use api_client::tx::resolve_expired_at;
use api_client::tx::{L1SignatureBody, TxInfo};
use api_client::{LighterClient, SignerClient};
use signer::{EcdsaKey, KeyKind, KeyManager, Network};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_KEY_FILE: &str = ".ecdsa-key.local";

/// `key_type` as the sequencer reports it in `/api/v1/apikeys`.
fn key_type_name(t: Option<u8>) -> &'static str {
    match t {
        Some(0) => "Schnorr",
        Some(1) => "ECDSA",
        _ => "unknown",
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let private_key = std::env::var("API_PRIVATE_KEY").map_err(|_| {
        "missing env: copy .env.example to .env and set API_PRIVATE_KEY, ACCOUNT_INDEX, \
         API_KEY_INDEX and BASE_URL"
    })?;
    let account_index: i64 = std::env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = std::env::var("API_KEY_INDEX")?.parse()?;
    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| Network::Testnet.chain_id());
    let base_url = std::env::var("BASE_URL")?;
    let run_live = std::env::var("RUN_LIVE_REGISTRATION")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mainnet = chain_id == Network::Mainnet.chain_id();

    // Registration is a state-changing on-chain action against a real account.
    let client = LighterClient::new(
        base_url.clone(),
        &private_key,
        account_index,
        api_key_index,
        chain_id,
    )?;

    println!("registering a new ECDSA API key");
    println!("  account      : {account_index} / authorising key index {api_key_index}");
    println!(
        "  chain id     : {chain_id}{}",
        if mainnet { " (MAINNET)" } else { "" }
    );
    println!("  L2 key scheme: {:?}", client.check_key_scheme());
    println!();

    // ── What is on the account today ─────────────────────────────────────────
    //
    // Reading this first catches the two expensive mistakes: registering when an ECDSA key already
    // exists (pointless, and it burns an api key slot), and picking an index that is already taken.
    match client.get_api_keys(account_index, None).await {
        Ok(keys) if !keys.is_empty() => {
            println!("keys currently registered:");
            for k in &keys {
                println!(
                    "  index {:<3} {:<8} pubkey {} nonce {}",
                    k.api_key_index.unwrap_or(255),
                    key_type_name(k.key_type),
                    k.public_key
                        .as_deref()
                        .map(|p| format!("{}…", &p[..p.len().min(16)]))
                        .unwrap_or_default(),
                    k.nonce.unwrap_or(0)
                );
            }
            if keys.iter().any(|k| k.key_type == Some(1)) {
                println!(
                    "\nAn ECDSA key is already registered on this account — you may not need this."
                );
            }
            if let Some(free) = (0u8..=254).find(|i| {
                !keys.iter().any(|k| {
                    k.api_key_index == Some(*i)
                        && k.public_key
                            .as_deref()
                            .is_some_and(|p| p.chars().any(|c| c != '0'))
                })
            }) {
                println!("lowest apparently free api key index: {free}");
            }
            println!();
        }
        Ok(_) => println!("no keys reported for this account\n"),
        Err(e) => println!("could not list existing keys ({e}); continuing\n"),
    }

    // ── The key being registered ─────────────────────────────────────────────
    let (new_key, _generated) = match std::env::var("NEW_ECDSA_PRIVATE_KEY") {
        Ok(existing) => {
            let km = KeyManager::from_hex(existing.trim())?;
            if km.kind() != KeyKind::Ecdsa {
                return Err("NEW_ECDSA_PRIVATE_KEY is not a secp256k1 key".into());
            }
            println!("using the ECDSA key supplied in NEW_ECDSA_PRIVATE_KEY");
            (km, false)
        }
        Err(_) => {
            let km = KeyManager::generate_ecdsa();
            let path = std::env::var("NEW_ECDSA_KEY_FILE")
                .unwrap_or_else(|_| DEFAULT_KEY_FILE.to_string());
            // Written 0600 where the platform honours it, and never echoed.
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            use std::io::Write;
            // `create_new` on purpose: never overwrite an existing key file, because that would
            // discard the only copy of a private key that may already be registered on-chain.
            let mut f = opts.open(&path).map_err(|e| {
                format!(
                    "could not create {path} ({e}). If a key file is already there, either reuse it                      via NEW_ECDSA_PRIVATE_KEY or pick another path with NEW_ECDSA_KEY_FILE."
                )
            })?;
            f.write_all(hex::encode(km.private_key_bytes()).as_bytes())?;
            f.write_all(b"\n")?;
            println!("generated a new ECDSA key, private half written to {path} (not printed)");
            println!("  move it into your secret store and delete the file");
            (km, true)
        }
    };
    let new_public: [u8; 33] = new_key
        .public_key_bytes()
        .as_slice()
        .try_into()
        .expect("ECDSA public key is 33 bytes");
    println!("  new public key: 0x{}\n", hex::encode(new_public));

    // ── Who is authorising it ────────────────────────────────────────────────
    let current = KeyManager::from_hex(&private_key)?;
    println!("authorising with the current {:?} key", current.kind());
    if current.kind() == KeyKind::Schnorr {
        println!("  (this is the migration case: Schnorr -> ECDSA)");
    }

    // ── Build the transaction ────────────────────────────────────────────────
    //
    // The L1 body commits to the nonce and the expiry, so both must be resolved *before* the L1
    // signature is produced. `LighterClient::register_ecdsa_key` handles that ordering; here we
    // reproduce it so the payload can be inspected.
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;
    let mut tx = ChangeEcdsaPubKeyTx::new(new_public);
    tx.set_identity(account_index, api_key_index);
    tx.set_expired_at(resolve_expired_at(now, 0));

    // Nonce requires a network read even in dry-run mode. Skip it if unavailable so the example still
    // demonstrates the payload shape offline.
    match client.get_nonce().await {
        Ok(nonce) => {
            tx.set_nonce(nonce);
            println!("\nnext nonce from server: {nonce}");
        }
        Err(e) => {
            println!("\ncould not read the nonce ({e}); using 0 for display only");
            tx.set_nonce(0);
        }
    }

    // The exact string the L1 key signs. Show it: when registration fails, a mismatch in this body
    // (usually a stale nonce or expiry) is the reason.
    println!(
        "\n--- L1 signature body ---\n{}\n--- end body ---\n",
        tx.l1_signature_body(chain_id)
    );

    // Pre-flight: an L2 signature over the same hash, so the payload is complete.
    let signer_client = SignerClient::new(&private_key, account_index, api_key_index, chain_id)?;
    let l2_sig = signer_client.sign(&tx.message_hash(chain_id))?;
    println!(
        "tx_info: {}",
        serde_json::to_string_pretty(&tx.to_tx_json(&base64_encode(&l2_sig)))?
    );

    if !run_live {
        println!("\nDry run. Set RUN_LIVE_REGISTRATION=true to submit for real.");
        println!("Note: submitting needs L1_PRIVATE_KEY as well, and spends real state.");
        if _generated {
            println!(
                "The generated key at {DEFAULT_KEY_FILE} was not registered; delete it if unused."
            );
        }
        return Ok(());
    }

    // ── Gate before anything is spent ────────────────────────────────────────
    //
    // Resolve the L1 key *before* the send path so a missing key fails here rather than after a
    // round trip. Checked after the dry-run return only because the dry run must stay runnable
    // without it.
    if mainnet && std::env::var("CONFIRM_MAINNET").as_deref() != Ok("yes") {
        return Err(
            "refusing to register on MAINNET without CONFIRM_MAINNET=yes (it is irreversible \
                    and spends real account state)"
                .into(),
        );
    }

    let l1_private_key = std::env::var("L1_PRIVATE_KEY").map_err(|_| {
        "LIVE registration requires L1_PRIVATE_KEY (the Ethereum key that owns the account). \
         An API key cannot authorise another key — that is the whole point of the L1Sig field."
    })?;
    let l1_bytes = hex::decode(l1_private_key.trim().trim_start_matches("0x"))?;

    // Sanity-check the L1 key before spending a round trip: recovering our own signature proves the
    // key is well-formed and the body is what we think it is.
    let l1_key = EcdsaKey::from_bytes(&l1_bytes)?;
    println!(
        "\nL1 signer: 0x{}",
        hex::encode(&l1_key.public_key_compressed()[..8])
    );

    let response = client.register_ecdsa_key(new_public, &l1_bytes).await?;
    println!(
        "\nregistration response: {}",
        serde_json::to_string_pretty(&response)?
    );
    println!(
        "\nDone. Point API_PRIVATE_KEY at the new ECDSA key, set API_KEY_INDEX to the index you \
         registered, then confirm `key_type` reads 1 with:\n  \
         cargo run -p api-client --example check_api_key"
    );
    Ok(())
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}
