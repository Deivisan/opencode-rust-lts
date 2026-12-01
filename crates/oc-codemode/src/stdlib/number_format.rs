//! `Number.prototype.toLocaleString`, `BigInt.prototype.toLocaleString` (and through them
//! `Array.prototype.toLocaleString`) with locales and options, as Bun 1.4.4's `Intl.NumberFormat` gives them (2.4.3,
//! psychoscript 0.3.0's `formatLocale`): ECMA-402's option processing in JavaScriptCore's order and with its
//! messages, ICU's rounding, notations, sign display and grouping, and the symbols, affixes, compact patterns,
//! currency and unit names of [`super::intl_number_data`] (generated from Bun's ICU/CLDR data by
//! `tests/recorder/intl-number-data.ts`) for the locales the dates have. A locale without data formats as the first
//! one with its language, else as `en-US`, as dates do.

use std::cmp::Ordering;
use std::rc::Rc;

use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

use super::intl::{extension, locale_tags, string_option};
use super::intl_number_data::{
    NumberLocale, Plural, ARABIC_SYSTEMS, CURRENCY_DIGITS, LOCALES, NUMBERING_SYSTEMS, SYMBOL_EDGES, UNITS,
};
use crate::interp::coerce::{coerce_to_number, coerce_to_string, to_primitive, Hint};
use crate::interp::errors::{range_error, type_error, JsResult};
use crate::interp::function::NResult;
use crate::interp::{Rt, Site};
use crate::object::get;
use crate::value::{PropKey, Value};

/// The options upstream reads, in its order (`numberFormatOptions` in psychoscript's `stdlib/locale.js`).
pub const NUMBER_FORMAT_OPTIONS: [&str; 21] = [
    "localeMatcher",
    "numberingSystem",
    "style",
    "currency",
    "currencyDisplay",
    "currencySign",
    "unit",
    "unitDisplay",
    "notation",
    "minimumIntegerDigits",
    "minimumFractionDigits",
    "maximumFractionDigits",
    "minimumSignificantDigits",
    "maximumSignificantDigits",
    "roundingIncrement",
    "roundingMode",
    "roundingPriority",
    "trailingZeroDisplay",
    "compactDisplay",
    "useGrouping",
    "signDisplay",
];

/// The options upstream converts as numbers; the others convert as strings.
const NUMBER_OPTIONS: [&str; 6] = [
    "minimumIntegerDigits",
    "minimumFractionDigits",
    "maximumFractionDigits",
    "minimumSignificantDigits",
    "maximumSignificantDigits",
    "roundingIncrement",
];

/// The last power of ten with compact patterns of its own.
const LAST_POWER: i32 = 19;

/// What is formatted.
pub enum Amount {
    Number(f64),
    BigInt(Rc<num_bigint::BigInt>),
}

/// `toLocaleString(locales, options)` of a number or BigInt: null refused as upstream refuses it, then the locales and
/// options read through getters and the program's conversions, in upstream's order, and formatted.
pub fn to_locale_string(rt: &Rt, site: Site, amount: Amount, locales: Value, options: Value) -> NResult {
    if matches!(locales, Value::Null) || matches!(options, Value::Null) {
        return NResult::err(type_error("Cannot convert undefined or null to object."));
    }
    if locales.is_undefined() && !matches!(options, Value::Object(_)) {
        return NResult::Ready(format(&amount, &["en-US".to_string()], &[]).map(Value::from));
    }
    let rt = rt.clone();
    NResult::future(async move {
        let tags = locale_tags(&rt, &locales, site).await?;
        let values = read_options(&rt, &options, site).await?;
        Ok(Value::from(format(&amount, &tags, &values)?))
    })
}

