//! BigInt semantics as psychoscript 0.3.0 gives them (opencode 2.4.3): the size limit, the operators on two BigInts,
//! StringToBigInt, the exact conversions to and comparisons with numbers, `asIntN`/`asUintN`, and the text forms.
//! Port of the BigInt parts of `runtime/operations.ts`, `runtime/limits.ts` and `stdlib/number.ts`.

use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};
use num_traits::{One, Signed, ToPrimitive, Zero};

use crate::interp::errors::{range_error, JsResult, Thrown};
use crate::number::trim_units;

/// Most bits a BigInt may have. Past about a million bits, one multiplication, division or decimal conversion can
/// take tens of milliseconds.
pub const MAX_BITS: u64 = 1 << 20;

/// Decimal digits past this many always exceed [`MAX_BITS`] (barring leading zeros): `ceil(2^20 * log10(2)) + 1`.
fn max_decimal_digits() -> usize {
    ((MAX_BITS as f64) * 2f64.log10()).ceil() as usize + 1
}

pub fn size_exceeded() -> Thrown {
    range_error("Maximum BigInt size exceeded")
}

/// Whether `value` is strictly between -2^MAX_BITS and 2^MAX_BITS.
pub fn fits(value: &BigInt) -> bool {
    value.bits() <= MAX_BITS
}

pub fn check(value: BigInt) -> JsResult<BigInt> {
    if fits(&value) { Ok(value) } else { Err(size_exceeded()) }
}

/// The binary operators a BigInt takes. `>>>` is refused by the caller.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

/// BigInt arithmetic on two BigInts. Results stay under [`MAX_BITS`], so no single operator runs for long: `**` and
/// `<<` are checked before they compute, the rest after.
pub fn apply(op: Op, lhs: &BigInt, rhs: &BigInt) -> JsResult<BigInt> {
    match op {
        Op::Add => check(lhs + rhs),
        Op::Sub => check(lhs - rhs),
        Op::Mul => {
            // The product has at least bits(a) + bits(b) - 1 bits.
            if !lhs.is_zero() && !rhs.is_zero() && lhs.bits() + rhs.bits() - 1 > MAX_BITS {
                return Err(size_exceeded());
            }
            check(lhs * rhs)
        }
        Op::Div => {
            if rhs.is_zero() {
                return Err(range_error("Division by zero"));
            }
            Ok(lhs / rhs)
        }
        Op::Mod => {
            if rhs.is_zero() {
                return Err(range_error("Division by zero"));
            }
            Ok(lhs % rhs)
        }
        Op::Exp => pow(lhs, rhs),
        Op::BitAnd => Ok(lhs & rhs),
        Op::BitOr => Ok(lhs | rhs),
        Op::BitXor => Ok(lhs ^ rhs),
        Op::Shl => shift_left(lhs, rhs),
        Op::Shr => shift_left(lhs, &-rhs),
    }
}

fn pow(lhs: &BigInt, rhs: &BigInt) -> JsResult<BigInt> {
    if rhs.is_negative() {
        return Err(range_error("Exponent must be non-negative"));
    }
    if lhs.is_zero() {
        return Ok(if rhs.is_zero() { BigInt::one() } else { BigInt::zero() });
    }
    if lhs.is_one() {
        return Ok(BigInt::one());
    }
    if *lhs == -BigInt::one() {
        return Ok(if rhs.bit(0) { lhs.clone() } else { BigInt::one() });
    }
    if rhs.is_zero() {
        return Ok(BigInt::one());
    }
    if rhs.is_one() {
        return Ok(lhs.clone());
    }
    // The result has more than (bits - 1) * rhs bits.
    let exponent = match rhs.to_u64() {
        Some(e) if e < MAX_BITS && (lhs.bits() - 1) * e < MAX_BITS => e as u32,
        _ => return Err(size_exceeded()),
    };
    // The result has at most bits * rhs bits; past the limit it would be refused after computing anyway.
    if lhs.bits() * exponent as u64 > MAX_BITS && !fits_power(lhs, exponent) {
        return Err(size_exceeded());
    }
    check(lhs.pow(exponent))
}

/// Whether `base^exponent` fits, without computing it: compares log2 of the result with the limit, falling back to
/// computing when the estimate is too close to call.
fn fits_power(base: &BigInt, exponent: u32) -> bool {
    let bits = base.bits();
    // log2(|base|) from its top 64 bits.
    let shift = bits.saturating_sub(64);
    let top = (base.magnitude() >> shift).to_u64().unwrap_or(u64::MAX) as f64;
    let log2 = top.log2() + shift as f64;
    let estimate = log2 * exponent as f64;
    let limit = MAX_BITS as f64;
    if estimate < limit - 1.0 {
        return true;
    }
    if estimate > limit + 1.0 {
        return false;
    }
    fits(&base.pow(exponent))
}

