#![forbid(unsafe_code)]
//! # Poseidon Hash (Goldilocks)
//!
//! Rust implementation of Poseidon2 hash function and Goldilocks field arithmetic.
//!
//! ## ⚠️ Security Warning
//!
//! **This library has NOT been audited and is provided as-is. Use with caution.**
//!
//! - Prototype implementation focused on correctness
//! - **Not security audited** - do not use in production without proper security review
//! - While the implementation appears to work correctly, cryptographic software requires careful auditing
//! - This is an open-source contribution and not an official Lighter Protocol library
//! - Use at your own risk
//!
//! ## Overview
//!
//! This crate provides essential cryptographic primitives for Zero-Knowledge proof systems:
//!
//! - **Goldilocks Field**: A special prime field (p = 2^64 - 2^32 + 1) optimized for 64-bit CPU operations
//! - **Poseidon2 Hash**: A ZK-friendly hash function designed for low constraint counts in ZK circuits
//! - **Fp5 Extension Field**: Quintic extension field (GF(p^5)) for elliptic curve operations
//!
//! ## Features
//!
//! - Fast field arithmetic with optimized modular reduction
//! - Efficient Poseidon2 hash implementation
//! - 40-byte field elements for cryptographic operations
//! - Production-grade performance and security
//!
//! ## Example
//!
//! ```rust
//! use poseidon_hash::{Goldilocks, hash_to_quintic_extension};
//!
//! // Field arithmetic
//! let a = Goldilocks::from_canonical_u64(42);
//! let b = Goldilocks::from_canonical_u64(10);
//! let sum = a.add(&b);
//! let product = a.mul(&b);
//!
//! // Poseidon2 hashing
//! let elements = vec![
//!     Goldilocks::from_canonical_u64(1),
//!     Goldilocks::from_canonical_u64(2),
//!     Goldilocks::from_canonical_u64(3),
//! ];
//! let hash = hash_to_quintic_extension(&elements);
//! ```

use zeroize::Zeroize;

/// Goldilocks field element.
///
/// The Goldilocks field uses prime modulus p = 2^64 - 2^32 + 1, which is optimized for:
/// - Fast modular reduction using bit manipulation
/// - Efficient 64-bit CPU operations
/// - Zero-Knowledge proof systems (Plonky2, STARKs)
///
/// # Example
///
/// ```rust
/// use poseidon_hash::Goldilocks;
///
/// let a = Goldilocks::from_canonical_u64(42);
/// let b = Goldilocks::from_canonical_u64(10);
/// let sum = a.add(&b);
/// let product = a.mul(&b);
/// ```
#[derive(Debug, Clone, Copy, Zeroize)]
pub struct Goldilocks(pub u64);

/// Two Goldilocks elements are equal iff they represent the same field element,
/// i.e., their *canonical* (reduced mod p) values are identical.
/// This is necessary because arithmetic operations (especially `mul`) can produce
/// non-canonical representations where the raw u64 exceeds the modulus.
impl PartialEq for Goldilocks {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.to_canonical_u64() == other.to_canonical_u64()
    }
}
impl Eq for Goldilocks {}

impl Goldilocks {
    /// Field modulus: p = 2^64 - 2^32 + 1 = 0xffffffff00000001
    pub const MODULUS: u64 = 0xffffffff00000001;

    /// Epsilon constant: (1 << 32) - 1 = 0xffffffff
    /// Used for efficient modular reduction
    pub const EPSILON: u64 = 0xffffffff;

    /// The order of the field (same as MODULUS)
    pub const ORDER: u64 = Self::MODULUS;

    /// Returns the zero element of the field.
    pub fn zero() -> Self {
        Goldilocks(0)
    }

    /// Returns the multiplicative identity (one) of the field.
    pub fn one() -> Self {
        Goldilocks(1)
    }

    /// Checks if this element is zero.
    pub fn is_zero(&self) -> bool {
        self.to_canonical_u64() == 0
    }

    /// Converts this field element to its canonical representation as a u64.
    ///
    /// The canonical form ensures the value is in the range [0, MODULUS).
    pub fn to_canonical_u64(&self) -> u64 {
        let x = self.0;
        let (reduced, borrow) = x.overflowing_sub(Self::MODULUS);
        let mask = 0u64.wrapping_sub((!borrow) as u64);
        x ^ (mask & (x ^ reduced))
    }

    /// Adds two field elements with modular reduction.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_canonical_u64(100);
    /// let b = Goldilocks::from_canonical_u64(50);
    /// let sum = a.add(&b);
    /// assert_eq!(sum.to_canonical_u64(), 150);
    /// ```
    pub fn add(&self, other: &Goldilocks) -> Goldilocks {
        // Field addition with modular reduction using epsilon optimization
        let (sum, over) = self.0.overflowing_add(other.0);
        let (sum, over) = sum.overflowing_add(over as u64 * Self::EPSILON);
        let final_sum = sum.wrapping_add(over as u64 * Self::EPSILON);
        Goldilocks(final_sum)
    }

    /// Subtracts two field elements with modular reduction.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_canonical_u64(100);
    /// let b = Goldilocks::from_canonical_u64(50);
    /// let diff = a.sub(&b);
    /// assert_eq!(diff.to_canonical_u64(), 50);
    /// ```
    pub fn sub(&self, other: &Goldilocks) -> Goldilocks {
        // Field subtraction with modular reduction
        let (diff, borrow) = self.0.overflowing_sub(other.0);
        let (diff, borrow) = diff.overflowing_sub(borrow as u64 * Self::EPSILON);
        let final_diff = diff.wrapping_sub(borrow as u64 * Self::EPSILON);
        Goldilocks(final_diff)
    }

    /// Multiplies two field elements with modular reduction.
    ///
    /// Uses the standard Goldilocks "lazy" reduction technique.  The raw `u64`
    /// stored inside the returned element may be up to `2p − 2` (i.e.,
    /// **non-canonical**).  This is intentional: skipping the final conditional
    /// subtraction saves cycles and the value is still a valid representative
    /// of the field element.
    ///
    /// Before comparing raw `u64` values or serialising, always call
    /// [`to_canonical_u64`](Self::to_canonical_u64).  The `PartialEq`
    /// implementation already does this, so `a == b` is always correct.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_canonical_u64(10);
    /// let b = Goldilocks::from_canonical_u64(5);
    /// let product = a.mul(&b);
    /// assert_eq!(product.to_canonical_u64(), 50);
    /// ```
    pub fn mul(&self, other: &Goldilocks) -> Goldilocks {
        // Field multiplication with optimized modular reduction
        // Algorithm: Compute product as u128, then reduce using Goldilocks prime properties
        let product = (self.0 as u128) * (other.0 as u128);
        let x_hi = (product >> 64) as u64;
        let x_lo = product as u64;

        let x_hi_hi = x_hi >> 32;
        let x_hi_lo = x_hi & Self::EPSILON;

        let (t0, borrow) = x_lo.overflowing_sub(x_hi_hi);
        let t0 = t0.wrapping_sub((borrow as u64) * Self::EPSILON);
        let t1 = x_hi_lo * Self::EPSILON;

        let (sum, over) = t0.overflowing_add(t1);
        let t2 = sum.wrapping_add(over as u64 * Self::EPSILON);
        Goldilocks(t2)
    }

