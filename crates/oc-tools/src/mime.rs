//! `core/src/mime.ts` plus a `mime-types` lookup.

use std::path::Path;

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

/// UTF-8 validity in streaming mode: an incomplete trailing sequence is allowed.
fn valid_utf8_streaming(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

fn is_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    if bytes.contains(&0) {
        return false;
    }
    if !valid_utf8_streaming(bytes) {
        return false;
    }
    let controls = bytes.iter().filter(|&&b| b < 9 || (b > 13 && b < 32)).count();
    controls as f64 / bytes.len() as f64 <= 0.3
}

/// `Mime.detect(bytes)`: a media signature, else plain text or binary.
pub fn detect(bytes: &[u8]) -> &'static str {
    detect_media(bytes).unwrap_or(if is_text(bytes) { "text/plain" } else { "application/octet-stream" })
}

/// `Mime.detectMedia(bytes)`: the media type a file's leading bytes name, if any (2.3.1: both six-byte GIF
/// signatures #63811, and a bitmap only with a valid DIB header #63822).
pub fn detect_media(bytes: &[u8]) -> Option<&'static str> {
    if starts_with(bytes, &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if starts_with(bytes, &[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if starts_with(bytes, b"GIF87a") || starts_with(bytes, b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 18 && starts_with(bytes, &[0x42, 0x4d]) {
        let pixels = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as u64;
        let dib = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]) as u64;
        // Pixels follow the 14-byte file header and a Windows or OS/2 DIB header, possibly beyond this sample.
        if [12, 16, 40, 52, 56, 64, 108, 124].contains(&dib) && pixels >= 14 + dib {
            return Some("image/bmp");
        }
    }
    if starts_with(bytes, &[0x25, 0x50, 0x44, 0x46, 0x2d]) {
        return Some("application/pdf");
    }
    if starts_with(bytes, &[0x52, 0x49, 0x46, 0x46]) && bytes.len() >= 8 && starts_with(&bytes[8..], &[0x57, 0x45, 0x42, 0x50]) {
        return Some("image/webp");
    }
    if let Some(media) = iso_bmff(bytes) {
        return Some(media);
    }
    // Audio, video and ISO-BMFF images share the model layer's sniffer so attachments, reads and stored blobs agree
    // (2.4.6, #68384).
    if let Some(container) = detect_media_type(bytes)
        && (container.starts_with("audio/") || container.starts_with("video/") || container == "image/avif" || container == "image/heic")
    {
        return Some(container);
    }
    // 2.4.3 (#65967): a PDF header within the first kilobyte after text, in a file that isn't text.
    match pdf_header(&bytes[..bytes.len().min(1024)]) {
        Some(at) if at > 0 && is_text(&bytes[..at]) && !is_text(bytes) => Some("application/pdf"),
        _ => None,
    }
}

/// `search(/%PDF-\d\.\d\s*%[\x80-\xff]{4}/)` over the bytes read as Latin-1: where the first PDF header with its
/// binary comment starts.
fn pdf_header(bytes: &[u8]) -> Option<usize> {
    let space = |b: u8| matches!(b, 0x09..=0x0d | 0x20 | 0xa0);
    (0..bytes.len()).find(|&start| {
        let rest = &bytes[start..];
        if rest.len() < 8 || !rest.starts_with(b"%PDF-") || !rest[5].is_ascii_digit() || rest[6] != b'.' || !rest[7].is_ascii_digit() {
            return false;
        }
        let mut at = 8;
        while at < rest.len() && space(rest[at]) {
            at += 1;
        }
        rest.get(at) == Some(&b'%') && rest.get(at + 1..at + 5).is_some_and(|tail| tail.iter().all(|b| *b >= 0x80))
    })
}

/// An `ftyp` box: AVIF, HEIC, QuickTime and M4A share MP4's container; the major brand tells them apart, and
/// generic HEIF brands list `avif`/`avis` among the compatible brands that follow the minor version. (The same
/// rule as `oc_ai::media::iso_bmff_media_type`.)
fn iso_bmff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let brand = &bytes[8..12];
    let box_end = (u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize).min(bytes.len());
    let compatible: Vec<&[u8]> =
        if box_end > 16 { (0..(box_end - 16) / 4).map(|i| &bytes[16 + i * 4..20 + i * 4]).collect() } else { vec![] };
    let generic = brand == b"mif1" || brand == b"msf1";
    if brand == b"avif" || brand == b"avis" || (generic && compatible.iter().any(|b| *b == b"avif" || *b == b"avis")) {
        return Some("image/avif");
    }
    if generic || [b"heic", b"heix", b"hevc", b"hevx"].iter().any(|b| brand == *b) {
        return Some("image/heic");
    }
    Some(match brand {
        b"qt  " => "video/quicktime",
        b"M4A " => "audio/mp4",
        _ => "video/mp4",
    })
}

