//! Core and Robinhood alive at the same time — one client type, two configs.
//!
//! Both venues are the same exchange software: only the endpoints and the L2
//! chain id differ. This example reads both halves of the configuration from the
//! environment (`CORE_*` and `RH_*`), each of which is optional, prints what it
//! resolved, and exits.
//!
//! **Offline by default.** No socket is opened unless `DUAL_VENUE_WARMUP=1` is set,
//! so this runs green with no credentials at all:
//!
//! ```text
//! cargo run -p api-client --example dual_venue
//! core: not configured
//! robinhood: not configured
//! ```
//!
//! With credentials present (see `.env.example`):
//!
//! ```text
//! CORE_API_PRIVATE_KEY=…  CORE_ACCOUNT_INDEX=…  CORE_API_KEY_INDEX=0
//! RH_API_PRIVATE_KEY=…    RH_ACCOUNT_INDEX=…    RH_API_KEY_INDEX=0
//! cargo run -p api-client --example dual_venue
//! ```
//!
//! Private keys are never printed, in whole or in part — only the key *scheme*.

use api_client::{Venue, VenueClients};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();
    env_logger::try_init().ok();

    println!("Deployment table (endpoints + chain id are the only differences):");
    for network in signer::Network::all() {
        println!(
            "  {:<18} chain_id={:<6} {:<40} {}",
            network.name(),
            network.chain_id(),
            network.api_base_url(),
            network.ws_url()
        );
    }
    println!();

    // Both venues at once, each independently optional. An unconfigured venue is
    // `None`, not an error; only a *present but invalid* value fails here.
    let venues = VenueClients::from_env()?;

    for venue in Venue::all() {
        match venues.get(*venue) {
            None => println!("{venue}: not configured"),
            Some(client) => {
                let ws_url = client.ws_url();
                // Host-based resolution, because chain id 300 is ambiguous between
                // `testnet` and `robinhood-testnet` and only the host separates them.
                let host_network = signer::Network::from_base_url(&ws_url)
                    .map(|n| n.name().to_string())
                    .unwrap_or_else(|| "custom".to_string());

                println!("{venue}: live");
                println!("  ws_url        : {ws_url}");
                println!("  host network  : {host_network}");
                println!("  chain_id      : {}", client.chain_id());
                println!(
                    "  chain_id map  : {:?} (lossy on purpose for chain 300)",
                    client.network().map(|n| n.name())
                );
                println!("  key scheme    : {:?}", client.key_kind());
                match client.check_key_scheme().warning() {
                    Some(warning) => println!("  scheme check  : WARN — {warning}"),
                    None => println!("  scheme check  : ok"),
                }
            }
        }
    }

    if venues.live_venues().is_empty() {
        println!();
        println!("Nothing configured. Set CORE_API_PRIVATE_KEY / CORE_ACCOUNT_INDEX /");
        println!("CORE_API_KEY_INDEX and/or the RH_* equivalents to bring a venue up.");
        return Ok(());
    }

    // One lookup for both venues' clients, keyed by deployment rather than by
    // remembering which slot it went into.
    println!();
    for network in signer::Network::all() {
        let live = venues.client_for_network(*network).is_some();
        println!(
            "  client_for_network({:<18}) -> {}",
            network.name(),
            if live { "live" } else { "not configured" }
        );
    }
    println!();
    println!("debug view (configuration only, no key material): {venues:?}");

    // Warming pays the signing-table and TCP/TLS cost now instead of on the first
    // order. It is the one step here that talks to the network, so it is opt-in.
    if std::env::var("DUAL_VENUE_WARMUP").as_deref() == Ok("1") {
        println!();
        println!("warming {} venue(s)…", venues.live_venues().len());
        venues.warmup_all_best_effort().await;
        println!("warmup finished (best effort: failures are logged, never fatal)");
    } else {
        println!();
        println!("warmup skipped — set DUAL_VENUE_WARMUP=1 to open TCP/TLS to each live venue");
    }

    Ok(())
}