    /// Computes the square of this field element.
    ///
    /// More efficient than `self.mul(self)` as it can use optimized squaring formulas.
    pub fn square(&self) -> Goldilocks {
        self.mul(self)
    }

    /// Doubles this field element (multiplies by 2).
    pub fn double(&self) -> Goldilocks {
        self.add(self)
    }

    /// Computes the additive inverse (negation) of this field element.
    ///
    /// Returns `0` for the zero element; otherwise returns `p - x` where `p` is the modulus.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_canonical_u64(42);
    /// let neg_a = a.neg();
    /// assert!(neg_a.add(&a).is_zero(), "a + (-a) must be zero");
    /// assert_eq!(neg_a.neg().to_canonical_u64(), a.to_canonical_u64(), "-(-a) must equal a");
    /// ```
    pub fn neg(&self) -> Goldilocks {
        let x = self.to_canonical_u64();
        let neg = Self::MODULUS.wrapping_sub(x);
        let mask = 0u64.wrapping_sub((x != 0) as u64);
        Goldilocks(neg & mask)
    }

    /// Computes the multiplicative inverse of this field element.
    ///
    /// Uses Fermat's little theorem: `a^(-1) ≡ a^(p-2) mod p`.
    /// Returns `None` for zero, which has no multiplicative inverse.
    pub fn try_inverse(&self) -> Option<Goldilocks> {
        if self.is_zero() {
            return None;
        }

        // Fermat's little theorem: a^(p-2) ≡ a^(-1) mod p
        // p = 2^64 - 2^32 + 1
        // p - 2 = 2^64 - 2^32 - 1
        let mut result = Goldilocks::one();
        let mut base = *self;
        let mut exp = Self::MODULUS - 2;

        while exp > 0 {
            if exp & 1 == 1 {
                result = result.mul(&base);
            }
            base = base.mul(&base);
            exp >>= 1;
        }

        Some(result)
    }

    /// Computes the multiplicative inverse of this field element.
    ///
    /// Returns `0` for zero to preserve backwards compatibility.
    /// Prefer [`Goldilocks::try_inverse`] in new code when zero inputs should surface as errors.
    pub fn inverse(&self) -> Goldilocks {
        self.try_inverse().unwrap_or_else(Goldilocks::zero)
    }

    /// Creates a field element from a **canonical** u64 value (`val < MODULUS`).
    ///
    /// The reduction is branchless and works for any `u64`, but the name and the
    /// debug assert express the intended contract: the caller promises the input
    /// is already in `[0, MODULUS)`.  In debug builds a value `>= MODULUS` trips
    /// `debug_assert!` to surface accidental misuse early (the assertion is
    /// absent in release builds, so out-of-range values are still reduced
    /// correctly rather than wrapping).
    ///
    /// If your input may legitimately exceed `MODULUS` (e.g. untrusted bytes or
    /// intermediate arithmetic results), use [`Goldilocks::from_noncanonical_u64`]
    /// instead — it performs the same reduction without the assertion.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_canonical_u64(42);
    /// assert_eq!(a.to_canonical_u64(), 42);
    ///
    /// // For values that may exceed MODULUS, use from_noncanonical_u64:
    /// let b = Goldilocks::from_noncanonical_u64(Goldilocks::MODULUS + 1);
    /// assert_eq!(b.to_canonical_u64(), 1);
    /// ```
    pub fn from_canonical_u64(val: u64) -> Goldilocks {
        debug_assert!(
            val < Self::MODULUS,
            "from_canonical_u64: value 0x{val:016x} exceeds MODULUS — did you mean from_noncanonical_u64?"
        );
        // Unconditional branchless reduction keeps the representation canonical
        // in both debug and release builds.
        let (reduced, borrow) = val.overflowing_sub(Self::MODULUS);
        let mask = 0u64.wrapping_sub((!borrow) as u64);
        Goldilocks(val ^ (mask & (val ^ reduced)))
    }

    /// Creates a field element from any u64 value, reducing modulo MODULUS.
    ///
    /// Use this when the input may legitimately exceed MODULUS (e.g. when
    /// deserialising untrusted data or computing intermediate results).
    pub fn from_noncanonical_u64(val: u64) -> Goldilocks {
        let (reduced, borrow) = val.overflowing_sub(Self::MODULUS);
        let mask = 0u64.wrapping_sub((!borrow) as u64);
        Goldilocks(val ^ (mask & (val ^ reduced)))
    }

    /// Creates a field element from an `i64` via a **raw two's-complement cast**.
    ///
    /// This stores `val as u64` (i.e. the two's-complement bit pattern of a
    /// negative `val` becomes a large `u64` close to `2^64`) and lets the field
    /// arithmetic reduce it modulo `MODULUS` lazily.  This is **deliberate**:
    /// it matches the Go reference signer exactly, where
    /// `g.GoldilocksField(int64Value)` performs the same `int64 → uint64` cast.
    /// Keeping the cast byte-identical is what keeps Lighter signatures
    /// compatible across the Go, Python and Rust SDKs.
    ///
    /// # Important
    ///
    /// This is **not** the field element `val mod p`.  For example
    /// `from_i64(-10)` stores `2^64 − 10`, which reduces to `2^32 − 11 mod p`,
    /// **not** `p − 10`.  This is fine for Lighter because every signing field
    /// that flows through `from_i64` (`nonce`, `expired_at`, `account_index`,
    /// `base_amount`, …) is non-negative in valid transactions, and for those
    /// the raw cast equals the canonical value.  If you need the true modular
    /// representative of a possibly-negative integer, use
    /// [`Goldilocks::from_signed_i64`].
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// // Non-negative values behave like from_canonical_u64.
    /// let a = Goldilocks::from_i64(42);
    /// assert_eq!(a.to_canonical_u64(), 42);
    ///
    /// // Negative values use the raw two's-complement cast (Go-compatible),
    /// // NOT the field element -10. Use from_signed_i64 for that.
    /// let b = Goldilocks::from_i64(-10);
    /// assert_ne!(b.to_canonical_u64(), (Goldilocks::MODULUS - 10) as u64);
    /// ```
    pub fn from_i64(val: i64) -> Goldilocks {
        // Raw two's-complement cast — matches Go's GoldilocksField(int64).
        // See the doc comment above for why this is intentional.
        Goldilocks(val as u64)
    }

