//! What a `sendTx` reply means, decided from the reply rather than from the status line.
//!
//! `submit_signed` used to derive the error code from the HTTP status whenever the body did not
//! carry one, and everything downstream believed it. A `504` with a `null` body therefore became
//! `Lighter error (code 504)` — the spelling `session::classify_rest` reads as *"the venue refused
//! it, it did not execute, resubmit"* — for the one case where the transaction may well have been
//! applied and only the answer was lost. The caller resubmits and the position doubles.
//!
//! The rule these tests pin down is that the two are separate claims:
//!
//! | status      | body `code`         | `ApiError`                        | session class |
//! |-------------|---------------------|-----------------------------------|---------------|
//! | 5xx         | anything, incl. code| `HTTP <status>: <body>`           | `Ambiguous`   |
//! | 4xx         | non-200 (num/str)   | `Lighter error (code N): <msg>`   | `Rejected`    |
//! | 4xx         | missing / `200`     | `HTTP <status>: <body>`           | `Ambiguous`   |
//! | 2xx         | non-200 (num/str)   | `Lighter error (code N): <msg>`   | `Rejected`    |
//! | 2xx         | `200` or missing    | `Ok`                              | success       |
//! | any non-2xx | not JSON            | `sendTx reply was not JSON (HTTP…)`| `Ambiguous`  |
//!
//! Every case is driven through a real `submit_signed` call — a real `reqwest` client and a real
//! signature — against a `TcpListener` on loopback. The session-level assertions go through
//! `Session::submit`, so they use the crate's own classifier rather than a copy of it.
//!
//! The venue's own field parsing has one more trap, covered at the bottom: `code` arrives quoted
//! often enough that reading it with `as_i64()` alone turned a refusal into an acceptance.
//!
//! The same two-claims rule was missing from the **guarded REST** path:
//! `api_error_for_failed_response` (behind `SendGuarded::send_guarded`, so behind every guarded GET
//! and POST, `send_tx_batch_raw` included) used to return the venue-refusal shape for any body with
//! an integer `code`, whatever the status. A 502/504 whose body happened to carry `{"code":N}` was
//! therefore a `Rejected` — "did not execute, safe to resubmit" — precisely when the request may
//! have landed. Those cases are at the bottom too, driven through the crate's own classifier.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

use api_client::session::classify_rest;
use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use api_client::{ApiError, LighterClient, Session, SessionConfig, SubmitError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A throwaway 40-byte Schnorr key. It signs these requests and never leaves loopback.
const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

const ACCOUNT_INDEX: i64 = 692_603;
const API_KEY_INDEX: u8 = 5;

/// The nonce every seed read is answered with. The value itself is irrelevant: the tests assert on
/// the classification of the `sendTx` reply, not on nonce allocation.
const SEED_NONCE: i64 = 1000;

const ORDER_EXPIRY: i64 = 4_102_444_800_000;

// ─────────────────────────────────────────────────────────────────────────
// A one-request-per-connection mock venue
// ─────────────────────────────────────────────────────────────────────────

/// One scripted reply. `body` is written verbatim, so it can be `null`, `{}`, an empty body, or a
/// gateway's own idea of JSON — the point is that nothing rationalises it for the client.
#[derive(Clone, Debug)]
struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.to_string(),
        }
    }

    /// A reply with no body at all, which is what a bare gateway failure often looks like.
    fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: String::new(),
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

/// A loopback venue.
///
/// `/api/v1/sendTx` is answered from `replies` in order, repeating the last one; `/nextNonce` always
/// returns [`SEED_NONCE`]; anything else (the warmup request) gets a bare ack. Path-routed rather
/// than a single ordered queue so a session's nonce healing cannot shift which reply a submission
/// receives.
struct MockVenue {
    base_url: String,
    sends: Arc<AtomicUsize>,
}

impl MockVenue {
    /// How many times `/api/v1/sendTx` was posted. This is the only trustworthy evidence of a retry:
    /// a client that retried and one that did not are indistinguishable from the return value.
    fn sends(&self) -> usize {
        self.sends.load(Relaxed)
    }
}

async fn start_venue(replies: Vec<Reply>) -> MockVenue {
    start_venue_with_routes(replies, Vec::new()).await
}

