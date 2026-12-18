//! Lighter Core and Lighter Robinhood side by side.
//!
//! Core and Robinhood are the *same* exchange software on different deployments.
//! Only two things differ — the REST/WebSocket endpoints and the L2 signing chain
//! id — so there is exactly one client type ([`LighterClient`]) and a venue is
//! nothing more than a choice of [`Network`]. [`LighterClient::for_network`] takes
//! both the host and the chain id from that single enum, which is what makes it
//! impossible to pair Core's host with Robinhood's chain id.
//!
//! [`VenueClients`] is the "both alive at once" container: either venue, both, or
//! neither. Nothing in it is required — an unconfigured venue is simply `None`, so
//! a process can run Core-only today and gain Robinhood later by setting four
//! environment variables.
//!
//! ```no_run
//! # use api_client::{Venue, VenueClients};
//! # use signer::Network;
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Builder style: either side can be added independently.
//! let core = api_client::LighterClient::for_network(Network::Mainnet, "0x…", 361816, 0)?;
//! let rh = api_client::LighterClient::for_network(Network::Robinhood, "0x…", 9042, 0)?;
//! let _both = VenueClients::default().with_core(core).with_robinhood(rh);
//!
//! // Or straight from the environment (`CORE_*` / `RH_*`), each half optional.
//! let venues = VenueClients::from_env()?;
//!
//! // Warm both signing paths before the first order.
//! venues.warmup_all_best_effort().await;
//!
//! if venues.is_live(Venue::Robinhood) {
//!     println!("robinhood: {}", venues.get(Venue::Robinhood).unwrap().ws_url());
//! }
//! # Ok(())
//! # }
//! ```

use crate::{ApiError, LighterClient, Result};
use signer::Network;
use std::fmt;

/// Both venues, in a fixed order (Core first, then Robinhood).
const ALL_VENUES: [Venue; 2] = [Venue::Core, Venue::Robinhood];

// ─────────────────────────────────────────────────────────────────────────────
// Venue
// ─────────────────────────────────────────────────────────────────────────────

/// Which Lighter deployment family a client belongs to.
///
/// A venue is a *routing* concept, not a protocol one: it selects which slot in
/// [`VenueClients`] a client belongs to. The concrete deployment is the
/// [`Network`], which is what actually varies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Venue {
    /// Lighter Core — [`Network::Mainnet`] (chain id 304) or [`Network::Testnet`]
    /// (300).
    Core,
    /// Lighter on Robinhood — [`Network::Robinhood`] (chain id 466324) or
    /// [`Network::RobinhoodTestnet`] (300).
    Robinhood,
}

impl Venue {
    /// Both venues, in a fixed order.
    pub fn all() -> &'static [Venue] {
        &ALL_VENUES
    }

    /// Short lower-case name, matching the `CORE_*` / `RH_*` env prefixes.
    pub fn name(self) -> &'static str {
        match self {
            Venue::Core => "core",
            Venue::Robinhood => "robinhood",
        }
    }

    /// The venue a deployment belongs to.
    ///
    /// Chain id 300 is ambiguous — [`Network::Testnet`] and
    /// [`Network::RobinhoodTestnet`] share it — but the venue is not: each stays in
    /// its own family. The host, not the chain id, is what keeps them apart
    /// (`Network::from_base_url`).
    pub fn of_network(network: Network) -> Self {
        match network {
            Network::Mainnet | Network::Testnet => Venue::Core,
            Network::Robinhood | Network::RobinhoodTestnet => Venue::Robinhood,
        }
    }
}

impl fmt::Display for Venue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// VenueClients
// ─────────────────────────────────────────────────────────────────────────────

/// Zero, one, or two live clients — one per venue.
///
/// Both fields are public, so the simplest form is plain struct update syntax:
///
/// ```no_run
/// # use api_client::VenueClients;
/// # fn demo(core: Option<api_client::LighterClient>) {
/// let venues = VenueClients { core, ..Default::default() };
/// # }
/// ```
///
/// Signing state is per client (one key pair, one nonce allocator each), so keeping
/// the venues in separate fields is also what keeps their nonces independent.
#[derive(Default)]
pub struct VenueClients {
    /// Lighter Core client, if this process is configured for Core.
    pub core: Option<LighterClient>,
    /// Lighter Robinhood client, if this process is configured for Robinhood.
    pub robinhood: Option<LighterClient>,
}

