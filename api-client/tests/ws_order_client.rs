//! Offline tests for the WebSocket order-submission transport.
//!
//! Every test runs against a mock server that lives in this process: a real
//! [`tokio::net::TcpListener`] upgraded with
//! [`tokio_tungstenite::accept_async`], speaking the same JSON frames the
//! exchange does. No network, no credentials, no live Lighter host.
//!
//! The client is imported from the crate root, exactly as a consumer imports it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use api_client::ws_order_client::{WsOrderClient, WsOrderError, WsOrderPolicy, WsOrderSettings};

/// What the mock server does with one inbound message.
#[derive(Default)]
struct Step {
    /// Frames to send back.
    msgs: Vec<Value>,
    /// Close the socket after acting on this message.
    close: bool,
    /// Postpone the replies (spawned, so the read loop keeps serving other
    /// requests) or, when `close`, postpone the close itself (blocking).
    delay: Option<Duration>,
}

impl Step {
    fn reply(value: Value) -> Self {
        Self {
            msgs: vec![value],
            ..Self::default()
        }
    }

    fn close_after(delay: Option<Duration>) -> Self {
        Self {
            close: true,
            delay,
            ..Self::default()
        }
    }
}

type Received = Arc<StdMutex<Vec<Value>>>;

/// Start a mock Lighter WebSocket endpoint and return its URL plus every frame
/// it received (across reconnect cycles).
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
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let received = received_for_task.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let Ok(websocket) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut read) = websocket.split();

                // Replies are funneled through a writer task so a delayed reply
                // cannot block the read loop (that is what makes out-of-order
                // delivery testable).
                let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Message>();
                let writer = tokio::spawn(async move {
                    while let Some(message) = writer_rx.recv().await {
                        if sink.send(message).await.is_err() {
                            break;
                        }
                    }
                });

                let mut index = 0usize;
                loop {
                    let message = match read.next().await {
                        Some(Ok(message)) => message,
                        _ => break,
                    };
                    let Message::Text(text) = message else {
                        continue;
                    };
                    let Ok(value) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    received.lock().expect("lock received").push(value.clone());

                    let step = handler(&value, index);
                    index += 1;

                    match step.delay {
                        Some(delay) if !step.close => {
                            let writer_tx = writer_tx.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(delay).await;
                                for message in step.msgs {
                                    if writer_tx.send(Message::Text(message.to_string())).is_err() {
                                        return;
                                    }
                                }
                            });
                        }
                        other => {
                            for message in step.msgs {
                                let _ = writer_tx.send(Message::Text(message.to_string()));
                            }
                            if step.close {
                                if let Some(delay) = other {
                                    tokio::time::sleep(delay).await;
                                }
                                break;
                            }
                        }
                    }
                }

                drop(writer_tx);
                let _ = writer.await;
            });
        }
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

/// A verified `jsonapi/sendtx` success reply: `tx_hash` is a **string**.
fn single_ack(value: &Value, hash: &str) -> Value {
    json!({
        "code": 200,
        "id": sent_id(value),
        "predicted_execution_time_ms": 1_796_318_742_512i64,
        "remaining_send_tx": 4_999,
        "tx_hash": hash,
        "type": "jsonapi/sendtx",
    })
}

/// A verified `jsonapi/sendtxbatch` success reply: **one** message for the whole
/// batch, `tx_hash` an **array in input order**, plus `volume_quota_remaining`.
fn batch_ack(value: &Value, hashes: Vec<String>) -> Value {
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

/// A verified rejection: `error{code,message}` plus the echoed id, and **no**
/// `code` and **no** `tx_hash`. This is the shape that used to decode into an
/// all-defaults "accepted" order.
fn rejection(value: &Value, code: i64, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message }, "id": sent_id(value) })
}

/// Decode `data.tx_infos` the way the server does: a JSON string of JSON
/// strings, each of which parses to the signed transaction.
fn decoded_batch_infos(frame: &Value) -> Vec<Value> {
    let text = frame["data"]["tx_infos"]
        .as_str()
        .unwrap_or_else(|| panic!("data.tx_infos must be a JSON string: {frame}"));
    let infos: Vec<String> =
        serde_json::from_str(text).expect("data.tx_infos must parse as an array of strings");
    infos
        .iter()
        .map(|text| {
            serde_json::from_str::<Value>(text)
                .expect("each tx_infos element must parse to the signed transaction")
        })
        .collect()
}

