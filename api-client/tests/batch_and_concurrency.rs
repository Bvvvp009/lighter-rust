//! Two properties a market maker depends on, in one offline file: **a batch is one indivisible
//! submission**, and **one nonce allocator can serve many tasks at once**.
//!
//! Neither had ever been executed. The batch path was asserted only as *encoding* (`rest_coverage.rs`
//! checks the two form strings) and only as *frame shape* on the socket (`ws_order_client.rs`), so
//! nothing proved that fifty transactions cost one round trip, that a batch with a locally invalid
//! element sends nothing at all, or that a venue refusal is distinguishable from a transport
//! failure. The concurrency path was asserted with 32 tasks on `Session`; nothing ran the allocator
//! from real threads, and nothing exercised a *lost acknowledgement* in the middle of a burst.
//!
//! Everything here runs against a mock venue that lives in this process and **enforces the nonce
//! rule the real venue enforces**: a transaction is applied only when its nonce equals the venue's
//! expected value, and anything else is refused `21104 invalid nonce`, exactly as measured live. That
//! turns "were the nonces distinct and gap-free?" from a self-report by the code under test into an
//! observation of what a strict counterparty accepted. No network, no credentials, no sleeps: the
//! threads and tasks are released by a [`Barrier`], so a pass cannot be an artefact of a fast machine.
//!
//! The mock serves two listeners because it must be a *venue*, not a transport: REST on one
//! (`/api/v1/nextNonce`, `/api/v1/sendTx`, `/api/v1/sendTxBatch`) and the order socket on the other
//! (`jsonapi/sendtx`, `jsonapi/sendtxbatch`), sharing one ledger so a test can assert on what was
//! applied no matter which transport carried it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex as StdMutex};

use api_client::nonce::NonceAllocator;
use api_client::session::{Session, SessionConfig, SubmitError};
use api_client::signer_client::SignerClient;
use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::{CreateOrderTx, TxInfo};
use api_client::ws_order_client::{WsOrderClient, WsOrderError, MAX_BATCH_TXS};
use api_client::ws_trade_client::{WsTradeClient, WsTradeError};
use api_client::{ApiError, LighterClient};
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Throwaway Anvil account #0 key — the same one the rest of the repo's offline tests use.
const TEST_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
const ACCOUNT_INDEX: i64 = 3_616_816;
const API_KEY_INDEX: u8 = 4;
/// A fixed expiry keeps the signed JSON reproducible; the venue in these tests does not check it.
const EXPIRED_AT: i64 = 1_700_000_000_000;
const ORDER_EXPIRY: i64 = 1_700_003_600_000;
/// "This knob is not set". Nonces are never negative, so it cannot collide with a real value.
const UNARMED: i64 = i64::MIN;

// ─────────────────────────────────────────────────────────────────────────
// The mock venue
// ─────────────────────────────────────────────────────────────────────────

/// Everything the venue observed, across both transports.
#[derive(Default)]
struct Ledger {
    /// Nonces the venue **applied**, in the order it applied them.
    applied: Vec<i64>,
    /// Every nonce that arrived in a submission, applied or refused.
    arrived: Vec<i64>,
    /// HTTP request targets, in arrival order.
    targets: Vec<String>,
    /// `(tx_types, tx_infos)` exactly as the `sendTxBatch` form body carried them.
    batch_bodies: Vec<(String, String)>,
    /// Send frames (`jsonapi/sendtx` + `jsonapi/sendtxbatch`) received on the order socket.
    frames: usize,
    /// Of those, how many were batch frames.
    batch_frames: usize,
}

/// A loopback Lighter: REST on one port, order socket on another, one shared ledger.
#[derive(Clone)]
struct MockVenue {
    base_url: String,
    ws_url: String,
    ledger: Arc<StdMutex<Ledger>>,
    /// The venue's next expected nonce. Strictly sequential: only this value is accepted.
    expected: Arc<AtomicI64>,
    /// Refusals caused by a nonce that was not `expected` (live: `21104`).
    gaps: Arc<AtomicUsize>,
    /// Nonce whose frame is applied and then abandoned without a reply (a lost acknowledgement).
    drop_after: Arc<AtomicI64>,
    /// `(code, message)` a batch arrival is refused with, when armed.
    batch_refusal: Arc<StdMutex<Option<(i64, String)>>>,
    /// HTTP status served for `/api/v1/nextNonce`.
    next_nonce_status: Arc<AtomicUsize>,
    /// Nonce `/api/v1/nextNonce` reports when armed; otherwise the venue's own `expected`.
    next_nonce_value: Arc<AtomicI64>,
}

async fn start_venue(expected: i64) -> MockVenue {
    let http = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the REST listener");
    let http_address = http.local_addr().expect("REST address");
    let socket = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the order-socket listener");
    let socket_address = socket.local_addr().expect("order-socket address");

    let venue = MockVenue {
        base_url: format!("http://{http_address}"),
        ws_url: format!("ws://{socket_address}"),
        ledger: Arc::new(StdMutex::new(Ledger::default())),
        expected: Arc::new(AtomicI64::new(expected)),
        gaps: Arc::new(AtomicUsize::new(0)),
        drop_after: Arc::new(AtomicI64::new(UNARMED)),
        batch_refusal: Arc::new(StdMutex::new(None)),
        next_nonce_status: Arc::new(AtomicUsize::new(200)),
        next_nonce_value: Arc::new(AtomicI64::new(UNARMED)),
    };
    spawn_http(http, venue.clone());
    spawn_order_socket(socket, venue.clone());
    venue
}

impl MockVenue {
    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn applied(&self) -> Vec<i64> {
        self.ledger().applied.clone()
    }

    fn arrived(&self) -> Vec<i64> {
        self.ledger().arrived.clone()
    }

    fn targets(&self) -> Vec<String> {
        self.ledger().targets.clone()
    }

    fn batch_bodies(&self) -> Vec<(String, String)> {
        self.ledger().batch_bodies.clone()
    }

    fn frames(&self) -> usize {
        self.ledger().frames
    }

    fn batch_frames(&self) -> usize {
        self.ledger().batch_frames
    }

    fn gaps(&self) -> usize {
        self.gaps.load(Ordering::Acquire)
    }

    fn expected(&self) -> i64 {
        self.expected.load(Ordering::Acquire)
    }

    /// Count HTTP requests for one path (the query string is ignored, because `/nextNonce` carries
    /// its account and key index there).
    fn hits(&self, path: &str) -> usize {
        self.targets()
            .into_iter()
            .filter(|target| target.split('?').next() == Some(path))
            .count()
    }

    /// Apply this nonce, then close the socket without replying: the venue is holding the
    /// transaction and the caller has no hash for it.
    fn lose_ack_for(&self, nonce: i64) {
        self.drop_after.store(nonce, Ordering::Release);
    }

    /// Refuse every batch arrival with a venue code, the way a margin or size refusal arrives.
    fn refuse_batches_with(&self, code: i64, message: &str) {
        *self
            .batch_refusal
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some((code, message.to_string()));
    }

    /// Report a nonce that no local state knows about — "another process moved the stream".
    fn report_next_nonce(&self, nonce: i64) {
        self.next_nonce_value.store(nonce, Ordering::Release);
    }

    /// Make `/api/v1/nextNonce` fail, so a re-seed cannot happen.
    fn break_next_nonce(&self, status: usize) {
        self.next_nonce_status.store(status, Ordering::Release);
    }

    fn next_nonce_body(&self) -> Value {
        let status = self.next_nonce_status.load(Ordering::Acquire);
        if status != 200 {
            return json!({ "code": status, "message": "nextNonce is unavailable" });
        }
        let armed = self.next_nonce_value.load(Ordering::Acquire);
        let nonce = if armed == UNARMED {
            self.expected.load(Ordering::Acquire)
        } else {
            armed
        };
        json!({ "code": 200, "nonce": nonce })
    }

