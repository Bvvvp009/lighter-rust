//! Offline tests for the WebSocket trading client.
//!
//! Every test runs against a mock server that lives in this process: a real
//! [`tokio::net::TcpListener`] upgraded with [`tokio_tungstenite::accept_async`], speaking the
//! same JSON frames the exchange does. No network, no credentials, no live Lighter host — the
//! signing key is a throwaway Anvil key.
//!
//! The module is imported from the crate root, exactly as a consumer imports it, so these tests
//! fail to compile if anything the client needs is not actually public.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use signer::{KeyManager, SigningPool};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use api_client::nonce::NonceAllocator;
use api_client::signer_client::SignerClient;
use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use api_client::ws_order_client::{WsOrderClient, WsOrderError, WsOrderSettings, MAX_BATCH_TXS};
use api_client::ws_trade_client::{WsTradeClient, WsTradeError};

/// Throwaway Anvil account #0 key — the same one the rest of the repo's offline tests use.
const TEST_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const ACCOUNT_INDEX: i64 = 3_616_816;
const API_KEY_INDEX: u8 = 4;
/// A fixed expiry keeps the signed JSON deterministic, so two signings can be compared byte for
/// byte (`expired_at == 0` would mean "now + default", which moves with the wall clock).
const EXPIRED_AT: i64 = 1_700_000_000_000;
/// A fixed, non-zero order expiry: good-till-time orders require one (`0` is only legal for
/// immediate-or-cancel), and a constant keeps the signed payload reproducible.
const ORDER_EXPIRY: i64 = 1_700_003_600_000;

// ─────────────────────────────────────────────────────────────────────────
// Mock Lighter WebSocket endpoint
// ─────────────────────────────────────────────────────────────────────────

/// What the mock server does with one inbound message.
#[derive(Default)]
struct Step {
    /// Frames to send back.
    msgs: Vec<Value>,
    /// Close the socket after acting on this message.
    close: bool,
}

impl Step {
    fn reply(value: Value) -> Self {
        Self {
            msgs: vec![value],
            ..Self::default()
        }
    }

    fn close_after_receiving() -> Self {
        Self {
            close: true,
            ..Self::default()
        }
    }
}

type Received = Arc<StdMutex<Vec<Value>>>;

/// Start a mock Lighter WebSocket endpoint and return its URL plus every frame it received.
async fn start_mock(
    handler: impl Fn(&Value, usize) -> Step + Send + Sync + 'static,
) -> (String, Received) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let address = listener.local_addr().expect("mock address");
    let url = format!("ws://{address}");
    let received: Received = Arc::new(StdMutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let received_for_task = received.clone();

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(websocket) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        let (mut sink, mut read) = websocket.split();

        // Replies go through a writer task so the read loop never blocks on a write.
        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Message>();
        let writer = tokio::spawn(async move {
            while let Some(message) = writer_rx.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
        });

        let mut index = 0usize;
        while let Some(Ok(message)) = read.next().await {
            let Message::Text(text) = message else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            received_for_task
                .lock()
                .expect("lock received")
                .push(value.clone());

            let step = handler(&value, index);
            index += 1;
            for message in step.msgs {
                let _ = writer_tx.send(Message::Text(message.to_string()));
            }
            if step.close {
                break;
            }
        }

        drop(writer_tx);
        let _ = writer.await;
    });

    (url, received)
}

fn frames_of(received: &Received, kind: &str) -> Vec<Value> {
    received
        .lock()
        .expect("lock received")
        .iter()
        .filter(|value| value["type"] == json!(kind))
        .cloned()
        .collect()
}

fn received_count(received: &Received) -> usize {
    received.lock().expect("lock received").len()
}

fn sent_id(value: &Value) -> String {
    value["data"]["id"].as_str().unwrap_or_default().to_string()
}

/// Decode `data.tx_infos` (a JSON **string** holding an array of JSON **strings**) from a request
/// frame — the double encoding the exchange requires, decoded the way the server does.
fn frame_batch_infos(frame: &Value) -> Vec<Value> {
    let text = frame["data"]["tx_infos"]
        .as_str()
        .unwrap_or_else(|| panic!("data.tx_infos must be a JSON string: {frame}"));
    let infos: Vec<String> =
        serde_json::from_str(text).expect("data.tx_infos must parse as an array of strings");
    infos
        .iter()
        .map(|text| {
            serde_json::from_str::<Value>(text).expect("each element must parse to the signed tx")
        })
        .collect()
}

