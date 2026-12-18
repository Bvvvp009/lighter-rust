//! Auth-transport probe: does a Lighter endpoint read the token from the
//! `authorization` **header**, the `auth` **query parameter**, or neither?
//!
//! # What this proves
//!
//! A live endpoint matrix previously hit five read-only paths
//! (`/currentHeight`, `/accountTxs`, `/blocks`, `/txs`, `/livePoints/total`)
//! with a freshly minted token in the `authorization` header and got `403`
//! from all five, while neighbouring reads (`accountLimits`, `apiKeys`,
//! `accountMetadata`) returned `200` in the same process. That alone cannot
//! distinguish "this endpoint rejects the header transport" from "this
//! endpoint needs no token at all" from "this endpoint is simply not
//! reachable here". `portfolio/boPnl` was measured unauthenticated and
//! answers `400 invalid param : auth query param and Authorization header
//! are both empty`, but it post-dates the 1.3.1 spec, so nothing in the
//! repository says which transport it accepts — only a probe can.
//!
//! The probe mints one token with the SDK's own `create_auth_token` and
//! issues each path three times — no token, `authorization: <token>` header,
//! and `?auth=<token>` query — printing only the HTTP status and the
//! response's `code`/`message` fields. The token and the API private key are
//! never printed. The resulting truth table is the evidence for deciding how
//! the SDK must transport auth on each path.
//!
//! A second section answers the `get_trades` question separately: the venue
//! requires `sort_by` on `/api/v1/trades`, so it checks that omitting it
//! fails, that adding it succeeds, and that a page fetched with only
//! `market_id` + `limit` + `sort_by` + `cursor` actually continues (no ignored
//! parameter is needed for a correct cursor page). A final section calls the
//! two SDK methods this probe justifies — `get_trades` and `get_bo_pnl` — to
//! prove the fixed code path end to end.
//!
//! READ-ONLY: GET requests only, no mutating call, no order, no fund movement.
//!
//! ```bash
//! cargo run -p api-client --example auth_transport_probe -j 1
//! ```
//!
//! Requires the usual `.env` credentials (`BASE_URL`, `ACCOUNT_INDEX`,
//! `API_KEY_INDEX`, `API_PRIVATE_KEY`, optional `LIGHTER_CHAIN_ID`).

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

/// How the token (if any) is attached to the request.
#[derive(Clone, Copy)]
enum Transport {
    /// No token at all — the anonymous baseline.
    None,
    /// `authorization: <token>` request header.
    Header,
    /// `?auth=<token>` query parameter.
    Query,
}

impl Transport {
    fn label(self) -> &'static str {
        match self {
            Transport::None => "none",
            Transport::Header => "header",
            Transport::Query => "query",
        }
    }
}

/// One probed path, plus the display label (paths carry `account_index`, so
/// they are built at runtime).
struct Probe {
    label: &'static str,
    path: String,
}

/// Append `auth=<token>` to a path that may or may not already carry a query.
fn with_query_auth(base_url: &str, path: &str, token: &str) -> String {
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{base_url}{path}{sep}auth={}", urlencoding::encode(token))
}

