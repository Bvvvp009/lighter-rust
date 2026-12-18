//! Fee-tier round trip: read the tier, change it, change it back — and never leave it changed.
//!
//! Two failure modes this example is built around, because both of them turn a read into a write
//! or a crash into a silently broken account:
//!
//! 1. **A missing read must never become a write.** If `GET /api/v1/accountLimits` returns no
//!    usable `user_tier`, this example refuses to run at all. The old behaviour substituted the
//!    literal string `"unknown"` and then posted it back as `new_tier` during the restore.
//! 2. **The restore runs on every exit path** after the change has been *attempted* — including a
//!    transport error, where the venue may still have applied the change. The restore is then
//!    verified by re-reading `accountLimits`, and if the account is left on the temporary tier the
//!    process exits non-zero instead of reporting success.
//!
//! Gate: `RUN_LIVE_ORDERS=true` (or `1`). `DRY_RUN=1` prints the plan and exits 0 with no
//! credentials and no network.

use api_client::tx::constants::CHAIN_ID_MAINNET;
use api_client::LighterClient;
use std::env;

/// `DRY_RUN=1` (or `true`) prints how both tiers would be derived and exits 0: no credential is
/// read, no client is built and nothing is signed. The *current* tier can only be read from the
/// venue, so the dry run names the call it would make instead of inventing an answer.
fn dry_run_requested() -> bool {
    std::env::var("DRY_RUN")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn env_display(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => format!("<unset — set {name}>"),
    }
}

fn dry_run_report() {
    println!("{}", "=".repeat(80));
    println!(">> DRY RUN — ACCOUNT FEE-TIER ROUND TRIP");
    println!("{}", "=".repeat(80));
    println!("nothing is signed, submitted or sent; no credential and no network are used.\n");
    println!("  account index    : {}", env_display("ACCOUNT_INDEX"));
    println!("  api key index    : {}", env_display("API_KEY_INDEX"));
    println!(
        "  read it would do : GET /api/v1/accountLimits -> `user_tier` (the ONLY source of the"
    );
    println!("                     current tier; there is no offline derivation for it)");
    println!("  target rule      : \"premium\" unless the current tier is already premium, then \"standard\"");
    println!(
        "  write it would do: POST /api/v1/changeAccountTier {{account_index, new_tier}} — twice:"
    );
    println!("                     once to the target, once back to the tier read at the start");
    println!(
        "  guard 1          : no usable `user_tier` -> REFUSE, non-zero exit, no write at all"
    );
    println!("                     (a missing read must never become new_tier=\"<placeholder>\")");
    println!("  guard 2          : the restore is attempted after the change is *attempted*, so a");
    println!("                     transport error cannot leave the account on the temporary tier");
    println!(
        "  verification     : accountLimits is re-read after the change and after the restore;"
    );
    println!("                     the account left on the temporary tier exits non-zero");
    println!();
    println!("done: nothing was signed or sent.");
}

/// Read the tier, distinguishing "the venue said nothing" from "the read failed".
async fn read_tier(
    client: &LighterClient,
    account_index: i64,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let limits = client.get_account_limits(account_index).await?;
    Ok(limits
        .user_tier
        .map(|tier| tier.trim().to_string())
        .filter(|tier| !tier.is_empty() && !tier.eq_ignore_ascii_case("unknown")))
}

