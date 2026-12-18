//! What [`Session`] does when a submission is **ambiguous**: the bytes may have reached the venue
//! and the acknowledgement never came back.
//!
//! The published contract to a market maker is *never double-submit, never lose a nonce*. The cheap
//! cases (a venue refusal, a write that provably never left the process) are covered elsewhere in
//! the suite. The expensive one is this file's subject: a submit that was consumed and then answered
//! with nothing, or with a deadline error instead of a reply. The classification decides whether a
//! bot reprices or reconciles, and the nonce accounting decides whether every later order on that
//! `(account, api_key)` is refused `21104` for a gap.
//!
//! Everything runs against an in-process venue: one [`tokio::net::TcpListener`] for the REST surface,
//! one upgraded with [`tokio_tungstenite::accept_async`] for the order socket. No network, no
//! credentials, no live host.
//!
//! # The mock is a ledger, not a fixture
//!
//! The mock keeps the venue's own next-nonce counter and advances it **only** when it applies a
//! transaction — the rule measured live, and the reason a refusal leaves the stream out of step. It
//! accepts only the nonce it is waiting for and answers anything else `21104`, so a client that
//! rewinds its stream fails here instead of in production. The reconciliation endpoint is answered
//! from that same ledger, so "the order exists" is the venue's statement rather than a canned body.
//!
//! # Modelling "timeout with no ack"
//!
//! A deadline is served the way an edge does it: `HTTP/1.1 504 Gateway Timeout` with a non-JSON body.
//! The client's own transport deadline is a hard-coded 30 s constant in `LighterClient`, so a
//! client-side timeout would stall this suite by half a minute per case while testing the same
//! branch (`ApiError::Http`/undecodable body → `SubmitError::Ambiguous`). What matters for the
//! contract is that no usable answer comes back while the venue may have acted, which the 504
//! reproduces exactly — and which the SDK must not confuse with "the venue said no".

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use api_client::session::{Session, SessionConfig, SubmitError};
use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use api_client::ws_order_client::WsOrderError;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";
const ACCOUNT_INDEX: i64 = 692_603;
const API_KEY_INDEX: u8 = 5;
const SEED_NONCE: i64 = 1000;
const MARKET_INDEX: i16 = 1;
const PRICE: u32 = 47_000;
const BASE_AMOUNT: i64 = 30;

/// What the venue does with one submission. Consumed one per request, in order; an empty plan means
/// [`Action::Ack`], so a test only spells out the interesting submissions.
#[derive(Clone, Debug)]
enum Action {
    /// The venue applies the transaction and acknowledges it.
    Ack,
    /// The venue consumes the request and answers with a gateway deadline instead of a reply.
    /// `applied` says whether the transaction landed before the answer was lost — the whole
    /// difference between "resubmitting would double up" and "resubmitting would have been fine".
    Deadline { applied: bool },
    /// The venue answers and refuses. Nothing is applied and the nonce is **not** consumed, which is
    /// what the live venue does and what makes a refusal leave a gap locally.
    Refuse { code: i64, message: &'static str },
}

/// One submission as the venue's ledger recorded it.
#[derive(Clone, Debug)]
struct Frame {
    transport: &'static str,
    nonce: i64,
    client_order_index: Option<i64>,
    /// The venue applied it: its next-nonce counter advanced with it.
    applied: bool,
}

/// Everything both halves of the venue share. One venue owns one nonce sequence, because a real one
/// does.
struct VenueState {
    venue_next: AtomicI64,
    plan: StdMutex<VecDeque<Action>>,
    frames: StdMutex<Vec<Frame>>,
    paths: StdMutex<Vec<String>>,
    /// Submissions that arrived, over either transport.
    sends: AtomicU64,
    /// `/api/v1/nextNonce` reads served — the observable form of "the stream was re-read".
    nonce_reads: AtomicU64,
    /// Artificial delay before answering `sendTx`, to keep a submission in flight.
    delay_ms: AtomicU64,
    /// Close the order socket instead of acknowledging the next submission, after the bytes were
    /// accepted and applied.
    ws_die_after_accept: AtomicBool,
}

impl VenueState {
    fn next_action(&self) -> Action {
        self.plan
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pop_front()
            .unwrap_or(Action::Ack)
    }