/// The same venue, plus a path-keyed script for the endpoints `sendTx` is not.
///
/// Every reply in `routes` is matched by path suffix and takes precedence over the built-in
/// answers, which is what lets a guarded REST call (`GET /nextNonce`) or a batch submission
/// (`POST /sendTxBatch`) be answered with a chosen status. The status is already a field of
/// [`Reply`] — a mock that could only answer 200 would be unable to express the 5xx cases these
/// tests exist for.
async fn start_venue_with_routes(
    replies: Vec<Reply>,
    routes: Vec<(&'static str, Reply)>,
) -> MockVenue {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds a loopback port");
    let address = listener.local_addr().expect("has an address");
    let sends = Arc::new(AtomicUsize::new(0));

    let counter = sends.clone();
    let replies = Arc::new(replies);
    let routes: Arc<Vec<(String, Reply)>> = Arc::new(
        routes
            .into_iter()
            .map(|(path, reply)| (path.to_string(), reply))
            .collect(),
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let counter = counter.clone();
            let replies = replies.clone();
            let routes = routes.clone();
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let Some(target) = read_request(&mut stream).await else {
                    return;
                };
                let path = target.split('?').next().unwrap_or(&target).to_string();

                let reply = if let Some((_, scripted)) = routes
                    .iter()
                    .find(|(suffix, _)| path.ends_with(suffix.as_str()))
                {
                    // Scripted paths are answered verbatim and do not consume the `sendTx` script.
                    scripted.clone()
                } else if path.ends_with("/api/v1/sendTx") {
                    // One counter: it is both the script position and the send count.
                    let position = counter.fetch_add(1, Relaxed);
                    replies
                        .get(position)
                        .or_else(|| replies.last())
                        .cloned()
                        .unwrap_or_else(|| Reply::json(200, r#"{"code":200}"#))
                } else if path.ends_with("/api/v1/nextNonce") {
                    Reply::json(200, &format!(r#"{{"code":200,"nonce":{SEED_NONCE}}}"#))
                } else {
                    Reply::json(200, r#"{"code":200}"#)
                };

                let head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reason(reply.status),
                    reply.content_type,
                    reply.body.len(),
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(reply.body.as_bytes()).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            });
        }
    });

    MockVenue {
        base_url: format!("http://{address}"),
        sends,
    }
}

/// Read one request and return its target (`/path?query`). The body is read and dropped: `sendTx`
/// carries its payload as a form, and none of these assertions are about it.
async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<String> {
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
    let target = head
        .lines()
        .next()?
        .split(' ')
        .nth(1)
        .unwrap_or_default()
        .to_string();

    let length: usize = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0);
    let mut body = buffer.len().saturating_sub(header_end);
    while body < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body += read;
    }

    Some(target)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ─────────────────────────────────────────────────────────────────────────
// Harness
// ─────────────────────────────────────────────────────────────────────────

fn client(venue: &MockVenue) -> LighterClient {
    LighterClient::new(
        venue.base_url.clone(),
        DUMMY_KEY,
        ACCOUNT_INDEX,
        API_KEY_INDEX,
        CHAIN_ID_MAINNET,
    )
    .expect("the throwaway key loads")
}

fn order(client_order_index: i64) -> CreateOrderTx {
    CreateOrderTx::new(
        0,
        client_order_index,
        100,
        405_000,
        true,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        ORDER_EXPIRY,
    )
}

/// A session on the REST transport only, so `Session::submit` runs `submit_signed` and classifies
/// its error with the crate's own `classify_rest` — no test-side copy of the rule.
async fn connect(venue: &MockVenue) -> Session {
    Session::connect(SessionConfig {
        base_url: venue.base_url.clone(),
        ws_url: None,
        private_key_hex: DUMMY_KEY.to_string(),
        account_index: ACCOUNT_INDEX,
        api_key_index: API_KEY_INDEX,
        chain_id: CHAIN_ID_MAINNET,
        max_in_flight: 4,
        prewarm_connections: 0,
    })
    .await
    .expect("the session connects to the loopback venue")
}

async fn submit_failure(session: &Session, client_order_index: i64) -> SubmitError {
    let mut tx = order(client_order_index);
    match session.submit(&mut tx).await {
        Err(error) => error,
        Ok(ack) => panic!("the submission was expected to fail, but was accepted: {ack:?}"),
    }
}

async fn submit_through_client(venue: &MockVenue) -> Result<serde_json::Value, ApiError> {
    let mut tx = order(1);
    client(venue).send_tx(&mut tx).await
}

/// `session::classify_rest` decides a refusal from this prefix alone, and decides everything else
/// that arrived as a body as `Ambiguous`. Restating it here keeps the assertion explicit about
/// *why* a message shape is wrong, rather than only that a variant did or did not match.
const REFUSAL_PREFIX: &str = "Lighter error (code ";

// ─────────────────────────────────────────────────────────────────────────
// 5xx: the gateway never heard the answer, so it cannot say "did not execute"
// ─────────────────────────────────────────────────────────────────────────

/// The regression. A deadline with a `null` body used to be reported as
/// `Lighter error (code 504)` — a venue refusal — which told the caller to resubmit an order that
/// may already be resting.
#[tokio::test]
async fn a_gateway_timeout_with_a_null_body_is_ambiguous_and_never_resubmit_safe() {
    let venue = start_venue(vec![Reply::json(504, "null")]).await;
    let session = connect(&venue).await;

    let error = submit_failure(&session, 1).await;
    assert!(
        matches!(error, SubmitError::Ambiguous(_)),
        "a 504 must be Ambiguous, got {error:?}"
    );
    assert!(
        error.may_have_executed(),
        "the transaction may have landed: {error}"
    );
    assert!(
        !error.safe_to_resubmit(),
        "resubmitting here is the double fill this test exists for: {error}"
    );
    let text = error.to_string();
    assert!(
        !text.contains(REFUSAL_PREFIX),
        "a fabricated venue code must never appear: {text}"
    );
    assert!(text.contains("504"), "the status must survive: {text}");
}

/// A proxy can answer for the venue and happily invent a code. The status still says nobody knows
/// whether the order executed, so the code cannot outrank it.
#[tokio::test]
async fn a_bad_gateway_carrying_a_venue_code_is_still_ambiguous() {
    let venue = start_venue(vec![Reply::json(
        502,
        r#"{"code":20001,"message":"bad gateway"}"#,
    )])
    .await;
    let session = connect(&venue).await;

    let error = submit_failure(&session, 1).await;
    assert!(
        matches!(error, SubmitError::Ambiguous(_)),
        "a 502 is not a refusal even with a code in the body, got {error:?}"
    );
    assert!(error.may_have_executed());
    assert!(!error.safe_to_resubmit());
    assert!(
        !error.to_string().contains(REFUSAL_PREFIX),
        "the body's code must not be promoted to a refusal: {error}"
    );
}

/// An empty 5xx body must not read as a code-less success either, and the status has to be in the
/// message or an operator cannot tell a gateway from a local fault.
#[tokio::test]
async fn a_server_error_with_no_body_is_ambiguous_and_names_the_status() {
    let venue = start_venue(vec![Reply::empty(500)]).await;
    let session = connect(&venue).await;

    let error = submit_failure(&session, 1).await;
    assert!(
        matches!(error, SubmitError::Ambiguous(_)),
        "a 500 is Ambiguous, got {error:?}"
    );
    assert!(!error.safe_to_resubmit());
    let text = error.to_string();
    assert!(text.contains("500"), "the status must be reported: {text}");
    assert!(!text.contains(REFUSAL_PREFIX));
}

// ─────────────────────────────────────────────────────────────────────────
// 4xx: the venue answered, so its code must survive to the classifier
// ─────────────────────────────────────────────────────────────────────────

/// A 4xx whose body names a code is the venue refusing, and the refusal must stay readable — the
/// nonce-retry decision depends on `is_nonce_rejection` seeing the message.
#[tokio::test]
async fn a_bad_request_with_a_venue_code_is_a_refusal() {
    let venue = start_venue(vec![Reply::json(
        400,
        r#"{"code":20001,"message":"invalid param"}"#,
    )])
    .await;
    let session = connect(&venue).await;

    let error = submit_failure(&session, 1).await;
    assert!(
        matches!(error, SubmitError::Rejected(_)),
        "the venue answered, so this is a refusal, got {error:?}"
    );
    assert!(!error.may_have_executed());
    assert!(error.safe_to_resubmit());
    let text = error.to_string();
    assert!(text.contains(REFUSAL_PREFIX), "{text}");
    assert!(text.contains("invalid param"), "the venue's words: {text}");
}

// ─────────────────────────────────────────────────────────────────────────
// 200 in-band refusals and acknowledgements
// ─────────────────────────────────────────────────────────────────────────

/// The in-band nonce rejection, sent through `send_tx` so the private `is_nonce_rejection` is
/// exercised rather than re-implemented: the observable proof that it still recognises the code is
/// the single resync-and-retry it authorises, which costs a second `sendTx`.
#[tokio::test]
async fn an_in_band_nonce_rejection_is_still_rejected_and_still_retried_once() {
    let venue = start_venue(vec![Reply::json(
        200,
        r#"{"code":21104,"message":"invalid nonce"}"#,
    )])
    .await;

    let error = submit_through_client(&venue)
        .await
        .expect_err("a nonce rejection is not an acceptance");
    assert!(matches!(error, ApiError::Api(_)), "got {error:?}");
    let text = error.to_string();
    assert!(
        text.contains("Lighter error (code 21104)"),
        "the venue's code must survive for the classifier: {text}"
    );
    assert!(
        text.to_lowercase().contains("nonce"),
        "`is_nonce_rejection` matches on this word: {text}"
    );
    // The retry is the only externally visible effect of `is_nonce_rejection` returning true: a
    // resync-and-retry costs one more `sendTx`, and nothing else. Two posts proves the private check
    // still sees an in-band `21104` through the 200-with-a-body path.
    assert_eq!(
        venue.sends(),
        2,
        "a nonce rejection must still authorise exactly one resync-and-retry"
    );
}

#[tokio::test]
async fn a_plain_ack_is_still_a_success() {
    let venue = start_venue(vec![Reply::json(200, r#"{"code":200}"#)]).await;
    let response = submit_through_client(&venue)
        .await
        .expect("an ack is an ack");
    assert_eq!(response["code"], serde_json::json!(200));
}

/// A venue that answers a submission with a bare `{}` must keep working: a body with no code at all
/// on a 2xx is an acknowledgement, and turning it into a failure would break every such venue.
#[tokio::test]
async fn an_ack_without_a_code_is_still_a_success() {
    let venue = start_venue(vec![Reply::json(200, "{}")]).await;
    submit_through_client(&venue)
        .await
        .expect("a 2xx with no code is an acknowledgement");
}

// ─────────────────────────────────────────────────────────────────────────
// Quoted codes: `as_i64()` alone reported a refusal as an acceptance
// ─────────────────────────────────────────────────────────────────────────

/// The audit finding. `{"code":"21706"}` read with `as_i64()` alone yields `None`, which fell back
/// to the HTTP status and produced `Ok` — a refused order reported as a resting one.
#[tokio::test]
async fn a_quoted_refusal_code_is_still_a_refusal() {
    let venue = start_venue(vec![Reply::json(
        200,
        r#"{"code":"21706","message":"invalid order base or quote amount"}"#,
    )])
    .await;
    let session = connect(&venue).await;

    let error = submit_failure(&session, 1).await;
    assert!(
        matches!(error, SubmitError::Rejected(_)),
        "a quoted code is still a refusal, got {error:?}"
    );
    assert!(!error.may_have_executed());
    assert!(error.safe_to_resubmit());
    let text = error.to_string();
    assert!(
        text.contains("Lighter error (code 21706)"),
        "the code must be read out of the string form: {text}"
    );
    assert!(
        text.contains("invalid order base or quote amount"),
        "the venue's words must survive: {text}"
    );
}

/// The other half of that fix: a venue that stringifies its *success* code must not start failing.
#[tokio::test]
async fn a_quoted_success_code_is_still_a_success() {
    let venue = start_venue(vec![Reply::json(200, r#"{"code":"200"}"#)]).await;
    submit_through_client(&venue)
        .await
        .expect("a quoted 200 is an acknowledgement");
}

// ─────────────────────────────────────────────────────────────────────────
// Guarded REST: the status outranks a code the body invents
// ─────────────────────────────────────────────────────────────────────────
//
// `api_error_for_failed_response` backs `send_guarded`, so these are not about `sendTx`: they pin the
// same rule one layer down, where every other guarded REST call lands. The evidence a caller gets is
// the error message, and `classify_rest` reads the refusal prefix — so the assertion is that a 5xx
// never produces that prefix, plus the verdict the crate derives from the message.

async fn guarded_error(venue: &MockVenue) -> ApiError {
    client(venue)
        .get_nonce()
        .await
        .expect_err("the venue answered with a failure")
}

/// A gateway timeout that invents the success path's own status code as its body code. The status
/// says the answer was lost, and that claim is worth more than the body's.
#[tokio::test]
async fn a_guarded_gateway_timeout_carrying_a_504_code_is_ambiguous() {
    let venue = start_venue_with_routes(
        Vec::new(),
        vec![("/api/v1/nextNonce", Reply::json(504, r#"{"code":504}"#))],
    )
    .await;

    let error = guarded_error(&venue).await;
    let text = error.to_string();
    assert!(
        !text.contains(REFUSAL_PREFIX),
        "a 5xx must never be dressed up as a venue refusal: {text}"
    );
    assert!(
        text.contains("HTTP 504"),
        "the status is the whole of the evidence: {text}"
    );

    let classified = classify_rest(&error);
    assert!(
        matches!(classified, SubmitError::Ambiguous(_)),
        "a 504 may have landed, got {classified:?}"
    );
    assert!(classified.may_have_executed());
    assert!(!classified.safe_to_resubmit());
}

/// The proxy variant: a 502 with a plausible venue code and message. Still not a refusal.
#[tokio::test]
async fn a_guarded_bad_gateway_carrying_a_venue_code_is_ambiguous() {
    let venue = start_venue_with_routes(
        Vec::new(),
        vec![(
            "/api/v1/nextNonce",
            Reply::json(502, r#"{"code":20001,"message":"bad gateway"}"#),
        )],
    )
    .await;

    let error = guarded_error(&venue).await;
    let text = error.to_string();
    assert!(!text.contains(REFUSAL_PREFIX), "{text}");
    assert!(text.contains("HTTP 502"), "{text}");
    assert!(
        text.contains("bad gateway"),
        "the body must survive even though it is not a refusal: {text}"
    );
    let classified = classify_rest(&error);
    assert!(matches!(classified, SubmitError::Ambiguous(_)));
    assert!(!classified.safe_to_resubmit());
}

/// The control: on a 4xx the venue itself answered, so its code must keep its meaning — the
/// classifier has to see `Rejected` and treat a resubmit as safe.
#[tokio::test]
async fn a_guarded_bad_request_with_a_venue_code_is_still_a_refusal() {
    let venue = start_venue_with_routes(
        Vec::new(),
        vec![(
            "/api/v1/nextNonce",
            Reply::json(400, r#"{"code":20001,"message":"invalid param"}"#),
        )],
    )
    .await;

    let error = guarded_error(&venue).await;
    let text = error.to_string();
    assert!(text.contains(REFUSAL_PREFIX), "{text}");
    assert!(text.contains("invalid param"), "the venue's words: {text}");
    let classified = classify_rest(&error);
    assert!(
        matches!(classified, SubmitError::Rejected(_)),
        "the venue answered, got {classified:?}"
    );
    assert!(!classified.may_have_executed());
    assert!(classified.safe_to_resubmit());
}

// ─────────────────────────────────────────────────────────────────────────
// send_tx_batch_raw: a missing code is not a code, and a quoted one is a code
// ─────────────────────────────────────────────────────────────────────────
//
// The batch reply used `code.unwrap_or(0)`, so an acknowledgement that simply omitted the field
// became `Lighter error (code 0)` — a false "rejected, safe to resubmit" for a batch that may be
// resting. `send_guarded` has already turned every non-2xx into an error, so on a 2xx the absence
// of a code can only mean acknowledgement.

const BATCH_TYPES: &str = "[14]";
const BATCH_INFOS: &str = r#"[{"AccountIndex":1}]"#;

#[tokio::test]
async fn a_batch_ack_without_a_code_is_an_acknowledgement() {
    let venue = start_venue_with_routes(
        Vec::new(),
        vec![(
            "/api/v1/sendTxBatch",
            Reply::json(200, r#"{"tx_hash":["0xabc"]}"#),
        )],
    )
    .await;

    let reply = client(&venue)
        .send_tx_batch_raw(BATCH_TYPES, BATCH_INFOS)
        .await
        .expect("a 2xx batch reply with no code is an acknowledgement, not a code-0 refusal");
    assert_eq!(reply.tx_hash, vec!["0xabc".to_string()]);
}

#[tokio::test]
async fn a_batch_refusal_with_a_quoted_code_is_still_a_refusal() {
    let venue = start_venue_with_routes(
        Vec::new(),
        vec![(
            "/api/v1/sendTxBatch",
            Reply::json(200, r#"{"code":"21104","message":"invalid nonce"}"#),
        )],
    )
    .await;

    let error = client(&venue)
        .send_tx_batch_raw(BATCH_TYPES, BATCH_INFOS)
        .await
        .expect_err("a quoted non-200 code is a refusal");
    let text = error.to_string();
    assert!(
        text.contains("Lighter error (code 21104)"),
        "the code must be read out of the string form: {text}"
    );
}