/// The options of [`NUMBER_FORMAT_OPTIONS`], each read once (all of them before any is converted), objects converted
/// through the program's `valueOf` or `toString`.
async fn read_options(rt: &Rt, options: &Value, site: Site) -> JsResult<Vec<Value>> {
    let mut values = vec![Value::Undefined; NUMBER_FORMAT_OPTIONS.len()];
    let Value::Object(o) = options else { return Ok(values) };
    for (i, key) in NUMBER_FORMAT_OPTIONS.iter().enumerate() {
        values[i] = get(o, &PropKey::str(key))?;
    }
    for (i, key) in NUMBER_FORMAT_OPTIONS.iter().enumerate() {
        if let v @ Value::Object(_) = &values[i] {
            let hint = if NUMBER_OPTIONS.contains(key) { Hint::Number } else { Hint::String };
            values[i] = to_primitive(rt, v, hint, site).await?;
        }
    }
    Ok(values)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Decimal,
    Percent,
    Currency,
    Unit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Display {
    Symbol,
    Narrow,
    Code,
    Name,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Notation {
    Standard,
    Scientific,
    Engineering,
    Compact,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Fraction,
    Significant,
    More,
    Less,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    Auto,
    Never,
    Always,
    ExceptZero,
    Negative,
}

/// A numbering system with symbols and affixes of its own: name, symbols, styles (`ARABIC_SYSTEMS`).
type ArabicSystem = (&'static str, [&'static str; 6], [[&'static str; 3]; 4]);

struct Rounding {
    kind: Kind,
    min_fraction: i32,
    max_fraction: i32,
    min_significant: i32,
    max_significant: i32,
    increment: u32,
    mode: Mode,
    strip_if_integer: bool,
}

struct Settings {
    locale: &'static NumberLocale,
    digits: &'static [&'static str; 10],
    /// arab and arabext's own symbols and affixes.
    arabic: Option<&'static ArabicSystem>,
    style: Style,
    currency: String,
    display: Display,
    accounting: bool,
    unit: String,
    unit_width: usize,
    notation: Notation,
    compact_long: bool,
    min_integer: i32,
    rounding: Rounding,
    /// The digits needed before grouping (0: no grouping; `None`: the locale's for the style).
    min_grouping: Option<u8>,
    sign: Sign,
}

fn option<'a>(values: &'a [Value], name: &str) -> &'a Value {
    &values[NUMBER_FORMAT_OPTIONS.iter().position(|k| *k == name).expect("a number format option")]
}

/// ToString of an option, which a symbol refuses.
fn text(value: &Value) -> JsResult<String> {
    if let Value::Symbol(_) = value {
        return Err(type_error("Cannot convert a symbol to a string"));
    }
    Ok(coerce_to_string(value).to_rust())
}

/// A string option with a message of its own (JavaScriptCore's list for `currencyDisplay` leaves out
/// `narrowSymbol`).
fn listed(value: &Value, allowed: &[&str], message: &str) -> JsResult<Option<String>> {
    if value.is_undefined() {
        return Ok(None);
    }
    let text = text(value)?;
    if allowed.contains(&text.as_str()) { Ok(Some(text)) } else { Err(range_error(message)) }
}

/// GetNumberOption / DefaultNumberOption: undefined gives the fallback; otherwise a number within range, floored.
fn number_option(value: &Value, name: &str, min: f64, max: f64) -> JsResult<Option<i32>> {
    if value.is_undefined() {
        return Ok(None);
    }
    let n = match value {
        Value::BigInt(_) => return Err(type_error("Conversion from 'BigInt' to 'number' is not allowed.")),
        Value::Symbol(_) => return Err(type_error("Cannot convert a symbol to a number")),
        _ => coerce_to_number(value)?,
    };
    if n.is_nan() || n < min || n > max {
        return Err(range_error(format!("{name} is out of range")));
    }
    Ok(Some(n.floor() as i32))
}

/// A `type` subtag sequence (`latn`): 3 to 8 alphanumerics per subtag.
fn well_formed_type(value: &str) -> bool {
    !value.is_empty() && value.split('-').all(|s| (3..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn well_formed_unit(unit: &str) -> bool {
    let simple = |u: &str| UNITS.binary_search(&u).is_ok();
    simple(unit) || unit.split_once("-per-").is_some_and(|(n, d)| simple(n) && simple(d))
}

fn currency_digits(code: &str) -> i32 {
    CURRENCY_DIGITS.binary_search_by(|(c, _)| (*c).cmp(code)).map(|i| CURRENCY_DIGITS[i].1 as i32).unwrap_or(2)
}

fn system(name: &str) -> Option<&'static [&'static str; 10]> {
    NUMBERING_SYSTEMS.binary_search_by(|(n, _)| (*n).cmp(name)).ok().map(|i| &NUMBERING_SYSTEMS[i].1)
}

/// The locale with data for the first requested tag: the tag itself, else one with its language; else `en-US`.
fn resolve_locale(tags: &[String]) -> &'static NumberLocale {
    &LOCALES[super::intl::locale_index(tags, LOCALES.iter().map(|l| l.tag))]
}

/// InitializeNumberFormat's option processing, in JavaScriptCore's order and with its messages.
fn settings(tags: &[String], values: &[Value]) -> JsResult<Settings> {
    let values: Vec<Value> = (0..NUMBER_FORMAT_OPTIONS.len()).map(|i| values.get(i).cloned().unwrap_or_default()).collect();
    let get = |name: &str| option(&values, name);
    string_option(get("localeMatcher"), "localeMatcher", &["lookup", "best fit"], "")?;
    let numbering = match get("numberingSystem") {
        Value::Undefined => None,
        value => {
            let text = text(value)?;
            if !well_formed_type(&text) {
                return Err(range_error("numberingSystem is not a well-formed numbering system value"));
            }
            Some(text)
        }
    };
    let locale = resolve_locale(tags);
    let nu = numbering
        .filter(|n| system(n).is_some())
        .or_else(|| tags.first().and_then(|t| extension(t, "nu")).filter(|n| system(n).is_some()))
        .unwrap_or_else(|| "latn".to_string());
    let style = match string_option(get("style"), "style", &["decimal", "percent", "currency", "unit"], "")?.as_deref() {
        Some("percent") => Style::Percent,
        Some("currency") => Style::Currency,
        Some("unit") => Style::Unit,
        _ => Style::Decimal,
    };
    let currency = match get("currency") {
        Value::Undefined => None,
        value => {
            let text = text(value)?;
            if text.len() != 3 || !text.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(range_error("currency is not a well-formed currency code"));
            }
            Some(text.to_ascii_uppercase())
        }
    };
    if style == Style::Currency && currency.is_none() {
        return Err(type_error("currency must be a string"));
    }
    let display = match listed(
        get("currencyDisplay"),
        &["code", "symbol", "narrowSymbol", "name"],
        "currencyDisplay must be either \"code\", \"symbol\", or \"name\"",
    )?
    .as_deref()
    {
        Some("code") => Display::Code,
        Some("narrowSymbol") => Display::Narrow,
        Some("name") => Display::Name,
        _ => Display::Symbol,
    };
    let accounting =
        string_option(get("currencySign"), "currencySign", &["standard", "accounting"], "")?.as_deref() == Some("accounting");
    let unit = match get("unit") {
        Value::Undefined => None,
        value => {
            let text = text(value)?;
            if !well_formed_unit(&text) {
                return Err(range_error("unit is not a well-formed unit identifier"));
            }
            Some(text)
        }
    };
    if style == Style::Unit && unit.is_none() {
        return Err(type_error("unit must be a string"));
    }
    let unit_width = match string_option(get("unitDisplay"), "unitDisplay", &["short", "narrow", "long"], "")?.as_deref() {
        Some("narrow") => 1,
        Some("long") => 2,
        _ => 0,
    };
    let notation = match string_option(
        get("notation"),
        "notation",
        &["standard", "scientific", "engineering", "compact"],
        "",
    )?
    .as_deref()
    {
        Some("scientific") => Notation::Scientific,
        Some("engineering") => Notation::Engineering,
        Some("compact") => Notation::Compact,
        _ => Notation::Standard,
    };
    // SetNumberFormatDigitOptions.
    // A currency's digits are the default in standard notation only.
    let (fraction_default_min, fraction_default_max) = match style {
        Style::Currency if notation == Notation::Standard => {
            let d = currency_digits(currency.as_deref().unwrap_or(""));
            (d, d)
        }
        Style::Percent => (0, 0),
        _ => (0, 3),
    };
    let min_integer = number_option(get("minimumIntegerDigits"), "minimumIntegerDigits", 1.0, 21.0)?.unwrap_or(1);
    let (mnfd, mxfd, mnsd, mxsd) = (
        get("minimumFractionDigits"),
        get("maximumFractionDigits"),
        get("minimumSignificantDigits"),
        get("maximumSignificantDigits"),
    );
    let increment = number_option(get("roundingIncrement"), "roundingIncrement", 1.0, 5000.0)?.unwrap_or(1) as u32;
    const INCREMENTS: [u32; 15] = [1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000];
    if !INCREMENTS.contains(&increment) {
        return Err(range_error(
            "roundingIncrement must be one of 1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 2500, 5000",
        ));
    }
    let modes = ["ceil", "floor", "expand", "trunc", "halfCeil", "halfFloor", "halfExpand", "halfTrunc", "halfEven"];
    let mode = match string_option(get("roundingMode"), "roundingMode", &modes, "")?.as_deref() {
        Some("ceil") => Mode::Ceil,
        Some("floor") => Mode::Floor,
        Some("expand") => Mode::Expand,
        Some("trunc") => Mode::Trunc,
        Some("halfCeil") => Mode::HalfCeil,
        Some("halfFloor") => Mode::HalfFloor,
        Some("halfTrunc") => Mode::HalfTrunc,
        Some("halfEven") => Mode::HalfEven,
        _ => Mode::HalfExpand,
    };
    let priority =
        string_option(get("roundingPriority"), "roundingPriority", &["auto", "morePrecision", "lessPrecision"], "")?
            .unwrap_or_else(|| "auto".into());
    let strip_if_integer =
        string_option(get("trailingZeroDisplay"), "trailingZeroDisplay", &["auto", "stripIfInteger"], "")?.as_deref()
            == Some("stripIfInteger");
    let fraction_default_max = if increment != 1 { fraction_default_min } else { fraction_default_max };
    let has_sd = !mnsd.is_undefined() || !mxsd.is_undefined();
    let has_fd = !mnfd.is_undefined() || !mxfd.is_undefined();
    let mut need_sd = true;
    let mut need_fd = true;
    if priority == "auto" {
        need_sd = has_sd;
        if need_sd || (!has_fd && notation == Notation::Compact) {
            need_fd = false;
        }
    }
    let (mut min_significant, mut max_significant) = (1, 21);
    if need_sd && has_sd {
        min_significant = number_option(mnsd, "minimumSignificantDigits", 1.0, 21.0)?.unwrap_or(1);
        max_significant =
            number_option(mxsd, "maximumSignificantDigits", min_significant as f64, 21.0)?.unwrap_or(21);
    }
    let (mut min_fraction, mut max_fraction) = (fraction_default_min, fraction_default_max);
    if need_fd && has_fd {
        let low = number_option(mnfd, "minimumFractionDigits", 0.0, 100.0)?;
        let high = number_option(mxfd, "maximumFractionDigits", 0.0, 100.0)?;
        match (low, high) {
            (None, Some(high)) => (min_fraction, max_fraction) = (fraction_default_min.min(high), high),
            (Some(low), None) => (min_fraction, max_fraction) = (low, fraction_default_max.max(low)),
            (Some(low), Some(high)) => {
                if low > high {
                    return Err(range_error("Computed minimumFractionDigits is larger than maximumFractionDigits"));
                }
                (min_fraction, max_fraction) = (low, high);
            }
            (None, None) => {}
        }
    }
    let kind = if !need_sd && !need_fd {
        (min_fraction, max_fraction, min_significant, max_significant) = (0, 0, 1, 2);
        Kind::More
    } else if priority == "auto" {
        if need_sd { Kind::Significant } else { Kind::Fraction }
    } else if priority == "morePrecision" {
        Kind::More
    } else {
        Kind::Less
    };
    if increment != 1 {
        if kind != Kind::Fraction {
            return Err(type_error("rounding type is not fraction-digits while roundingIncrement is specified"));
        }
        if max_fraction != min_fraction {
            return Err(range_error(
                "maximumFractionDigits and minimumFractionDigits are different while roundingIncrement is specified",
            ));
        }
    }
    let compact_long =
        string_option(get("compactDisplay"), "compactDisplay", &["short", "long"], "")?.as_deref() == Some("long");
    let grouping_default = if notation == Notation::Compact { "min2" } else { "auto" };
    let grouping = match get("useGrouping") {
        Value::Undefined => grouping_default.to_string(),
        Value::Bool(true) => "always".to_string(),
        value if !value.truthy() => "false".to_string(),
        value => match text(value)?.as_str() {
            "true" | "false" => grouping_default.to_string(),
            text @ ("min2" | "auto" | "always") => text.to_string(),
            _ => {
                return Err(range_error("useGrouping must be either true, false, \"min2\", \"auto\", or \"always\""));
            }
        },
    };
    let sign = match string_option(
        get("signDisplay"),
        "signDisplay",
        &["auto", "never", "always", "exceptZero", "negative"],
        "",
    )?
    .as_deref()
    {
        Some("never") => Sign::Never,
        Some("always") => Sign::Always,
        Some("exceptZero") => Sign::ExceptZero,
        Some("negative") => Sign::Negative,
        _ => Sign::Auto,
    };
    // `None`: the style's own minimum.
    let min_grouping = match grouping.as_str() {
        "false" => Some(0),
        "always" => Some(1),
        "min2" => Some(2),
        _ => None,
    };
    Ok(Settings {
        locale,
        digits: system(&nu).or_else(|| system("latn")).expect("latn digits"),
        arabic: ARABIC_SYSTEMS.iter().find(|(n, _, _)| *n == nu),
        style,
        currency: currency.unwrap_or_default(),
        display,
        accounting,
        unit: unit.unwrap_or_default(),
        unit_width,
        notation,
        compact_long,
        min_integer,
        rounding: Rounding {
            kind,
            min_fraction,
            max_fraction,
            min_significant,
            max_significant,
            increment,
            mode,
            strip_if_integer,
        },
        min_grouping,
        sign,
    })
}

/// A non-negative decimal: `digits` (no leading or trailing zeros; none for zero), the first of them at the power of
/// ten `mag`. A double also keeps ICU's quick approximation of it, which rounding to an increment other than 1 or 5
/// divides as it is (`1,743,679,603,481,221,800` for 1.743679603481222e18 to a multiple of 50).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Dec {
    digits: Vec<u8>,
    mag: i32,
    fast: Option<Box<Dec>>,
}