fn shift_left(value: &BigInt, shift: &BigInt) -> JsResult<BigInt> {
    if value.is_zero() || !shift.is_positive() {
        // A right shift by the magnitude of `shift`: past the value's bits, every bit is the sign.
        let amount = shift.magnitude();
        return Ok(match amount.to_u64() {
            Some(n) if n <= value.bits() => value >> (n as usize),
            _ => {
                if value.is_negative() {
                    -BigInt::one()
                } else {
                    BigInt::zero()
                }
            }
        });
    }
    match shift.to_u64() {
        Some(n) if n < MAX_BITS => {
            if value.bits() + n > MAX_BITS {
                return Err(size_exceeded());
            }
            check(value << (n as usize))
        }
        _ => Err(size_exceeded()),
    }
}

/// `~n`, which can land one past the limit.
pub fn not(value: &BigInt) -> JsResult<BigInt> {
    check(-value - BigInt::one())
}

/// `++` (`step` 1) and `--` (-1).
pub fn step(value: &BigInt, step: i32) -> JsResult<BigInt> {
    check(value + BigInt::from(step))
}

/// What a string spells for BigInt conversion: digits with an optional sign, or a `0x`/`0o`/`0b` literal, after
/// trimming whitespace; empty is zero (`/^(?:[+-]?\d+|0[xX][\da-fA-F]+|0[oO][0-7]+|0[bB][01]+)?$/`).
struct Syntax<'a> {
    negative: bool,
    radix: u32,
    digits: &'a [u16],
}

fn syntax(trimmed: &[u16]) -> Option<Syntax<'_>> {
    let is = |c: u16, radix: u32| char::from_u32(c as u32).and_then(|c| c.to_digit(radix)).is_some();
    if trimmed.len() > 2 && trimmed[0] == b'0' as u16 {
        let radix = match trimmed[1] {
            0x78 | 0x58 => 16,
            0x6F | 0x4F => 8,
            0x62 | 0x42 => 2,
            _ => 0,
        };
        if radix != 0 {
            let digits = &trimmed[2..];
            return digits.iter().all(|&c| is(c, radix)).then_some(Syntax { negative: false, radix, digits });
        }
    }
    let (negative, digits) = match trimmed.first() {
        Some(&c) if c == b'-' as u16 => (true, &trimmed[1..]),
        Some(&c) if c == b'+' as u16 => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if trimmed.is_empty() {
        return Some(Syntax { negative: false, radix: 10, digits });
    }
    (!digits.is_empty() && digits.iter().all(|&c| is(c, 10))).then_some(Syntax { negative, radix: 10, digits })
}

fn parse_digits(syntax: &Syntax) -> BigInt {
    let digit = |c: u16| (c as u8 as char).to_digit(syntax.radix).unwrap() as u8;
    let digits: Vec<u8> = syntax.digits.iter().map(|&c| digit(c)).collect();
    let magnitude = num_bigint::BigUint::from_radix_be(&digits, syntax.radix).unwrap_or_default();
    BigInt::from_biguint(if syntax.negative { Sign::Minus } else { Sign::Plus }, magnitude)
}

/// `BigInt(text)`: StringToBigInt, refusing what is not an integer (`SyntaxError`) or past the limit (`RangeError`).
pub fn from_text(text: &[u16]) -> JsResult<BigInt> {
    let trimmed = trim_units(text);
    let Some(parsed) = syntax(trimmed) else {
        let shown = &text[..text.len().min(64)];
        let mut quoted = String::new();
        crate::data::quote_units(shown, &mut quoted);
        return Err(crate::interp::errors::syntax_error(format!("Cannot convert {quoted} to a BigInt.")));
    };
    let starts_with_digit = {
        let rest = match trimmed.first() {
            Some(&c) if c == b'-' as u16 || c == b'+' as u16 => &trimmed[1..],
            _ => trimmed,
        };
        rest.first().is_some_and(|&c| (b'0' as u16..=b'9' as u16).contains(&c))
    };
    if trimmed.len() as u64 > MAX_BITS + 2 || (starts_with_digit && trimmed.len() > max_decimal_digits()) {
        return Err(size_exceeded());
    }
    check(parse_digits(&parsed))
}

