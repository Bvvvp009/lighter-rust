//! The REST client, exercised end to end against a mock HTTP server.
//!
//! `rest_coverage.rs` proves the *types* match the OpenAPI spec by deserializing
//! fixtures. It deliberately does not construct a `LighterClient`, so nothing
//! there can catch a wrong path, a missing query parameter, a dropped
//! `authorization` header, or a `code != 200` body that is not turned into an
//! error. Those are exactly the failures a live integration test would catch
//! first, and they need no network to reach.
//!
//! So this file runs a real `LighterClient` — real `reqwest`, real URL building,
//! real signing for the auth token — against a `tokio::net::TcpListener` that
//! speaks HTTP/1.1 on loopback. Every assertion is made on what actually went
//! over the socket, not on what the client stored.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use api_client::tx::constants::{CHAIN_ID_MAINNET, ORDER_TYPE_LIMIT, TIME_IN_FORCE_GOOD_TILL_TIME};
use api_client::tx::CreateOrderTx;
use api_client::{ApiError, LighterClient};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A throwaway 40-byte Schnorr key. It signs the auth token in these tests and is
/// never used against a real host.
const DUMMY_KEY: &str =
    "6227989d19d906db99e5da73c3ce4c2e41d80854cecce7618a1e45978a604c7c8fac5d6cc3eb315b";

const ACCOUNT_INDEX: i64 = 692_603;
const API_KEY_INDEX: u8 = 5;

/// One HTTP request as the mock server saw it.
#[derive(Debug, Clone)]
struct Captured {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Captured {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }

    fn query(&self) -> &str {
        self.target
            .split_once('?')
            .map(|(_, query)| query)
            .unwrap_or("")
    }

    /// The form body decoded into key/value pairs (reqwest sends
    /// `application/x-www-form-urlencoded` for `.form(..)`).
    fn form(&self) -> Vec<(String, String)> {
        self.body
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (decode(key), decode(value))
            })
            .collect()
    }

    fn form_value(&self, key: &str) -> Option<String> {
        self.form()
            .into_iter()
            .find(|(field, _)| field == key)
            .map(|(_, value)| value)
    }
}