    /// Apply a transaction: the venue's counter advances **only** here, and only when the nonce is
    /// the one it is waiting for (`21104` otherwise, as the live venue answers).
    fn apply(&self, nonce: i64) -> bool {
        if nonce == self.venue_next.load(Ordering::Acquire) {
            self.venue_next.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }

    fn record(
        &self,
        transport: &'static str,
        nonce: i64,
        client_order_index: Option<i64>,
        applied: bool,
    ) {
        self.frames
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(Frame {
                transport,
                nonce,
                client_order_index,
                applied,
            });
    }

    /// The venue's own view of the account's resting orders. Reconciliation is answered from the
    /// ledger, so an order it never applied cannot be "found" by a test that hard-codes a body.
    fn active_orders(&self) -> Value {
        let frames = self
            .frames
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let orders: Vec<Value> = frames
            .iter()
            .filter(|frame| frame.applied)
            .enumerate()
            .map(|(index, frame)| {
                json!({
                    "order_index": 5000 + index,
                    "client_order_index": frame.client_order_index,
                    "account_index": ACCOUNT_INDEX,
                    "market_index": MARKET_INDEX,
                    "base_amount": BASE_AMOUNT.to_string(),
                    "price": PRICE.to_string(),
                    "is_ask": false,
                    "status": "open",
                })
            })
            .collect();
        json!({ "code": 200, "next_cursor": null, "orders": orders })
    }
}

/// The mock venue: REST base URL, order-socket URL, and the ledger behind both.
struct Venue {
    base_url: String,
    ws_url: String,
    state: Arc<VenueState>,
}

impl Venue {
    fn plan(&self, action: Action) {
        self.state
            .plan
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push_back(action);
    }

    fn frames(&self) -> Vec<Frame> {
        self.state
            .frames
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    fn sends(&self) -> u64 {
        self.state.sends.load(Ordering::Acquire)
    }

    fn nonce_reads(&self) -> u64 {
        self.state.nonce_reads.load(Ordering::Acquire)
    }

    fn delay(&self, milliseconds: u64) {
        self.state.delay_ms.store(milliseconds, Ordering::Release);
    }

    fn venue_next(&self) -> i64 {
        self.state.venue_next.load(Ordering::Acquire)
    }
}

async fn start_venue() -> Venue {
    let http = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the REST side");
    let http_address = http.local_addr().expect("REST address");
    let socket = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the order socket");
    let socket_address = socket.local_addr().expect("socket address");

    let state = Arc::new(VenueState {
        venue_next: AtomicI64::new(SEED_NONCE),
        plan: StdMutex::new(VecDeque::new()),
        frames: StdMutex::new(Vec::new()),
        paths: StdMutex::new(Vec::new()),
        sends: AtomicU64::new(0),
        nonce_reads: AtomicU64::new(0),
        delay_ms: AtomicU64::new(0),
        ws_die_after_accept: AtomicBool::new(false),
    });

    let rest_state = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = http.accept().await else {
                break;
            };
            let state = rest_state.clone();
            tokio::spawn(async move {
                let _ = serve_http(stream, state).await;
            });
        }
    });

    let socket_state = state.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = socket.accept().await else {
                break;
            };
            let state = socket_state.clone();
            tokio::spawn(async move { serve_socket(stream, state).await });
        }
    });

    Venue {
        base_url: format!("http://{http_address}"),
        ws_url: format!("ws://{socket_address}/stream"),
        state,
    }
}

/// One HTTP reply, ready to be written.
struct Reply {
    status: &'static str,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn json(value: Value) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/json",
            body: value.to_string(),
        }
    }

    /// A deadline, the way an edge reports one: a status and a page, never a venue reply.
    fn gateway_deadline() -> Self {
        Self {
            status: "504 Gateway Timeout",
            content_type: "text/html",
            body: "<html><body>504 Gateway Timeout</body></html>".to_string(),
        }
    }

    fn head(&self) -> String {
        format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
            self.status,
            self.content_type,
            self.body.len()
        )
    }
}

