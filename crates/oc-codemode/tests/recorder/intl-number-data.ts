// Generates src/stdlib/intl_number_data.rs, the number formatting data `Number`, `BigInt` and `Array`
// `toLocaleString` use (2.4.3, psychoscript 0.3.0), from the Intl.NumberFormat of the Bun that runs it (opencode 2.4.3
// runs Code Mode on Bun 1.4.4, whose ICU carries CLDR's data, under the Unicode license). Run with Bun 1.4.4:
//
//   bun run intl-number-data.ts > crates/oc-codemode/src/stdlib/intl_number_data.rs
//
// For the locales of intl-data.ts: the number symbols and grouping, the affixes of each style (positive, negative and
// with a plus sign), the compact patterns, currency symbols and long names, and unit patterns, each read from
// formatToParts and written as a template of literal text and the tokens `{n}` (the number), `{c}` (the currency),
// `{-}` (the minus sign) and `{+}` (the plus sign). Long names come one per plural category, which ocd picks with
// CLDR's rules (`number_format.rs`).
const LOCALES = [
  "en-US",
  "en-GB",
  "en-CA",
  "en-AU",
  "en-IN",
  "de-DE",
  "fr-FR",
  "fr-CA",
  "es-ES",
  "es-MX",
  "it-IT",
  "pt-BR",
  "nl-NL",
  "sv-SE",
  "pl-PL",
  "ja-JP",
  "zh-CN",
  "zh-TW",
  "ko-KR",
  "ru-RU",
  // Number formatting only (2.4.5 recording; dates format these as the nearest locale above).
  "de-AT",
  "de-CH",
  "fr-CH",
  "it-CH",
  "pt-PT",
  "zh-HK",
  "en-ZA",
]
const CATEGORIES = ["zero", "one", "two", "few", "many", "other"] as const
const UNITS = Intl.supportedValuesOf("unit")
const CURRENCIES = Intl.supportedValuesOf("currency")
const WIDTHS = ["short", "narrow", "long"] as const
const NUMERIC = new Set(["integer", "group", "decimal", "fraction", "exponentSeparator", "exponentMinusSign", "exponentInteger", "nan", "infinity"])

type Part = { type: string; value: string }
const fail = (message: string): never => {
  throw new Error(message)
}
/** The parts as a template: the number's parts become one `{n}`. */
const template = (parts: Array<Part>, names = false) => {
  let out = ""
  let numbers = 0
  let previous = false
  for (const p of parts) {
    const numeric = NUMERIC.has(p.type)
    if (numeric && !previous) {
      out += "{n}"
      numbers++
    }
    previous = numeric
    if (numeric) continue
    if (p.type === "currency" && !names) out += "{c}"
    else if (p.type === "minusSign") out += "{-}"
    else if (p.type === "plusSign") out += "{+}"
    else if (/[{}]/.test(p.value)) fail(`a brace in ${JSON.stringify(parts)}`)
    else out += p.value
  }
  if (numbers > 1) fail(`two numbers in ${JSON.stringify(parts)}`)
  return out
}
const formats = new Map<string, Intl.NumberFormat>()
const parts = (locale: string, value: number, options: Intl.NumberFormatOptions = {}) => {
  const key = locale + JSON.stringify(options)
  let format = formats.get(key)
  if (format === undefined) {
    if (formats.size > 5000) formats.clear()
    format = new Intl.NumberFormat(locale, options)
    formats.set(key, format)
  }
  return format.formatToParts(value) as Array<Part>
}
const value = (list: Array<Part>, type: string) => list.find((p) => p.type === type)?.value ?? fail(`no ${type} in ${JSON.stringify(list)}`)

