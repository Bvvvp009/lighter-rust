//! The nonce guarantee a market maker needs: **no failed signatures under a parallel runtime**.
//!
//! `Session` exists because assembling a REST client, a WebSocket trader and N worker tasks by hand
//! gives each of them its own nonce sequence, and the venue answers `21104`. These tests run the
//! session against a loopback HTTP server and assert on what actually arrived:
//!
//! * every concurrent submission gets a distinct nonce, and the set of nonces is exactly the
//!   contiguous range the server seeded — no duplicates, no gaps;
//! * frames arrive in nonce order even though 32 tasks are competing (the dispatch lock covers
//!   allocate → sign → write, not the ack wait);
//! * a locally refused submission never burns a nonce, so the next order does not leave a hole.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use api_client::session::{Session, SessionConfig, SubmitError};
use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";
const ACCOUNT_INDEX: i64 = 692_603;
const API_KEY_INDEX: u8 = 5;
const SEED_NONCE: i64 = 1000;

/// What the server saw, in arrival order.
#[derive(Default)]
struct Observed {
    /// Nonce of every `sendTx`, in the order the requests arrived.
    send_nonces: Vec<i64>,
    /// Count of each path, so a test can prove warmup actually happened.
    paths: Vec<String>,
}

struct Mock {
    base_url: String,
    observed: Arc<StdMutex<Observed>>,
    /// Artificial delay inside `sendTx`, to keep a submission in flight.
    delay: Arc<AtomicU64>,
    /// The venue's own view of the next nonce. It advances **only when a transaction is accepted** —
    /// the behaviour measured live (a refused transaction leaves it untouched), which is what makes a
    /// refusal leave a gap unless the client re-syncs. Exposed so a test can assert what the venue
    /// thinks, independently of what the client logged.
    venue_next: Arc<AtomicI64>,
    /// Refuse the next `sendTx` with this venue code (0 = do not refuse).
    fail_next_send: Arc<AtomicI64>,
    /// The code that refusal carries.
    refusal_code: Arc<AtomicI64>,
}

async fn start_mock() -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback bind");
    let address = listener.local_addr().expect("address");
    let observed = Arc::new(StdMutex::new(Observed::default()));
    let delay = Arc::new(AtomicU64::new(0));
    let venue_next = Arc::new(AtomicI64::new(SEED_NONCE));
    let fail_next_send = Arc::new(AtomicI64::new(0));
    let refusal_code = Arc::new(AtomicI64::new(21711));

    let sink = observed.clone();
    let delay_handle = delay.clone();
    let nonce_handle = venue_next.clone();
    let fail_handle = fail_next_send.clone();
    let code_handle = refusal_code.clone();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let sink = sink.clone();
            let delay = delay_handle.clone();
            let venue_next = nonce_handle.clone();
            let fail_next = fail_handle.clone();
            let refusal_code = code_handle.clone();
            tokio::spawn(async move {
                let _ = serve(stream, sink, delay, venue_next, fail_next, refusal_code).await;
            });
        }
    });

    Mock {
        base_url: format!("http://{address}"),
        observed,
        delay,
        venue_next,
        fail_next_send,
        refusal_code,
    }
}

/// Serve requests on one keep-alive connection until the client goes away.
async fn serve(
    mut stream: TcpStream,
    observed: Arc<StdMutex<Observed>>,
    delay: Arc<AtomicU64>,
    venue_next: Arc<AtomicI64>,
    fail_next: Arc<AtomicI64>,
    refusal_code: Arc<AtomicI64>,
) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let mut buffer = Vec::new();
    loop {
        let Some(request) = read_request(&mut stream, &mut buffer).await? else {
            return Ok(());
        };
        let (target, body) = request;
        // Requests carry query strings (`?account_index=..`); route on the path only.
        let path = target.split('?').next().unwrap_or(&target).to_string();
        observed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .paths
            .push(path.clone());

        let response = match path.as_str() {
            "/api/v1/nextNonce" => {
                json!({ "code": 200, "nonce": venue_next.load(Ordering::Acquire) })
            }
            "/api/v1/sendTx" => {
                let wait = delay.load(Ordering::Acquire);
                if wait > 0 {
                    tokio::time::sleep(Duration::from_millis(wait)).await;
                }
                match nonce_of(&body) {
                    Some(nonce) if fail_next.swap(0, Ordering::AcqRel) != 0 => {
                        // A venue refusal: it does **not** consume the nonce.
                        observed
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .send_nonces
                            .push(nonce);
                        let code = refusal_code.load(Ordering::Acquire);
                        let message = if code == 23000 {
                            "Too Many Requests!:  Not enough volume quota"
                        } else {
                            "invalid expiry"
                        };
                        json!({ "code": code, "message": message })
                    }
                    Some(nonce) => {
                        observed
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .send_nonces
                            .push(nonce);
                        venue_next.fetch_add(1, Ordering::AcqRel);
                        json!({ "code": 200, "tx_hash": format!("0x{nonce:x}") })
                    }
                    // A panic here would drop the keep-alive connection and take every other
                    // in-flight request down with it; answer with the venue's own shape instead.
                    None => json!({ "code": 400, "message": "unparsable tx_info" }),
                }
            }
            _ => json!({ "code": 200 }),
        }
        .to_string();

        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            response.len()
        );
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(response.as_bytes()).await?;
        stream.flush().await?;
    }
}

