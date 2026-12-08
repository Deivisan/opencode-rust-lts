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
    if let Some(mime) = iso_bmff_media_type(bytes) {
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

/// `EXTENSIONS` (`ai/src/utils/media-type.ts`): the media types extension lookups accept. Order matters for
/// `media_type_extension`, which returns the first extension listed for a type.
const EXTENSIONS: &[(&str, &str)] = &[
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("heic", "image/heic"),
    ("heif", "image/heif"),
    ("pdf", "application/pdf"),
    ("mp4", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
    ("avi", "video/x-msvideo"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("flac", "audio/flac"),
    ("aac", "audio/aac"),
    ("aif", "audio/aiff"),
    ("aiff", "audio/aiff"),
    ("txt", "text/plain"),
    ("md", "text/markdown"),
    ("csv", "text/csv"),
];

/// `EXTENSION_ALIASES`: spellings providers declare that `EXTENSIONS` has no entry for.
const EXTENSION_ALIASES: &[(&str, &str)] = &[
    ("audio/mp3", "mp3"),
    ("audio/m4a", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/webm", "webm"),
    ("audio/wave", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/x-flac", "flac"),
];

fn extension_media_type(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next().unwrap_or(path).to_lowercase();
    EXTENSIONS.iter().find(|(known, _)| *known == ext).map(|(_, mime)| *mime)
}

/// `fileMediaType`: sniffed magic bytes, then the path's extension.
pub fn file_media_type(bytes: &[u8], path: &str) -> Option<&'static str> {
    detect_media_type(bytes).or_else(|| extension_media_type(path))
}

/// `mediaTypeExtension`: the bare type (`;` parameters and case dropped), its alias, or the first extension
/// `EXTENSIONS` lists for it.
pub fn media_type_extension(media_type: &str) -> Option<&'static str> {
    let bare = media_type.split(';').next().unwrap_or("").trim().to_lowercase();
    EXTENSION_ALIASES
        .iter()
        .find(|(known, _)| *known == bare)
        .map(|(_, ext)| *ext)
        .or_else(|| EXTENSIONS.iter().find(|(_, mime)| *mime == bare).map(|(ext, _)| *ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(source: &str) -> Vec<u8> {
        (0..source.len()).step_by(2).map(|i| u8::from_str_radix(&source[i..i + 2], 16).unwrap()).collect()
    }

    /// media.test.ts / core mime.test.ts (2.4.6, #68384): audio and video containers, and the UTF-16LE
    /// byte order mark that is not MPEG audio.
    #[test]
    fn audio_video_containers() {
        for (bytes, mime) in [
            (b"ID3\x04\0\0\0\0\0\0".as_slice(), Some("audio/mpeg")),
            (b"\xff\xfb\x90\x64".as_slice(), Some("audio/mpeg")),
            (b"RIFF\0\0\0\0WAVEfmt ".as_slice(), Some("audio/wav")),
            (b"RIFF\0\0\0\0AVI LIST".as_slice(), Some("video/x-msvideo")),
            (b"FORM\0\0\0\0AIFFCOMM".as_slice(), Some("audio/aiff")),
            (b"FORM\0\0\0\0AIFCCOMM".as_slice(), Some("audio/aiff")),
            (b"OggS\0\x02".as_slice(), Some("audio/ogg")),
            (b"fLaC\0\0\0\x22".as_slice(), Some("audio/flac")),
            (b"\xff\xf1\x50\x80".as_slice(), Some("audio/aac")),
            (b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm".as_slice(), Some("video/webm")),
            (b"\x1a\x45\xdf\xa3\xa3\x42\x86\x81\x01\x42\x82\x88matroska".as_slice(), Some("video/x-matroska")),
        ] {
            assert_eq!(detect_media_type(bytes), mime, "{bytes:?}");
        }
        assert_eq!(detect_media_type(&hex("1a45dfa39f4286810142f7810142f2810442f381084282847765626d")), Some("video/webm"));
        assert_eq!(
            detect_media_type(&hex("1a45dfa3a34286810142f7810142f2810442f381084282886d6174726f736b61")),
            Some("video/x-matroska")
        );
        let mut theora = b"OggS\0\x02".to_vec();
        theora.extend([0u8; 20]);
        theora.extend([0x01, 0x2a, 0x80]);
        theora.extend(b"theora");
        assert_eq!(detect_media_type(&theora), Some("video/ogg"));
        // A UTF-16LE byte order mark is not MPEG audio; ID3 needs version 2 to 4.
        assert_eq!(detect_media_type(&[0xff, 0xfe, 0x61, 0x00]), None);
        assert_eq!(detect_media_type(b"ID3\x01\0\0"), None);
        assert_eq!(detect_media_type(b"ID3"), None);
    }

    /// media-type.ts `EXTENSIONS` (2.4.6, #68384): mkv/avi/aif/aiff join the map; sniffed bytes win.
    #[test]
    fn extension_map() {
        for (path, mime) in [
            ("clip.mkv", "video/x-matroska"),
            ("clip.avi", "video/x-msvideo"),
            ("clip.aif", "audio/aiff"),
            ("clip.aiff", "audio/aiff"),
            ("CLIP.AVI", "video/x-msvideo"),
        ] {
            assert_eq!(file_media_type(b"junk", path), Some(mime), "{path}");
        }
        assert_eq!(file_media_type(b"ID3\x04\0\0\0\0\0\0", "clip.webm"), Some("audio/mpeg"));
        assert_eq!(file_media_type(b"junk", "noext"), None);
        assert_eq!(media_type_extension("video/x-matroska"), Some("mkv"));
        assert_eq!(media_type_extension("video/x-msvideo"), Some("avi"));
        assert_eq!(media_type_extension("audio/aiff"), Some("aif"));
        assert_eq!(media_type_extension("Audio/MPEG; charset=binary"), Some("mp3"));
        assert_eq!(media_type_extension("audio/x-flac"), Some("flac"));
        assert_eq!(media_type_extension("application/x-unknown"), None);
    }
}