/// A string read as a numeric value to compare with a BigInt.
pub enum Spelled {
    /// Not an integer: every comparison is false.
    NaN,
    /// More digits than any BigInt under the limit has: an infinity of this sign.
    Infinite(bool),
    Int(BigInt),
}

/// StringToBigInt for `==` and the relational operators. A long string is read without parsing it all: an infinity
/// of its sign when it has more digits than any BigInt under the size limit.
pub fn spelled(text: &[u16]) -> Spelled {
    let trimmed = trim_units(text);
    let Some(parsed) = syntax(trimmed) else { return Spelled::NaN };
    let significant = parsed.digits.iter().position(|&c| c != b'0' as u16).map_or(0, |i| parsed.digits.len() - i);
    let bits_per_digit = match parsed.radix {
        16 => 4.0,
        8 => 3.0,
        2 => 1.0,
        _ => 10f64.log2(),
    };
    if significant > 0 && (significant - 1) as f64 * bits_per_digit >= MAX_BITS as f64 {
        return Spelled::Infinite(parsed.negative);
    }
    Spelled::Int(parse_digits(&parsed))
}

/// Number(bigint): the nearest double, ties to even; infinite past the largest one.
pub fn to_f64(value: &BigInt) -> f64 {
    let magnitude = value.magnitude();
    let bits = magnitude.bits();
    let result = if bits <= 64 {
        magnitude.to_u64().unwrap() as f64
    } else {
        // Keep 64 bits and fold everything below into a sticky bit, which the u64 conversion then rounds correctly.
        let shift = bits - 64;
        let mut top = (magnitude >> shift).to_u64().unwrap();
        if magnitude.trailing_zeros().unwrap_or(0) < shift {
            top |= 1;
        }
        let shift = i32::try_from(shift).unwrap_or(i32::MAX);
        if shift > 1100 {
            f64::INFINITY
        } else {
            (top as f64) * 2f64.powi(shift)
        }
    };
    if value.is_negative() { -result } else { result }
}

/// A BigInt and a number compared exactly (None when the number is NaN).
pub fn compare_number(value: &BigInt, n: f64) -> Option<Ordering> {
    if n.is_nan() {
        return None;
    }
    if n.is_infinite() {
        return Some(if n > 0.0 { Ordering::Less } else { Ordering::Greater });
    }
    let floor = n.floor();
    let whole = from_integral_f64(floor);
    Some(match value.cmp(&whole) {
        Ordering::Equal if floor != n => Ordering::Less,
        other => other,
    })
}

/// A finite, integral double as a BigInt, exactly.
pub fn from_integral_f64(n: f64) -> BigInt {
    if n == 0.0 {
        return BigInt::zero();
    }
    let bits = n.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i64;
    let mantissa = if exponent == 0 { (bits & ((1 << 52) - 1)) << 1 } else { (bits & ((1 << 52) - 1)) | (1 << 52) };
    let shift = exponent - 1075;
    let magnitude = BigInt::from(mantissa);
    let magnitude = if shift >= 0 { magnitude << (shift as usize) } else { magnitude >> ((-shift) as usize) };
    if n < 0.0 { -magnitude } else { magnitude }
}

/// `BigInt.asUintN(bits, value)` for `bits` up to the limit.
pub fn as_uint_n(bits: u64, value: &BigInt) -> BigInt {
    if bits == 0 {
        return BigInt::zero();
    }
    let modulus = BigInt::one() << (bits as usize);
    let r = value % &modulus;
    if r.is_negative() { r + modulus } else { r }
}

/// `BigInt.asIntN(bits, value)` for `bits` up to the limit.
pub fn as_int_n(bits: u64, value: &BigInt) -> BigInt {
    if bits == 0 {
        return BigInt::zero();
    }
    let r = as_uint_n(bits, value);
    if r.bit(bits - 1) { r - (BigInt::one() << (bits as usize)) } else { r }
}

/// A BigInt literal's value from its digits as the tokenizer keeps them (`123`, `0x1f`, `0o17`, `0b101`).
pub fn literal(text: &str) -> BigInt {
    let (radix, digits) = match text.get(..2) {
        Some("0x") => (16, &text[2..]),
        Some("0o") => (8, &text[2..]),
        Some("0b") => (2, &text[2..]),
        _ => (10, text),
    };
    BigInt::parse_bytes(digits.as_bytes(), radix).unwrap_or_default()
}