/** Integer and fraction samples with the options that show them as they are. */
const INTEGERS = [0, 1, 2, 3, 4, 5, 6, 7, 11, 12, 14, 15, 21, 22, 25, 100, 101, 102, 111, 1000000]
const FRACTIONS = [0.5, 1.5, 2.5, 5.5, 0.1]
const WHOLE = { maximumFractionDigits: 0 }
const TENTHS = { minimumFractionDigits: 1, maximumFractionDigits: 1 }
const sampleCache = new Map<string, Array<[number, Intl.NumberFormatOptions, string]>>()
const samples = (locale: string, few = false) => {
  const key = locale + few
  if (sampleCache.has(key)) return sampleCache.get(key)!
  const out: Array<[number, Intl.NumberFormatOptions, string]> = []
  for (const n of INTEGERS) {
    const o = WHOLE
    out.push([n, o, new Intl.PluralRules(locale, o).select(n)])
  }
  for (const n of FRACTIONS) {
    const o = TENTHS
    out.push([n, o, new Intl.PluralRules(locale, o).select(n)])
  }
  // One sample of each category with each kind of digits is enough once the simple units agreed across all.
  const list = few ? out.filter(([n, o, c], i) => out.findIndex(([, o2, c2]) => c2 === c && o2 === o) === i) : out
  sampleCache.set(key, list)
  return list
}
/** Templates by plural category ("" when the locale has no such category), checked to agree across samples. */
const byCategory = (locale: string, what: string, options: Intl.NumberFormatOptions, few = false, below = Infinity) => {
  const found = new Map<string, string>()
  for (const [n, digits, category] of samples(locale, few)) {
    if (n >= below) continue
    const t = template(parts(locale, n, { ...options, ...digits }), options.currencyDisplay === "name")
    const seen = found.get(category)
    if (seen !== undefined && seen !== t) fail(`${locale} ${what}: ${category} gives ${seen} and ${t}`)
    found.set(category, t)
  }
  if (!found.has("other")) fail(`${locale} ${what}: no other`)
  return CATEGORIES.map((c) => found.get(c) ?? "")
}

const SC = /^\p{Sc}+$/u
/** A currency whose symbol is all currency symbols in this locale, so no spacing is inserted next to it. */
const plainCurrency = (locale: string) =>
  ["EUR", "USD", "GBP", "JPY", "INR", "KRW", "RUB", "AUD", "CAD", "MXN"].find((c) => SC.test(value(parts(locale, 1, { style: "currency", currency: c }), "currency"))) ??
  fail(`${locale}: no currency with a plain symbol`)

// Japanese, Chinese and Korean have compact patterns up to 10^19 (京); past the last, the last one's.
const POWERS = 20
const compact = (locale: string, options: Intl.NumberFormatOptions) => {
  // ICU picks the compact pattern by the plural category of the compacted number alone (`1,1 millier`, `2 mille`).
  const rules = new Intl.PluralRules(locale)
  const tenths = new Intl.PluralRules(locale, TENTHS)
  const select = (scaled: number, _shift: number) => rules.select(scaled)
  const powers = Array.from({ length: POWERS }, (_, power) => {
    // Twice the power, as a compacted 1 may show no number (French `mille`).
    const first = parts(locale, 2 * 10 ** power, { notation: "compact", ...options })
    const digits = first.filter((p) => p.type === "integer").map((p) => p.value).join("")
    const shift = first.some((p) => p.type === "compact") ? power - (digits.length - 1) : 0
    if (!first.some((p) => p.type === "compact") && digits !== String(2 * 10 ** power)) fail(`${locale} ${power}: ${digits}`)
    const found = new Map<string, string>()
    const base = 10 ** (power - shift)
    // A pattern for exactly 1 (CLDR's count="1", French `mille`) is ICU's choice for a compacted 1, before the rules.
    let exact = ""
    const whole = [1, 2, 3, 4, 5, 6, 7, 8, 9].flatMap((m) => [0, 1, 2, 5, 11, 12, 14, 21, 22].map((j) => base * m + j))
    const fractions = base === 1 ? [1.5, 2.5, 1.1, 2.1, 2.2, 1.2, 1.4, 2.4, 5.5] : []
    const scaledSamples = [...whole, ...fractions].filter((scaled) => scaled < base * 10 && (base > 1 || scaled < 10))
    for (const scaled of scaledSamples) {
      const n = Number(`${scaled}e${shift}`)
      const t = template(parts(locale, n, { notation: "compact", ...options }))
      if (scaled === 1 && shift > 0) {
        exact = t
        continue
      }
      const category = select(scaled, shift)
      const seen = found.get(category)
      if (seen !== undefined && seen !== t) fail(`${locale} compact ${power}: ${category} gives ${seen} and ${t}`)
      found.set(category, t)
    }
    // Fractions shown at every power (`82,5 миллиона` is `other` in Russian).
    for (const scaled of [1, 2, 5].map((m) => base * m + 0.5)) {
      const t = template(parts(locale, Number(`${scaled}e${shift}`), { notation: "compact", ...options, ...TENTHS }))
      const category = tenths.select(scaled)
      const seen = found.get(category)
      if (seen !== undefined && seen !== t) fail(`${locale} compact ${power}: ${category} gives ${seen} and ${t}`)
      found.set(category, t)
    }
    return [shift, found, exact] as const
  })
  // The powers that divide alike share their pattern: a category seen at one is the others' too (French `billion`
  // for a 1 at 10^30).
  return powers.map(([shift, found, exact]) => {
    const merged = new Map(found)
    for (const [other, more] of powers) if (other === shift) for (const [c, t] of more) if (!merged.has(c)) merged.set(c, t)
    if (!merged.has("other")) fail(`${locale} compact: no other`)
    const one = merged.get(select(1, shift)) ?? merged.get("other")!
    return [shift, CATEGORIES.map((c) => merged.get(c) ?? ""), exact === one ? "" : exact] as const
  })
}

