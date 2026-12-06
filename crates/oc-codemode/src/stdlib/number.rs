//! `Number`, `BigInt` and `Boolean`: constants, predicates, parsers, and the formatting methods. Port of
//! `stdlib/number.ts`.

use std::rc::Rc;

use crate::bigint;
use crate::interp::coerce::{coerce_to_integer, coerce_to_number, with_primitives, Hint};
use crate::interp::errors::{host_error, type_error, ErrorType, JsResult};
use crate::interp::function::{arg, constants, constructor, method, methods, Method, NResult, NativeFn};
use crate::interp::Rt;
use crate::number;
use crate::stdlib::number_format::{self, Amount};
use crate::stdlib::value::coerce;
use crate::value::Value;

/// ToNumber of an already-primitive value, throwing the host's `TypeError` for symbols as JavaScript does.
pub fn to_number(value: &Value) -> JsResult<f64> {
    if let Value::Symbol(_) = value {
        return Err(host_error(ErrorType::TypeError, "Cannot convert a symbol to a number."));
    }
    coerce_to_number(value)
}

/// Number.isInteger without coercion.
fn is_integer(value: &Value) -> bool {
    matches!(value, Value::Number(n) if n.is_finite() && n.trunc() == *n)
}

fn this_number(this: &Value, name: &str) -> JsResult<f64> {
    match this {
        Value::Number(n) => Ok(*n),
        _ => Err(type_error(format!("Number.prototype.{name} requires that 'this' be a Number."))),
    }
}

fn range(message: &str) -> crate::interp::errors::Thrown {
    host_error(ErrorType::RangeError, message)
}

fn to_fixed(value: f64, digits: Option<f64>) -> JsResult<String> {
    let f = number::to_integer_or_infinity(digits.unwrap_or(0.0));
    // JavaScriptCore checks the range before the receiver's finiteness: NaN.toFixed(200) throws.
    if !(0.0..=100.0).contains(&f) {
        return Err(range("toFixed() argument must be between 0 and 100"));
    }
    if !value.is_finite() || value.abs() >= 1e21 {
        return Ok(number::to_string(value));
    }
    Ok(number::to_fixed(value, f as usize))
}

fn to_exponential(value: f64, digits: Option<f64>) -> JsResult<String> {
    let f = number::to_integer_or_infinity(digits.unwrap_or(0.0));
    if !value.is_finite() {
        return Ok(number::to_string(value));
    }
    if !(0.0..=100.0).contains(&f) {
        return Err(range("toExponential() argument must be between 0 and 100"));
    }
    Ok(number::to_exponential(value, digits.map(|_| f as usize)))
}

fn to_precision(value: f64, digits: Option<f64>) -> JsResult<String> {
    let Some(digits) = digits else { return Ok(number::to_string(value)) };
    let p = number::to_integer_or_infinity(digits);
    if !value.is_finite() {
        return Ok(number::to_string(value));
    }
    if !(1.0..=100.0).contains(&p) {
        return Err(range("toPrecision() argument must be between 1 and 100"));
    }
    Ok(number::to_precision(value, p as usize))
}

fn to_string_radix(value: f64, radix: Option<f64>) -> JsResult<String> {
    let Some(radix) = radix else { return Ok(number::to_string(value)) };
    // The host truncates the radix before checking its range (NaN becomes 0 and throws).
    let r = number::to_integer_or_infinity(radix);
    if !(2.0..=36.0).contains(&r) {
        return Err(range("toString() radix argument must be between 2 and 36"));
    }
    if r == 10.0 {
        return Ok(number::to_string(value));
    }
    Ok(number::to_radix_string(value, r as u32))
}

/// A formatting method: the receiver is checked first, then the one argument converts through ToPrimitive with the
/// number hint.
fn formatting(name: &'static str, op: fn(f64, Option<f64>) -> JsResult<String>) -> Method {
    method(name, 1, move |rt, site, this, args| {
        let value = match this_number(&this, name) {
            Ok(v) => v,
            Err(e) => return NResult::err(e),
        };
        with_primitives(rt, site, vec![Hint::Number], vec![arg(&args, 0)], move |p| {
            let digits = match &p[0] {
                Value::Undefined => None,
                other => Some(to_number(other)?),
            };
            Ok(Value::from(op(value, digits)?))
        })
    })
}

