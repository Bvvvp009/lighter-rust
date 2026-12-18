# Changelog

## [Unreleased] — ships as 0.2.0

### Changed — crate names
Four of the five crates now publish under Lighter-scoped package names, because `lighter-sdk`,
`api-client`, `signer` and `goldilocks-crypto` were already owned by other people on crates.io:
`lighter-rust-sdk` (library `lighter_sdk`), `lighter-api-client` (`api_client`), `lighter-signer`
(`signer`) and `lighter-goldilocks-crypto` (`goldilocks_crypto`). `poseidon-hash` keeps its name.
Every `[lib] name` is unchanged, so no `use` statement changes — only the `[dependencies]` key. The
per-directory table is under [0.2.0](#020---2026-12-13) below.

`lighter-goldilocks-crypto` is a new package rather than an update of `goldilocks-crypto`: the two
have diverged in both directions (this one adds `warmup_fixed_base` / `verify_all`; the published
`goldilocks-crypto` adds `SchnorrError` / `Scalar`), so shipping this source under that name would
have removed public API.

Publish order is forced by the dependency chain: `poseidon-hash` → `lighter-goldilocks-crypto` →
`lighter-signer` → `lighter-api-client` → `lighter-rust-sdk`.

### Fixed — tx 45 `ApproveIntegratorTx`
- `approval_expiry == 0` now **rejects non-zero fees**. Zero expiry means "revoke integrator
  approval", and a revocation must carry all-zero fees. Matches
  `ErrApprovalExpiryZeroOnRevocation` in upstream `lighter-go` (commit `c26ac34`). Previously such a
  transaction validated locally and was signed for a revocation that did not say what it revoked.

### Added
- `ChangeEcdsaPubKeyTx` (tx 54) is now re-exported from `lighter_sdk`, so the ECDSA public-key
  change is reachable from the umbrella crate root. Its `pub_key` is a `[u8; 33]` compressed SEC1
  key serialised as a JSON **number array** — tx 54 is the one transaction that differs from the
  base64 string every other tx uses.
- `poseidon-hash` 0.1.5: documentation improvements and a new `Goldilocks::from_signed_i64`, which
  maps a negative `i64` to the field element it means (`-10` → `p - 10`) instead of the
  `from_canonical_u64` bit-cast. **Hash outputs are byte-identical to published 0.1.4** — no
  Poseidon2 constant, round count or serialisation changed.

### Documented — deliberate deviation from Go
- `validation::order_index` is **stricter than `lighter-go`**. Go's rule
  (`Index < MinClientOrderIndex && Index < MinOrderIndex`, where `MinClientOrderIndex` is 1)
  collapses to "reject 0 and negatives", so every value in `1 ..= 2^48-1` passes. This SDK rejects
  any order index below `MIN_ORDER_INDEX = 1 << 48`, because a non-nil index under that floor is a
  `client_order_index` in a server-index slot: `modify_order(.., 200)` used to validate locally, get
  signed, be sent, and come back "order not found" — a signature and a round trip to learn something
  the caller could have been told for free.

## [0.2.0] - 2026-12-13

First release under the published names. The **library** names are unchanged, so no `use` statement
changes — only the `[dependencies]` key:

| published package | version | library |
|---|---|---|
| `lighter-rust-sdk` | 0.2.0 | `lighter_sdk` |
| `lighter-api-client` | 0.2.0 | `api_client` |
| `lighter-signer` | 0.2.0 | `signer` |
| `lighter-goldilocks-crypto` | 0.1.0 | `goldilocks_crypto` |

`lighter-goldilocks-crypto` is a separate package because this fork and the `goldilocks-crypto` on
crates.io have diverged in both directions (this one adds `warmup_fixed_base`/`verify_all`; 0.1.2 there
adds `SchnorrError`/`Scalar`); publishing it under the existing name would have removed public API.

### Fixed — order semantics that could lose money
- `create_market_order` hardcoded `reduce_only = false`, so **closing a position could flip it**. The
  flag is now a required argument: no default, and every call site states its intent.
- `order_index` for `cancel_order` / `modify_order` accepts only the venue's server range
  (`MIN_ORDER_INDEX = 1 << 48 ..= MAX_ORDER_INDEX = 2^60 - 1`). A small value such as `200` is a
  `client_order_index` in the wrong field and is now refused **locally**, before signing, instead of
  after a round trip.
- A **5xx is never a venue refusal.** `502`/`504` used to be reported as `Lighter error (code N)` when
  the body happened to carry a `code`, which downstream read as "refused, safe to resubmit" — on a
  request that may have landed. Any 5xx now reports `HTTP <status>: <body>` and classifies as
  **ambiguous**. Body codes are honoured on 2xx/4xx, as a number *or* a quoted string.
- A batch acknowledgement with no `code` no longer becomes `Lighter error (code 0)`.
- `from_leverage(0)` silently became 100x; leverage is now validated (`MIN_LEVERAGE..=MAX_LEVERAGE`)
  and rejected rather than clamped. Negative market indices are rejected instead of panicking in
  `from_canonical_u64`.
- Scheduled `cancel_all` with `time = 0` is rejected.

### Fixed — nonce safety
- A batch is **validated before any nonce is reserved**, so a locally invalid element no longer moves
  the allocator past a gap that the venue then refuses with `21104`.
- A signing failure after reservation releases the block tail-first and reports
  `SignAfterReserve { returned, burned }`; neither variant claims the transaction may have executed.

### Added
- `Session::submit`, `submit_many`, `SubmitAck`/`SubmitError` and `NonceAllocator`, with ambiguity
  reported as a first-class outcome: `may_have_executed()` / `safe_to_resubmit()`.
- Per-market margin fields on `OrderBookDetails` (`default_/min_initial_margin_fraction`,
  `maintenance_`, `closeout_margin_fraction`) plus `default_leverage()` / `max_leverage()`; the
  conversion is written once (`leverage = 10_000 / imf`).
- `examples/batch_atomicity_probe.rs`, which established **live** that `sendTxBatch` is atomic at the
  venue: a batch containing one impossible transaction is refused whole and none of it applies.

### Verified
- 622 tests across 33 suites; clippy `-D warnings` clean; `cargo doc` warning-free.
- Live on mainnet: batch atomicity, `exit_paths_smoke` cleanup on refusal, `create_limit_order`
  end-to-end, WS `submit -> ack -> rest -> cancel -> history` clean.

## [Unreleased]

### Security
- Hardened Schnorr signing to require canonical, non-zero private keys and exact 40-byte canonical nonces
- Hardened signature verification to reject non-canonical scalar encodings in `s`/`e`
- Added safer `try_inverse()` APIs for `Goldilocks` and `Fp5Element` while preserving backwards-compatible helpers
- Canonicalized `Fp5Element` byte serialization/deserialization to reject malformed Goldilocks limbs
- Expanded crypto property/negative tests for nonce validation, canonical encodings, and inverse round-trips

### Fixed
- Fixed "invalid signature" errors (21120)
- Fixed nonce validation (nonce 0 handling)
- Fixed `check_api_key()` compatibility with current mainnet `/api/v1/apikeys` responses

### Changed
- All transaction types now use `multipart/form-data` encoding
- Automatic nonce management with lock-free atomic operations

### Added
- Optimistic nonce management for high-performance trading
- Spot trading support
- `get_status`, `get_info`, `get_api_keys`, `get_pnl`, `get_order_books`, and `get_trades` read-only SDK methods
- `get_l1_metadata`, `get_lease_options`, `get_leases`, `get_liquidations`, `get_position_funding`, `get_tokens`, `get_exchange_metrics`, `get_execute_stats`, and `export_data` parity methods
- `create_token`, `revoke_token`, `change_account_tier`, `request_faucet`, and `lit_lease` account-management helpers
- `stake_assets`, `unstake_assets`, `approve_integrator`, and related sign-only parity helpers
- new `lighter-sdk` umbrella crate that re-exports the full Rust SDK surface
- 24 comprehensive examples covering perpetual futures and spot trading
- Comprehensive documentation

### Performance
- Improved HFT performance: orders complete in ~200-500ms
- Lock-free nonce management for maximum throughput