/// The nonces of a submitted batch, in input order.
fn frame_batch_nonces(frame: &Value) -> Vec<i64> {
    frame_batch_infos(frame)
        .iter()
        .map(|info| info["Nonce"].as_i64().unwrap_or_default())
        .collect()
}

/// A verified `jsonapi/sendtx` success reply: `tx_hash` is a **string**. The nonce that was actually
/// submitted becomes the hash, so a test can see which nonce went out and what the reply carried.
fn single_reply(value: &Value) -> Value {
    let nonce = value["data"]["tx_info"]["Nonce"]
        .as_i64()
        .unwrap_or_default();
    json!({
        "code": 200,
        "id": sent_id(value),
        "predicted_execution_time_ms": 1_796_318_742_512i64,
        "remaining_send_tx": 4_999,
        "tx_hash": format!("0x{nonce:x}"),
        "type": "jsonapi/sendtx",
    })
}

/// A verified `jsonapi/sendtxbatch` success reply: **one** message for the whole batch, `tx_hash`
/// an **array in input order** (derived from each transaction's nonce, so position is observable).
fn batch_reply(value: &Value) -> Value {
    let hashes = frame_batch_nonces(value)
        .into_iter()
        .map(|nonce| format!("0x{nonce:x}"))
        .collect::<Vec<_>>();
    json!({
        "code": 200,
        "id": sent_id(value),
        "predicted_execution_time_ms": 1_796_318_862_115i64,
        "remaining_send_tx": 4_999,
        "tx_hash": hashes,
        "type": "jsonapi/sendtxbatch",
        "volume_quota_remaining": 1_148,
    })
}

fn batch_infos(received: &Received) -> Vec<Value> {
    let frames = frames_of(received, "jsonapi/sendtxbatch");
    assert_eq!(frames.len(), 1, "a batch must be exactly one frame");
    frame_batch_infos(&frames[0])
}

// ─────────────────────────────────────────────────────────────────────────
// Fixtures
// ─────────────────────────────────────────────────────────────────────────

fn test_signer() -> SignerClient {
    SignerClient::new(TEST_KEY, ACCOUNT_INDEX, API_KEY_INDEX, CHAIN_ID_MAINNET)
        .expect("the throwaway test key must parse")
}

/// A valid create-order transaction with a fixed expiry, so signing is reproducible.
fn order(client_order_index: i64) -> CreateOrderTx {
    let mut tx = CreateOrderTx::new(
        0, // market index
        client_order_index,
        100,     // base amount
        203_900, // price
        false,   // buy
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false, // not reduce-only
        0,     // no trigger price
        ORDER_EXPIRY,
    );
    tx.common.expired_at = EXPIRED_AT;
    tx
}

fn orders(count: usize) -> Vec<CreateOrderTx> {
    (0..count).map(|index| order(index as i64 + 1)).collect()
}

/// What `SignerClient::sign_tx` renders for this exact tx at this nonce.
fn expected_json(client_order_index: i64, nonce: i64) -> String {
    let signed = test_signer()
        .sign_tx(&mut order(client_order_index), nonce)
        .expect("signing must succeed");
    json_text(&signed)
}

fn json_text(value: &Value) -> String {
    serde_json::to_string(value).expect("serialises")
}

// ─────────────────────────────────────────────────────────────────────────
// Single-transaction path
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn single_send_is_byte_identical_to_sign_tx() {
    let (url, received) = start_mock(|value, _| Step::reply(single_reply(value))).await;
    let nonces = Arc::new(NonceAllocator::seeded(1_000));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    let accepted = trade
        .send(&mut order(1))
        .await
        .expect("the order is accepted");

    assert_eq!(
        accepted.tx_hash,
        vec!["0x3e8".to_string()],
        "the ack must carry the hash of nonce 1000 (0x3e8), i.e. the reserved nonce was sent"
    );
    assert_eq!(accepted.remaining_send_tx, Some(4_999));
    assert_eq!(
        nonces.peek(),
        Some(1_001),
        "a single send consumes exactly one nonce"
    );

    let frames = frames_of(&received, "jsonapi/sendtx");
    assert_eq!(frames.len(), 1, "one transaction is one frame");
    assert_eq!(frames[0]["data"]["tx_type"], json!(14));
    assert_eq!(
        json_text(&frames[0]["data"]["tx_info"]),
        expected_json(1, 1_000),
        "the inline path must render exactly what SignerClient::sign_tx renders"
    );
}