pub fn number_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let ctor = constructor(
        &b.function,
        &b.number,
        "Number",
        1,
        NativeFn {
            call: Rc::new(|rt, site, _, args| coerce(rt, site, "Number", args)),
            construct: None,
            callback: true,
        },
    );
    constants(
        &ctor,
        vec![
            ("MAX_SAFE_INTEGER", Value::Number(9007199254740991.0)),
            ("MIN_SAFE_INTEGER", Value::Number(-9007199254740991.0)),
            ("MAX_VALUE", Value::Number(f64::MAX)),
            ("MIN_VALUE", Value::Number(5e-324)),
            ("EPSILON", Value::Number(f64::EPSILON)),
            ("NaN", Value::Number(f64::NAN)),
            ("POSITIVE_INFINITY", Value::Number(f64::INFINITY)),
            ("NEGATIVE_INFINITY", Value::Number(f64::NEG_INFINITY)),
        ],
    );
    methods(
        &b.function,
        &ctor,
        vec![
            method("isInteger", 1, |_, _, _, args| NResult::ok(is_integer(&arg(&args, 0)))),
            method("isFinite", 1, |_, _, _, args| {
                NResult::ok(matches!(arg(&args, 0), Value::Number(n) if n.is_finite()))
            }),
            method("isNaN", 1, |_, _, _, args| NResult::ok(matches!(arg(&args, 0), Value::Number(n) if n.is_nan()))),
            method("isSafeInteger", 1, |_, _, _, args| {
                let v = arg(&args, 0);
                NResult::ok(is_integer(&v) && matches!(v, Value::Number(n) if n.abs() <= 9007199254740991.0))
            }),
            method("parseInt", 2, |rt, site, _, args| coerce(rt, site, "parseInt", args)),
            method("parseFloat", 1, |rt, site, _, args| coerce(rt, site, "parseFloat", args)),
        ],
    );
    methods(
        &b.function,
        &b.number,
        vec![
            formatting("toFixed", to_fixed),
            method("toLocaleString", 0, |rt, site, this, args| match this_number(&this, "toLocaleString") {
                Ok(n) => number_format::to_locale_string(rt, site, Amount::Number(n), arg(&args, 0), arg(&args, 1)),
                Err(e) => NResult::err(e),
            }),
            formatting("toExponential", to_exponential),
            formatting("toPrecision", to_precision),
            formatting("toString", to_string_radix),
            method("valueOf", 0, |_, _, this, _| NResult::Ready(this_number(&this, "valueOf").map(Value::Number))),
        ],
    );
    Value::Object(ctor)
}

pub fn boolean_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let ctor = constructor(
        &b.function,
        &b.boolean,
        "Boolean",
        1,
        NativeFn {
            call: Rc::new(|rt, site, _, args| coerce(rt, site, "Boolean", args)),
            construct: None,
            callback: true,
        },
    );
    let this_bool = |this: &Value, name: &str| -> JsResult<bool> {
        match this {
            Value::Bool(b) => Ok(*b),
            _ => Err(type_error(format!("Boolean.prototype.{name} requires that 'this' be a Boolean."))),
        }
    };
    methods(
        &b.function,
        &b.boolean,
        vec![
            method("toString", 0, move |_, _, this, _| {
                NResult::Ready(this_bool(&this, "toString").map(|b| Value::str(if b { "true" } else { "false" })))
            }),
            method("valueOf", 0, move |_, _, this, _| NResult::Ready(this_bool(&this, "valueOf").map(Value::Bool))),
        ],
    );
    Value::Object(ctor)
}

fn this_bigint(this: &Value, name: &str) -> JsResult<Rc<num_bigint::BigInt>> {
    match this {
        Value::BigInt(n) => Ok(n.clone()),
        _ => Err(type_error(format!("BigInt.prototype.{name} requires that 'this' be a BigInt."))),
    }
}