fn decode(text: &str) -> String {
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

/// A one-response-per-request mock server.
///
/// Requests are served in order from `responses`; once the list runs out the last
/// entry keeps being served, so a test can assert several calls without listing a
/// response per call. The connection is closed after each response, which keeps
/// the parser simple without changing anything the client observes.
async fn start_mock(responses: Vec<Value>) -> (String, Arc<StdMutex<Vec<Captured>>>) {
    start_mock_with_status(responses, 200).await
}

async fn start_mock_with_status(
    responses: Vec<Value>,
    status: u16,
) -> (String, Arc<StdMutex<Vec<Captured>>>) {
    start_mock_with_status_and_header(responses, status, None).await
}

/// Mock that answers with a fixed status **and** one extra header, so `Retry-After` can be exercised.
async fn start_mock_with_status_and_header(
    responses: Vec<Value>,
    status: u16,
    extra_header: Option<(&'static str, &'static str)>,
) -> (String, Arc<StdMutex<Vec<Captured>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds a loopback port");
    let address = listener.local_addr().expect("has an address");
    let captured = Arc::new(StdMutex::new(Vec::new()));

    let sink = captured.clone();
    let responses = Arc::new(responses);
    tokio::spawn(async move {
        let served = AtomicUsize::new(0);
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let sink = sink.clone();
            let responses = responses.clone();
            let index = served.fetch_add(1, Relaxed);
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let Some(request) = read_request(&mut stream).await else {
                    return;
                };
                sink.lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push(request);

                let body = responses
                    .get(index)
                    .or_else(|| responses.last())
                    .cloned()
                    .unwrap_or_else(|| json!({ "code": 200 }))
                    .to_string();
                let extra = extra_header
                    .map(|(name, value)| format!("{name}: {value}\r\n"))
                    .unwrap_or_default();
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\n\
                     Content-Type: application/json\r\n\
                     Content-Length: {length}\r\n\
                     {extra}\
                     Connection: close\r\n\r\n{body}",
                    reason = if status == 200 { "OK" } else { "Error" },
                    length = body.len(),
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
                let _ = stream.shutdown().await;
            });
        }
    });

    (format!("http://{address}"), captured)
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Captured> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    // Read until the end of the header block, then take exactly `Content-Length`
    // bytes of body.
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

    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let length: usize = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);

    let mut body = buffer[header_end..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }

    Some(Captured {
        method,
        target,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn client(base_url: &str) -> LighterClient {
    LighterClient::new(
        base_url.to_string(),
        DUMMY_KEY,
        ACCOUNT_INDEX,
        API_KEY_INDEX,
        CHAIN_ID_MAINNET,
    )
    .expect("the dummy key loads")
}

fn requests(captured: &Arc<StdMutex<Vec<Captured>>>) -> Vec<Captured> {
    captured
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

/// Give the mock task a moment to record a request that the client already saw
/// the response for. The client completing its call means the server wrote the
/// response, but recording happens on a separate task; this only ever waits
/// microseconds.
async fn wait_for_requests(
    captured: &Arc<StdMutex<Vec<Captured>>>,
    expected: usize,
) -> Vec<Captured> {
    for _ in 0..200 {
        let seen = requests(captured);
        if seen.len() >= expected {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "expected {expected} request(s), saw {}",
        requests(captured).len()
    );
}

// ─────────────────────────────────────────────────────────────────────────
// Public reads
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn status_reads_the_root_path_without_an_authorization_header() {
    let (base_url, captured) = start_mock(vec![
        json!({"status": 1, "network_id": 304, "timestamp": 1_796_000_000}),
    ])
    .await;
    let status = client(&base_url).get_status().await.expect("status parses");

    assert_eq!(status.status, Some(1));
    assert_eq!(status.network_id, Some(304));

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path(), "/");
    assert!(
        seen[0].header("authorization").is_none(),
        "a public read must not leak a token"
    );
}

#[tokio::test]
async fn http_429_surfaces_as_rate_limited_with_the_retry_after_header() {
    // Every JSON call goes through `SendGuarded`. Without it a 429 arrives as a generic HTTP error and
    // the `Retry-After` header is already gone — the one response a market maker must back off from
    // deliberately instead of retrying blindly.
    let (base_url, _captured) = start_mock_with_status_and_header(
        vec![json!({ "code": 429, "message": "too many requests" })],
        429,
        Some(("Retry-After", "7")),
    )
    .await;

    let error = client(&base_url)
        .get_status()
        .await
        .expect_err("429 refuses");
    match error {
        api_client::ApiError::RateLimited {
            retry_after_secs,
            status,
        } => {
            assert_eq!(retry_after_secs, Some(7));
            assert!(status.contains("429"), "status line kept: {status}");
        }
        other => panic!("a 429 must be reported as rate limited, got {other:?}"),
    }
}

#[tokio::test]
async fn http_429_without_a_retry_after_header_still_classifies() {
    let (base_url, _captured) = start_mock_with_status(vec![json!({ "code": 429 })], 429).await;

    let error = client(&base_url)
        .get_status()
        .await
        .expect_err("429 refuses");
    match error {
        api_client::ApiError::RateLimited {
            retry_after_secs, ..
        } => assert_eq!(retry_after_secs, None),
        other => panic!("a 429 must be reported as rate limited, got {other:?}"),
    }
}

#[tokio::test]
async fn account_reads_by_index_with_the_documented_query() {
    let (base_url, captured) = start_mock(vec![json!({
        "code": 200,
        "total": 1,
        "accounts": [{
            "code": 200,
            "account_index": 12_345,
            "index": 12_345,
            "l1_address": "0xabc",
            "available_balance": "1.5",
            "collateral": "2.5",
            "positions": [],
            "assets": [],
        }],
    })])
    .await;

    let account = client(&base_url)
        .get_account(12_345)
        .await
        .expect("account parses");
    assert_eq!(account.account_index, 12_345);
    assert_eq!(account.available_balance.as_deref(), Some("1.5"));

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path(), "/api/v1/account");
    assert_eq!(seen[0].query(), "by=index&value=12345");
    assert!(seen[0].header("authorization").is_none());
}

#[tokio::test]
async fn order_book_list_reads_the_market_path() {
    let (base_url, captured) = start_mock(vec![json!({
        "code": 200,
        "order_books": [{ "code": 200, "market_id": 1, "symbol": "ETH", "market_type": "perp" }],
    })])
    .await;

    let books = client(&base_url)
        .get_order_books()
        .await
        .expect("order books parse");
    assert_eq!(books.len(), 1);
    assert_eq!(books[0].symbol.as_deref(), Some("ETH"));

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].path(), "/api/v1/orderBooks");
    assert_eq!(seen[0].query(), "");
}

