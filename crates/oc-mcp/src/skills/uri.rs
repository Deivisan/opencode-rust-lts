//! Skill URIs as `@modelcontextprotocol/core-internal` 2.4.0's `ext/skills/uri.ts` reads them: WHATWG-serialised
//! forms, a skill's root, and the one key every spelling of a file's URI shares.

use url::Url;

/// `encodeURIComponent` of one character.
fn encode_char(c: char, out: &mut String) {
    let mut buf = [0u8; 4];
    for byte in c.encode_utf8(&mut buf).bytes() {
        out.push_str(&format!("%{byte:02X}"));
    }
}

/// WHATWG URL's path percent-encode set, `^` included, plus `%`, `/` and `\` (`encodePathText`): everything but
/// `[\w!$&'()*+,.:;=@[\]|~-]` is encoded.
pub fn encode_path_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || "_!$&'()*+,.:;=@[]|~-".contains(c) {
            out.push(c);
        } else {
            encode_char(c, &mut out);
        }
    }
    out
}

/// `decodeURIComponent`, `None` where it throws (a malformed escape or bytes that aren't UTF-8).
pub fn decode_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn safe_decode(segment: &str) -> String {
    decode_component(segment).unwrap_or_else(|| segment.to_string())
}

/// `canonicalUri`: the WHATWG-serialised form, `None` when it doesn't parse.
pub fn canonical_uri(uri: &str) -> Option<String> {
    Url::parse(uri).ok().map(String::from)
}

/// `skillRootUri`: the skill's root directory URI (no trailing slash), `None` unless `uri` is a `…/SKILL.md` URI in a
/// named directory.
pub fn skill_root_uri(uri: &str) -> Option<String> {
    let canonical = canonical_uri(uri)?;
    let root = canonical.strip_suffix("/SKILL.md")?;
    // `scheme:/` or `scheme://` (no directory) and `…//SKILL.md` (an empty last segment) name no directory.
    (!root.ends_with('/')).then(|| root.to_string())
}

/// `lastSegmentOf`: the decoded last segment of a directory URI (the authority when the path is empty).
pub fn last_segment_of(root: &str) -> String {
    let Ok(url) = Url::parse(root) else { return String::new() };
    let path = url.path();
    if path.is_empty() || path == "/" {
        let host = url.host_str().unwrap_or_default();
        return safe_decode(&match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        });
    }
    safe_decode(&path[path.rfind('/').map(|i| i + 1).unwrap_or(0)..])
}

/// `isWithin`: `uri` is strictly inside `root` and no segment below it decodes to empty, `.`, `..`, or a name holding
/// `/` or NUL.
pub fn is_within(root: &str, uri: &str) -> bool {
    let Some(canonical) = canonical_uri(uri) else { return false };
    let Some(below) = canonical.strip_prefix(&format!("{root}/")) else { return false };
    below.split('/').all(|segment| {
        let decoded = safe_decode(segment);
        !decoded.is_empty() && decoded != "." && decoded != ".." && !decoded.contains('/') && !decoded.contains('\0')
    })
}

fn utf8_width(lead: u8) -> usize {
    match lead {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    }
}

/// `keyOfEscapes`: each valid UTF-8 sequence of a run of `%XX` escapes decoded and re-encoded; a `%XX` starting none
/// is a literal `%`, as published (`10%25Dec.md`).
fn key_of_escapes(run: &str) -> String {
    let mut key = String::new();
    let mut at = 0;
    while at < run.len() {
        let hex = &run[at + 1..at + 3];
        let width = 3 * utf8_width(u8::from_str_radix(hex, 16).unwrap_or(0));
        match run.get(at..(at + width).min(run.len())).filter(|s| s.len() == width).and_then(decode_component) {
            Some(decoded) => {
                key.push_str(&encode_path_text(&decoded));
                at += width;
            }
            None => {
                key.push_str(&format!("%25{hex}"));
                at += 3;
            }
        }
    }
    key
}

