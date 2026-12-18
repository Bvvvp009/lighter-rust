use crate::{LighterClient, Result, WebSocketClient};

/// Combined transport client that bundles REST and WebSocket clients.
///
/// - REST is handled by `LighterClient`
/// - WebSocket is handled by `WebSocketClient`
///
/// Signing remains available independently via `SignerClient`.
pub struct CombinedClient {
    pub rest: LighterClient,
    pub ws: WebSocketClient,
}

impl CombinedClient {
    /// Build a combined client and derive WS URL from `base_url`.
    ///
    /// Example:
    /// - `https://mainnet.zklighter.elliot.ai` -> `wss://mainnet.zklighter.elliot.ai/stream`
    pub fn new(
        base_url: String,
        private_key_hex: &str,
        account_index: i64,
        api_key_index: u8,
        chain_id: u32,
    ) -> Result<Self> {
        let rest = LighterClient::new(
            base_url.clone(),
            private_key_hex,
            account_index,
            api_key_index,
            chain_id,
        )?;
        let ws_url = Self::derive_ws_url(&base_url);
        let auth_token = Some(rest.create_auth_token(600)?);
        let ws = WebSocketClient::new(ws_url, auth_token);
        Ok(Self { rest, ws })
    }

    /// Build a combined client with explicit WebSocket URL.
    pub fn with_ws_url(
        base_url: String,
        ws_url: String,
        private_key_hex: &str,
        account_index: i64,
        api_key_index: u8,
        chain_id: u32,
    ) -> Result<Self> {
        let rest = LighterClient::new(
            base_url,
            private_key_hex,
            account_index,
            api_key_index,
            chain_id,
        )?;
        let auth_token = Some(rest.create_auth_token(600)?);
        let ws = WebSocketClient::new(ws_url, auth_token);
        Ok(Self { rest, ws })
    }

    /// Borrow REST client.
    pub fn rest(&self) -> &LighterClient {
        &self.rest
    }

    /// Borrow WebSocket client.
    pub fn ws(&self) -> &WebSocketClient {
        &self.ws
    }

    /// Consume and split into `(rest, ws)`.
    pub fn into_parts(self) -> (LighterClient, WebSocketClient) {
        (self.rest, self.ws)
    }

    /// Derive the stream URL from a REST base URL.
    ///
    /// The one implementation of this rule in the crate: `https` maps to `wss`,
    /// `http` to `ws`, and `/stream` is appended. Public so [`LighterClient::ws_url`]
    /// can expose the same derivation without rest clients and WebSocket clients
    /// drifting apart.
    pub fn derive_ws_url(base_url: &str) -> String {
        let base = base_url.trim_end_matches('/');
        if let Some(host) = base.strip_prefix("https://") {
            return format!("wss://{}/stream", host);
        }
        if let Some(host) = base.strip_prefix("http://") {
            return format!("ws://{}/stream", host);
        }
        format!("wss://{}/stream", base)
    }
}

#[cfg(test)]
mod tests {
    use super::CombinedClient;
    use crate::tx::constants::CHAIN_ID_MAINNET;

    /// A throwaway 40-byte Schnorr key; nothing here touches a network.
    const TEST_KEY: &str =
        "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

    #[test]
    fn derives_ws_url_from_https() {
        let got = CombinedClient::derive_ws_url("https://mainnet.zklighter.elliot.ai");
        assert_eq!(got, "wss://mainnet.zklighter.elliot.ai/stream");
    }

    #[test]
    fn derives_ws_url_from_http() {
        let got = CombinedClient::derive_ws_url("http://localhost:8080");
        assert_eq!(got, "ws://localhost:8080/stream");
    }

    #[test]
    fn derives_the_same_url_whatever_the_trailing_slash() {
        for base in [
            "https://mainnet.zklighter.elliot.ai",
            "https://mainnet.zklighter.elliot.ai/",
            "https://mainnet.zklighter.elliot.ai//",
        ] {
            assert_eq!(
                CombinedClient::derive_ws_url(base),
                "wss://mainnet.zklighter.elliot.ai/stream",
                "base {base}"
            );
        }
    }

    /// Building the combined client must not require a reachable host: the only
    /// work it does is load the key and mint an auth token locally. If that ever
    /// starts making a request, this test hangs instead of a live run failing.
    #[test]
    fn builds_from_a_base_url_and_carries_an_auth_token() {
        let combined = CombinedClient::new(
            "https://mainnet.zklighter.elliot.ai".to_string(),
            TEST_KEY,
            692_603,
            5,
            CHAIN_ID_MAINNET,
        )
        .expect("builds offline");

        assert_eq!(
            combined.ws().url(),
            "wss://mainnet.zklighter.elliot.ai/stream"
        );
        assert!(
            combined.ws().has_auth_token(),
            "the WS client must carry a minted token for private channels"
        );
        // REST and WS must never disagree about the deployment.
        assert_eq!(combined.rest().ws_url(), combined.ws().url());
        assert_eq!(combined.rest().chain_id(), CHAIN_ID_MAINNET);
        assert_eq!(combined.rest().account_index(), 692_603);
        assert_eq!(combined.rest().api_key_index(), 5);
    }

    #[test]
    fn an_explicit_ws_url_wins_over_the_derived_one() {
        let combined = CombinedClient::with_ws_url(
            "http://127.0.0.1:8080".to_string(),
            "ws://127.0.0.1:9001/custom".to_string(),
            TEST_KEY,
            1,
            0,
            CHAIN_ID_MAINNET,
        )
        .expect("builds offline");

        assert_eq!(combined.ws().url(), "ws://127.0.0.1:9001/custom");
        assert!(combined.ws().has_auth_token());
    }

    #[test]
    fn into_parts_returns_both_clients() {
        let combined = CombinedClient::new(
            "http://127.0.0.1:8080".to_string(),
            TEST_KEY,
            1,
            0,
            CHAIN_ID_MAINNET,
        )
        .expect("builds offline");
        let (rest, ws) = combined.into_parts();
        assert_eq!(rest.account_index(), 1);
        assert_eq!(ws.url(), "ws://127.0.0.1:8080/stream");
    }
}
