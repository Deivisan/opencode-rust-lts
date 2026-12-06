//! `Media.detectMediaType` (`ai/src/media.ts`): a file's media type from its first bytes. Shared by the AI layer,
//! the tools and storage (the blob migrations sniff old blob files).

/// The media type of an ISO-BMFF (`ftyp`) file, shared by `detectMediaType` and core's `Mime.detect`: AVIF, HEIC,
/// QuickTime and M4A share MP4's container; the major brand tells them apart, and generic HEIF brands list
/// `avif`/`avis` among the compatible brands that follow the minor version.
pub fn iso_bmff_media_type(bytes: &[u8]) -> Option<&'static str> {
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
    }
    if starts(&[0x25, 0x50, 0x44, 0x46]) {
        return Some("application/pdf");
    }
    if let Some(mime) = iso_bmff_media_type(bytes) {
        return Some(mime);
    }
    if starts(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some("video/webm");
    }
    if starts(&[0x49, 0x44, 0x33]) {
        return Some("audio/mpeg");
    }
    if bytes.len() >= 2 && bytes[0] == 0xff && (bytes[1] & 0xe0) == 0xe0 {
        return Some(if (bytes[1] & 0x06) == 0 { "audio/aac" } else { "audio/mpeg" });
    }
    if starts(&[0x4f, 0x67, 0x67, 0x53]) {
        return Some("audio/ogg");
    }
    if starts(&[0x66, 0x4c, 0x61, 0x43]) {
        return Some("audio/flac");
    }
    None
}
