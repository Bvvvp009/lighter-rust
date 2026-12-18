//! Which key scheme each Lighter deployment accepts.
//!
//! Lighter is migrating API keys from **ECgFp5 Schnorr** to **secp256k1 ECDSA**.
//! The migration is per-deployment and is *not* simultaneous: at the time of
//! writing, ECDSA is live on testnet and the web/mobile key minters default to
//! it, while mainnet still expects Schnorr. Getting this wrong is not a small
//! error — a key of the wrong scheme produces a perfectly well-formed signature
//! that the sequencer rejects, so the failure surfaces only at submit time.
//!
//! This module keeps that knowledge in one table so it can be corrected without
//! hunting through the SDK, and so both key *generation* and client *startup*
//! consult the same source.
//!
//! # What this does not do
//!
//! It never blocks signing. A [`SchemeSupport::NotYetSupported`] verdict is
//! advisory: it drives a warning, and it steers [`KeyManager::generate_for_chain`]
//! away from minting a key that would not work. [`KeyManager::generate_with_kind`]
//! remains an unconditional escape hatch, because a hard block would make the SDK
//! unusable the moment a deployment flips before the table is updated — and the
//! server is always the real authority.

use crate::{KeyKind, KeyManager};

/// A Lighter deployment.
///
/// `Testnet` and `RobinhoodTestnet` share L2 signing chain id `300`; only the API
/// host distinguishes them. That makes [`Network::from_chain_id`] lossy, which is
/// why it is documented rather than silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Network {
    /// Production — API `mainnet.zklighter.elliot.ai`, chain id `304`.
    Mainnet,
    /// Public testnet — `testnet.zklighter.elliot.ai`, chain id `300`.
    Testnet,
    /// Robinhood deployment — `api.rh.lighter.xyz`, chain id `466324`.
    Robinhood,
    /// Robinhood testnet — `api.rh-testnet.lighter.xyz`, chain id `300`.
    RobinhoodTestnet,
}

/// Every known deployment.
///
/// Kept as one array so that anything iterating deployments picks up a new one
/// automatically instead of silently skipping it.
const ALL_NETWORKS: [Network; 4] = [
    Network::Mainnet,
    Network::Testnet,
    Network::Robinhood,
    Network::RobinhoodTestnet,
];