/// ICU's `DecimalQuantity::_setToDoubleFast`: the double scaled by a power of ten to about 16 digits and rounded to an
/// integer; `None` where ICU is exact from the start (integers below 2^53, the extreme exponents).
fn fast_digits(x: f64) -> Option<Dec> {
    const POWERS: [f64; 22] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19,
        1e20, 1e21,
    ];
    let mut n = x.abs();
    let exponent = ((n.to_bits() >> 52) & 0x7ff) as i32 - 0x3ff;
    if (exponent <= 52 && (n as i64) as f64 == n) || exponent == -1023 || exponent == 1024 {
        return None;
    }
    let fraction_length = ((52 - exponent) as f64 / std::f64::consts::LOG2_10) as i32;
    let mut i = fraction_length;
    if i >= 0 {
        while i >= 22 {
            n *= 1e22;
            i -= 22;
        }
        n *= POWERS[i as usize];
    } else {
        while i <= -22 {
            n /= 1e22;
            i += 22;
        }
        n /= POWERS[(-i) as usize];
    }
    let result = (n + 0.5).floor() as i64;
    if result == 0 {
        return None;
    }
    Some(Dec::from_integer(&result.to_string()).shifted(-fraction_length))
}

impl Dec {
    /// The shortest decimal that reads back as `x` (finite), as ICU takes a double: double-conversion's, which picks
    /// as JavaScript does where two are as short (932494202072852.2, not .3, for 932494202072852.25).
    fn from_f64(x: f64) -> Dec {
        let mut buffer = ryu_js::Buffer::new();
        let text = buffer.format(x.abs());
        let (mantissa, exponent) = text.split_once('e').unwrap_or((text, "0"));
        let point = mantissa.find('.').unwrap_or(mantissa.len()) as i32;
        let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
        let exponent: i32 = exponent.trim_start_matches('+').parse().unwrap_or(0);
        let exact = Dec { digits, mag: point - 1 + exponent, fast: None }.normalized();
        Dec { fast: fast_digits(x).map(Box::new), ..exact }
    }