    /// Creates the field element that is the true modular representative of a
    /// possibly-negative `i64` value, i.e. `val mod MODULUS`.
    ///
    /// Unlike [`Goldilocks::from_i64`] (which performs a raw Go-compatible
    /// cast), this returns `0` for `0`, `val` for positive `val`, and
    /// `MODULUS - |val|` for negative `val`.  Use this when you genuinely need
    /// the field element `val mod p` rather than the raw bit pattern; do **not**
    /// use it for Lighter transaction signing, where the server expects the raw
    /// cast that [`Goldilocks::from_i64`] produces.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_signed_i64(-10);
    /// // -10 mod p == p - 10
    /// assert_eq!(a.to_canonical_u64(), Goldilocks::MODULUS - 10);
    /// // (-(-10)) mod p == 10
    /// let b = Goldilocks::from_signed_i64(-10);
    /// assert_eq!(b.neg().to_canonical_u64(), 10);
    /// ```
    pub fn from_signed_i64(val: i64) -> Goldilocks {
        match val {
            0 => Goldilocks::zero(),
            v if v > 0 => Goldilocks::from_canonical_u64(v as u64),
            v => {
                // v < 0: representative is MODULUS - |v|
                let abs = (v as i128).unsigned_abs(); // |v|, up to 2^63
                                                      // MODULUS - abs, abs <= 2^63 < MODULUS so no underflow
                Goldilocks::from_noncanonical_u64((Self::MODULUS as u128 - abs) as u64)
            }
        }
    }

    /// Computes the square root of this field element using Tonelli-Shanks algorithm.
    ///
    /// Returns `Some(sqrt)` if the square root exists, `None` otherwise.
    ///
    /// For Goldilocks field p = 2^64 - 2^32 + 1, implements full Tonelli-Shanks.
    /// p - 1 = 2^32 * (2^32 - 1) = 2^32 * q where q = 0xFFFFFFFF is odd.
    pub fn sqrt(&self) -> Option<Goldilocks> {
        if self.is_zero() {
            return Some(Goldilocks::zero());
        }

        // Tonelli-Shanks algorithm for Goldilocks field
        // p = 2^64 - 2^32 + 1 = 0xffffffff00000001
        // p - 1 = 2^32 * (2^32 - 1) = 2^e * q
        // where e = 32 and q = 2^32 - 1 = 0xFFFFFFFF (odd)

        const E: usize = 32;
        const Q: u64 = 0xFFFFFFFFu64; // q = 2^32 - 1

        // Step 1: Find a quadratic non-residue z
        // For Goldilocks, z = 11 is a known quadratic non-residue
        let z = Goldilocks::from_canonical_u64(11);

        // Step 2: Initialize
        // c = z^q mod p
        let mut c = z.exp(Q);

        // t = self^q mod p
        let mut t = self.exp(Q);

        // r = self^((q+1)/2) mod p
        let mut r = self.exp(Q.div_ceil(2));

        let mut m = E;

        // Step 3: Main loop
        while t.to_canonical_u64() != 1 {
            // Find smallest i such that t^(2^i) = 1
            let mut i = 0;
            let mut tt = t;

            while i < m && tt.to_canonical_u64() != 1 {
                tt = tt.square();
                i += 1;
            }

            if i == m {
                // No square root exists
                return None;
            }

            // b = c^(2^(m-i-1)) mod p
            let mut b = c;
            for _ in 0..(m - i - 1) {
                b = b.square();
            }

            // Update variables
            // r = r * b mod p
            r = r.mul(&b);

            // c = b^2 mod p
            c = b.square();

            // t = t * c mod p
            t = t.mul(&c);

            // m = i
            m = i;
        }

        // Verify that r^2 == self
        let r_sq = r.square();
        if r_sq.to_canonical_u64() == self.to_canonical_u64() {
            Some(r)
        } else {
            None
        }
    }

    /// Raises this element to the power of 2^n by repeated squaring.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Goldilocks;
    ///
    /// let a = Goldilocks::from_canonical_u64(5);
    /// let result = a.exp_power_of_2(3); // a^(2^3) = a^8
    /// ```
    pub fn exp_power_of_2(&self, n: usize) -> Goldilocks {
        let mut result = *self;
        for _ in 0..n {
            result = result.square();
        }
        result
    }

    /// Checks if two Goldilocks elements are equal.
    pub fn equals(&self, other: &Goldilocks) -> bool {
        self.to_canonical_u64() == other.to_canonical_u64()
    }

    /// Exponentiation: raises this element to a power.
    ///
    /// Uses binary exponentiation (square-and-multiply algorithm).
    pub fn exp(&self, exponent: u64) -> Goldilocks {
        if exponent == 0 {
            return Goldilocks::one();
        }
        if exponent == 1 {
            return *self;
        }

        let mut result = Goldilocks::one();
        let mut base = *self;
        let mut exp = exponent;

        while exp > 0 {
            if exp & 1 == 1 {
                result = result.mul(&base);
            }
            base = base.square();
            exp >>= 1;
        }

        result
    }
}

impl From<u64> for Goldilocks {
    fn from(val: u64) -> Self {
        Goldilocks::from_canonical_u64(val)
    }
}

impl std::fmt::Display for Goldilocks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.to_canonical_u64())
    }
}

impl Goldilocks {
    /// Serialises this element as 8 little-endian bytes.
    ///
    /// The output always uses the *canonical* representation (value reduced mod MODULUS).
    pub fn to_bytes_le(&self) -> [u8; 8] {
        self.to_canonical_u64().to_le_bytes()
    }

    /// Deserialises a Goldilocks element from 8 little-endian bytes.
    ///
    /// Returns `Err` if `bytes` is not exactly 8 bytes long or if the decoded
    /// u64 value is ≥ MODULUS (i.e. not a canonical field element).
    pub fn from_bytes_le(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() != 8 {
            return Err(format!("expected 8 bytes, got {}", bytes.len()));
        }
        let mut arr = [0u8; 8];
        arr.copy_from_slice(bytes);
        let val = u64::from_le_bytes(arr);
        if val >= Self::MODULUS {
            return Err(format!(
                "value 0x{val:016x} is not a canonical Goldilocks element (>= MODULUS)"
            ));
        }
        Ok(Goldilocks(val))
    }

    /// Encodes this element as a 16-character lowercase hex string.
    ///
    /// The hex string always represents canonical (reduced) bytes, little-endian.
    pub fn to_hex(&self) -> String {
        hex::encode(self.to_bytes_le())
    }

    /// Decodes a Goldilocks element from a 16-character hex string.
    ///
    /// Accepts an optional `0x` prefix.  Returns `Err` if the hex is malformed,
    /// the wrong length, or the decoded value ≥ MODULUS.
    pub fn from_hex(s: &str) -> Result<Self, String> {
        let s = s.strip_prefix("0x").unwrap_or(s);
        if s.len() != 16 {
            return Err(format!("expected 16 hex chars, got {}", s.len()));
        }
        let bytes = hex::decode(s).map_err(|e| format!("hex decode: {e}"))?;
        Self::from_bytes_le(&bytes)
    }
}

#[allow(dead_code)]
fn reduce_u128(x: u128) -> u64 {
    let low = x as u64;
    let high = (x >> 64) as u64;

    // Reduce high part
    let reduced_high = high.wrapping_sub(high >> 32);
    let result = low.wrapping_add(reduced_high << 32);

    // Final reduction
    if result >= Goldilocks::MODULUS {
        result - Goldilocks::MODULUS
    } else {
        result
    }
}