fn describe(response: &api_client::types::ResultCode) -> (bool, String) {
    let code = response.code.unwrap_or(200);
    let ok = code == 200 && response.success != Some(false);
    let message = response
        .message
        .as_deref()
        .unwrap_or("(no message)")
        .to_string();
    (ok, format!("code {code}: {message}"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Ahead of the live gate on purpose: a dry run must succeed with no environment at all.
    if dry_run_requested() {
        dry_run_report();
        return Ok(());
    }

    dotenv::dotenv().ok();

    // Live-fire gate: no key is read and no client is built unless this is set explicitly.
    let live_orders = std::env::var("RUN_LIVE_ORDERS")
        .map(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false);
    if !live_orders {
        eprintln!(
            "refusing to run: this example changes the account fee tier and then changes it \
             back (it mutates account configuration rather than placing an order). Set \
             RUN_LIVE_ORDERS=true to proceed."
        );
        std::process::exit(1);
    }

    let base_url = env::var("BASE_URL")?;
    let account_index: i64 = env::var("ACCOUNT_INDEX")?.parse()?;
    let api_key_index: u8 = env::var("API_KEY_INDEX")?.parse()?;
    let api_key = env::var("API_PRIVATE_KEY")?;

    let chain_id = std::env::var("LIGHTER_CHAIN_ID")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(CHAIN_ID_MAINNET);
    let client = LighterClient::new(base_url, &api_key, account_index, api_key_index, chain_id)?;

    // ── Read before writing. No tier, no run: the restore target would otherwise be invented. ──
    let current_tier = match read_tier(&client, account_index).await {
        Ok(Some(tier)) => tier,
        Ok(None) => {
            return Err(
                "GET /api/v1/accountLimits returned no usable `user_tier`, so this run has no \
                 tier to restore to and would have to invent one. Refusing to change anything: \
                 retry when the read succeeds, or check the account with `auth_check` first."
                    .into(),
            )
        }
        Err(e) => {
            return Err(format!(
                "could not read the current tier from GET /api/v1/accountLimits ({e}). Refusing to \
                 change a tier whose original value is unknown — nothing was written."
            )
            .into())
        }
    };
    println!("before_tier={current_tier}");

    let target_tier = if current_tier.eq_ignore_ascii_case("premium") {
        "standard"
    } else {
        "premium"
    };
    println!("target_tier={target_tier}");

    // From here on nothing may `?` out: every path must reach the restore below.
    let mut problems: Vec<String> = Vec::new();

    match client
        .change_account_tier(account_index, target_tier, None)
        .await
    {
        Ok(response) => {
            let (ok, detail) = describe(&response);
            println!("change_response={}", detail);
            if !ok {
                problems.push(format!(
                    "changeAccountTier -> {target_tier} failed ({detail})"
                ));
            }
        }
        Err(e) => {
            println!("change_error={e}");
            problems.push(format!(
                "changeAccountTier -> {target_tier} errored ({e}); the venue may still have \
                 applied it, so the restore still runs"
            ));
        }
    }

    match read_tier(&client, account_index).await {
        Ok(Some(tier)) => println!("after_tier={tier}"),
        Ok(None) => problems.push(
            "GET /api/v1/accountLimits returned no usable `user_tier` after the change, so the \
             change itself is unverified"
                .to_string(),
        ),
        Err(e) => problems.push(format!(
            "could not re-read the tier after the change ({e}), so the change is unverified"
        )),
    }

    // ── Restore, unconditionally, then prove it took. ────────────────────────────────────────
    println!("restoring tier to {current_tier}...");
    match client
        .change_account_tier(account_index, &current_tier, None)
        .await
    {
        Ok(response) => {
            let (ok, detail) = describe(&response);
            println!("restore_response={}", detail);
            if !ok {
                problems.push(format!("restore to {current_tier} failed ({detail})"));
            }
        }
        Err(e) => {
            println!("restore_error={e}");
            problems.push(format!("restore to {current_tier} errored ({e})"));
        }
    }

    match read_tier(&client, account_index).await {
        Ok(Some(tier)) => {
            println!("restored_tier={tier}");
            if tier.eq_ignore_ascii_case(&current_tier) {
                println!("OK: the account is back on its original tier ({current_tier}).");
            } else {
                problems.push(format!(
                    "the account is on tier {tier}, not the original {current_tier} — restore it \
                     by hand: POST /api/v1/changeAccountTier {{account_index: {account_index}, \
                     new_tier: \"{current_tier}\"}}"
                ));
            }
        }
        Ok(None) => problems.push(format!(
            "the restore to {current_tier} could not be verified: accountLimits reported no \
             usable `user_tier`. Check the account tier by hand."
        )),
        Err(e) => problems.push(format!(
            "the restore to {current_tier} could not be verified ({e}). Check the account tier by \
             hand."
        )),
    }

    if problems.is_empty() {
        Ok(())
    } else {
        for problem in &problems {
            eprintln!("PROBLEM: {problem}");
        }
        Err(format!(
            "{} problem(s) during the tier round trip{}",
            problems.len(),
            if problems
                .iter()
                .any(|p| p.contains("not the original") || p.contains("could not be verified"))
            {
                " — the account may be left on the temporary tier"
            } else {
                ""
            }
        )
        .into())
    }
}
