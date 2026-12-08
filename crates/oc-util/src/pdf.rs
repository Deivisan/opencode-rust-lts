//! `core/src/pdf.ts` (2.4.6, #68911): whether a PDF can only be opened with a password.
//! Permissions-only encryption (an empty open password) opens without one, so only the open
//! password counts; a PDF this cannot parse is assumed to open. The parser works on the raw
//! bytes as latin1 text, exactly like the upstream `Buffer.toString("latin1")` view.

use md5::Digest as _;
use sha2::Digest as _;

/// The standard security handler's password padding; it also stands for an empty password.
const PADDING: [u8; 32] = [
    0x28, 0xbf, 0x4e, 0x5e, 0x4e, 0x75, 0x8a, 0x41, 0x64, 0x00, 0x4e, 0x56, 0xff, 0xfa, 0x01, 0x08, 0x2e, 0x2e, 0x00,
    0xb6, 0xd0, 0x68, 0x3e, 0x80, 0x2f, 0x0c, 0xa9, 0xfe, 0x64, 0x53, 0x69, 0x7a,
];

/// `Uint8Array.subarray`: clamped to the slice, empty when `start` is past the end.
fn subarray(bytes: &[u8], start: usize, end: usize) -> &[u8] {
    if start >= bytes.len() {
        return &[];
    }
    &bytes[start..end.min(bytes.len())]
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return if needle.is_empty() { Some(0) } else { None };
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Whether `bytes` need a password to open (`Pdf.needsPassword`).
pub fn needs_password(bytes: &[u8]) -> bool {
    if find_subslice(bytes, b"/Encrypt").is_none() {
        return false;
    }
    let Some(encrypt) = encrypt_dictionary(bytes) else { return false };
    // Public-key handlers open only with the recipient's certificate.
    if let Some(Value::Name(filter)) = dict_get(&encrypt, "Filter") {
        if filter != "/Standard" {
            return true;
        }
    }
    let Ok(revision) = number_of(&encrypt, "R") else { return false };
    let (Some(owner), Some(user)) = (bytes_of(&encrypt, "O"), bytes_of(&encrypt, "U")) else {
        return false;
    };
    if revision >= 5.0 {
        return hardened(subarray(user, 32, 40), revision).as_slice() != subarray(user, 0, 32);
    }
    let id = last_value(bytes, "ID");
    let first: &[u8] = match &id {
        Some(Value::Array(items)) => match items.first() {
            Some(Value::Bytes(first)) => first,
            _ => &[],
        },
        _ => &[],
    };
    let version = dict_get(&encrypt, "V");
    let length = dict_get(&encrypt, "Length");
    let key_len = if matches!(version, Some(Value::Number(v)) if *v == 4.0) {
        16.0
    } else if revision == 2.0 || !matches!(length, Some(Value::Number(_))) {
        5.0
    } else {
        number_of(&encrypt, "Length").unwrap_or(0.0) / 8.0
    };
    let metadata = !matches!(dict_get(&encrypt, "EncryptMetadata"), Some(Value::Bool(false)));
    let key = file_key(owner, dict_get(&encrypt, "P"), first, revision, key_len, metadata);
    if revision == 2.0 {
        return rc4(&key, &PADDING).as_slice() != subarray(user, 0, 32);
    }
    let mut check = md5_of(&[&PADDING, first]);
    for round in 0..20u8 {
        let xored: Vec<u8> = key.iter().map(|byte| byte ^ round).collect();
        check = rc4(&xored, &check);
    }
    check.as_slice() != subarray(user, 0, 16)
}

fn number_of(dict: &[(String, Value)], key: &str) -> Result<f64, ()> {
    match dict_get(dict, key) {
        Some(Value::Number(number)) => Ok(*number),
        _ => Err(()),
    }
}

fn bytes_of<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a [u8]> {
    match dict_get(dict, key) {
        Some(Value::Bytes(bytes)) => Some(bytes),
        _ => None,
    }
}

/// Algorithm 2 of ISO 32000-1, for the empty password.
fn file_key(owner: &[u8], permissions: Option<&Value>, id: &[u8], revision: f64, length: f64, metadata: bool) -> Vec<u8> {
    let permissions = match permissions {
        Some(Value::Number(number)) => js_int32(*number),
        _ => 0,
    }
    .to_le_bytes();
    let mut parts: Vec<&[u8]> = vec![&PADDING, subarray(owner, 0, 32), &permissions, id];
    if revision >= 4.0 && !metadata {
        parts.push(&[0xff, 0xff, 0xff, 0xff]);
    }
    let take = |digest: &[u8]| subarray(digest, 0, subarray_len(length)).to_vec();
    let key = take(&md5_of(&parts));
    if revision < 3.0 {
        return key;
    }
    let mut key = key;
    for _ in 0..50 {
        key = take(&md5_of(&[&key]));
    }
    key
}

/// `Buffer.subarray(0, length)` with a floating length: truncation toward zero, clamped.
fn subarray_len(length: f64) -> usize {
    if !(length > 0.0) { 0 } else { length as usize }
}

/// JS `number | 0` (ToInt32) for the permissions word.
fn js_int32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    let wrapped = value.trunc() % 4294967296.0;
    let wrapped = if wrapped < 0.0 { wrapped + 4294967296.0 } else { wrapped };
    wrapped as u32 as i32
}