/// Serve requests on one keep-alive connection until the client goes away.
async fn serve_http(mut stream: TcpStream, state: Arc<VenueState>) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let mut buffer = Vec::new();
    loop {
        let Some((target, body)) = read_request(&mut stream, &mut buffer).await? else {
            return Ok(());
        };
        // Requests carry query strings; route on the path only.
        let path = target.split('?').next().unwrap_or(&target).to_string();
        state
            .paths
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(path.clone());

        let reply = match path.as_str() {
            "/api/v1/nextNonce" => {
                state.nonce_reads.fetch_add(1, Ordering::AcqRel);
                Reply::json(json!({
                    "code": 200,
                    "nonce": state.venue_next.load(Ordering::Acquire),
                }))
            }
            "/api/v1/sendTx" => rest_send(&state, &body).await,
            "/api/v1/accountActiveOrders" => Reply::json(state.active_orders()),
            _ => Reply::json(json!({ "code": 200 })),
        };

        stream.write_all(reply.head().as_bytes()).await?;
        stream.write_all(reply.body.as_bytes()).await?;
        stream.flush().await?;
    }
}

async fn rest_send(state: &Arc<VenueState>, body: &str) -> Reply {
    state.sends.fetch_add(1, Ordering::AcqRel);
    let wait = state.delay_ms.load(Ordering::Acquire);
    if wait > 0 {
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
    // Never panic here: a panic drops the keep-alive connection and turns a classification
    // assertion into a transport error, hiding what actually went wrong.
    let Some((nonce, client_order_index)) = form_tx(body) else {
        return Reply::json(json!({ "code": 400, "message": "unparsable tx_info" }));
    };

    match state.next_action() {
        Action::Refuse { code, message } => {
            state.record("rest", nonce, client_order_index, false);
            Reply::json(json!({ "code": code, "message": message }))
        }
        Action::Deadline { applied } => {
            let applied = applied && state.apply(nonce);
            state.record("rest", nonce, client_order_index, applied);
            Reply::gateway_deadline()
        }
        Action::Ack => {
            if !state.apply(nonce) {
                state.record("rest", nonce, client_order_index, false);
                return Reply::json(json!({ "code": 21104, "message": "invalid nonce" }));
            }
            state.record("rest", nonce, client_order_index, true);
            Reply::json(json!({ "code": 200, "tx_hash": format!("0x{nonce:x}") }))
        }
    }
}

/// The order socket. Accepts a frame only when its nonce is the one the venue is waiting for.
async fn serve_socket(stream: TcpStream, state: Arc<VenueState>) {
    let Ok(mut socket) = accept_async(stream).await else {
        return;
    };
    while let Some(next) = socket.next().await {
        let Ok(message) = next else { return };
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        // The client also sends `{"type":"PING"}`; only submissions get a reply.
        if frame.get("type").and_then(Value::as_str) != Some("jsonapi/sendtx") {
            continue;
        }
        let id = frame["data"]["id"].as_str().unwrap_or_default().to_string();
        state.sends.fetch_add(1, Ordering::AcqRel);
        let Some((nonce, client_order_index)) = ws_tx(&frame) else {
            let _ = socket
                .send(Message::Text(
                    json!({ "id": id, "code": 400, "message": "unparsable tx_info" }).to_string(),
                ))
                .await;
            continue;
        };

        let action = state.next_action();
        if let Action::Refuse { code, message } = action {
            state.record("ws", nonce, client_order_index, false);
            let reply = json!({ "id": id, "error": { "code": code, "message": message } });
            if socket.send(Message::Text(reply.to_string())).await.is_err() {
                return;
            }
            continue;
        }

        let silent = matches!(action, Action::Deadline { .. });
        let applied = match action {
            // A deadline the venue did not honour: the frame is consumed either way.
            Action::Deadline { applied } => applied && state.apply(nonce),
            _ => state.apply(nonce),
        };
        state.record("ws", nonce, client_order_index, applied);
        if state.ws_die_after_accept.swap(false, Ordering::AcqRel) {
            // The bytes were accepted (and applied); the acknowledgement never exists. The short
            // pause is what makes this "written, then the socket died" rather than a race with the
            // client's own write: the frame is marked transmitted first.
            tokio::time::sleep(Duration::from_millis(40)).await;
            return;
        }
        if silent {
            // Transmitted, and the answer never comes while the socket stays up: the client is left
            // to its own request deadline.
            continue;
        }
        let reply = if applied {
            json!({
                "id": id,
                "code": 200,
                "tx_hash": [format!("0x{nonce:x}")],
                "predicted_execution_time_ms": 1,
                "volume_quota_remaining": 4999
            })
        } else {
            json!({ "id": id, "error": { "code": 21104, "message": "invalid nonce" } })
        };
        if socket.send(Message::Text(reply.to_string())).await.is_err() {
            return;
        }
    }
}

/// Read one HTTP request, returning `(target, body)`. `None` on a clean EOF.
async fn read_request(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
) -> std::io::Result<Option<(String, String)>> {
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(head_end) = find(buffer, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
            let target = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let body_start = head_end + 4;
            while buffer.len() < body_start + length {
                let read = stream.read(&mut chunk).await?;
                if read == 0 {
                    return Ok(None);
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
            let body =
                String::from_utf8_lossy(&buffer[body_start..body_start + length]).to_string();
            buffer.drain(..body_start + length);
            return Ok(Some((target, body)));
        }
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The `(nonce, client_order_index)` of a REST submission, read from its form-encoded `tx_info`.
fn form_tx(body: &str) -> Option<(i64, Option<i64>)> {
    let encoded = body
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "tx_info")
        .map(|(_, value)| value)?;
    let value: Value = serde_json::from_str(&percent_decode(encoded)).ok()?;
    Some((signed_nonce(&value)?, signed_client_order_index(&value)))
}

/// The same pair, from an order-socket frame's `data.tx_info`.
fn ws_tx(frame: &Value) -> Option<(i64, Option<i64>)> {
    let info = frame.get("data")?.get("tx_info")?;
    Some((signed_nonce(info)?, signed_client_order_index(info)))
}

/// Signed payloads are PascalCase; both spellings are accepted so the test does not depend on which
/// one a tx type renders.
fn signed_nonce(info: &Value) -> Option<i64> {
    info.get("Nonce")
        .or_else(|| info.get("nonce"))
        .and_then(Value::as_i64)
}

fn signed_client_order_index(info: &Value) -> Option<i64> {
    info.get("ClientOrderIndex")
        .or_else(|| info.get("client_order_index"))
        .and_then(Value::as_i64)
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

/// A good-till-time order needs its own `order_expiry` (distinct from the transaction's
/// `expired_at`, which the session resolves). Ten minutes out, as the venue requires.
fn order_expiry() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_millis() as i64;
    now + 600_000
}

fn order(client_order_index: i64) -> CreateOrderTx {
    CreateOrderTx::new(
        MARKET_INDEX,
        client_order_index,
        BASE_AMOUNT,
        PRICE,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        order_expiry(),
    )
}

async fn connect(venue: &Venue, with_socket: bool, max_in_flight: usize) -> Session {
    Session::connect(SessionConfig {
        base_url: venue.base_url.clone(),
        ws_url: if with_socket {
            Some(venue.ws_url.clone())
        } else {
            None
        },
        private_key_hex: DUMMY_KEY.to_string(),
        account_index: ACCOUNT_INDEX,
        api_key_index: API_KEY_INDEX,
        chain_id: CHAIN_ID_MAINNET,
        max_in_flight,
        prewarm_connections: 0,
    })
    .await
    .expect("the session connects to the in-process venue")
}

/// Submit one order and return the failure, or panic with what was accepted instead.
async fn submit_expecting_failure(session: &Session, tx: &mut CreateOrderTx) -> SubmitError {
    match session.submit(tx).await {
        Err(error) => error,
        Ok(ack) => panic!("the submission was expected to fail, but was accepted: {ack:?}"),
    }
}

async fn submit_expecting_success(session: &Session, tx: &mut CreateOrderTx) {
    match session.submit(tx).await {
        Ok(_) => {}
        Err(error) => panic!("the submission was expected to succeed, but failed: {error}"),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// 1. The deadline arrived, the order did.
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_applied_submit_without_an_ack_is_ambiguous_and_is_never_resent() {
    // The expensive case: the venue consumed the submit and applied it, and the acknowledgement was
    // lost. Resubmitting would double the position, so the classification has to say "unknown" and
    // the nonce must stay spent — the venue has consumed it, and handing it back locally would make
    // the *next* order collide with the one that is already resting.
    let venue = start_venue().await;
    venue.plan(Action::Deadline { applied: true });
    let session = connect(&venue, false, 8).await;
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE),
        "priming must not consume a nonce"
    );

    let mut first = order(1);
    let error = submit_expecting_failure(&session, &mut first).await;
    assert!(
        matches!(error, SubmitError::Ambiguous(_)),
        "a consumed submit with no usable answer is Ambiguous, got {error:?}"
    );
    assert!(
        error.may_have_executed(),
        "the order is resting; reporting 'did not execute' tells a market maker to resubmit into a \
         double fill: {error}"
    );
    assert!(
        !error.safe_to_resubmit(),
        "an ambiguous submit must never be classified resubmit-safe: {error}"
    );
    assert!(
        error.to_string().contains("504"),
        "the transport's answer must survive into the message an operator reads: {error}"
    );

    // The regression that costs a key: `release_if_last` on an ambiguous outcome. It hands the
    // venue-consumed nonce back, and the next order is refused `21104` — or, worse, collides.
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE + 1),
        "the nonce of an ambiguous submit must stay consumed, never returned to the allocator"
    );

    // Nothing may be retried behind the caller's back.
    assert_eq!(venue.sends(), 1, "one explicit submit, one submission");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        venue.sends(),
        1,
        "the session must not resubmit an ambiguous transaction on its own"
    );

    // Reconciliation: the venue's own ledger is the answer, and it says the order is there.
    let page = session
        .client()
        .get_account_active_orders(ACCOUNT_INDEX, Some(MARKET_INDEX as u32), None, None)
        .await
        .expect("the venue answers the reconciliation read");
    let present = page
        .items
        .iter()
        .any(|resting| resting.client_order_index == Some(1));
    assert!(
        present,
        "the ambiguous submit did land; reconciliation has to be able to see it, or a caller \
         cannot tell this case from the next test's"
    );

    let before = venue.frames();
    assert_eq!(before.len(), 1, "exactly one frame reached the venue");
    assert_eq!(before[0].nonce, SEED_NONCE);
    assert!(before[0].applied, "the venue applied it");

    // The order was reconciled as executed, so it must not be re-signed or re-sent: the next
    // submission is a *different* order on a *fresh* nonce.
    let mut following = order(2);
    submit_expecting_success(&session, &mut following).await;

    let frames = venue.frames();
    assert_eq!(
        frames.len(),
        2,
        "reconciling an executed order must not add a second frame"
    );
    assert_eq!(
        frames[1].nonce,
        SEED_NONCE + 1,
        "the following submit needs a fresh nonce; reusing the ambiguous one is a double submit"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame.nonce == SEED_NONCE)
            .count(),
        1,
        "the ambiguous frame must appear exactly once: never re-sent on its nonce"
    );
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame.client_order_index == Some(1))
            .count(),
        1,
        "the same logical order must not be re-signed onto a fresh nonce: that is the \
         'fall back to REST with a new nonce' double fill"
    );
    assert_eq!(
        frames[1].client_order_index,
        Some(2),
        "the second frame is the second order, not a replay of the first"
    );
    assert_eq!(venue.venue_next(), SEED_NONCE + 2);
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE + 2),
        "after a reconciled order the local stream and the venue's must still agree"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 2. The deadline arrived, the order did not.
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vanished_submit_is_not_auto_retried_and_its_nonce_is_only_reused_after_a_venue_read() {
    // The mirror image: the venue never applied it, so its own counter did not move. The session may
    // continue — but only by re-reading the venue's value, never by assuming the submit was free.
    // A blind resubmit here would be harmless; a blind *retry of every ambiguity* is not, because
    // the session cannot know which of the two cases it is in.
    let venue = start_venue().await;
    venue.plan(Action::Deadline { applied: false });
    let session = connect(&venue, false, 8).await;

    let mut first = order(1);
    let error = submit_expecting_failure(&session, &mut first).await;
    assert!(
        matches!(error, SubmitError::Ambiguous(_)),
        "got {error:?} after a deadline with no venue reply"
    );
    assert!(error.may_have_executed());
    assert!(!error.safe_to_resubmit());

    // Locally consumed even though the venue did not consume it: the two are different streams and
    // only the venue knows whether the bytes arrived.
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE + 1),
        "an ambiguous submit must never hand its nonce back on its own"
    );
    assert_eq!(venue.sends(), 1);

    let reads_before = venue.nonce_reads();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        venue.sends(),
        1,
        "the SDK must not automatically resubmit a submit whose outcome it cannot know"
    );

    // The session may continue. Any reuse of the value happens because the venue itself reported it
    // as unused — that is the ordering the healing rule exists to enforce.
    let mut following = order(2);
    submit_expecting_success(&session, &mut following).await;

    assert!(
        venue.nonce_reads() > reads_before,
        "the ambiguity must mark the stream suspect: the next allocation has to re-read \
         /nextNonce from the venue instead of trusting the local count"
    );
    assert_eq!(
        venue.sends(),
        2,
        "one transport call per explicit submit attempt; the count must not grow on its own"
    );
    let frames = venue.frames();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        frames[1].nonce, SEED_NONCE,
        "the value was reused only because the venue reported it as next; anything else is a guess"
    );
    assert_eq!(venue.venue_next(), SEED_NONCE + 1);
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE + 1),
        "one nonce consumed by the accepted order, none lost to the ambiguity"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 3. Written, then the socket died before the ack.
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_socket_that_dies_after_the_write_is_ambiguous_not_never_sent() {
    // "I wrote the bytes and then the socket died" is the one failure a naive SDK is tempted to call
    // "never sent" and retry. The venue had already applied it.
    let venue = start_venue().await;
    venue
        .state
        .ws_die_after_accept
        .store(true, Ordering::Release);
    let session = connect(&venue, true, 8).await;
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE),
        "priming must not consume a nonce"
    );

    let mut first = order(1);
    let error = submit_expecting_failure(&session, &mut first).await;
    assert!(
        matches!(error, SubmitError::Ambiguous(_)),
        "bytes written then a dead socket is outcome-unknown, not never-sent: {error:?}"
    );
    assert!(error.may_have_executed());
    assert!(!error.safe_to_resubmit());

    // The venue's side of the story: it applied the frame before the socket went away.
    let frames = venue.frames();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].transport, "ws");
    assert_eq!(frames[0].nonce, SEED_NONCE);
    assert!(
        frames[0].applied,
        "the frame the client gave up on is exactly the one that executed"
    );

    // Nonce accounting: spent, not rewound.
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE + 1),
        "a written frame consumes its nonce whatever the ack did"
    );

    // A caller must not be able to keep trusting the transport silently.
    let socket = session
        .ws()
        .expect("the session was built with an order socket");
    assert!(
        !socket.is_connected(),
        "the order socket died; reporting it as connected would keep a bot writing into it"
    );

    // ...and the nonce stream must be marked suspect, so the next allocation re-reads the venue
    // rather than trusting a count that a dropped frame has already invalidated.
    let reads_before = venue.nonce_reads();
    let mut following = order(2);
    let second = submit_expecting_failure(&session, &mut following).await;
    assert!(
        matches!(second, SubmitError::NotSent(_)),
        "a write the dead socket refused never left the process, so it is NotSent: {second:?}"
    );
    assert!(
        !second.may_have_executed(),
        "the refused write cannot have executed: {second}"
    );
    assert!(
        venue.nonce_reads() > reads_before,
        "the ambiguous submit must mark the nonce stream suspect: the next allocation has to \
         re-read the venue before handing anything out"
    );
    assert_eq!(
        venue.sends(),
        1,
        "the ambiguous frame must never be re-sent, not even on the next submit"
    );
    assert_eq!(
        session.nonces().peek(),
        Some(SEED_NONCE + 1),
        "the refused write handed its nonce back, so the stream matches the venue's next value \
         and no value was lost to the dead socket"
    );

    // A fresh session against the same venue proves the accounting was right rather than merely
    // quiet: the ambiguous order consumed exactly one venue nonce, and the next order continues.
    let recovered = connect(&venue, false, 8).await;
    assert_eq!(recovered.nonces().peek(), Some(SEED_NONCE + 1));
    let mut after = order(3);
    submit_expecting_success(&recovered, &mut after).await;
    let frames = venue.frames();
    assert_eq!(frames.len(), 2);
    assert_eq!(
        frames[1].nonce,
        SEED_NONCE + 1,
        "no gap: the venue's sequence continued where the ambiguous order left it"
    );
    assert_eq!(
        frames.iter().filter(|frame| frame.applied).count(),
        2,
        "each of the two orders executed exactly once"
    );
}

