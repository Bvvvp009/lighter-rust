# REST endpoint surface — what we call, and what the venue actually answers

This SDK aims to cover the same REST surface as the official `lighter-sdk` Python
client, and to be honest where the two disagree. Every entry below was checked
against **lighter-sdk 1.3.1** (the newest PyPI release) and then **probed against
mainnet** where a probe was safe — GET-only, no credentials, no side effects.

The distinction matters because the two sources disagree in both directions:

- the venue has endpoints and response fields that 1.3.1 does not model yet
  (`feeTiers` user-tier latency/rate-limit fields, `priceOracleInfo`
  freshness flags, `pre_market`);
- our earlier SDK had endpoints that no longer exist (`/api/v1/apiKey`, singular)
  and one (the old `auth=`-in-query habit) that is now a *header*.

## How the surface is organised

| Module | Covers |
|---|---|
| `api-client/src/lib.rs` | account, order, nonce, transaction, auth-token and core market reads |
| `api-client/src/rest/account.rs` | account orders, transfer fee info, leaderboard, live points |
| `api-client/src/rest/market.rs` | markets, order books, candles, trades, funding, announcements |
| `api-client/src/rest/misc.rs` | height/status/root reads, blocks, tx lookups, system config, notifications, API-key administration |
| `api-client/src/rest/bridge.rs` | L1 bridge info, deposits, withdraws, fast withdraw, intent addresses |
| `api-client/src/rest/metrics.rs` | fee tiers, PnL leaderboard, price oracle info, historical-trade export, the `exchangeMetrics` period/kind rule |
| `api-client/src/rest/referral.rs` | the referral family |
| `api-client/src/rest/rfq.rs` | request-for-quote family |

## Three authentication shapes

1. **Public.** No header, no query token. `GET /api/v1/apikeys`, `/orderBooks`,
   `/accountMetadata`, `/feeTiers`, `/priceOracleInfo`, `/events`, `/exchangeStats`
   all answer anonymously (verified live). The block/tx reads (`currentHeight`,
   `blocks`, `txs`, `block`, `blockTxs`, `accountTxs`) are **not reachable at all**
   on mainnet today: none / header / query all answer a CloudFront `403`, so no
   token is involved either way — see the corrections table below.
2. **`authorization` header.** The ECDSA auth token (`create_auth_token`) goes in
   the header, never in the query string. Methods that need it take
   `authorization: Option<&str>` and fall back to a self-minted token when `None`.
3. **Self-signed form.** `setApiKeyRestrictions` carries `public_key` +
   `timestamp` + `signature` and is authorised by the signature itself, so no
   header is sent.

Putting the token in the query string works on some paths but leaks it into logs
and proxy traces; the SDK never does it. `get_account_limits` used to — it now
sends `GET /api/v1/accountLimits?account_index=..` with the header.

## Endpoints added for 1.3.1 parity

All of these return typed structs; every field is `#[serde(default)]` so a venue
that drops a field cannot break deserialisation.

### Referral (`rest/referral.rs`)

| Method | Path | Function | Response | Auth |
|---|---|---|---|---|
| POST | `/api/v1/referral/create` | `referral_create` | `ReferralCode` | header |
| GET | `/api/v1/referral/get` | `referral_get` | `ReferralCode` | header |
| POST | `/api/v1/referral/update` | `referral_update` | `RespUpdateReferralCode` | header |
| POST | `/api/v1/referral/use` | `referral_use` | `ResultCode` | header |
| GET | `/api/v1/referral/points` | `referral_points` | `ReferralPoints` | header |
| GET | `/api/v1/referral/stats` | `referral_stats` | `ReferralStats` | header |
| GET | `/api/v1/referral/userReferrals` | `referral_user_referrals` | `UserReferrals` | header |
| POST | `/api/v1/referral/kickback/update` | `referral_kickback_update` | `RespUpdateKickback` | header |

