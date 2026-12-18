//! Create and use an **ECDSA (secp256k1)** API key — no network required.
//!
//! ECDSA is what Lighter's web and mobile UIs now mint by default, and Schnorr API
//! keys are being deprecated. This example shows the whole offline surface of an
//! ECDSA key so the differences from Schnorr are visible side by side.
//!
//! ```bash
//! cargo run -p signer --example ecdsa_key
//! ```

use signer::{check_scheme, eip191_digest, EcdsaKey, KeyKind, KeyManager, Network, SchemeSupport};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ── 1. Pick the scheme the target deployment actually accepts ─────────────
    //
    // Minting a key the server rejects is worse than minting a deprecated one: the
    // key gets registered on-chain and then cannot sign. `generate_for_chain`
    // encodes which deployments have ECDSA live today and logs when it falls back.
    let chain_id = Network::Testnet.chain_id();
    let key = KeyManager::generate_for_chain(chain_id);
    println!("chain id {chain_id} -> generated {:?} key", key.kind());

    // The table that drives that decision, for every deployment.
    for network in [
        Network::Mainnet,
        Network::Testnet,
        Network::Robinhood,
        Network::RobinhoodTestnet,
    ] {
        let ecdsa = check_scheme(network.chain_id(), KeyKind::Ecdsa);
        println!(
            "  {:<18} chain {:>6}  ECDSA: {:?}",
            network.name(),
            network.chain_id(),
            ecdsa.support
        );
    }
    assert!(matches!(
        check_scheme(Network::Testnet.chain_id(), KeyKind::Ecdsa).support,
        SchemeSupport::Supported
    ));

    if key.kind() != KeyKind::Ecdsa {
        println!("\nThis deployment does not take ECDSA yet; forcing one for the demo.");
        return run(KeyManager::generate_ecdsa());
    }
    run(key)
}

fn run(key: KeyManager) -> Result<(), Box<dyn std::error::Error>> {
    // ── 2. The two key encodings, and why the lengths matter ─────────────────
    let private = key.private_key_bytes();
    let public = key.public_key_bytes();
    println!("\nprivate key: {} bytes", private.len());
    println!("public key : {} bytes  (compressed SEC1)", public.len());
    assert_eq!(private.len(), 32, "ECDSA private key is 32 bytes");
    assert_eq!(
        public.len(),
        33,
        "compressed secp256k1 public key is 33 bytes"
    );
    assert!(public[0] == 0x02 || public[0] == 0x03, "SEC1 parity prefix");

    // Length is the only thing that distinguishes the schemes on the wire, so a
    // 32-byte blob is unambiguous.
    let reloaded = KeyManager::new(&private)?;
    assert_eq!(reloaded.kind(), KeyKind::Ecdsa);
    assert_eq!(reloaded.public_key_bytes(), public);

    // ── 3. Sign a 40-byte L2 transaction hash ────────────────────────────────
    let message_hash = [0x11u8; 40];
    let signature = key.sign(&message_hash)?;
    println!(
        "\nL2 signature: {} bytes, scheme {:?}",
        signature.len(),
        signature.kind()
    );
    assert_eq!(signature.len(), 64, "r||s, recovery id trimmed");
    assert_eq!(signature.kind(), KeyKind::Ecdsa);

    // ECDSA uses RFC 6979, so the same input always yields the same bytes. Schnorr
    // picks a random nonce and does not. Never assert equality for Schnorr.
    let again = key.sign(&message_hash)?;
    assert_eq!(
        signature.as_bytes(),
        again.as_bytes(),
        "ECDSA is deterministic"
    );

    // The digest that actually gets signed: EIP-191 over the 40-byte hash.
    let digest = eip191_digest(&message_hash);
    println!("EIP-191 digest: {}", hex::encode(digest));

    // ── 4. Auth tokens: the raw string is signed, not a Poseidon2 hash ───────
    //
    // For Schnorr the message is Poseidon2-hashed first. For ECDSA it is signed as
    // a UTF-8 string, so the EIP-191 prefix length changes with the message length.
    // Deriving that length is why `create_auth_token` exists — do not inline it.
    let deadline = 1_700_000_000i64;
    let token = KeyManager::new(&private)?
        .create_auth_token(deadline, 123_456, 3)
        .map_err(|e| format!("auth token: {e}"))?;
    println!("\nauth token: {token}");
    assert!(token.contains(':'), "token is message:suffix");
    let suffix = token.rsplit(':').next().unwrap();
    assert_eq!(suffix.len(), 128, "64-byte signature as hex");
    assert_eq!(suffix, suffix.to_lowercase(), "hex must be lowercase");
    assert!(
        suffix.chars().all(|c| c.is_ascii_hexdigit()),
        "ECDSA token suffix is hex, not base64"
    );

    // ── 5. L1 signatures keep the recovery id ────────────────────────────────
    //
    // Key registration (`L1Sig`) is verified by *recovering* the signer, so unlike
    // an L2 signature this one carries `v` and is 65 bytes.
    let l1_key = EcdsaKey::from_bytes(&private)?;
    let body = b"Register Lighter Account\n\nnonce: 0x000000000000002a";
    let l1_sig = l1_key.sign_l1_message(body)?;
    println!("\nL1Sig: {l1_sig}");
    assert!(l1_sig.starts_with("0x"));
    assert_eq!(l1_sig.len(), 2 + 130, "65 bytes as hex");

    let bytes = hex::decode(&l1_sig[2..])?;
    assert!(bytes[64] == 27 || bytes[64] == 28, "v is 27/28, not 0/1");
    let array: [u8; 65] = bytes.as_slice().try_into()?;
    let recovered = EcdsaKey::recover_l1_signer(body, &array)?;
    assert_eq!(
        recovered,
        l1_key.public_key_compressed(),
        "the signature must recover to our own key"
    );
    println!("recovered signer: {}...", hex::encode(&recovered[..8]));

    println!("\nAll offline checks passed.");
    Ok(())
}