#[tokio::test]
async fn single_send_never_routes_through_the_pool() {
    let (url, received) = start_mock(|value, _| Step::reply(single_reply(value))).await;
    // The pool is built from a DIFFERENT key on purpose: if the single-transaction path ever went
    // through it (instead of signing inline with the client's own key), the signature would be over
    // the wrong key and the submitted bytes would no longer match `sign_tx`.
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        Arc::new(NonceAllocator::seeded(70)),
    )
    .with_pool(Arc::new(SigningPool::new(KeyManager::generate_ecdsa(), 2)));
    assert!(trade.pool().is_some(), "the pool is attached");

    trade
        .send(&mut order(1))
        .await
        .expect("the order is accepted");

    let frames = frames_of(&received, "jsonapi/sendtx");
    assert_eq!(frames.len(), 1);
    assert_eq!(
        json_text(&frames[0]["data"]["tx_info"]),
        expected_json(1, 70),
        "one transaction is signed inline on the calling thread, never by the pool"
    );
}

#[tokio::test]
async fn send_with_nonce_uses_the_supplied_nonce_and_only_raises_the_mark() {
    let (url, received) = start_mock(|value, _| Step::reply(single_reply(value))).await;
    let nonces = Arc::new(NonceAllocator::seeded(100));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    let accepted = trade
        .send_with_nonce(&mut order(1), 101)
        .await
        .expect("the order is accepted");
    assert_eq!(
        accepted.tx_hash,
        vec!["0x65".to_string()],
        "the ack proves nonce 101 (0x65) was the one submitted"
    );
    assert_eq!(
        nonces.peek(),
        Some(102),
        "an explicit nonce is not consumed, but the mark must move past it"
    );

    let frames = frames_of(&received, "jsonapi/sendtx");
    assert_eq!(frames.len(), 1);
    assert_eq!(
        json_text(&frames[0]["data"]["tx_info"]),
        expected_json(1, 101),
        "an explicit nonce must be signed exactly as it was supplied"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Batch path
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn batch_nonces_are_contiguous_and_start_where_the_allocator_said() {
    let (url, received) = start_mock(|value, _| Step::reply(batch_reply(value))).await;
    let nonces = Arc::new(NonceAllocator::seeded(500));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    let accepted = trade
        .send_batch(&mut orders(3))
        .await
        .expect("the batch is accepted");

    assert_eq!(
        accepted.tx_hash,
        vec![
            "0x1f4".to_string(),
            "0x1f5".to_string(),
            "0x1f6".to_string()
        ],
        "tx_hash[i] is the hash of the i-th nonce of the block (500, 501, 502), in input order"
    );
    assert_eq!(
        accepted.volume_quota_remaining,
        Some(1_148),
        "batch acks carry the volume quota when the account has one"
    );
    assert_eq!(
        nonces.peek(),
        Some(503),
        "the whole block must be consumed exactly once"
    );

    let infos = batch_infos(&received);
    assert_eq!(infos.len(), 3);
    for (index, info) in infos.iter().enumerate() {
        assert_eq!(
            json_text(info),
            expected_json(index as i64 + 1, 500 + index as i64),
            "slot {index} must be signed with nonce {} exactly as sign_tx would",
            500 + index as i64
        );
    }
}

#[tokio::test]
async fn pooled_batch_output_matches_sequential_byte_for_byte() {
    let batch_handler = |value: &Value, _: usize| Step::reply(batch_reply(value));
    let (sequential_url, sequential_received) = start_mock(batch_handler).await;
    let (pooled_url, pooled_received) = start_mock(batch_handler).await;

    let sequential = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(sequential_url)
            .await
            .expect("connects"),
        Arc::new(NonceAllocator::seeded(900)),
    );
    let pooled = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(pooled_url).await.expect("connects"),
        Arc::new(NonceAllocator::seeded(900)),
    )
    .with_pool(Arc::new(SigningPool::new(
        KeyManager::from_hex(TEST_KEY).expect("test key"),
        2,
    )));
    assert!(pooled.pool().is_some(), "the pool must be attached");
    assert!(
        sequential.pool().is_none(),
        "the sequential client must sign inline"
    );

    let mut inline_batch = orders(4);
    let mut pooled_batch = orders(4);
    sequential
        .send_batch(&mut inline_batch)
        .await
        .expect("sequential batch is accepted");
    pooled
        .send_batch(&mut pooled_batch)
        .await
        .expect("pooled batch is accepted");

    let inline_infos = batch_infos(&sequential_received);
    let pooled_infos = batch_infos(&pooled_received);
    assert_eq!(inline_infos.len(), 4);
    assert_eq!(pooled_infos.len(), 4);
    for (index, (inline, pooled)) in inline_infos.iter().zip(&pooled_infos).enumerate() {
        assert_eq!(
            json_text(pooled),
            json_text(inline),
            "slot {index}: the pool must not change a single byte of what is submitted"
        );
    }
    // And both must agree with the offline signer, slot for slot.
    for (index, info) in pooled_infos.iter().enumerate() {
        assert_eq!(
            json_text(info),
            expected_json(index as i64 + 1, 900 + index as i64)
        );
    }
}