/// Fp5 extension field element.
///
/// Represents an element of the quintic extension field GF(p^5) where p is the Goldilocks prime.
/// Each element is represented as a polynomial of degree at most 4 over the base field.
///
/// The extension field uses the irreducible polynomial x^5 = w where w = 3.
///
/// # Example
///
/// ```rust
/// use poseidon_hash::{Fp5Element, Goldilocks};
///
/// let a = Fp5Element::from_uint64_array([1, 2, 3, 4, 5]);
/// let b = Fp5Element::one();
/// let product = a.mul(&b);
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Fp5Element(pub [Goldilocks; 5]);

/// Two Fp5 elements are equal iff all five coefficients are equal as field elements
/// (uses canonical Goldilocks comparison).
impl PartialEq for Fp5Element {
    fn eq(&self, other: &Self) -> bool {
        self.0.iter().zip(other.0.iter()).all(|(a, b)| a == b)
    }
}
impl Eq for Fp5Element {}

impl Zeroize for Fp5Element {
    fn zeroize(&mut self) {
        for limb in &mut self.0 {
            limb.zeroize();
        }
    }
}

impl Fp5Element {
    /// Returns the zero element of the extension field.
    pub fn zero() -> Self {
        Fp5Element([Goldilocks::zero(); 5])
    }

    /// Returns the multiplicative identity (one) of the extension field.
    pub fn one() -> Self {
        let mut result = [Goldilocks::zero(); 5];
        result[0] = Goldilocks::one();
        Fp5Element(result)
    }