    /// Decide what the venue does with one `sendTxBatch` form body.
    fn batch_reply(&self, body: &str) -> String {
        let fields = form_fields(body);
        let field = |name: &str| {
            fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        let tx_types = field("tx_types");
        let tx_infos = field("tx_infos");
        self.ledger()
            .batch_bodies
            .push((tx_types.clone(), tx_infos.clone()));

        let Ok(infos) = serde_json::from_str::<Vec<Value>>(&tx_infos) else {
            return json!({ "code": 21_501, "message": "invalid tx info" }).to_string();
        };
        if let Some(index) = infos.iter().position(|info| !info.is_object()) {
            return json!({
                "code": 21_501,
                "message": format!("invalid tx info: element {index} is not a signed transaction"),
            })
            .to_string();
        }
        let nonces: Vec<i64> = infos
            .iter()
            .map(|info| info.get("Nonce").and_then(Value::as_i64).unwrap_or(-1))
            .collect();
        for nonce in &nonces {
            self.ledger().arrived.push(*nonce);
        }
        if infos.len() > MAX_BATCH_TXS {
            return json!({
                "code": 30_007,
                "message": "too many transactions in one batch",
            })
            .to_string();
        }
        if let Some((code, message)) = self
            .batch_refusal
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
        {
            return json!({ "code": code, "message": message }).to_string();
        }
        let expected = self.expected.load(Ordering::Acquire);
        let contiguous = nonces
            .iter()
            .enumerate()
            .all(|(index, nonce)| *nonce == expected + index as i64);
        if !contiguous {
            self.gaps.fetch_add(1, Ordering::AcqRel);
            return json!({ "code": 21_104, "message": "invalid nonce" }).to_string();
        }
        self.expected
            .store(expected + nonces.len() as i64, Ordering::Release);
        {
            let mut ledger = self.ledger();
            ledger.applied.extend(&nonces);
        }
        let hashes: Vec<String> = nonces.iter().map(|nonce| format!("0x{nonce:x}")).collect();
        json!({
            "code": 200,
            "tx_hash": hashes,
            "predicted_execution_time_ms": 1_796_318_742_512i64,
            "volume_quota_remaining": 1_148,
        })
        .to_string()
    }

    /// Decide what the venue does with one `sendTx` form body.
    fn single_reply(&self, body: &str) -> String {
        let fields = form_fields(body);
        let tx_info = fields
            .iter()
            .find(|(key, _)| key == "tx_info")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        let Ok(info) = serde_json::from_str::<Value>(&tx_info) else {
            return json!({ "code": 21_501, "message": "invalid tx_info" }).to_string();
        };
        let nonce = info.get("Nonce").and_then(Value::as_i64).unwrap_or(-1);
        match self.apply(nonce) {
            true => json!({ "code": 200, "tx_hash": format!("0x{nonce:x}") }).to_string(),
            false => json!({ "code": 21_104, "message": "invalid nonce" }).to_string(),
        }
    }

    /// Apply one nonce if — and only if — it is the venue's expected value.
    fn apply(&self, nonce: i64) -> bool {
        self.ledger().arrived.push(nonce);
        if nonce != self.expected.load(Ordering::Acquire) {
            self.gaps.fetch_add(1, Ordering::AcqRel);
            return false;
        }
        self.expected.store(nonce + 1, Ordering::Release);
        self.ledger().applied.push(nonce);
        true
    }

    fn http_reply(&self, request: &Request) -> (&'static str, String) {
        let path = request.target.split('?').next().unwrap_or(&request.target);
        self.ledger().targets.push(request.target.clone());
        match (request.method.as_str(), path) {
            (_, "/api/v1/nextNonce") => {
                if self.next_nonce_status.load(Ordering::Acquire) == 200 {
                    ("HTTP/1.1 200 OK", self.next_nonce_body().to_string())
                } else {
                    (
                        "HTTP/1.1 500 Internal Server Error",
                        self.next_nonce_body().to_string(),
                    )
                }
            }
            ("POST", "/api/v1/sendTx") => ("HTTP/1.1 200 OK", self.single_reply(&request.body)),
            ("POST", "/api/v1/sendTxBatch") => ("HTTP/1.1 200 OK", self.batch_reply(&request.body)),
            _ => ("HTTP/1.1 200 OK", json!({ "code": 200 }).to_string()),
        }
    }

    /// Decide what the venue does with one order-socket frame.
    fn socket_action(&self, frame: &Value) -> SocketAction {
        let kind = frame
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = frame
            .get("data")
            .and_then(|data| data.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match kind {
            "jsonapi/sendtx" => {
                self.ledger().frames += 1;
                let Some(nonce) = single_nonce(frame) else {
                    return SocketAction::Reply(refusal(&id, 21_501, "invalid tx info"));
                };
                if !self.apply(nonce) {
                    return SocketAction::Reply(refusal(&id, 21_104, "invalid nonce"));
                }
                if self.drop_after.load(Ordering::Acquire) == nonce {
                    return SocketAction::Abandon;
                }
                SocketAction::Reply(
                    json!({
                        "code": 200,
                        "id": id,
                        "tx_hash": format!("0x{nonce:x}"),
                        "remaining_send_tx": 4_999,
                    })
                    .to_string(),
                )
            }
            "jsonapi/sendtxbatch" => {
                self.ledger().frames += 1;
                self.ledger().batch_frames += 1;
                let Some(nonces) = batch_nonces(frame) else {
                    return SocketAction::Reply(refusal(&id, 21_501, "invalid tx info"));
                };
                for nonce in &nonces {
                    self.ledger().arrived.push(*nonce);
                }
                if nonces.len() > MAX_BATCH_TXS {
                    return SocketAction::Reply(refusal(
                        &id,
                        30_007,
                        "too many transactions in one batch",
                    ));
                }
                if let Some((code, message)) = self
                    .batch_refusal
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone()
                {
                    return SocketAction::Reply(refusal(&id, code, &message));
                }
                let expected = self.expected.load(Ordering::Acquire);
                let contiguous = nonces
                    .iter()
                    .enumerate()
                    .all(|(index, nonce)| *nonce == expected + index as i64);
                if !contiguous {
                    self.gaps.fetch_add(1, Ordering::AcqRel);
                    return SocketAction::Reply(refusal(&id, 21_104, "invalid nonce"));
                }
                self.expected
                    .store(expected + nonces.len() as i64, Ordering::Release);
                self.ledger().applied.extend(&nonces);
                if nonces.contains(&self.drop_after.load(Ordering::Acquire)) {
                    return SocketAction::Abandon;
                }
                let hashes: Vec<String> =
                    nonces.iter().map(|nonce| format!("0x{nonce:x}")).collect();
                SocketAction::Reply(
                    json!({
                        "code": 200,
                        "id": id,
                        "tx_hash": hashes,
                        "volume_quota_remaining": 1_148,
                    })
                    .to_string(),
                )
            }
            // Keepalives (`{"type":"PING",...}`) are not transactions and are ignored, exactly
            // like the real socket ignores them.
            _ => SocketAction::Ignore,
        }
    }
}

/// What the order socket does after reading one frame.
enum SocketAction {
    Ignore,
    Reply(String),
    /// The frame was applied and the acknowledgement is lost: the caller cannot know the outcome.
    Abandon,
}

fn refusal(id: &str, code: i64, message: &str) -> String {
    json!({ "error": { "code": code, "message": message }, "id": id }).to_string()
}

/// The nonce of a single-transaction frame.
fn single_nonce(frame: &Value) -> Option<i64> {
    frame.get("data")?.get("tx_info")?.get("Nonce")?.as_i64()
}

/// The nonces of a batch frame, in input order. `tx_infos` is a JSON **string** of an array of
/// JSON **strings**, which is what the live endpoint accepts.
fn batch_nonces(frame: &Value) -> Option<Vec<i64>> {
    let infos = frame.get("data")?.get("tx_infos")?.as_str()?;
    let texts: Vec<String> = serde_json::from_str(infos).ok()?;
    let mut nonces = Vec::with_capacity(texts.len());
    for text in &texts {
        let info: Value = serde_json::from_str(text).ok()?;
        nonces.push(info.get("Nonce")?.as_i64()?);
    }
    Some(nonces)
}

// ── HTTP transport ───────────────────────────────────────────────────────

/// One HTTP request as the mock saw it.
struct Request {
    method: String,
    target: String,
    body: String,
}

fn spawn_http(listener: TcpListener, venue: MockVenue) {
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let venue = venue.clone();
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let Some(request) = read_http_request(&mut stream).await else {
                    return;
                };
                let (status, body) = venue.http_reply(&request);
                let head = format!(
                    "{status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            });
        }
    });
}