#[tokio::test]
async fn recent_trades_sends_the_limit_and_parses_the_trade_list() {
    let (base_url, captured) = start_mock(vec![json!({
        "code": 200,
        "trades": [{
            "trade_id": 9,
            "tx_hash": "0xdeadbeef",
            "type": "trade",
            "market_id": 1,
            "size": "1.0000",
            "price": "4050.00",
            "usd_amount": "4050.00",
            "ask_id": 1,
            "bid_id": 2,
            "ask_account_id": 3,
            "bid_account_id": 4,
            "is_maker_ask": false,
            "block_height": 7,
            "timestamp": 1_796_000_000_000_i64,
            "transaction_time": 1_796_000_000_000_i64,
        }],
    })])
    .await;

    let trades = client(&base_url)
        .get_recent_trades(1, Some(5))
        .await
        .expect("trades parse");
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].trade_id, Some(9));

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].path(), "/api/v1/recentTrades");
    assert_eq!(seen[0].query(), "market_id=1&limit=5");
}

// ─────────────────────────────────────────────────────────────────────────
// Authenticated reads — the header is the whole test
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn active_orders_sends_the_minted_token_as_the_authorization_header() {
    let (base_url, captured) = start_mock(vec![json!({
        "code": 200,
        "next_cursor": "",
        "orders": [],
    })])
    .await;

    let page = client(&base_url)
        .get_account_active_orders(ACCOUNT_INDEX, Some(1), Some(20), Some("a/b+c="))
        .await
        .expect("active orders parse");
    assert!(page.items.is_empty());

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].path(), "/api/v1/accountActiveOrders");
    assert!(
        seen[0]
            .query()
            .contains(&format!("account_index={ACCOUNT_INDEX}")),
        "query was {}",
        seen[0].query()
    );
    assert!(seen[0].query().contains("market_id=1"));
    assert!(seen[0].query().contains("limit=20"));
    assert!(
        seen[0].query().contains("cursor=a%2Fb%2Bc%3D"),
        "the cursor must be percent-encoded, got {}",
        seen[0].query()
    );

    let token = seen[0]
        .header("authorization")
        .expect("an authenticated read carries a token");
    assert!(
        !token.starts_with("Bearer "),
        "Lighter takes the raw token, not a `Bearer` scheme prefix"
    );
    // A signed auth token is a long base64url string; anything short means the
    // header was built from the wrong value.
    assert!(token.len() > 100, "token looks truncated: {token}");
}

#[tokio::test]
async fn account_limits_uses_the_same_auth_header_on_a_different_path() {
    let (base_url, captured) = start_mock(vec![json!({
        "code": 200,
        "account_index": 0,
        "max_llp_percentage": 10,
        "user_tier": "standard",
    })])
    .await;

    let limits = client(&base_url)
        .get_account_limits(ACCOUNT_INDEX)
        .await
        .expect("limits parse");
    assert_eq!(limits.account_index, ACCOUNT_INDEX);
    assert_eq!(limits.max_llp_percentage, Some(10));

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].path(), "/api/v1/accountLimits");
    assert_eq!(seen[0].query(), format!("account_index={ACCOUNT_INDEX}"));
    assert!(seen[0].header("authorization").is_some());
}

// ─────────────────────────────────────────────────────────────────────────
// Nonce, submission, and error mapping
// ─────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn nonce_read_sends_both_identity_parameters() {
    let (base_url, captured) = start_mock(vec![json!({"code": 200, "nonce": 77})]).await;
    let nonce = client(&base_url).get_nonce().await.expect("nonce parses");
    assert_eq!(nonce, 77);

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].path(), "/api/v1/nextNonce");
    assert_eq!(
        seen[0].query(),
        format!("account_index={ACCOUNT_INDEX}&api_key_index={API_KEY_INDEX}")
    );
    assert!(seen[0].header("authorization").is_none());
}

