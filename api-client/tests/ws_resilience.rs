//! Reconnect-loop semantics, tested without a network.
//!
//! The WebSocket server is never contacted: the URL points at a closed local port,
//! so every connect attempt fails immediately. That still exercises the parts that
//! matter for an always-on trading stream — the attempt budget, backoff, and
//! shutdown — which are exactly the parts that are hard to test against a live
//! server and easy to get wrong.

use std::time::{Duration, Instant};

use api_client::websocket::{ReconnectPolicy, WebSocketClient, WsMessage};

fn closed_port_client() -> WebSocketClient {
    // Port 1 is reserved and never listening; connect fails without a network.
    WebSocketClient::new("ws://127.0.0.1:1/ws".to_string(), None)
}

fn fast_policy(max_attempts: u32) -> ReconnectPolicy {
    ReconnectPolicy {
        max_attempts: Some(max_attempts),
        base_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(20),
        read_idle_timeout: Some(Duration::from_secs(5)),
    }
}

#[tokio::test]
async fn gives_up_after_max_attempts() {
    let client = closed_port_client();
    let mut rx = client
        .connect_resilient(fast_policy(2))
        .await
        .expect("spawns a reconnect loop");

    let mut reconnect_notices = 0;
    let mut exhausted = false;
    while let Some(message) = rx.recv().await {
        match message {
            WsMessage::Reconnecting(_) => reconnect_notices += 1,
            WsMessage::Error(text) if text.contains("exhausted") => {
                exhausted = true;
                break;
            }
            _ => {}
        }
    }

    assert!(exhausted, "the loop must report that it stopped trying");
    assert!(
        reconnect_notices >= 1,
        "a failing connect must be announced as a reconnect attempt"
    );
}

#[tokio::test]
async fn shutdown_stops_the_loop() {
    let client = closed_port_client();
    // Retry-forever would never stop on its own, so a clean ending here proves
    // shutdown is what stopped it rather than an exhausted budget.
    let policy = ReconnectPolicy {
        max_attempts: None,
        ..fast_policy(0)
    };

    let mut rx = client.connect_resilient(policy).await.expect("spawns");
    // Let it fail at least once, so the loop is demonstrably running.
    let _ = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;

    client.shutdown();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "shutdown did not stop the reconnect loop"
        );
        match tokio::time::timeout(remaining, rx.recv()).await {
            // The channel closing is how the loop signals that it exited.
            Ok(None) | Err(_) if rx.is_closed() => break,
            Ok(None) => break,
            Ok(Some(_)) => continue,
            Err(_) => {
                assert!(rx.is_closed(), "shutdown did not stop the reconnect loop");
                break;
            }
        }
    }
}

#[tokio::test]
async fn shutdown_is_sticky() {
    let client = closed_port_client();
    client.shutdown();

    // A shut-down client must not start a new loop; it should report nothing and
    // end, rather than reconnecting behind the caller's back.
    let mut rx = client
        .connect_resilient(fast_policy(3))
        .await
        .expect("spawns");
    let first = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await;
    assert!(
        matches!(first, Ok(None) | Err(_)),
        "a shut-down client must not reconnect, got {first:?}"
    );
}

#[tokio::test]
async fn default_policy_detects_dead_sockets() {
    // A registered-stream client that never notices a dead socket is the failure
    // mode this guards; the default must not be `None`.
    let policy = ReconnectPolicy::default();
    assert_eq!(
        policy.read_idle_timeout,
        Some(Duration::from_secs(45)),
        "a silent socket must eventually be treated as dead"
    );
    assert!(policy.max_delay >= policy.base_delay);
}