fn md5_of(parts: &[&[u8]]) -> Vec<u8> {
    let mut hasher = md5::Md5::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

/// The AES-256 password hash for the empty password: plain SHA-256 at revision 5, algorithm 2.B
/// of ISO 32000-2 at 6.
fn hardened(salt: &[u8], revision: f64) -> Vec<u8> {
    let mut key = sha2::Sha256::digest(salt).to_vec();
    if revision == 5.0 {
        return key;
    }
    let mut last: i32 = 0;
    let mut round: i32 = 0;
    while round < 64 || last > round - 32 {
        let repeated: Vec<u8> = key.iter().copied().cycle().take(key.len() * 64).collect();
        let encrypted = aes128_cbc_no_padding(&key[..16], &key[16..32], &repeated);
        let sum: usize = encrypted[..16].iter().map(|&byte| byte as usize).sum();
        key = match sum % 3 {
            0 => sha2::Sha256::digest(&encrypted).to_vec(),
            1 => sha2::Sha384::digest(&encrypted).to_vec(),
            _ => sha2::Sha512::digest(&encrypted).to_vec(),
        };
        last = encrypted.last().copied().unwrap_or(0) as i32;
        round += 1;
    }
    key[..32].to_vec()
}

fn aes128_cbc_no_padding(key: &[u8], iv: &[u8], data: &[u8]) -> Vec<u8> {
    use cipher::{BlockEncryptMut, KeyIvInit};
    cbc::Encryptor::<aes::Aes128>::new_from_slices(key, iv)
        .expect("aes-128 key and iv")
        .encrypt_padded_vec_mut::<cipher::block_padding::NoPadding>(data)
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    if key.is_empty() {
        // Upstream indexes `key[i % 0]` here and produces garbage that never matches; mirror the
        // outcome (no match) without the undefined behavior.
        return vec![0; data.len()];
    }
    let mut state: [u8; 256] = core::array::from_fn(|index| index as u8);
    let (mut i, mut j) = (0usize, 0usize);
    while i < 256 {
        j = (j + state[i] as usize + key[i % key.len()] as usize) & 255;
        state.swap(i, j);
        i += 1;
    }
    let mut out = Vec::with_capacity(data.len());
    let (mut i, mut j) = (0usize, 0usize);
    for &byte in data {
        i = (i + 1) & 255;
        j = (j + state[i] as usize) & 255;
        state.swap(i, j);
        out.push(byte ^ state[(state[i] as usize + state[j] as usize) & 255]);
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
enum Value {
    /// A name token, keeping its slash (upstream strings).
    Name(String),
    Number(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    Dict(Vec<(String, Value)>),
    Array(Vec<Value>),
    Ref { obj: f64, generation: f64 },
    /// A token that parsed but has no value upstream (`{ value: undefined }`).
    Undefined,
}

/// JS `Map.get`: the last value set under the key.
fn dict_get<'a>(dict: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    dict.iter().rev().find(|(name, _)| name == key).map(|(_, value)| value)
}

/// JS number-to-string for the object-reference search: plain integers print without a fraction.
fn format_number(value: f64) -> String {
    if value.is_finite() && value.trunc() == value && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// The newest trailer's `/Encrypt` entry, either the dictionary itself or a reference to its
/// object. The encryption dictionary is never in an object stream, so it is found as plain text.
fn encrypt_dictionary(text: &[u8]) -> Option<Vec<(String, Value)>> {
    match last_value(text, "Encrypt")? {
        Value::Dict(dict) => Some(dict),
        Value::Ref { obj, generation } => {
            let end = object_end(text, &format_number(obj), &format_number(generation))?;
            match parse(text, end) {
                Some((Value::Dict(dict), _)) => Some(dict),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The end of the last `{obj} {generation} obj` header (upstream regex with a digit lookbehind
/// and an alphanumeric lookahead after `obj`).
fn object_end(text: &[u8], obj: &str, generation: &str) -> Option<usize> {
    let (obj, generation) = (obj.as_bytes(), generation.as_bytes());
    let mut found = None;
    let mut pos = 0usize;
    while pos < text.len() {
        let Some(relative) = find_subslice(&text[pos..], obj) else { break };
        let start = pos + relative;
        pos = start + 1;
        if start > 0 && text[start - 1].is_ascii_digit() {
            continue;
        }
        let mut at = start + obj.len();
        let spaced = at;
        while at < text.len() && is_js_space(text[at]) {
            at += 1;
        }
        if at == spaced || !text[at..].starts_with(generation) {
            continue;
        }
        at += generation.len();
        let spaced = at;
        while at < text.len() && is_js_space(text[at]) {
            at += 1;
        }
        if at == spaced || !text[at..].starts_with(b"obj") {
            continue;
        }
        at += 3;
        if at < text.len() && text[at].is_ascii_alphanumeric() {
            continue;
        }
        found = Some(at);
        pos = at;
    }
    found
}

/// The value after the last `/{key}` not followed by `[A-Za-z0-9#]`.
fn last_value(text: &[u8], key: &str) -> Option<Value> {
    let needle = format!("/{key}");
    let needle = needle.as_bytes();
    let mut found = None;
    let mut pos = 0usize;
    while pos < text.len() {
        let Some(relative) = find_subslice(&text[pos..], needle) else { break };
        let start = pos + relative;
        pos = start + 1;
        let after = start + needle.len();
        if after < text.len() && (text[after].is_ascii_alphanumeric() || text[after] == b'#') {
            continue;
        }
        found = Some(after);
    }
    parse(text, found?).map(|(value, _)| value)
}

/// JS `\s` over latin1 bytes: tab, LF, VT, FF, CR, space and NBSP.
fn is_js_space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ' | 0xa0)
}

/// PDF whitespace for `skip`: NUL, tab, LF, FF, CR, space.
fn is_pdf_space(byte: u8) -> bool {
    matches!(byte, 0x00 | b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

fn skip(text: &[u8], start: usize) -> usize {
    let mut at = start;
    while at < text.len() {
        if is_pdf_space(text[at]) {
            at += 1;
            continue;
        }
        if text[at] != b'%' {
            return at;
        }
        while at < text.len() && text[at] != b'\n' && text[at] != b'\r' {
            at += 1;
        }
    }
    at
}

/// Reads the PDF object at `start`; names keep their slash, and anything unknown is `None`.
fn parse(text: &[u8], start: usize) -> Option<(Value, usize)> {
    let index = skip(text, start);
    let char = *text.get(index)?;
    if text[index..].starts_with(b"<<") {
        let mut map = Vec::new();
        let mut at = skip(text, index + 2);
        while at < text.len() && !text[at..].starts_with(b">>") {
            let (Value::Name(key), key_end) = parse(text, at)? else { return None };
            let Some(key) = key.strip_prefix('/') else { return None };
            let (value, value_end) = parse(text, key_end)?;
            map.push((key.to_string(), value));
            at = skip(text, value_end);
        }
        return Some((Value::Dict(map), at + 2));
    }
    if char == b'<' {
        let relative = text[index..].iter().position(|&byte| byte == b'>')?;
        let end = index + relative;
        let mut hex: Vec<u8> = text[index + 1..end].iter().copied().filter(|byte| byte.is_ascii_hexdigit()).collect();
        if hex.len() % 2 == 1 {
            hex.push(b'0');
        }
        let bytes = hex.chunks_exact(2).map(|pair| (hex_value(pair[0]) << 4) | hex_value(pair[1])).collect();
        return Some((Value::Bytes(bytes), end + 1));
    }
    if char == b'(' {
        return literal(text, index);
    }
    if char == b'[' {
        let mut items = Vec::new();
        let mut at = skip(text, index + 1);
        while at < text.len() && text[at] != b']' {
            let (item, item_end) = parse(text, at)?;
            items.push(item);
            at = skip(text, item_end);
        }
        return Some((Value::Array(items), at + 1));
    }
    // A bare token: up to 256 chars, stopping at a PDF delimiter.
    let limit = (index + 256).min(text.len());
    let mut end = index;
    if text.get(end) == Some(&b'/') {
        end += 1;
    }
    while end < limit && !is_token_delimiter(text[end]) {
        end += 1;
    }
    let token = &text[index..end];
    if token.starts_with(b"/") {
        return Some((Value::Name(token.iter().map(|&byte| byte as char).collect()), end));
    }
    if token == b"true" {
        return Some((Value::Bool(true), end));
    }
    if token == b"false" {
        return Some((Value::Bool(false), end));
    }
    if !is_pdf_number(token) {
        return if token.is_empty() { None } else { Some((Value::Undefined, end)) };
    }
    let number: f64 = core::str::from_utf8(token).ok()?.parse().ok()?;
    if token.iter().all(|byte| byte.is_ascii_digit()) {
        if let Some((generation, consumed)) = reference(&text[end..(end + 32).min(text.len())]) {
            return Some((Value::Ref { obj: number, generation }, end + consumed));
        }
    }
    Some((Value::Number(number), end))
}

fn hex_value(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

fn is_token_delimiter(byte: u8) -> bool {
    matches!(byte, 0x00 | b'\t' | b'\n' | 0x0c | b'\r' | b' ' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

/// `/^[+-]?(\d+\.?\d*|\.\d+)$/` over a token.
fn is_pdf_number(token: &[u8]) -> bool {
    let token = match token.first() {
        Some(b'+' | b'-') => &token[1..],
        _ => token,
    };
    if token.is_empty() {
        return false;
    }
    let split = token.iter().position(|&byte| byte == b'.').unwrap_or(token.len());
    let (whole, fraction) = (&token[..split], token.get(split + 1..));
    if token.contains(&b'.') {
        let fraction = fraction.unwrap_or(&[]);
        if fraction.contains(&b'.') {
            return false;
        }
        (!whole.is_empty() && whole.iter().all(|byte| byte.is_ascii_digit()) && fraction.iter().all(|byte| byte.is_ascii_digit()))
            || (whole.is_empty() && !fraction.is_empty() && fraction.iter().all(|byte| byte.is_ascii_digit()))
    } else {
        token.iter().all(|byte| byte.is_ascii_digit())
    }
}

/// `^\s+(\d+)\s+R(?![^\0\t\n\f\r ()<>[\]{}/%])` over the 32-char window after a number token:
/// the generation and the consumed length, when the token is an indirect reference.
fn reference(window: &[u8]) -> Option<(f64, usize)> {
    let mut at = 0usize;
    let spaced = at;
    while at < window.len() && is_js_space(window[at]) {
        at += 1;
    }
    let digits = at;
    while at < window.len() && window[at].is_ascii_digit() {
        at += 1;
    }
    if at == spaced || at == digits {
        return None;
    }
    let generation: f64 = core::str::from_utf8(&window[digits..at]).ok()?.parse().ok()?;
    let spaced = at;
    while at < window.len() && is_js_space(window[at]) {
        at += 1;
    }
    if at == spaced || window.get(at) != Some(&b'R') {
        return None;
    }
    at += 1;
    // At the window's end the lookahead sees nothing, which the negative lookahead accepts.
    if at < window.len() && !is_token_delimiter(window[at]) {
        return None;
    }
    Some((generation, at))
}

fn literal(text: &[u8], start: usize) -> Option<(Value, usize)> {
    let mut bytes = Vec::new();
    let mut depth = 1i32;
    let mut at = start + 1;
    while at < text.len() {
        let char = text[at];
        if char == b')' {
            depth -= 1;
            if depth == 0 {
                return Some((Value::Bytes(bytes), at + 1));
            }
        }
        if char == b'(' {
            depth += 1;
        }
        if char != b'\\' {
            bytes.push(char);
            at += 1;
            continue;
        }
        at += 1;
        let next = *text.get(at)?;
        let octal_len = text[at..(at + 3).min(text.len())].iter().take_while(|&&byte| (b'0'..=b'7').contains(&byte)).count();
        if octal_len > 0 {
            let value = text[at..at + octal_len].iter().fold(0u32, |value, &byte| value * 8 + (byte - b'0') as u32);
            bytes.push((value & 255) as u8);
            at += octal_len;
            continue;
        }
        if next == b'\r' && text.get(at + 1) == Some(&b'\n') {
            at += 1;
        }
        if next == b'\r' || next == b'\n' {
            at += 1;
            continue;
        }
        bytes.push(match next {
            b'n' => 10,
            b'r' => 13,
            b't' => 9,
            b'b' => 8,
            b'f' => 12,
            _ => next,
        });
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // pdf.test.ts (2.4.6, #68911): generated with pypdf; `-owner` files have only an owner
    // password (permissions-only), `-user` files need "secret" to open. RC4-40 is revision 2,
    // RC4-128 revision 3, AES-128 revision 4 and AES-256 revisions 5 and 6.
    fn fixture(name: &str) -> &'static [u8] {
        match name {
            "plain" => include_bytes!("../tests/fixtures/pdf/plain.pdf"),
            "owner-rc40" => include_bytes!("../tests/fixtures/pdf/owner-rc40.pdf"),
            "owner-rc4" => include_bytes!("../tests/fixtures/pdf/owner-rc4.pdf"),
            "owner-aes128" => include_bytes!("../tests/fixtures/pdf/owner-aes128.pdf"),
            "owner-aes256-r5" => include_bytes!("../tests/fixtures/pdf/owner-aes256-r5.pdf"),
            "owner-aes256" => include_bytes!("../tests/fixtures/pdf/owner-aes256.pdf"),
            "user-rc40" => include_bytes!("../tests/fixtures/pdf/user-rc40.pdf"),
            "user-rc4" => include_bytes!("../tests/fixtures/pdf/user-rc4.pdf"),
            "user-aes128" => include_bytes!("../tests/fixtures/pdf/user-aes128.pdf"),
            "user-aes256-r5" => include_bytes!("../tests/fixtures/pdf/user-aes256-r5.pdf"),
            "user-aes256" => include_bytes!("../tests/fixtures/pdf/user-aes256.pdf"),
            name => panic!("unknown fixture {name}"),
        }
    }

    #[test]
    fn opens_without_a_password() {
        for name in ["plain", "owner-rc40", "owner-rc4", "owner-aes128", "owner-aes256-r5", "owner-aes256"] {
            assert!(!needs_password(fixture(name)), "{name}");
        }
        assert!(!needs_password(b"not a pdf"));
        assert!(!needs_password(b""));
    }

    #[test]
    fn needs_a_password_for_user_encrypted() {
        for name in ["user-rc40", "user-rc4", "user-aes128", "user-aes256-r5", "user-aes256"] {
            assert!(needs_password(fixture(name)), "{name}");
        }
    }

    fn literal_string(bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![b'('];
        for &byte in bytes {
            if matches!(byte, b'(' | b')' | b'\\') {
                out.push(b'\\');
                out.push(byte);
            } else if (0x20..0x7f).contains(&byte) {
                out.push(byte);
            } else {
                out.extend_from_slice(format!("\\{byte:03o}").as_bytes());
            }
        }
        out.push(b')');
        out
    }

    /// pdf.test.ts rewrites the hex `/O` and `/U` strings as literal strings with escapes, as
    /// other writers store them.
    fn rewrite_hex_as_literal(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0usize;
        while at < bytes.len() {
            if bytes[at] == b'/'
                && matches!(bytes.get(at + 1), Some(b'O' | b'U'))
                && bytes.get(at + 2) == Some(&b' ')
                && bytes.get(at + 3) == Some(&b'<')
            {
                let hex_start = at + 4;
                let mut end = hex_start;
                while end < bytes.len() && matches!(bytes[end], b'0'..=b'9' | b'a'..=b'f') {
                    end += 1;
                }
                if end > hex_start && bytes.get(end) == Some(&b'>') {
                    let raw: Vec<u8> =
                        bytes[hex_start..end].chunks_exact(2).map(|pair| (hex_value(pair[0]) << 4) | hex_value(pair[1])).collect();
                    out.push(b'/');
                    out.push(bytes[at + 1]);
                    out.push(b' ');
                    out.extend(literal_string(&raw));
                    at = end + 1;
                    continue;
                }
            }
            out.push(bytes[at]);
            at += 1;
        }
        out
    }

    #[test]
    fn reads_password_hashes_from_literal_strings() {
        assert!(!needs_password(&rewrite_hex_as_literal(fixture("owner-rc4"))));
        assert!(needs_password(&rewrite_hex_as_literal(fixture("user-rc4"))));
    }

    fn replace_first(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
        let at = find_subslice(bytes, from).expect("pattern present");
        let mut out = Vec::with_capacity(bytes.len() - from.len() + to.len());
        out.extend_from_slice(&bytes[..at]);
        out.extend_from_slice(to);
        out.extend_from_slice(&bytes[at + from.len()..]);
        out
    }

    #[test]
    fn needs_a_password_for_public_key_swapped_filter() {
        let pdf = replace_first(fixture("owner-rc4"), b"/Standard", b"/Adobe.PubSec");
        assert!(needs_password(&pdf));
    }

    #[test]
    fn leaves_an_unfindable_encrypt_dictionary_to_the_provider() {
        let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\ntrailer<</Root 1 0 R/Encrypt 3 0 R>>\n%%EOF\n";
        assert!(!needs_password(pdf));
    }
}