    fn from_integer(text: &str) -> Dec {
        let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
        let mag = digits.len() as i32 - 1;
        Dec { digits, mag, fast: None }.normalized()
    }

    fn normalized(mut self) -> Dec {
        let lead = self.digits.iter().take_while(|d| **d == 0).count();
        self.digits.drain(..lead);
        self.mag -= lead as i32;
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        if self.digits.is_empty() {
            self.mag = 0;
        }
        self
    }

    fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    /// The power of ten of the last digit.
    fn low(&self) -> i32 {
        self.mag - self.digits.len() as i32 + 1
    }

    /// ICU's magnitude: zero's is 0.
    fn magnitude(&self) -> i32 {
        if self.is_zero() { 0 } else { self.mag }
    }

    fn digit(&self, power: i32) -> u8 {
        let at = self.mag - power;
        if at < 0 || at as usize >= self.digits.len() { 0 } else { self.digits[at as usize] }
    }

    fn shifted(&self, by: i32) -> Dec {
        if self.is_zero() {
            return self.clone();
        }
        Dec {
            digits: self.digits.clone(),
            mag: self.mag + by,
            fast: self.fast.as_ref().map(|f| Box::new(f.shifted(by))),
        }
    }

    fn is_integer(&self) -> bool {
        self.is_zero() || self.low() >= 0
    }