/// `keyOfSegment`: the text between escape runs re-encoded, the runs normalised.
fn key_of_segment(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let escape = |i: usize| bytes.get(i) == Some(&b'%') && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
    let mut out = String::new();
    let (mut i, mut plain) = (0, 0);
    while i < bytes.len() {
        if escape(i) {
            out.push_str(&encode_path_text(&segment[plain..i]));
            let start = i;
            while escape(i) {
                i += 3;
            }
            out.push_str(&key_of_escapes(&segment[start..i]));
            plain = i;
        } else {
            i += segment[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        }
    }
    out.push_str(&encode_path_text(&segment[plain..]));
    out
}

/// `skillFileKey`: the one spelling every way of writing a file's URI below `root` shares (`Q&A.md`, `Q%26A.md#x`);
/// `None` when it doesn't parse.
pub fn skill_file_key(root: &str, uri: &str) -> Option<String> {
    let mut url = Url::parse(uri).ok()?;
    url.set_fragment(None);
    let canonical = String::from(url);
    // A canonical path never holds a raw `?`, so one here starts a query, even an empty one.
    let prefix = format!("{root}/");
    if canonical.contains('?') || !canonical.starts_with(&prefix) {
        return Some(canonical);
    }
    let below: Vec<String> = canonical[prefix.len()..].split('/').map(key_of_segment).collect();
    Some(format!("{root}/{}", below.join("/")))
}

/// `resolveSkillRef`: `reference` (default `SKILL.md`) resolved against the skill's root, as a browser resolves a link.
pub fn resolve_skill_ref(skill_uri: &str, reference: Option<&str>) -> Result<String, String> {
    let root = skill_root_uri(skill_uri).ok_or_else(|| format!("{skill_uri} is not a SKILL.md URI"))?;
    let base = Url::parse(&format!("{root}/")).map_err(|e| e.to_string())?;
    base.join(reference.unwrap_or("SKILL.md")).map(String::from).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_skills_root_and_its_name() {
        assert_eq!(skill_root_uri("skill://acme/pdf/SKILL.md").as_deref(), Some("skill://acme/pdf"));
        assert_eq!(skill_root_uri("skill://deploy/SKILL.md").as_deref(), Some("skill://deploy"));
        assert_eq!(skill_root_uri("skill://SKILL.md"), None);
        assert_eq!(skill_root_uri("skill://acme//SKILL.md"), None);
        assert_eq!(skill_root_uri("skill://acme/pdf/README.md"), None);
        assert_eq!(last_segment_of("skill://acme/pdf"), "pdf");
        assert_eq!(last_segment_of("skill://deploy"), "deploy");
        assert_eq!(last_segment_of("https://host/a%20b"), "a b");
    }

    #[test]
    fn keys_every_spelling_of_a_file_alike() {
        let root = "skill://acme/pdf";
        assert_eq!(skill_file_key(root, "skill://acme/pdf/Q&A.md"), skill_file_key(root, "skill://acme/pdf/Q%26A.md#x"));
        assert_eq!(skill_file_key(root, "skill://acme/pdf/10%25Dec.md").as_deref(), Some("skill://acme/pdf/10%25Dec.md"));
        assert_eq!(skill_file_key(root, "skill://acme/pdf/%E9t%C3%A9.md").as_deref(), Some("skill://acme/pdf/%25E9t%C3%A9.md"));
        assert_eq!(skill_file_key(root, "skill://acme/other/x.md").as_deref(), Some("skill://acme/other/x.md"));
        assert!(is_within(root, "skill://acme/pdf/references/FORMS.md"));
        assert!(!is_within(root, "skill://acme/pdf/%2e%2e/secret"));
        assert!(!is_within(root, "skill://acme/pdfx/a"));
        assert_eq!(resolve_skill_ref("skill://acme/pdf/SKILL.md", None).unwrap(), "skill://acme/pdf/SKILL.md");
        assert_eq!(resolve_skill_ref("skill://acme/pdf/SKILL.md", Some("scripts/run.sh")).unwrap(), "skill://acme/pdf/scripts/run.sh");
    }
}