// ─────────────────────────────────────────────────────────────────────────
// 4. The retry-safety matrix
// ─────────────────────────────────────────────────────────────────────────

/// What the transport knows about the bytes, independent of how the SDK classifies the outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Written {
    /// Provably never left the process (refused locally, or the write was refused).
    Never,
    /// The venue answered about them, so they certainly arrived.
    Yes,
    /// They may or may not have arrived: the frame was handed to a transport that then went quiet.
    Unknown,
}

struct Row {
    variant: &'static str,
    error: SubmitError,
    written: Written,
    may_have_executed: bool,
    safe_to_resubmit: bool,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_retry_safety_matrix_matches_the_documented_intent() {
    // Every `SubmitError` variant, produced by the real submission path against the mock rather than
    // constructed by hand: a matrix built from literals can stay green while the classifier drifts.
    let venue = start_venue().await;
    let session = connect(&venue, false, 8).await;

    // NotSent: refused locally before a nonce was taken.
    let mut invalid = order(1);
    invalid.base_amount = 0;
    let not_sent = submit_expecting_failure(&session, &mut invalid).await;
    assert!(
        matches!(not_sent, SubmitError::NotSent(_)),
        "a zero-size order is refused before signing, got {not_sent:?}"
    );

    // Rejected: the venue answered and refused.
    venue.plan(Action::Refuse {
        code: 21711,
        message: "invalid expiry",
    });
    let rejected = submit_expecting_failure(&session, &mut order(2)).await;
    assert!(
        matches!(rejected, SubmitError::Rejected(_)),
        "a venue error reply is a refusal, got {rejected:?}"
    );

    // RateLimited: same transport, same "nothing was applied", different instruction.
    venue.plan(Action::Refuse {
        code: 23000,
        message: "Too Many Requests!:  Not enough volume quota",
    });
    let rate_limited = submit_expecting_failure(&session, &mut order(3)).await;
    assert!(
        matches!(rate_limited, SubmitError::RateLimited { code: 23000, .. }),
        "the quota code must keep its own variant, got {rate_limited:?}"
    );

    // Ambiguous: transmitted, no usable answer.
    venue.plan(Action::Deadline { applied: false });
    let ambiguous = submit_expecting_failure(&session, &mut order(4)).await;
    assert!(
        matches!(ambiguous, SubmitError::Ambiguous(_)),
        "got {ambiguous:?}"
    );

    // QueueFull: refused before a nonce was allocated, because one submission is already out.
    venue.delay(200);
    let saturated = connect(&venue, false, 1).await;
    let held = {
        let saturated = saturated.clone();
        tokio::spawn(async move { saturated.submit(&mut order(10)).await })
    };
    tokio::time::sleep(Duration::from_millis(40)).await;
    let queue_full = submit_expecting_failure(&saturated, &mut order(11)).await;
    venue.delay(0);
    match held.await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => panic!("the held submission must be acknowledged: {error}"),
        Err(error) => panic!("the held submission task failed: {error}"),
    }
    assert!(
        matches!(queue_full, SubmitError::QueueFull { max: 1 }),
        "a saturated session must refuse, got {queue_full:?}"
    );