    /// The value rounded to a multiple of `step` × 10^`power` (`step` 1, 2, 5 or 25) in `mode`; `negative` is the
    /// sign, which the directed modes need.
    fn round(&self, power: i32, step: u32, mode: Mode, negative: bool) -> Dec {
        if self.is_zero() || (self.low() >= power && step == 1) {
            return Dec { fast: None, ..self.clone() };
        }
        // The part below 10^power, against half of it.
        let first = self.digit(power - 1);
        let rest = self.digits.iter().enumerate().any(|(i, d)| *d != 0 && self.mag - (i as i32) < power - 1);
        let fraction = match first.cmp(&5) {
            Ordering::Equal if !rest => Ordering::Equal,
            Ordering::Equal => Ordering::Greater,
            other => other,
        };
        let fraction_zero = first == 0 && !rest;
        // The digits from the first down to 10^power (zeros past the last).
        let kept: Vec<u8> = if self.mag >= power { (power..=self.mag).rev().map(|p| self.digit(p)).collect() } else { Vec::new() };
        let (half, exact, odd, quotient) = if step == 1 {
            let odd = kept.last().is_some_and(|d| d % 2 == 1);
            (fraction, fraction_zero, odd, None)
        } else {
            let whole = kept.iter().fold(BigUint::zero(), |acc, d| acc * 10u32 + *d as u32);
            let k = BigUint::from(step);
            let q = &whole / &k;
            let r = (&whole % &k).to_u32().unwrap_or(0);
            let half = match (2 * r).cmp(&step) {
                Ordering::Greater => Ordering::Greater,
                Ordering::Equal => if fraction_zero { Ordering::Equal } else { Ordering::Greater },
                Ordering::Less if 2 * r + 1 == step => fraction,
                Ordering::Less => Ordering::Less,
            };
            let odd = (&q % 2u32) == BigUint::from(1u32);
            (half, r == 0 && fraction_zero, odd, Some(q))
        };
        if exact {
            return Dec { fast: None, ..self.clone() };
        }
        let up = match mode {
            Mode::Expand => true,
            Mode::Trunc => false,
            Mode::Ceil => !negative,
            Mode::Floor => negative,
            _ => match half {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => match mode {
                    Mode::HalfExpand => true,
                    Mode::HalfTrunc => false,
                    Mode::HalfCeil => !negative,
                    Mode::HalfFloor => negative,
                    _ => odd,
                },
            },
        };
        match quotient {
            None => {
                let mut digits = kept;
                let mut mag = if digits.is_empty() { power } else { self.mag };
                if up {
                    if digits.is_empty() {
                        digits.push(1);
                        mag = power;
                    } else {
                        let mut i = digits.len();
                        loop {
                            if i == 0 {
                                digits.insert(0, 1);
                                mag += 1;
                                break;
                            }
                            i -= 1;
                            if digits[i] == 9 {
                                digits[i] = 0;
                            } else {
                                digits[i] += 1;
                                break;
                            }
                        }
                    }
                }
                Dec { digits, mag, fast: None }.normalized()
            }
            Some(q) => {
                let n = (q + if up { 1u32 } else { 0 }) * step;
                if n.is_zero() {
                    return Dec::default();
                }
                let text = n.to_str_radix(10);
                Dec { mag: text.len() as i32 - 1 + power, digits: text.bytes().map(|b| b - b'0').collect(), fast: None }
                    .normalized()
            }
        }
    }
}

impl Rounding {
    /// ICU's rounding of `value` (`RoundingImpl::apply`): the rounded value and the fraction digits to show at least.
    fn apply(&self, value: &Dec, negative: bool) -> (Dec, i32) {
        let (rounded, min_fraction) = match self.kind {
            Kind::Fraction if self.increment != 1 => {
                let (mut step, mut power) = (self.increment, -self.max_fraction);
                while step % 10 == 0 {
                    step /= 10;
                    power += 1;
                }
                // ICU divides a double's quick approximation by any increment but 5.
                let source = match &value.fast {
                    Some(fast) if self.increment != 5 => fast,
                    _ => value,
                };
                (source.round(power, step, self.mode, negative), self.min_fraction)
            }
            Kind::Fraction => (value.round(-self.max_fraction, 1, self.mode, negative), self.min_fraction),
            Kind::Significant => {
                let rounded =
                    value.round(value.magnitude() - self.max_significant + 1, 1, self.mode, negative);
                let shown = (-(rounded.magnitude() - self.min_significant + 1)).max(0);
                (rounded, shown)
            }
            Kind::More | Kind::Less => {
                let fraction_at = -self.max_fraction;
                let mut significant_at = value.magnitude() - self.max_significant + 1;
                let at = if self.kind == Kind::More { fraction_at.min(significant_at) } else { fraction_at.max(significant_at) };
                let rounded = value.round(at, 1, self.mode, negative);
                if !value.is_zero() && !rounded.is_zero() && rounded.mag != value.mag && fraction_at == significant_at {
                    significant_at += 1;
                }
                let fraction_shown = if self.min_fraction == 0 { i32::MAX } else { -self.min_fraction };
                let significant_shown = rounded.magnitude() - self.min_significant + 1;
                let shown = match (self.kind, significant_at <= fraction_at) {
                    (Kind::More, true) | (Kind::Less, false) => significant_shown,
                    _ => fraction_shown,
                };
                (rounded, (-(shown as i64)).max(0) as i32)
            }
        };
        let min_fraction = if self.strip_if_integer && rounded.is_integer() { 0 } else { min_fraction };
        (rounded, min_fraction)
    }

    /// ICU's `chooseMultiplierAndApply`: the value scaled by the power `multiplier` gives for its magnitude, rounded;
    /// redone with the next magnitude's multiplier when rounding carried into it (999.9 → 1K, not 1000).
    fn apply_scaled(&self, value: &Dec, negative: bool, multiplier: impl Fn(i32) -> i32) -> (Dec, i32, i32) {
        let magnitude = value.mag;
        let first = multiplier(magnitude);
        let (rounded, shown) = self.apply(&value.shifted(first), negative);
        if rounded.is_zero() || rounded.mag == magnitude + first {
            return (rounded, shown, first);
        }
        let next = multiplier(magnitude + 1);
        if next == first {
            return (rounded, shown, first);
        }
        let (rounded, shown) = self.apply(&value.shifted(next), negative);
        (rounded, shown, next)
    }
}

/// CLDR's plural operands of a formatted number.
struct Operands {
    /// The integer part's last 18 digits, as ICU takes them (so 10^30 counts as 0).
    i: u64,
    /// `n = 1`.
    one: bool,
    v: i32,
    e: i32,
}

impl Operands {
    fn of(value: &Dec, min_fraction: i32, e: i32) -> Operands {
        let mut i = 0u64;
        for power in (0..=value.magnitude().clamp(0, 17)).rev() {
            i = i * 10 + value.digit(power) as u64;
        }
        let v = if value.is_zero() { min_fraction } else { (-value.low()).max(0).max(min_fraction) };
        Operands { i, one: is_one(value), v, e }
    }
}