/** Positive, negative and plus-signed templates. */
const styleOf = (locale: string, options: Intl.NumberFormatOptions) => [
  template(parts(locale, 1, options)),
  template(parts(locale, -1, options)),
  template(parts(locale, 1, { ...options, signDisplay: "always" })),
]

const rust = (s: string) => JSON.stringify(s)
const arr = (list: ReadonlyArray<string>) => `[${list.map(rust).join(", ")}]`

const UNICODE_LICENSE = `// UNICODE LICENSE V3
//
// COPYRIGHT AND PERMISSION NOTICE
//
// Copyright © 1991-2024 Unicode, Inc.
//
// NOTICE TO USER: Carefully read the following legal agreement. BY
// DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
// SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
// TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
// DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of data files and any associated documentation (the "Data Files") or
// software and any associated documentation (the "Software") to deal in the
// Data Files or Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, and/or sell
// copies of the Data Files or Software, and to permit persons to whom the
// Data Files or Software are furnished to do so, provided that either (a)
// this copyright and permission notice appear with all copies of the Data
// Files or Software, or (b) this copyright and permission notice appear in
// associated Documentation.
//
// THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
// KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
// THIRD PARTY RIGHTS.
//
// IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
// BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
// OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
// WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
// ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
// FILES OR SOFTWARE.
//
// Except as contained in this notice, the name of a copyright holder shall
// not be used in advertising or otherwise to promote the sale, use or other
// dealings in these Data Files or Software without prior written
// authorization of the copyright holder.
//
// SPDX-License-Identifier: Unicode-3.0`