    /// Checks if this element is zero.
    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|&x| x.is_zero())
    }

    /// Adds two extension field elements.
    ///
    /// Addition is performed component-wise on the polynomial coefficients.
    pub fn add(&self, other: &Fp5Element) -> Fp5Element {
        let mut result = [Goldilocks::zero(); 5];
        for (i, slot) in result.iter_mut().enumerate() {
            *slot = self.0[i].add(&other.0[i]);
        }
        Fp5Element(result)
    }

    /// Subtracts two extension field elements.
    ///
    /// Subtraction is performed component-wise on the polynomial coefficients.
    pub fn sub(&self, other: &Fp5Element) -> Fp5Element {
        let mut result = [Goldilocks::zero(); 5];
        for (i, slot) in result.iter_mut().enumerate() {
            *slot = self.0[i].sub(&other.0[i]);
        }
        Fp5Element(result)
    }

    /// Multiplies two extension field elements.
    ///
    /// Uses the irreducible polynomial x^5 = w (where w = 3) to reduce the result.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::{Fp5Element, Goldilocks};
    ///
    /// let a = Fp5Element::from_uint64_array([1, 0, 0, 0, 0]);
    /// let b = Fp5Element::from_uint64_array([2, 0, 0, 0, 0]);
    /// let product = a.mul(&b);
    /// ```
    pub fn mul(&self, other: &Fp5Element) -> Fp5Element {
        // Multiplication in quintic extension field
        // Uses irreducible polynomial x^5 = w where w = 3
        const W: Goldilocks = Goldilocks(3);

        // c0 = a0*b0 + w*(a1*b4 + a2*b3 + a3*b2 + a4*b1)
        let a0b0 = self.0[0].mul(&other.0[0]);
        let a1b4 = self.0[1].mul(&other.0[4]);
        let a2b3 = self.0[2].mul(&other.0[3]);
        let a3b2 = self.0[3].mul(&other.0[2]);
        let a4b1 = self.0[4].mul(&other.0[1]);
        let added = a1b4.add(&a2b3).add(&a3b2).add(&a4b1);
        let muld = W.mul(&added);
        let c0 = a0b0.add(&muld);

        // c1 = a0*b1 + a1*b0 + w*(a2*b4 + a3*b3 + a4*b2)
        let a0b1 = self.0[0].mul(&other.0[1]);
        let a1b0 = self.0[1].mul(&other.0[0]);
        let a2b4 = self.0[2].mul(&other.0[4]);
        let a3b3 = self.0[3].mul(&other.0[3]);
        let a4b2 = self.0[4].mul(&other.0[2]);
        let added = a2b4.add(&a3b3).add(&a4b2);
        let muld = W.mul(&added);
        let c1 = a0b1.add(&a1b0).add(&muld);

        // c2 = a0*b2 + a1*b1 + a2*b0 + w*(a3*b4 + a4*b3)
        let a0b2 = self.0[0].mul(&other.0[2]);
        let a1b1 = self.0[1].mul(&other.0[1]);
        let a2b0 = self.0[2].mul(&other.0[0]);
        let a3b4 = self.0[3].mul(&other.0[4]);
        let a4b3 = self.0[4].mul(&other.0[3]);
        let added = a3b4.add(&a4b3);
        let muld = W.mul(&added);
        let c2 = a0b2.add(&a1b1).add(&a2b0).add(&muld);

        // c3 = a0*b3 + a1*b2 + a2*b1 + a3*b0 + w*a4*b4
        let a0b3 = self.0[0].mul(&other.0[3]);
        let a1b2 = self.0[1].mul(&other.0[2]);
        let a2b1 = self.0[2].mul(&other.0[1]);
        let a3b0 = self.0[3].mul(&other.0[0]);
        let a4b4 = self.0[4].mul(&other.0[4]);
        let muld = W.mul(&a4b4);
        let c3 = a0b3.add(&a1b2).add(&a2b1).add(&a3b0).add(&muld);

        // c4 = a0*b4 + a1*b3 + a2*b2 + a3*b1 + a4*b0
        let a0b4 = self.0[0].mul(&other.0[4]);
        let a1b3 = self.0[1].mul(&other.0[3]);
        let a2b2 = self.0[2].mul(&other.0[2]);
        let a3b1 = self.0[3].mul(&other.0[1]);
        let a4b0 = self.0[4].mul(&other.0[0]);
        let c4 = a0b4.add(&a1b3).add(&a2b2).add(&a3b1).add(&a4b0);

        Fp5Element([c0, c1, c2, c3, c4])
    }

    /// Computes the multiplicative inverse of this element.
    ///
    /// Returns `None` for zero, which has no multiplicative inverse.
    pub fn try_inverse(&self) -> Option<Fp5Element> {
        if self.is_zero() {
            return None;
        }

        // Use Frobenius automorphism for efficient inversion.
        let d = self.frobenius();
        let e = d.mul(&d.frobenius());
        let f = e.mul(&e.repeated_frobenius(2));

        // Compute g = a[0]*f[0] + w*(a[1]*f[4] + a[2]*f[3] + a[3]*f[2] + a[4]*f[1])
        let w = Goldilocks(3);
        let a0b0 = self.0[0].mul(&f.0[0]);
        let a1b4 = self.0[1].mul(&f.0[4]);
        let a2b3 = self.0[2].mul(&f.0[3]);
        let a3b2 = self.0[3].mul(&f.0[2]);
        let a4b1 = self.0[4].mul(&f.0[1]);
        let added = a1b4.add(&a2b3).add(&a3b2).add(&a4b1);
        let muld = w.mul(&added);
        let g = a0b0.add(&muld);

        let g_inv = g
            .try_inverse()
            .expect("non-zero Fp5 inverse invariant violated");
        Some(f.scalar_mul(&g_inv))
    }

    /// Computes the multiplicative inverse of this element.
    ///
    /// Returns zero if this element is zero to preserve backwards compatibility.
    /// Prefer [`Fp5Element::try_inverse`] in new code.
    pub fn inverse(&self) -> Fp5Element {
        self.try_inverse().unwrap_or_else(Fp5Element::zero)
    }

    /// Computes the multiplicative inverse, returning zero if the element is zero.
    pub fn inverse_or_zero(&self) -> Fp5Element {
        self.inverse()
    }

    /// Applies the Frobenius automorphism once.
    ///
    /// The Frobenius automorphism raises each coefficient to the p-th power.
    pub fn frobenius(&self) -> Fp5Element {
        self.repeated_frobenius(1)
    }

    /// Applies the Frobenius automorphism `count` times.
    ///
    /// Since we're in GF(p^5), applying it 5 times returns the original element.
    pub fn repeated_frobenius(&self, count: usize) -> Fp5Element {
        if count == 0 {
            return *self;
        }

        let d = 5;
        let count = count % d;

        if count == 0 {
            return *self;
        }

        // FP5_DTH_ROOT = 1041288259238279555
        let dth_root = Goldilocks(1041288259238279555);

        // Compute z0 = dth_root^count
        let mut z0 = dth_root;
        for _ in 1..count {
            z0 = z0.mul(&dth_root);
        }

        // Compute powers of z0: [1, z0, z0^2, z0^3, z0^4]
        let mut z_powers = [Goldilocks::zero(); 5];
        z_powers[0] = Goldilocks::one();
        for i in 1..5 {
            z_powers[i] = z_powers[i - 1].mul(&z0);
        }

        // Multiply each coordinate by corresponding power
        let mut result = [Goldilocks::zero(); 5];
        for i in 0..5 {
            result[i] = self.0[i].mul(&z_powers[i]);
        }

        Fp5Element(result)
    }

    /// Multiplies this element by a scalar (base field element).
    ///
    /// This is more efficient than full extension field multiplication when one operand
    /// is in the base field.
    pub fn scalar_mul(&self, scalar: &Goldilocks) -> Fp5Element {
        Fp5Element([
            self.0[0].mul(scalar),
            self.0[1].mul(scalar),
            self.0[2].mul(scalar),
            self.0[3].mul(scalar),
            self.0[4].mul(scalar),
        ])
    }

    /// Computes the square of this element.
    ///
    /// Optimized implementation that uses fewer operations than general multiplication.
    pub fn square(&self) -> Fp5Element {
        // Optimized squaring for quintic extension field
        const W: Goldilocks = Goldilocks(3);
        let double_w = W.add(&W); // 2*w = 6

        // c0 = a0^2 + 2*w*(a1*a4 + a2*a3)
        let a0s = self.0[0].mul(&self.0[0]);
        let a1a4 = self.0[1].mul(&self.0[4]);
        let a2a3 = self.0[2].mul(&self.0[3]);
        let added = a1a4.add(&a2a3);
        let muld = double_w.mul(&added);
        let c0 = a0s.add(&muld);

        // c1 = 2*a0*a1 + 2*w*a2*a4 + w*a3^2
        let a0_double = self.0[0].add(&self.0[0]);
        let a0_double_a1 = a0_double.mul(&self.0[1]);
        let a2a4_double_w = double_w.mul(&self.0[2].mul(&self.0[4]));
        let a3a3w = W.mul(&self.0[3].mul(&self.0[3]));
        let c1 = a0_double_a1.add(&a2a4_double_w).add(&a3a3w);

        // c2 = 2*a0*a2 + a1^2 + 2*w*a4*a3
        let a0_double_a2 = a0_double.mul(&self.0[2]);
        let a1_square = self.0[1].mul(&self.0[1]);
        let a4a3_double_w = double_w.mul(&self.0[4].mul(&self.0[3]));
        let c2 = a0_double_a2.add(&a1_square).add(&a4a3_double_w);

        // c3 = 2*a0*a3 + 2*a1*a2 + w*a4^2
        let a1_double = self.0[1].add(&self.0[1]);
        let a0_double_a3 = a0_double.mul(&self.0[3]);
        let a1_double_a2 = a1_double.mul(&self.0[2]);
        let a4_square_w = W.mul(&self.0[4].mul(&self.0[4]));
        let c3 = a0_double_a3.add(&a1_double_a2).add(&a4_square_w);

        // c4 = 2*a0*a4 + 2*a1*a3 + a2^2
        let a0_double_a4 = a0_double.mul(&self.0[4]);
        let a1_double_a3 = a1_double.mul(&self.0[3]);
        let a2_square = self.0[2].mul(&self.0[2]);
        let c4 = a0_double_a4.add(&a1_double_a3).add(&a2_square);

        Fp5Element([c0, c1, c2, c3, c4])
    }

    /// Doubles this element (multiplies by 2).
    pub fn double(&self) -> Fp5Element {
        self.add(self)
    }

    /// Creates an Fp5Element from an array of 5 u64 values.
    ///
    /// Each u64 value is interpreted as a Goldilocks field element.
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Fp5Element;
    ///
    /// let elem = Fp5Element::from_uint64_array([1, 2, 3, 4, 5]);
    /// ```
    pub fn from_uint64_array(arr: [u64; 5]) -> Fp5Element {
        let mut result = [Goldilocks::zero(); 5];
        for i in 0..5 {
            result[i] = Goldilocks::from_noncanonical_u64(arr[i]);
        }
        Fp5Element(result)
    }

    /// Converts this element to a 40-byte little-endian representation.
    ///
    /// Each of the 5 Goldilocks field elements contributes 8 bytes (little-endian).
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Fp5Element;
    ///
    /// let elem = Fp5Element::one();
    /// let bytes = elem.to_bytes_le();
    /// assert_eq!(bytes.len(), 40);
    /// ```
    pub fn to_bytes_le(&self) -> [u8; 40] {
        let mut result = [0u8; 40];
        for i in 0..5 {
            result[i * 8..(i + 1) * 8].copy_from_slice(&self.0[i].to_bytes_le());
        }
        result
    }

    /// Creates an Fp5Element from a 40-byte little-endian representation.
    ///
    /// Each of the 5 Goldilocks field elements is read as 8 bytes (little-endian).
    ///
    /// # Example
    ///
    /// ```rust
    /// use poseidon_hash::Fp5Element;
    ///
    /// let bytes = [0u8; 40];
    /// let elem = Fp5Element::from_bytes_le(&bytes);
    /// ```
    pub fn from_bytes_le(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() != 40 {
            return Err(format!(
                "Invalid length: expected 40 bytes, got {}",
                bytes.len()
            ));
        }

        let mut result = [Goldilocks::zero(); 5];
        for i in 0..5 {
            let mut limb_bytes = [0u8; 8];
            limb_bytes.copy_from_slice(&bytes[i * 8..(i + 1) * 8]);
            result[i] = Goldilocks::from_bytes_le(&limb_bytes)?;
        }
        Ok(Fp5Element(result))
    }

    /// Computes the additive inverse (negation) of this element.
    pub fn neg(&self) -> Fp5Element {
        Fp5Element::zero().sub(self)
    }

    /// Raises this element to the power of 2^n by repeated squaring.
    ///
    /// Equivalent to Go's ExpPowerOf2 function.
    pub fn exp_power_of_2(&self, n: usize) -> Fp5Element {
        let mut result = *self;
        for _ in 0..n {
            result = result.square();
        }
        result
    }

    /// Computes the sign function Sgn0(x) for this element.
    ///
    /// Returns true if the sign bit (LSB of the first non-zero limb) is 0.
    /// Equivalent to Go's Sgn0 function.
    pub fn sgn0(&self) -> bool {
        let mut sign = false;
        let mut zero = true;

        for limb in &self.0 {
            let sign_i = (limb.0 & 1) == 0;
            let zero_i = limb.is_zero();
            sign = sign || (zero && sign_i);
            zero = zero && zero_i;
        }

        sign
    }

    /// Computes the square root of this element.
    ///
    /// Returns `Some(sqrt)` if the square root exists, `None` otherwise.
    /// Equivalent to Go's Sqrt function.
    pub fn sqrt(&self) -> Option<Fp5Element> {
        if self.is_zero() {
            return Some(Fp5Element::zero());
        }

        // Step 1: v = x^(2^31)
        let v = self.exp_power_of_2(31);

        // Step 2: d = x * v^(2^32) * v^(-1)
        let v_32 = v.exp_power_of_2(32);
        let v_inv = v.try_inverse()?;
        let d = self.mul(&v_32).mul(&v_inv);

        // Step 3: e = Frobenius(d * RepeatedFrobenius(d, 2))
        let d_repeated = d.repeated_frobenius(2);
        let d_mul = d.mul(&d_repeated);
        let e = d_mul.frobenius();

        // Step 4: f = e^2
        let f = e.square();

        // Step 5: Compute g = x[0]*f[0] + 3*(x[1]*f[4] + x[2]*f[3] + x[3]*f[2] + x[4]*f[1])
        let w = Goldilocks(3);
        let x0f0 = self.0[0].mul(&f.0[0]);
        let x1f4 = self.0[1].mul(&f.0[4]);
        let x2f3 = self.0[2].mul(&f.0[3]);
        let x3f2 = self.0[3].mul(&f.0[2]);
        let x4f1 = self.0[4].mul(&f.0[1]);
        let added = x1f4.add(&x2f3).add(&x3f2).add(&x4f1);
        let muld = w.mul(&added);
        let g_goldi = x0f0.add(&muld);

        // Step 6: Compute sqrt of g in base field
        let s = g_goldi.sqrt()?;

        // Step 7: Convert s to Fp5 and multiply by e^(-1)
        let e_inv = e.try_inverse()?;
        let s_fp5 = Fp5Element::from_uint64_array([s.0, 0, 0, 0, 0]);

        Some(s_fp5.mul(&e_inv))
    }

    /// Computes the canonical square root of this element.
    ///
    /// Returns `(canonical_sqrt, success)` where success indicates if the square root exists.
    /// The canonical square root is chosen such that Sgn0(sqrt) == false.
    /// Equivalent to Go's CanonicalSqrt function.
    pub fn canonical_sqrt(&self) -> (Fp5Element, bool) {
        match self.sqrt() {
            Some(sqrt_x) => {
                // If Sgn0(sqrt_x) is true, return -sqrt_x, else return sqrt_x
                if sqrt_x.sgn0() {
                    (sqrt_x.neg(), true)
                } else {
                    (sqrt_x, true)
                }
            }
            None => (Fp5Element::zero(), false),
        }
    }

    /// Computes the Legendre symbol of this element.
    ///
    /// Returns a Goldilocks element:
    /// - 0 if x is zero
    /// - 1 if x is a quadratic residue (square)
    /// - -1 (p-1) if x is a quadratic non-residue
    ///
    /// Equivalent to Go's Legendre function.
    pub fn legendre(&self) -> Goldilocks {
        if self.is_zero() {
            return Goldilocks::zero();
        }

        // Step 1: Compute Frobenius automorphisms
        let frob1 = self.frobenius();
        let frob2 = frob1.frobenius();

        // Step 2: Compute products
        let frob1_times_frob2 = frob1.mul(&frob2);
        let frob2_frob1_times_frob2 = frob1_times_frob2.repeated_frobenius(2);

        // Step 3: Compute xrExt = x * frob1_times_frob2 * frob2_frob1_times_frob2
        let xr_ext = self.mul(&frob1_times_frob2).mul(&frob2_frob1_times_frob2);

        // Step 4: Extract base field element (first coordinate)
        let xr = xr_ext.0[0];

        // Step 5: Compute xr^31, then xr^63
        let xr_31 = xr.exp(1u64 << 31);
        let xr_31_inv = xr_31
            .try_inverse()
            .expect("non-zero Legendre intermediate must be invertible");
        let xr_63 = xr_31.exp(1u64 << 32);

        // Step 6: Return xr_63 * xr_31^(-1)
        xr_63.mul(&xr_31_inv)
    }

    /// Checks if two Fp5Element values are equal.
    pub fn equals(&self, other: &Fp5Element) -> bool {
        self.0.iter().zip(other.0.iter()).all(|(a, b)| a.equals(b))
    }
}