`referral_use` takes the six form fields the spec defines (`l1_address`,
`referral_code`, `discord`, `telegram`, `x`, `signature`, `source`) plus the
header; `referral_stats` additionally accepts the spec's odd `auth` **query**
parameter and `is_eligible`; `referral_user_referrals` requires `l1_address` and
takes `cursor`, `stats_start_timestamp`, `stats_end_timestamp`, `limit` (≤ 300).

### RFQ (`rest/rfq.rs`)

| Method | Path | Function | Response | Auth |
|---|---|---|---|---|
| POST | `/api/v1/rfq/create` | `rfq_create` | `RespCreateRFQ` | header |
| GET | `/api/v1/rfq/get` | `rfq_get` | `RespGetRFQ` | header |
| GET | `/api/v1/rfq/list` | `rfq_list` | `RespListRFQs` | header |
| POST | `/api/v1/rfq/respond` | `rfq_respond` | `RespRespondToRFQ` | header |
| POST | `/api/v1/rfq/update` | `rfq_update` | `RespUpdateRFQ` | header |

The four single-RFQ responses are the *same* 13-field body under different
envelopes, so they share one `RfqDetail` via `#[serde(flatten)]` rather than
drifting apart. `rfq_create` takes `market_index`, `direction`, `base_amount`,
`quote_amount`, `metadata`; `rfq_respond`/`rfq_update` take `rfq_id` + `status`.

### Metrics, fees and oracle (`rest/metrics.rs`)

| Method | Path | Function | Response | Auth |
|---|---|---|---|---|
| GET | `/api/v1/feeTiers` | `get_fee_tiers` | `FeeTiers` | public |
| GET | `/api/v1/exchangeMetrics` | `get_exchange_metrics` | `Value` | public |
| GET | `/api/v1/pnlLeaderboard` | `get_pnl_leaderboard` | `PnlLeaderboard` | public |
| GET | `/api/v1/priceOracleInfo` | `get_price_oracle_info` | `RespPriceOracleInfo` | public |
| GET | `/api/v1/export/historicalTrades` | `export_historical_trades` | `HistoricalTradesExportData` | header **or** `auth` query |

### Administration (`rest/misc.rs`, `rest/bridge.rs`)

| Method | Path | Function | Response | Auth |
|---|---|---|---|---|
| POST | `/api/v1/notification/ack` | `notification_ack` | `ResultCode` | header |
| POST | `/api/v1/setApiKeyRestrictions` | `set_api_key_restrictions` | `ResultCode` | self-signed form |
| POST | `/api/v1/setAccountMetadata` | `set_account_metadata` | `ResultCode` | header |
| POST | `/api/v1/fastwithdraw` | `fast_withdraw` | `ResultCode` | header, pre-signed `tx_info` |
| POST | `/api/v1/createIntentAddress` | `create_intent_address` | `CreateIntentAddressResp` | public |

`set_account_metadata` takes a **JSON body and no query parameters**:
`{master_account_index, target_account_index, api_key_index, metadata}`, where
`metadata` is JSON carried as **text** (`StrictStr` in the reference client, not an
object). `ReqSetAccountMetadata::new(..., &JsonObject)` serialises for you and
`metadata_object()` reads it back, so callers never hand-write the string. The
account indices belong in the body — an earlier revision put one in the query string
and sent `metadata` as an object, matching neither the reference client nor the
schema. `set_api_key_restrictions` refuses an empty signature
locally, because the venue's rejection is indistinguishable from a permissions
error.

## Live-verified corrections

Probed against `mainnet.zklighter.elliot.ai`, GET-only, no credentials. These are
the places where believing the vendored client would have produced a wrong type
or a wrong endpoint.