/// The plural category (an index into [`Plural`]) of CLDR's cardinal rules for the locales with data.
fn category(language: &str, o: &Operands) -> usize {
    const ONE: usize = 1;
    const FEW: usize = 3;
    const MANY: usize = 4;
    const OTHER: usize = 5;
    // ICU evaluates the rules on a double: past 2^53 the last digits are the double's.
    let i = o.i as f64;
    let i10 = (i % 10.0) as u64;
    let i100 = (i % 100.0) as u64;
    let i_is = |n: u64| i == n as f64;
    let millions = (o.e == 0 && i != 0.0 && i % 1_000_000.0 == 0.0 && o.v == 0) || !(0..=5).contains(&o.e);
    match language {
        "en" | "de" | "nl" | "sv" => {
            if i_is(1) && o.v == 0 { ONE } else { OTHER }
        }
        // ICU tries the categories in alphabetical order, so `many` (which a large exponent gives) comes first.
        "it" | "es" | "fr" | "pt" if millions => MANY,
        "it" if i_is(1) && o.v == 0 => ONE,
        "es" if o.one => ONE,
        "fr" | "pt" if i_is(0) || i_is(1) => ONE,
        "pl" => {
            if i_is(1) && o.v == 0 {
                ONE
            } else if o.v == 0 && (2..=4).contains(&i10) && !(12..=14).contains(&i100) {
                FEW
            } else if o.v == 0 && (!i_is(1) && i10 <= 1 || (5..=9).contains(&i10) || (12..=14).contains(&i100)) {
                MANY
            } else {
                OTHER
            }
        }
        "ru" => {
            if o.v == 0 && i10 == 1 && i100 != 11 {
                ONE
            } else if o.v == 0 && (2..=4).contains(&i10) && !(12..=14).contains(&i100) {
                FEW
            } else if o.v == 0 && (i10 == 0 || (5..=9).contains(&i10) || (11..=14).contains(&i100)) {
                MANY
            } else {
                OTHER
            }
        }
        _ => OTHER,
    }
}

fn pick(plural: &Plural, category: usize) -> &'static str {
    let t = plural[category];
    if t.is_empty() { plural[5] } else { t }
}

/// A template with its tokens replaced: `{n}`, `{c}`, `{-}`, `{+}`.
fn fill(template: &str, number: &str, currency: &str, minus: &str, plus: &str) -> String {
    let mut out = String::with_capacity(template.len() + number.len() + currency.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let (text, len) = if tail.starts_with("{n}") {
            (number, 3)
        } else if tail.starts_with("{c}") {
            (currency, 3)
        } else if tail.starts_with("{-}") {
            (minus, 3)
        } else if tail.starts_with("{+}") {
            (plus, 3)
        } else {
            ("{", 1)
        };
        out.push_str(text);
        rest = &tail[len..];
    }
    out.push_str(rest);
    out
}

/// ICU's currency spacing: a no-break space between a currency symbol and a digit next to it, unless the symbol's
/// character there is a symbol or separator.
fn spaced(template: &str, number: &str, symbol: &str) -> String {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_numeric());
    let plain = |c: Option<char>| c.is_some_and(|c| !SYMBOL_EDGES.contains(&c) && !c.is_whitespace());
    let mut t = template.to_string();
    if t.contains("{c}{n}") && plain(symbol.chars().last()) && digit(number.chars().next()) {
        t = t.replace("{c}{n}", "{c}\u{a0}{n}");
    }
    if t.contains("{n}{c}") && digit(number.chars().last()) && plain(symbol.chars().next()) {
        t = t.replace("{n}{c}", "{n}\u{a0}{c}");
    }
    t
}