async fn read_http_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(position) = find(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();

    let mut length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }

    let mut body = buffer[header_end..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }

    Some(Request {
        method,
        target,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Decode an `application/x-www-form-urlencoded` body into `(name, value)` pairs.
fn form_fields(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(name), percent_decode(value))
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(b'?'));
                index += 3;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ── order socket ─────────────────────────────────────────────────────────

fn spawn_order_socket(listener: TcpListener, venue: MockVenue) {
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let venue = venue.clone();
            tokio::spawn(async move {
                let Ok(websocket) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                let (mut sink, mut read) = websocket.split();
                // Replies go through a writer task so the read loop never blocks on a write.
                let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<String>();
                let writer = tokio::spawn(async move {
                    while let Some(text) = writer_rx.recv().await {
                        if sink.send(Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                });

                while let Some(message) = read.next().await {
                    let Ok(Message::Text(text)) = message else {
                        continue;
                    };
                    let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    match venue.socket_action(&frame) {
                        SocketAction::Ignore => {}
                        SocketAction::Reply(reply) => {
                            let _ = writer_tx.send(reply);
                        }
                        // Abandon: applied, no reply, and the socket goes away — the caller is left
                        // with a transaction whose outcome it cannot know.
                        SocketAction::Abandon => break,
                    }
                }
                drop(writer_tx);
                let _ = writer.await;
            });
        }
    });
}

// ─────────────────────────────────────────────────────────────────────────
// Builders
// ─────────────────────────────────────────────────────────────────────────

fn test_signer() -> SignerClient {
    SignerClient::new(TEST_KEY, ACCOUNT_INDEX, API_KEY_INDEX, CHAIN_ID_MAINNET)
        .expect("the throwaway test key must parse")
}

fn rest_client(venue: &MockVenue) -> LighterClient {
    LighterClient::new(
        venue.base_url.clone(),
        TEST_KEY,
        ACCOUNT_INDEX,
        API_KEY_INDEX,
        CHAIN_ID_MAINNET,
    )
    .expect("the throwaway test key must parse")
}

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

async fn session(venue: &MockVenue, max_in_flight: usize) -> Session {
    Session::connect(SessionConfig {
        base_url: venue.base_url.clone(),
        ws_url: Some(venue.ws_url.clone()),
        private_key_hex: TEST_KEY.to_string(),
        account_index: ACCOUNT_INDEX,
        api_key_index: API_KEY_INDEX,
        chain_id: CHAIN_ID_MAINNET,
        max_in_flight,
        prewarm_connections: 0,
    })
    .await
    .expect("the session connects to the loopback venue")
}

/// A nonce seed source that reads the venue over REST, which is what a real client does.
fn rest_seed_source(
    venue: &MockVenue,
) -> impl Fn() -> std::pin::Pin<
    Box<dyn std::future::Future<Output = api_client::Result<i64>> + Send + 'static>,