#[tokio::test]
async fn send_tx_posts_a_urlencoded_form_with_the_signed_payload() {
    // Two responses: `/nextNonce` is fetched once, then `/sendTx` is answered.
    let (base_url, captured) = start_mock(vec![
        json!({"code": 200, "nonce": 42}),
        json!({"code": 200, "tx_hash": "0xfeed"}),
    ])
    .await;

    let client = client(&base_url);
    let mut tx = CreateOrderTx::new(
        0,
        1001,
        1000,
        405000,
        true,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        4_102_444_800_000,
    );
    let response = client.send_tx(&mut tx).await.expect("sendTx is accepted");
    assert_eq!(response["tx_hash"], json!("0xfeed"));

    let seen = wait_for_requests(&captured, 2).await;
    assert_eq!(seen[0].path(), "/api/v1/nextNonce");

    let submit = &seen[1];
    assert_eq!(submit.method, "POST");
    assert_eq!(submit.path(), "/api/v1/sendTx");
    assert_eq!(
        submit.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );

    assert_eq!(submit.form_value("tx_type").as_deref(), Some("14"));
    assert_eq!(
        submit.form_value("price_protection").as_deref(),
        Some("true")
    );

    // `tx_info` travels as the JSON **text** of the signed object; parse it back
    // and check the identity, nonce, and signature that the client filled in.
    let tx_info = submit.form_value("tx_info").expect("tx_info is present");
    let parsed: Value = serde_json::from_str(&tx_info).expect("tx_info is JSON text");
    assert_eq!(parsed["AccountIndex"], json!(ACCOUNT_INDEX));
    assert_eq!(parsed["ApiKeyIndex"], json!(API_KEY_INDEX));
    assert_eq!(parsed["Nonce"], json!(42));
    assert_eq!(parsed["Type"], json!(ORDER_TYPE_LIMIT));
    assert_eq!(parsed["ClientOrderIndex"], json!(1001));
    let sig = parsed["Sig"].as_str().expect("a signature was attached");
    assert_eq!(sig.len(), 108, "an 80-byte Schnorr signature in base64");
}

#[tokio::test]
async fn a_non_200_body_becomes_an_api_error_with_the_server_message() {
    let (base_url, captured) = start_mock(vec![
        json!({"code": 200, "nonce": 42}),
        json!({"code": 21_706, "message": "order size below minimum"}),
    ])
    .await;

    let mut tx = CreateOrderTx::new(
        0,
        1002,
        1,
        405000,
        true,
        ORDER_TYPE_LIMIT,
        TIME_IN_FORCE_GOOD_TILL_TIME,
        false,
        0,
        4_102_444_800_000,
    );
    let error = client(&base_url)
        .send_tx(&mut tx)
        .await
        .expect_err("a non-200 code is an error, not an acceptance");
    let _ = captured;

    match error {
        ApiError::Api(message) => {
            assert!(message.contains("21706"), "message was {message}");
            assert!(message.contains("order size below minimum"), "{message}");
        }
        other => panic!("expected ApiError::Api, got {other:?}"),
    }
}

#[tokio::test]
async fn an_http_500_is_an_error_and_never_a_parsed_payload() {
    let (base_url, _captured) =
        start_mock_with_status(vec![json!({"code": 500, "message": "boom"})], 500).await;

    let error = client(&base_url)
        .get_status()
        .await
        .expect_err("a 500 must fail the call");
    // `SendGuarded` now keeps the body of a failed response, so the venue's own
    // words survive instead of `reqwest::Error`'s status-only `Display`.
    match error {
        ApiError::Api(message) => {
            assert!(message.contains("500"), "message was {message}");
            assert!(message.contains("boom"), "message was {message}");
        }
        other => panic!("expected ApiError::Api carrying the body, got {other:?}"),
    }
}

#[tokio::test]
async fn warmup_hits_the_root_path_once_and_leaves_nothing_pending() {
    let (base_url, captured) = start_mock(vec![json!({"status": 1})]).await;
    client(&base_url)
        .warmup()
        .await
        .expect("warmup succeeds against a reachable host");

    let seen = wait_for_requests(&captured, 1).await;
    assert_eq!(seen[0].path(), "/");
    assert_eq!(seen[0].method, "GET");
}