/// The bare type, lowercased and without parameters: `Application/PDF; name=a.pdf` is `application/pdf`
/// (`Mime.essence`, 2.4.6 #68361/#68390).
pub fn essence(mime: &str) -> String {
    mime.split(';').next().unwrap_or("").trim().to_lowercase()
}

/// ASCII whitespace (`\s` over base64 text): space, tab, LF, VT, FF, CR.
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// `/^[A-Za-z0-9+/]*={0,2}$/` plus the length rules of upstream `validBase64` (2.4.6, #69008).
fn valid_base64(value: &[u8]) -> bool {
    if value.is_empty() || value.len() % 4 == 1 {
        return false;
    }
    let padding = value.iter().rev().take_while(|&&b| b == b'=').count();
    if padding > 2 {
        return false;
    }
    if value.iter().take(value.len() - padding).any(|&b| !(b.is_ascii_alphanumeric() || b == b'+' || b == b'/')) {
        return false;
    }
    !value.ends_with(b"=") || value.len() % 4 == 0
}

/// `Mime.isValidBase64` (2.4.6, #69008): non-empty standard base64, ignoring ASCII whitespace.
pub fn is_valid_base64(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if !bytes.iter().any(|&b| is_ascii_ws(b)) {
        return valid_base64(bytes);
    }
    let stripped: Vec<u8> = bytes.iter().copied().filter(|&b| !is_ascii_ws(b)).collect();
    valid_base64(&stripped)
}

/// `Mime.detectMediaFromBase64` (2.4.6, #69008): sniffs magic bytes from the leading 48 decoded
/// bytes of a base64 string. When the first 96 chars carry whitespace, the first 256 chars are
/// cleaned first, so a wrapped payload still sniffs from its true head.
pub fn detect_media_from_base64(value: &str) -> Option<&'static str> {
    use base64::Engine;
    let bytes = value.as_bytes();
    let cleaned: Vec<u8>;
    let sample: &[u8] = if bytes[..bytes.len().min(96)].iter().any(|&b| is_ascii_ws(b)) {
        cleaned = bytes[..bytes.len().min(256)].iter().copied().filter(|&b| !is_ascii_ws(b)).collect();
        &cleaned
    } else {
        bytes
    };
    let head = &sample[..sample.len().min(64)];
    if head.len() < 4 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD.decode(&head[..head.len() - head.len() % 4]).ok()?;
    detect_media(&decoded)
}

/// Audio and video formats Gemini, the main model family that accepts them, documents (`Mime.audioVideo`,
/// 2.4.6 #68388). Other containers stay binary files, since a stored attachment the provider rejects would
/// fail every later request.
pub const AUDIO_VIDEO: [&str; 15] = [
    "audio/wav",
    "audio/mpeg",
    "audio/aiff",
    "audio/aac",
    "audio/ogg",
    "audio/flac",
    "audio/mp4",
    "video/mp4",
    "video/mpeg",
    "video/quicktime",
    "video/x-msvideo",
    "video/x-flv",
    "video/webm",
    "video/x-ms-wmv",
    "video/3gpp",
];

