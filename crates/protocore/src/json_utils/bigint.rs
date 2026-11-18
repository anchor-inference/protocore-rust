// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python's `int`: any size.
//!
//! JSON numbers and Python literals carry integers past `i64`, and Python
//! keeps them exact. [`Int`] is `i64` when the value fits and a sign with a
//! magnitude otherwise; only what the parsers need is here: reading decimal
//! and power-of-two digits, writing decimal, negation, and comparison with
//! a float.

use std::fmt;

/// Digits of one limb step when reading or writing decimal.
const DECIMAL_CHUNK_DIGITS: usize = 9;
/// `10 ** DECIMAL_CHUNK_DIGITS`.
const DECIMAL_CHUNK: u32 = 1_000_000_000;
/// Bits in a limb.
const LIMB_BITS: u32 = 32;

/// An integer of any size, normalised: [`Int::Small`] whenever the value
/// fits `i64`.
#[derive(Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Int {
    /// A value that fits `i64`.
    Small(i64),
    /// A value that does not.
    Big(BigInt),
}

/// A sign and a magnitude in base 2**32, least significant limb first, with
/// no trailing zero limb. Only ever outside the `i64` range.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    negative: bool,
    magnitude: Vec<u32>,
}

fn trim(limbs: &mut Vec<u32>) {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
}

fn mul_add(limbs: &mut Vec<u32>, factor: u32, addend: u32) {
    let mut carry = u64::from(addend);
    for limb in limbs.iter_mut() {
        let product = u64::from(*limb) * u64::from(factor) + carry;
        // The low half is the limb, the high half carries.
        #[allow(clippy::cast_possible_truncation)]
        {
            *limb = product as u32;
        }
        carry = product >> LIMB_BITS;
    }
    if carry != 0 {
        #[allow(clippy::cast_possible_truncation)]
        limbs.push(carry as u32);
    }
}

/// Divide in place; return the remainder.
fn div_rem(limbs: &mut [u32], divisor: u32) -> u32 {
    let mut remainder = 0u64;
    for limb in limbs.iter_mut().rev() {
        let current = (remainder << LIMB_BITS) | u64::from(*limb);
        #[allow(clippy::cast_possible_truncation)]
        {
            *limb = (current / u64::from(divisor)) as u32;
        }
        remainder = current % u64::from(divisor);
    }
    #[allow(clippy::cast_possible_truncation)]
    {
        remainder as u32
    }
}

fn magnitude_of(value: u128) -> Vec<u32> {
    let mut limbs = Vec::new();
    let mut rest = value;
    while rest != 0 {
        #[allow(clippy::cast_possible_truncation)]
        limbs.push(rest as u32);
        rest >>= LIMB_BITS;
    }
    limbs
}

impl Int {
    fn from_parts(negative: bool, mut magnitude: Vec<u32>) -> Self {
        trim(&mut magnitude);
        if magnitude.len() <= 2 {
            let mut value = 0u64;
            for limb in magnitude.iter().rev() {
                value = (value << LIMB_BITS) | u64::from(*limb);
            }
            if negative {
                if value <= i64::MAX.unsigned_abs() + 1 {
                    return Self::Small(0i64.wrapping_sub_unsigned(value));
                }
            } else if let Ok(small) = i64::try_from(value) {
                return Self::Small(small);
            }
        }
        Self::Big(BigInt {
            negative,
            magnitude,
        })
    }

    /// The integer of decimal `digits` (ASCII `0`-`9` only).
    pub fn from_decimal(digits: &[u8], negative: bool) -> Self {
        let mut limbs: Vec<u32> = Vec::new();
        let head = digits.len() % DECIMAL_CHUNK_DIGITS;
        let mut chunks: Vec<&[u8]> = Vec::new();
        if head != 0 {
            chunks.push(&digits[..head]);
        }
        chunks.extend(digits[head..].chunks(DECIMAL_CHUNK_DIGITS));
        for chunk in chunks {
            let mut value = 0u32;
            let mut scale = 1u32;
            for digit in chunk {
                value = value * 10 + u32::from(digit - b'0');
                scale *= 10;
            }
            mul_add(&mut limbs, scale, value);
        }
        Self::from_parts(negative, limbs)
    }

    /// The integer of `digits` in base `radix` (2, 8 or 16), each digit
    /// already its value.
    pub fn from_radix(digits: &[u8], radix: u32, negative: bool) -> Self {
        let mut limbs: Vec<u32> = Vec::new();
        for digit in digits {
            mul_add(&mut limbs, radix, u32::from(*digit));
        }
        Self::from_parts(negative, limbs)
    }

    /// The integral value of a finite, integral float, exactly.
    pub fn from_integral_f64(value: f64) -> Option<Self> {
        if !value.is_finite() || value.fract() != 0.0 {
            return None;
        }
        let negative = value.is_sign_negative() && value != 0.0;
        let magnitude = value.abs();
        if magnitude < 2f64.powi(63) {
            // Exact: integral and below 2**63.
            #[allow(clippy::cast_possible_truncation)]
            let small = magnitude as i64;
            return Some(Self::Small(if negative { -small } else { small }));
        }
        let bits = magnitude.to_bits();
        let exponent = i32::try_from((bits >> 52) & 0x7FF).unwrap_or(0) - 1075;
        let significand = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
        // magnitude >= 2**63 so the exponent is positive here.
        let shift = u32::try_from(exponent).unwrap_or(0);
        let mut limbs = magnitude_of(u128::from(significand));
        let whole = shift / LIMB_BITS;
        let part = shift % LIMB_BITS;
        if part != 0 {
            mul_add(&mut limbs, 1u32 << part, 0);
        }
        let mut shifted = vec![0u32; whole as usize];
        shifted.extend(limbs);
        Some(Self::from_parts(negative, shifted))
    }