// Poseidon2 hash implementation constants
const WIDTH: usize = 12;
const RATE: usize = 8;
const ROUNDS_F_HALF: usize = 4;
const ROUNDS_P: usize = 22;

// External round constants (8 rounds × 12 elements).
// Source: poseidon_crypto/hash/poseidon2_goldilocks/config.go (elliottech/poseidon_crypto)
const EXTERNAL_CONSTANTS: [[u64; WIDTH]; 8] = [
    [
        15492826721047263190,
        11728330187201910315,
        8836021247773420868,
        16777404051263952451,
        5510875212538051896,
        6173089941271892285,
        2927757366422211339,
        10340958981325008808,
        8541987352684552425,
        9739599543776434497,
        15073950188101532019,
        12084856431752384512,
    ],
    [
        4584713381960671270,
        8807052963476652830,
        54136601502601741,
        4872702333905478703,
        5551030319979516287,
        12889366755535460989,
        16329242193178844328,
        412018088475211848,
        10505784623379650541,
        9758812378619434837,
        7421979329386275117,
        375240370024755551,
    ],
    [
        3331431125640721931,
        15684937309956309981,
        578521833432107983,
        14379242000670861838,
        17922409828154900976,
        8153494278429192257,
        15904673920630731971,
        11217863998460634216,
        3301540195510742136,
        9937973023749922003,
        3059102938155026419,
        1895288289490976132,
    ],
    [
        5580912693628927540,
        10064804080494788323,
        9582481583369602410,
        10186259561546797986,
        247426333829703916,
        13193193905461376067,
        6386232593701758044,
        17954717245501896472,
        1531720443376282699,
        2455761864255501970,
        11234429217864304495,
        4746959618548874102,
    ],
    [
        13571697342473846203,
        17477857865056504753,
        15963032953523553760,
        16033593225279635898,
        14252634232868282405,
        8219748254835277737,
        7459165569491914711,
        15855939513193752003,
        16788866461340278896,
        7102224659693946577,
        3024718005636976471,
        13695468978618890430,
    ],
    [
        8214202050877825436,
        2670727992739346204,
        16259532062589659211,
        11869922396257088411,
        3179482916972760137,
        13525476046633427808,
        3217337278042947412,
        14494689598654046340,
        15837379330312175383,
        8029037639801151344,
        2153456285263517937,
        8301106462311849241,
    ],
    [
        13294194396455217955,
        17394768489610594315,
        12847609130464867455,
        14015739446356528640,
        5879251655839607853,
        9747000124977436185,
        8950393546890284269,
        10765765936405694368,
        14695323910334139959,
        16366254691123000864,
        15292774414889043182,
        10910394433429313384,
    ],
    [
        17253424460214596184,
        3442854447664030446,
        3005570425335613727,
        10859158614900201063,
        9763230642109343539,
        6647722546511515039,
        909012944955815706,
        18101204076790399111,
        11588128829349125809,
        15863878496612806566,
        5201119062417750399,
        176665553780565743,
    ],
];