/// `Mime.isTextual`: text the model can read as-is (shared by webfetch and MCP results).
pub fn is_textual(mime: &str) -> bool {
    mime.is_empty()
        || mime.starts_with("text/")
        || mime == "application/json"
        || mime.ends_with("+json")
        || mime == "application/xml"
        || mime.ends_with("+xml")
        || mime == "application/javascript"
        || mime == "application/x-javascript"
}

/// `mime-types.extension(type)`: the first extension mime-db lists for the type (parameters and case
/// ignored), or `None` when it lists none.
pub fn extension(mime: &str) -> Option<&'static str> {
    let trimmed = mime.trim_start();
    let end = trimmed.find(|c: char| c == ';' || c.is_whitespace()).unwrap_or(trimmed.len());
    let key = trimmed[..end].to_lowercase();
    crate::mime_db::EXTENSIONS.binary_search_by(|(k, _)| (*k).cmp(key.as_str())).ok().map(|i| crate::mime_db::EXTENSIONS[i].1)
}

/// `lookup(path) || "application/octet-stream"` (npm `mime-types@3.0.2`, the table in `mime_db.rs`).
pub fn lookup(path: &Path) -> String {
    lookup_str(&path.to_string_lossy()).unwrap_or("application/octet-stream").to_string()
}

/// `mime-types.lookup(path)`: the extension is `extname("x." + path).toLowerCase().slice(1)`, so a bare
/// name without a dot (`"Makefile"`) is looked up whole, while dotfiles in a subdirectory have none.
pub fn lookup_str(path: &str) -> Option<&'static str> {
    let prefixed = format!("x.{path}");
    let base = prefixed.rsplit(['/', '\\']).next().unwrap_or(&prefixed);
    let dot = base.rfind('.').filter(|&i| i > 0)?;
    let ext = base[dot + 1..].to_ascii_lowercase();
    if ext.is_empty() {
        return None;
    }
    crate::mime_db::TYPES.binary_search_by(|(k, _)| (*k).cmp(ext.as_str())).ok().map(|i| crate::mime_db::TYPES[i].1)
}

#[cfg(test)]
mod tests {
    /// mime.test.ts (2.4.3, #65967): "finds a PDF header within the first kilobyte", "leaves containers with a PDF
    /// member to the binary fallback" and "keeps text mentioning a PDF header as text".
    #[test]
    fn finds_a_pdf_header_after_text_within_the_first_kilobyte() {
        let header = [b"%PDF-1.7\n%".as_slice(), &[0xe2, 0xe3, 0xcf, 0xd3], b"\n"].concat();
        let pdf = |prefix: &[u8]| [prefix, header.as_slice()].concat();
        assert_eq!(detect(&pdf(b"")), "application/pdf");
        assert_eq!(detect(&pdf(b"\r\n")), "application/pdf");
        assert_eq!(detect(&pdf("x".repeat(1000).as_bytes())), "application/pdf");
        assert_eq!(detect(&pdf("x".repeat(2000).as_bytes())), "application/octet-stream");
        assert_eq!(detect(&pdf("\u{FEFF}".as_bytes())), "application/pdf");

        let mut tar = vec![0u8; 512];
        tar[..7].copy_from_slice(b"doc.pdf");
        tar[100..108].copy_from_slice(b"0000644\0");
        tar[257..263].copy_from_slice(b"ustar\0");
        let mut zip = vec![0x50, 0x4b, 0x03, 0x04, 0x0a, 0, 0, 0, 0, 0];
        zip.extend([0u8; 16]);
        zip.extend([0x07, 0, 0, 0]);
        zip.extend(b"doc.pdf");
        for container in [tar, zip] {
            assert_eq!(detect(&pdf(&container)), "application/octet-stream");
        }

        for text in ["Every PDF starts with %PDF-1.7 on its first line.\n", "header:\n%PDF-2.0\n"] {
            assert_eq!(detect(text.as_bytes()), "text/plain");
        }
        let latin1 = |text: &str| text.chars().map(|c| c as u32 as u8).collect::<Vec<u8>>();
        for text in ["Café notes: %PDF-1.4 header\n", "Notes: %PDF-1.4 header, café\n", "header:\n%PDF-1.4\nrésumé\n"] {
            assert_eq!(detect_media(&latin1(text)), None);
        }
    }