| Claim | What the venue actually does |
|---|---|
| `/api/v1/apiKey` (singular) | **Does not exist**: answers `403` to everything, which reads like an auth problem. The endpoint is `/api/v1/apikeys` (plural) and it is **public** — it answered `200` with our `api_keys` payload and no token. `check_api_key` now calls only `/apikeys`. |
| `feeTiers` user tiers have 6 fields | Live payload has **10**: `name`, `level`, `maker_fee_ticks`, `taker_fee_ticks`, `required_lit_stakes`, `required_volume`, plus `twap_fee_ticks`, `taker_latency_ms`, `send_tx_rate_limit`, `max_sub_accounts`. `taker_latency_ms` and `send_tx_rate_limit` are the venue telling you what your rate limit *is*. |
| `feeTiers` `filter` | Accepted values measured live: `perps`, `spot`, `bo`, `all` (and omitted = `all`). `standard`, `premium`, `staking`, `user` → `400 invalid param`. The tier *names* (`standard`, `plus`, `premium`, …) are values inside the response, not filter values — passing one is the easy mistake. |
| `pnlLeaderboard` `time_window` | `7d`, `30d`, `all` → `200`. `1d`, `daily`, `week`, `month`, `1D`, `ALL` → `400 invalid param`. There is no daily window. `time_window`, `sort_by`, `sort_dir` and `limit` are all **required**; `offset`/`search` are optional. |
| `exchangeMetrics` `period` × `kind` | Both parameters are **required**, and the valid pairs are **not** the cross product of the two enums the spec advertises (`period` is listed as one seven-value enum for all kinds). Measured live on mainnet, 2026-12-12 (119 requests, all four combinations): every `kind` **except `tps`** accepts `period` ∈ `w`, `m`, `q`, `y`, `all` — `h` and `d` are refused; `kind=tps` accepts `h`, `d`, `w`, `m`, `q`, `y` and **refuses `all`**. A bad pair answers `400 {"code":20001,"message":"invalid param : invalid period for the requested metric kind"}`, which names neither the value nor the alternatives. The rule is encoded once in `rest/metrics.rs` (`validate_exchange_metrics_params`, table `exchange_metrics_periods`) and rejects the pair as `ApiError::Validation` before the request, without coercing the caller's `period`. |
| `priceOracleInfo` `index`/`mark` shape | Both are the same object: `source`, `using_median`, `using_internal_price`, `median_sources`, `price_cap_bps`, `price_cap_reference_price`, plus `last_accepted_at_ms`, `awaiting_sources`, `awaiting_verification`, `stale`. Markets also carry `pre_market`. The four freshness flags are the difference between "price is stale, do not quote" and "price is fine". |
| `export/historicalTrades` auth | Required. Without it: `400 invalid param : auth query param and Authorization header are both empty`. Either the `auth` query parameter **or** the header satisfies it. |
| `referral/points` auth | Required: `400 invalid param : auth query param and Authorization header are empty`. |
| `/referral/*` POST paths | `404` on GET — evidence they are POST-only (method-limited, not absent): `create`, `update`, `use`, `kickback/update`. |
| `/rfq/create`, `/rfq/respond`, `/rfq/update` | `404` on GET (POST-only); `/rfq/list` answers `401` on GET, i.e. it exists and wants auth. |
| `/createIntentAddress`, `/fastwithdraw`, `/notification/ack`, `/setAccountMetadata` | `404` on GET (POST-only). |
| `/referral/get`, `/referral/points`, `/referral/userReferrals`, `/rfq/get` | `400` with bad parameters on GET, i.e. they exist and are GET. |
| `/referral/*` (all 8) | **Completely broken until 2026-12-12**: the SDK built the full URL itself (`"{base_url}/api/v1/referral/get?..."`) and handed it to an `endpoint()` helper that prepends the base URL again, so every call went out as `https://mainnet.zklighter.elliot.aihttps//mainnet.zklighter.elliot.ai/api/v1/referral/get?...`. Fixed to bare paths; `referral_get` now answers `200` live. |

A `404` on GET is *evidence* that a path is POST-only, not proof: the venue could
also have removed it. Where the distinction mattered, the presence of the path in
the 1.3.1 spec plus a `400`/`401` from a sibling was used to decide.