impl Network {
    /// Every known deployment, in enum order.
    pub fn all() -> &'static [Network] {
        &ALL_NETWORKS
    }

    /// The REST base URL for this deployment, without a trailing slash.
    ///
    /// Paired with [`chain_id`](Self::chain_id): those two are the *only* things
    /// that differ between deployments, so they must always come from the same
    /// source. Take the host from here rather than hard-coding it next to a
    /// separately hard-coded chain id.
    pub fn api_base_url(self) -> &'static str {
        match self {
            Network::Mainnet => "https://mainnet.zklighter.elliot.ai",
            Network::Testnet => "https://testnet.zklighter.elliot.ai",
            Network::Robinhood => "https://api.rh.lighter.xyz",
            Network::RobinhoodTestnet => "https://api.rh-testnet.lighter.xyz",
        }
    }

    /// The WebSocket stream URL for this deployment.
    ///
    /// Always `api_base_url()` with the scheme swapped to `ws`/`wss` and
    /// `/stream` appended — the same rule the clients apply when deriving it from
    /// a base URL, pinned here so the table is checkable in one place.
    pub fn ws_url(self) -> &'static str {
        match self {
            Network::Mainnet => "wss://mainnet.zklighter.elliot.ai/stream",
            Network::Testnet => "wss://testnet.zklighter.elliot.ai/stream",
            Network::Robinhood => "wss://api.rh.lighter.xyz/stream",
            Network::RobinhoodTestnet => "wss://api.rh-testnet.lighter.xyz/stream",
        }
    }

    /// The bare host, without scheme or path. The only unambiguous identity for a
    /// deployment — see [`from_chain_id`](Self::from_chain_id).
    fn host(self) -> &'static str {
        match self {
            Network::Mainnet => "mainnet.zklighter.elliot.ai",
            Network::Testnet => "testnet.zklighter.elliot.ai",
            Network::Robinhood => "api.rh.lighter.xyz",
            Network::RobinhoodTestnet => "api.rh-testnet.lighter.xyz",
        }
    }

    /// Resolve a deployment from its [`name`](Self::name) — the value of
    /// `LIGHTER_NETWORK`.
    ///
    /// Case-insensitive, and `_` is treated as `-`, so `robinhood_testnet` (the
    /// spelling the Python SDK's profile table uses) resolves as well as
    /// `robinhood-testnet`.
    pub fn from_name(name: &str) -> Option<Self> {
        let normalized = name.trim().to_ascii_lowercase().replace('_', "-");
        ALL_NETWORKS
            .iter()
            .copied()
            .find(|n| n.name() == normalized.as_str())
    }

    /// Resolve a deployment from an API (or WebSocket) URL.
    ///
    /// Host-based on purpose: chain id `300` belongs to both [`Network::Testnet`]
    /// and [`Network::RobinhoodTestnet`], so the endpoint is the only thing that
    /// can tell them apart. Tolerant of a missing or any scheme, a trailing slash,
    /// a path (`/`, `/api/v1`, `/stream`), a port, a trailing root dot, embedded
    /// credentials, and case.
    ///
    /// Returns `None` for hosts that are not a known deployment — a custom or
    /// self-hosted endpoint has no chain id this can infer, and guessing one would
    /// sign for the wrong chain.
    pub fn from_base_url(url: &str) -> Option<Self> {
        let host = host_of(url)?;
        ALL_NETWORKS.iter().copied().find(|n| n.host() == host)
    }

    /// The L2 signing chain id — the first element of every L2 tx hash. This is
    /// **not** the L1 EVM chain id.
    pub fn chain_id(self) -> u32 {
        match self {
            Network::Mainnet => 304,
            Network::Testnet => 300,
            Network::Robinhood => 466_324,
            Network::RobinhoodTestnet => 300,
        }
    }

    /// Short stable name, matching the `LIGHTER_NETWORK` env values.
    pub fn name(self) -> &'static str {
        match self {
            Network::Mainnet => "mainnet",
            Network::Testnet => "testnet",
            Network::Robinhood => "robinhood",
            Network::RobinhoodTestnet => "robinhood-testnet",
        }
    }

    /// Resolve a chain id to a deployment.
    ///
    /// Chain id `300` is ambiguous — it belongs to both [`Network::Testnet`] and
    /// [`Network::RobinhoodTestnet`]. This returns `Testnet`, which is the safer
    /// answer for scheme policy because it is the less restrictive of the two.
    /// Callers that need the host-accurate answer must use the host, not this.
    pub fn from_chain_id(chain_id: u32) -> Option<Self> {
        match chain_id {
            304 => Some(Network::Mainnet),
            300 => Some(Network::Testnet),
            466_324 => Some(Network::Robinhood),
            _ => None,
        }
    }

    /// Whether this deployment accepts ECDSA API keys.
    pub fn ecdsa_support(self) -> SchemeSupport {
        match self {
            // ECDSA keys are live and are what the web/mobile minters now issue.
            Network::Testnet | Network::RobinhoodTestnet => SchemeSupport::Supported,
            // Mainnet has not flipped yet. Schnorr-only here until it does.
            Network::Mainnet => SchemeSupport::NotYetSupported,
            // No first-hand confirmation for this deployment.
            Network::Robinhood => SchemeSupport::Unknown,
        }
    }

    /// Whether this deployment accepts Schnorr API keys.
    ///
    /// Every deployment still does; Schnorr is deprecated, not removed.
    pub fn schnorr_support(self) -> SchemeSupport {
        SchemeSupport::Supported
    }

    /// Scheme support for `kind` on this deployment.
    pub fn support_for(self, kind: KeyKind) -> SchemeSupport {
        match kind {
            KeyKind::Ecdsa => self.ecdsa_support(),
            KeyKind::Schnorr => self.schnorr_support(),
        }
    }
}