    // Closed: the session was shut down.
    saturated.shutdown();
    let closed = submit_expecting_failure(&saturated, &mut order(12)).await;
    assert!(matches!(closed, SubmitError::Closed), "got {closed:?}");

    let rows = vec![
        Row {
            variant: "NotSent",
            error: not_sent,
            written: Written::Never,
            may_have_executed: false,
            safe_to_resubmit: true,
        },
        Row {
            variant: "Rejected",
            error: rejected,
            written: Written::Yes,
            may_have_executed: false,
            safe_to_resubmit: true,
        },
        Row {
            variant: "RateLimited",
            error: rate_limited,
            written: Written::Yes,
            may_have_executed: false,
            safe_to_resubmit: true,
        },
        Row {
            variant: "Ambiguous",
            error: ambiguous,
            written: Written::Unknown,
            may_have_executed: true,
            safe_to_resubmit: false,
        },
        Row {
            variant: "QueueFull",
            error: queue_full,
            written: Written::Never,
            may_have_executed: false,
            safe_to_resubmit: true,
        },
        Row {
            variant: "Closed",
            error: closed,
            written: Written::Never,
            may_have_executed: false,
            safe_to_resubmit: true,
        },
    ];

    for row in &rows {
        let name = row.variant;
        assert_eq!(
            row.error.may_have_executed(),
            row.may_have_executed,
            "{name}: may_have_executed"
        );
        assert_eq!(
            row.error.safe_to_resubmit(),
            row.safe_to_resubmit,
            "{name}: safe_to_resubmit"
        );
        // The combination that actually loses money is "I cannot prove the bytes never arrived" being
        // reported as "it did not execute". Note that this is *not* the same as "bytes were written":
        // Rejected and RateLimited were written and are correctly reported as not executed, because
        // the venue said so about them. The unknown case has no such statement behind it.
        if row.written == Written::Unknown {
            assert!(
                row.error.may_have_executed(),
                "{name}: bytes may have arrived, so it must not claim the transaction did not execute"
            );
            assert!(
                !row.error.safe_to_resubmit(),
                "{name}: bytes may have arrived, so a resubmit must not be advertised as safe"
            );
        }
        // Nothing is both "may have executed" and resubmit-safe.
        if row.error.may_have_executed() {
            assert!(
                !row.error.safe_to_resubmit(),
                "{name}: contradictory advice"
            );
        }
    }