| `accountTxs` | **Blocked at the CDN, not auth-gated.** Probed live 2026-12-12 with a fresh `create_auth_token` token: `by=account_index&value=692603&limit=20` answers `403` for **all three transports** (no token, `authorization: <token>` header, `?auth=<token>` query), with a CloudFront HTML body starting `<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN"` and `X-Cache: Error from cloudfront` — while `/accountMetadata`, `/feeTiers`, `/events`, `/orderBooks` and `/trades` answer `200` on the same connection. Real contract (from the in-repo `lighter-python/openapi.json`): `by` is the **single enum value `account_index`**; `value` and `limit` are required, with `limit` in `1..=100`; `index` is an **int64 transaction index**, not an opaque cursor; `types` is an optional repeated `uint8`; auth travels as the `authorization` header or the `auth` query. The response is `{code, txs}` with **both required** — a body without `txs` is a protocol error, and the SDK now returns `ApiError::Json` for it rather than an empty page. That empty-page behaviour is what used to make a 403 look like "this account never traded": the SDK used to send `account_index=` to three guessed path spellings and return an **empty page** when all failed. It now sends the real parameters and raises the 403 as an error rather than an empty page — with `send_guarded` preserving response bodies it arrives as `ApiError::Api` carrying `HTTP 403:` plus the CloudFront body (`ApiError::Http` now means only that the body could not be read) — which no token can clear until the venue lifts the path block. |
| `currentHeight`, `blocks`, `txs`, `block`, `blockTxs`, `currentStatus`, `livePoints/total` | **Blocked at the CDN, not auth-gated** (same 2026-12-12 probe, via `auth_transport_probe`). Every transport — none, `authorization` header, `auth` query — answers `403`. The block/tx reads return a CloudFront HTML page starting `<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 4.01 Transitional//EN"` (`X-Cache: Error from cloudfront`); `livePoints/total` and `currentStatus` return an **empty** body with `X-Cache: FunctionGeneratedResponse from cloudfront`, i.e. a CloudFront function denies the path before any handler that could read a token. A browser User-Agent is blocked identically, so it is path-based, not bot filtering. The SDK therefore sends no token on `get_current_height` / `get_blocks` / `get_txs` and documents the block; nothing on the client side can fix it. |
| `portfolio/boPnl` | **Authenticated**, and absent from the 1.3.1 `openapi.json` (newer venue endpoint). Without a token: `400 {"code":20001,"message":"invalid param : auth query param and Authorization header are both empty"}`. Both transports then answer `200`. `get_bo_pnl` mints a token and sends it in the `authorization` header; its signature is unchanged. |
| `trades` `sort_by` | **Required** (enum `block_height|timestamp|trade_id`): `400 {"code":20001,"message":"invalid param "}` when omitted — note the empty message. `sort_by=timestamp` returns `200` with trades and a `next_cursor`, and a second page fetched with only `market_id` + `limit` + `sort_by` + `cursor` **advances**, so the ignored parameters (`sort_dir`, `type`, `role`, `market_type`, `aggregate`, `from`, `ask_filter`) are all at venue defaults and are deliberately not sent. `get_trades` now appends `sort_by=timestamp`; its signature is unchanged. |
| `positionFunding` | `market_ids` is a **repeated** key (`?market_ids=0&market_ids=1`), not `market_id=`; `side`, `cursor`, `start_timestamp`, `end_timestamp` are optional. Live: both spellings return `200`, and `side=long` vs `side=all` returned identical rows, so the venue appears to ignore `side` — do not rely on it filtering. Each row carries `side: null`. |
| `setAccountMetadata` | The account indices live in the **body**, not the query string: `{master_account_index, target_account_index, api_key_index, metadata}`, with `metadata` a **JSON string** (`StrictStr` in 1.3.1), plus the `authorization` header. There is no query parameter. An earlier revision sent `?account_index=` and an object-valued `metadata`, which matched neither the reference client nor the body schema. |
| `setMakerOnlyApiKeys` | `api_key_indexes` is a JSON-encoded **array inside one form field**, sent as `application/x-www-form-urlencoded` like every other POST here — not multipart. |
| `accountLimits` | Auth required (`400 invalid param : auth query param and Authorization header are both empty` without it), so the response shape cannot be probed anonymously; taken from the 1.3.1 model instead. The response carries the fee tier (`current_maker_fee_tick`, `current_taker_fee_tick`, `user_tier_name`) and LIT staking fields (`effective_lit_stakes`, `leased_lit`, `user_tier_last_update`); all six were missing from the struct, so reading the fee tier silently produced `None`. |
| `accountMetadata` | Public (`200` without a token). Live fields: `account_index`, `name`, `description`, `can_invite`, `referral_points_percentage`, `can_rfq`, `can_rfq_market_ids`, `agent_enabled`, `created_at`, `metadata` (`{"color": ""}` on an empty account). `can_rfq`, `can_rfq_market_ids`, `agent_enabled` and `metadata` were absent from the struct. |
| `accountActiveOrders` / `accountInactiveOrders` `market_id` | **Optional — omit it for "all markets".** The spec text says so, and the official Python client omits the parameter when its argument is `None`. The SDK used to send `market_id=255` when asked for "all"; live, that read disagreed with a market-filtered read (one resting order vs zero), so the SDK now **omits** the parameter. The `255` sentinel is not a safe substitute for omission. |