// Internal round constants (22 partial rounds).
// Source: poseidon_crypto/hash/poseidon2_goldilocks/config.go (elliottech/poseidon_crypto)
const INTERNAL_CONSTANTS: [u64; ROUNDS_P] = [
    11921381764981422944,
    10318423381711320787,
    8291411502347000766,
    229948027109387563,
    9152521390190983261,
    7129306032690285515,
    15395989607365232011,
    8641397269074305925,
    17256848792241043600,
    6046475228902245682,
    12041608676381094092,
    12785542378683951657,
    14546032085337914034,
    3304199118235116851,
    16499627707072547655,
    10386478025625759321,
    13475579315436919170,
    16042710511297532028,
    1411266850385657080,
    9024840976168649958,
    14047056970978379368,
    838728605080212101,
];

// Matrix diagonal constants for Poseidon2.
// Source: Plonky3 — https://github.com/Plonky3/Plonky3/blob/eeb4e37b/goldilocks/src/poseidon2.rs#L28
const MATRIX_DIAG_12_U64: [u64; WIDTH] = [
    0xc3b6c08e23ba9300,
    0xd84b5de94a324fb6,
    0x0d0c371c5b35b84f,
    0x7964f570e7188037,
    0x5daf18bbd996604b,
    0x6743bc47b9595257,
    0x5528b9362c59bb70,
    0xac45e25b7127b68b,
    0xa2077d7dfbb606b5,
    0xf3faac6faee378ae,
    0x0c6388b51545e883,
    0xd27dbb6944917b60,
];

/// Hashes a slice of Goldilocks field elements to a single Fp5Element.
///
/// This is the main Poseidon2 hash function. It takes an arbitrary number of
/// Goldilocks field elements and produces a 40-byte hash (Fp5Element).
///
/// # Example
///
/// ```rust
/// use poseidon_hash::{Goldilocks, hash_to_quintic_extension};
///
/// let elements = vec![
///     Goldilocks::from_canonical_u64(1),
///     Goldilocks::from_canonical_u64(2),
///     Goldilocks::from_canonical_u64(3),
/// ];
/// let hash = hash_to_quintic_extension(&elements);
/// ```
pub fn hash_to_quintic_extension(input: &[Goldilocks]) -> Fp5Element {
    hash_n_to_m_no_pad(input, 5)
}

fn hash_n_to_m_no_pad(input: &[Goldilocks], num_outputs: usize) -> Fp5Element {
    let mut perm = [Goldilocks::zero(); WIDTH];

    // Process input in chunks of RATE
    for chunk in input.chunks(RATE) {
        for (j, &val) in chunk.iter().enumerate() {
            perm[j] = val;
        }
        permute(&mut perm);
    }

    // Extract outputs (num_outputs is always 5 for our use case)
    let mut output_idx = 0;
    let mut outputs = [Goldilocks::zero(); 5];
    loop {
        for value in perm.iter().take(RATE) {
            if output_idx < num_outputs {
                outputs[output_idx] = *value;
                output_idx += 1;
            }
            if output_idx == num_outputs {
                return Fp5Element(outputs);
            }
        }
        permute(&mut perm);
    }
}

/// Hash output type: 4 Goldilocks elements (32 bytes)
/// Equivalent to Go's HashOut type
pub type HashOut = [Goldilocks; 4];

/// Serialises a `HashOut` to 32 little-endian bytes.
///
/// Each of the 4 Goldilocks elements contributes 8 bytes in canonical (reduced) form.
///
/// # Example
///
/// ```rust
/// use poseidon_hash::{Goldilocks, hash_no_pad, hash_out_to_bytes_le};
///
/// let h = hash_no_pad(&[Goldilocks::from_canonical_u64(1)]);
/// let bytes = hash_out_to_bytes_le(h);
/// assert_eq!(bytes.len(), 32);
/// ```
pub fn hash_out_to_bytes_le(h: HashOut) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, elem) in h.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&elem.to_bytes_le());
    }
    out
}

/// Deserialises a `HashOut` from 32 little-endian bytes.
///
/// Returns `Err` if `bytes` is not exactly 32 bytes or if any 8-byte chunk
/// encodes a non-canonical Goldilocks element (value >= MODULUS).
///
/// # Example
///
/// ```rust
/// use poseidon_hash::{Goldilocks, hash_no_pad, hash_out_to_bytes_le, hash_out_from_bytes_le};
///
/// let original = hash_no_pad(&[Goldilocks::from_canonical_u64(42)]);
/// let bytes = hash_out_to_bytes_le(original);
/// let restored = hash_out_from_bytes_le(&bytes).unwrap();
/// assert_eq!(original, restored);
/// ```
pub fn hash_out_from_bytes_le(bytes: &[u8]) -> Result<HashOut, String> {
    if bytes.len() != 32 {
        return Err(format!("expected 32 bytes, got {}", bytes.len()));
    }
    let mut out = [Goldilocks::zero(); 4];
    for i in 0..4 {
        out[i] = Goldilocks::from_bytes_le(&bytes[i * 8..(i + 1) * 8])?;
    }
    Ok(out)
}