/// A literal's value, or `None` past the size limit (found without parsing a decimal literal that is surely too
/// long).
pub fn literal_within_limit(text: &str) -> Option<BigInt> {
    let decimal = !matches!(text.get(..2), Some("0x" | "0o" | "0b"));
    if decimal && text.trim_start_matches('0').len() > max_decimal_digits() {
        return None;
    }
    let value = literal(text);
    fits(&value).then_some(value)
}

/// `n.toString(radix)`, lowercase.
pub fn to_string_radix(value: &BigInt, radix: u32) -> String {
    value.to_str_radix(radix)
}

/// The decimal text (`String(n)`).
pub fn to_decimal(value: &BigInt) -> String {
    value.to_str_radix(10)
}

/// en-US `toLocaleString`: the decimal digits grouped by three with commas.
pub fn to_locale_string(value: &BigInt) -> String {
    let digits = value.magnitude().to_str_radix(10);
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value.is_negative() {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(s: &str) -> BigInt {
        s.parse().unwrap()
    }

    #[test]
    fn number_conversion_rounds_to_even() {
        assert_eq!(to_f64(&big("9007199254740993")), 9007199254740992.0);
        assert_eq!(to_f64(&big("9007199254740995")), 9007199254740996.0);
        assert_eq!(to_f64(&big("18014398509481987")), 18014398509481988.0);
        assert_eq!(to_f64(&big("18014398509481985")), 18014398509481984.0);
        assert_eq!(to_f64(&(BigInt::one() << 1024usize)), f64::INFINITY);
        assert_eq!(to_f64(&-(BigInt::one() << 5000usize)), f64::NEG_INFINITY);
        // 2^1024 - 2^970 is the midpoint past MAX_VALUE: it rounds up, to infinity.
        let max = (BigInt::one() << 1024usize) - (BigInt::one() << 971usize);
        assert_eq!(to_f64(&max), f64::MAX);
        assert_eq!(to_f64(&((BigInt::one() << 1024usize) - (BigInt::one() << 970usize))), f64::INFINITY);
    }

    #[test]
    fn exact_comparisons() {
        assert_eq!(compare_number(&big("9007199254740993"), 9007199254740992.0), Some(Ordering::Greater));
        assert_eq!(compare_number(&big("1"), 1.5), Some(Ordering::Less));
        assert_eq!(compare_number(&big("2"), 1.9999999999999998), Some(Ordering::Greater));
        assert_eq!(compare_number(&big("-2"), -1.5), Some(Ordering::Less));
        assert_eq!(compare_number(&big("-1"), -1.5), Some(Ordering::Greater));
        assert_eq!(compare_number(&big("0"), -0.0), Some(Ordering::Equal));
        assert_eq!(compare_number(&big("5"), f64::NAN), None);
    }

    #[test]
    fn wrapping() {
        assert_eq!(as_int_n(8, &big("255")), big("-1"));
        assert_eq!(as_int_n(8, &big("128")), big("-128"));
        assert_eq!(as_uint_n(8, &big("-1")), big("255"));
        assert_eq!(as_int_n(1, &big("1")), big("-1"));
        assert_eq!(as_uint_n(0, &big("5")), big("0"));
    }

    #[test]
    fn shifts_and_bits() {
        assert_eq!(apply(Op::Shr, &big("-9"), &big("1")).unwrap(), big("-5"));
        assert_eq!(apply(Op::Shr, &big("-7"), &big("5000000")).unwrap(), big("-1"));
        assert_eq!(apply(Op::Shl, &big("5"), &big("-1")).unwrap(), big("2"));
        assert_eq!(apply(Op::BitAnd, &big("-5"), &big("3")).unwrap(), big("3"));
        assert_eq!(apply(Op::BitXor, &big("-5"), &big("3")).unwrap(), big("-8"));
        assert!(apply(Op::Shl, &big("1"), &big("1048576")).is_err());
        assert!(apply(Op::Shl, &big("1"), &big("1048575")).is_ok());
        assert_eq!(apply(Op::Mod, &big("-7"), &big("3")).unwrap(), big("-1"));
        assert_eq!(apply(Op::Div, &big("-7"), &big("2")).unwrap(), big("-3"));
    }

    #[test]
    fn locale_groups() {
        assert_eq!(to_locale_string(&big("-1234567890123456789")), "-1,234,567,890,123,456,789");
        assert_eq!(to_locale_string(&big("999")), "999");
        assert_eq!(to_locale_string(&big("1000")), "1,000");
    }
}