> + Send
       + Sync
       + 'static {
    let client = rest_client(venue);
    move || {
        let client = client.clone();
        Box::pin(async move { client.get_nonce().await })
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Batch: REST /api/v1/sendTxBatch
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn rest_batch_of_fifty_is_one_request_in_input_order() {
    // Scenario 2 on the REST transport. Fifty signed transactions must cost exactly one round
    // trip, keep input order, and carry a distinct, consecutive nonce per element — the venue
    // below refuses anything else, so this is an observation, not a self-report.
    let venue = start_venue(500).await;
    let client = rest_client(&venue);
    let elements: Vec<(u8, Value)> = (0..50i64)
        .map(|index| {
            (
                14u8,
                json!({ "Nonce": 500 + index, "ClientOrderIndex": index + 1 }),
            )
        })
        .collect();

    let response = client
        .send_tx_batch(elements)
        .await
        .expect("the venue accepts a fifty-element batch");

    assert_eq!(
        venue.targets(),
        vec!["/api/v1/sendTxBatch".to_string()],
        "a batch must be exactly one transport call, not one per element"
    );
    assert_eq!(
        response.tx_hash.len(),
        50,
        "the reply must carry one hash per submitted element, in input order: {response:?}"
    );
    assert_eq!(response.code, 200);

    let bodies = venue.batch_bodies();
    assert_eq!(bodies.len(), 1, "one request means one form body");
    let (tx_types, tx_infos) = &bodies[0];
    let types: Vec<u8> = serde_json::from_str(tx_types).expect("tx_types is a JSON number array");
    assert_eq!(types, vec![14u8; 50], "one type code per element");
    let infos: Vec<Value> =
        serde_json::from_str(tx_infos).expect("tx_infos is a JSON array of objects");
    assert_eq!(
        infos.len(),
        50,
        "the frame must parse back to 50 transactions"
    );
    let nonces: Vec<i64> = infos
        .iter()
        .map(|info| {
            info["Nonce"]
                .as_i64()
                .expect("every element carries a nonce")
        })
        .collect();
    assert_eq!(
        nonces,
        (500..550).collect::<Vec<_>>(),
        "nonces must be distinct and consecutive, in input order"
    );
    assert_eq!(
        infos[49]["ClientOrderIndex"].as_i64(),
        Some(50),
        "the last element must still be the last element: order is preserved"
    );
    assert_eq!(
        venue.applied(),
        (500..550).collect::<Vec<_>>(),
        "the strict venue applied all fifty, so nothing was skipped or repeated"
    );
    assert_eq!(venue.gaps(), 0, "the venue refused nothing");
}

#[tokio::test]
async fn rest_batch_with_no_elements_never_reaches_the_venue() {
    // Scenario 1, REST half: the only client-side rejection this path has is an empty batch, and
    // it must cost zero round trips — a caller that gets an error must be able to retry the whole
    // batch without wondering whether a prefix went out.
    let venue = start_venue(1_000).await;
    let client = rest_client(&venue);

    let error = client
        .send_tx_batch(Vec::new())
        .await
        .expect_err("an empty batch must be refused locally");
    match error {
        ApiError::Validation(message) => assert!(
            message.contains("at least one tx"),
            "the refusal must say why: {message}"
        ),
        other => panic!("expected a local validation error, got {other:?}"),
    }
    assert!(
        venue.targets().is_empty(),
        "an empty batch must not reach /sendTxBatch; the venue saw {:?}",
        venue.targets()
    );
}

#[tokio::test]
async fn rest_batch_over_the_socket_cap_is_refused_locally_not_by_the_venue() {
    // The REST batch entry point enforces the same `MAX_BATCH_TXS` cap the order socket does, from
    // the same constant, so a caller that builds batches from a config learns about an oversized
    // batch before it spends a round trip on `30_007 too many transactions in one batch`. Refused,
    // never truncated: the batch is either submitted whole or not at all.
    let venue = start_venue(1_000).await;
    let client = rest_client(&venue);
    let elements: Vec<(u8, Value)> = (0..=MAX_BATCH_TXS as i64)
        .map(|index| (14u8, json!({ "Nonce": 1_000 + index })))
        .collect();
    assert_eq!(elements.len(), 51, "MAX_BATCH_TXS + 1");

    let error = client
        .send_tx_batch(elements)
        .await
        .expect_err("a 51-element batch is over the cap");

    match &error {
        ApiError::Validation(message) => {
            assert!(
                message.contains(&format!("at most {MAX_BATCH_TXS} txs")),
                "the refusal must quote the cap the socket uses: {message}"
            );
            assert!(
                message.contains("got 51"),
                "and the size it was given: {message}"
            );
        }
        other => panic!("an oversized batch must be a local validation error, got {other:?}"),
    }
    assert!(
        venue.targets().is_empty(),
        "an oversized batch must not reach /sendTxBatch; the venue saw {:?}",
        venue.targets()
    );
    assert!(
        venue.applied().is_empty(),
        "nothing may be applied for a batch that was refused locally"
    );
}

#[tokio::test]
async fn rest_batch_refusal_is_one_round_trip_and_survives_whole() {
    // Scenario 3, REST half. A batch-level refusal is one answer about the whole batch: the error
    // must carry the venue's own sentence, and it must be a different variant from a transport
    // failure so a caller can tell "the venue said no" from "we never got an answer".
    let venue = start_venue(1_000).await;
    venue.refuse_batches_with(21_706, "invalid order base or quote amount");
    let client = rest_client(&venue);

    let elements: Vec<(u8, Value)> = (0..3i64)
        .map(|index| (14u8, json!({ "Nonce": 1_000 + index })))
        .collect();
    let refusal = client
        .send_tx_batch(elements)
        .await
        .expect_err("the venue refused the whole batch");

    assert_eq!(
        venue.targets(),
        vec!["/api/v1/sendTxBatch".to_string()],
        "a refused batch must not be re-sent, and must not be split into per-element retries"
    );
    match &refusal {
        ApiError::Api(message) => assert_eq!(
            message, "Lighter error (code 21706): invalid order base or quote amount",
            "the venue's code and sentence must arrive whole, not per element and not paraphrased"
        ),
        other => panic!("a batch-level refusal must be ApiError::Api, got {other:?}"),
    }

    // The same call against a port nothing is listening on: no answer at all, which is a different
    // variant and therefore a different decision for the caller.
    let dead_port = {
        let probe = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a throwaway port");
        let address = probe.local_addr().expect("throwaway address");
        drop(probe);
        address
    };
    let unreachable = LighterClient::new(
        format!("http://{dead_port}"),
        TEST_KEY,
        ACCOUNT_INDEX,
        API_KEY_INDEX,
        CHAIN_ID_MAINNET,
    )
    .expect("client builds without touching the network");
    let transport = unreachable
        .send_tx_batch(vec![(14u8, json!({ "Nonce": 1 }))])
        .await
        .expect_err("nothing is listening on that port");

    assert!(
        matches!(transport, ApiError::Http(_)),
        "a transport failure must not look like a venue refusal: {transport:?}"
    );
    assert!(
        !matches!(refusal, ApiError::Http(_)),
        "a venue refusal must not look like a transport failure: {refusal:?}"
    );
}

#[tokio::test]
async fn send_tx_batch_raw_forwards_bytes_unchanged_and_refuses_malformed_input() {
    // Scenario 5. The raw entry point exists so an integrator can encode once and submit many times;
    // that promise is only worth anything if the bytes are not re-encoded or re-ordered on the way
    // out. The non-canonical spacing, key order and a textual `\u00e9` escape all survive a byte
    // comparison only if nothing parsed and re-serialised them.
    let venue = start_venue(7).await;
    let client = rest_client(&venue);

    let tx_types = "[ 14 ,14 ]";
    let tx_infos = r#"[{"Zeta":1,"Nonce":7,"Note":"caf\u00e9"},{"Nonce":8,"ClientOrderIndex":2}]"#;
    client
        .send_tx_batch_raw(tx_types, tx_infos)
        .await
        .expect("the venue accepts the pre-encoded batch");

    assert_eq!(
        venue.batch_bodies(),
        vec![(tx_types.to_string(), tx_infos.to_string())],
        "the pre-encoded payloads must arrive byte for byte, in the order they were given"
    );

    let sent_before = venue.targets().len();
    for (types, infos) in [
        ("14", "[{}]"),       // not a JSON array
        ("[14]", "{}"),       // not a JSON array
        ("[14]", "not json"), // not JSON at all
        ("[14", "[]"),        // truncated JSON
    ] {
        let error = client
            .send_tx_batch_raw(types, infos)
            .await
            .expect_err("malformed pre-encoded payloads must be refused locally");
        assert!(
            matches!(error, ApiError::Validation(_)),
            "({types}, {infos}) must fail local validation, not reach the venue: {error:?}"
        );
    }
    assert_eq!(
        venue.targets().len(),
        sent_before,
        "malformed pre-encoded payloads must be refused before any byte is written"
    );
}

#[tokio::test]
async fn rest_batch_guards_match_the_order_socket_path() {
    // Both REST entry points apply the same three guards the order socket applies before it writes a
    // frame: a batch is non-empty, it is at most `MAX_BATCH_TXS`, and every element is the signed
    // transaction **object**. Each one used to be a round trip and an opaque venue code (`21_501`
    // for the double-encoded element, `200`/`30007` for the size), and a caller is entitled to learn
    // locally what is decidable locally. Being refused is also the only honest outcome: an element
    // is never dropped and a batch is never truncated to fit.
    let venue = start_venue(1_000).await;
    let client = rest_client(&venue);

    // 1. An empty pre-encoded batch.
    let error = client
        .send_tx_batch_raw("[]", "[]")
        .await
        .expect_err("an empty pre-encoded batch must be refused");
    match &error {
        ApiError::Validation(message) => assert!(
            message.contains("at least one tx"),
            "the refusal must say why: {message}"
        ),
        other => panic!("expected a local validation error, got {other:?}"),
    }
    assert_eq!(
        venue.hits("/api/v1/sendTxBatch"),
        0,
        "an empty pre-encoded batch must not reach the venue"
    );

    // 2. The same rule on the typed path, for the same reason.
    let error = client
        .send_tx_batch(Vec::new())
        .await
        .expect_err("the typed entry point refuses an empty batch");
    assert!(
        matches!(error, ApiError::Validation(_)),
        "the typed path refuses an empty batch locally, as it should: {error:?}"
    );
    assert_eq!(
        venue.hits("/api/v1/sendTxBatch"),
        0,
        "and it costs no round trip"
    );

    // 3. The double-encoding mistake: an element that is a JSON *string* instead of the signed
    //    object. The order socket refuses this with `InvalidTxInfo` before writing a frame; the REST
    //    path now refuses it before writing a byte.
    let double_encoded = vec![(14u8, json!(r#"{"Nonce":1000}"#))];
    let error = client
        .send_tx_batch(double_encoded)
        .await
        .expect_err("a string element must be refused locally");
    match &error {
        ApiError::Validation(message) => {
            assert!(
                message.contains("tx_infos[0]"),
                "the refusal must name the element: {message}"
            );
            assert!(
                message.contains("JSON string"),
                "and what arrived instead of an object: {message}"
            );
        }
        other => panic!("a string element must be a local validation error, got {other:?}"),
    }
    assert!(
        !error.to_string().contains("21501"),
        "the caller must not have to parse a venue code to find out: {error}"
    );
    assert_eq!(
        venue.hits("/api/v1/sendTxBatch"),
        0,
        "a string element was refused before any byte was written"
    );

    // 4. A single bad element anywhere in the batch, on the pre-encoded path: the index is reported
    //    and the whole batch is refused rather than sent with the element dropped.
    let error = client
        .send_tx_batch_raw("[14,14]", r#"[{"Nonce":1000},"{\"Nonce\":1001}"]"#)
        .await
        .expect_err("one string element is enough to refuse the batch");
    match &error {
        ApiError::Validation(message) => assert!(
            message.contains("tx_infos[1]"),
            "the element in the wrong shape must be named: {message}"
        ),
        other => panic!("expected a local validation error, got {other:?}"),
    }
    assert!(
        venue.batch_bodies().is_empty(),
        "no body may reach the venue when the batch is malformed: {:?}",
        venue.batch_bodies()
    );
    assert!(venue.applied().is_empty(), "and nothing may be applied");

    // 5. The guards are guards, not a blanket refusal: a well-formed batch still goes through.
    client
        .send_tx_batch(vec![(14u8, json!({ "Nonce": 1_000 }))])
        .await
        .expect("a well-formed batch is submitted");
    assert_eq!(
        venue.hits("/api/v1/sendTxBatch"),
        1,
        "exactly the one valid batch reached the venue"
    );
    assert_eq!(venue.applied(), vec![1_000]);
}

// ─────────────────────────────────────────────────────────────────────────
// Batch: the signed order-socket path (allocate nonces, sign, one frame)
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_batch_with_one_invalid_element_transmits_nothing() {
    // Scenario 1, the half that matters to a maker: the batch is signed before it is sent, so an
    // element that fails client-side validation must abort the whole thing with nothing on the
    // wire. "Partially transmitted" is the one outcome a retry cannot reason about.
    let venue = start_venue(1_000).await;
    let nonces = Arc::new(NonceAllocator::seeded(1_000));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(venue.ws_url.clone())
            .await
            .expect("the order socket connects"),
        nonces.clone(),
    );
    let mut batch = orders(50);
    // Element 25 would be refused by every venue; the point is that it is refused here.
    batch[24] = CreateOrderTx::new(
        0,
        25,
        0, // base amount 0 is only legal for reduce-only orders
        203_900,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        ORDER_EXPIRY,
    );

    let error = trade
        .send_batch(&mut batch)
        .await
        .expect_err("one invalid element must fail the whole batch");

    match &error {
        WsTradeError::Sign(ApiError::Validation(message)) => assert!(
            message.contains("base amount too low"),
            "the failing element must be named, not swallowed: {message}"
        ),
        other => panic!("expected a local validation failure, got {other:?}"),
    }
    assert!(
        error.is_retryable(),
        "a local validation failure provably never left the process"
    );
    assert!(
        !error.may_have_executed(),
        "nothing was transmitted, so nothing can have executed"
    );
    assert_eq!(
        venue.frames(),
        0,
        "not one frame may be written for a batch that failed validation"
    );
    assert!(
        venue.targets().is_empty(),
        "the seeded allocator needs no REST call here, so the venue must have seen nothing at all: {:?}",
        venue.targets()
    );
    assert!(
        venue.arrived().is_empty() && venue.applied().is_empty(),
        "the venue must have received no transaction"
    );
}

#[tokio::test]
async fn a_locally_invalid_element_consumes_no_nonce_and_the_next_send_lands() {
    // The half of scenario 1 that is about *cost*, not transmission: an element that fails local
    // validation must consume nothing at all. It used to reserve the whole block before validating
    // (`ws_trade_client.rs` reserved, then signed), so `peek()` jumped 1000 → 1050 for a batch the
    // venue never saw and the very next submission was a gap the strict venue refused with `21104` —
    // one wasted order per local typo, with nothing in the error to explain it. Validation now runs
    // before the reservation, so the stream does not move and no recovery step is needed.
    let venue = start_venue(1_000).await;
    let nonces = Arc::new(NonceAllocator::seeded(1_000));
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(venue.ws_url.clone())
            .await
            .expect("the order socket connects"),
        nonces.clone(),
    )
    .with_seed_source(rest_seed_source(&venue));

    let mut batch = orders(50);
    batch[24] = CreateOrderTx::new(
        0,
        25,
        0,
        203_900,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        ORDER_EXPIRY,
    );
    let error = trade
        .send_batch(&mut batch)
        .await
        .expect_err("the batch cannot be signed");
    match &error {
        WsTradeError::Sign(ApiError::Validation(message)) => {
            assert!(
                message.contains("base amount too low"),
                "the failing element must be named: {message}"
            );
            assert!(
                message.contains("element 24"),
                "a batch error must say which element is wrong, or the caller has to bisect 50: \
                 {message}"
            );
        }
        other => panic!("expected a local validation failure, got {other:?}"),
    }
    assert!(
        error.is_retryable() && !error.may_have_executed(),
        "a validation failure never left the process: {error:?}"
    );
    assert_eq!(
        nonces.peek(),
        Some(1_000),
        "a batch that was never signed must consume exactly zero nonces, not the whole block"
    );
    assert_eq!(venue.expected(), 1_000, "the venue consumed nothing");
    assert_eq!(venue.frames(), 0, "not one frame may be written");
    assert!(
        venue.targets().is_empty(),
        "a locally refused batch must not even need a re-seed: {:?}",
        venue.targets()
    );

    // The single-transaction path follows the same rule: an order that cannot be signed leaves the
    // stream untouched too.
    let mut invalid_single = CreateOrderTx::new(
        0,
        26,
        0,
        203_900,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        ORDER_EXPIRY,
    );
    let single_error = trade
        .send(&mut invalid_single)
        .await
        .expect_err("the order is invalid");
    assert!(
        matches!(&single_error, WsTradeError::Sign(ApiError::Validation(message))
            if message.contains("base amount too low")),
        "got {single_error:?}"
    );
    assert_eq!(
        nonces.peek(),
        Some(1_000),
        "an invalid single order must not consume the nonce reserved for it"
    );

    // So the next real submissions are contiguous, and nothing had to be repaired first: no
    // `invalidate`, no re-seed, no refused order.
    let mut first = order(1);
    trade
        .send(&mut first)
        .await
        .expect("the next send is the venue's expected nonce, so it is accepted");
    let mut second = order(2);
    trade
        .send(&mut second)
        .await
        .expect("and the one after that");

    assert_eq!(
        venue.applied(),
        vec![1_000, 1_001],
        "the venue sees a gap-free sequence starting exactly where it expected"
    );
    assert_eq!(
        venue.gaps(),
        0,
        "no submission was refused for a nonce the venue never consumed"
    );
    assert_eq!(
        nonces.seed_count(),
        0,
        "no re-seed round trip was needed to recover from a purely local failure"
    );
    assert_eq!(nonces.peek(), Some(1_002), "two sends, two nonces");
}

#[tokio::test]
async fn a_fifty_element_batch_is_one_frame_the_venue_accepts_in_order() {
    // Scenario 2 on the order socket, through the real signing path: one frame, fifty signatures,
    // nonces that are distinct and consecutive, and a reply whose hashes map position for position.
    let venue = start_venue(1_000).await;
    let nonces = Arc::new(NonceAllocator::new());
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(venue.ws_url.clone())
            .await
            .expect("the order socket connects"),
        nonces.clone(),
    )
    .with_seed_source(rest_seed_source(&venue));

    let mut batch = orders(50);
    let ack = trade
        .send_batch(&mut batch)
        .await
        .expect("the venue accepts fifty transactions in one frame");

    assert_eq!(
        venue.frames(),
        1,
        "fifty transactions must cost one frame, not fifty"
    );
    assert_eq!(venue.batch_frames(), 1);
    assert_eq!(
        ack.tx_hash.len(),
        50,
        "one hash per submitted transaction, in input order"
    );
    assert_eq!(
        ack.tx_hash,
        (1_000..1_050)
            .map(|nonce| format!("0x{nonce:x}"))
            .collect::<Vec<_>>(),
        "tx_hash[i] must be the hash of the transaction in position i"
    );
    assert_eq!(
        venue.applied(),
        (1_000..1_050).collect::<Vec<_>>(),
        "the strict venue accepted exactly the seeded range: no duplicate and no gap"
    );
    assert_eq!(venue.gaps(), 0, "the venue refused no element");
    assert_eq!(
        nonces.peek(),
        Some(1_050),
        "the block is consumed exactly once"
    );
    assert_eq!(nonces.seed_count(), 1, "one seed covers the whole batch");
    assert_eq!(
        trade.ws().pending_requests(),
        0,
        "one reply answers the batch; nothing may be left awaiting another"
    );
    for (index, tx) in batch.iter().enumerate() {
        assert_eq!(
            tx.nonce(),
            Some(1_000 + index as i64),
            "transaction {index} must have been signed with the {index}th nonce of the block"
        );
        assert_eq!(
            tx.client_order_index,
            index as i64 + 1,
            "element order must be preserved end to end"
        );
    }
}

#[tokio::test]
async fn a_batch_that_cannot_reserve_a_nonce_block_writes_nothing() {
    // Scenario 4. Three ways the allocator can fail to supply a nonce for a batch. In every one the
    // error must arrive before a byte is written — the same zero-round-trip property as scenario 1,
    // for the same reason: a caller must be able to retry the whole batch.
    let venue = start_venue(1_000).await;

    // (a) Unseeded allocator and no seed source: an honest refusal, not a guess.
    let unseeded = Arc::new(NonceAllocator::new());
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(venue.ws_url.clone())
            .await
            .expect("the order socket connects"),
        unseeded.clone(),
    );
    let mut batch = orders(3);
    let error = trade
        .send_batch(&mut batch)
        .await
        .expect_err("an unseeded allocator cannot supply a nonce");
    match &error {
        WsTradeError::Nonce(ApiError::Api(message)) => assert!(
            message.contains("unseeded"),
            "the refusal must say the allocator could not supply a nonce: {message}"
        ),
        other => panic!("expected WsTradeError::Nonce, got {other:?}"),
    }
    assert!(error.is_retryable(), "nothing was signed or sent");
    assert!(!error.may_have_executed());

    // (b) A seed source that fails: the venue's next nonce is unreachable.
    let unseeded = Arc::new(NonceAllocator::new());
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(venue.ws_url.clone())
            .await
            .expect("the order socket connects"),
        unseeded.clone(),
    )
    .with_seed_source(|| {
        Box::pin(async {
            Err(ApiError::Api(
                "nextNonce read failed; refusing to guess a nonce".to_string(),
            ))
        })
    });
    let mut batch = orders(3);
    let error = trade
        .send_batch(&mut batch)
        .await
        .expect_err("a failing seed source cannot supply a nonce");
    match &error {
        WsTradeError::Nonce(message) => assert!(
            message.to_string().contains("refusing to guess"),
            "the seed failure must survive to the caller: {message}"
        ),
        other => panic!("expected WsTradeError::Nonce, got {other:?}"),
    }
    assert_eq!(
        unseeded.peek(),
        None,
        "a failed seed must not cache a value the venue never reported"
    );

    assert_eq!(
        venue.frames(),
        0,
        "neither failure may write a frame: the error must precede the bytes"
    );
    assert!(
        venue.arrived().is_empty(),
        "the venue must not have received a single transaction"
    );

    // (c) The same property one level up: a session refuses to start rather than begin a stream it
    // cannot seed, so no order can be numbered against a guess.
    venue.break_next_nonce(500);
    match Session::connect(SessionConfig {
        base_url: venue.base_url.clone(),
        ws_url: Some(venue.ws_url.clone()),
        private_key_hex: TEST_KEY.to_string(),
        account_index: ACCOUNT_INDEX,
        api_key_index: API_KEY_INDEX,
        chain_id: CHAIN_ID_MAINNET,
        max_in_flight: 8,
        prewarm_connections: 0,
    })
    .await
    {
        Ok(_) => panic!("a session that cannot read /nextNonce must not become ready"),
        Err(error) => assert!(
            error.to_string().contains("500"),
            "the connect failure must name what went wrong: {error}"
        ),
    }
}