    // The two required contrasts, spelled out rather than left implicit in the table.
    let refusal = rows
        .iter()
        .find(|row| row.variant == "Rejected")
        .map(|row| &row.error)
        .expect("the Rejected row is in the table");
    assert!(
        refusal.safe_to_resubmit(),
        "a refusal did not execute, so the same transaction can be corrected and resent: {refusal}"
    );
    assert!(
        !refusal.may_have_executed(),
        "the venue said no; reporting 'may have executed' costs a reconciliation per refused quote"
    );

    let quota = rows
        .iter()
        .find(|row| row.variant == "RateLimited")
        .map(|row| &row.error)
        .expect("the RateLimited row is in the table");
    assert!(
        quota.safe_to_resubmit(),
        "a quota refusal was not applied, so resubmitting after a backoff cannot double up: {quota}"
    );
    match quota {
        SubmitError::RateLimited { code, message } => {
            assert_eq!(*code, 23000);
            assert!(
                message.contains("quota"),
                "the venue's own words must survive: {message}"
            );
        }
        other => panic!("a quota refusal must not collapse into a plain refusal: {other:?}"),
    }
    assert!(
        quota.to_string().starts_with("rate limited"),
        "back off, not reprice: a caller that cannot tell the two apart resends into the same wall, \
         got {quota}"
    );