impl VenueClients {
    /// Connect a single venue and return a container holding only it.
    ///
    /// `network` must belong to `venue` (`Mainnet`/`Testnet` for
    /// [`Venue::Core`], `Robinhood`/`RobinhoodTestnet` for
    /// [`Venue::Robinhood`]); a mismatch is an error rather than a client filed in
    /// the wrong slot, because that would silently break
    /// [`client_for_network`](Self::client_for_network) lookups.
    ///
    /// Use the builder methods ([`with_core`](Self::with_core) /
    /// [`with_robinhood`](Self::with_robinhood)) to add a second venue.
    pub fn connect(
        venue: Venue,
        network: Network,
        private_key_hex: &str,
        account_index: i64,
        api_key_index: u8,
    ) -> Result<Self> {
        let owner = Venue::of_network(network);
        if owner != venue {
            return Err(ApiError::Validation(format!(
                "{venue}: network {network} (chain id {}) belongs to the {owner} venue, not {venue}",
                network.chain_id()
            )));
        }
        let client =
            LighterClient::for_network(network, private_key_hex, account_index, api_key_index)?;
        Ok(Self::default().with(venue, client))
    }

    /// Attach (or replace) a Core client.
    pub fn with_core(mut self, client: LighterClient) -> Self {
        self.core = Some(client);
        self
    }

    /// Attach (or replace) a Robinhood client.
    pub fn with_robinhood(mut self, client: LighterClient) -> Self {
        self.robinhood = Some(client);
        self
    }

    /// The client for `venue`, if that venue is live.
    pub fn get(&self, venue: Venue) -> Option<&LighterClient> {
        match venue {
            Venue::Core => self.core.as_ref(),
            Venue::Robinhood => self.robinhood.as_ref(),
        }
    }

    /// Whether `venue` is live.
    pub fn is_live(&self, venue: Venue) -> bool {
        self.get(venue).is_some()
    }

    /// Every live venue, in [`Venue::all`] order. Empty when nothing is configured.
    pub fn live_venues(&self) -> Vec<Venue> {
        ALL_VENUES
            .iter()
            .copied()
            .filter(|&venue| self.is_live(venue))
            .collect()
    }

    /// The live client serving `network`, whichever venue owns it.
    ///
    /// `RobinhoodTestnet` maps to the Robinhood slot even though its chain id (300)
    /// is shared with [`Network::Testnet`] — the caller already knows which network
    /// it asked for, so no host lookup is needed here.
    pub fn client_for_network(&self, network: Network) -> Option<&LighterClient> {
        self.get(Venue::of_network(network))
    }

    /// Warm every live client: constant signing tables plus the TCP/TLS path.
    ///
    /// Both costs are one-time and both would otherwise be paid by the first order,
    /// so warming the venues that are configured — concurrently, since they are
    /// different hosts — is the whole point of this container. Never fails: warmup
    /// is an optimisation, and a venue that cannot be reached now will fail loudly
    /// on its first real request.
    pub async fn warmup_all_best_effort(&self) {
        let core = async {
            if let Some(client) = self.core.as_ref() {
                client.warmup_best_effort().await;
            }
        };
        let robinhood = async {
            if let Some(client) = self.robinhood.as_ref() {
                client.warmup_best_effort().await;
            }
        };
        tokio::join!(core, robinhood);
    }

    /// Build from the environment, treating each venue as independent and optional.
    ///
    /// **Core** (first name wins, so the generic aliases keep single-venue setups
    /// working unchanged):
    ///
    /// | setting | variables |
    /// |---|---|
    /// | private key | `CORE_API_PRIVATE_KEY`, `API_PRIVATE_KEY` |
    /// | account index | `CORE_ACCOUNT_INDEX`, `ACCOUNT_INDEX` |
    /// | api key index | `CORE_API_KEY_INDEX`, `API_KEY_INDEX` |
    /// | network | `CORE_NETWORK`, `LIGHTER_NETWORK` (default `mainnet`) |
    ///
    /// **Robinhood** (no fallbacks: a Core key is not a Robinhood key, and falling
    /// back would bring the wrong client up silently):
    ///
    /// | setting | variables |
    /// |---|---|
    /// | private key | `RH_API_PRIVATE_KEY` |
    /// | account index | `RH_ACCOUNT_INDEX` |
    /// | api key index | `RH_API_KEY_INDEX` |
    /// | network | `RH_NETWORK` (default `robinhood`) |
    ///
    /// # Errors
    ///
    /// Only for values that are *present* and wrong: an unparseable index, an
    /// unknown network name, a network from the other venue's family, or a key whose
    /// length is neither 32 bytes (ECDSA) nor 40 bytes (Schnorr). A venue with its
    /// variables absent is `None`, which is not an error — that is the "optional"
    /// contract. A venue with *some* of its variables set is also left off, but
    /// logged at warn level, because silently running all night without the venue
    /// you thought you configured is worse than a warning.
    ///
    /// Variable *names* may be logged; values never are.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(&|name| std::env::var(name).ok())
    }

    /// [`from_env`](Self::from_env) against an arbitrary lookup, so the parsing
    /// rules can be tested without mutating process-global environment state.
    fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let mut venues = Self::default();
        for venue in ALL_VENUES {
            if let Some(client) = client_from_lookup(venue, lookup)? {
                venues = venues.with(venue, client);
            }
        }
        Ok(venues)
    }

    /// Attach a client to `venue` without exposing the field selection at call sites.
    fn with(mut self, venue: Venue, client: LighterClient) -> Self {
        match venue {
            Venue::Core => self.core = Some(client),
            Venue::Robinhood => self.robinhood = Some(client),
        }
        self
    }
}