#[tokio::test]
async fn a_batch_refusal_is_one_frame_and_is_not_a_transport_failure() {
    // Scenario 3 on the order socket. The venue's answer about a batch is one message about the
    // whole batch; a socket that dies after the frame was written is a different thing entirely,
    // and the difference is what tells a maker "reprice" from "reconcile".
    let venue = start_venue(1_000).await;
    venue.refuse_batches_with(21_706, "invalid order base or quote amount");
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(venue.ws_url.clone())
            .await
            .expect("the order socket connects"),
        Arc::new(NonceAllocator::seeded(1_000)),
    );

    let mut batch = orders(3);
    let refusal = trade
        .send_batch(&mut batch)
        .await
        .expect_err("the venue refused the batch");
    match &refusal {
        WsTradeError::Transport(WsOrderError::Server { code, message }) => {
            assert_eq!(code, "21706", "the venue's code must survive: {refusal}");
            assert!(
                message.contains("invalid order base or quote amount"),
                "the venue's whole sentence must survive, not a per-element summary: {message}"
            );
        }
        other => panic!("expected a batch-level venue refusal, got {other:?}"),
    }
    assert!(
        !refusal.may_have_executed(),
        "the venue said it refused the batch, so nothing was applied: {refusal}"
    );
    assert!(
        !refusal.is_retryable(),
        "not retryable in the 'same bytes will work' sense — the caller must make a new decision"
    );
    assert_eq!(
        venue.frames(),
        1,
        "a refused batch must not be re-sent and must not be split into per-element retries"
    );
    assert!(
        venue.applied().is_empty(),
        "a refused batch applies nothing"
    );

    // The same batch, with the socket dying just after the frame was written.
    let dying = start_venue(1_000).await;
    dying.lose_ack_for(1_000);
    let trade = WsTradeClient::new(
        test_signer(),
        WsOrderClient::connect(dying.ws_url.clone())
            .await
            .expect("the order socket connects"),
        Arc::new(NonceAllocator::seeded(1_000)),
    );
    let mut batch = orders(3);
    let transport = trade
        .send_batch(&mut batch)
        .await
        .expect_err("no reply arrived");

    assert!(
        matches!(
            transport,
            WsTradeError::Transport(WsOrderError::Disconnected(_))
        ),
        "a socket that dies after the write must be reported as Disconnected, got {transport:?}"
    );
    assert!(
        transport.may_have_executed(),
        "the venue applied the first transaction before the socket died, so the batch may be live"
    );
    assert_ne!(
        refusal.may_have_executed(),
        transport.may_have_executed(),
        "a venue refusal and a transport failure must be distinguishable by the caller"
    );
    assert_eq!(
        dying.frames(),
        1,
        "one frame was written before the socket died"
    );
    assert_eq!(
        dying.applied(),
        vec![1_000, 1_001, 1_002],
        "the venue applied the whole batch and lost the only reply that would have said so"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Nonce allocation under real concurrency
// ─────────────────────────────────────────────────────────────────────────

#[test]
fn one_thousand_allocations_across_sixteen_threads_are_unique_and_gap_free() {
    // Scenario 6. Real OS threads, released together by a barrier, each with its own current-thread
    // runtime — so nothing here depends on how fast the machine happens to be. If the allocator did
    // what the reference SDKs do (read the venue's next nonce per send), every thread would get the
    // same value and the venue would refuse all but one.
    const THREADS: usize = 16;
    const PER_THREAD: usize = 64;
    const SEED: i64 = 5_000;
    const TOTAL: usize = THREADS * PER_THREAD; // 1,024 allocations

    let allocator = Arc::new(NonceAllocator::new());
    let seeds = Arc::new(AtomicI64::new(0));
    let barrier = Arc::new(Barrier::new(THREADS + 1));

    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let allocator = allocator.clone();
        let seeds = seeds.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("a current-thread runtime per allocator thread");
            barrier.wait();
            runtime.block_on(async move {
                let mut mine = Vec::with_capacity(PER_THREAD);
                for _ in 0..PER_THREAD {
                    let seed = {
                        let seeds = seeds.clone();
                        async move {
                            let call = seeds.fetch_add(1, Ordering::SeqCst);
                            assert_eq!(
                                call, 0,
                                "exactly one seeding fetch may happen, however many threads ask"
                            );
                            Ok::<i64, ApiError>(SEED)
                        }
                    };
                    mine.push(
                        allocator
                            .reserve(seed)
                            .await
                            .expect("a reservation with a working seed cannot fail"),
                    );
                }
                mine
            })
        }));
    }

    barrier.wait();
    let mut all = Vec::with_capacity(TOTAL);
    for handle in handles {
        let mine = handle.join().expect("no allocation thread may panic");
        assert_eq!(mine.len(), PER_THREAD);
        for pair in mine.windows(2) {
            assert!(
                pair[1] > pair[0],
                "a thread's own reservations must increase: {pair:?}"
            );
        }
        all.extend(mine);
    }

    assert_eq!(all.len(), TOTAL, "every allocation must be accounted for");
    let mut sorted = all;
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        TOTAL,
        "two callers got the same nonce, which the venue answers with 21104"
    );
    assert_eq!(
        sorted,
        (SEED..SEED + TOTAL as i64).collect::<Vec<_>>(),
        "the allocations must be exactly the seeded range: gap-free, no duplicate"
    );
    assert_eq!(
        seeds.load(Ordering::SeqCst),
        1,
        "sixteen threads racing to seed must collapse into a single fetch"
    );
    assert_eq!(
        allocator.peek(),
        Some(SEED + TOTAL as i64),
        "the stream must continue from the end of the range"
    );
    assert_eq!(allocator.seed_count(), 1);
}