const out: Array<string> = []
out.push("// @generated by tests/recorder/intl-number-data.ts from Bun 1.4.4's Intl (ICU with CLDR data). Do not edit; regenerate.")
out.push("//")
out.push("// The symbols, patterns and names are Unicode CLDR data, used under the Unicode License v3:")
out.push("//")
out.push(UNICODE_LICENSE)
out.push("#![allow(clippy::all)]")
out.push("")
out.push("/// Templates by plural category: zero, one, two, few, many, other (`\"\"`: the locale has no such category).")
out.push("pub type Plural = [&'static str; 6];")
out.push("")
out.push("pub struct NumberLocale {")
out.push("    pub tag: &'static str,")
out.push("    /// Decimal, group, minus, plus, exponent separator, exponent minus, infinity, NaN, and the decimal and group")
out.push("    /// separators of currency amounts.")
out.push("    pub symbols: [&'static str; 10],")
out.push("    /// Decimal, percent, currency, accounting and compact numbers: the primary and secondary group sizes, and the")
out.push("    /// digits `useGrouping: \"auto\"` needs before it groups.")
out.push("    pub grouping: [[u8; 3]; 5],")
out.push("    /// Decimal, percent, currency, accounting and compact percent: [positive, negative, plus].")
out.push("    pub styles: [[&'static str; 3]; 5],")
out.push(`    /// Compact short, compact long and compact currency, by power of ten 0..${POWERS}: the power the number is divided by`)
out.push("    /// (0: not compacted), the templates, and the template of a compacted 1 when it is not its category's.")
out.push(`    pub compact: [[(u8, Plural, &'static str); ${POWERS}]; 3],`)
out.push("    /// Currencies sorted by code: code, symbol, narrow symbol, long-name templates.")
out.push("    pub currencies: &'static [(&'static str, &'static str, &'static str, Plural)],")
out.push("    /// The long-name templates of a currency without data, `{c}` standing for its code.")
out.push("    pub unknown_currency: Plural,")
out.push("    /// Each unit of `UNITS`: [short, narrow, long] templates.")
out.push("    pub units: &'static [[Plural; 3]],")
out.push("    /// The percent unit's [short, narrow, long] templates in compact notation.")
out.push("    pub percent_compact: [Plural; 3],")
out.push("    /// Each unit of `UNITS` as the denominator of a compound unit: [short, narrow, long] text before and after the")
out.push("    /// numerator's template.")
out.push("    pub per: &'static [[(&'static str, &'static str); 3]],")
out.push("    /// Compound units whose templates are not the numerator's wrapped: (unit, width, templates).")
out.push("    pub per_exceptions: &'static [(&'static str, u8, Plural)],")
out.push("}")
out.push("")
out.push(`/// The simple units ECMA-402 sanctions, sorted.`)
out.push(`pub static UNITS: [&str; ${UNITS.length}] = ${arr(UNITS)};`)
// Currency digits are the same in every locale.
const digits = CURRENCIES.map((c) => [c, new Intl.NumberFormat("en-US", { style: "currency", currency: c }).resolvedOptions().maximumFractionDigits] as const).filter(([, d]) => d !== 2)
out.push(`/// Currencies whose amounts do not have two fraction digits, sorted.`)
out.push(`pub static CURRENCY_DIGITS: &[(&str, u8)] = &[${digits.map(([c, d]) => `(${rust(c)}, ${d})`).join(", ")}];`)

// Numbering systems: the digits, and for arab and arabext (whose symbols and affixes are their own whatever the
// locale), en-US's symbols and decimal and percent affixes.
const systems = Intl.supportedValuesOf("numberingSystem").map((nu) => {
  const list = parts(`en-US-u-nu-${nu}`, 1234567890, { useGrouping: false })
  const text = list.map((p) => p.value).join("")
  const chars = [...text]
  if (chars.length !== 10) fail(`${nu}: ${text}`)
  const ordered = [chars[9], ...chars.slice(0, 9)]
  return [nu, ordered] as const
})
out.push(`/// Numbering systems and their digits 0 to 9, sorted.`)
out.push(`pub static NUMBERING_SYSTEMS: &[(&str, [&str; 10])] = &[${systems.map(([nu, d]) => `(${rust(nu)}, ${arr(d)})`).join(", ")}];`)
/** The exponent's minus sign with any marks around it: the text between the separator and the exponent's digits. */
const exponentMinus = (sci: Array<Part>) => {
  const from = sci.findIndex((p) => p.type === "exponentSeparator")
  const to = sci.findIndex((p) => p.type === "exponentInteger")
  return sci.slice(from + 1, to).map((p) => p.value).join("")
}
const ownSymbols = (tag: string) => {
  const p = parts(tag, -1234567.5, { useGrouping: "always" })
  const sci = parts(tag, 0.00125, { notation: "scientific" })
  return [value(p, "decimal"), value(p, "group"), value(p, "minusSign"), value(parts(tag, 1, { signDisplay: "always" }), "plusSign"), value(sci, "exponentSeparator"), exponentMinus(sci)]
}
out.push(`/// arab and arabext: decimal, group, minus, plus, exponent separator and minus; then the decimal, percent, currency`)
out.push(`/// and accounting styles as \`NumberLocale::styles\`.`)
out.push(`pub static ARABIC_SYSTEMS: &[(&str, [&str; 6], [[&str; 3]; 4])] = &[${["arab", "arabext"]
  .map((nu) => {
    const tag = `en-US-u-nu-${nu}`
    const styles = [{}, { style: "percent" }, { style: "currency", currency: "EUR" }, { style: "currency", currency: "EUR", currencySign: "accounting" }] as const
    return `(${rust(nu)}, ${arr(ownSymbols(tag))}, [${styles.map((o) => arr(styleOf(tag, o as Intl.NumberFormatOptions))).join(", ")}])`
  })
  .join(", ")}];`)