    /// Whether the value is below zero.
    pub fn is_negative(&self) -> bool {
        match self {
            Self::Small(value) => *value < 0,
            Self::Big(big) => big.negative,
        }
    }

    /// Whether the value is zero.
    pub fn is_zero(&self) -> bool {
        matches!(self, Self::Small(0))
    }

    /// The value as `i64`, when it fits.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Small(value) => Some(*value),
            Self::Big(_) => None,
        }
    }

    /// `-self`.
    #[must_use]
    pub fn negated(&self) -> Self {
        match self {
            Self::Small(value) => match value.checked_neg() {
                Some(negated) => Self::Small(negated),
                None => Self::from_parts(false, magnitude_of(u128::from(value.unsigned_abs()))),
            },
            Self::Big(big) => Self::from_parts(!big.negative, big.magnitude.clone()),
        }
    }

    /// The magnitude as little-endian bytes (empty for zero).
    pub fn magnitude_le_bytes(&self) -> Vec<u8> {
        let limbs = match self {
            Self::Small(value) => magnitude_of(u128::from(value.unsigned_abs())),
            Self::Big(big) => big.magnitude.clone(),
        };
        let mut bytes: Vec<u8> = limbs.iter().flat_map(|limb| limb.to_le_bytes()).collect();
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        bytes
    }

    /// Decimal digits of the magnitude (no sign).
    pub fn decimal_digits(&self) -> String {
        match self {
            Self::Small(value) => value.unsigned_abs().to_string(),
            Self::Big(big) => {
                let mut limbs = big.magnitude.clone();
                let mut chunks: Vec<u32> = Vec::new();
                while !limbs.is_empty() {
                    chunks.push(div_rem(&mut limbs, DECIMAL_CHUNK));
                    trim(&mut limbs);
                }
                let mut out = String::new();
                for (index, chunk) in chunks.iter().rev().enumerate() {
                    if index == 0 {
                        out.push_str(&chunk.to_string());
                    } else {
                        out.push_str(&format!("{chunk:0width$}", width = DECIMAL_CHUNK_DIGITS));
                    }
                }
                out
            }
        }
    }

    /// The nearest float (`float(n)`), `None` past the float range, as
    /// Python's `OverflowError`.
    pub fn to_f64(&self) -> Option<f64> {
        match self {
            // i64 to f64 rounds to nearest, as Python does.
            #[allow(clippy::cast_precision_loss)]
            Self::Small(value) => Some(*value as f64),
            Self::Big(_) => {
                let text = format!(
                    "{}{}",
                    if self.is_negative() { "-" } else { "" },
                    self.decimal_digits()
                );
                text.parse::<f64>().ok().filter(|value| value.is_finite())
            }
        }
    }

    /// `self == value` as Python compares an `int` with a `float`: exactly.
    pub fn equals_f64(&self, value: f64) -> bool {
        Self::from_integral_f64(value).is_some_and(|int| &int == self)
    }
}

impl fmt::Display for Int {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_negative() {
            f.write_str("-")?;
        }
        f.write_str(&self.decimal_digits())
    }
}

impl fmt::Debug for Int {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl From<i64> for Int {
    fn from(value: i64) -> Self {
        Self::Small(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_round_trips_past_i64() {
        let digits = "123456789012345678901234567890123456789";
        let int = Int::from_decimal(digits.as_bytes(), true);
        assert!(matches!(int, Int::Big(_)));
        assert_eq!(int.to_string(), format!("-{digits}"));
        assert_eq!(int.negated().to_string(), digits);
    }

    #[test]
    fn the_i64_edges_stay_small() {
        let min = Int::from_decimal(b"9223372036854775808", true);
        assert_eq!(min, Int::Small(i64::MIN));
        let past = Int::from_decimal(b"9223372036854775808", false);
        assert!(matches!(past, Int::Big(_)));
        assert_eq!(Int::Small(i64::MIN).negated(), past);
        assert_eq!(Int::from_decimal(b"000", true), Int::Small(0));
    }

    #[test]
    fn radix_digits_are_read() {
        let digits: Vec<u8> = "ffffffffffffffffffff"
            .bytes()
            .map(|b| u8::try_from(char::from(b).to_digit(16).unwrap_or(0)).unwrap_or(0))
            .collect();
        let int = Int::from_radix(&digits, 16, false);
        assert_eq!(int.to_string(), "1208925819614629174706175");
    }

    #[test]
    fn floats_compare_exactly() {
        assert!(Int::from_decimal(b"100000000000000000000", false).equals_f64(1e20));
        assert!(!Int::from_decimal(b"100000000000000000001", false).equals_f64(1e20));
        assert!(Int::Small(-3).equals_f64(-3.0));
        assert!(Int::Small(0).equals_f64(-0.0));
        assert!(!Int::Small(1).equals_f64(f64::NAN));
        assert_eq!(
            Int::from_integral_f64((1u128 << 70) as f64).map(|int| int.to_string()),
            Some("1180591620717411303424".to_string())
        );
    }
}
