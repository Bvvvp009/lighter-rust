//! Sequential multi-signature verification.

use crate::{CryptoError, Result};

/// Verify multiple Schnorr signatures sequentially.
///
/// Each signature is checked individually by calling
/// [`verify_signature`](crate::verify_signature).  Verification stops and
/// returns `Ok(false)` as soon as the first invalid signature is found.
///
/// # Name clarification
///
/// This is **not** a true cryptographic batch verifier.  A proper Schnorr
/// batch verifier would combine the `n` equations into a single multi-scalar
/// multiplication (roughly `O(n / log n)` group operations) using a randomised
/// linear combination, achieving roughly 50 % fewer multiplications for large
/// `n`.  This function performs `O(n)` independent verifications and is
/// therefore equivalent in cost to calling `verify_signature` in a loop —
/// hence the honest name `verify_all` rather than `batch_verify`.
///
/// A true batch verifier may be added in a future release without breaking
/// this interface.
///
/// # Arguments
///
/// * `signatures`  — Slice of 80-byte Schnorr signatures.
/// * `messages`    — Slice of 40-byte messages, one per signature.
/// * `public_keys` — Slice of 40-byte public keys, one per signature.
///
/// # Errors
///
/// Returns `Err` if any input is malformed (wrong length, non-canonical
/// encoding, invalid public key).  Returns `Ok(false)` if a signature is
/// well-formed but does not verify.
pub fn verify_all(
    signatures: &[Vec<u8>],
    messages: &[[u8; 40]],
    public_keys: &[[u8; 40]],
) -> Result<bool> {
    let n = signatures.len();

    if n == 0 {
        return Ok(true);
    }

    if messages.len() != n || public_keys.len() != n {
        return Err(CryptoError::InvalidSignature);
    }

    for i in 0..n {
        let is_valid = crate::verify_signature(&signatures[i], &messages[i], &public_keys[i])?;
        if !is_valid {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Deprecated alias for [`verify_all`].
///
/// The original name `batch_verify` implied a true batch verifier (randomised
/// linear combination of the verification equations), which this function is
/// not — see [`verify_all`] for the honest name and the rationale.  New code
/// should call [`verify_all`]; this alias is kept so existing callers keep
/// compiling.
#[deprecated(
    since = "0.1.2",
    note = "renamed to `verify_all`; this is sequential verification, not a true batch verifier"
)]
pub fn batch_verify(
    signatures: &[Vec<u8>],
    messages: &[[u8; 40]],
    public_keys: &[[u8; 40]],
) -> Result<bool> {
    verify_all(signatures, messages, public_keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schnorr::sign_with_nonce;
    use crate::{Point, ScalarField};

    #[test]
    fn test_verify_all_valid() {
        let mut sigs = Vec::new();
        let mut msgs = Vec::new();
        let mut pks = Vec::new();

        // Use deterministic keys and nonces to avoid randomness issues
        for i in 1..=5 {
            let mut sk_bytes = [0u8; 40];
            sk_bytes[0] = i as u8;

            let mut nonce_bytes = [0u8; 40];
            nonce_bytes[0] = (i * 17) as u8; // Deterministic nonce

            let sk = ScalarField::from_bytes_le(&sk_bytes).unwrap();
            let pk = Point::generator().mul(&sk).encode().to_bytes_le();

            // Create deterministic messages
            let mut msg = [0u8; 40];
            msg[0] = i as u8;
            msg[1] = (i * 2) as u8;
            msg[2] = (i * 3) as u8;

            let sig = sign_with_nonce(&sk_bytes, &msg, &nonce_bytes).unwrap();

            sigs.push(sig);
            msgs.push(msg);
            pks.push(pk);
        }

        assert!(verify_all(&sigs, &msgs, &pks).unwrap());
    }

    /// The deprecated alias must still work and delegate correctly.
    #[test]
    fn test_batch_verify_alias_delegates() {
        #![allow(deprecated)]
        let mut sigs = Vec::new();
        let mut msgs = Vec::new();
        let mut pks = Vec::new();

        let mut sk_bytes = [0u8; 40];
        sk_bytes[0] = 7;
        let mut nonce_bytes = [0u8; 40];
        nonce_bytes[0] = 99;
        let sk = ScalarField::from_bytes_le(&sk_bytes).unwrap();
        let pk = Point::generator().mul(&sk).encode().to_bytes_le();
        let mut msg = [0u8; 40];
        msg[0] = 7;
        let sig = sign_with_nonce(&sk_bytes, &msg, &nonce_bytes).unwrap();
        sigs.push(sig);
        msgs.push(msg);
        pks.push(pk);

        assert!(batch_verify(&sigs, &msgs, &pks).unwrap());
    }
}