#[tokio::test]
async fn one_batch_reply_covers_the_whole_batch_in_input_order() {
    // The exchange answers a batch with ONE message whose `tx_hash` is an array in input order; the
    // old code waited for N messages and re-derived the order from nonces.
    let (url, received) = start_mock(|value, _| Step::reply(batch_reply(value))).await;
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        Arc::new(NonceAllocator::seeded(7)),
    );

    let accepted = trade
        .send_batch(&mut orders(3))
        .await
        .expect("one reply answers the batch");
    assert_eq!(
        frames_of(&received, "jsonapi/sendtxbatch").len(),
        1,
        "a batch must be one frame, not one per transaction"
    );
    assert_eq!(
        accepted.tx_hash,
        vec!["0x7".to_string(), "0x8".to_string(), "0x9".to_string()],
        "each position must carry the hash of the transaction submitted in that position"
    );
    assert_eq!(trade.ws().pending_requests(), 0);
}

#[tokio::test]
async fn empty_and_oversized_batches_are_rejected_before_reserving_nonces() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let nonces = Arc::new(NonceAllocator::seeded(4));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    let mut empty: Vec<CreateOrderTx> = Vec::new();
    let error = trade
        .send_batch(&mut empty)
        .await
        .expect_err("an empty batch must be rejected");
    assert!(
        matches!(
            error,
            WsTradeError::BatchSize {
                got: 0,
                max: MAX_BATCH_TXS
            }
        ),
        "got {error:?}"
    );
    assert!(error.is_retryable());
    assert!(!error.may_have_executed());
    assert_eq!(
        nonces.peek(),
        Some(4),
        "a rejected batch must not reserve nonces"
    );

    let mut oversized = orders(MAX_BATCH_TXS + 1);
    let error = trade
        .send_batch(&mut oversized)
        .await
        .expect_err("a 51-transaction batch must be rejected");
    assert!(
        matches!(
            error,
            WsTradeError::BatchSize {
                got,
                max: MAX_BATCH_TXS
            } if got == MAX_BATCH_TXS + 1
        ),
        "got {error:?}"
    );
    assert_eq!(
        nonces.peek(),
        Some(4),
        "an oversized batch must not reserve nonces either"
    );
    assert_eq!(received_count(&received), 0, "nothing may reach the wire");
}

// ─────────────────────────────────────────────────────────────────────────
// Failure classification: never resubmit what may have executed
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn timeout_reports_may_have_executed_and_is_never_resent() {
    // The server accepts the frame and never answers.
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let ws = WsOrderSettings::default()
        .with_timeout(Duration::from_millis(80))
        .connect(url)
        .await
        .expect("connects");
    let nonces = Arc::new(NonceAllocator::seeded(50));
    let trade = WsTradeClient::new(test_signer(), ws, nonces.clone());

    let error = trade
        .send(&mut order(1))
        .await
        .expect_err("the reply never arrives");
    assert!(
        error.may_have_executed(),
        "a timed-out submission may have executed: {error:?}"
    );
    assert!(
        !error.is_retryable(),
        "a frame that reached the wire is never retryable: {error:?}"
    );
    assert!(
        matches!(error, WsTradeError::Transport(WsOrderError::Timeout { .. })),
        "got {error:?}"
    );
    assert_eq!(
        nonces.peek(),
        None,
        "an ambiguous failure must invalidate the nonce view so the next send re-seeds"
    );

    // Give a resend every chance to appear before asserting that there was none.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        frames_of(&received, "jsonapi/sendtx").len(),
        1,
        "a transmitted submission must never be resent"
    );
    assert_eq!(trade.ws().pending_requests(), 0);
}