/// GET one URL, optionally with the token in the `authorization` header.
///
/// Returns `(http_status, code, message, extra)` where `extra` is a short,
/// non-secret annotation (row counts / cursor notes). The token and key are
/// never echoed, and a non-JSON body is reported only by length.
async fn call(
    http: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> (u16, String, String, String) {
    let mut request = http.get(url);
    if let Some(token) = token {
        request = request.header("authorization", token);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return (0, "-".into(), "-".into(), format!("transport: {error}")),
    };
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    match serde_json::from_str::<serde_json::Value>(&body) {
        Ok(value) => {
            let code = value
                .get("code")
                .and_then(serde_json::Value::as_i64)
                .map(|c| c.to_string())
                .unwrap_or_else(|| "-".into());
            // Only the `message` field, clipped: an error page must never be
            // able to echo the query token back.
            let message = value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(|m| m.chars().take(60).collect::<String>())
                .unwrap_or_else(|| "-".into());
            (status, code, message, payload_note(&value))
        }
        // Non-JSON body (e.g. a gateway error page): length only, so nothing
        // from it can leak the token.
        Err(_) => (
            status,
            "-".into(),
            format!("non-json({}B)", body.len()),
            String::new(),
        ),
    }
}

/// Compact, non-secret description of the payload (`trades=5`, `height=..`).
fn payload_note(value: &serde_json::Value) -> String {
    if let Some(array) = value.as_array() {
        return format!("items={}", array.len());
    }
    for key in ["trades", "txs", "orders", "blocks"] {
        if let Some(array) = value.get(key).and_then(serde_json::Value::as_array) {
            return format!("{key}={}", array.len());
        }
    }
    if let Some(height) = value.get("height").and_then(serde_json::Value::as_i64) {
        return format!("height={height}");
    }
    if let Some(total) = value
        .get("total_live_points")
        .and_then(serde_json::Value::as_f64)
    {
        return format!("total_live_points={total}");
    }
    String::new()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenv::dotenv().ok();

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;
    let chain_id = env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);

    let client = LighterClient::new(
        base_url.clone(),
        &api_key,
        account_index,
        api_key_index,
        chain_id,
    )?;
    // One token for the whole run, exactly as the matrix run minted it.
    // Stored in a local only; never printed.
    let token = client.create_auth_token(600)?;

    let base_url = base_url.trim_end_matches('/').to_string();
    let probes = [
        Probe {
            label: "get_current_height",
            path: "/api/v1/currentHeight".to_string(),
        },
        Probe {
            label: "get_account_transactions",
            path: format!("/api/v1/accountTxs?by=account_index&value={account_index}&limit=20"),
        },
        Probe {
            label: "get_blocks",
            path: "/api/v1/blocks?limit=10&sort=desc".to_string(),
        },
        Probe {
            label: "get_txs",
            path: "/api/v1/txs?limit=10".to_string(),
        },
        Probe {
            label: "get_live_points_total",
            path: format!("/api/v1/livePoints/total?account_index={account_index}"),
        },
        Probe {
            label: "get_bo_pnl",
            path: format!("/api/v1/portfolio/boPnl?account_index={account_index}&limit=5"),
        },
    ];

    let http = reqwest::Client::new();

    // ── Section 1: transport truth table ────────────────────────────────
    println!(
        "\n{:<22} {:<7} {:<6} {:<6} {:<8} message",
        "endpoint", "transport", "http", "code", "note"
    );
    for probe in &probes {
        for transport in [Transport::None, Transport::Header, Transport::Query] {
            let url = match transport {
                Transport::Query => with_query_auth(&base_url, &probe.path, &token),
                _ => format!("{base_url}{}", probe.path),
            };
            let auth = matches!(transport, Transport::Header).then_some(token.as_str());
            let (status, code, message, note) = call(&http, &url, auth).await;
            println!(
                "{:<22} {:<7} {:<6} {:<6} {:<8} {}",
                probe.label,
                transport.label(),
                status,
                code,
                note,
                message
            );
        }
    }

    // ── Section 2: `/api/v1/trades` parameters ──────────────────────────
    // `sort_by` is required; everything else the SDK omits has a venue
    // default. The question this section answers is whether a page built
    // from only `market_id` + `limit` + `sort_by` + `cursor` continues
    // correctly, i.e. whether any ignored parameter is needed.
    println!(
        "\n{:<46} {:<6} {:<6} {:<8} message",
        "trades query", "http", "code", "note"
    );
    let trades_base = format!("{base_url}/api/v1/trades?market_id=60&limit=5");

    // Baseline: what the venue answers when `sort_by` is missing.
    let (status, code, message, note) = call(&http, &trades_base, None).await;
    println!(
        "{:<46} {:<6} {:<6} {:<8} {}",
        "no sort_by (before the fix)", status, code, note, message
    );

    // The fix candidate: `sort_by=timestamp`, no other new parameter.
    let page1_url = format!("{trades_base}&sort_by=timestamp");
    let (status, code, message, note) = call(&http, &page1_url, None).await;
    println!(
        "{:<46} {:<6} {:<6} {:<8} {}",
        "sort_by=timestamp", status, code, note, message
    );

    // Does the header transport change anything for an authenticated read?
    let (status, code, message, note) = call(&http, &page1_url, Some(&token)).await;
    println!(
        "{:<46} {:<6} {:<6} {:<8} {}",
        "sort_by=timestamp + auth header", status, code, note, message
    );

    // Cursor continuation with exactly the parameters the SDK would send.
    if status == 200 {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(
            &http.get(&page1_url).send().await?.text().await?,
        ) {
            let first_trade = |v: &serde_json::Value| {
                v.get("trades")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|rows| rows.first())
                    .and_then(|row| {
                        ["trade_id", "trade_id_str", "tx_hash"]
                            .iter()
                            .find_map(|key| row.get(*key).cloned())
                    })
            };
            let page1_first = first_trade(&value);
            let cursor = value
                .get("next_cursor")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            match cursor {
                Some(cursor) if !cursor.is_empty() => {
                    let page2_url = format!("{page1_url}&cursor={}", urlencoding::encode(&cursor));
                    let (status, code, message, _note) = call(&http, &page2_url, None).await;
                    let continues = match serde_json::from_str::<serde_json::Value>(
                        &http.get(&page2_url).send().await?.text().await?,
                    ) {
                        Ok(page2) => {
                            let advanced =
                                first_trade(&page2).is_some_and(|first| Some(first) != page1_first);
                            if advanced {
                                "advances"
                            } else {
                                "STUCK"
                            }
                        }
                        Err(_) => "unparsed",
                    };
                    println!(
                        "{:<46} {:<6} {:<6} {:<8} {}",
                        "page 2: +cursor=<page1 next_cursor>", status, code, continues, message
                    );
                }
                _ => println!("page 1 returned no next_cursor; page 2 not probed"),
            }
        }
    }

    // ── Section 3: the two fixed SDK methods, end to end ─────────────────
    println!("{:<26} {:<8} detail", "sdk call", "result");

    match client.get_trades(60, Some(5), None).await {
        Ok(page) => {
            let detail = format!(
                "items={} next_cursor={}",
                page.items.len(),
                page.cursor.is_some()
            );
            println!("{:<26} {:<8} {}", "get_trades(60, 5)", "OK", detail);
        }
        Err(error) => println!(
            "{:<26} {:<8} {}",
            "get_trades(60, 5)",
            "ERR",
            error.to_string().chars().take(80).collect::<String>()
        ),
    }

    match client.get_bo_pnl(None, None, Some(5)).await {
        Ok(pnl) => {
            let detail = format!("events={}", pnl.events.len());
            println!("{:<26} {:<8} {}", "get_bo_pnl(.., 5)", "OK", detail);
        }
        Err(error) => println!(
            "{:<26} {:<8} {}",
            "get_bo_pnl(.., 5)",
            "ERR",
            error.to_string().chars().take(80).collect::<String>()
        ),
    }

    Ok(())
}