/// Hashes a slice of Goldilocks field elements, producing exactly 4 output elements.
/// Equivalent to Go's HashNoPad function.
///
/// # Arguments
/// * `input` - Slice of Goldilocks field elements to hash
///
/// # Returns
/// Array of 4 Goldilocks elements (HashOut)
///
/// # Example
/// ```
/// use poseidon_hash::{Goldilocks, hash_no_pad};
///
/// let elements = vec![
///     Goldilocks::from_canonical_u64(1),
///     Goldilocks::from_canonical_u64(2),
///     // ... more elements
/// ];
/// let hash = hash_no_pad(&elements);
/// assert_eq!(hash.len(), 4);
/// ```
pub fn hash_no_pad(input: &[Goldilocks]) -> HashOut {
    hash_n_to_hash_no_pad(input)
}

/// Internal function to hash to exactly 4 elements
fn hash_n_to_hash_no_pad(input: &[Goldilocks]) -> HashOut {
    let mut perm = [Goldilocks::zero(); WIDTH];

    // Process input in chunks of RATE
    for chunk in input.chunks(RATE) {
        for (j, &val) in chunk.iter().enumerate() {
            perm[j] = val;
        }
        permute(&mut perm);
    }

    // Extract exactly 4 outputs
    let mut outputs = [Goldilocks::zero(); 4];
    let mut output_idx = 0;
    loop {
        for value in perm.iter().take(RATE) {
            if output_idx < 4 {
                outputs[output_idx] = *value;
                output_idx += 1;
            }
            if output_idx == 4 {
                return outputs;
            }
        }
        permute(&mut perm);
    }
}

/// Combines multiple hash outputs into a single hash output.
/// Equivalent to Go's HashNToOne function.
///
/// # Arguments
/// * `hashes` - Slice of HashOut values to combine
///
/// # Returns
/// Single HashOut combining all inputs
///
/// # Example
/// ```
/// use poseidon_hash::{Goldilocks, hash_no_pad, hash_n_to_one};
///
/// let hash1 = hash_no_pad(&[Goldilocks::from_canonical_u64(1)]);
/// let hash2 = hash_no_pad(&[Goldilocks::from_canonical_u64(2)]);
/// let combined = hash_n_to_one(&[hash1, hash2]);
/// ```
pub fn hash_n_to_one(hashes: &[HashOut]) -> HashOut {
    if hashes.is_empty() {
        return [Goldilocks::zero(); 4];
    }
    if hashes.len() == 1 {
        return hashes[0];
    }

    // Combine hashes pairwise using HashTwoToOne
    let mut result = hash_two_to_one(hashes[0], hashes[1]);
    for hash in hashes.iter().skip(2) {
        result = hash_two_to_one(result, *hash);
    }
    result
}

/// Combines two hash outputs into one.
/// Equivalent to Go's HashTwoToOne function.
fn hash_two_to_one(input1: HashOut, input2: HashOut) -> HashOut {
    // Combine 8 elements (4 from each hash) into 4 elements
    let combined = [
        input1[0], input1[1], input1[2], input1[3], input2[0], input2[1], input2[2], input2[3],
    ];
    hash_n_to_hash_no_pad(&combined)
}

/// Returns an empty hash output (all zeros).
/// Equivalent to Go's EmptyHashOut function.
pub fn empty_hash_out() -> HashOut {
    [Goldilocks::zero(); 4]
}

/// Applies the Poseidon2 permutation to a 12-element state array.
///
/// This is the core permutation function used by the hash. It applies:
/// - External linear layer
/// - Full rounds (first half)
/// - Partial rounds
/// - Full rounds (second half)
pub fn permute(input: &mut [Goldilocks; WIDTH]) {
    external_linear_layer(input);
    full_rounds(input, 0);
    partial_rounds(input);
    full_rounds(input, ROUNDS_F_HALF);
}

fn full_rounds(state: &mut [Goldilocks; WIDTH], start: usize) {
    for r in start..start + ROUNDS_F_HALF {
        add_rc(state, r);
        sbox(state);
        external_linear_layer(state);
    }
}

fn partial_rounds(state: &mut [Goldilocks; WIDTH]) {
    for r in 0..ROUNDS_P {
        add_rci(state, r);
        sbox_p(0, state);
        internal_linear_layer(state);
    }
}

fn external_linear_layer(s: &mut [Goldilocks; WIDTH]) {
    // Process in 4-element windows for efficiency
    for i in 0..3 {
        // 3 windows of 4 elements each
        let t0 = s[4 * i].add(&s[4 * i + 1]); // s0+s1
        let t1 = s[4 * i + 2].add(&s[4 * i + 3]); // s2+s3
        let t2 = t0.add(&t1); // t0+t1 = s0+s1+s2+s3
        let t3 = t2.add(&s[4 * i + 1]); // t2+s1 = s0+2s1+s2+s3
        let t4 = t2.add(&s[4 * i + 3]); // t2+s3 = s0+s1+s2+2s3
        let t5 = s[4 * i].double(); // 2s0
        let t6 = s[4 * i + 2].double(); // 2s2

        s[4 * i] = t3.add(&t0);
        s[4 * i + 1] = t6.add(&t3);
        s[4 * i + 2] = t1.add(&t4);
        s[4 * i + 3] = t5.add(&t4);
    }

    // Add sums to each element
    // Unroll loops for better performance (WIDTH is constant 12, so we have 3 groups of 4)
    let sum0 = s[0].add(&s[4]).add(&s[8]);
    let sum1 = s[1].add(&s[5]).add(&s[9]);
    let sum2 = s[2].add(&s[6]).add(&s[10]);
    let sum3 = s[3].add(&s[7]).add(&s[11]);

    for (i, slot) in s.iter_mut().enumerate().take(WIDTH) {
        *slot = slot.add(match i % 4 {
            0 => &sum0,
            1 => &sum1,
            2 => &sum2,
            3 => &sum3,
            _ => unreachable!(),
        });
    }
}

fn internal_linear_layer(state: &mut [Goldilocks; WIDTH]) {
    let mut sum = state[0];
    for value in state.iter().take(WIDTH).skip(1) {
        sum = sum.add(value);
    }
    for i in 0..WIDTH {
        state[i] = state[i].mul(&Goldilocks(MATRIX_DIAG_12_U64[i])).add(&sum);
    }
}

fn add_rc(state: &mut [Goldilocks; WIDTH], external_round: usize) {
    for i in 0..WIDTH {
        state[i] = state[i].add(&Goldilocks(EXTERNAL_CONSTANTS[external_round][i]));
    }
}

fn add_rci(state: &mut [Goldilocks; WIDTH], round: usize) {
    state[0] = state[0].add(&Goldilocks(INTERNAL_CONSTANTS[round]));
}

fn sbox(state: &mut [Goldilocks; WIDTH]) {
    for i in 0..WIDTH {
        sbox_p(i, state);
    }
}

fn sbox_p(index: usize, state: &mut [Goldilocks; WIDTH]) {
    // Poseidon2 S-box: x^7
    // Computed as: x^7 = (x^2 * x)^2 * x
    let tmp = state[index];
    let tmp_square = tmp.square();
    let tmp_sixth = tmp_square.mul(&tmp).square();
    state[index] = tmp_sixth.mul(&tmp);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod poseidon2_tests;

pub mod merkle;