/// Extract a lowercase host from a URL-ish string.
fn host_of(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Drop any scheme (`https://`, `wss://`, …) and any embedded credentials.
    let after_scheme = match trimmed.split_once("://") {
        Some((_, rest)) => rest,
        None => trimmed,
    };
    let after_userinfo = match after_scheme.rsplit_once('@') {
        Some((_, rest)) => rest,
        None => after_scheme,
    };
    // The authority ends at the first path, query, or fragment delimiter.
    let authority = after_userinfo.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('[') {
        // Empty, or an IPv6 literal — no Lighter deployment is one.
        return None;
    }
    // Drop a numeric port.
    let host = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    };
    // An absolute FQDN may carry a trailing root dot.
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

impl std::fmt::Display for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Whether a deployment is known to accept a key scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemeSupport {
    /// The deployment accepts this scheme.
    Supported,
    /// The deployment is known to reject this scheme for now.
    NotYetSupported,
    /// No confirmed information.
    Unknown,
}

/// The result of checking a key scheme against a chain id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemeCheck {
    /// The L2 signing chain id that was checked.
    pub chain_id: u32,
    /// The deployment, or `None` when the chain id is not one we know.
    pub network: Option<Network>,
    /// The key scheme being used.
    pub kind: KeyKind,
    /// The verdict.
    pub support: SchemeSupport,
}

impl SchemeCheck {
    /// `true` when the scheme is confirmed to work, so no warning is needed.
    pub fn is_ok(&self) -> bool {
        self.support == SchemeSupport::Supported
    }

    /// A human-readable explanation, or `None` when everything is fine.
    ///
    /// Suitable for `log::warn!` — it names the deployment and the scheme so the
    /// message is actionable without a lookup.
    pub fn warning(&self) -> Option<String> {
        let network = match self.network {
            Some(n) => n.to_string(),
            None => format!("chain id {}", self.chain_id),
        };
        match self.support {
            SchemeSupport::Supported => None,
            SchemeSupport::NotYetSupported => Some(format!(
                "{:?} API keys are not accepted on {network} yet (chain id {}). Signing with this \
                 key will be rejected by the sequencer. Generate a {:?} key for this deployment, or \
                 wait for it to enable ECDSA.",
                self.kind,
                self.chain_id,
                match self.kind {
                    KeyKind::Ecdsa => KeyKind::Schnorr,
                    KeyKind::Schnorr => KeyKind::Ecdsa,
                }
            )),
            SchemeSupport::Unknown => Some(format!(
                "no confirmed information about {:?} API key support on {network} (chain id {}). \
                 Proceeding, but a rejection at submit time would point here first.",
                self.kind, self.chain_id
            )),
        }
    }
}

/// Check whether `kind` works on the deployment identified by `chain_id`.
///
/// Advisory only — see the module docs.
pub fn check_scheme(chain_id: u32, kind: KeyKind) -> SchemeCheck {
    let network = Network::from_chain_id(chain_id);
    let support = match network {
        Some(n) => n.support_for(kind),
        None => SchemeSupport::Unknown,
    };
    SchemeCheck {
        chain_id,
        network,
        kind,
        support,
    }
}

impl KeyManager {
    /// Generate a key of the scheme that `chain_id` actually accepts.
    ///
    /// Prefers ECDSA — it is the scheme Lighter's own clients now mint, and
    /// Schnorr is deprecated. Falls back to Schnorr on deployments where ECDSA is
    /// not live yet (mainnet) or unknown, because minting a key the server will
    /// reject is the worse failure: the API key gets registered on-chain and then
    /// cannot sign.
    ///
    /// The fallback is logged at warn level. To force either scheme regardless of
    /// deployment, use [`KeyManager::generate_with_kind`].
    pub fn generate_for_chain(chain_id: u32) -> Self {
        let ecdsa = check_scheme(chain_id, KeyKind::Ecdsa);
        match ecdsa.support {
            SchemeSupport::Supported => Self::generate_ecdsa(),
            SchemeSupport::NotYetSupported | SchemeSupport::Unknown => {
                if let Some(warning) = ecdsa.warning() {
                    log::warn!("{warning} Falling back to a Schnorr key for key generation.");
                }
                Self::generate_schnorr()
            }
        }
    }

    /// Generate a key for a named deployment.
    pub fn generate_for_network(network: Network) -> Self {
        Self::generate_for_chain(network.chain_id())
    }

