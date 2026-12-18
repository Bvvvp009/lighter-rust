# Security Policy

This repository contains a signing stack and a trading client for a venue that holds real funds:
`poseidon-hash`, `lighter-goldilocks-crypto`, `lighter-signer`, `lighter-api-client` and the
`lighter-rust-sdk` umbrella crate. A defect in the wrong place is a loss of funds, not a crash, so
reports are taken seriously and handled privately.

## Audit status — read this first

- The crypto stack is **internally hardened and test-verified**, but has **no external, independent
  audit**. See [`docs/crypto-hardening.md`](docs/crypto-hardening.md) and
  [`docs/crypto-audit-readiness.md`](docs/crypto-audit-readiness.md).
- The funds-handling code (transaction construction, nonce allocation, submit and retry logic) is
  **unaudited**.
- There is **no bug bounty**. Reports are acknowledged and credited at the maintainer's discretion;
  no payment is offered or implied.
- Use at your own risk. An external audit is a prerequisite before moving meaningful capital through
  this code.

## Reporting a vulnerability

**Do not open a public issue, pull request or discussion for a suspected vulnerability.**

Email: **[security@Bvvvp009.example — TO-BE-FILLED: replace with a monitored address before
publishing this repository]**

Include, as far as you can:

- the crate and version (from `Cargo.lock`), and the commit if you built from git;
- what the defect is and which invariant it breaks;
- a minimal reproduction, or the exact sequence of calls that triggers it;
- the impact you believe it has (key recovery, signature malleability, nonce reuse, double-fill,
  credential leak, remote crash, …);
- whether you have published or shared the finding anywhere else.

A PGP key or an alternative channel can be provided on request. If the placeholder address above has
not yet been replaced, the repository is not ready for public disclosure of anything security
relevant — say so in the report and use the maintainer's GitHub contact instead.

## Disclosure timeline

The expectation, not a contractual guarantee:

| Step | Target |
|---|---|
| Acknowledgement of the report | 3 business days |
| Initial assessment — confirmed, not a vulnerability, or needs more info | 10 business days |
| Fix for a confirmed high-severity issue | 30 days from confirmation |
| Public disclosure | after a fix is released, coordinated with the reporter; default 90 days from the report |

If a fix will take longer than the schedule above, you will be told why and given a revised date.
Reporters are credited in the changelog and advisory unless they ask not to be. Please give a
reasonable window to ship a patch before publishing.

## Scope

**In scope**

- Correctness of signing: the Poseidon2 message hash, its field order, `chain_id`, nonce and expiry
  handling, Schnorr and ECDSA (RFC 6979) signature generation and verification, EIP-191 prefix
  construction, L1 vs L2 signature encoding (recovery id presence), and auth-token construction.
- Key handling: private-key parsing and length-based scheme dispatch, zeroization, accidental
  disclosure of a private key, auth token or L1 signature through logs, `Debug` output, error
  messages or URLs.
- Nonce handling: allocation, batch reservation, reuse of a refused nonce, resynchronisation, and
  any path that can produce nonce reuse, a nonce gap (`21104`), or a wedged key.
- Submit semantics: misclassification of an unresolved submission as "refused, safe to resubmit"
  (a double-fill), missing retry gates, or a path that resubmits something that may have executed.
- Transaction construction: a field serialised in the wrong shape (number array vs base64), a
  missing or reordered hash element, or an amount/price/leverage computation that silently changes
  the value.
- Panics or unbounded resource use reachable from untrusted input (a venue response, a WebSocket
  frame, a malformed signature or public key).

**Out of scope**

- The Lighter exchange itself, its API semantics, venue-side bugs, or anything requiring an account
  compromise on the venue's side (report those to the venue).
- The official Go/Python SDKs, and the vendored `lighter-go/` and `lighter-python/` reference clones
  in this repository (they are third-party code, kept only for reference).
- The `poseidon-hash` and `goldilocks-crypto` packages on crates.io published by other authors.
- Findings that require the attacker to already control the machine, the process memory, the
  environment, the `.env` file, or the private key.
- Missing hardening that has no demonstrated impact (for example, the absence of a formally
  verified side-channel model), and results from generic scanners with no reachable path shown.
- The absence of an audit, the absence of a bug bounty, or a disclosure of a dependency's advisory
  with no exploitable path in this code.
- Test code, examples and benchmarks, unless a defect there leaks a credential or sends a live order
  without the documented opt-in.

## Safe harbour

Good-faith research that respects this policy, avoids privacy violations, and does not degrade the
service or touch other people's accounts will not be pursued. Do not test against accounts you do
not own; do not place orders on mainnet to demonstrate a defect — a signed message, a local test
case, or a dry-run against testnet is enough. Never leave a position or a resting order behind.
