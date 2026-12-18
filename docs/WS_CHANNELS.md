# WebSocket channels — what we subscribe to, and what the venue answers

One socket, one frame grammar: the client sends `{"type":"subscribe","channel":"<channel>"}`
(plus `"auth"` when the channel is private), and the venue replies
`subscribed/<name>` once and then `update/<name>` forever. `unsubscribe` works the same way.

Everything below was checked two ways: the channel list against a **live probe** of
`wss://mainnet.zklighter.elliot.ai/stream`, and the parsing against frames captured from that
probe (the unit tests in `api-client/src/websocket.rs` deserialise the real payloads, so a venue
that renames a field fails a test instead of silently producing defaults).

## Public channels

| Channel | Subscribe method | Payload | Notes |
|---|---|---|---|
| `order_book/{market_id}` | `subscribe_order_book` | `WsOrderBookUpdate` | Snapshot then deltas. `offset` must be contiguous — a gap means a missed update, not a reorder. |
| `trade/{market_id}` | `subscribe_trade` | `WsTradeUpdate` | Includes liquidation trades. |
| `market_stats/{market_id}` | `subscribe_market_stats` | `WsMarketStats` | **New.** Mark/index/mid, funding, open interest, daily aggregates. |
| `candle/{market_id}/{resolution}` | `subscribe_candle` | `WsCandleUpdate` | **New.** `resolution` is required (`1m`, `5m`, `15m`, `1h`, …, validated as `\d+[smhd]`). |
| `bo_market_stats/{market_id}` | `subscribe_bo_market_stats` | `WsBoMarketStats` | Binary-options markets. |
| `bo_market_stats/all` | `subscribe_all_bo_market_stats` | `WsBoMarketStats` (keyed map) | Includes inactive/settled markets — check metadata before trading. |
| `up_down_candle/{symbol}/{duration}/{resolution}` | `subscribe_up_down_candle` | `WsUpDownCandle` | Underlying price for an up/down series; `resolution` is `1s` or `30s`. |
| `height` | `subscribe_height` | `WsHeight` | **New.** Sequencer batch height. Nothing else rides this channel, so silence means the venue stopped producing blocks. |
| `account_all/{account_index}` | `subscribe_account_all` | `WsAccountMessage` | Public snapshot shape; BO positions appear in `bo_positions`. |

## Channels that require an auth token

The token rides **inside the subscribe frame** (`"auth": "<token>"`), not in an HTTP header.
A missing token is not silence — the venue answers an error frame, which the client surfaces.

| Channel | Subscribe method | Payload | Live error without a token |
|---|---|---|---|
| `account_market/{market_id}/{account_index}` | `subscribe_account_market` | `WsAccountMarket` | `auth field is required` |
| `account_orders/{market_id}/{account_index}` | `subscribe_account_orders` | `WsAccountOrders` | same |
| `account_all_assets/{account_index}` | `subscribe_account_all_assets` | `WsAccountAssets` | same |
| `account_all_orders/{account_index}` | `subscribe_account_all_orders` | `WsAccountAllOrders` | same |
| `account_all_positions/{account_index}` | `subscribe_account_all_positions` | `WsAccountAllPositions` | same |
| `account_all_trades/{account_index}` | `subscribe_account_all_trades` | `WsAccountAllTrades` | same |
| `notification/{account_index}` | `subscribe_notification` | `WsMessage::Unknown` (raw JSON) | `20001 invalid param : auth field is required: notification:<idx>` |
| `rfq` | `subscribe_rfq` | `WsMessage::Unknown` (raw JSON) | `20001 invalid param : auth field is required: rfq` |

`notification` and `rfq` are new to the venue and the SDK does not model their payloads yet;
`WsMessage::Unknown` carries the raw JSON so a caller can read fields before we add a struct.
Their **existence and auth requirement** are measured, not guessed — see the probe output below.

## Grammar quirks that cost time if you assume symmetry

1. **Subscribe with slashes, read the echo with colons.** You send `candle/0/1m`;
   the frame comes back as `"channel": "candle:0:1m"`. Same for `market_stats:0` and
   `account_market:1:692603`. Parsers that split on `/` find nothing.
2. **`candle` needs a resolution.** `candle/0` is refused with
   `30005 Invalid Channel: (candle requires market_id and resolution)`.
3. **`up_down_candle` is keyed by symbol, not market id.**
   `up_down_candle/15274` is refused: the venue wants
   `up_down_candle/{symbol}/{duration}/{resolution}` (e.g. `up_down_candle/btc/5m/1s`).
4. **`market_stats` is not `bo_market_stats`.** Different channel, different payload:
   the tradable-market one nests everything under `market_stats`, the BO one carries
   `bo_market_stats` as either a single object or a market-id keyed map.
5. **Two candle clocks.** `candle` buckets are stamped in **milliseconds**, `up_down_candle`
   buckets in **seconds**. Mixing them misplaces a bar by three orders of magnitude.

## Measured channel availability

Independent probe (subscribe once, read the first reply, no credentials):

```
order_book/0                     OK subscribed/order_book
trade/0                          OK subscribed/trade
market_stats/0                   OK subscribed/market_stats
candle/0/1m                      OK subscribed/candle
candle/0                         ERR 30005 (candle requires market_id and resolution)
bo_market_stats/15274            OK subscribed/bo_market_stats
up_down_candle/15274             ERR 30005 (up_down_candle requires symbol, duration and resolution)
height                           OK subscribed/height
account_all/692603               OK subscribed/account_all
notification/692603              ERR 20001 invalid param : auth field is required: notification:692603
rfq                              ERR 20001 invalid param : auth field is required: rfq
spot_order_book_details/0        ERR 30005 Invalid Channel
funding/0                        ERR 30005 Invalid Channel
```

`spot_order_book_details` and `funding` are **not** channels. Funding is a REST read
(`/api/v1/funding-rates`); the spot order book uses `order_book/{market_id}` with the spot
market's id. A `30005` here means "no such channel", not "bad parameters".

## Not modelled

`WsMessage::Unknown(Value)` is deliberate rather than a gap: the venue adds message types
without a client release, and a bot that crashes on an unrecognised frame is worse than one
that can inspect it. New channels are added with a typed variant plus a test that deserialises a
**captured** frame — see `channel_parity_tests` in `api-client/src/websocket.rs`.
