use goldilocks_crypto::{ScalarField};
use hex;

fn main() {
    let priv_hex = "REDACTED_ROTATE_THIS_KEY";
    let priv_bytes = hex::decode(priv_hex).unwrap();
    
    let sk = ScalarField::from_bytes_le(&priv_bytes).unwrap();
    println!("Private key hex: {}", priv_hex);
    println!("Scalar limbs: {:?}", sk.0);
    
    let canonical = sk.to_canonical();
    println!("Canonical limbs: {:?}", canonical.0);
    
    let back_to_bytes = sk.to_bytes_le();
    println!("Back to bytes: {}", hex::encode(back_to_bytes));
}