/// Debug shows configuration state only: chain id, key *scheme*, and the stream
/// URL. `LighterClient` holds the signing identity, so it is never formatted here.
impl fmt::Debug for VenueClients {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn describe(client: &LighterClient) -> String {
            format!(
                "chain_id={} key={:?} ws_url={}",
                client.chain_id(),
                client.key_kind(),
                client.ws_url()
            )
        }
        f.debug_struct("VenueClients")
            .field("core", &self.core.as_ref().map(describe))
            .field("robinhood", &self.robinhood.as_ref().map(describe))
            .finish()
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Environment wiring
// ─────────────────────────────────────────────────────────────────────────────

/// The variables a venue is configured from, in precedence order.
struct VenueSpec {
    key_vars: &'static [&'static str],
    account_vars: &'static [&'static str],
    api_key_vars: &'static [&'static str],
    network_vars: &'static [&'static str],
    default_network: &'static str,
}

impl VenueSpec {
    fn for_venue(venue: Venue) -> Self {
        match venue {
            Venue::Core => Self {
                key_vars: &["CORE_API_PRIVATE_KEY", "API_PRIVATE_KEY"],
                account_vars: &["CORE_ACCOUNT_INDEX", "ACCOUNT_INDEX"],
                api_key_vars: &["CORE_API_KEY_INDEX", "API_KEY_INDEX"],
                network_vars: &["CORE_NETWORK", "LIGHTER_NETWORK"],
                default_network: "mainnet",
            },
            Venue::Robinhood => Self {
                key_vars: &["RH_API_PRIVATE_KEY"],
                account_vars: &["RH_ACCOUNT_INDEX"],
                api_key_vars: &["RH_API_KEY_INDEX"],
                network_vars: &["RH_NETWORK"],
                default_network: "robinhood",
            },
        }
    }
}

/// Resolve one venue from `lookup`, or `None` when it is not configured.
fn client_from_lookup(
    venue: Venue,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<LighterClient>> {
    let spec = VenueSpec::for_venue(venue);
    let key = first_set(lookup, spec.key_vars);
    let account = first_set(lookup, spec.account_vars);
    let api_key = first_set(lookup, spec.api_key_vars);

    let (key, account, api_key) = match (key, account, api_key) {
        (Some(key), Some(account), Some(api_key)) => (key, account, api_key),
        // Nothing configured: this venue is simply off.
        (None, None, None) => return Ok(None),
        (key, account, api_key) => {
            // Half-configured. Not an error (the variables are absent, not invalid),
            // but loud: names of the missing variables, never the value of the ones
            // that are present.
            let mut missing: Vec<&str> = Vec::new();
            if key.is_none() {
                missing.push(spec.key_vars[0]);
            }
            if account.is_none() {
                missing.push(spec.account_vars[0]);
            }
            if api_key.is_none() {
                missing.push(spec.api_key_vars[0]);
            }
            log::warn!(
                "{venue}: partially configured, missing {}. Venue left off — set all of its \
                 variables or none of them.",
                missing.join(", ")
            );
            return Ok(None);
        }
    };

    let account_index = parse_i64(venue, account)?;
    let api_key_index = parse_u8(venue, api_key)?;
    let network = match first_set(lookup, spec.network_vars) {
        Some((var, raw)) => Network::from_name(&raw).ok_or_else(|| {
            ApiError::Validation(format!(
                "{venue}: {var}=\"{}\" is not a known network (expected one of mainnet, testnet, \
                 robinhood, robinhood-testnet)",
                raw.trim()
            ))
        })?,
        None => Network::from_name(spec.default_network)
            .expect("default network name is a known deployment"),
    };
    let owner = Venue::of_network(network);
    if owner != venue {
        return Err(ApiError::Validation(format!(
            "{venue}: network {network} belongs to the {owner} venue; use {} for this one",
            if venue == Venue::Robinhood {
                "RH_NETWORK=robinhood or robinhood-testnet"
            } else {
                "CORE_NETWORK=mainnet or testnet"
            }
        )));
    }

    // A wrong key length surfaces here as a signer error (32 bytes ECDSA /
    // 40 bytes Schnorr); the value is never logged, not even by length.
    let client = LighterClient::for_network(network, &key.1, account_index, api_key_index)?;
    log::debug!(
        "{venue}: configured for {network} (chain id {}), api key index {api_key_index}",
        network.chain_id()
    );
    Ok(Some(client))
}

/// First non-empty value among `vars`, with the name it came from.
fn first_set(
    lookup: &dyn Fn(&str) -> Option<String>,
    vars: &'static [&'static str],
) -> Option<(&'static str, String)> {
    for &var in vars {
        if let Some(value) = lookup(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some((var, trimmed.to_string()));
            }
        }
    }
    None
}