### Venue codes seen live (2026-12-12)

Verbatim, because these are the strings a reader will paste into a search box:

| Code | Message (verbatim) | Where it came from |
|---|---|---|
| `22401` | `invalid timestamp: timestamp must be greater than 0 ...` | `/pnl` with `start_timestamp=0` |
| `22501` | `start_timestamp must be on or after January 1, 2025 UTC` | `/export` |
| `22510` | `historical data export requires a one-time payment` | `/export/historicalTrades` |
| `29404` | `not found: User has no pending deposit` | `/deposit/latest` when the account truly has no pending deposit — correct behaviour, not a failure to retry |
| `20001` | `market does not have a synthetic spot info` | `/syntheticSpotInfo` for a stock market — correct behaviour, not a bug |
| `23000` | `Too Many Requests!:  Not enough volume quota` | volume quota exhausted (note the two spaces after `!:`) |

### `volume_quota_remaining`

1.3.1 added `volume_quota_remaining` to the `sendTx` and `sendTxBatch` replies,
and it is the only advance warning a bot gets before the venue answers
`23000 Too Many Requests!:  Not enough volume quota` — a refusal that arrives
*after* the budget is gone. `SubmitAck::volume_quota_remaining()` reads it from
either transport, `SubmitAck::has_quota()` turns it into the "keep submitting?"
question, and a missing field counts as "has quota" so a silent venue does not
stall a submitter that just succeeded.

**Three quota buckets, measured 2026-12-12.** Every successful ack also carries
`remaining_send_tx` and `remaining_cancel_tx` (both `4999` observed) and, for
post-only traffic, the message `{"ratelimit": "didn't use volume quota"}` — the
send and cancel buckets were untouched by that traffic. With the **volume**
quota exhausted the behaviour splits by transaction class: a single post-only
**create** and a single **cancel** are accepted (they draw on the send/cancel
buckets), while `modify_order`, `cancel_all_orders` and any taker/market order
are refused `23000`. So **cancel-all is charged as trading, not as cancelling** —
"cancel is cheap" holds per order only.

## Re-probing

The probes are plain GETs. Keep them that way: a POST probe against mainnet can
create state you then have to reconcile by hand. A worked recipe:

```python
import urllib.request, urllib.error
base = "https://mainnet.zklighter.elliot.ai"
try:
    r = urllib.request.urlopen(base + "/api/v1/feeTiers?filter=all", timeout=20)
    print(r.status, r.read(200))
except urllib.error.HTTPError as e:      # 400/401/404 are all informative
    print(e.code, e.read(200))
```

Read the body, not just the status: this venue returns `400` **with**
`{"code":20001,"message":"invalid param : <which one>"}` for a missing parameter,
which is how the required parameters above were confirmed.