/// The formatted amount for already canonicalized `tags` and read option `values` ([`NUMBER_FORMAT_OPTIONS`] order).
fn format(amount: &Amount, tags: &[String], values: &[Value]) -> JsResult<String> {
    let s = settings(tags, values)?;
    let locale = s.locale;
    let language = locale.tag.split('-').next().unwrap_or("");
    let (decimal, group, minus, plus) = match s.arabic {
        Some((_, symbols, _)) => (symbols[0], symbols[1], symbols[2], symbols[3]),
        None if s.style == Style::Currency && s.display != Display::Name => {
            (locale.symbols[8], locale.symbols[9], locale.symbols[2], locale.symbols[3])
        }
        None => (locale.symbols[0], locale.symbols[1], locale.symbols[2], locale.symbols[3]),
    };
    let (exponent_separator, exponent_minus) = match s.arabic {
        Some((_, symbols, _)) => (symbols[4], symbols[5]),
        None => (locale.symbols[4], locale.symbols[5]),
    };
    // The value, its sign, and whether it is NaN or infinite.
    let (value, negative, special) = match amount {
        Amount::Number(n) if n.is_nan() => (Dec::default(), false, Some(locale.symbols[7])),
        Amount::Number(n) if n.is_infinite() => (Dec::default(), *n < 0.0, Some(locale.symbols[6])),
        Amount::Number(n) => (Dec::from_f64(*n), n.is_sign_negative(), None),
        Amount::BigInt(n) => (Dec::from_integer(&n.magnitude().to_str_radix(10)), n.sign() == num_bigint::Sign::Minus, None),
    };
    let value = if s.style == Style::Percent { value.shifted(2) } else { value };
    let currency_compact = s.style == Style::Currency && s.display != Display::Name;
    let table = if currency_compact { 2 } else if s.compact_long { 1 } else { 0 };
    // Rounding and notation: the rounded value, fraction digits shown, exponent, and the compact power used.
    let mut exponent = None;
    let mut compact_power = None;
    let (rounded, min_fraction) = if special.is_some() {
        (Dec::default(), 0)
    } else {
        match s.notation {
            Notation::Standard => s.rounding.apply(&value, negative),
            Notation::Scientific | Notation::Engineering if value.is_zero() => {
                exponent = Some(0);
                s.rounding.apply(&value, negative)
            }
            Notation::Scientific | Notation::Engineering => {
                let interval = if s.notation == Notation::Engineering { 3 } else { 1 };
                let (r, shown, m) = s.rounding.apply_scaled(&value, negative, |magnitude| {
                    let shown = if interval == 1 { 1 } else { magnitude.rem_euclid(3) + 1 };
                    shown - magnitude - 1
                });
                exponent = Some(-m);
                (r, shown)
            }
            Notation::Compact if value.is_zero() => {
                compact_power = Some(0);
                s.rounding.apply(&value, negative)
            }
            Notation::Compact => {
                let shift = |magnitude: i32| -(locale.compact[table][magnitude.clamp(0, LAST_POWER) as usize].0 as i32);
                let (r, shown, m) = s.rounding.apply_scaled(&value, negative, shift);
                compact_power = Some((if r.is_zero() { 0 } else { r.mag }) - m);
                (r, shown)
            }
        }
    };
    let zero = special.map_or(rounded.is_zero(), |_| amount_is_nan(amount));
    // 0: no sign, 1: minus, 2: plus.
    let sign = match s.sign {
        Sign::Never => 0,
        Sign::Auto => usize::from(negative),
        Sign::Always => if negative { 1 } else { 2 },
        Sign::ExceptZero if zero => 0,
        Sign::ExceptZero => if negative { 1 } else { 2 },
        Sign::Negative => usize::from(negative && !zero),
    };
    // The digits.
    let block = match special {
        Some(text) => text.to_string(),
        None => {
            let mut out = String::new();
            let top = rounded.magnitude().max(0).max(s.min_integer - 1);
            // Each style's pattern has its grouping (en-IN groups accounting amounts by three).
            let grouping = locale.grouping[match s.style {
                _ if s.notation == Notation::Compact => 4,
                Style::Percent => 1,
                Style::Currency if s.display != Display::Name => if s.accounting { 3 } else { 2 },
                _ => 0,
            }];
            let (primary, secondary) = (grouping[0] as i32, grouping[1] as i32);
            let min_grouping = s.min_grouping.unwrap_or(grouping[2]) as i32;
            for power in (0..=top).rev() {
                out.push_str(s.digits[rounded.digit(power) as usize]);
                let at = power - primary;
                if min_grouping > 0 && at >= 0 && at % secondary == 0 && top - primary + 1 >= min_grouping {
                    out.push_str(group);
                }
            }
            let lowest = if rounded.is_zero() { -min_fraction } else { rounded.low().min(-min_fraction) };
            if lowest < 0 {
                out.push_str(decimal);
                for power in (lowest..0).rev() {
                    out.push_str(s.digits[rounded.digit(power) as usize]);
                }
            }
            if let Some(e) = exponent {
                out.push_str(exponent_separator);
                if e < 0 {
                    out.push_str(exponent_minus);
                }
                for d in e.unsigned_abs().to_string().bytes() {
                    out.push_str(s.digits[(d - b'0') as usize]);
                }
            }
            out
        }
    };
    // Compacted: the compact pattern around the digits.
    let compacted = compact_power
        .map(|p| &locale.compact[table][p.clamp(0, LAST_POWER) as usize])
        .filter(|(shift, _, _)| *shift > 0 && special.is_none());
    // The compact pattern's plural category is the compacted number's. A long name's is picked first, in ICU's
    // order: the whole number rounded as it is (`1,2 tys. dolary` for 1234 in Polish). NaN and infinity are `other`.
    let (category, name_category) = if special.is_some() {
        (5, 5)
    } else {
        let category = category(language, &Operands::of(&rounded, min_fraction, 0));
        let name_category = if let Some(e) = exponent {
            // Scientific: the whole number the mantissa stands for, with the exponent as CLDR's operand `e`.
            self::category(language, &Operands::of(&rounded.shifted(e), (min_fraction - e).max(0), e))
        } else if compact_power.is_some() {
            let (whole, shown) = s.rounding.apply(&value, negative);
            self::category(language, &Operands::of(&whole, shown, 0))
        } else {
            category
        };
        (category, name_category)
    };
    let styles = |index: usize| -> [&'static str; 3] {
        match s.arabic {
            Some((_, _, own)) if index < 4 => own[index],
            _ => locale.styles[index],
        }
    };
    let currency_data = || {
        let code = s.currency.as_str();
        match locale.currencies.binary_search_by(|(c, _, _, _)| (*c).cmp(code)) {
            Ok(i) => {
                let (_, symbol, narrow, names) = &locale.currencies[i];
                (symbol.to_string(), narrow.to_string(), names.map(|t| t.to_string()))
            }
            Err(_) => (code.to_string(), code.to_string(), locale.unknown_currency.map(|t| t.replace("{c}", code))),
        }
    };
    if let (Some((_, plural, exact)), true) = (compacted, currency_compact) {
        let (symbol, narrow, _) = currency_data();
        let symbol = match s.display {
            Display::Code => s.currency.clone(),
            Display::Narrow => narrow,
            _ => symbol,
        };
        let template = if !exact.is_empty() && is_one(&rounded) {
            *exact
        } else {
            pick(plural, category)
        };
        let template = spaced(template, &block, &symbol);
        let signed = match sign {
            1 => format!("{minus}{template}"),
            2 => format!("{plus}{template}"),
            _ => template,
        };
        return Ok(fill(&signed, &block, &symbol, minus, plus));
    }
    let number = match compacted {
        Some((_, plural, exact)) => {
            let template = if !exact.is_empty() && is_one(&rounded) {
                *exact
            } else {
                pick(plural, category)
            };
            fill(template, &block, "", minus, plus)
        }
        None => block,
    };
    Ok(match s.style {
        Style::Decimal => fill(styles(0)[sign], &number, "", minus, plus),
        Style::Percent if s.notation == Notation::Compact && s.arabic.is_none() => {
            fill(locale.styles[4][sign], &number, "", minus, plus)
        }
        Style::Percent => fill(styles(1)[sign], &number, "", minus, plus),
        Style::Currency if s.display == Display::Name => {
            let (_, _, names) = currency_data();
            let inner = fill(styles(0)[sign], &number, "", minus, plus);
            let name = &names[name_category];
            let name = if name.is_empty() { &names[5] } else { name };
            fill(name, &inner, "", minus, plus)
        }
        Style::Currency => {
            let (symbol, narrow, _) = currency_data();
            let symbol = match s.display {
                Display::Code => s.currency.clone(),
                Display::Narrow => narrow,
                _ => symbol,
            };
            let template = styles(if s.accounting { 3 } else { 2 })[sign];
            let template = spaced(template, &number, &symbol);
            fill(&template, &number, &symbol, minus, plus)
        }
        Style::Unit => {
            let inner = fill(styles(0)[sign], &number, "", minus, plus);
            fill(&unit_template(locale, &s.unit, s.unit_width, name_category, s.notation == Notation::Compact), &inner, "", minus, plus)
        }
    })
}