/// Decode `data.tx_types`: a JSON string of a number array.
fn decoded_batch_types(frame: &Value) -> Vec<u8> {
    let text = frame["data"]["tx_types"]
        .as_str()
        .unwrap_or_else(|| panic!("data.tx_types must be a JSON string: {frame}"));
    serde_json::from_str(text).expect("data.tx_types must parse as [14, ..]")
}

fn sent_id(value: &Value) -> String {
    value["data"]["id"].as_str().unwrap_or_default().to_string()
}

// ─────────────────────────────────────────────────────────────────────────
// Single submissions
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn single_send_puts_id_inside_data_and_sends_tx_info_as_an_object() {
    let (url, received) = start_mock(|value, _| {
        let mut reply = single_ack(value, "0xabc");
        // The exchange adds fields over time; a stricter decode would fail here.
        reply["some_future_field"] = json!(true);
        Step::reply(reply)
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    assert!(client.is_connected());

    let ack = client
        .send_tx(14, json!({ "AccountIndex": 42, "Nonce": 9 }))
        .await
        .expect("reply is returned");

    assert_eq!(ack.tx_hash, vec!["0xabc".to_string()]);
    assert!(ack.has_hashes());
    assert!(
        ack.id.as_deref().is_some_and(|id| !id.is_empty()),
        "the echoed id must be preserved: {ack:?}"
    );
    assert_eq!(
        ack.predicted_execution_time_ms,
        Some(1_796_318_742_512),
        "a millisecond epoch timestamp is carried through unchanged"
    );
    assert_eq!(ack.remaining_send_tx, Some(4_999));
    assert_eq!(
        ack.volume_quota_remaining, None,
        "a single-transaction reply carries no volume quota"
    );
    assert_eq!(
        client.pending_requests(),
        0,
        "a completed request must not stay in the pending map"
    );

    let frames = frames_of(&received, "jsonapi/sendtx");
    assert_eq!(frames.len(), 1, "exactly one frame must be sent");
    let frame = &frames[0];
    assert!(
        frame.get("id").is_none(),
        "id must live inside `data`, never at the envelope top level: {frame}"
    );
    assert!(
        frame["data"]["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "data.id must be a non-empty correlation id: {frame}"
    );
    assert_eq!(frame["data"]["tx_type"], json!(14));
    assert!(
        frame["data"]["tx_info"].is_object(),
        "tx_info must be a parsed JSON object, not the REST string form: {frame}"
    );
    assert_eq!(frame["data"]["tx_info"]["Nonce"], json!(9));
}

#[tokio::test]
async fn string_tx_info_is_rejected_rather_than_sent() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderClient::connect(url).await.expect("connects");

    let error = client
        .send_tx(14, json!("{\"Nonce\":1}"))
        .await
        .expect_err("the REST string form must be rejected");
    assert!(
        matches!(error, WsOrderError::InvalidTxInfo(_)),
        "got {error:?}"
    );
    assert!(error.is_retryable());
    assert!(!error.may_have_executed());
    assert_eq!(received_count(&received), 0, "nothing may reach the wire");
    assert_eq!(client.pending_requests(), 0);
}

// ─────────────────────────────────────────────────────────────────────────
// Batches
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn batch_frame_sends_both_fields_as_double_encoded_json_strings() {
    // THE REGRESSION GUARD for the bug that broke live submission: `tx_types` and
    // `tx_infos` must be JSON *strings*, and every element of `tx_infos` must be
    // a JSON string of the signed transaction. Arrays drew
    // `30007 'tx_types' field not found`; a string of objects drew
    // `21501 invalid tx info`.
    let (url, received) =
        start_mock(|value, _| Step::reply(batch_ack(value, vec!["0xaa".into(), "0xbb".into()])))
            .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let ack = client
        .send_batch(vec![
            (14, json!({ "AccountIndex": 692_603, "Nonce": 100 })),
            (14, json!({ "AccountIndex": 692_603, "Nonce": 101 })),
        ])
        .await
        .expect("one reply answers the whole batch");

    assert_eq!(ack.tx_hash, vec!["0xaa".to_string(), "0xbb".to_string()]);
    assert_eq!(ack.volume_quota_remaining, Some(1_148));
    assert_eq!(client.pending_requests(), 0);

    let frames = frames_of(&received, "jsonapi/sendtxbatch");
    assert_eq!(frames.len(), 1, "a batch is one frame");
    let frame = &frames[0];
    assert!(frame.get("id").is_none(), "id belongs inside `data`");
    assert!(frame["data"]["id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));

    assert!(
        frame["data"]["tx_types"].is_string(),
        "tx_types must be a JSON string, not an array: {frame}"
    );
    assert_eq!(
        decoded_batch_types(frame),
        vec![14, 14],
        "tx_types must parse to [14,14]: {frame}"
    );

    assert!(
        frame["data"]["tx_infos"].is_string(),
        "tx_infos must be a JSON string, not an array: {frame}"
    );
    let infos = decoded_batch_infos(frame);
    assert_eq!(infos.len(), 2, "one signed transaction per submitted tx");
    for (index, info) in infos.iter().enumerate() {
        assert!(
            info.is_object(),
            "each tx_infos element must parse to the signed object, not stay a string: {info}"
        );
        assert_eq!(info["AccountIndex"], json!(692_603));
        assert_eq!(info["Nonce"], json!(100 + index as i64));
    }
}

#[tokio::test]
async fn one_batch_reply_maps_its_hash_array_to_input_order() {
    let (url, received) = start_mock(|value, _| {
        // The nonce of each submitted tx becomes its hash, so the mapping from
        // input position to result position is observable.
        let hashes = decoded_batch_infos(value)
            .iter()
            .map(|info| format!("0x{:x}", info["Nonce"].as_i64().unwrap_or_default()))
            .collect::<Vec<_>>();
        // ONE message, and that is all the server sends.
        Step::reply(batch_ack(value, hashes))
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let ack = client
        .send_batch(vec![
            (14, json!({ "Nonce": 1 })),
            (14, json!({ "Nonce": 2 })),
            (14, json!({ "Nonce": 3 })),
        ])
        .await
        .expect("a single reply is enough");

    assert_eq!(
        frames_of(&received, "jsonapi/sendtxbatch").len(),
        1,
        "a batch must be one frame, not one per transaction"
    );
    assert_eq!(
        ack.tx_hash,
        vec!["0x1".to_string(), "0x2".to_string(), "0x3".to_string()],
        "hashes are positional: tx_hash[i] belongs to the i-th submitted tx"
    );
    assert_eq!(client.pending_requests(), 0);
}

#[tokio::test]
async fn empty_batch_is_rejected_without_touching_the_socket() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderClient::connect(url).await.expect("connects");

    let error = client
        .send_batch(Vec::new())
        .await
        .expect_err("an empty batch must be rejected");
    match error {
        WsOrderError::InvalidBatchSize { got, max } => {
            assert_eq!(got, 0);
            assert_eq!(max, 50);
        }
        other => panic!("expected InvalidBatchSize, got {other:?}"),
    }
    assert!(error.is_retryable());
    assert!(!error.may_have_executed());
    assert_eq!(received_count(&received), 0);
}

#[tokio::test]
async fn oversized_batch_is_rejected_without_touching_the_socket() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderClient::connect(url).await.expect("connects");

    let batch = (0..51)
        .map(|index| (14, json!({ "Nonce": index })))
        .collect::<Vec<_>>();
    let error = client
        .send_batch(batch)
        .await
        .expect_err("51 transactions must be rejected");
    match error {
        WsOrderError::InvalidBatchSize { got, max } => {
            assert_eq!(got, 51);
            assert_eq!(max, 50);
        }
        other => panic!("expected InvalidBatchSize, got {other:?}"),
    }
    assert!(!error.may_have_executed());
    assert_eq!(received_count(&received), 0);
}

#[tokio::test]
async fn batch_of_the_maximum_size_is_accepted() {
    let (url, _received) = start_mock(|value, _| {
        let hashes = decoded_batch_infos(value)
            .iter()
            .map(|info| format!("0x{:x}", info["Nonce"].as_i64().unwrap_or_default()))
            .collect::<Vec<_>>();
        Step::reply(batch_ack(value, hashes))
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let batch = (0..50)
        .map(|index| (14, json!({ "Nonce": index })))
        .collect::<Vec<_>>();
    let ack = client.send_batch(batch).await.expect("50 is allowed");

    assert_eq!(ack.tx_hash.len(), 50);
    assert_eq!(
        ack.tx_hash,
        (0..50)
            .map(|index| format!("0x{index:x}"))
            .collect::<Vec<_>>()
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Correlation
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn out_of_order_replies_reach_the_right_caller() {
    let (url, _received) = start_mock(|value, _| {
        let hash = value["data"]["tx_info"]["Hash"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let step = Step::reply(single_ack(value, &hash));
        if hash == "first" {
            Step {
                delay: Some(Duration::from_millis(200)),
                ..step
            }
        } else {
            step
        }
    })
    .await;

    let client = Arc::new(WsOrderClient::connect(url).await.expect("connects"));
    let first = {
        let client = client.clone();
        tokio::spawn(async move { client.send_tx(14, json!({ "Hash": "first" })).await })
    };
    let second = {
        let client = client.clone();
        tokio::spawn(async move { client.send_tx(14, json!({ "Hash": "second" })).await })
    };

    let (first, second) = tokio::join!(first, second);
    let first = first.expect("join").expect("first reply");
    let second = second.expect("join").expect("second reply");
    assert_eq!(
        first.tx_hash,
        vec!["first".to_string()],
        "the delayed reply belongs to caller one"
    );
    assert_eq!(
        second.tx_hash,
        vec!["second".to_string()],
        "the fast reply belongs to caller two"
    );
    assert_eq!(client.pending_requests(), 0);
}

#[tokio::test]
async fn unrelated_inbound_messages_do_not_break_correlation() {
    let (url, _received) = start_mock(|value, _| Step {
        msgs: vec![
            json!({ "type": "connected", "session_id": "abc" }),
            json!({ "type": "ping" }),
            json!({ "type": "PONG", "timestamp": 1 }),
            json!({ "type": "subscribed/order_book", "channel": "order_book/0" }),
            json!({ "type": "update/order_book", "order_book": { "asks": [], "bids": [] } }),
            json!({ "id": "someone-elses-request", "hash": "0xbeef", "nonce": 1 }),
            json!({ "id": "someone-elses-request", "error": { "code": 21101, "message": "nope" } }),
            json!({ "type": "update/account_all", "account": 42, "trades": [] }),
            single_ack(value, "0xmine"),
        ],
        ..Step::default()
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let ack = client
        .send_tx(14, json!({ "Nonce": 5 }))
        .await
        .expect("the real reply is still delivered");

    assert_eq!(ack.tx_hash, vec!["0xmine".to_string()]);
    assert_eq!(client.pending_requests(), 0);
    assert!(
        client.is_connected(),
        "market data must not kill the socket"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Replies and rejections
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn single_tx_rejection_is_a_server_error_not_an_acceptance() {
    // The verified single-transaction rejection has NO `code` and NO `tx_hash`.
    // It used to deserialize into an all-defaults struct and be reported as a
    // successful order, which is the defect this test pins.
    let (url, received) =
        start_mock(|value, _| Step::reply(rejection(value, 21_104, "invalid nonce"))).await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let error = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("a rejection must never be reported as an acceptance");

    match &error {
        WsOrderError::Server { code, message } => {
            assert_eq!(code, "21104");
            assert!(
                message.contains("invalid nonce"),
                "the server message must survive: {message}"
            );
        }
        other => panic!("expected Server, got {other:?}"),
    }
    assert!(
        !error.may_have_executed(),
        "the exchange said it refused the tx, so it cannot have executed"
    );
    assert!(
        !error.is_retryable(),
        "a rejection is never advertised as safe to resend"
    );
    assert_eq!(client.pending_requests(), 0);
    assert_eq!(
        frames_of(&received, "jsonapi/sendtx").len(),
        1,
        "a rejected submission must not be resent"
    );
}

#[tokio::test]
async fn batch_rejection_is_a_server_error_not_an_acceptance() {
    let (url, received) =
        start_mock(|value, _| Step::reply(rejection(value, 21_501, "invalid tx info"))).await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let error = client
        .send_batch(vec![
            (14, json!({ "Nonce": 1 })),
            (14, json!({ "Nonce": 2 })),
        ])
        .await
        .expect_err("a batch rejection must never be reported as success");

    match &error {
        WsOrderError::Server { code, message } => {
            assert_eq!(code, "21501");
            assert!(message.contains("invalid tx info"), "got {message}");
        }
        other => panic!("expected Server, got {other:?}"),
    }
    assert!(!error.may_have_executed());
    assert!(!error.is_retryable());
    assert_eq!(
        frames_of(&received, "jsonapi/sendtxbatch").len(),
        1,
        "a rejected batch must not be resent"
    );
}

#[tokio::test]
async fn a_non_200_code_is_a_server_error() {
    let (url, _received) = start_mock(|value, _| {
        Step::reply(json!({
            "code": 30_007,
            "id": sent_id(value),
            "error": "Invalid Data:  'tx_types' field not found",
        }))
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let error = client
        .send_batch(vec![(14, json!({ "Nonce": 1 }))])
        .await
        .expect_err("code != 200 is a rejection");

    match &error {
        WsOrderError::Server { code, message } => {
            assert_eq!(code, "30007");
            assert!(message.contains("tx_types"), "got {message}");
        }
        other => panic!("expected Server, got {other:?}"),
    }
    assert!(!error.may_have_executed());
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn code_200_without_a_tx_hash_is_not_an_acceptance() {
    // Decided in `send_tx`: every verified live success carried a hash, and the
    // hash is the only handle reconciliation has, so a 200 with no hash is an
    // unknown outcome rather than an acceptance.
    let (url, received) = start_mock(|value, _| {
        Step::reply(json!({
            "code": 200,
            "id": sent_id(value),
            "predicted_execution_time_ms": 1_796_318_742_512i64,
            "remaining_send_tx": 4_999,
            "type": "jsonapi/sendtx",
        }))
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let error = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("a hashless success is not usable as an acceptance");

    assert!(
        matches!(error, WsOrderError::UnexpectedReply(_)),
        "got {error:?}"
    );
    assert!(
        error.may_have_executed(),
        "the exchange answered 200, so the order may be live: reconcile"
    );
    assert!(!error.is_retryable());
    assert_eq!(
        frames_of(&received, "jsonapi/sendtx").len(),
        1,
        "a 200 reply still must not cause a resend"
    );
}

#[tokio::test]
async fn batch_reply_with_the_wrong_number_of_hashes_is_an_unexpected_reply() {
    // Position is the only link between input and reply, so a short array must
    // not be silently truncated into a wrong attribution.
    let (url, _received) =
        start_mock(|value, _| Step::reply(batch_ack(value, vec!["0xaa".into(), "0xbb".into()])))
            .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let error = client
        .send_batch(vec![
            (14, json!({ "Nonce": 1 })),
            (14, json!({ "Nonce": 2 })),
            (14, json!({ "Nonce": 3 })),
        ])
        .await
        .expect_err("2 hashes for 3 transactions is not attributable");

    assert!(
        matches!(error, WsOrderError::UnexpectedReply(_)),
        "got {error:?}"
    );
    assert!(error.may_have_executed());
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn a_reply_with_neither_code_nor_error_is_an_unexpected_reply() {
    let (url, _received) = start_mock(|value, _| {
        Step::reply(json!({ "id": sent_id(value), "type": "jsonapi/sendtx" }))
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let error = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("a frame that cannot be classified is not an acceptance");

    assert!(
        matches!(error, WsOrderError::UnexpectedReply(_)),
        "got {error:?}"
    );
    assert!(error.may_have_executed());
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn single_reply_accepts_tx_hash_as_an_array_too() {
    // Both forms occur on the wire, so both are accepted for either path.
    let (url, _received) = start_mock(|value, _| {
        Step::reply(json!({
            "code": 200,
            "id": sent_id(value),
            "tx_hash": ["0xonly"],
            "type": "jsonapi/sendtx",
        }))
    })
    .await;

    let client = WsOrderClient::connect(url).await.expect("connects");
    let ack = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect("one-element array is a valid single-tx ack");
    assert_eq!(ack.tx_hash, vec!["0xonly".to_string()]);
    assert_eq!(
        ack.predicted_execution_time_ms, None,
        "an absent field stays absent instead of becoming a bogus zero"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Failure handling
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn timeout_is_reported_as_outcome_unknown_and_leaves_no_pending_entry() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderClient::connect(url)
        .await
        .expect("connects")
        .with_timeout(Duration::from_millis(150));

    let error = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("no reply must time out");

    match &error {
        WsOrderError::Timeout { id, timeout } => {
            assert!(!id.is_empty(), "the timeout must name the request id");
            assert_eq!(*timeout, Duration::from_millis(150));
        }
        other => panic!("expected Timeout, got {other:?}"),
    }
    assert!(
        error.may_have_executed(),
        "a timed-out submission may already have executed"
    );
    assert!(
        !error.is_retryable(),
        "a timed-out submission must never be advertised as safe to resend"
    );
    assert_eq!(
        client.pending_requests(),
        0,
        "a timed-out request must not leak a pending entry"
    );
    assert_eq!(
        frames_of(&received, "jsonapi/sendtx").len(),
        1,
        "the frame is transmitted exactly once"
    );
}

#[tokio::test]
async fn a_cancelled_request_does_not_leak_a_pending_entry() {
    let (url, _received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderClient::connect(url).await.expect("connects");

    // The caller gives up before the reply arrives; the entry must still go.
    let abandoned = tokio::time::timeout(
        Duration::from_millis(100),
        client.send_tx(14, json!({ "Nonce": 1 })),
    )
    .await;
    assert!(abandoned.is_err(), "the caller's own timeout must fire");
    assert_eq!(
        client.pending_requests(),
        0,
        "a request cancelled mid-flight must not leak a pending entry"
    );
}

#[tokio::test]
async fn socket_close_makes_in_flight_requests_outcome_unknown_and_never_resends() {
    // Close only after the frame is on the wire, so the failure class is
    // unambiguously "transmitted, outcome unknown".
    let (url, received) =
        start_mock(|_, _| Step::close_after(Some(Duration::from_millis(20)))).await;

    let client = WsOrderClient::connect_resilient(url)
        .await
        .expect("connects");
    let error = client
        .send_tx(14, json!({ "Nonce": 7 }))
        .await
        .expect_err("a dropped socket must fail the request");

    assert!(
        matches!(error, WsOrderError::Disconnected(_)),
        "expected Disconnected, got {error:?}"
    );
    assert!(error.may_have_executed());
    assert!(!error.is_retryable());
    assert_eq!(client.pending_requests(), 0);

    // Give the (resilient) client every chance to do the wrong thing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        frames_of(&received, "jsonapi/sendtx").len(),
        1,
        "the client must never resend a submission on its own"
    );
    assert!(!client.is_connected());
}

#[tokio::test]
async fn a_silent_socket_is_treated_as_a_dead_connection() {
    // The mock accepts and never answers, so only the read-idle deadline can
    // end the wait; the request timeout is far longer.
    let (url, _received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderSettings::default()
        .with_policy(WsOrderPolicy {
            read_idle_timeout: Some(Duration::from_millis(150)),
            keepalive_interval: Duration::from_secs(30),
            ..WsOrderPolicy::default()
        })
        .with_timeout(Duration::from_secs(5))
        .connect(url)
        .await
        .expect("connects");

    let error = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("a silent socket must be treated as dead");

    assert!(
        matches!(error, WsOrderError::Disconnected(_)),
        "expected Disconnected, got {error:?}"
    );
    assert!(error.may_have_executed());
    assert!(!client.is_connected());
    assert_eq!(client.pending_requests(), 0);
}

#[tokio::test]
async fn shutdown_is_sticky_and_fails_later_submissions_as_never_transmitted() {
    let (url, received) = start_mock(|_, _| Step::default()).await;
    let client = WsOrderClient::connect(url).await.expect("connects");

    client.shutdown();
    assert!(
        !client.is_connected(),
        "a shut-down client has no live socket"
    );

    let error = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("a shut-down client must refuse to submit");
    assert!(matches!(error, WsOrderError::Shutdown), "got {error:?}");
    assert!(error.is_retryable());
    assert!(!error.may_have_executed());

    client.shutdown();
    let again = client
        .send_batch(vec![(14, json!({ "Nonce": 2 }))])
        .await
        .expect_err("shutdown is sticky");
    assert!(matches!(again, WsOrderError::Shutdown), "got {again:?}");
    assert_eq!(received_count(&received), 0, "nothing may reach the wire");
}

#[tokio::test]
async fn resilient_client_reconnects_and_serves_new_requests() {
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_in_handler = seen.clone();
    let (url, _received) = start_mock(move |value, _| {
        // Kill the first connection, then serve everything after it.
        if seen_in_handler.fetch_add(1, Ordering::SeqCst) == 0 {
            Step::close_after(Some(Duration::from_millis(20)))
        } else {
            Step::reply(single_ack(value, "0xafter-reconnect"))
        }
    })
    .await;

    let client = WsOrderClient::connect_resilient(url)
        .await
        .expect("connects");
    let first = client
        .send_tx(14, json!({ "Nonce": 1 }))
        .await
        .expect_err("the first connection dies");
    assert!(
        matches!(first, WsOrderError::Disconnected(_)),
        "got {first:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    while !client.is_connected() {
        assert!(
            Instant::now() < deadline,
            "the resilient client never reconnected"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let submitted = client
        .send_tx(14, json!({ "Nonce": 2 }))
        .await
        .expect("the reconnected socket serves new requests");
    assert_eq!(submitted.tx_hash, vec!["0xafter-reconnect".to_string()]);
}

#[tokio::test]
async fn default_policy_matches_the_established_resilience_rules() {
    let policy = WsOrderPolicy::default();
    assert_eq!(
        policy.read_idle_timeout,
        Some(Duration::from_secs(45)),
        "a silent socket must eventually be treated as dead"
    );
    assert_eq!(policy.keepalive_interval, Duration::from_secs(30));
    assert_eq!(policy.max_reconnect_attempts, Some(10));
    assert!(policy.max_reconnect_delay >= policy.base_reconnect_delay);
    assert_eq!(
        Duration::from_secs(10),
        api_client::ws_order_client::DEFAULT_REQUEST_TIMEOUT
    );
    assert_eq!(api_client::ws_order_client::MAX_BATCH_TXS, 50);
}

// ─────────────────────────────────────────────────────────────────────────
// Frame encoding — the SDK's own serializer, checked against `serde_json`
// ─────────────────────────────────────────────────────────────────────────

/// The hand-written encoder exists to keep a submit to one serialization pass.
/// That is only safe if it produces the same JSON `serde_json` would, so this
/// compares the two on a payload that exercises every escape branch: quote,
/// backslash, the five short escapes, a raw control character, a non-ASCII
/// character that must be passed through unescaped, and a solidus.
#[test]
fn single_frame_encodes_the_same_payload_as_serde_json() {
    let tx = json!({
        "AccountIndex": 692_603_i64,
        "ApiKeyIndex": 5,
        "Note": "quote \" back \\ nl \n tab \t bs \u{8} ff \u{c} cr \r esc \u{1} solidus / ünïcode ☃",
        "Sig": "AAECAwQ=",
    });

    let encoded = api_client::ws_order_client::encode_send_tx_frame("snd-1", 14, &tx)
        .expect("encodes an object");
    let reference = serde_json::to_string(&json!({
        "type": "jsonapi/sendtx",
        "data": { "id": "snd-1", "tx_type": 14, "tx_info": tx },
    }))
    .expect("serde_json encodes the same thing");

    // Same document, field for field: only object key order may differ.
    let parsed: Value = serde_json::from_str(&encoded).expect("valid JSON");
    assert_eq!(parsed["type"], json!("jsonapi/sendtx"));
    assert_eq!(parsed["data"]["id"], json!("snd-1"));
    assert_eq!(parsed["data"]["tx_type"], json!(14));
    assert_eq!(parsed["data"]["tx_info"], tx);
    assert_eq!(
        parsed,
        serde_json::from_str::<Value>(&reference).expect("valid JSON"),
        "the fast path and serde_json must agree on the document"
    );

    // And the payload text must be byte-identical to `serde_json`'s, not merely
    // equivalent: the exchange hashes what it receives, so a different escape
    // spelling would be a different payload.
    let expected_body = serde_json::to_string(&tx).expect("encodes");
    let start = encoded.find("\"tx_info\":").expect("tx_info is present") + "\"tx_info\":".len();
    assert_eq!(&encoded[start..encoded.len() - 2], expected_body);
}

#[test]
fn batch_frame_double_encodes_exactly_like_serde_json() {
    let tx = json!({
        "AccountIndex": 692_603_i64,
        "Note": "quote \" back \\ nl \n tab \t esc \u{1} / ünïcode",
        "Sig": "AAECAwQ=",
    });

    let encoded = api_client::ws_order_client::encode_send_tx_batch_frame(
        "snd-9",
        &[(14u8, tx.clone()), (15u8, tx.clone())],
    )
    .expect("encodes a batch");
    let parsed: Value = serde_json::from_str(&encoded).expect("valid JSON");

    assert_eq!(parsed["type"], json!("jsonapi/sendtxbatch"));
    assert_eq!(parsed["data"]["id"], json!("snd-9"));
    assert_eq!(
        parsed["data"]["tx_types"].as_str().expect("a string"),
        "[14,15]",
        "tx_types is a JSON string of the type array, not an array"
    );

    let infos = parsed["data"]["tx_infos"].as_str().expect("a string");
    let expected = serde_json::to_string(&vec![
        serde_json::to_string(&tx).expect("encodes"),
        serde_json::to_string(&tx).expect("encodes"),
    ])
    .expect("encodes the array of escaped texts");
    assert_eq!(
        infos, expected,
        "tx_infos must be the serde_json text of an array of JSON strings"
    );

    // `tx_infos` is a JSON array of JSON **strings** — that is the double
    // encoding the endpoint requires. Each element must parse, on its own, to
    // the transaction object.
    let inner: Vec<Value> = serde_json::from_str(infos).expect("parses to an array");
    assert_eq!(inner.len(), 2);
    let texts: Vec<&str> = inner
        .iter()
        .map(|element| element.as_str().expect("each element is a JSON string"))
        .collect();
    assert_eq!(texts.len(), 2);
    for text in texts {
        let object: Value = serde_json::from_str(text).expect("element parses to an object");
        assert_eq!(object, tx);
    }
}

#[test]
fn batch_frame_rejects_sizes_and_shapes_the_server_would_reject() {
    use api_client::ws_order_client::{encode_send_tx_batch_frame, WsOrderError};

    let tx = json!({ "AccountIndex": 1 });

    let empty = encode_send_tx_batch_frame("snd-1", &[]);
    assert!(matches!(
        empty,
        Err(WsOrderError::InvalidBatchSize { got: 0, max: 50 })
    ));

    let too_many: Vec<(u8, Value)> = (0..51).map(|_| (14u8, tx.clone())).collect();
    assert!(matches!(
        encode_send_tx_batch_frame("snd-1", &too_many),
        Err(WsOrderError::InvalidBatchSize { got: 51, max: 50 })
    ));

    // A JSON *string* where an object belongs is the REST-form mistake: it must
    // be refused here, not sent and refused by the exchange.
    let string_infos = vec![(14u8, json!("{\"AccountIndex\":1}"))];
    assert!(matches!(
        encode_send_tx_batch_frame("snd-1", &string_infos),
        Err(WsOrderError::InvalidTxInfo(_))
    ));
}

#[test]
fn single_frame_rejects_non_object_tx_info() {
    use api_client::ws_order_client::{encode_send_tx_frame, WsOrderError};

    for bad in [
        json!("{\"AccountIndex\":1}"),
        json!(null),
        json!([1, 2]),
        json!(true),
        json!(7),
    ] {
        assert!(
            matches!(
                encode_send_tx_frame("snd-1", 14, &bad),
                Err(WsOrderError::InvalidTxInfo(_))
            ),
            "expected a rejection for {bad}"
        );
    }
}