    // `SubmitError` has no `is_retryable` of its own; retryability of the *transport* failure is
    // `WsOrderError::is_retryable`, and it promises exactly one thing: the frame was provably never
    // transmitted. It must therefore never be true for something that may have executed.
    let transport_cases: Vec<(WsOrderError, bool)> = vec![
        (WsOrderError::NotConnected, true),
        (WsOrderError::Shutdown, true),
        (WsOrderError::SendFailed("pipe closed".to_string()), true),
        (WsOrderError::TooManyInFlight { max: 1 }, true),
        (WsOrderError::InvalidTxInfo("array"), true),
        (WsOrderError::Encode("bad utf8".to_string()), true),
        (
            WsOrderError::Disconnected("reset by peer".to_string()),
            false,
        ),
        (
            WsOrderError::Timeout {
                id: "tx_1".to_string(),
                timeout: Duration::from_millis(5),
            },
            false,
        ),
        (WsOrderError::UnexpectedReply("garbled".to_string()), false),
        (
            WsOrderError::Server {
                code: "21711".to_string(),
                message: "invalid expiry".to_string(),
            },
            false,
        ),
    ];
    for (error, retryable) in transport_cases {
        assert_eq!(error.is_retryable(), retryable, "is_retryable: {error}");
        if error.is_retryable() {
            assert!(
                !error.may_have_executed(),
                "is_retryable claims the frame never left the process, so it cannot also \
                 admit execution: {error}"
            );
        }
    }
}