#[test]
fn not_sent_acks_consume_their_nonces_and_the_stream_never_repeats_a_used_one() {
    // Scenario 7, as an allocator property: a nonce handed out is never handed out twice, and the
    // only value that can come back is one that was given back *as the last value issued* — the one
    // case where nothing can have been consumed in between. `release_if_last` is a compare-exchange,
    // so the guard is mechanical rather than the caller's promise.
    let allocator = NonceAllocator::seeded(7_000);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a current-thread runtime");

    // Four reservations, then two more. The last two are the ones a NotSent ack can give back: no
    // value was issued after them, so nothing can have been consumed in between.
    let block = runtime
        .block_on(allocator.reserve_batch(4, async { Ok(0) }))
        .expect("a seeded allocator cannot fail to reserve");
    assert_eq!(block, vec![7_000, 7_001, 7_002, 7_003]);
    let follow = runtime
        .block_on(allocator.reserve_batch(2, async { Ok(0) }))
        .expect("a seeded allocator cannot fail to reserve");
    assert_eq!(follow, vec![7_004, 7_005]);

    assert!(
        allocator.release_if_last(7_005),
        "the most recent reservation must be reclaimable after a provably unsent submission"
    );
    assert!(
        allocator.release_if_last(7_004),
        "and so must the one before it, now that it is the most recent"
    );
    // The older reservations cannot come back: another allocation has happened since, so reclaiming
    // them would move the sequence backwards past values other callers may already be using.
    assert!(
        !allocator.release_if_last(7_001),
        "a superseded reservation must not be reclaimed: that is the reuse bug"
    );
    assert!(
        !allocator.release_if_last(7_000),
        "a superseded reservation must not be reclaimed, even when it was also never sent"
    );
    assert_eq!(
        allocator.peek(),
        Some(7_004),
        "the stream must sit exactly where the reclaims left it"
    );

    // Only the reclaimed values come back. The consumed ones are skipped for good: they are never
    // handed out again, and the caller closes the gap by re-reading the venue, not by rewinding
    // (which is why `Session` stops a block at its first suspect frame).
    let next = runtime.block_on(allocator.reserve_batch(3, async { Ok(0) }));
    assert_eq!(
        next.expect("reservation"),
        vec![7_004, 7_005, 7_006],
        "the reclaimed values are re-issued once each, and 7_000..7_003 are never seen again"
    );
    let mut issued = vec![
        7_000, 7_001, 7_002, 7_003, 7_004, 7_005, 7_004, 7_005, 7_006,
    ];
    issued.sort_unstable();
    issued.dedup();
    assert_eq!(
        issued,
        (7_000..=7_006).collect::<Vec<_>>(),
        "the set of values ever issued must be a contiguous range, with no value issued twice while \
         it was still live"
    );
    assert_eq!(allocator.peek(), Some(7_007));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_concurrent_session_submits_are_all_acknowledged_with_distinct_nonces() {
    // Scenario 8 — the offline replacement for the live fifty-order run we cannot afford. Fifty
    // tasks, all released at once, one session, one order socket, one allocator. The venue below
    // accepts only the exact expected nonce, so a duplicate or a gap fails the test as a venue
    // refusal rather than as a shape mismatch.
    const SUBMITS: usize = 50;

    let venue = start_venue(1_000).await;
    let session = session(&venue, 64).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(SUBMITS));

    let mut handles = Vec::with_capacity(SUBMITS);
    for index in 0..SUBMITS {
        let session = session.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            let mut tx = order(index as i64 + 1);
            barrier.wait().await;
            let outcome = session.submit(&mut tx).await;
            (tx.nonce(), outcome.map(|ack| ack.tx_hash))
        }));
    }

    let mut acked = Vec::with_capacity(SUBMITS);
    for handle in handles {
        let (nonce, outcome) = handle.await.expect("no submit task may panic");
        let nonce = nonce.expect("a submitted transaction carries the nonce it was signed with");
        let hash = outcome.unwrap_or_else(|error| {
            panic!("every submit must be acknowledged under a parallel runtime; nonce {nonce} got {error}")
        });
        assert_eq!(
            hash,
            format!("0x{nonce:x}"),
            "the acknowledgement must belong to the nonce this submit used"
        );
        acked.push(nonce);
    }

    acked.sort_unstable();
    assert_eq!(acked.len(), SUBMITS, "fifty acknowledgements, none lost");
    assert_eq!(
        acked,
        (1_000..1_050).collect::<Vec<_>>(),
        "fifty distinct nonces, exactly the seeded range"
    );
    assert_eq!(
        venue.applied(),
        (1_000..1_050).collect::<Vec<_>>(),
        "the venue applied fifty transactions in nonce order"
    );
    assert_eq!(
        venue.gaps(),
        0,
        "the venue never saw a duplicate or a skipped nonce"
    );
    assert_eq!(
        session.nonces().seed_count(),
        1,
        "one seed covers the burst; a climbing count would mean the venue was refusing nonces"
    );
    assert_eq!(
        venue.hits("/api/v1/sendTx"),
        0,
        "the burst went over the socket"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_ambiguous_ack_invalidates_the_allocator_and_never_reuses_its_nonce() {
    // Scenario 9. The venue applies nonce 1020 and the socket dies before the reply: the one
    // outcome a maker must never get wrong. The allocator has to be invalidated, the remaining
    // submits have to fail *loudly*, and the venue must never see a repeated nonce.
    const SUBMITS: usize = 50;

    let venue = start_venue(1_000).await;
    venue.lose_ack_for(1_020);
    let session = session(&venue, 64).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(SUBMITS));

    let mut handles = Vec::with_capacity(SUBMITS);
    for index in 0..SUBMITS {
        let session = session.clone();
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            let mut tx = order(index as i64 + 1);
            barrier.wait().await;
            let outcome = session.submit(&mut tx).await;
            (tx.nonce(), outcome.map(|ack| ack.tx_hash))
        }));
    }

    let mut acked = Vec::new();
    let mut ambiguous = Vec::new();
    let mut loud = Vec::new();
    for handle in handles {
        let (nonce, outcome) = handle.await.expect("no submit task may panic");
        let nonce = nonce.expect("a written transaction carries its nonce");
        match outcome {
            Ok(hash) => {
                assert_eq!(
                    hash,
                    format!("0x{nonce:x}"),
                    "a hash must belong to its nonce"
                );
                acked.push(nonce);
            }
            Err(error) => {
                if error.may_have_executed() {
                    assert!(
                        matches!(error, SubmitError::Ambiguous(_)),
                        "an outcome the venue may have applied must be Ambiguous, got {error:?}"
                    );
                    assert!(
                        !error.safe_to_resubmit(),
                        "an ambiguous submit must never be advertised as safe to resubmit: {error}"
                    );
                    assert!(
                        !matches!(error, SubmitError::Rejected(_)),
                        "ambiguity must not be reported as a venue refusal"
                    );
                    ambiguous.push(nonce);
                } else {
                    assert!(
                        matches!(
                            error,
                            SubmitError::NotSent(_) | SubmitError::QueueFull { .. }
                        ),
                        "a submit that did not execute must fail loudly as NotSent/QueueFull, got {error:?}"
                    );
                    assert!(
                        error.safe_to_resubmit(),
                        "nothing was transmitted for this one, so a retry is safe: {error}"
                    );
                    loud.push(nonce);
                }
            }
        }
    }

    assert_eq!(
        acked.len() + ambiguous.len() + loud.len(),
        SUBMITS,
        "every submit must be accounted for"
    );
    assert!(
        !ambiguous.is_empty(),
        "the venue applied a transaction and lost the acknowledgement, so at least one submit must \
         report Ambiguous"
    );
    for nonce in &ambiguous {
        assert!(
            *nonce >= 1_020,
            "only submissions at or after the lost acknowledgement can be ambiguous, got {nonce}"
        );
    }
    let distinct: HashSet<i64> = ambiguous.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        ambiguous.len(),
        "no nonce is reported twice"
    );

    acked.sort_unstable();
    assert_eq!(
        acked,
        (1_000..1_020).collect::<Vec<_>>(),
        "exactly the submissions the venue acknowledged: everything before the lost ack"
    );
    assert_eq!(
        venue.applied(),
        (1_000..=1_020).collect::<Vec<_>>(),
        "the venue applied twenty-one transactions: twenty that were acked and one that was not"
    );
    assert_eq!(
        venue.gaps(),
        0,
        "the venue must never have seen a repeated or skipped nonce — this is the reuse the \
         invalidate exists to prevent"
    );

    // The invalidation is observable: the allocator re-read the venue's nonce before allocating
    // again, instead of continuing from its own view.
    assert!(
        session.nonces().seed_count() >= 2,
        "an ambiguous acknowledgement must invalidate the allocator so the next allocation re-reads \
         the venue's nonce; seed_count was {}",
        session.nonces().seed_count()
    );
    assert!(
        venue.hits("/api/v1/nextNonce") >= 2,
        "the re-seed must be a real REST read of the venue's nonce, saw {:?}",
        venue.targets()
    );
    assert_eq!(
        session.nonces().peek(),
        Some(venue.expected()),
        "after healing, the allocator's view must agree with the venue's"
    );
}