/// ToBigInt on a primitive: numbers are refused, unlike `BigInt(n)`.
pub fn to_bigint(value: &Value) -> JsResult<num_bigint::BigInt> {
    match value {
        Value::BigInt(n) => Ok((**n).clone()),
        Value::Bool(b) => Ok(num_bigint::BigInt::from(*b as u8)),
        Value::String(s) => bigint::from_text(s.units()),
        other => Err(type_error(format!("Cannot convert {} to a BigInt.", crate::interp::describe_value(other)))),
    }
}

fn number_to_bigint(n: f64) -> JsResult<num_bigint::BigInt> {
    if n.is_finite() && n.trunc() == n {
        return Ok(bigint::from_integral_f64(n));
    }
    Err(range(&format!(
        "The number {} cannot be converted to a BigInt because it is not an integer.",
        number::to_string(n)
    )))
}

/// ToIndex: an integer from 0 to 2^53 - 1.
fn to_index(value: &Value) -> JsResult<f64> {
    let index = if value.is_undefined() { 0.0 } else { coerce_to_integer(value)? };
    if !(0.0..=9007199254740991.0).contains(&index) {
        return Err(range("Invalid value: not (convertible to) a safe integer."));
    }
    Ok(index)
}

/// `BigInt.asIntN`/`asUintN`. Past the size limit every BigInt already fits, except a negative one made unsigned.
fn wrap(name: &'static str, op: fn(u64, &num_bigint::BigInt) -> num_bigint::BigInt) -> Method {
    method(name, 2, move |rt, site, _, args| {
        with_primitives(rt, site, vec![Hint::Number], vec![arg(&args, 0), arg(&args, 1)], move |p| {
            let width = to_index(&p[0])?;
            let n = to_bigint(&p[1])?;
            if width <= bigint::MAX_BITS as f64 {
                return Ok(Value::bigint(op(width as u64, &n)));
            }
            if name == "asUintN" && n.sign() == num_bigint::Sign::Minus {
                return Err(bigint::size_exceeded());
            }
            Ok(Value::bigint(n))
        })
    })
}

/// `BigInt` (2.4.3, psychoscript 0.3.0): the conversion function, `asIntN`/`asUintN`, and `BigInt.prototype` with
/// `toLocaleString` (locales and options, as `Number`'s), `toString(radix)` and `valueOf`.
pub fn bigint_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let ctor = constructor(
        &b.function,
        &b.bigint,
        "BigInt",
        1,
        NativeFn {
            call: Rc::new(|rt, site, _, args| {
                with_primitives(rt, site, vec![Hint::Number], vec![arg(&args, 0)], |p| {
                    match &p[0] {
                        Value::Number(n) => number_to_bigint(*n),
                        other => to_bigint(other),
                    }
                    .map(Value::bigint)
                })
            }),
            construct: None,
            callback: true,
        },
    );
    methods(&b.function, &ctor, vec![wrap("asIntN", bigint::as_int_n), wrap("asUintN", bigint::as_uint_n)]);
    methods(
        &b.function,
        &b.bigint,
        vec![
            method("toLocaleString", 0, |rt, site, this, args| match this_bigint(&this, "toLocaleString") {
                Ok(n) => number_format::to_locale_string(rt, site, Amount::BigInt(n), arg(&args, 0), arg(&args, 1)),
                Err(e) => NResult::err(e),
            }),
            method("toString", 0, |rt, site, this, args| {
                let value = match this_bigint(&this, "toString") {
                    Ok(v) => v,
                    Err(e) => return NResult::err(e),
                };
                with_primitives(rt, site, vec![Hint::Number], vec![arg(&args, 0)], move |p| {
                    let radix = if p[0].is_undefined() { 10.0 } else { coerce_to_integer(&p[0])? };
                    if !(2.0..=36.0).contains(&radix) {
                        return Err(range("toString() radix must be between 2 and 36."));
                    }
                    Ok(Value::from(bigint::to_string_radix(&value, radix as u32)))
                })
            }),
            method("valueOf", 0, |_, _, this, _| NResult::Ready(this_bigint(&this, "valueOf").map(Value::BigInt))),
        ],
    );
    Value::Object(ctor)
}