out.push("")

out.push("pub static LOCALES: &[NumberLocale] = &[")
let exceptions = 0
// The first and last characters of currency symbols that are symbols or separators (Unicode S and Z): ICU puts no
// space between those and a digit.
const edges = new Set<string>()
for (const locale of LOCALES) {
  const main = parts(locale, -1234567.5, { useGrouping: "always" })
  const sci = parts(locale, 0.00125, { notation: "scientific" })
  const money = parts(locale, 1234567.5, { style: "currency", currency: "EUR", useGrouping: "always" })
  const symbols = [
    value(main, "decimal"),
    value(main, "group"),
    value(main, "minusSign"),
    value(parts(locale, 1, { signDisplay: "always" }), "plusSign"),
    value(sci, "exponentSeparator"),
    exponentMinus(sci),
    value(parts(locale, Infinity), "infinity"),
    value(parts(locale, NaN), "nan"),
    value(money, "decimal"),
    value(money, "group"),
  ]
  // Grouping can differ by style (en-IN groups accounting amounts by three). Compact numbers are measured past the
  // last compact power; they take the decimal minimum.
  const groupings = (
    [[{}, 1], [{ style: "percent" }, 1], [{ style: "currency", currency: "EUR" }, 1], [{ style: "currency", currency: "EUR", currencySign: "accounting" }, 1], [{ notation: "compact" }, 1e20]] as Array<[Intl.NumberFormatOptions, number]>
  ).map(([o, scale]) => {
    const groups = parts(locale, 1234567890 * scale, { ...o, useGrouping: "always" }).filter((p) => p.type === "integer").map((p) => p.value.length)
    const primary = groups[groups.length - 1]!
    const secondary = groups[groups.length - 2]!
    const unit = o.style === "percent" ? 0.01 : 1
    let minimum = parts(locale, 10 ** primary * unit, o).some((p) => p.type === "group") ? 1 : 2
    if (scale === 1 && minimum === 2 && !parts(locale, 10 ** (primary + 1) * unit, o).some((p) => p.type === "group")) fail(`${locale}: grouping`)
    return [primary, secondary, minimum]
  })
  groupings[4]![2] = groupings[0]![2]!
  const grouping = groupings.map((g) => `[${g.join(", ")}]`)
  const currency = plainCurrency(locale)
  const styles = [
    styleOf(locale, {}),
    styleOf(locale, { style: "percent" }),
    styleOf(locale, { style: "currency", currency }),
    styleOf(locale, { style: "currency", currency, currencySign: "accounting" }),
    // Percentages in compact notation have affixes of their own (`0 %` in es-MX, whose plain ones are `0%`).
    styleOf(locale, { style: "percent", notation: "compact" }),
  ]
  const compacts = [
    compact(locale, { compactDisplay: "short" }),
    compact(locale, { compactDisplay: "long" }),
    compact(locale, { style: "currency", currency }),
  ]
  const currencies = CURRENCIES.map((code) => {
    const symbol = value(parts(locale, 1, { style: "currency", currency: code }), "currency")
    const narrow = value(parts(locale, 1, { style: "currency", currency: code, currencyDisplay: "narrowSymbol" }), "currency")
    const names = byCategory(locale, code, { style: "currency", currency: code, currencyDisplay: "name" })
    return [code, symbol, narrow, names] as const
  })
  for (const [, symbol, narrow] of currencies)
    for (const text of [symbol, narrow]) {
      const chars = [...text]
      for (const c of [chars[0]!, chars[chars.length - 1]!]) if (/[\p{S}\p{Z}]/u.test(c)) edges.add(c)
    }
  // "QQQ" is no currency: its long name is its code.
  const unknown = byCategory(locale, "QQQ", { style: "currency", currency: "QQQ", currencyDisplay: "name" }).map((t) => t.replaceAll("QQQ", "{c}"))
  const known = currencies.filter(([code, symbol, narrow, names]) => !(symbol === code && narrow === code && names.join("|") === unknown.map((t) => t.replaceAll("{c}", code)).join("|")))
  const units = UNITS.map((unit) => WIDTHS.map((w) => byCategory(locale, unit, { style: "unit", unit, unitDisplay: w })))
  // The percent unit has patterns of its own in compact notation (`1,5%` narrow in fr-CA, whose plain one is `1,5 %`).
  const percentCompact = WIDTHS.map((w) => byCategory(locale, "percent", { style: "unit", unit: "percent", unitDisplay: w, notation: "compact" }, false, 1000))
  // A compound unit's templates are its numerator's, wrapped in text that depends on the denominator.
  const per = UNITS.map((den) =>
    WIDTHS.map((w, wi) => {
      const sample = byCategory(locale, `byte-per-${den}`, { style: "unit", unit: `byte-per-${den}`, unitDisplay: w })
      const numerator = units[UNITS.indexOf("byte")]![wi]!
      const other = sample[5]!
      const at = other.indexOf(numerator[5]!)
      return at < 0 ? (["", ""] as const) : ([other.slice(0, at), other.slice(at + numerator[5]!.length)] as const)
    }),
  )
  const perExceptions: Array<string> = []
  UNITS.forEach((num, ni) =>
    UNITS.forEach((den, di) => {
      if (num === den) return
      WIDTHS.forEach((w, wi) => {
        const actual = byCategory(locale, `${num}-per-${den}`, { style: "unit", unit: `${num}-per-${den}`, unitDisplay: w }, true)
        const [before, after] = per[di]![wi]!
        const wrapped = units[ni]![wi]!.map((t, ci) => (t === "" ? "" : before + t + after))
        // A category the numerator lacks reads as `other`.
        const expected = actual.map((t, ci) => (t === "" ? "" : wrapped[ci] || wrapped[5]!))
        if (expected.join("|") !== actual.join("|")) perExceptions.push(`(${rust(`${num}-per-${den}`)}, ${wi}, ${arr(actual)})`)
      })
    }),
  )
  exceptions += perExceptions.length
  out.push("    NumberLocale {")
  out.push(`        tag: ${rust(locale)},`)
  out.push(`        symbols: ${arr(symbols)},`)
  out.push(`        grouping: [${grouping.join(", ")}],`)
  out.push(`        styles: [${styles.map(arr).join(", ")}],`)
  out.push(`        compact: [${compacts.map((c) => `[${c.map(([shift, t, exact]) => `(${shift}, ${arr(t)}, ${rust(exact)})`).join(", ")}]`).join(", ")}],`)
  out.push(`        currencies: &[${known.map(([c, s, n, names]) => `(${rust(c)}, ${rust(s)}, ${rust(n)}, ${arr(names)})`).join(", ")}],`)
  out.push(`        unknown_currency: ${arr(unknown)},`)
  out.push(`        units: &[${units.map((u) => `[${u.map(arr).join(", ")}]`).join(", ")}],`)
  out.push(`        percent_compact: [${percentCompact.map(arr).join(", ")}],`)
  out.push(`        per: &[${per.map((p) => `[${p.map(([a, b]) => `(${rust(a)}, ${rust(b)})`).join(", ")}]`).join(", ")}],`)
  out.push(`        per_exceptions: &[${perExceptions.join(", ")}],`)
  out.push("    },")
}
out.push("];")
out.push("")
out.push(`/// ${"The characters at the edge of a currency symbol that keep it from a digit without a space, sorted."}`)
out.push(`pub static SYMBOL_EDGES: &[char] = &[${[...edges].sort().map((c) => `'${c === "'" ? "\\'" : c}'`).join(", ")}];`)
console.log(out.join("\n"))
console.error(`${exceptions} compound unit exceptions`)