fn parse_i64(venue: Venue, (var, raw): (&'static str, String)) -> Result<i64> {
    raw.trim().parse::<i64>().map_err(|_| {
        ApiError::Validation(format!(
            "{venue}: {var}=\"{}\" is not a valid account index (expected an integer)",
            raw.trim()
        ))
    })
}

fn parse_u8(venue: Venue, (var, raw): (&'static str, String)) -> Result<u8> {
    raw.trim().parse::<u8>().map_err(|_| {
        ApiError::Validation(format!(
            "{venue}: {var}=\"{}\" is not a valid api key index (expected 0-255)",
            raw.trim()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// 32 bytes of hex: a valid ECDSA API key. Deterministic, never used live.
    const ECDSA_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn venues_from(pairs: &[(&str, &str)]) -> Result<VenueClients> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        VenueClients::from_lookup(&move |name: &str| map.get(name).cloned())
    }

    fn core_env() -> Vec<(&'static str, &'static str)> {
        vec![
            ("CORE_API_PRIVATE_KEY", ECDSA_KEY),
            ("CORE_ACCOUNT_INDEX", "361816"),
            ("CORE_API_KEY_INDEX", "2"),
        ]
    }

    fn rh_env() -> Vec<(&'static str, &'static str)> {
        vec![
            ("RH_API_PRIVATE_KEY", ECDSA_KEY),
            ("RH_ACCOUNT_INDEX", "9042"),
            ("RH_API_KEY_INDEX", "0"),
        ]
    }

    #[test]
    fn neither_venue_configured_is_not_an_error() {
        let venues = venues_from(&[]).expect("an empty environment is valid");
        assert!(venues.live_venues().is_empty());
        assert!(!venues.is_live(Venue::Core));
        assert!(!venues.is_live(Venue::Robinhood));
        assert!(venues.get(Venue::Core).is_none());
        assert!(venues.client_for_network(Network::Mainnet).is_none());
    }

    #[test]
    fn core_only_uses_mainnet_by_default() {
        let venues = venues_from(&core_env()).unwrap();
        assert_eq!(venues.live_venues(), vec![Venue::Core]);
        let core = venues.get(Venue::Core).unwrap();
        assert_eq!(core.chain_id(), 304);
        assert_eq!(core.ws_url(), Network::Mainnet.ws_url());
        assert_eq!(core.network(), Some(Network::Mainnet));
        assert!(venues.is_live(Venue::Core));
        assert!(!venues.is_live(Venue::Robinhood));
    }

    #[test]
    fn robinhood_only_uses_the_robinhood_host_and_chain() {
        let venues = venues_from(&rh_env()).unwrap();
        assert_eq!(venues.live_venues(), vec![Venue::Robinhood]);
        let rh = venues.get(Venue::Robinhood).unwrap();
        assert_eq!(rh.chain_id(), 466_324);
        // The host is the authority on which deployment this is; ws_url is derived
        // from it, so this is also the proof that the API url was wired correctly.
        assert_eq!(rh.ws_url(), Network::Robinhood.ws_url());
    }

    #[test]
    fn both_venues_stay_alive_at_once() {
        let mut pairs = core_env();
        pairs.extend(rh_env());
        let venues = venues_from(&pairs).unwrap();

        assert_eq!(venues.live_venues(), vec![Venue::Core, Venue::Robinhood]);
        assert_eq!(venues.get(Venue::Core).unwrap().chain_id(), 304);
        assert_eq!(venues.get(Venue::Robinhood).unwrap().chain_id(), 466_324);
        // Two clients, two independent nonce allocators — the whole reason they are
        // separate objects rather than one client switching hosts.
        assert_eq!(
            venues
                .client_for_network(Network::Mainnet)
                .unwrap()
                .chain_id(),
            304
        );
        assert_eq!(
            venues
                .client_for_network(Network::Robinhood)
                .unwrap()
                .chain_id(),
            466_324
        );
    }

    #[test]
    fn client_for_network_maps_every_deployment_to_its_venue() {
        let mut pairs = core_env();
        pairs.extend(rh_env());
        let venues = venues_from(&pairs).unwrap();
        for network in Network::all() {
            // The mapping is at venue level: Mainnet *and* Testnet both return the
            // Core client, so the assertion must be "same object", not "same chain
            // id" — the client signs for whichever network it was built with.
            let expected = Venue::of_network(*network);
            let by_network = venues.client_for_network(*network).expect("venue is live");
            let by_venue = venues.get(expected).expect("venue is live");
            assert!(
                std::ptr::eq(by_network, by_venue),
                "{network} must resolve to the {expected} client"
            );
        }

        // With only Core configured, every Robinhood deployment resolves to nothing.
        let core_only = venues_from(&core_env()).unwrap();
        for network in [Network::Robinhood, Network::RobinhoodTestnet] {
            assert!(core_only.client_for_network(network).is_none());
        }
        for network in [Network::Mainnet, Network::Testnet] {
            assert!(core_only.client_for_network(network).is_some());
        }
    }

    #[test]
    fn robinhood_testnet_is_separated_from_testnet_by_host_not_chain_id() {
        // Both are chain id 300; only the host tells them apart. This is the trap
        // that a chain-id-only lookup would silently get wrong.
        let mut pairs = core_env();
        pairs.push(("CORE_NETWORK", "testnet"));
        pairs.extend(rh_env());
        pairs.push(("RH_NETWORK", "robinhood-testnet"));
        let venues = venues_from(&pairs).unwrap();

        let core = venues.get(Venue::Core).unwrap();
        let rh = venues.get(Venue::Robinhood).unwrap();
        assert_eq!(core.chain_id(), 300);
        assert_eq!(rh.chain_id(), 300);
        // Same chain id, different stream endpoints — the endpoints are the proof.
        assert_eq!(core.ws_url(), Network::Testnet.ws_url());
        assert_eq!(rh.ws_url(), Network::RobinhoodTestnet.ws_url());
        assert_ne!(core.ws_url(), rh.ws_url());
        // `Network::from_chain_id(300)` stays lossy and must keep returning Testnet.
        assert_eq!(rh.network(), Some(Network::Testnet));
    }

    #[test]
    fn generic_aliases_configure_core() {
        // A pre-existing single-venue .env keeps working: the generic names are
        // Core's fallbacks, so no new variables are required to stay on Core.
        let venues = venues_from(&[
            ("API_PRIVATE_KEY", ECDSA_KEY),
            ("ACCOUNT_INDEX", "42"),
            ("API_KEY_INDEX", "1"),
        ])
        .unwrap();
        assert!(venues.is_live(Venue::Core));
        assert!(!venues.is_live(Venue::Robinhood));
    }

    #[test]
    fn generic_aliases_do_not_bring_robinhood_up() {
        // A Core key is not a Robinhood key. Falling back would authenticate the
        // wrong identity against the Robinhood host.
        let venues = venues_from(&[
            ("API_PRIVATE_KEY", ECDSA_KEY),
            ("ACCOUNT_INDEX", "42"),
            ("API_KEY_INDEX", "1"),
        ])
        .unwrap();
        assert!(venues.robinhood.is_none());
    }

    #[test]
    fn partial_configuration_leaves_the_venue_off() {
        // Missing = absent, so `None` rather than an error (logged as a warning).
        let venues = venues_from(&[
            ("CORE_API_PRIVATE_KEY", ECDSA_KEY),
            ("CORE_ACCOUNT_INDEX", "42"),
        ])
        .unwrap();
        assert!(!venues.is_live(Venue::Core));
        assert!(!venues.is_live(Venue::Robinhood));
    }

    #[test]
    fn present_but_invalid_values_are_errors() {
        let cases: [(&str, &str); 3] = [
            ("CORE_ACCOUNT_INDEX", "not-a-number"),
            ("CORE_API_KEY_INDEX", "999"),
            ("CORE_NETWORK", "devnet"),
        ];
        for (var, value) in cases {
            let mut pairs = core_env();
            pairs.retain(|(k, _)| *k != var);
            pairs.push((var, value));
            let err = venues_from(&pairs).expect_err("invalid value must error");
            let message = err.to_string();
            assert!(message.contains(var), "{message} should name {var}");
            // Never echo secret material in an error, even a key var.
            assert!(!message.contains(ECDSA_KEY));
        }
    }

    #[test]
    fn a_wrong_length_key_is_an_error_and_never_echoed() {
        let short = "abcd";
        let pairs = vec![
            ("RH_API_PRIVATE_KEY", short),
            ("RH_ACCOUNT_INDEX", "1"),
            ("RH_API_KEY_INDEX", "0"),
        ];
        let err = venues_from(&pairs).expect_err("bad key length must error");
        assert!(!err.to_string().contains(short));
    }

    #[test]
    fn a_network_from_the_other_venue_is_rejected() {
        let mut pairs = rh_env();
        pairs.push(("RH_NETWORK", "mainnet"));
        let err = venues_from(&pairs).expect_err("venue/network mismatch must error");
        assert!(err.to_string().contains("RH_NETWORK") || err.to_string().contains("mainnet"));

        let mut pairs = core_env();
        pairs.push(("CORE_NETWORK", "robinhood"));
        assert!(venues_from(&pairs).is_err());
    }

    #[test]
    fn connect_rejects_a_venue_network_mismatch() {
        let err = VenueClients::connect(Venue::Core, Network::Robinhood, ECDSA_KEY, 1, 0)
            .expect_err("robinhood is not a core deployment");
        assert!(err.to_string().contains("core"));
        // And the matching pair works.
        let venues = VenueClients::connect(Venue::Robinhood, Network::Robinhood, ECDSA_KEY, 1, 0)
            .expect("robinhood on robinhood");
        assert_eq!(venues.live_venues(), vec![Venue::Robinhood]);
    }

    #[test]
    fn builder_allows_either_both_or_neither() {
        let core = LighterClient::for_network(Network::Testnet, ECDSA_KEY, 1, 0).unwrap();
        let rh = LighterClient::for_network(Network::RobinhoodTestnet, ECDSA_KEY, 2, 0).unwrap();

        let neither = VenueClients::default();
        assert!(neither.live_venues().is_empty());
        assert_eq!(
            format!("{neither:?}"),
            "VenueClients { core: None, robinhood: None }"
        );

        let only_core = VenueClients::default().with_core(core);
        assert_eq!(only_core.live_venues(), vec![Venue::Core]);
        assert!(only_core.client_for_network(Network::Robinhood).is_none());

        // `with_core` was consumed above; build again for the pair case.
        let core = LighterClient::for_network(Network::Testnet, ECDSA_KEY, 1, 0).unwrap();
        let both = VenueClients::default().with_core(core).with_robinhood(rh);
        assert_eq!(both.live_venues(), vec![Venue::Core, Venue::Robinhood]);
        assert_eq!(both.get(Venue::Robinhood).unwrap().chain_id(), 300);
    }

    #[test]
    fn debug_output_never_contains_key_material() {
        let venues = venues_from(&rh_env()).unwrap();
        let rendered = format!("{venues:?}");
        assert!(!rendered.contains(ECDSA_KEY));
        assert!(rendered.contains("chain_id=466324"));
        assert!(rendered.contains("wss://api.rh.lighter.xyz/stream"));
    }

    #[test]
    fn venue_names_and_display_match_the_env_prefixes() {
        assert_eq!(Venue::all(), &[Venue::Core, Venue::Robinhood]);
        assert_eq!(Venue::Core.name(), "core");
        assert_eq!(Venue::Robinhood.name(), "robinhood");
        assert_eq!(Venue::Robinhood.to_string(), "robinhood");
        assert_eq!(Venue::of_network(Network::Mainnet), Venue::Core);
        assert_eq!(Venue::of_network(Network::Testnet), Venue::Core);
        assert_eq!(Venue::of_network(Network::Robinhood), Venue::Robinhood);
        assert_eq!(
            Venue::of_network(Network::RobinhoodTestnet),
            Venue::Robinhood
        );
    }
}
