//! `preview-path.ts`: the portable workspace-relative names a file action may carry, and the `workspace://` address a
//! remote server's file tab shows.

/// `previewPath`: remote preview requests use portable workspace-relative segments, never a server or OS address.
pub fn preview_path(path: &str, windows: bool) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/';
    !drive
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.chars().any(|c| c == '\\' || (c as u32) < 0x20)
                && (!windows || windows_preview_segment(part))
        })
}

/// `windowsPreviewSegment`: `!/[:\\]|[. ]$|^(?:con(?:in\$|out\$)?|nul|prn|aux|com[1-9]|lpt[1-9])(?:\.|$)/i`.
pub fn windows_preview_segment(part: &str) -> bool {
    if part.contains([':', '\\']) || part.ends_with(['.', ' ']) {
        return false;
    }
    let lower = part.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or_default();
    let device = matches!(stem, "con" | "conin$" | "conout$" | "nul" | "prn" | "aux")
        || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !device
}

/// `workspacePrefix`: a stable, session-scoped display address with the file tree's relative path.
pub fn workspace_prefix(session: &str) -> String {
    format!("workspace://{}/", session.to_lowercase())
}

/// `remotePath`: the workspace path a `workspace://` address names. Parsed before URL normalization: alternate
/// authorities, dot segments and encoded separators are refused.
pub fn remote_path(address: &str, prefix: &str, windows: bool) -> Option<String> {
    // A scheme and a session ID read the same in any case, and `workspace_prefix` writes them in lower case.
    let head = address.get(..prefix.len())?;
    if head.to_lowercase() != prefix {
        return None;
    }
    let rest = &address[prefix.len()..];
    let encoded = rest.split(['?', '#']).next().unwrap_or_default();
    let lower = encoded.to_ascii_lowercase();
    if encoded.is_empty() || lower.contains("%2f") || lower.contains("%5c") {
        return None;
    }
    let path = decode_uri_component(encoded)?;
    preview_path(&path, windows).then_some(path)
}

/// `decodeURIComponent`, `None` where it throws (a malformed escape or invalid UTF-8).
pub fn decode_uri_component(text: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_address_names_its_session_in_any_case() {
        let prefix = workspace_prefix("ses_AbC123");
        for address in
            ["workspace://ses_abc123/site/page.html", "workspace://ses_AbC123/site/page.html", "WORKSPACE://SES_ABC123/site/page.html"]
        {
            assert_eq!(remote_path(address, &prefix, false).as_deref(), Some("site/page.html"), "{address}");
        }
        // Another session's address names nothing here, and the path keeps its own case.
        assert_eq!(remote_path("workspace://ses_other/site/page.html", &prefix, false), None);
        assert_eq!(remote_path("workspace://ses_abc123/Site/Page.html", &prefix, false).as_deref(), Some("Site/Page.html"));
        assert_eq!(remote_path("workspace://ses_abc123/a%2Fb.html", &prefix, false), None);
        assert_eq!(remote_path("workspace://ses_abc123/a%zz.html", &prefix, false), None);
        assert_eq!(remote_path("workspace://ses_abc123/a%20b.html?x#y", &prefix, false).as_deref(), Some("a b.html"));
        assert_eq!(remote_path("workspace://ses_abc123/../x", &prefix, false), None);
    }

    #[test]
    fn the_disk_owner_not_the_desktop_os_decides_which_relative_names_are_valid() {
        for path in ["src/aux.html", "icons/CON.svg", "12:00.png", "trailing."] {
            assert!(preview_path(path, false), "{path}");
            assert!(!preview_path(path, true), "{path}");
        }
        for path in ["a/../x", "C:/foo", "/a", "a//b", "a\\b", "a\0b"] {
            assert!(!preview_path(path, false), "{path}");
            assert!(!preview_path(path, true), "{path}");
        }
    }
}