    use super::*;

    #[test]
    fn detects() {
        assert_eq!(detect(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0]), "image/png");
        assert_eq!(detect(b"%PDF-1.4"), "application/pdf");
        assert_eq!(detect(b"RIFF\0\0\0\0WEBPVP8"), "image/webp");
        assert_eq!(detect(b"\0\0\0\x18ftypavif"), "image/avif");
        assert_eq!(detect(b"hello"), "text/plain");
        assert_eq!(detect(b""), "text/plain");
        assert_eq!(detect(b"a\0b"), "application/octet-stream");
        assert_eq!(detect(&[0xe2, 0x82]), "text/plain");
        assert_eq!(detect(&[0xff, 0xfe, 0x41]), "application/octet-stream");
        assert_eq!(detect(&[1, 2, 3, b'a']), "application/octet-stream");
        assert_eq!(lookup(Path::new("a.unknownext")), "application/octet-stream");
        assert_eq!(lookup(Path::new("a.html")), "text/html");
    }

    // mime.test.ts (2.3.1, #63811, #63822, #63823).
    #[test]
    fn media_headers_and_text_fallback() {
        for (bytes, mime) in [(&[65u8][..], "text/plain"), (&[0xff], "application/octet-stream"), (&[0xe2, 0x82], "text/plain")] {
            assert_eq!(detect_media(bytes), None);
            assert_eq!(detect(bytes), mime);
        }
        for text in ["BM", "BMW service schedule\n"] {
            assert_eq!(detect(text.as_bytes()), "text/plain");
        }
        assert_eq!(detect(b"GIF8 is text"), "text/plain");
        assert_eq!(detect(b"GIF87a\x01\x00"), "image/gif");
        assert_eq!(detect(b"GIF89a\x01\x00"), "image/gif");
        let hex = |hex: &str| (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        // 1x1, 24-bit bitmaps with a four-byte padded pixel row.
        let windows = format!("424d3a000000000000003600000028000000010000000100000001001800{}", "00".repeat(28));
        let os2 = "424d1e000000000000001a0000000c000000010001000100180000000000";
        for source in [windows.as_str(), os2] {
            let bytes = hex(source);
            assert_eq!(detect(&bytes), "image/bmp");
            assert_eq!(detect(&bytes[..18]), "image/bmp");
        }
    }

    // core test/mime.test.ts "tells ISO-BMFF brands apart"
    #[test]
    fn iso_bmff_brands() {
        let ftyp = |hex: &str| (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        for (hex, mime) in [
            ("000000206674797061766966000000004d695072617669666d6961666d696631", "image/avif"),
            ("000000186674797061766973000000006d73663161766973", "image/avif"),
            ("00000018667479706d69663100000000617669666d69663100000000", "image/avif"),
            ("000000246674797068656963000000006d6966314d6950726d6961664d694842", "image/heic"),
            ("00000018667479706d69663100000000686569636d69663100000000", "image/heic"),
            ("000000206674797069736f6d0000020069736f6d69736f32617663316d703431", "video/mp4"),
            ("00000014667479707174202000000200717420200000000877696465", "video/quicktime"),
            ("0000001c667479704d344120000002004d34412069736f6d69736f3200000008", "audio/mp4"),
        ] {
            assert_eq!(detect(&ftyp(hex)), mime, "{hex}");
        }
    }

    #[test]
    fn textual_and_extensions() {
        for mime in ["", "text/markdown", "application/json", "application/ld+json", "application/xml", "image/svg+xml", "application/javascript", "application/x-javascript"] {
            assert!(is_textual(mime), "{mime}");
        }
        for mime in ["application/pdf", "image/png", "application/octet-stream", "application/vnd.apache.parquet"] {
            assert!(!is_textual(mime), "{mime}");
        }
        assert_eq!(extension("text/markdown"), Some("md"));
        assert_eq!(extension("audio/mpeg"), Some("mpga"));
        assert_eq!(extension("Application/Octet-Stream; x=1"), Some("bin"));
        assert_eq!(extension("application/vnd.apache.parquet"), None);
        assert_eq!(extension("x/unknown"), None);
        // `Mime.essence` (2.4.6, #68390): the bare type, lowercased, without parameters.
        assert_eq!(essence("Application/PDF; name=a.pdf"), "application/pdf");
        assert_eq!(essence("IMAGE/PNG"), "image/png");
        assert_eq!(essence(" text/html ; charset=utf-8"), "text/html");
        assert_eq!(essence(""), "");
        assert_eq!(AUDIO_VIDEO.len(), 15);
    }

    // mime.test.ts / media.test.ts (2.4.6, #68384): audio and video containers, Matroska vs WebM by DocType,
    // and the UTF-16LE byte order mark that is not MPEG audio.
    #[test]
    fn audio_video_containers() {
        for (bytes, mime) in [
            (b"ID3\x04\0\0\0\0\0\0".as_slice(), "audio/mpeg"),
            (b"\xff\xfb\x90\x64".as_slice(), "audio/mpeg"),
            (b"RIFF\0\0\0\0WAVEfmt ".as_slice(), "audio/wav"),
            (b"RIFF\0\0\0\0AVI LIST".as_slice(), "video/x-msvideo"),
            (b"FORM\0\0\0\0AIFFCOMM".as_slice(), "audio/aiff"),
            (b"OggS\0\x02".as_slice(), "audio/ogg"),
            (b"fLaC\0\0\0\x22".as_slice(), "audio/flac"),
            (b"\xff\xf1\x50\x80".as_slice(), "audio/aac"),
            (b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm".as_slice(), "video/webm"),
            (b"\x1a\x45\xdf\xa3\xa3\x42\x86\x81\x01\x42\x82\x88matroska".as_slice(), "video/x-matroska"),
        ] {
            assert_eq!(detect(bytes), mime, "{bytes:?}");
        }
        let mut theora = b"OggS\0\x02".to_vec();
        theora.extend([0u8; 20]);
        theora.extend([0x01, 0x2a, 0x80]);
        theora.extend(b"theora");
        assert_eq!(detect(&theora), "video/ogg");
        assert_eq!(detect_media_type(&theora), Some("video/ogg"));
        assert_eq!(detect(&[0xff, 0xfe, 0x61, 0x00]), "application/octet-stream");
        assert_eq!(detect_media_type(&[0xff, 0xfe, 0x61, 0x00]), None);
    }

    // mime.ts (2.4.6, #69008): `isValidBase64` / `detectMediaFromBase64`.
    #[test]
    fn valid_base64_and_sniff_from_base64() {
        use base64::Engine;
        let enc = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);

        for value in ["", "Y", "YWJjZA===", "not!valid", "YW=j", "====", "  \n "] {
            assert!(!is_valid_base64(value), "{value:?}");
        }
        for value in ["YWI=", "YWI", "YQ==", "YQ", "YWJjZA==", "YWJj ZA==", " YWI=\n", "YWJj\tZA=="] {
            assert!(is_valid_base64(value), "{value:?}");
        }
        // Padding present but the total length is not a multiple of four.
        assert!(!is_valid_base64("YQ="));

        let png = enc(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
        assert_eq!(detect_media_from_base64(&png), Some("image/png"));
        assert_eq!(detect_media_from_base64(&enc(&[0xff, 0xd8, 0xff, 0xe0, 0, 0x10])), Some("image/jpeg"));
        assert_eq!(detect_media_from_base64(&enc(b"%PDF-1.7")), Some("application/pdf"));
        // Whitespace inside the first 96 chars: the first 256 are cleaned before sniffing.
        let wrapped = png.as_bytes().chunks(4).map(|chunk| std::str::from_utf8(chunk).unwrap()).collect::<Vec<_>>().join("\n");
        assert_eq!(detect_media_from_base64(&wrapped), Some("image/png"));
        // Heads shorter than four chars (or decoding to nothing recognizable) sniff nothing.
        assert_eq!(detect_media_from_base64(""), None);
        assert_eq!(detect_media_from_base64("YQ"), None);
        assert_eq!(detect_media_from_base64("YWI="), None);
    }

    #[test]
    fn mime_types_lookup() {
        assert_eq!(lookup(Path::new("/a/b/main.rs")), "application/rls-services+xml");
        assert_eq!(lookup(Path::new("x.ts")), "video/mp2t");
        assert_eq!(lookup(Path::new("app.js")), "text/javascript");
        assert_eq!(lookup(Path::new("README.MD")), "text/markdown");
        assert_eq!(lookup(Path::new("/p/Makefile")), "application/octet-stream");
        assert_eq!(lookup_str("json"), Some("application/json"));
        assert_eq!(lookup_str("/p/.env"), None);
        assert_eq!(lookup(Path::new("a/b.unknownext")), "application/octet-stream");
        // The 2.4.6 formats are in the mime-types table too (2.4.6, #68384).
        assert_eq!(lookup_str("clip.mkv"), Some("video/x-matroska"));
        assert_eq!(lookup_str("clip.avi"), Some("video/x-msvideo"));
        assert_eq!(extension("video/x-matroska"), Some("mkv"));
        assert_eq!(extension("video/x-msvideo"), Some("avi"));
    }
}

/// `Media.detectMediaType` (`ai/src/utils/media-type.ts`, the same rule as `oc_ai::media::detect_media_type`): the
/// image, video and audio signatures the generation tools accept, plus PDF.
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    let starts = |prefix: &[u8]| bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix;
    if starts(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if starts(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if starts(&[0x47, 0x49, 0x46, 0x38]) {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" {
        if &bytes[8..12] == b"WEBP" {
            return Some("image/webp");
        }
        if &bytes[8..12] == b"WAVE" {
            return Some("audio/wav");
        }
        if &bytes[8..12] == b"AVI " {
            return Some("video/x-msvideo");
        }
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"FORM" && (&bytes[8..12] == b"AIFF" || &bytes[8..12] == b"AIFC") {
        return Some("audio/aiff");
    }
    if starts(&[0x25, 0x50, 0x44, 0x46]) {
        return Some("application/pdf");
    }
    if let Some(mime) = iso_bmff(bytes) {
        return Some(mime);
    }
    // EBML header; its DocType element (ID 0x4282) names WebM or Matroska within the first few dozen bytes.
    if starts(&[0x1a, 0x45, 0xdf, 0xa3]) {
        let head = &bytes[4..bytes.len().min(64)];
        return Some(if head.windows(11).any(|w| w == b"\x42\x82\x88matroska") { "video/x-matroska" } else { "video/webm" });
    }
    // ID3v2 tag: "ID3" and a major version of 2 to 4.
    if starts(&[0x49, 0x44, 0x33]) && bytes.len() >= 4 && (2..=4).contains(&bytes[3]) {
        return Some("audio/mpeg");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff {
        // AAC ADTS: a 12-bit sync and layer bits `00`.
        if bytes[1] & 0xf6 == 0xf0 {
            return Some("audio/aac");
        }
        // MPEG audio Layer II or III frame: an 11-bit sync, a defined version and a valid bitrate and sample rate.
        // Layer I is left out because its header matches a UTF-16LE byte order mark.
        let layer = (bytes[1] >> 1) & 0x03;
        if bytes[1] & 0xe0 == 0xe0 && (bytes[1] >> 3) & 0x03 != 1 && (layer == 1 || layer == 2) && bytes[2] >> 4 != 0x0f && (bytes[2] >> 2) & 0x03 != 3 {
            return Some("audio/mpeg");
        }
    }
    // An Ogg page; a Theora identification header in the first packet marks video.
    if starts(&[0x4f, 0x67, 0x67, 0x53, 0x00]) {
        return Some(if bytes.len() >= 35 && &bytes[28..35] == b"\x80theora" { "video/ogg" } else { "audio/ogg" });
    }
    if starts(&[0x66, 0x4c, 0x61, 0x43]) {
        return Some("audio/flac");
    }
    None
}