    /// Check whether this key's scheme is known to work on `chain_id`.
    pub fn check_chain_support(&self, chain_id: u32) -> SchemeCheck {
        check_scheme(chain_id, self.kind())
    }

    /// Log a warning if this key's scheme is not known to work on `chain_id`.
    ///
    /// Returns the check so callers can surface it (a CLI banner, a health
    /// endpoint) without re-deriving it.
    pub fn warn_if_unsupported(&self, chain_id: u32) -> SchemeCheck {
        let check = self.check_chain_support(chain_id);
        if let Some(warning) = check.warning() {
            log::warn!("{warning}");
        }
        check
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chain_ids_match_the_protocol() {
        assert_eq!(Network::Mainnet.chain_id(), 304);
        assert_eq!(Network::Testnet.chain_id(), 300);
        assert_eq!(Network::Robinhood.chain_id(), 466_324);
        assert_eq!(Network::RobinhoodTestnet.chain_id(), 300);
    }

    #[test]
    fn testnet_and_robinhood_testnet_are_indistinguishable_by_chain_id() {
        // Deliberate: only the host separates them, so `from_chain_id` cannot do
        // better than pick one. Locked down so nobody "fixes" it into a match arm
        // that silently changes policy.
        assert_eq!(Network::from_chain_id(300), Some(Network::Testnet));
        assert_eq!(
            Network::Testnet.chain_id(),
            Network::RobinhoodTestnet.chain_id()
        );
    }

    #[test]
    fn ecdsa_is_supported_on_testnet_but_not_yet_mainnet() {
        assert_eq!(
            check_scheme(300, KeyKind::Ecdsa).support,
            SchemeSupport::Supported
        );
        assert_eq!(
            check_scheme(304, KeyKind::Ecdsa).support,
            SchemeSupport::NotYetSupported
        );
        // Schnorr keeps working everywhere — deprecation is not removal.
        for chain in [300, 304, 466_324] {
            assert_eq!(
                check_scheme(chain, KeyKind::Schnorr).support,
                SchemeSupport::Supported
            );
        }
    }

    #[test]
    fn unknown_chain_is_unknown_not_supported() {
        let check = check_scheme(999_999, KeyKind::Ecdsa);
        assert_eq!(check.network, None);
        assert_eq!(check.support, SchemeSupport::Unknown);
        assert!(!check.is_ok());
        assert!(check.warning().is_some());
    }

    #[test]
    fn generation_follows_the_deployment() {
        assert_eq!(KeyManager::generate_for_chain(300).kind(), KeyKind::Ecdsa);
        // Mainnet has not enabled ECDSA yet, so keygen must not mint a key that
        // cannot sign there.
        assert_eq!(
            KeyManager::generate_for_network(Network::Mainnet).kind(),
            KeyKind::Schnorr
        );
        assert_eq!(
            KeyManager::generate_for_chain(999_999).kind(),
            KeyKind::Schnorr
        );
    }

    #[test]
    fn supported_scheme_produces_no_warning() {
        assert!(check_scheme(300, KeyKind::Ecdsa).warning().is_none());
        assert!(check_scheme(304, KeyKind::Schnorr).warning().is_none());
    }

    /// The endpoint table, copied from `lighter-python/lighter/endpoint_profiles.py`.
    /// That file is the authority — if this test fails, the table moved, not the
    /// test.
    const PROFILE_TABLE: [(Network, &str, &str, u32); 4] = [
        (
            Network::Mainnet,
            "https://mainnet.zklighter.elliot.ai",
            "wss://mainnet.zklighter.elliot.ai/stream",
            304,
        ),
        (
            Network::Testnet,
            "https://testnet.zklighter.elliot.ai",
            "wss://testnet.zklighter.elliot.ai/stream",
            300,
        ),
        (
            Network::Robinhood,
            "https://api.rh.lighter.xyz",
            "wss://api.rh.lighter.xyz/stream",
            466_324,
        ),
        (
            Network::RobinhoodTestnet,
            "https://api.rh-testnet.lighter.xyz",
            "wss://api.rh-testnet.lighter.xyz/stream",
            300,
        ),
    ];

    #[test]
    fn every_profile_has_its_own_endpoints_and_chain_id() {
        assert_eq!(Network::all().len(), PROFILE_TABLE.len());
        for (network, api_url, ws_url, chain_id) in PROFILE_TABLE {
            assert_eq!(network.api_base_url(), api_url, "api url for {network}");
            assert_eq!(network.ws_url(), ws_url, "ws url for {network}");
            assert_eq!(network.chain_id(), chain_id, "chain id for {network}");
            assert!(Network::all().contains(&network));
        }
    }

    #[test]
    fn ws_url_is_derived_from_the_api_url() {
        for (network, api_url, ws_url, _) in PROFILE_TABLE {
            // https -> wss, plus `/stream`. The clients derive it exactly this way
            // from a base url, so a drift here would break one of the two paths.
            let host = api_url.strip_prefix("https://").unwrap();
            assert_eq!(ws_url, format!("wss://{host}/stream"));
            assert_eq!(network.ws_url(), ws_url);
        }
    }

    #[test]
    fn from_base_url_round_trips_every_deployment() {
        for (network, api_url, ws_url, _) in PROFILE_TABLE {
            assert_eq!(Network::from_base_url(api_url), Some(network));
            assert_eq!(Network::from_base_url(ws_url), Some(network));
        }
    }

    #[test]
    fn from_base_url_tolerates_scheme_case_path_port_and_slash() {
        let noisy = [
            "https://mainnet.zklighter.elliot.ai/",
            "https://MAINNET.ZKLIGHTER.ELLIOT.AI",
            "http://mainnet.zklighter.elliot.ai:8080/api/v1",
            "  https://mainnet.zklighter.elliot.ai  ",
            "mainnet.zklighter.elliot.ai",
            "wss://mainnet.zklighter.elliot.ai/stream",
            "https://mainnet.zklighter.elliot.ai./",
            "https://user:pass@mainnet.zklighter.elliot.ai",
        ];
        for url in noisy {
            assert_eq!(
                Network::from_base_url(url),
                Some(Network::Mainnet),
                "failed to resolve {url}"
            );
        }
    }

    #[test]
    fn host_separates_robinhood_testnet_from_testnet() {
        // The trap: identical chain id, different deployment. `from_chain_id` must
        // stay lossy (Testnet), and `from_base_url` must still be accurate.
        assert_eq!(
            Network::RobinhoodTestnet.chain_id(),
            Network::Testnet.chain_id()
        );
        assert_eq!(Network::from_chain_id(300), Some(Network::Testnet));
        assert_eq!(
            Network::from_base_url("https://api.rh-testnet.lighter.xyz"),
            Some(Network::RobinhoodTestnet)
        );
        assert_eq!(
            Network::from_base_url("https://testnet.zklighter.elliot.ai"),
            Some(Network::Testnet)
        );
        // Host matching is exact: neither prefix nor suffix matching may leak one
        // deployment into another.
        assert_eq!(
            Network::from_base_url("https://api.rh-testnet.lighter.xyz.evil.test"),
            None
        );
        assert_eq!(
            Network::from_base_url("https://api.rh.lighter.xyz.api.rh-testnet.lighter.xyz"),
            None
        );
    }

    #[test]
    fn from_name_round_trips_and_is_lenient() {
        for (network, ..) in PROFILE_TABLE {
            assert_eq!(Network::from_name(network.name()), Some(network));
        }
        // Python's profile table spells it with an underscore.
        assert_eq!(
            Network::from_name("robinhood_testnet"),
            Some(Network::RobinhoodTestnet)
        );
        assert_eq!(Network::from_name("RobinHood"), Some(Network::Robinhood));
        assert_eq!(
            Network::from_name("  ROBINHOOD-TESTNET "),
            Some(Network::RobinhoodTestnet)
        );
    }

    #[test]
    fn unknown_names_and_urls_are_none() {
        for name in ["", "devnet", "main", "mainnet2", "localhost"] {
            assert_eq!(Network::from_name(name), None, "name {name:?}");
        }
        for url in [
            "",
            "   ",
            "http://localhost:8080",
            "https://example.com",
            "https://mainnet.zklighter.elliot.ai.evil.test",
            "[::1]:8080",
            "://",
        ] {
            assert_eq!(Network::from_base_url(url), None, "url {url:?}");
        }
    }
}