/// Read one HTTP request, returning `(path, body)`. `None` on a clean EOF.
async fn read_request(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
) -> std::io::Result<Option<(String, String)>> {
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(head_end) = find(buffer, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
            let path = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let content_length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let body_start = head_end + 4;
            while buffer.len() < body_start + content_length {
                let read = stream.read(&mut chunk).await?;
                if read == 0 {
                    return Ok(None);
                }
                buffer.extend_from_slice(&chunk[..read]);
            }
            let body = String::from_utf8_lossy(&buffer[body_start..body_start + content_length])
                .to_string();
            buffer.drain(..body_start + content_length);
            return Ok(Some((path, body)));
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

/// Pull `nonce` out of the form-encoded `tx_info` field.
fn nonce_of(body: &str) -> Option<i64> {
    let encoded = body
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "tx_info")
        .map(|(_, value)| value)?;
    let decoded = percent_decode(encoded);
    let value: serde_json::Value = serde_json::from_str(&decoded).ok()?;
    // Signed payloads are PascalCase (`Nonce`); accept both spellings so the test does not
    // depend on which one a given tx type renders.
    value
        .get("Nonce")
        .or_else(|| value.get("nonce"))
        .and_then(serde_json::Value::as_i64)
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
        .expect("clock")
        .as_millis() as i64;
    now + 600_000
}

fn order(client_order_index: i64) -> CreateOrderTx {
    CreateOrderTx::new(
        1,
        client_order_index,
        30,
        47_000,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        order_expiry(),
    )
}

async fn session(mock: &Mock, max_in_flight: usize) -> Session {
    Session::connect(SessionConfig {
        base_url: mock.base_url.clone(),
        ws_url: None,
        private_key_hex: DUMMY_KEY.to_string(),
        account_index: ACCOUNT_INDEX,
        api_key_index: API_KEY_INDEX,
        chain_id: CHAIN_ID_MAINNET,
        max_in_flight,
        prewarm_connections: 1,
    })
    .await
    .expect("session connects to the loopback mock")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_submits_never_reuse_a_nonce() {
    let mock = start_mock().await;
    let session = session(&mock, 256).await;

    const TASKS: usize = 32;
    const PER_TASK: usize = 4;

    let mut handles = Vec::new();
    for task in 0..TASKS {
        let session = session.clone();
        handles.push(tokio::spawn(async move {
            let mut failures = Vec::new();
            for index in 0..PER_TASK {
                let mut tx = order((task * PER_TASK + index) as i64);
                if let Err(error) = session.submit(&mut tx).await {
                    failures.push(error.to_string());
                }
            }
            failures
        }));
    }
    for handle in handles {
        let failures = handle.await.expect("task completes");
        assert!(failures.is_empty(), "no submit may fail: {failures:?}");
    }

    let observed = mock
        .observed
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let total = TASKS * PER_TASK;
    assert_eq!(
        observed.send_nonces.len(),
        total,
        "every submit must reach the venue"
    );

    let mut sorted = observed.send_nonces.clone();
    sorted.sort_unstable();
    let expected: Vec<i64> = (SEED_NONCE..SEED_NONCE + total as i64).collect();
    assert_eq!(
        sorted, expected,
        "nonces must be exactly the seeded range: no duplicate (21104) and no gap"
    );

    let mut ascending = observed.send_nonces.clone();
    ascending.sort_unstable();
    assert_eq!(
        observed.send_nonces, ascending,
        "frames must arrive in nonce order; the dispatch lock covers allocate -> sign -> write"
    );

    assert!(
        observed
            .paths
            .iter()
            .filter(|path| *path == "/api/v1/nextNonce")
            .count()
            >= 1,
        "the session seeds its nonce stream during connect, not inside the first order"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_full_refuses_before_taking_a_nonce() {
    let mock = start_mock().await;
    let session = session(&mock, 1).await;
    // Hold the only slot for 300 ms so the other submissions are refused.
    mock.delay.store(300, Ordering::Release);

    let held = {
        let session = session.clone();
        tokio::spawn(async move {
            let mut tx = order(1);
            session.submit(&mut tx).await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut refusals = 0;
    for index in 0..3 {
        let mut tx = order(10 + index);
        match session.submit(&mut tx).await {
            Err(SubmitError::QueueFull { .. }) => refusals += 1,
            other => panic!("expected QueueFull, got {other:?}"),
        }
    }
    assert_eq!(
        refusals, 3,
        "a saturated session must refuse, not queue forever"
    );

    held.await
        .expect("held submit finishes")
        .expect("the held submit succeeds");

    let observed = mock
        .observed
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(
        observed.send_nonces,
        vec![SEED_NONCE],
        "refused submissions must not have consumed a nonce or reached the venue"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locally_refused_submit_leaves_no_nonce_gap() {
    let mock = start_mock().await;
    let session = session(&mock, 8).await;

    // `base_amount == 0` is rejected by local validation, so this must never be signed or sent.
    let mut invalid = CreateOrderTx::new(
        1,
        1,
        0, // zero size: local validation rejects this before a nonce is taken
        47_000,
        false,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        order_expiry(),
    );
    match session.submit(&mut invalid).await {
        Err(SubmitError::NotSent(reason)) => {
            assert!(
                reason.contains("validation"),
                "a local rejection must be classified as NotSent: {reason}"
            );
        }
        other => panic!("expected NotSent, got {other:?}"),
    }

    let mut valid = order(2);
    session.submit(&mut valid).await.expect("valid submit");

    let observed = mock
        .observed
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(
        observed.send_nonces,
        vec![SEED_NONCE],
        "the refused submit must not have burned the seeded nonce"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_session_refuses_without_sending() {
    let mock = start_mock().await;
    let session = session(&mock, 4).await;
    session.shutdown();

    let mut tx = order(1);
    match session.submit(&mut tx).await {
        Err(error) => {
            assert!(matches!(error, SubmitError::Closed));
            assert!(error.safe_to_resubmit());
            assert!(!error.may_have_executed());
        }
        Ok(_) => panic!("a closed session must not submit"),
    }
    let observed = mock
        .observed
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    assert!(observed.send_nonces.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_venue_rejection_resyncs_instead_of_leaving_a_gap() {
    // Measured live (mainnet, 2026-12-08): a refused transaction does **not** consume the venue's
    // nonce, and the stream is strictly sequential — writing the next nonce after a refusal gets
    // `21104` on every subsequent order until the client re-reads `/nextNonce`. The session must
    // therefore heal itself; a bot that has to remember this will forget it under load.
    let mock = start_mock().await;
    let session = session(&mock, 4).await;

    mock.refusal_code.store(21711, Ordering::Release);
    mock.fail_next_send.store(21711, Ordering::Release);
    let mut refused = order(1);
    match session.submit(&mut refused).await {
        Err(SubmitError::Rejected(reason)) => {
            assert!(
                reason.contains("21711"),
                "venue code must survive: {reason}"
            );
        }
        other => panic!("expected the venue's refusal, got {other:?}"),
    }

    // No manual resync here: the next submission is the one that has to notice.
    let mut after = order(2);
    session
        .submit(&mut after)
        .await
        .expect("the session heals the stream on its own");

    let observed = mock
        .observed
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    assert_eq!(
        observed.send_nonces,
        vec![SEED_NONCE, SEED_NONCE],
        "the refused nonce must be reused, not skipped: the venue never consumed it"
    );
    assert_eq!(
        mock.venue_next.load(Ordering::Acquire),
        SEED_NONCE + 1,
        "exactly one transaction was applied venue-side"
    );
    let resyncs = observed
        .paths
        .iter()
        .filter(|path| *path == "/api/v1/nextNonce")
        .count();
    assert!(
        resyncs >= 2,
        "expected the connect-time prime plus a healing re-read, saw {resyncs}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rate_limited_rejection_is_reported_as_retryable() {
    // The venue's own quota refusal (`23000`) arrives as a normal transaction reply, not an HTTP 429.
    let mock = start_mock().await;
    let session = session(&mock, 4).await;

    mock.refusal_code.store(23000, Ordering::Release);
    mock.fail_next_send.store(23000, Ordering::Release);
    let mut tx = order(1);
    let error = session.submit(&mut tx).await.expect_err("refused");
    match &error {
        SubmitError::RateLimited { code, .. } => assert_eq!(*code, 23000),
        other => panic!("a quota refusal must be reported as retryable, got {other:?}"),
    }
    assert!(!error.may_have_executed(), "a quota refusal never applies");
    assert!(
        error.safe_to_resubmit(),
        "nothing was applied, so a retry cannot double up: {error}"
    );
}