/// Exactly 1, which picks CLDR's explicit `1` compact pattern (ICU looks at the value, not the digits shown).
fn is_one(value: &Dec) -> bool {
    value.digits == [1] && value.mag == 0
}

fn amount_is_nan(amount: &Amount) -> bool {
    matches!(amount, Amount::Number(n) if n.is_nan())
}

/// A unit's template for a plural category: a simple unit's own, a compound's from its exceptions or its numerator's
/// wrapped in its denominator's text.
fn unit_template(locale: &NumberLocale, unit: &str, width: usize, category: usize, compact: bool) -> String {
    let index = |u: &str| UNITS.binary_search(&u).ok();
    if compact && unit == "percent" {
        return pick(&locale.percent_compact[width], category).to_string();
    }
    if let Some(i) = index(unit) {
        return pick(&locale.units[i][width], category).to_string();
    }
    if let Some((_, _, t)) = locale.per_exceptions.iter().find(|(u, w, _)| *u == unit && *w as usize == width) {
        return pick(t, category).to_string();
    }
    match unit.split_once("-per-").map(|(n, d)| (index(n), index(d))) {
        Some((Some(n), Some(d))) => {
            let (before, after) = locale.per[d][width];
            format!("{before}{}{after}", pick(&locale.units[n][width], category))
        }
        _ => "{n}".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(d: &Dec) -> String {
        if d.is_zero() {
            return "0".into();
        }
        let digits: String = d.digits.iter().map(|b| (b'0' + b) as char).collect();
        format!("{digits}e{}", d.low())
    }

    #[test]
    fn rounds_in_every_mode() {
        let x = Dec::from_f64(2.5);
        let cases = [
            (Mode::HalfExpand, "3e0"),
            (Mode::HalfEven, "2e0"),
            (Mode::HalfTrunc, "2e0"),
            (Mode::Ceil, "3e0"),
            (Mode::Floor, "2e0"),
            (Mode::Expand, "3e0"),
            (Mode::Trunc, "2e0"),
        ];
        for (mode, expected) in cases {
            assert_eq!(show(&x.round(0, 1, mode, false)), expected);
        }
        assert_eq!(show(&x.round(0, 1, Mode::HalfCeil, true)), "2e0");
        assert_eq!(show(&x.round(0, 1, Mode::HalfFloor, true)), "3e0");
        // 999.95 to one digit carries into a new magnitude; 1.26 to a multiple of 0.25 and 0.02.
        assert_eq!(show(&Dec::from_f64(999.95).round(-1, 1, Mode::HalfExpand, false)), "1e3");
        assert_eq!(show(&Dec::from_f64(1.26).round(-2, 25, Mode::HalfExpand, false)), "125e-2");
        assert_eq!(show(&Dec::from_f64(1.13).round(-2, 2, Mode::HalfEven, false)), "112e-2");
        assert_eq!(show(&Dec::from_f64(0.004).round(-2, 1, Mode::HalfExpand, false)), "0");
    }

    #[test]
    fn keeps_icus_quick_digits_of_a_double() {
        let x = Dec::from_f64(1.743679603481222e18);
        assert_eq!(show(&x), "1743679603481222e3");
        assert_eq!(show(x.fast.as_deref().unwrap()), "17436796034812218e2");
        // Integers below 2^53 are exact from the start.
        assert!(Dec::from_f64(9007199254740991.0).fast.is_none());
        // Of two shortest forms, JavaScript's.
        assert_eq!(show(&Dec::from_f64(932494202072852.25)), "9324942020728522e-1");
    }

    #[test]
    fn plural_categories() {
        let of = |x: f64, v: i32, e: i32| Operands::of(&Dec::from_f64(x), v, e);
        assert_eq!(category("en", &of(1.0, 0, 0)), 1);
        assert_eq!(category("en", &of(1.0, 2, 0)), 5);
        assert_eq!(category("fr", &of(1.5, 0, 0)), 1);
        assert_eq!(category("fr", &of(1e6, 0, 0)), 4);
        assert_eq!(category("fr", &of(0.000005983, 0, -6)), 4);
        assert_eq!(category("ru", &of(21.0, 0, 0)), 1);
        assert_eq!(category("ru", &of(22.0, 0, 0)), 3);
        assert_eq!(category("ru", &of(25.0, 0, 0)), 4);
        assert_eq!(category("ru", &of(2.5, 0, 0)), 5);
        assert_eq!(category("pl", &of(1234.0, 0, 0)), 3);
        assert_eq!(category("pl", &of(1200.0, 0, 0)), 4);
        assert_eq!(category("ja", &of(1.0, 0, 0)), 5);
    }
}