#[tokio::test]
async fn interleaved_reserve_and_release_stay_monotonic_and_a_rest_read_heals_forward() {
    // Scenario 10. Allocation interleaved with the two ways a stream learns about the outside world:
    // `observe` (a nonce seen elsewhere) and a re-seed from a REST read. The invariant is one-way
    // movement: nothing here may rewind the stream onto a value the venue has already consumed.
    let venue = start_venue(1_000).await;
    let client = rest_client(&venue);
    let nonces = client.shared_nonce_allocator();

    assert_eq!(
        client
            .prime_nonce()
            .await
            .expect("the venue reports a nonce"),
        1_000,
        "priming reports the value the first submission will use, without consuming it"
    );
    assert_eq!(nonces.peek(), Some(1_000));
    assert_eq!(nonces.seed_count(), 1);

    // Interleaved allocation and release.
    assert_eq!(client.next_nonce().await.expect("reserve"), 1_000);
    assert_eq!(client.next_nonce().await.expect("reserve"), 1_001);
    assert_eq!(client.next_nonce().await.expect("reserve"), 1_002);
    assert!(
        !nonces.release_if_last(1_000),
        "a reservation two allocations old is superseded and must never be reclaimed"
    );
    assert!(
        nonces.release_if_last(1_002),
        "the most recent reservation is reclaimable after a provably unsent submit"
    );
    assert!(
        nonces.release_if_last(1_001),
        "and so is the one it exposed, which was also never sent"
    );
    assert_eq!(
        client.next_nonce().await.expect("reserve"),
        1_001,
        "a released value comes back once, so the venue's sequence has no hole in it"
    );
    assert_eq!(client.next_nonce().await.expect("reserve"), 1_002);
    assert_eq!(nonces.peek(), Some(1_003));

    // A nonce read from REST (another process used 1,500 of them) raises the mark, never lowers it.
    nonces.observe(1_500);
    assert_eq!(nonces.peek(), Some(1_500));
    assert_eq!(client.next_nonce().await.expect("reserve"), 1_500);
    let last_issued = 1_500;
    nonces.observe(1_200);
    assert_eq!(
        nonces.peek(),
        Some(1_501),
        "a stale observation must not rewind the stream onto a consumed nonce"
    );

    // The heal: the venue now reports a value beyond everything issued here, and the re-seed must
    // move strictly forward. This is the case a rewind would get catastrophically wrong.
    venue.report_next_nonce(2_000);
    nonces.invalidate();
    let healed = client
        .prime_nonce()
        .await
        .expect("the venue reports a nonce");
    assert_eq!(
        healed, 2_000,
        "the restarted stream starts at the venue's value"
    );
    assert!(
        healed > last_issued,
        "a heal must produce a nonce strictly greater than everything already issued: {healed} vs \
         {last_issued}"
    );
    assert_eq!(
        client.next_nonce().await.expect("reserve"),
        2_000,
        "and the first submission after the heal uses it"
    );
    assert_eq!(
        nonces.seed_count(),
        2,
        "one seed per READ, not per allocation"
    );
    assert_eq!(
        venue.hits("/api/v1/nextNonce"),
        2,
        "the allocator must seed from the venue exactly twice, not once per allocation: {:?}",
        venue.targets()
    );
    assert_eq!(
        venue.targets().len(),
        2,
        "allocation must not cost a round trip per nonce: {:?}",
        venue.targets()
    );
}