#[tokio::test]
async fn disconnect_reports_may_have_executed_and_is_never_resent() {
    let (url, received) = start_mock(|_, _| Step::close_after_receiving()).await;
    let nonces = Arc::new(NonceAllocator::seeded(51));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    let error = trade
        .send(&mut order(1))
        .await
        .expect_err("the socket drops after the frame is written");
    assert!(
        error.may_have_executed(),
        "a dropped socket leaves the outcome unknown: {error:?}"
    );
    assert!(!error.is_retryable(), "got {error:?}");
    assert!(
        matches!(
            error,
            WsTradeError::Transport(WsOrderError::Disconnected(_))
        ),
        "got {error:?}"
    );
    assert_eq!(nonces.peek(), None, "the nonce view must be discarded");

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        frames_of(&received, "jsonapi/sendtx").len(),
        1,
        "a transmitted submission must never be resent"
    );
}

#[tokio::test]
async fn seed_source_reseeds_after_the_nonce_view_is_invalidated() {
    let (url, received) = start_mock(|value, _| Step::reply(single_reply(value))).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let fetches = calls.clone();

    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        Arc::new(NonceAllocator::new()),
    )
    .with_seed_source(move || {
        let fetches = fetches.clone();
        async move {
            // Stand-in for `GET /api/v1/nextNonce`: a different but increasing value per call, so a
            // re-seed is visible in the submitted nonce.
            let call = fetches.fetch_add(1, Ordering::SeqCst) as i64;
            Ok(200 + call * 10)
        }
    });
    assert_eq!(trade.signer().account_index(), ACCOUNT_INDEX);

    trade
        .send(&mut order(1))
        .await
        .expect("seeded from the source");
    assert_eq!(trade.nonces().peek(), Some(201));

    // After an invalidation the next reservation must ask again instead of reusing a value that may
    // already belong to a transmitted transaction.
    trade.nonces().invalidate();
    trade
        .send(&mut order(2))
        .await
        .expect("re-seeded from the source");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "each seed must be a fresh fetch, not a cached value"
    );
    assert_eq!(trade.nonces().peek(), Some(211));

    let frames = frames_of(&received, "jsonapi/sendtx");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["data"]["tx_info"]["Nonce"], json!(200));
    assert_eq!(frames[1]["data"]["tx_info"]["Nonce"], json!(210));
}

#[tokio::test]
async fn pre_send_failure_burns_the_nonce_without_resending_or_invalidating() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let nonces = Arc::new(NonceAllocator::seeded(20));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    // A shut-down transport can never transmit, so this failure is provably pre-send.
    trade.ws().shutdown();

    let error = trade
        .send(&mut order(1))
        .await
        .expect_err("a shut-down client cannot submit");
    assert!(
        error.is_retryable(),
        "nothing was transmitted, so a resend cannot duplicate: {error:?}"
    );
    assert!(!error.may_have_executed(), "got {error:?}");
    assert!(
        matches!(error, WsTradeError::Transport(WsOrderError::Shutdown)),
        "got {error:?}"
    );
    assert_eq!(
        nonces.peek(),
        Some(21),
        "the reserved nonce is burned and cannot be rolled back — the documented gap"
    );
    assert_eq!(received_count(&received), 0, "nothing reached the wire");
}

#[tokio::test]
async fn unseeded_allocator_without_a_seed_source_fails_loudly() {
    let (url, received) = start_mock(|value, _| Step::reply(single_reply(value))).await;
    let nonces = Arc::new(NonceAllocator::new());
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(url).await.expect("connects"),
        nonces.clone(),
    );

    let error = trade
        .send(&mut order(1))
        .await
        .expect_err("an unseeded allocator has no nonce to hand out");
    assert!(matches!(error, WsTradeError::Nonce(_)), "got {error:?}");
    assert!(
        error.is_retryable(),
        "nothing was signed or transmitted: {error:?}"
    );
    assert!(!error.may_have_executed());
    assert_eq!(nonces.peek(), None);
    assert_eq!(received_count(&received), 0, "nothing reached the wire");
}

#[test]
fn client_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WsTradeClient>();
    // The shape a trading loop actually shares across tasks.
    assert_send_sync::<Arc<WsTradeClient>>();
    assert_send_sync::<WsTradeError>();
}
